#!/usr/bin/env bash
# Configure Cloudflare for webcast from YOUR machine (not the server), using a
# scoped API token. Idempotent: re-run after editing allowed-users.txt.
#
#   ./cloudflare-sync.sh                 # logins only (the default)
#   ./cloudflare-sync.sh --with-tunnel   # also tunnel + DNS, for the MediaMTX server
#
# Reads webcast.env (VIEWER_HOST, STREAMER_HOST) and allowed-users.txt, then:
#   1. Access policies "webcast-viewers" / "webcast-streamers" = emails from allowed-users.txt
#   2. Access applications for the two hostnames (24 h sessions) using those policies.
#      If the team has the One-time PIN login method (Zero Trust → Integrations →
#      Identity providers), the apps accept only that and skip the method picker:
#      friends type their email and get a code, no account needed. Cloudflare only
#      sends a code to an email the policy allows.
#   3. Writes CF_TEAM, VIEWER_AUD, STREAMER_AUD back into webcast.env
#   4. Only with --with-tunnel (the self-hosted MediaMTX setup in this folder):
#      a Cloudflare Tunnel "webcast" (created once; its credential is written to
#      tunnel.json, which you copy to the server) and proxied CNAMEs for both
#      hostnames → the tunnel.
# Without the flag, tunnels and DNS are never touched: the Worker in
# ../webcast-realtime owns the hostnames through its own deploy.
#
# Token: create at dash.cloudflare.com → My Profile → API Tokens → Custom token with
#   Account · Access: Apps and Policies · Edit
#   Account · Access: Organizations, Identity Providers, and Groups · Read
#   Account · Cloudflare Tunnel · Edit
#   Zone · DNS · Edit            (Zone Resources: only your domain)
# and, for ../webcast-realtime/deploy.sh and webcast-off.sh (the Worker):
#   Account · Workers Scripts · Edit
#   Zone · Workers Routes · Edit (same zone)
#   Account · Billing · Read     (deploy refuses unless the account is on Workers Free)
# and save it (just the token) to ~/.config/webcast/cloudflare-token with mode 600.
# The token is never printed or written anywhere else.
set -euo pipefail

cd "$(dirname "$0")"
umask 077

TOKEN_FILE=${CF_TOKEN_FILE:-$HOME/.config/webcast/cloudflare-token}
API=https://api.cloudflare.com/client/v4
TUNNEL_NAME=webcast

die() { echo "error: $*" >&2; exit 1; }
say() { echo "==> $*"; }

WITH_TUNNEL=0
for arg in "$@"; do
	case $arg in
	--with-tunnel) WITH_TUNNEL=1 ;;
	*) die "unknown argument: $arg" ;;
	esac
done

command -v jq >/dev/null || die "needs jq"
[[ -f $TOKEN_FILE ]] || die "no token at $TOKEN_FILE (see the header of this script)"
perm=$(stat -c %a "$TOKEN_FILE")
[[ $perm == 600 || $perm == 400 ]] || die "$TOKEN_FILE must be mode 600 (is $perm)"
[[ -f webcast.env ]] || die "missing webcast.env"
[[ -f allowed-users.txt ]] || die "missing allowed-users.txt"
# shellcheck disable=SC1091
. ./webcast.env

# Same strict parsing as setup.sh.
email_re='^[a-z0-9._%+-]+@[a-z0-9-]+(\.[a-z0-9-]+)+$'
viewers=()
streamers=()
lineno=0
while IFS= read -r line || [[ -n $line ]]; do
	lineno=$((lineno + 1))
	line=${line%%#*}
	read -r email role extra <<<"$line" || true
	[[ -z ${email:-} ]] && continue
	[[ -z ${extra:-} ]] || die "allowed-users.txt:$lineno: expected '<email> <role>'"
	[[ $email =~ $email_re ]] || die "allowed-users.txt:$lineno: '$email' is not a lowercase email"
	case ${role:-} in
	streamer) streamers+=("$email") viewers+=("$email") ;;
	viewer) viewers+=("$email") ;;
	*) die "allowed-users.txt:$lineno: role must be 'streamer' or 'viewer'" ;;
	esac
