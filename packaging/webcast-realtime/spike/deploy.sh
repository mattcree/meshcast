#!/usr/bin/env bash
# Deploy the throwaway spike Worker ("webcast-spike"): workers.dev gated by a key,
# plus SPIKE_HOST behind the spike's own Access app (run ./access.sh first).
# Generates the gate key in ~/.config/webcast/spike-key on first run (mode 600,
# never printed) and uploads it as the SPIKE_KEY secret. Undo with ./delete.sh.
#
#   ./deploy.sh                 deploy and check every gate
#   ./deploy.sh --immediate     same, with --durable-objects-code-update-mode immediate
#                               (redeploy-test.sh uses it)
cd "$(dirname "$0")"
. ./lib.sh

# shellcheck source=../free-plan.sh
. ../free-plan.sh
say "Checking the account is on the free plan"
check_free_plan

# The custom hostname goes up only behind its Access app, and only that app's.
[[ -f $SPIKE_ENV ]] || die "no $SPIKE_ENV: run ./access.sh first"
# shellcheck disable=SC1090
. "./$SPIKE_ENV"
live_aud=$(cfapi GET "/accounts/$ACCOUNT_ID/access/apps?per_page=100" | jq -r --arg d "$SPIKE_HOST" '.[] | select(.domain == $d) | .aud' | head -n1)
[[ -n $live_aud && $live_aud == "${SPIKE_AUD:-}" ]] || die "no Access app for $SPIKE_HOST matching $SPIKE_ENV: run ./access.sh"

if [[ ! -s $KEY_FILE ]]; then
	say "Generating the spike key in $KEY_FILE"
	head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' >"$KEY_FILE"
	chmod 600 "$KEY_FILE"
fi
[[ $(stat -c %a "$KEY_FILE") == 600 ]] || die "$KEY_FILE must be mode 600"

url=$(spike_url)
routes="routes = [ { pattern = \"$SPIKE_HOST\", custom_domain = true } ]"
python3 - "$routes" "$SPIKE_HOST" "$TEAM_DOMAIN" "$SPIKE_AUD" "$url/g1/cross" <<'PY' >wrangler.toml
import re, sys
routes, host, team, aud, cross = sys.argv[1:]
s = open("wrangler.toml.template").read()
for k, v in {"@ROUTES@": routes, "@SPIKE_HOST@": host, "@TEAM_DOMAIN@": team, "@SPIKE_AUD@": aud, "@CROSS_URL@": cross}.items():
    s = s.replace(k, v)
assert not re.search(r"@[A-Z_]+@", s), "unfilled placeholder"
print(s, end="")
PY
check_bindings wrangler.toml --allow-workers-dev

say "Deploying $NAME"
if [[ ${1:-} == --immediate ]]; then
	wr deploy --durable-objects-code-update-mode immediate
else
	wr deploy
fi
# The first deploy of a run marks the day analytics.sh save starts from.
mkdir -p results
[[ -s results/.deployed-at ]] || date -u +%FT%TZ >results/.deployed-at
say "Uploading the spike key as a Worker secret"
tr -d '[:space:]' <"$KEY_FILE" | wr secret put SPIKE_KEY >/dev/null

say "Checking the gates"
code=$(curl -s -o /dev/null -w '%{http_code}' "$url/probe")
[[ $code == 404 ]] || die "unkeyed workers.dev request got $code, expected 404"
for _ in 1 2 3 4 5 6; do
	code=$(curl -s -o /dev/null -w '%{http_code}' -H @<(printf 'x-spike-key: %s\n' "$(tr -d '[:space:]' <"$KEY_FILE")") "$url/probe")
	[[ $code == 200 ]] && break
	sleep 5 # the secret takes a moment to reach the edge
done
[[ $code == 200 ]] || die "keyed probe got $code, expected 200"

# Without a login, SPIKE_HOST must answer with Access's redirect, never our page.
# A new custom domain can take a minute or two to get its certificate. Resolve
# it through 1.1.1.1, never this PC's resolver: asking that before the record
# exists caches "no such host" here (and in the browser) for 30 minutes.
resp=000
for _ in $(seq 24); do
	ip=$(dig +short @1.1.1.1 "$SPIKE_HOST" A | grep -E '^[0-9.]+$' | head -n1 || true)
	if [[ -n $ip ]]; then
		resp=$(curl -s -o /dev/null -w '%{http_code} %{redirect_url}' --resolve "$SPIKE_HOST:443:$ip" "https://$SPIKE_HOST/") || resp=000
		[[ $resp != 000* ]] && break
	fi
	sleep 5
done
read -r code redirect <<<"$resp"
if [[ $code == 200 ]]; then
	say "UNPROTECTED: https://$SPIKE_HOST/ answered 200 without a login. Detaching it now."
	./detach.sh
	die "Access is not protecting $SPIKE_HOST"
fi
[[ $code == 30? && $redirect == https://*.cloudflareaccess.com/* ]] ||
	echo "warning: https://$SPIKE_HOST/ answered $code (${redirect:-no redirect}); expected a redirect to the Access login" >&2

cat <<EOF

Deployed.
  workers.dev:  $url   (key-gated; for the node runners)
  G1 page:      https://$SPIKE_HOST/   (log in with your email code)
See README.md for the run order.
EOF
