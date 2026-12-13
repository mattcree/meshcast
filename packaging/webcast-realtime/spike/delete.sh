#!/usr/bin/env bash
# Delete everything the spike created: the Worker (and its Durable Objects and
# custom domain), the spike's Access app, and the spike key.
#
# Cloudflare's analytics for the spike go when the Worker goes, so this saves
# them to results/ first (./analytics.sh save) and stops if that fails. It also
# refuses within 10 minutes of the last run, because analytics arrive late.
#
#   ./delete.sh                      save analytics, then delete
#   ./delete.sh --now                skip the 10-minute wait (still saves)
#   ./delete.sh --without-analytics  emergency only: delete without saving
cd "$(dirname "$0")" || exit
. ./lib.sh

mode=${1:-}
case $mode in "" | --now | --without-analytics) ;; *) die "unknown option $mode" ;; esac

if [[ $mode != --without-analytics ]]; then
	latest=$(find results -maxdepth 1 -name '*.jsonl' -printf '%T@\n' 2>/dev/null | sort -n | tail -n1)
	if [[ -n $latest && $mode != --now ]]; then
		age=$(($(date +%s) - ${latest%.*}))
		((age >= 600)) || die "the last run wrote results $((age / 60)) min ago; analytics arrive late. Wait until 10 min have passed, or use --now"
	fi
	if [[ -s results/.deployed-at ]]; then
		say "Saving Cloudflare's analytics to results/ before deleting"
		./analytics.sh save || die "analytics not saved; nothing deleted"
	else
		say "No results/.deployed-at: nothing deployed by this run to save analytics for"
	fi
fi

[[ -f wrangler.toml ]] || cp wrangler.toml.template wrangler.toml
say "Deleting $NAME"
# wrangler deletes the Worker, then exits non-zero when it cannot list KV
# namespaces with the scoped token (seen 2026-12-13). Check the result ourselves.
wr delete --name "$NAME" --force || true
code=$(cf "/accounts/$ACCOUNT_ID/workers/scripts/$NAME/settings" -o /dev/null -w '%{http_code}' 2>/dev/null || true)
[[ $code == 404 ]] || die "$NAME still exists (HTTP $code); delete it in the dashboard"
./detach.sh # normally already gone with the Worker
./access.sh --delete
rm -f "$KEY_FILE" wrangler.toml results/.deployed-at
say "Deleted. Results stay in results/."
