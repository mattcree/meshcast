# Spike: Workers Free platform checks (steps 0 and 0b)

A throwaway Worker for step 0 of the Worker-relay design ("Webcast Relay Design", section 11). It settles the platform questions the design cannot answer from documentation, before any media code is written. It is not the webcast: it is deployed as `webcast-spike`, never touches the webcast hostnames, and is deleted afterwards.

| Gate | Question | Runner | No-go if |
|---|---|---|---|
| **G1** | Does a WebSocket upgrade carry an Access JWT the Worker can verify (header or cookie)? Does Access refuse an upgrade with no login? | the page on `SPIKE_HOST`, then `g1.mjs` | No JWT on a logged-in upgrade |
| **G2** | Can the room read each viewer's `bufferedAmount` on hibernatable sockets, and does it rise when a viewer stops reading behind Cloudflare's edge? | `g2.mjs` | It stays 0 for the stalled viewer |
| **G3** | Do incoming messages count 1:1 or 20:1 against the Free request pool? | `g3.mjs` | Run 12 December: **consistent with 20:1, not proven** (below); repeat at 2 million messages (design step 0b) |
| **G4** | What is the Free CPU limit per message, and what happens past it? What does a 1 MiB fan-out to 8 viewers really cost? | `g4.mjs`, then `analytics.sh cpu` | p99.9 CPU at 4 viewers above half the observed limit |
| also | `request.cf.country`; the subprotocol echo on a 101; whether a silent socket is cut by an edge idle timeout | `misc.mjs` | (informs the design) |
| also | Does a deploy with `--durable-objects-code-update-mode immediate` cut open sockets at once? | `redeploy-test.sh` | (informs the off switch) |
| also | Does detaching the custom domain cut an open socket? | `detach.sh` with the G1 page open | (informs the off switch) |

The room is plain JavaScript and uses the Hibernation API, as the real room will. If the real room ends up in Rust (design section 5, "Language of the room"), G4's CPU figures are a lower bound for it; the limits and behaviour are the platform's either way. The off-config rehearsal (deploying a pre-built `main` with no `[build]`) only means something for the Rust build, so it moves to step 1.

## Safety

- **Two ways in, both closed.** On workers.dev every route needs a random key (`~/.config/webcast/spike-key`, made by `deploy.sh`, mode 600) and anything else gets a 404 before a Durable Object runs. The one exception is `/g1/cross`, a static page with no Durable Object behind it. `SPIKE_HOST` (default `spike.<your domain>`) sits behind its own Access app with the go-live policy and the same email-code login. `access.sh` creates the app first; `deploy.sh` refuses to attach the hostname unless that app exists, and detaches it at once if the page answers without a login.
- **No bill.** `deploy.sh` refuses unless the account is on Workers Free and the config binds nothing billable (`../free-plan.sh`).
- **Daily pools.** All of it together uses a few thousand Durable Object requests (G3 used 135,000 at 20:1), about 300 MiB of your download (G4 fan-out 240 MiB, G2 about 50 MiB) and about 80 MiB of upload.
- **CPU breach.** G4 deliberately goes past the documented 30 s limit once. If Cloudflare resets the room, only the spike's room is affected.

## Run order

About 30 minutes, most of it waiting.

```bash
./access.sh                    # the spike's Access app on spike.<domain>
./deploy.sh                    # prints the workers.dev URL; checks every gate
URL=https://webcast-spike.<sub>.workers.dev

node misc.mjs --url $URL &     # 11 minutes; runs alongside the rest
node g2.mjs --url $URL         # about 1 minute
node g4.mjs --url $URL         # about 2 minutes, plus up to 35 s of burn
```

G1 needs you in a browser:

1. Open `https://spike.<domain>/` and log in with the emailed code. Section 1 shows the report the Worker made for the upgrade. Leave the tab open.
2. Click the cross-site link. It tries the same upgrade from workers.dev, another site.
3. Run `node g1.mjs --url $URL --spike-host spike.<domain>`. It tries upgrades with no login, a junk cookie and a junk header, then prints what the browser runs reported.
4. With the page still open, run `./detach.sh` and watch section 2 of the page: does the held socket close?

Then:

```bash
./deploy.sh                    # re-attaches the hostname
./redeploy-test.sh             # about 4 minutes
./analytics.sh cpu …           # the two commands g4.mjs printed, 5 minutes after it ran
./delete.sh                    # Worker, Durable Objects, custom domain, Access app, key
```

Every runner writes `results/<name>-<time>.jsonl` (git-ignored) and prints a summary.

## Reading the results

