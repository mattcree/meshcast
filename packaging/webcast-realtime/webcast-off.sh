#!/usr/bin/env bash
# Off switch: take the webcast Worker off the internet.
#
#   ./webcast-off.sh            # detach both hostnames from the Worker
#   ./webcast-off.sh --dry-run  # only show what would be detached
#
# Removes the Worker's custom domains, so the watch and go-live pages and the
# API stop existing. Nobody can start or join a stream, and no heartbeats
# arrive, so the Worker's own timer force-closes any running stream within
# about 90 seconds. The Worker, its usage ledger and its secret are kept.
#
# Turn it back on with ./deploy.sh.
#
# This is not the last resort. If you think the Realtime app token leaked,
# delete the Realtime app in the dashboard (see README.md, "Emergency").
set -euo pipefail
cd "$(dirname "$0")"
umask 077

CONF=../webcast
CF_TOKEN_FILE=${CF_TOKEN_FILE:-$HOME/.config/webcast/cloudflare-token}
API=https://api.cloudflare.com/client/v4
SERVICE=webcast

die() { echo "error: $*" >&2; exit 1; }
say() { echo "==> $*"; }

dry=0
case ${1:-} in
"") ;;
--dry-run) dry=1 ;;
*) die "usage: $0 [--dry-run]" ;;
esac

[[ -f $CONF/webcast.env ]] || die "missing $CONF/webcast.env"
# shellcheck disable=SC1091
. "$CONF/webcast.env"
[[ -n ${VIEWER_HOST:-} && -n ${STREAMER_HOST:-} ]] || die "VIEWER_HOST / STREAMER_HOST missing in webcast.env"
[[ -s $CF_TOKEN_FILE ]] || die "no Cloudflare API token at $CF_TOKEN_FILE"
[[ $(stat -c %a "$CF_TOKEN_FILE") =~ ^[46]00$ ]] || die "$CF_TOKEN_FILE must be mode 600"

# cf METHOD PATH → prints .result. The token goes in a header file, never on
# curl's command line. Some deletes answer 2xx with an empty body, so success
# is judged by the HTTP status first.
cf() {
	local method=$1 path=$2 resp status body
	resp=$(curl -sS -X "$method" -w '\n%{http_code}' \
		-H @<(printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' <"$CF_TOKEN_FILE")") \
		"$API$path") || die "request failed: $method $path"
	status=${resp##*$'\n'}
	body=${resp%$'\n'*}
	if [[ $status == 2?? && -z ${body//[[:space:]]/} ]]; then
		echo null
		return
	fi
	if [[ $status != 2?? || $(jq -r '.success' <<<"$body" 2>/dev/null) != true ]]; then
		echo "Cloudflare API error on $method (HTTP $status): $(jq -r '[.errors[]? | "\(.code) \(.message)"] | join("; ")' <<<"$body" 2>/dev/null)" >&2
		exit 1
	fi
	jq -c '.result' <<<"$body"
}

apex=${VIEWER_HOST#*.}
ACCOUNT_ID=$(cf GET "/zones?name=$apex" | jq -r '.[0].account.id // empty')
[[ $ACCOUNT_ID =~ ^[0-9a-f]{32}$ ]] || die "zone $apex not found with the token in $CF_TOKEN_FILE"

# Only this Worker's domains, and only our two hostnames.
domains=$(cf GET "/accounts/$ACCOUNT_ID/workers/domains" |
	jq -c --arg s "$SERVICE" --arg v "$VIEWER_HOST" --arg g "$STREAMER_HOST" \
		'[.[] | select(.service == $s and (.hostname == $v or .hostname == $g)) | {id, hostname}]')

if [[ $(jq length <<<"$domains") -eq 0 ]]; then
	say "Already off: no hostnames are attached to the '$SERVICE' Worker."
	exit 0
fi

while IFS=$'\t' read -r id host; do
	if ((dry)); then
		say "Would detach $host"
	else
		cf DELETE "/accounts/$ACCOUNT_ID/workers/domains/$id" >/dev/null
		say "Detached $host"
	fi
done < <(jq -r '.[] | [.id, .hostname] | @tsv' <<<"$domains")

((dry)) || echo "Off. Any running stream is cut within about 90 seconds. Turn back on with ./deploy.sh"
