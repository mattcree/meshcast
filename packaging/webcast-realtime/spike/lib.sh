# shellcheck shell=bash
# Sourced by the spike scripts. Same credential rules as ../deploy.sh: the
# scoped token in ~/.config/webcast/cloudflare-token, read into a header or
# wrangler's environment only, never on a command line, never printed.
set -euo pipefail
umask 077

CF_TOKEN_FILE=${CF_TOKEN_FILE:-$HOME/.config/webcast/cloudflare-token}
export KEY_FILE=${SPIKE_KEY_FILE:-$HOME/.config/webcast/spike-key}
API=https://api.cloudflare.com/client/v4
WRANGLER=(npx --yes wrangler@4.168.0)
NAME=webcast-spike

die() { echo "error: $*" >&2; exit 1; }
say() { echo "==> $*"; }

[[ -s $CF_TOKEN_FILE ]] || die "no Cloudflare API token at $CF_TOKEN_FILE"
[[ $(stat -c %a "$CF_TOKEN_FILE") =~ ^[46]00$ ]] || die "$CF_TOKEN_FILE must be mode 600"

cf() {
	local p=$1
	shift
	curl -sS --fail-with-body -H @<(printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' <"$CF_TOKEN_FILE")") "$@" "$API$p"
}

# The account that owns the webcast zone.
# shellcheck disable=SC1091
. ../../webcast/webcast.env
apex=${VIEWER_HOST#*.}
ACCOUNT_ID=$(cf "/zones?name=$apex" | jq -r '.result[0].account.id // empty') || die "zone lookup failed"
[[ $ACCOUNT_ID =~ ^[0-9a-f]{32}$ ]] || die "zone $apex not found with the token in $CF_TOKEN_FILE"

wr() {
	CLOUDFLARE_API_TOKEN=$(tr -d '[:space:]' <"$CF_TOKEN_FILE") CLOUDFLARE_ACCOUNT_ID=$ACCOUNT_ID \
		"${WRANGLER[@]}" "$@"
}

spike_url() {
	local sub
	sub=$(cf "/accounts/$ACCOUNT_ID/workers/subdomain" | jq -r '.result.subdomain // empty')
	[[ -n $sub ]] || die "the account has no workers.dev subdomain"
	echo "https://$NAME.$sub.workers.dev"
}

# cfapi METHOD PATH [JSON-BODY] → prints .result (null for an empty 2xx). The
# body goes on stdin, the token in a header file: neither is on a command line.
cfapi() {
	local method=$1 path=$2 body=${3:-} resp status
	resp=$(printf '%s' "$body" | curl -sS -X "$method" -w '\n%{http_code}' \
		-H "Content-Type: application/json" \
		-H @<(printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' <"$CF_TOKEN_FILE")") \
		${body:+--data-binary @-} "$API$path") || die "request failed: $method $path"
	status=${resp##*$'\n'}
	resp=${resp%$'\n'*}
	if [[ $status == 2?? && -z ${resp//[[:space:]]/} ]]; then
		echo null
		return
	fi
	if [[ $status != 2?? || $(jq -r '.success' <<<"$resp" 2>/dev/null) != true ]]; then
		echo "Cloudflare API error on $method $path (HTTP $status): $(jq -r '[.errors[]? | "\(.code) \(.message)"] | join("; ")' <<<"$resp" 2>/dev/null)" >&2
		exit 1
	fi
	jq -c '.result' <<<"$resp"
}

# The spike's custom hostname and its Access app, written by access.sh.
SPIKE_ENV=spike.env
SPIKE_HOST=${SPIKE_HOST:-spike.$apex}
host_re='^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$'
[[ $SPIKE_HOST =~ $host_re ]] || die "SPIKE_HOST is not a hostname"
export SPIKE_HOST SPIKE_ENV
