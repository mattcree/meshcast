#!/usr/bin/env node
// G3 client: pump incoming WebSocket messages into one Durable Object and probe,
// every 30 s, whether fresh Durable Object requests and upgrades still succeed.
//
//   node g3.mjs --url https://webcast-spike.<sub>.workers.dev [options]
//
//   --messages N     pump at most this many messages in total (default 135000)
//   --rate R         messages per second, all pumps together (default 150)
//   --pumps P        split the pumping over P sockets, each into its own Durable
//                    Object (default 1). One object near 1,000 messages a second
//                    is close to its own documented throughput limit.
//   --size B         bytes per message (default 1024)
//   --probe-every S  seconds between probes while pumping (default 30)
//   --probe-after S  seconds between probes once pumping has ended (default: --probe-every)
//   --stop-after-fails K  stop pumping after K probe failures in a row (default 2):
//                    the day's allowance is used, and more messages prove nothing
//   --start HH:MM    wait until this UTC time before pumping (probes start at once)
//   --until HH:MM    stop probing at this UTC time (default 00:00, the daily reset)
//   --key-file F     default ~/.config/webcast/spike-key
//
// Writes one JSON line per event to results/g3-<UTC date>.jsonl and prints a
// summary. A weight w shows up as probes failing once about 100,000 / w messages
// have been sent (raw counting: 100,000; 20:1: about 2,000,000, less what the
// probes themselves used). Step 0b (G3b) runs:
//   node g3.mjs --url $URL --messages 2400000 --rate 1000 --pumps 4 --size 64 \
//     --probe-every 10 --probe-after 300 --start 01:00