- **G1** passes when all three unauthenticated upgrades are refused (a redirect to the Access login, never a 101) and the logged-in same-origin report shows `jwt_header` or `jwt_cookie` with `verified: true`. The report also shows whether the browser sent the cookie at all (the Access cookie is `SameSite=Lax`), and the Origin and `Sec-Fetch-Site` the Worker will check. The cross-site page is expected to fail; if it connects, the Origin check in the design is the only thing stopping a cross-site page.
- **G2** passes when the stalled viewer's `bufferedAmount` passes 2 MiB. The slow viewer should rise and fall; the normal one should stay near 0. `ba_type` must be `number`.
- **G4**: the first burn level that fails is the limit, and its error text and close code are the breach behaviour. `bystander` shows whether the breach reset the room for every socket on it. For the fan-out, `analytics.sh cpu` gives p50 to p99.9 CPU per message; the design needs p99.9 at most half the observed limit.
- **misc**: `cf_country` present; `protocol` is `webcast.v1`; `closed` stays null for the whole idle period if there is no edge idle timeout.
- **redeploy-test**: `closed` within a few seconds of the deploy means the off switch's immediate deploy really cuts streams.

## Local check (no account)

```bash
cp wrangler.toml.template wrangler.toml   # then fill the @…@ values; SPIKE_HOST=localhost
printf 'SPIKE_KEY=%s\n' "$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')" > .dev.vars
npx wrangler@4.168.0 dev --port 9190
node g2.mjs --url http://127.0.0.1:9190 --key-file <file holding that key> --seconds 15
```

Locally (workerd 1.20261123.1, 13 December) G2 passed (stalled viewer 15 MiB, slow viewer 8.7 MiB, normal 0), the burn calibration matched within a few per cent (5, 50, 200 and 1,000 ms took 6, 51, 201 and 1,014 ms), the subprotocol was echoed, and the JWT check verified good header and cookie tokens and rejected wrong audience, issuer and expiry. Local runs prove the scripts, not the platform.

## Step 0b: the second spike

The same Worker, extended for the design's step 0b (section 11). Four questions:

| # | Question | Runner | Decides |
|---|---|---|---|
| **G3b** | How does Free count incoming WebSocket messages? | `g3.mjs` with the G3b options | `MSG_WEIGHT` |
| **D1 / R1** | Is a real-shaped room billed by handler time or wall time? Does it get reset? | `d1.mjs`, then `analytics.sh room` | `ROOM_HOURS_MAX`; the 2 % and 50 ms CPU targets |
| **AX** | Do requests that Access refuses use the account's Worker requests? | `ax.mjs`, then `analytics.sh workers` | Whether a stranger can use up the allowance without logging in |
| **G1c** | G1 in Chrome | the G1 page, then `g1.mjs` | Confirms the streamers' browser |

**G3b changed from the design.** The design pumped 2 million messages and passed if no probe failed. At 20:1 that is exactly 100,000, the whole allowance, so the run would fail at its own end even if 20:1 is right, and a pass would only bound the weight. Instead `g3.mjs` now pumps **until probes start failing**, up to 2.4 million, and stops two failures later. The weight is `100,000 / messages sent when failures began` (slightly high, because probes and upgrades count too). About 0.05 means 20:1; about 1 means raw counting; no failure at 2.4 million means at most 0.042, and the design uses 0.05.

### Cost