done <allowed-users.txt
((${#streamers[@]} > 0)) || die "allowed-users.txt has no streamer"

# ---------------------------------------------------------------- API helper
# cf METHOD PATH [JSON-BODY] → prints .result; dies with Cloudflare's error messages.
cf() {
	local method=$1 path=$2 body=${3:-} resp
	# Token (header file) and body (stdin) never appear on curl's command line,
	# so neither shows up in the process list.
	resp=$(printf '%s' "$body" | curl -sS -X "$method" \
		-H "Content-Type: application/json" \
		-H @<(printf 'Authorization: Bearer %s\n' "$(cat "$TOKEN_FILE")") \
		${body:+--data-binary @-} "$API$path") ||
		die "request failed: $method $path"
	if [[ $(jq -r '.success' <<<"$resp") != true ]]; then
		jq -r '"Cloudflare API error on '"$method $path"': " + ([.errors[]? | "\(.code) \(.message)"] | join("; "))' <<<"$resp" >&2
		exit 1
	fi
	jq -c '.result' <<<"$resp"
}

json_emails() { printf '%s\n' "$@" | jq -R '{email: {email: .}}' | jq -sc .; }

# ---------------------------------------------------------------- account / zone
say "Checking token"
[[ $(cf GET /user/tokens/verify | jq -r .status) == active ]] || die "token is not active"

apex=${VIEWER_HOST#*.}
[[ ${STREAMER_HOST#*.} == "$apex" ]] || die "both hostnames must be directly under the same domain"
zone=$(cf GET "/zones?name=$apex")
ZONE_ID=$(jq -r '.[0].id // empty' <<<"$zone")
ACCOUNT_ID=$(jq -r '.[0].account.id // empty' <<<"$zone")
[[ -n $ZONE_ID ]] || die "zone $apex not found (token needs Zone · DNS for it)"

org=$(cf GET "/accounts/$ACCOUNT_ID/access/organizations")
auth_domain=$(jq -r '.auth_domain // empty' <<<"$org")
[[ -n $auth_domain ]] || die "Zero Trust isn't set up yet: open dash.cloudflare.com → Zero Trust once, pick a team name and the Free plan"
CF_TEAM=${auth_domain%%.cloudflareaccess.com}
say "Account ok; Zero Trust team: $CF_TEAM"

# ---------------------------------------------------------------- policies
upsert_policy() { # name emails... → prints policy id
	local name=$1 id body
	shift
	body=$(jq -nc --arg n "$name" --argjson inc "$(json_emails "$@")" \
		'{name: $n, decision: "allow", include: $inc, exclude: [], require: [], session_duration: "24h"}')
	id=$(cf GET "/accounts/$ACCOUNT_ID/access/policies?per_page=100" | jq -r --arg n "$name" '.[] | select(.name == $n) | .id' | head -n1)
	if [[ -n $id ]]; then
		cf PUT "/accounts/$ACCOUNT_ID/access/policies/$id" "$body" >/dev/null
	else
		id=$(cf POST "/accounts/$ACCOUNT_ID/access/policies" "$body" | jq -r .id)
	fi
	echo "$id"
}
say "Access policies from allowed-users.txt (${#viewers[@]} viewers, ${#streamers[@]} streamers)"
VIEWER_POLICY=$(upsert_policy webcast-viewers "${viewers[@]}")
STREAMER_POLICY=$(upsert_policy webcast-streamers "${streamers[@]}")

# ---------------------------------------------------------------- applications
# Email-code login, if the team has it. The token can read login methods but not add them.
OTP_IDP=$(cf GET "/accounts/$ACCOUNT_ID/access/identity_providers" | jq -r '[.[] | select(.type == "onetimepin")][0].id // empty')
if [[ -n $OTP_IDP ]]; then
	idps=$(jq -nc --arg i "$OTP_IDP" '[$i]')
	say "Login method: email one-time PIN only"
else
	idps='[]'
	say "Login method: every method the team has (One-time PIN is not enabled)"
fi

upsert_app() { # name domain policy-id → prints AUD
	local name=$1 domain=$2 policy=$3 id body
	body=$(jq -nc --arg n "$name" --arg d "$domain" --arg p "$policy" --argjson idps "$idps" '{
		name: $n, domain: $d, type: "self_hosted", session_duration: "24h",
		app_launcher_visible: false,
		allowed_idps: $idps, auto_redirect_to_identity: ($idps | length == 1),
		http_only_cookie_attribute: true, same_site_cookie_attribute: "lax",
		enable_binding_cookie: false,
		policies: [{id: $p, precedence: 1}]
	}')
	id=$(cf GET "/accounts/$ACCOUNT_ID/access/apps?per_page=100" | jq -r --arg d "$domain" '.[] | select(.domain == $d) | .id' | head -n1)
	if [[ -n $id ]]; then
		cf PUT "/accounts/$ACCOUNT_ID/access/apps/$id" "$body" | jq -r .aud
	else
		cf POST "/accounts/$ACCOUNT_ID/access/apps" "$body" | jq -r .aud
	fi
}
say "Access applications"
VIEWER_AUD=$(upsert_app "Webcast watch" "$VIEWER_HOST" "$VIEWER_POLICY")
STREAMER_AUD=$(upsert_app "Webcast go live" "$STREAMER_HOST" "$STREAMER_POLICY")
[[ $VIEWER_AUD =~ ^[0-9a-f]{64}$ && $STREAMER_AUD =~ ^[0-9a-f]{64}$ ]] || die "unexpected AUD tags from Cloudflare"

# ---------------------------------------------------------------- tunnel + DNS (opt-in)
TUNNEL_ID=""
if [[ $WITH_TUNNEL == 1 ]]; then
	# Refuse to take a hostname away from something else (e.g. the Worker's
	# custom domain): only create a record, or update one that is already a tunnel CNAME.
	for fqdn in "$VIEWER_HOST" "$STREAMER_HOST"; do
		other=$(cf GET "/zones/$ZONE_ID/dns_records?name=$fqdn" |
			jq -r '.[] | select((.type == "CNAME" and (.content | endswith(".cfargotunnel.com"))) | not) | "\(.type) \(.content)"')
		[[ -z $other ]] || die "$fqdn already points elsewhere ($other); remove that first if you really want the tunnel there"
	done

	existing=$(cf GET "/accounts/$ACCOUNT_ID/cfd_tunnel?name=$TUNNEL_NAME&is_deleted=false" | jq -r '.[0].id // empty')
	if [[ -f tunnel.json ]]; then
		TUNNEL_ID=$(jq -r .TunnelID tunnel.json)
		[[ $TUNNEL_ID == "$existing" ]] || die "tunnel.json ($TUNNEL_ID) doesn't match Cloudflare's '$TUNNEL_NAME' tunnel (${existing:-none})"
		say "Tunnel exists: $TUNNEL_ID"
	else
		[[ -z $existing ]] || die "a '$TUNNEL_NAME' tunnel exists but tunnel.json is missing (its secret can't be recovered). Delete it in Zero Trust → Networks → Tunnels and re-run."
		say "Creating tunnel"
		secret=$(openssl rand -base64 32)
		TUNNEL_ID=$(cf POST "/accounts/$ACCOUNT_ID/cfd_tunnel" \
			"$(jq -nc --arg n "$TUNNEL_NAME" --arg s "$secret" '{name: $n, tunnel_secret: $s, config_src: "local"}')" | jq -r .id)
		jq -n --arg a "$ACCOUNT_ID" --arg t "$TUNNEL_ID" --arg s "$secret" \
			'{AccountTag: $a, TunnelID: $t, TunnelSecret: $s}' >tunnel.json
		chmod 600 tunnel.json
	fi

	upsert_cname() { # fqdn
		local fqdn=$1 id body
		body=$(jq -nc --arg n "$fqdn" --arg c "$TUNNEL_ID.cfargotunnel.com" \
			'{type: "CNAME", name: $n, content: $c, proxied: true, comment: "webcast tunnel"}')
		id=$(cf GET "/zones/$ZONE_ID/dns_records?name=$fqdn" | jq -r '.[0].id // empty')
		if [[ -n $id ]]; then
			cf PUT "/zones/$ZONE_ID/dns_records/$id" "$body" >/dev/null
		else
			cf POST "/zones/$ZONE_ID/dns_records" "$body" >/dev/null
		fi
	}
	say "DNS: $VIEWER_HOST, $STREAMER_HOST → tunnel"
	upsert_cname "$VIEWER_HOST"
	upsert_cname "$STREAMER_HOST"
fi

# ---------------------------------------------------------------- webcast.env
set_env() { # key value
	if grep -q "^$1=" webcast.env; then
		sed -i "s|^$1=.*|$1=$2|" webcast.env
	else
		printf '%s=%s\n' "$1" "$2" >>webcast.env
	fi
}
set_env CF_TEAM "$CF_TEAM"
set_env VIEWER_AUD "$VIEWER_AUD"
set_env STREAMER_AUD "$STREAMER_AUD"

cat <<EOF

Done. Cloudflare side is configured:
  Watch    https://$VIEWER_HOST   (${#viewers[@]} people)
  Go live  https://$STREAMER_HOST  (${#streamers[@]} people)

webcast.env updated (CF_TEAM, VIEWER_AUD, STREAMER_AUD).
EOF
if [[ $WITH_TUNNEL == 1 ]]; then
	echo "Tunnel $TUNNEL_ID (credential in tunnel.json; keep it secret)."
	echo "Next: copy this folder to the server and run 'sudo ./setup.sh' there (README step 5)."
else
	echo "Tunnel and DNS were not touched (--with-tunnel is only for the MediaMTX server)."
	echo "Next: ../webcast-realtime/deploy.sh applies the same list to the Worker."
fi
