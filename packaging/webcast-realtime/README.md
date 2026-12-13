# webcast-realtime

Browser-only screen sharing for a small group of friends, with nothing to install and no server to run. Anyone on the list opens a page in Chrome and clicks **Go live**; the others open the watch page, which shows every live stream as a tile, and press play on the ones they want. Media goes through [Cloudflare Realtime SFU](https://developers.cloudflare.com/realtime/sfu/), so viewers never connect to the streamer.

This crate is the Cloudflare Worker in the middle (Rust, `workers-rs`). It is the only thing that holds the SFU credential, and it decides who may publish, who may watch, and when a stream must stop.

## How it is locked down

1. **Cloudflare Access** sits in front of both hostnames. Nobody reaches the Worker without logging in as someone in the Access policy.
2. **The Worker checks again.** It verifies the Access token itself (RS256 signature, team issuer, the hostname's own audience tag, expiry) and then checks the email against its own allowlist. The go-live hostname needs the `streamer` role.
3. **No side doors.** `workers_dev` and preview URLs are off, so the two custom domains are the only way in.
4. **The SFU token stays server-side** as a Worker secret. Browsers only ever get SDP.
5. **One list of people**: `../webcast/allowed-users.txt` feeds both the Access policies and the Worker's allowlist.

## How watching works

Several people can be live at once, one stream each. The watch page shows a tile per stream with the streamer's latest screenshot (a small JPEG their page sends every 20 seconds) and their name, which is the part of their email before the `@`. Email addresses are never sent to other people's browsers.

Nothing is received until a viewer presses **Play** on a tile. Each playing tile is a *feed*: its own SFU session, reserved, charged and force-closed on its own. **Pause** ends the feed on the server; it does not just freeze the picture. A stream nobody is playing costs nothing.

## Money safety

Realtime bills for data sent to viewers after a free 1,000 GB per month, and Cloudflare has no spend cap or usage API for it. So the Worker keeps its own ledger and stops streams itself.

| Limit | Value | Set in |
|---|---|---|
| Budget, rolling 31 days | 700 GB | `BUDGET_GB` |
| Assumed rate per feed | 10 Mbit/s (real is 4 to 6) | `ACCOUNTING_MBPS` |
| Streams live at once | 4 | `MAX_STREAMS` |
| Feeds at once, all streams together | 12 | `MAX_FEEDS` |
| Feeds per person | 4 | `MAX_FEEDS_PER_PERSON` |
| Longest stream | 240 minutes | `MAX_STREAM_MINUTES` |
| Missed heartbeats before cut-off | 60 s, checked every 30 s | `src/policy.rs` |

The ledger is deliberately pessimistic: every feed is charged at the assumed rate from the moment it is reserved until the SFU confirms it closed. At that rate one feed uses 4.5 GB an hour, so the 700 GB budget is about 155 feed-hours in any 31 days: for example four people each watching one stream for 38 hours. Streams are refused when the budget could not cover them and stopped before it runs out. All state lives in Durable Object storage, so a Worker restart or redeploy forgets nothing. If anything fails, it fails closed.

Both pages also stop on their own if they cannot reach the Worker for a minute, which is when the Worker would cut them anyway.

A session the SFU will not close keeps being charged, but not for ever, or one stuck entry would eventually lock everyone out. If the SFU says the session is not connected, it is dropped after five minutes, but a viewer's feed only once the stream it was receiving has ended; until then it could still connect, so it stays charged. Any other failure is retried until two hours after the longest possible stream and then given up, with an error in the Worker's log. Calls to the SFU time out after ten seconds, so a stalled SFU cannot hold up the safety timer, and the timer schedules its next run before doing any work.

The values are in `wrangler.toml.template`; change them there and redeploy.

### Workers Free plan limits

The Worker stays on the free plan, which has daily caps (reset at 00:00 UTC): 100,000 requests and 100,000 storage rows written. Each open page makes three requests a minute, plus one per unplayed tile for its screenshot. A heavy evening (four streams, five watch pages, five hours) is roughly 26,000 requests and 13,000 writes. An idle watch page left open all day is about 4,300 requests and no writes.

If a cap were ever hit, requests or writes fail until the reset. The design intent is that this fails closed: heartbeats stop being recorded, so the pages stop themselves within a minute and the Worker's timer force-closes whatever is left. That has not been tested, and Cloudflare's documentation does not say how timers behave at the cap.

## Setup

You need a Cloudflare account with the domain on it, Zero Trust enabled (Free plan), and a Realtime SFU app. Add **One-time PIN** under Zero Trust, Integrations, Identity providers, so friends can log in with a code emailed to them and need no account of any kind.

1. In `../webcast/`, copy `webcast.env.example` to `webcast.env` and `allowed-users.example.txt` to `allowed-users.txt`. Set `VIEWER_HOST`, `STREAMER_HOST` and `REALTIME_APP_ID`, and list the people.
2. Create a scoped API token (permissions are listed in the header of `../webcast/cloudflare-sync.sh`) and save it to `~/.config/webcast/cloudflare-token`, mode 600.
3. Save the Realtime app's token to `~/.config/webcast/realtime-app-token`, mode 600.
4. Run `../webcast/cloudflare-sync.sh`. It creates the Access policies and apps and writes the team name and audience tags into `webcast.env`.
5. Run `./deploy.sh`.

`deploy.sh` runs `cargo fmt`, `clippy` and the tests and refuses to deploy if any fail. It also refuses unless the account is on Workers Free with no paid or usage-billed subscription, and unless the Worker binds nothing billable (`free-plan.sh`). That check reads the account's subscriptions, so the token needs Billing: Read. It refuses this Realtime build too, because Realtime bills by usage even on Free. It uses only the scoped token, never a saved `wrangler login`.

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

`dev/dev.sh` serves `http://golive.localhost:9081` (streamer), `http://watch.localhost:9080` (viewer), `:9082` (a stranger), `:9083` (a viewer token on the go-live host), `http://golive.localhost:9084` (a second streamer) and `http://watch.localhost:9085` (the first streamer watching). Without a real app id everything except the SFU calls still works.

Layout: `src/policy.rs` is the pure state machine, `src/ledger.rs` the usage accounting, `src/access.rs` the token and allowlist checks, `src/glue.rs` the Worker and Durable Object (wasm only), `pages/` the two HTML pages.

## What has been verified

- Locally against the real SFU: publish and watch with sound, every refusal path, and server cut-off of a silent viewer and of a hung streamer (single-stream version).
- Locally, after the review fixes: a stale tab no longer ends a stream restarted elsewhere, Stop while connecting leaves nothing running, a tile paused before its first frame can be played again, and the server cut-off still fires with nothing calling the Worker.
- Locally against the real SFU, with synthetic video: two streams at once in the grid, both playing side by side, pause freeing its slot on the server, one stream ending without disturbing the other, screenshots (also while the streamer's tab is in the background) and their refusal paths, playback with a (silent) audio track, and the server cutting a stream and its feed about 70 seconds after both pages lost contact, with nothing else calling the Worker.
- The upgrade from the single-stream version, against real local storage holding a live stream and viewer: the ledger carried over and both old sessions were closed.
- Deployed (single-stream version): unauthenticated requests of any kind are redirected to the Access login, the `workers.dev` address is off, a real Access login reaches both pages, and the off switch makes the Worker unreachable.
- Not yet: the multi-stream version deployed, a real stream over the internet with friends, a viewer-only account refused on the go-live host in production, a budget stop with live media, game audio from Chrome on Linux, and screenshots from a real screen capture (only a synthetic one so far).

## Known problems

- The "session not connected" give-up rule has unit tests but has not been seen end to end: the SFU answers that way for a session id it does not know, and none of the local tests produced one.
- If a stream's audio track carries no packets at all, the SFU refuses to hand it to viewers (`empty_track_error`) and Play fails with a server error. Seen locally with a synthetic audio source that never started. Whether real shared audio does this during silence is untested.
- Someone who is live with system audio shared and also plays a friend's tile with sound sends that friend's sound back out on their own stream; two people doing this to each other makes a loop. Mute the tiles you play while you are live.
