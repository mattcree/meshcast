#!/usr/bin/env bash
# What Cloudflare recorded for one UTC day (default: today), for every script on
# the account. Analytics show raw counts; the 20:1 ratio never appears here.
#
#   ./analytics.sh [YYYY-MM-DD]
#
# Incoming WebSocket messages show up as Durable Object requests (seen 2026-12-12);
# the periodic inbound-message counter stayed 0 with the Hibernation API.
cd "$(dirname "$0")"
. ./lib.sh

#   ./analytics.sh cpu <object-id> <from> <to>
#
# CPU per invocation (each WebSocket message is one) for one Durable Object in a
# time window, as g4.mjs prints it. Times are ISO, e.g. 2026-12-13T21:00:00Z.
if [[ ${1:-} == cpu ]]; then
	[[ ${2:-} =~ ^[0-9a-f]{64}$ ]] || die "object id must be 64 hex characters"
	ts_re='^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$'
	[[ ${3:-} =~ $ts_re && ${4:-} =~ $ts_re ]] || die "times must look like 2026-12-13T21:00:00Z"
	# shellcheck disable=SC2016 # GraphQL variables, not shell
	q='query($a:String!,$o:String!,$s:Time!,$e:Time!){viewer{accounts(filter:{accountTag:$a}){
	 g:durableObjectsInvocationsAdaptiveGroups(limit:20,filter:{objectId:$o,datetime_geq:$s,datetime_lt:$e}){
	  dimensions{status}
	  sum{requests errors wallTime}
	  quantiles{cpuTimeP50 cpuTimeP90 cpuTimeP99 cpuTimeP999 wallTimeP50 wallTimeP99}}}}}'
	jq -n --arg q "$q" --arg a "$ACCOUNT_ID" --arg o "$2" --arg s "$3" --arg e "$4" '{query:$q,variables:{a:$a,o:$o,s:$s,e:$e}}' |
		cf /graphql -H 'content-type: application/json' --data @- |
		jq 'if .errors then .errors else .data.viewer.accounts[0].g | map({
		  status: .dimensions.status, requests: .sum.requests, errors: .sum.errors,
		  cpu_ms: (.quantiles | {p50: (.cpuTimeP50/1000), p90: (.cpuTimeP90/1000), p99: (.cpuTimeP99/1000), p999: (.cpuTimeP999/1000)}),
		  wall_ms: (.quantiles | {p50: (.wallTimeP50/1000), p99: (.wallTimeP99/1000)})}) end'
	exit
fi

day=${1:-$(date -u +%F)}
[[ $day =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] || die "date must be YYYY-MM-DD"

# shellcheck disable=SC2016 # GraphQL variables, not shell
q='query($a:String!,$s:Time!,$e:Time!){viewer{accounts(filter:{accountTag:$a}){
 doInv:durableObjectsInvocationsAdaptiveGroups(limit:100,filter:{datetime_geq:$s,datetime_lt:$e}){dimensions{scriptName status} sum{requests errors}}
 doPer:durableObjectsPeriodicGroups(limit:100,filter:{datetime_geq:$s,datetime_lt:$e}){dimensions{namespaceId} sum{inboundWebsocketMsgCount outboundWebsocketMsgCount activeTime cpuTime exceededCpuErrors exceededMemoryErrors fatalInternalErrors}}
 workers:workersInvocationsAdaptive(limit:100,filter:{datetime_geq:$s,datetime_lt:$e}){dimensions{scriptName status} sum{requests errors}}
}}}'

end=$(date -u -d "$day + 1 day" +%F)
# A time range, not the date dimension: the date rollup lags by hours.
jq -n --arg q "$q" --arg a "$ACCOUNT_ID" --arg s "${day}T00:00:00Z" --arg e "${end}T00:00:00Z" \
	'{query:$q,variables:{a:$a,s:$s,e:$e}}' |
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
