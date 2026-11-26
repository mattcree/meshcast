#!/usr/bin/env bash
# LOCAL TESTING ONLY: run the Worker with `wrangler dev` behind dev/fake-access.mjs.
#
#   REALTIME_APP_ID=<id> ./dev/dev.sh
#
# Needs the Realtime app token in ~/.config/webcast/realtime-app-token (0600).
# Without a real app id/token everything except the SFU calls still works
# (useful for testing auth and refusal paths).
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077

TOKEN_FILE=${REALTIME_TOKEN_FILE:-$HOME/.config/webcast/realtime-app-token}
APP_ID=${REALTIME_APP_ID:-dev-no-app}

# Dev identities and AUDs must match dev/fake-access.mjs.
ALLOWED='{"streamer@example.com":"streamer","second.streamer@example.com":"streamer","viewer@example.com":"viewer"}'
sed -e "s|@TEAM_DOMAIN@|http://127.0.0.1:9999|" \
	-e "s|@VIEWER_HOST@|watch.localhost|" \
	-e "s|@STREAMER_HOST@|golive.localhost|" \
	-e "s|@VIEWER_AUD@|$(printf 'd%.0s' {1..64})|" \
	-e "s|@STREAMER_AUD@|$(printf 'e%.0s' {1..64})|" \
	-e "s|@REALTIME_APP_ID@|$APP_ID|" \
	-e "s|@ALLOWED_USERS@|$ALLOWED|" \
	-e "s|@ROUTES@||" \
	wrangler.toml.template >wrangler.toml
if [[ -f $TOKEN_FILE ]]; then
	printf 'REALTIME_APP_TOKEN=%s\n' "$(tr -d '[:space:]' <"$TOKEN_FILE")" >.dev.vars
else
	printf 'REALTIME_APP_TOKEN=dev-no-token\n' >.dev.vars
fi
chmod 600 .dev.vars

node dev/fake-access.mjs &
trap 'kill %1 2>/dev/null' EXIT
npx --yes wrangler@4.168.0 dev --ip 127.0.0.1 --port 8787 --local
