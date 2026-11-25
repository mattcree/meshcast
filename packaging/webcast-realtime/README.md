# webcast-realtime

Browser-only screen sharing for a small group of friends, with nothing to install and no server to run. The streamer opens a page in Chrome and clicks **Go live**; friends open a link and watch. Media goes through [Cloudflare Realtime SFU](https://developers.cloudflare.com/realtime/sfu/), so viewers never connect to the streamer.

This crate is the Cloudflare Worker in the middle (Rust, `workers-rs`). It is the only thing that holds the SFU credential, and it decides who may publish, who may watch, and when a stream must stop.

## How it is locked down

1. **Cloudflare Access** sits in front of both hostnames. Nobody reaches the Worker without logging in as someone in the Access policy.
2. **The Worker checks again.** It verifies the Access token itself (RS256 signature, team issuer, the hostname's own audience tag, expiry) and then checks the email against its own allowlist. The go-live hostname needs the `streamer` role.
3. **No side doors.** `workers_dev` and preview URLs are off, so the two custom domains are the only way in.
4. **The SFU token stays server-side** as a Worker secret. Browsers only ever get SDP.
5. **One list of people**: `../webcast/allowed-users.txt` feeds both the Access policies and the Worker's allowlist.

## Money safety

Realtime bills for data sent to viewers after a free 1,000 GB per month, and Cloudflare has no spend cap or usage API for it. So the Worker keeps its own ledger and stops streams itself.

| Limit | Value | Set in |
|---|---|---|
| Budget, rolling 31 days | 700 GB | `BUDGET_GB` |
| Assumed rate per viewer | 10 Mbit/s (real is 4 to 6) | `ACCOUNTING_MBPS` |
| Viewers at once | 6 | `MAX_VIEWERS` |
| Sessions per person | 2 | `MAX_SESSIONS_PER_EMAIL` |
| Longest stream | 240 minutes | `MAX_STREAM_MINUTES` |
| Missed heartbeats before cut-off | 60 s, checked every 30 s | `src/policy.rs` |

The ledger is deliberately pessimistic: every viewer slot is charged at the assumed rate from the moment it is reserved until the SFU confirms it closed. Streams are refused when the budget could not cover them and stopped before it runs out. All state lives in Durable Object storage, so a Worker restart or redeploy forgets nothing. If anything fails, it fails closed.

The values are in `wrangler.toml.template`; change them there and redeploy.

## Setup

You need a Cloudflare account with the domain on it, Zero Trust enabled (Free plan), and a Realtime SFU app. Add **One-time PIN** under Zero Trust, Integrations, Identity providers, so friends can log in with a code emailed to them and need no account of any kind.

1. In `../webcast/`, copy `webcast.env.example` to `webcast.env` and `allowed-users.example.txt` to `allowed-users.txt`. Set `VIEWER_HOST`, `STREAMER_HOST` and `REALTIME_APP_ID`, and list the people.
2. Create a scoped API token (permissions are listed in the header of `../webcast/cloudflare-sync.sh`) and save it to `~/.config/webcast/cloudflare-token`, mode 600.
3. Save the Realtime app's token to `~/.config/webcast/realtime-app-token`, mode 600.
4. Run `../webcast/cloudflare-sync.sh`. It creates the Access policies and apps and writes the team name and audience tags into `webcast.env`.
5. Run `./deploy.sh`.

`deploy.sh` runs `cargo fmt`, `clippy` and the tests and refuses to deploy if any fail. It uses only the scoped token, never a saved `wrangler login`.

To add or remove a person: edit `allowed-users.txt`, then run `cloudflare-sync.sh` and `deploy.sh` again.

## Turning it off

- **Off switch:** `./webcast-off.sh` detaches both hostnames. The pages and API stop existing, and any running stream is cut within about 90 seconds because its heartbeats stop arriving. `./deploy.sh` turns it back on.
- **Emergency:** if the Realtime app token may have leaked, delete the Realtime app in the Cloudflare dashboard (Realtime, then the SFU app). That ends every session and makes the token useless. Create a new app and redeploy to recover.

## Development

```bash
cargo test                                   # policy, ledger and token checks (native)
cargo clippy --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown -- -D warnings
REALTIME_APP_ID=<id> ./dev/dev.sh            # wrangler dev behind a fake Access, local only
```

`dev/dev.sh` serves `http://golive.localhost:9081` (streamer), `http://watch.localhost:9080` (viewer), `:9082` (a stranger) and `:9083` (a viewer token on the go-live host). Without a real app id everything except the SFU calls still works.

Layout: `src/policy.rs` is the pure state machine, `src/ledger.rs` the usage accounting, `src/access.rs` the token and allowlist checks, `src/glue.rs` the Worker and Durable Object (wasm only), `pages/` the two HTML pages.

## What has been verified

- Locally against the real SFU: publish and watch with sound, every refusal path, and server cut-off of a silent viewer and of a hung streamer.
- Deployed: unauthenticated requests of any kind are redirected to the Access login, the `workers.dev` address is off, a real Access login reaches both pages, and the off switch makes the Worker unreachable.
- Not yet: a real stream over the internet with friends, a viewer account refused on the go-live host in production, a budget stop with live media, and game audio from Chrome on Linux.
