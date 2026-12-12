#!/usr/bin/env bash
# What Cloudflare recorded for one UTC day (default: today), for every script on
# the account. Analytics show raw counts; the 20:1 ratio never appears here.
#
#   ./analytics.sh [YYYY-MM-DD]
#
# Durable Object "requests" vs "inbound WebSocket messages" shows whether
# messages are counted as invocations at all. Data can lag by a few minutes.
cd "$(dirname "$0")"
. ./lib.sh

day=${1:-$(date -u +%F)}
[[ $day =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] || die "date must be YYYY-MM-DD"

# shellcheck disable=SC2016 # GraphQL variables, not shell
q='query($a:String!,$d:Date!){viewer{accounts(filter:{accountTag:$a}){
 doInv:durableObjectsInvocationsAdaptiveGroups(limit:100,filter:{date:$d}){dimensions{scriptName status} sum{requests errors}}
 doPer:durableObjectsPeriodicGroups(limit:100,filter:{date:$d}){dimensions{namespaceId} sum{inboundWebsocketMsgCount outboundWebsocketMsgCount activeTime cpuTime exceededCpuErrors exceededMemoryErrors fatalInternalErrors}}
 workers:workersInvocationsAdaptive(limit:100,filter:{date:$d}){dimensions{scriptName status} sum{requests errors}}
}}}'

jq -n --arg q "$q" --arg a "$ACCOUNT_ID" --arg d "$day" '{query:$q,variables:{a:$a,d:$d}}' |
	cf /graphql -H 'content-type: application/json' --data @- |
	jq --arg d "$day" '
	  if .errors then .errors else
	  .data.viewer.accounts[0] as $x |
	  {
	    day: $d,
	    durable_object_requests: ($x.doInv | map({script: .dimensions.scriptName, status: .dimensions.status, requests: .sum.requests})),
	    durable_object_requests_total: ($x.doInv | map(.sum.requests) | add // 0),
	    websocket_messages_in: ($x.doPer | map(.sum.inboundWebsocketMsgCount) | add // 0),
	    websocket_messages_out: ($x.doPer | map(.sum.outboundWebsocketMsgCount) | add // 0),
	    raw_total_if_messages_count_1to1: (($x.doInv | map(.sum.requests) | add // 0) + ($x.doPer | map(.sum.inboundWebsocketMsgCount) | add // 0)),
	    active_time_gb_s: (($x.doPer | map(.sum.activeTime) | add // 0) / 1e6 * 0.128 | floor),
	    cpu_ms: (($x.doPer | map(.sum.cpuTime) | add // 0) / 1000 | floor),
	    do_errors: ($x.doPer | map(.sum.exceededCpuErrors + .sum.exceededMemoryErrors + .sum.fatalInternalErrors) | add // 0),
	    worker_requests: ($x.workers | map({script: .dimensions.scriptName, status: .dimensions.status, requests: .sum.requests}))
	  } end'
