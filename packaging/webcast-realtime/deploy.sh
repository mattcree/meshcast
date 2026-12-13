#!/usr/bin/env bash
# Build, verify and deploy the webcast Worker.
#
#   ./deploy.sh
#
# Reads ../webcast/webcast.env (hosts, team, AUD tags, REALTIME_APP_ID) and
# ../webcast/allowed-users.txt (the single list of people). Refuses to deploy
# unless the tests and lints pass. Uploads the Realtime app token from
# ~/.config/webcast/realtime-app-token as a Worker secret (never printed).
#
# Wrangler authenticates with the scoped API token in
# ~/.config/webcast/cloudflare-token (the same one cloudflare-sync.sh uses; it
# additionally needs Account · Workers Scripts: Edit and Zone · Workers Routes:
# Edit, and Account · Billing: Read for the free-plan check). A saved
# `wrangler login` is never used: it is far broader than needed.
#
# Refuses to deploy unless the account is on Workers Free and the Worker binds
# nothing billable (free-plan.sh). That refuses this Realtime build too:
# Realtime bills by usage even on Free.
set -euo pipefail
cd "$(dirname "$0")"
umask 077

CONF=../webcast
TOKEN_FILE=${REALTIME_TOKEN_FILE:-$HOME/.config/webcast/realtime-app-token}
CF_TOKEN_FILE=${CF_TOKEN_FILE:-$HOME/.config/webcast/cloudflare-token}
API=https://api.cloudflare.com/client/v4
WRANGLER=(npx --yes wrangler@4.168.0)

die() { echo "error: $*" >&2; exit 1; }
say() { echo "==> $*"; }

[[ -f $CONF/webcast.env ]] || die "missing $CONF/webcast.env"
[[ -f $CONF/allowed-users.txt ]] || die "missing $CONF/allowed-users.txt"
# shellcheck disable=SC1091
. "$CONF/webcast.env"

host_re='^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$'
[[ ${VIEWER_HOST:-} =~ $host_re ]] || die "VIEWER_HOST missing/invalid"
[[ ${STREAMER_HOST:-} =~ $host_re ]] || die "STREAMER_HOST missing/invalid"
[[ ${CF_TEAM:-} =~ ^[a-z0-9-]+$ ]] || die "CF_TEAM missing (run ../webcast/cloudflare-sync.sh)"
[[ ${VIEWER_AUD:-} =~ ^[0-9a-f]{64}$ && ${STREAMER_AUD:-} =~ ^[0-9a-f]{64}$ ]] || die "AUD tags missing (run ../webcast/cloudflare-sync.sh)"
[[ $VIEWER_AUD != "$STREAMER_AUD" ]] || die "the two Access apps must differ"
[[ ${REALTIME_APP_ID:-} =~ ^[0-9a-f]{32}$ ]] || die "REALTIME_APP_ID missing/invalid in webcast.env"
[[ -s $TOKEN_FILE && -n $(tr -d '[:space:]' <"$TOKEN_FILE") ]] || die "no Realtime app token at $TOKEN_FILE"
[[ $(stat -c %a "$TOKEN_FILE") =~ ^[46]00$ ]] || die "$TOKEN_FILE must be mode 600"
[[ -s $CF_TOKEN_FILE ]] || die "no Cloudflare API token at $CF_TOKEN_FILE"
[[ $(stat -c %a "$CF_TOKEN_FILE") =~ ^[46]00$ ]] || die "$CF_TOKEN_FILE must be mode 600"
[[ -n $(tr -d '[:space:]' <"$CF_TOKEN_FILE") ]] || die "$CF_TOKEN_FILE is empty"