- **G3b uses up every Durable Object request on the account for the rest of that UTC day.** Only the spike uses Durable Objects (your site doesn't), so nothing else breaks. That's why D1 has to run on the day *before* G3b. Upload about 170 MB.
- **D1** downloads about **5.5 GB** in 15 minutes (8 viewers × 6 Mbit/s, about 48 Mbit/s) and uploads about 0.7 GB. If your connection can't take 50 Mbit/s down, run `--viewers 4` (about 24 Mbit/s); `d1.mjs` warns after 30 s if the viewers fall behind.
- **AX** sends 1,000 requests with no login and 200 with no key: at most 1,200 of the 100,000 Worker requests your account gets a day.
- Probes: about 1,000 Worker requests over the day.

### Run order

Day A (any evening, at least an hour before 00:00 UTC):

```bash
./access.sh && ./deploy.sh            # as in step 0; prints the workers.dev URL
URL=https://webcast-spike.<sub>.workers.dev
node ax.mjs --url $URL --spike-host spike.<domain>       # 2 minutes; keep the G1 page closed meanwhile
# G1c: open https://spike.<domain>/ in Chrome, log in, click the cross-site link, then:
node g1.mjs --url $URL --spike-host spike.<domain>
node d1.mjs --url $URL                # 15 minutes, about 5.5 GB down
# about 5 minutes later, the two commands ax.mjs and d1.mjs printed:
./analytics.sh workers <from> <to>
./analytics.sh room <object-id> <from> <to>
```

Then, before bed on day A, start G3b. It waits until 01:00 UTC, pumps for about 40 minutes, then probes every 5 minutes until 00:00 UTC. `systemd-inhibit` keeps the PC from sleeping:

```bash
systemd-inhibit --what=sleep:idle --why="webcast spike G3b" \
  node g3.mjs --url $URL --messages 2400000 --rate 1000 --pumps 4 --size 64 \
    --probe-every 10 --probe-after 300 --start 01:00 > results/g3b.out 2>&1 &
```

Day B: once `results/g3b.out` shows the pump stopped and some probes after it, you can stop it early (Ctrl+C or `kill`). The rest only checks the failures last until the reset. Then:

```bash
./analytics.sh                        # today's raw totals
./delete.sh                           # saves every day's analytics to results/ first, then deletes
```

`delete.sh` now saves the analytics itself (`./analytics.sh save`, one `results/analytics-<day>.json` per UTC day since the deploy, with per-object and five-minute detail) and refuses to delete if that fails, or within 10 minutes of the last run, because the analytics arrive late. `--without-analytics` is for emergencies only.

### Reading the results

- **G3b**: the summary's `weight_estimate` and `messages_when_failures_began`. The saved analytics' `doByFiveMinutes` shows when Cloudflare began answering with errors.
- **D1**: `active_fraction_of_window` from `analytics.sh room`. Well under 1 means handler-time billing: `ROOM_HOURS_MAX` can count active time, not wall time. Close to 1 means wall time, and the guard stays.
- **R1**: `resets` in `d1.mjs`'s summary (instance changes), and CPU per message p99 and p99.9 against the design's 50 ms; `cpu_fraction_of_window` against 2 %.
- **AX**: in the window, `webcast-spike` requests near 200 (the control) mean refused requests are free; near 1,200 means they count.
- **G1c**: as G1.

Local check (13 December, `wrangler dev`): D1 for 90 s with 8 viewers ran without resets or gaps for normal viewers. The alarm reported to the registry object (7 ms). The 2 Mbit/s viewer was held at about 2 MiB of backlog and moved to waiting for keyframes. It was never closed, because its backlog hovers around the limit; it gets a keyframe slideshow. G3b's four pumps held 1,000 messages a second and stopped two failed probes after the server was killed. AX's control requests got 404 from the Worker.

## Results, 13 December 2026: G1 and G2 pass, G3 and G4 need a second run

> **Corrected after an adversarial review (13 Dec).** Read these results with the review's corrections: G3 shows only that 135,000 messages were not blocked within 41 minutes, which rules out weights above about 0.74 with prompt enforcement but does not prove 20:1. The handler-time duration was seen only for the 1 KB pump room. The CPU-reset pattern below does not fit a simple "CPU per second" rule (the replacement instance ran 7.9 s and 32 s), so its trigger is unknown. The fan-out CPU figures come from one run of 30 messages. **The Cloudflare analytics behind several figures were not saved to `results/` before the spike was deleted and can no longer be re-checked**; the next run saves them first. The design's step 0b (G3 at 2 million messages, a real-shaped room for duration and resets, G1 in Chrome) settles what is open.

Run from 00:45 to 01:15 UTC against production (Workers Free, London). Firefox for the browser part.

| Gate | Result |
|---|---|
| **G1** Access JWT on upgrades | **Pass.** Upgrades with no cookie, a junk cookie or a junk header all got `302` to the Access login and never reached the Worker. A logged-in same-origin upgrade carried the JWT **both** as `Cf-Access-Jwt-Assertion` and as the `CF_Authorization` cookie (identical), and both verified: signature, issuer, the app's audience, expiry. `Origin` and `Sec-Fetch-Site: same-origin` arrived. The cross-site page (workers.dev to the spike host) failed with 1006 and never reached the Worker: the `SameSite=Lax` cookie is not sent on a cross-site WebSocket, so Access refuses it. |
| **G2** `bufferedAmount` | **Pass.** A number on hibernatable sockets, read from the room. At 1 MiB/s: the stalled viewer's backlog rose about 1 MiB a second (after about 4.7 MiB was absorbed by the edge and the kernel) until the room held it at the 16 MiB cap; the 2 Mbit/s viewer rose the same way; the normal viewer stayed at 0. |
| **G3** message counting | **Consistent with 20:1, not proven** (12 December, below). |
| **G4** CPU | **Pass**, with a finding. One message may use about 30 s of CPU: the 35 s burn was killed at 32.5 s (`exceededResources`, one `exceededCpu` error, every socket closed 1006). Bursts of 1.5 s and 7.9 s completed. **But a room is reset (every socket 1006, new instance) shortly after it has used roughly 0.5 to 1.5 s of CPU within a few seconds**, reproducibly: one "1 s" burn, one "500 ms" burn, or a third "200 ms" burn two seconds apart. Analytics do not label these as CPU errors; they show only as disconnects. Real fan-out, 1 MiB to 8 viewers: **p50 5.6 ms, p99 11.7 ms** CPU per message (about 0.7 ms per MiB sent). |
| Country | `request.cf.country` and `CF-IPCountry` both present (GB). |
| Subprotocol | The 101 carries `Sec-WebSocket-Protocol: webcast.v1` back to the client. |
| Idle timeout | None seen: a silent socket stayed open 11 minutes and still answered. |
| Immediate redeploy | **Cuts a busy room's sockets** (a message every 250 ms, like a stream) with 1006 about 9 s after the deploy began. A silent, hibernated socket survived and kept working. |
| Domain detach | The browser's socket **stayed open but went dead**: no reply to any ping for about 90 s after the detach (then the page was reloaded). Detaching alone does not tell a page its stream ended. |

Burn targets were calibrated on the owner's PC; production ran about 1.55 times slower, so the "1 s" burns used about 1.5 s of CPU (analytics). The room was plain JavaScript.

What this changes in the design:

- **G4 rule:** CPU per message is not the constraint; CPU per second in one room is. A 6 Mbit/s stream to 8 viewers costs about 4 ms of CPU a second (under 1 %); resets started at roughly 10 % sustained, so the margin is about 15 to 25 times. Keep any per-message work small and never let a room do bulk work (no re-encoding, no crypto) in a handler.
- **Off switch:** the immediate deploy really cuts live streams. Detaching the domains does not end them visibly; it only stops traffic. Keep "deploy in OFF mode first, detach second".
- **G1:** check the JWT on the upgrade (header, falling back to the cookie) and the exact Origin; both are available. Tickets in `Sec-WebSocket-Protocol` work.
- **G2:** the room-side backpressure design stands; no credit flow control is needed.

Operational notes: the report store in the room is memory only and is cleared when the room is idle, so run `g1.mjs` straight after the browser part. `deploy.sh` now resolves `SPIKE_HOST` through 1.1.1.1: the first run looked the new hostname up through this PC's resolver before its record existed, which cached "no such host" here for 30 minutes (the SOA minimum).

The spike Worker, its Durable Objects, the custom domain, its DNS record, the Access app and the key were deleted at 01:16 UTC.

## G3 method

`g3.mjs` pumps 135,000 1 KB messages into one Durable Object and, every 30 s until 00:00 UTC, makes a fresh Durable Object request and a fresh upgrade. Raw counting shows up as those probes failing once the day's requests pass 100,000. A pump that keeps going proves nothing on its own; the probes are the evidence, together with `analytics.sh` showing more than 100,000 raw requests for the day.

## Result, 12 December 2026: consistent with 20:1 (not proven)

Run from 23:13 to 00:00 UTC, at 300 messages a second rather than 150, so it fitted before the daily reset.

| | |
|---|---|
| Messages pumped (1 KB each, Hibernation API) | 135,000, all counted by the room, socket closed normally |
| Pump crossed 100,000 | 23:18:51 UTC |
| Probes (fresh Durable Object request + fresh upgrade, every 30 s) | **94 of 94 succeeded**, the last at 23:59:47, 41 minutes after the crossing. Mean 110 ms (request) and 202 ms (upgrade) |
| Cloudflare analytics, Durable Object requests that day | **135,376**, all `success`. Each incoming message appears as one request. The periodic `inboundWebsocketMsgCount` field stayed 0 |
| Duration | 6.4 s active time for 7.5 minutes of pumping, about 0.8 GB-s: handler time, not wall clock |
| CPU | 3.1 s in total, about 0.02 ms per message |

This met the rule written beforehand (no probe failed and analytics showed more than 100,000 raw requests), but the review showed that rule was too weak: at 20:1 the run counted only about 6,750, so any weight below about 0.74 fits, as does raw counting enforced more than 41 minutes late. **`MSG_WEIGHT` stays 1.0 until a run of 2 million messages early in a UTC day.** Duration is billed by handler time with the Hibernation API, so the pessimistic `ROOM_HOURS_MAX` (22 wall-clock DO-hours) can be relaxed.

With the design's per-stream-hour table at 250 ms bundling and 20:1 counting, a stream costs about 1,700 requests an hour, mostly status polls, plus about 950 for each further concurrent stream. Under `QUOTA_SOFT` that is about 40 hours for one stream, or about 15 hours with four streams at once.

Caveats:

- Enforcement was only watched for 41 minutes after the crossing, not the planned three hours. If Cloudflare enforces with a longer lag, this would not show it.
- The test shows that 135,000 raw messages were not blocked. It does not show where the real ceiling is, or whether Free enforces the request limit promptly at all. The guard still counts every message at 0.05 and stops well under 100,000.
- Messages were 1 KB. Counting is per message, but real bundles (up to about 200 KB) will cost more CPU per message.

The Worker, its Durable Objects and the key were deleted at 00:01 UTC on 13 December. `delete.sh` now checks the deletion itself, because wrangler exits with an error after deleting (it cannot list KV namespaces with the scoped token).