import { readFileSync, mkdirSync, appendFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const args = Object.fromEntries(
  process.argv.slice(2).reduce((acc, a, i, all) => {
    if (a.startsWith("--")) acc.push([a.slice(2), all[i + 1]]);
    return acc;
  }, []),
);
const URL_BASE = (args.url || process.env.SPIKE_URL || "").replace(/\/$/, "");
if (!/^https?:\/\/[^/]+$/.test(URL_BASE)) {
  console.error("usage: node g3.mjs --url https://webcast-spike.<sub>.workers.dev [options]");
  process.exit(2);
}
const MESSAGES = Number(args.messages ?? 135000);
const RATE = Number(args.rate ?? 150);
const SIZE = Number(args.size ?? 1024);
const PROBE_S = Number(args["probe-every"] ?? 30);
const PROBE_AFTER_S = Number(args["probe-after"] ?? PROBE_S);
const PUMPS = Math.max(1, Math.min(16, Number(args.pumps ?? 1)));
const STOP_AFTER_FAILS = Math.max(1, Number(args["stop-after-fails"] ?? 2));
const KEY = readFileSync(args["key-file"] || join(homedir(), ".config/webcast/spike-key"), "utf8").trim();
if (KEY.length < 32) throw new Error("spike key too short");
const WS_BASE = URL_BASE.replace(/^http/, "ws");
const HEADERS = { "x-spike-key": KEY };

// Next occurrence of HH:MM UTC after `after` (that day, or the next).
function nextUtc(hhmm, after = new Date()) {
  if (!/^\d{2}:\d{2}$/.test(hhmm)) throw new Error(`bad time ${hhmm}: use HH:MM (UTC)`);
  const [h, m] = hhmm.split(":").map(Number);
  const t = new Date(Date.UTC(after.getUTCFullYear(), after.getUTCMonth(), after.getUTCDate(), h, m));
  if (t <= after) t.setUTCDate(t.getUTCDate() + 1);
  return t;
}
// --start before midnight for a 01:00 run: the end is the first --until after the start.
const START = args.start ? nextUtc(args.start) : new Date();
const UNTIL = nextUtc(args.until || "00:00", START);

const here = dirname(fileURLToPath(import.meta.url));
mkdirSync(join(here, "results"), { recursive: true });
const LOG = join(here, "results", `g3-${new Date().toISOString().slice(0, 10)}.jsonl`);
function log(ev) {
  const line = { t: new Date().toISOString(), ...ev };
  appendFileSync(LOG, JSON.stringify(line) + "\n");
  return line;
}
const say = (s) => console.log(`${new Date().toISOString().slice(11, 19)}  ${s}`);

const errText = (e) => String(e?.cause?.message || e?.message || e);

// ---- pump --------------------------------------------------------------
// Totals over all pumps; each pump has its own room, so room counts add up.
const pump = { sent: 0, ack: 0, opens: 0, closes: [], crossed100k: null, crossed1m: null, done: false, stopped: null };
const roomCount = new Array(PUMPS).fill(0);
const payload = new Uint8Array(SIZE).map((_, i) => i & 0xff);
const PUMP_RUN = Math.floor(Math.random() * 2 ** 32).toString(16);

function sentMilestone() {
  if (pump.sent === 100000) {
    pump.crossed100k = new Date().toISOString();
    say("pump crossed 100,000 messages sent");
    log({ ev: "pump_100k" });
  }
  if (pump.sent % 100000 === 0 && pump.sent > 0) log({ ev: "pump_progress", sent: pump.sent });
  if (pump.sent === 1000000) pump.crossed1m = new Date().toISOString();
}

function stopPumps(why) {
  if (pump.done) return;
  pump.done = true;
  pump.stopped = { t: new Date().toISOString(), why, sent: pump.sent };
  log({ ev: "pump_stop", why, sent: pump.sent });
  say(`pumping stopped (${why}) at ${pump.sent} messages`);
}

function openPump(i) {
  if (pump.done) return;
  const openNo = ++pump.opens;
  const ws = new WebSocket(`${WS_BASE}/pump?run=${PUMP_RUN}${i.toString(16)}`, { headers: HEADERS });
  ws.binaryType = "arraybuffer";
  let timer = null;
  ws.onopen = () => {
    say(`pump ${i} open (#${openNo}), ${pump.sent} sent so far`);
    log({ ev: "pump_open", pump: i, n: openNo, sent: pump.sent });
    const tickMs = 20;
    const perTick = (RATE / PUMPS) * (tickMs / 1000);
    let owed = 0;
    timer = setInterval(() => {
      owed += perTick;
      while (owed >= 1 && pump.sent < MESSAGES && !pump.done) {
        if (ws.readyState !== WebSocket.OPEN || ws.bufferedAmount > 1 << 20) break;
        ws.send(payload);
        pump.sent++;
        owed--;
        sentMilestone();
      }
      if (owed > perTick * 50) owed = perTick * 50; // don't burst after a stall
      if (pump.sent >= MESSAGES || pump.done) {
        clearInterval(timer);
        if (pump.sent >= MESSAGES) stopPumps("all messages sent");
        try {
          ws.send("stat");
        } catch {
          /* closed */
        }
        setTimeout(() => ws.close(1000, "done"), 5000);
      }
    }, tickMs);
  };
  ws.onmessage = (m) => {
    try {
      const j = JSON.parse(m.data);
      roomCount[i] = j.n;
      pump.ack = roomCount.reduce((a, b) => a + b, 0);
      if (j.n % 50000 === 0 || j.up_s !== undefined) say(`pump ${i}: room has counted ${j.n} (all rooms ${pump.ack})`);
      if (j.up_s !== undefined) log({ ev: "pump_stat", pump: i, room_n: j.n, up_s: j.up_s, sent: pump.sent });
    } catch {
      /* ignore */
    }
  };
  ws.onerror = (e) => log({ ev: "pump_error", error: errText(e.error ?? e), sent: pump.sent });
  ws.onclose = (e) => {
    clearInterval(timer);
    const c = log({ ev: "pump_close", pump: i, code: e.code, reason: e.reason, sent: pump.sent, room_n: roomCount[i] });
    pump.closes.push(c);
    say(`pump ${i} closed code=${e.code} reason="${e.reason}" sent=${pump.sent} rooms=${pump.ack}`);
    if (pump.done) return;
    if (Date.now() < UNTIL.getTime()) setTimeout(() => openPump(i), 30000); // each retry is also a datapoint
  };
}

// ---- probes --------------------------------------------------------------
const probes = { ok: 0, fail: 0, firstFail: null, firstFailSent: null, lastOk: null, inARow: 0, streakSent: null, stopStreakSent: null };

async function probeHttp() {
  const t0 = Date.now();
  try {
    const r = await fetch(`${URL_BASE}/probe`, { headers: HEADERS, signal: AbortSignal.timeout(15000) });
    const body = (await r.text()).slice(0, 500);
    return { ok: r.status === 200, status: r.status, body, ms: Date.now() - t0 };
  } catch (e) {
    return { ok: false, error: errText(e), ms: Date.now() - t0 };
  }
}

function probeWs() {
  const t0 = Date.now();
  return new Promise((resolve) => {
    let settled = false;
    const done = (r) => {
      if (settled) return;
      settled = true;
      clearTimeout(to);
      try {
        ws.close(1000);
      } catch {
        /* ignore */
      }
      resolve({ ...r, ms: Date.now() - t0 });
    };
    const ws = new WebSocket(`${WS_BASE}/probews`, { headers: HEADERS });
    const to = setTimeout(() => done({ ok: false, error: "timeout" }), 15000);
    ws.onopen = () => ws.send("ping");
    ws.onmessage = (m) => done({ ok: true, reply: String(m.data).slice(0, 200) });
    ws.onerror = (e) => done({ ok: false, error: errText(e.error ?? e) });
    ws.onclose = (e) => done({ ok: false, error: `closed ${e.code} ${e.reason}` });
  });
}

async function probe() {
  const [http, ws] = await Promise.all([probeHttp(), probeWs()]);
  const ok = http.ok && ws.ok;
  log({ ev: "probe", ok, pump_sent: pump.sent, http, ws });
  if (ok) {
    probes.ok++;
    probes.inARow = 0;
    probes.lastOk = new Date().toISOString();
  } else {
    probes.fail++;
    probes.inARow++;
    if (probes.inARow === 1) probes.streakSent = pump.sent; // a lone blip is not the limit
    if (!probes.firstFail) {
      probes.firstFail = new Date().toISOString();
      probes.firstFailSent = pump.sent;
      say(`FIRST PROBE FAILURE at pump_sent=${pump.sent}`);
    }
    if (probes.inARow >= STOP_AFTER_FAILS && !pump.done && pump.sent > 0) {
      probes.stopStreakSent = probes.streakSent;
      stopPumps(`${probes.inARow} probe failures in a row`);
    }
  }
  say(
    `probe ${ok ? "ok  " : "FAIL"} http=${http.status ?? http.error} ws=${ws.ok ? "ok" : ws.error}` +
      `  pump sent=${pump.sent} room=${pump.ack}`,
  );
}

// ---- run -------------------------------------------------------------------
log({ ev: "start", url_host: new URL(URL_BASE).host, messages: MESSAGES, rate: RATE, size: SIZE, start: START, until: UNTIL });
say(`log: ${LOG}`);
say(
  `pump up to ${MESSAGES} x ${SIZE} B at ${RATE}/s over ${PUMPS} socket(s) from ${START.toISOString()}; ` +
    `probes every ${PROBE_S}s while pumping, every ${PROBE_AFTER_S}s after, until ${UNTIL.toISOString()}`,
);

// Probes: every PROBE_S until pumping has ended, then every PROBE_AFTER_S.
let probing = true;
(async () => {
  while (probing) {
    await probe();
    const wait = (pump.done ? PROBE_AFTER_S : PROBE_S) * 1000;
    await new Promise((r) => setTimeout(r, Math.min(wait, Math.max(0, UNTIL.getTime() - Date.now()))));
    if (Date.now() >= UNTIL.getTime()) probing = false;
  }
})();
setTimeout(() => {
  for (let i = 0; i < PUMPS; i++) openPump(i);
}, Math.max(0, START.getTime() - Date.now()));

await new Promise((r) => setTimeout(r, UNTIL.getTime() - Date.now()));
probing = false;
// The weight the run shows: the day's allowance divided by the messages sent
// when probes began to fail. Probes, upgrades and closes also count (a few
// hundred to a few thousand), so this slightly overstates the weight.
const failedAt = probes.stopStreakSent;
const weight = failedAt ? 100000 / failedAt : null;
const summary = log({
  ev: "summary",
  pump_sent: pump.sent,
  pump_room_count: pump.ack,
  pump_opens: pump.opens,
  pump_closes: pump.closes.map((c) => ({ t: c.t, pump: c.pump, code: c.code, reason: c.reason, sent: c.sent })),
  pump_crossed_100k: pump.crossed100k,
  pump_crossed_1m: pump.crossed1m,
  pump_stopped: pump.stopped,
  probes_ok: probes.ok,
  probes_failed: probes.fail,
  first_probe_failure: probes.firstFail,
  messages_at_first_failure: probes.firstFailSent,
  messages_when_failures_began: failedAt,
  weight_estimate: weight,
  weight_bound: weight ? null : pump.sent ? `below ${(100000 / pump.sent).toFixed(4)} (or not enforced within the run)` : null,
});
console.log(JSON.stringify(summary, null, 2));
console.log("Now run ./analytics.sh for the raw counts Cloudflare recorded today.");
process.exit(0);
