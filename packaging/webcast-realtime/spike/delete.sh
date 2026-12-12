#!/usr/bin/env bash
# Delete the spike Worker (and its Durable Objects) and the spike key.
cd "$(dirname "$0")"
. ./lib.sh

[[ -f wrangler.toml ]] || cp wrangler.toml.template wrangler.toml
say "Deleting $NAME"
wr delete --name "$NAME" --force
rm -f "$KEY_FILE" wrangler.toml
say "Deleted. Results stay in results/."
