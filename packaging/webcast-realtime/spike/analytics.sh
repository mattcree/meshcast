#!/usr/bin/env bash
# What Cloudflare recorded. Analytics show raw counts; the 20:1 ratio never
# appears here. Data disappears when the Worker is deleted: `save` first
# (delete.sh does it for you).
#
#   ./analytics.sh [YYYY-MM-DD]                  one UTC day (default today), every script
#   ./analytics.sh cpu  <object-id> <from> <to>  CPU per invocation for one object (G4)
#   ./analytics.sh room <object-id> <from> <to>  active time, duration, CPU for one object (D1, R1)
#   ./analytics.sh workers <from> <to>           Worker requests per script and status (AX)
#   ./analytics.sh save                          every UTC day since the deploy → results/analytics-<day>.json
#
# Times are ISO, e.g. 2026-12-13T21:00:00Z. Incoming WebSocket messages show up
# as Durable Object requests (seen 2026-12-12); the periodic inbound-message
# counter stayed 0 with the Hibernation API.
cd "$(dirname "$0")" || exit
. ./lib.sh

ts_re='^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$'
check_window() { [[ ${1:-} =~ $ts_re && ${2:-} =~ $ts_re ]] || die "times must look like 2026-12-13T21:00:00Z"; }
check_object() { [[ ${1:-} =~ ^[0-9a-f]{64}$ ]] || die "object id must be 64 hex characters"; }

# gql QUERY JQ-ARGS... : runs QUERY with variables built by `jq -n JQ-ARGS... '$ARGS.named'`.
gql() {
	local q=$1
	shift
	jq -n --arg q "$q" "$@" '{query:$q,variables:$ARGS.named}' |
		cf /graphql -H 'content-type: application/json' --data @-
}

# shellcheck disable=SC2016 # GraphQL variables, not shell
case ${1:-} in
cpu)
	check_object "${2:-}"
	check_window "${3:-}" "${4:-}"
	q='query($a:String!,$o:String!,$s:Time!,$e:Time!){viewer{accounts(filter:{accountTag:$a}){
	 g:durableObjectsInvocationsAdaptiveGroups(limit:20,filter:{objectId:$o,datetime_geq:$s,datetime_lt:$e}){
	  dimensions{status type}
	  sum{requests errors wallTime}
	  quantiles{cpuTimeP50 cpuTimeP90 cpuTimeP99 cpuTimeP999 wallTimeP50 wallTimeP99}}}}}'
	gql "$q" --arg a "$ACCOUNT_ID" --arg o "$2" --arg s "$3" --arg e "$4" |
		jq 'if .errors then .errors else .data.viewer.accounts[0].g | map({
		  status: .dimensions.status, type: .dimensions.type, requests: .sum.requests, errors: .sum.errors,
		  cpu_ms: (.quantiles | {p50: (.cpuTimeP50/1000), p90: (.cpuTimeP90/1000), p99: (.cpuTimeP99/1000), p999: (.cpuTimeP999/1000)}),
		  wall_ms: (.quantiles | {p50: (.wallTimeP50/1000), p99: (.wallTimeP99/1000)})}) end'
	exit
	;;