# The account is the one that owns the zone, looked up with the scoped token.
# The token goes in a header file, never on curl's command line.
apex=${VIEWER_HOST#*.}
[[ ${STREAMER_HOST#*.} == "$apex" ]] || die "both hostnames must be directly under the same domain"
ACCOUNT_ID=$(curl -sS -H @<(printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' <"$CF_TOKEN_FILE")") \
	"$API/zones?name=$apex" | jq -r '.result[0].account.id // empty') || die "zone lookup failed"
[[ $ACCOUNT_ID =~ ^[0-9a-f]{32}$ ]] || die "zone $apex not found with the token in $CF_TOKEN_FILE"

# Every wrangler call goes through here. The token is set only in wrangler's
# environment, and always set, so wrangler can never fall back to a saved login.
wr() {
	CLOUDFLARE_API_TOKEN=$(tr -d '[:space:]' <"$CF_TOKEN_FILE") CLOUDFLARE_ACCOUNT_ID=$ACCOUNT_ID \
		"${WRANGLER[@]}" "$@"
}

# Money guards (free-plan.sh): the account must be on Workers Free with nothing
# paid or usage-billed, and the Worker may bind nothing billable.
# shellcheck source=free-plan.sh
. ./free-plan.sh
say "Checking the account is on the free plan"
check_free_plan

# allowed-users.txt → {"email":"role"}; same strict rules as everywhere else.
email_re='^[a-z0-9._%+-]+@[a-z0-9-]+(\.[a-z0-9-]+)+$'
users=$(jq -n '{}')
lineno=0
while IFS= read -r line || [[ -n $line ]]; do
	lineno=$((lineno + 1))
	line=${line%%#*}
	read -r email role extra <<<"$line" || true
	[[ -z ${email:-} ]] && continue
	[[ -z ${extra:-} ]] || die "allowed-users.txt:$lineno: expected '<email> <role>'"
	[[ $email =~ $email_re ]] || die "allowed-users.txt:$lineno: '$email' is not a lowercase email"
	[[ ${role:-} == streamer || ${role:-} == viewer ]] || die "allowed-users.txt:$lineno: role must be streamer or viewer"
	users=$(jq -c --arg e "$email" --arg r "$role" '. + {($e): $r}' <<<"$users")
done <"$CONF/allowed-users.txt"
jq -e 'to_entries | any(.value == "streamer")' <<<"$users" >/dev/null || die "no streamer in allowed-users.txt"

say "Tests and lints (deploy is refused if anything fails)"
cargo fmt --check
cargo clippy -q --all-targets -- -D warnings
cargo clippy -q --target wasm32-unknown-unknown -- -D warnings
cargo test -q 2>&1 | grep -E '^test result' | head -1

say "Rendering wrangler.toml"
export CF_TEAM VIEWER_HOST STREAMER_HOST VIEWER_AUD STREAMER_AUD REALTIME_APP_ID
routes="routes = [
  { pattern = \"$VIEWER_HOST\", custom_domain = true },
  { pattern = \"$STREAMER_HOST\", custom_domain = true },
]"
python3 - "$routes" "$users" <<'PY' >wrangler.toml
import os, sys
routes, users = sys.argv[1], sys.argv[2]
env = os.environ
s = open("wrangler.toml.template").read()
vals = {
    "@ROUTES@": routes,
    "@TEAM_DOMAIN@": f"https://{env['CF_TEAM']}.cloudflareaccess.com",
    "@VIEWER_HOST@": env["VIEWER_HOST"],
    "@STREAMER_HOST@": env["STREAMER_HOST"],
    "@VIEWER_AUD@": env["VIEWER_AUD"],
    "@STREAMER_AUD@": env["STREAMER_AUD"],
    "@REALTIME_APP_ID@": env["REALTIME_APP_ID"],
    "@ALLOWED_USERS@": users,
}
for k, v in vals.items():
    s = s.replace(k, v)
import re
assert not re.search(r"@[A-Z_]+@", s), "unfilled placeholder"
print(s, end="")
PY
say "Checking the config binds nothing billable"
check_bindings wrangler.toml
say "Deploying"
wr deploy

# Always uploaded, so a replaced token (new Realtime app) takes effect on deploy.
say "Uploading the Realtime app token as a Worker secret"
tr -d '[:space:]' <"$TOKEN_FILE" | wr secret put REALTIME_APP_TOKEN >/dev/null

cat <<EOF

Deployed.
  Go live:  https://$STREAMER_HOST
  Watch:    https://$VIEWER_HOST
EOF
