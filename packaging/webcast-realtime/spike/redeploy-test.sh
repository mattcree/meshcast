#!/usr/bin/env bash
# Does a deploy with --durable-objects-code-update-mode immediate cut an open
# WebSocket at once? (The off switch relies on it.) Holds a silent socket and a
# busy one, redeploys the same code 30 s in, and reports whether each socket
# closed or its room was reset.
cd "$(dirname "$0")"
. ./lib.sh

url=$(spike_url)
mkdir -p results
# A silent socket (its room hibernates) and a busy one (a message every 250 ms,
# like a live stream, so its room never hibernates).
node misc.mjs --url "$url" --idle-min 4 --tag redeploy-silent >results/redeploy-silent.out 2>&1 &
silent=$!
node misc.mjs --url "$url" --idle-min 4 --busy-ms 250 --tag redeploy-busy >results/redeploy-busy.out 2>&1 &
busy=$!
sleep 30
start=$(date -u +%T)
say "Redeploying with immediate code update at $start UTC"
./deploy.sh --immediate >results/redeploy-deploy.out 2>&1 || {
	kill "$silent" "$busy" 2>/dev/null
	die "deploy failed; see results/redeploy-deploy.out"
}
say "Deploy finished at $(date -u +%T) UTC; waiting for the held socket"
wait "$silent" "$busy" || true
for kind in silent busy; do
	echo "-- $kind:"
	grep -E 'CLOSED|CHANGED' "results/redeploy-$kind.out" || true
	jq -c 'select(.ev == "summary") | {closed, alive_after_idle, instances, replies}' "$(find results -name "redeploy-$kind-*.jsonl" | sort | tail -1)"
done
