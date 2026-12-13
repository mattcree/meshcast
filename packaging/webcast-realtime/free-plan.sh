# shellcheck shell=bash
# Money guards, sourced by deploy.sh and spike/deploy.sh. Both fail closed.
#
# The only spend limit that is really a hard cap is the Workers Free plan: over
# a limit, requests fail; nothing is metered. Cloudflare's spending limits exist
# only for paid accounts and are "not a hard cap" (open WebSockets keep going).
# So a deploy is refused unless:
#
#   check_free_plan     the account has no paid or usage-billed subscription
#                       (Workers Paid is $5/month, so it shows up here). Needs
#                       "Account · Billing: Read" on the scoped token.
#   check_bindings F    the rendered wrangler config F binds nothing billable
#                       (only Durable Objects, vars and routes, and no Realtime)
#                       and opens no side door past Access: workers_dev and
#                       preview_urls must both be set to false. The key-gated
#                       spike passes --allow-workers-dev as a second argument.
#
# Callers set CF_TOKEN_FILE and ACCOUNT_ID, and define die and say.

check_free_plan() {
	local body
	body=$(curl -sS -H @<(printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' <"$CF_TOKEN_FILE")") \
		"https://api.cloudflare.com/client/v4/accounts/$ACCOUNT_ID/subscriptions?per_page=50") ||
		die "could not read the account's subscriptions"
	if ! jq -e '.success == true' <<<"$body" >/dev/null; then
		die "cannot read the account's subscriptions ($(jq -r '[.errors[]?.message] | join("; ")' <<<"$body")).
       Add 'Account · Billing: Read' to the token in $CF_TOKEN_FILE. Deploy refused:
       without it there is no proof the account is still on Workers Free."
	fi
	jq -e '(.result_info.total_count // 0) <= 50' <<<"$body" >/dev/null || die "more than 50 subscriptions; check by hand"

	# Every subscription that is not over, one line each, for the record.
	say "Account subscriptions:"
	jq -r '.result[] | select(.state != "Cancelled" and .state != "Expired") |
		"      \(.rate_plan.public_name // .rate_plan.id // "?") [\(.state)] \(.price // 0) \(.currency // "") \(.frequency // "")"' <<<"$body"

	# Refuse a price above zero, any component that bills by usage (Cloudflare
	# lists those with no price at all: seen on the Realtime subscription,
	# 2026-12-13), a priced component that is switched on, or a "paid" plan id.
	#
	# One exception, warned about: a $0 subscription for a product other than
	# Workers that is already cancelled for the end of its period (the
	# Realtime subscription, cancelled 2026-12-13, runs to 2026-12-25). This
	# Worker cannot use such a product (check_bindings), and the scoped token
	# cannot create one. Workers Paid is never excepted: until its period ends
	# the account would still bill Workers usage.
	local billable='select(.state != "Cancelled" and .state != "Expired") |
		select((.price // 0) > 0
			or ((.rate_plan.id // "") | test("paid|payg|workers"; "i"))
			or any(.component_values[]?; .kind == "usage" or ((.price // 0) > 0 and (.value // 0) > 0)))'
	local ending='.cancel_at_period_end == true and (.price // 0) == 0
		and ((.rate_plan.id // "") + " " + (.rate_plan.public_name // "") | test("workers"; "i") | not)'
	local paid winding
	paid=$(jq -r ".result[] | $billable | select(($ending) | not) |
		(.rate_plan.public_name // .rate_plan.id // .id)" <<<"$body")
	winding=$(jq -r ".result[] | $billable | select($ending) |
		\"\\(.rate_plan.public_name // .rate_plan.id // .id), until \\(.current_period_end // \"?\")\"" <<<"$body")
	if [[ -n $winding ]]; then
		echo "warning: usage-billed subscriptions already cancelled, still active until their period ends:" >&2
		echo "         ${winding//$'\n'/$'\n'         }" >&2
	fi
	[[ -z $paid ]] || die "the account has paid or usage-billed subscriptions:
       ${paid//$'\n'/$'\n'       }
       This Worker is only safe on Workers Free. Deploy refused."
}

check_bindings() {
	local toml=$1 workers_dev=${2:-}
	python3 - "$toml" "$workers_dev" <<'PY' || die "$toml binds something that could cost money or skip Access (see above). Deploy refused."
import sys, tomllib
cfg = tomllib.load(open(sys.argv[1], "rb"))
allow_workers_dev = sys.argv[2] == "--allow-workers-dev"
bad = []
# Public side doors. wrangler treats a missing workers_dev as true, so both
# keys must be present and false. Only the key-gated spike may use workers.dev.
if cfg.get("preview_urls") is not False:
    bad.append("preview_urls must be set to false (preview URLs skip Access)")
if cfg.get("workers_dev") is not False and not allow_workers_dev:
    bad.append("workers_dev must be set to false (a workers.dev URL skips Access)")
# Everything wrangler accepts that is not on this list (KV, R2, D1, AI, queues,
# services, browser, images, email, hyperdrive, vectorize, analytics, ...) is refused.
allowed = {"name", "main", "compatibility_date", "compatibility_flags", "workers_dev",
           "preview_urls", "routes", "build", "durable_objects", "migrations", "vars"}
bad += sorted(set(cfg) - allowed)
for b in cfg.get("durable_objects", {}).get("bindings", []):
    if set(b) - {"name", "class_name"}:
        bad.append(f"durable_objects binding {b.get('name')} points at another script")
# code_update_strategy is how the off switch makes rooms take new code at once.
if set(cfg.get("durable_objects", {})) - {"bindings", "code_update_strategy"}:
    bad.append("durable_objects has keys other than bindings and code_update_strategy")
# Cloudflare Realtime bills by usage even on the Free plan.
if any("REALTIME" in k.upper() for k in cfg.get("vars", {})):
    bad.append("vars name Cloudflare Realtime (usage-billed even on Free)")
for b in bad:
    print(f"error: not allowed: {b}", file=sys.stderr)
sys.exit(1 if bad else 0)
PY
}
