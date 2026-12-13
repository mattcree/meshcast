#!/usr/bin/env bash
# Detach SPIKE_HOST from the spike Worker, the way webcast-off.sh detaches the
# real hostnames. With the G1 page open, this shows whether detaching cuts an
# open WebSocket. ./deploy.sh attaches it again.
cd "$(dirname "$0")"
. ./lib.sh

ids=$(cfapi GET "/accounts/$ACCOUNT_ID/workers/domains" |
	jq -r --arg h "$SPIKE_HOST" --arg s "$NAME" '.[] | select(.hostname == $h and .service == $s) | .id')
[[ -n $ids ]] || {
	say "$SPIKE_HOST is not attached to $NAME"
	exit 0
}
for id in $ids; do
	cfapi DELETE "/accounts/$ACCOUNT_ID/workers/domains/$id" >/dev/null
done
say "Detached $SPIKE_HOST at $(date -u +%T) UTC. Watch the held socket on the G1 page."
