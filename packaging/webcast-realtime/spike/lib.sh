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
