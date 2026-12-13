# Spike: how Workers Free counts WebSocket messages (gate G3)

A throwaway test for step 0 of the Worker-relay design ("Webcast Relay Design", section 11, gate G3). It answers one question. On the Workers Free plan, does each incoming WebSocket message to a Durable Object count as one request against the 100,000-a-day pool, or as 1/20 of one, the ratio Cloudflare documents for billing?

At one message per 250 ms bundle, that is the difference between about 4 and about 11 stream-hours a day (design, section 6). Cloudflare's pricing page states the 20:1 ratio "for compute requests billing-only" and shows it only on the Paid plan row, so only a test settles it.

This Worker is not the webcast. It is deployed as `webcast-spike` on workers.dev, nothing is attached to the webcast domain, and every route needs a random key (`~/.config/webcast/spike-key`, made by `deploy.sh`, mode 600). Requests without the key get a 404 before any Durable Object runs. Delete it when done.

## What it does

`g3.mjs` runs on your PC:

- **Pump:** one WebSocket to one Durable Object, 135,000 messages of 1 KB at 150 a second (15 minutes, about 1.2 Mbit/s up). The room counts what it receives and reports back every 1,000. If the socket is cut it retries every 30 s, and each retry is logged.
- **Probes:** every 30 s, from launch until 00:00 UTC, a fresh request to a second Durable Object and a fresh WebSocket upgrade to a third. Each logs success, or the exact error text and time.

Everything goes to `results/g3-<date>.jsonl` (git-ignored), and a summary is printed at the end.

## Cost and risk

- Workers Free has no billing. Over a limit, Durable Object requests "may fail with an error" until 00:00 UTC.
- If counting is raw, the pool runs out about 11 minutes into the pump. From then until midnight **every Durable Object on the account fails**. Today that is only the switched-off `webcast` Worker. `mattcree-fyi` uses no Durable Objects and is not affected.
- Worker requests used: about 400 (probes). Duration: about 115 GB-s of the 13,000 a day.
- Starting at 21:00 UTC keeps any outage to three hours, late in the UTC day.

## Run it

```bash
./deploy.sh                                                       # prints the URL
nohup node g3.mjs --url https://webcast-spike.<sub>.workers.dev --start 21:00 > results/run.out 2>&1 &
```

Launch it a few minutes before 21:00 UTC. Probes start at once, the pump at 21:00, and the script exits at 00:00 UTC. The PC must stay awake and online until then. Then:

```bash
./analytics.sh 2026-MM-DD      # the UTC date of the run; read it after 00:00 UTC
./delete.sh                    # removes the Worker, its Durable Objects and the key
```

## Reading the result

| What you see | Meaning |
|---|---|
| Probes fail after the pump passes about 100,000 (`first_probe_failure` is set) | **Raw counting.** `MSG_WEIGHT` stays 1.0, so capacity is about 4 stream-hours a day at 250 ms bundling (design, section 6). The time from the pump crossing 100,000 to the first failure is the enforcement lag, which lowers `QUOTA_HARD`. |
| No probe fails **and** `analytics.sh` shows `raw_total_if_messages_count_1to1` above 100,000 for the day | **20:1 counting on Free.** `MSG_WEIGHT` becomes 0.05. |
| No probe fails, but the raw total is under 100,000 | Inconclusive (the messages were not all recorded). Run it again with more messages. |

A pump that keeps going proves nothing on its own: enforcement may apply only to new requests, or may lag. The probes are the evidence.

`analytics.sh` also shows whether messages appear as Durable Object invocations at all, and the GB-s for a busy room (handler time or wall clock). The design needs both numbers.

## Result, 12 December 2026: 20:1 on Free

Run from 23:13 to 00:00 UTC, at 300 messages a second rather than 150, so it fitted before the daily reset.

| | |
|---|---|
| Messages pumped (1 KB each, Hibernation API) | 135,000, all counted by the room, socket closed normally |
| Pump crossed 100,000 | 23:18:51 UTC |
| Probes (fresh Durable Object request + fresh upgrade, every 30 s) | **94 of 94 succeeded**, the last at 23:59:47, 41 minutes after the crossing. Mean 110 ms (request) and 202 ms (upgrade) |
| Cloudflare analytics, Durable Object requests that day | **135,376**, all `success`. Each incoming message appears as one request. The periodic `inboundWebsocketMsgCount` field stayed 0 |
| Duration | 6.4 s active time for 7.5 minutes of pumping, about 0.8 GB-s: handler time, not wall clock |
| CPU | 3.1 s in total, about 0.02 ms per message |

This meets the design's rule: no probe failed and analytics show more than 100,000 raw requests, so **`MSG_WEIGHT` = 0.05**. Duration is billed by handler time with the Hibernation API, so the pessimistic `ROOM_HOURS_MAX` (22 wall-clock DO-hours) can be relaxed.

With the design's per-stream-hour table at 250 ms bundling and 20:1 counting, a stream costs about 1,700 requests an hour, mostly status polls, plus about 950 for each further concurrent stream. Under `QUOTA_SOFT` that is about 40 hours for one stream, or about 15 hours with four streams at once.

Caveats:

- Enforcement was only watched for 41 minutes after the crossing, not the planned three hours. If Cloudflare enforces with a longer lag, this would not show it.
- The test shows that 135,000 raw messages were not blocked. It does not show where the real ceiling is, or whether Free enforces the request limit promptly at all. The guard still counts every message at 0.05 and stops well under 100,000.
- Messages were 1 KB. Counting is per message, but real bundles (up to about 200 KB) will cost more CPU per message.

The Worker, its Durable Objects and the key were deleted at 00:01 UTC on 13 December. `delete.sh` now checks the deletion itself, because wrangler exits with an error after deleting (it cannot list KV namespaces with the scoped token).
