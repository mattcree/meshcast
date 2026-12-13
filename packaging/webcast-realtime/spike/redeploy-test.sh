#!/usr/bin/env bash
# Does a deploy with --durable-objects-code-update-mode immediate cut an open
# WebSocket at once? (The off switch relies on it.) Holds a silent socket,
# redeploys the same code 30 s in, and reports when the socket closed.
cd "$(dirname "$0")"
. ./lib.sh

url=$(spike_url)
mkdir -p results
node misc.mjs --url "$url" --idle-min 3 --tag redeploy >results/redeploy.out 2>&1 &
holder=$!
sleep 30
start=$(date -u +%T)
say "Redeploying with immediate code update at $start UTC"
./deploy.sh --immediate >results/redeploy-deploy.out 2>&1 || {
	kill "$holder" 2>/dev/null
	die "deploy failed; see results/redeploy-deploy.out"
}
say "Deploy finished at $(date -u +%T) UTC; waiting for the held socket"
wait "$holder" || true
grep -E 'CLOSED|subprotocol|holding' results/redeploy.out || true
jq -c 'select(.ev == "summary") | {closed, alive_after_idle}' results/redeploy-*.jsonl | tail -1
