#!/usr/bin/env bash
# The spike's own Cloudflare Access app, for gate G1.
#
#   ./access.sh            create (or update) it on SPIKE_HOST (default spike.<domain>)
#   ./access.sh --delete   remove it
#
# Same policy as go-live ("webcast-streamers", from allowed-users.txt) and the
# same login settings cloudflare-sync.sh uses (one-time PIN, 24 h, Lax cookie).
# deploy.sh refuses to attach SPIKE_HOST unless this app exists, so the hostname
# is never reachable without a login. Writes SPIKE_HOST, SPIKE_AUD and
# TEAM_DOMAIN to spike.env (git-ignored).
cd "$(dirname "$0")"
. ./lib.sh

app_id=$(cfapi GET "/accounts/$ACCOUNT_ID/access/apps?per_page=100" | jq -r --arg d "$SPIKE_HOST" '.[] | select(.domain == $d) | .id' | head -n1)

if [[ ${1:-} == --delete ]]; then
	if [[ -n $app_id ]]; then
		cfapi DELETE "/accounts/$ACCOUNT_ID/access/apps/$app_id" >/dev/null
		say "Deleted the Access app for $SPIKE_HOST"
	else
		say "No Access app for $SPIKE_HOST"
	fi
	rm -f "$SPIKE_ENV"
	exit 0
fi

# Never take over a hostname someone else uses: only an existing record that is
# this Worker's own custom domain (from an earlier deploy) is fine.
zone_id=$(cfapi GET "/zones?name=$apex" | jq -r '.[0].id')
records=$(cfapi GET "/zones/$zone_id/dns_records?name=$SPIKE_HOST" | jq length)
ours=$(cfapi GET "/accounts/$ACCOUNT_ID/workers/domains" | jq --arg h "$SPIKE_HOST" --arg s "$NAME" '[.[] | select(.hostname == $h and .service == $s)] | length')
[[ $records == 0 || $ours != 0 ]] || die "$SPIKE_HOST already has DNS records; pick another with SPIKE_HOST=..."

policy=$(cfapi GET "/accounts/$ACCOUNT_ID/access/policies?per_page=100" | jq -r '.[] | select(.name == "webcast-streamers") | .id' | head -n1)
[[ -n $policy ]] || die "no 'webcast-streamers' Access policy; run ../../webcast/cloudflare-sync.sh first"
otp=$(cfapi GET "/accounts/$ACCOUNT_ID/access/identity_providers" | jq -r '[.[] | select(.type == "onetimepin")][0].id // empty')
idps=$(if [[ -n $otp ]]; then jq -nc --arg i "$otp" '[$i]'; else echo '[]'; fi)

body=$(jq -nc --arg d "$SPIKE_HOST" --arg p "$policy" --argjson idps "$idps" '{
	name: "Webcast spike (temporary)", domain: $d, type: "self_hosted", session_duration: "24h",
	app_launcher_visible: false,
	allowed_idps: $idps, auto_redirect_to_identity: ($idps | length == 1),
	http_only_cookie_attribute: true, same_site_cookie_attribute: "lax",
	enable_binding_cookie: false,
	policies: [{id: $p, precedence: 1}]
}')
if [[ -n $app_id ]]; then
	aud=$(cfapi PUT "/accounts/$ACCOUNT_ID/access/apps/$app_id" "$body" | jq -r .aud)
else
	aud=$(cfapi POST "/accounts/$ACCOUNT_ID/access/apps" "$body" | jq -r .aud)
fi
[[ $aud =~ ^[0-9a-f]{64}$ ]] || die "unexpected AUD tag from Cloudflare"
[[ ${CF_TEAM:-} =~ ^[a-z0-9-]+$ ]] || die "CF_TEAM missing from webcast.env"

printf 'SPIKE_HOST=%s\nSPIKE_AUD=%s\nTEAM_DOMAIN=https://%s.cloudflareaccess.com\n' "$SPIKE_HOST" "$aud" "$CF_TEAM" >"$SPIKE_ENV"
say "Access app ready for $SPIKE_HOST (policy webcast-streamers${otp:+, one-time PIN only})"