room)
	check_object "${2:-}"
	check_window "${3:-}" "${4:-}"
	q='query($a:String!,$o:String!,$s:Time!,$e:Time!){viewer{accounts(filter:{accountTag:$a}){
	 per:durableObjectsPeriodicGroups(limit:10,filter:{objectId:$o,datetime_geq:$s,datetime_lt:$e}){
	  sum{activeTime cpuTime duration inboundWebsocketMsgCount outboundWebsocketMsgCount subrequests rowsWritten exceededCpuErrors exceededMemoryErrors fatalInternalErrors}}
	 mem:durableObjectsPeriodicGroups(limit:50,filter:{objectId:$o,datetime_geq:$s,datetime_lt:$e},orderBy:[actorMemoryMb_DESC]){
	  dimensions{actorMemoryMb}}
	 inv:durableObjectsInvocationsAdaptiveGroups(limit:20,filter:{objectId:$o,datetime_geq:$s,datetime_lt:$e}){
	  dimensions{status type}
	  sum{requests errors wallTime}
	  quantiles{cpuTimeP50 cpuTimeP99 cpuTimeP999}}}}}'
	gql "$q" --arg a "$ACCOUNT_ID" --arg o "$2" --arg s "$3" --arg e "$4" |
		jq --arg s "$3" --arg e "$4" 'if .errors then .errors else .data.viewer.accounts[0] as $x |
		  (($e | fromdateiso8601) - ($s | fromdateiso8601)) as $win |
		  ($x.per | map(.sum)) as $p |
		  {
		    window_s: $win,
		    active_time_s: (($p | map(.activeTime) | add // 0) / 1e6),
		    active_fraction_of_window: (($p | map(.activeTime) | add // 0) / 1e6 / $win),
		    duration_raw: ($p | map(.duration) | add // 0),
		    cpu_ms: (($p | map(.cpuTime) | add // 0) / 1000),
		    cpu_fraction_of_window: (($p | map(.cpuTime) | add // 0) / 1e6 / $win),
		    rows_written: ($p | map(.rowsWritten) | add // 0),
		    subrequests: ($p | map(.subrequests) | add // 0),
		    errors: ($p | map(.exceededCpuErrors + .exceededMemoryErrors + .fatalInternalErrors) | add // 0),
		    max_memory_mb: ([$x.mem[].dimensions.actorMemoryMb] | max),
		    invocations: ($x.inv | map({status: .dimensions.status, type: .dimensions.type, requests: .sum.requests, errors: .sum.errors,
		      cpu_ms: (.quantiles | {p50: (.cpuTimeP50/1000), p99: (.cpuTimeP99/1000), p999: (.cpuTimeP999/1000)})}))
		  } end'
	exit
	;;
workers)
	check_window "${2:-}" "${3:-}"
	q='query($a:String!,$s:Time!,$e:Time!){viewer{accounts(filter:{accountTag:$a}){
	 w:workersInvocationsAdaptive(limit:100,filter:{datetime_geq:$s,datetime_lt:$e}){dimensions{scriptName status} sum{requests errors}}}}}'
	gql "$q" --arg a "$ACCOUNT_ID" --arg s "$2" --arg e "$3" |
		jq 'if .errors then .errors else .data.viewer.accounts[0].w | map({script: .dimensions.scriptName, status: .dimensions.status, requests: .sum.requests}) end'
	exit
	;;
esac

# shellcheck disable=SC2016 # GraphQL variables, not shell
day_query='query($a:String!,$s:Time!,$e:Time!){viewer{accounts(filter:{accountTag:$a}){
 doInv:durableObjectsInvocationsAdaptiveGroups(limit:100,filter:{datetime_geq:$s,datetime_lt:$e}){dimensions{scriptName status} sum{requests errors}}
 doPer:durableObjectsPeriodicGroups(limit:100,filter:{datetime_geq:$s,datetime_lt:$e}){dimensions{namespaceId} sum{inboundWebsocketMsgCount outboundWebsocketMsgCount activeTime cpuTime exceededCpuErrors exceededMemoryErrors fatalInternalErrors}}
 workers:workersInvocationsAdaptive(limit:100,filter:{datetime_geq:$s,datetime_lt:$e}){dimensions{scriptName status} sum{requests errors}}
}}}'
# shellcheck disable=SC2016
day_summary='
  .data.viewer.accounts[0] as $x |
  {
    day: $d,
    durable_object_requests: ($x.doInv | map({script: .dimensions.scriptName, status: .dimensions.status, requests: .sum.requests})),
    durable_object_requests_total: ($x.doInv | map(.sum.requests) | add // 0),
    websocket_messages_in: ($x.doPer | map(.sum.inboundWebsocketMsgCount) | add // 0),
    websocket_messages_out: ($x.doPer | map(.sum.outboundWebsocketMsgCount) | add // 0),
    active_time_gb_s: (($x.doPer | map(.sum.activeTime) | add // 0) / 1e6 * 0.128 | floor),
    cpu_ms: (($x.doPer | map(.sum.cpuTime) | add // 0) / 1000 | floor),
    do_errors: ($x.doPer | map(.sum.exceededCpuErrors + .sum.exceededMemoryErrors + .sum.fatalInternalErrors) | add // 0),
    worker_requests: ($x.workers | map({script: .dimensions.scriptName, status: .dimensions.status, requests: .sum.requests}))
  }'

if [[ ${1:-} == save ]]; then
	marker=results/.deployed-at
	[[ -s $marker ]] || die "no $marker: deploy.sh writes it; nothing to save"
	first=$(cut -c1-10 "$marker")
	[[ $first =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] || die "bad $marker"
	# Per object and per five minutes: enough to find the G3b failure point,
	# the D1 room's active time and CPU, and any resets, after the Worker is gone.
	# shellcheck disable=SC2016 # GraphQL variables, not shell
	detail_query='query($a:String!,$s:Time!,$e:Time!){viewer{accounts(filter:{accountTag:$a}){
	 byObject:durableObjectsInvocationsAdaptiveGroups(limit:1000,filter:{datetime_geq:$s,datetime_lt:$e}){
	  dimensions{objectId type status} sum{requests errors wallTime} quantiles{cpuTimeP50 cpuTimeP99 cpuTimeP999}}
	 periodicByObject:durableObjectsPeriodicGroups(limit:1000,filter:{datetime_geq:$s,datetime_lt:$e}){
	  dimensions{objectId} sum{activeTime cpuTime duration inboundWebsocketMsgCount outboundWebsocketMsgCount subrequests rowsWritten exceededCpuErrors exceededMemoryErrors fatalInternalErrors}}
	 doByFiveMinutes:durableObjectsInvocationsAdaptiveGroups(limit:1000,filter:{datetime_geq:$s,datetime_lt:$e},orderBy:[datetimeFiveMinutes_ASC]){
	  dimensions{datetimeFiveMinutes status} sum{requests errors}}
	 workersByFiveMinutes:workersInvocationsAdaptive(limit:1000,filter:{datetime_geq:$s,datetime_lt:$e},orderBy:[datetimeFiveMinutes_ASC]){
	  dimensions{datetimeFiveMinutes scriptName status} sum{requests errors}}
	}}}'
	day=$first
	today=$(date -u +%F)
	while [[ $day < $today || $day == "$today" ]]; do
		next=$(date -u -d "$day + 1 day" +%F)
		out=results/analytics-$day.json
		summary=$(gql "$day_query" --arg a "$ACCOUNT_ID" --arg s "${day}T00:00:00Z" --arg e "${next}T00:00:00Z")
		detail=$(gql "$detail_query" --arg a "$ACCOUNT_ID" --arg s "${day}T00:00:00Z" --arg e "${next}T00:00:00Z")
		if jq -e '.errors' <<<"$summary" >/dev/null || jq -e '.errors' <<<"$detail" >/dev/null; then
			jq -c '.errors' <<<"$summary$detail" >&2
			die "analytics query failed for $day; nothing deleted"
		fi
		jq -n --arg d "$day" --arg saved "$(date -u +%FT%TZ)" --argjson s "$summary" --argjson x "$detail" \
			"{saved_at: \$saved, summary: (\$s | $day_summary), detail: \$x.data.viewer.accounts[0]}" >"$out.tmp"
		mv "$out.tmp" "$out"
		say "saved $out ($(jq '.summary.durable_object_requests_total' "$out") Durable Object requests)"
		day=$next
	done
	exit
fi

day=${1:-$(date -u +%F)}
[[ $day =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] || die "date must be YYYY-MM-DD"
end=$(date -u -d "$day + 1 day" +%F)
# A time range, not the date dimension: the date rollup lags by hours.
gql "$day_query" --arg a "$ACCOUNT_ID" --arg s "${day}T00:00:00Z" --arg e "${end}T00:00:00Z" |
	jq --arg d "$day" "if .errors then .errors else $day_summary end"
