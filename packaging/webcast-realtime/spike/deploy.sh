#!/usr/bin/env bash
# Deploy the throwaway G3 spike Worker ("webcast-spike", workers.dev only).
# Generates the gate key in ~/.config/webcast/spike-key on first run (mode 600,
# never printed) and uploads it as the SPIKE_KEY secret. Undo with ./delete.sh.
cd "$(dirname "$0")"
. ./lib.sh

if [[ ! -s $KEY_FILE ]]; then
	say "Generating the spike key in $KEY_FILE"
	head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' >"$KEY_FILE"
	chmod 600 "$KEY_FILE"
fi
[[ $(stat -c %a "$KEY_FILE") == 600 ]] || die "$KEY_FILE must be mode 600"

# shellcheck source=../free-plan.sh
. ../free-plan.sh
say "Checking the account is on the free plan"
check_free_plan

cp wrangler.toml.template wrangler.toml
check_bindings wrangler.toml
say "Deploying $NAME"
wr deploy
say "Uploading the spike key as a Worker secret"
tr -d '[:space:]' <"$KEY_FILE" | wr secret put SPIKE_KEY >/dev/null

url=$(spike_url)
say "Checking the gate"
code=$(curl -s -o /dev/null -w '%{http_code}' "$url/probe")
[[ $code == 404 ]] || die "unkeyed request got $code, expected 404"
for _ in 1 2 3 4 5 6; do
	code=$(curl -s -o /dev/null -w '%{http_code}' -H @<(printf 'x-spike-key: %s\n' "$(tr -d '[:space:]' <"$KEY_FILE")") "$url/probe")
	[[ $code == 200 ]] && break
	sleep 5 # the secret takes a moment to reach the edge
done
[[ $code == 200 ]] || die "keyed probe got $code, expected 200"

cat <<EOF

Deployed: $url
Run the test (from this directory):
  node g3.mjs --url $url --start 21:00
EOF
