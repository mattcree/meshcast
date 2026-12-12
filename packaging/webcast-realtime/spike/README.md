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
