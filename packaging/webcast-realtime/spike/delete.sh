#!/usr/bin/env bash
# Delete everything the spike created: the Worker (and its Durable Objects and
# custom domain), the spike's Access app, and the spike key.
cd "$(dirname "$0")"
. ./lib.sh

[[ -f wrangler.toml ]] || cp wrangler.toml.template wrangler.toml
say "Deleting $NAME"
# wrangler deletes the Worker, then exits non-zero when it cannot list KV
# namespaces with the scoped token (seen 2026-12-13). Check the result ourselves.
wr delete --name "$NAME" --force || true
code=$(cf "/accounts/$ACCOUNT_ID/workers/scripts/$NAME/settings" -o /dev/null -w '%{http_code}' 2>/dev/null || true)
[[ $code == 404 ]] || die "$NAME still exists (HTTP $code); delete it in the dashboard"
./detach.sh # normally already gone with the Worker
./access.sh --delete
rm -f "$KEY_FILE" wrangler.toml
say "Deleted. Results stay in results/."
