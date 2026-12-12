#!/usr/bin/env node
// G3 client: pump incoming WebSocket messages into one Durable Object and probe,
// every 30 s, whether fresh Durable Object requests and upgrades still succeed.
//
//   node g3.mjs --url https://webcast-spike.<sub>.workers.dev [options]
//
//   --messages N     pump this many messages (default 135000)
//   --rate R         messages per second (default 150)
//   --size B         bytes per message (default 1024)
//   --probe-every S  seconds between probes (default 30)
//   --start HH:MM    wait until this UTC time before pumping (probes start at once)
//   --until HH:MM    stop probing at this UTC time (default 00:00, the daily reset)
//   --key-file F     default ~/.config/webcast/spike-key
//
// Writes one JSON line per event to results/g3-<UTC date>.jsonl and prints a
// summary. Raw counting shows up as probes failing once the day's requests pass
// 100,000; 20:1 counting shows up as every probe succeeding.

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
const KEY = readFileSync(args["key-file"] || join(homedir(), ".config/webcast/spike-key"), "utf8").trim();
if (KEY.length < 32) throw new Error("spike key too short");
const WS_BASE = URL_BASE.replace(/^http/, "ws");
const HEADERS = { "x-spike-key": KEY };

// Next occurrence of HH:MM UTC (today, or tomorrow if already past).
function nextUtc(hhmm) {
  const [h, m] = hhmm.split(":").map(Number);
  const now = new Date();
  const t = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate(), h, m));
  if (t <= now) t.setUTCDate(t.getUTCDate() + 1);
  return t;
}
const UNTIL = nextUtc(args.until || "00:00");
const START = args.start ? nextUtc(args.start) : new Date();
if (START >= UNTIL) throw new Error("--start must be before --until");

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
const pump = { sent: 0, ack: 0, opens: 0, closes: [], crossed100k: null, done: false };
const payload = new Uint8Array(SIZE).map((_, i) => i & 0xff);

function openPump() {
  if (pump.done) return;
  pump.opens++;
  const ws = new WebSocket(`${WS_BASE}/pump`, { headers: HEADERS });
  ws.binaryType = "arraybuffer";
  let timer = null;
  ws.onopen = () => {
    say(`pump open (#${pump.opens}), ${pump.sent} sent so far`);
    log({ ev: "pump_open", n: pump.opens, sent: pump.sent });
    const tickMs = 20;
    const perTick = RATE * (tickMs / 1000);
    let owed = 0;
    timer = setInterval(() => {
      owed += perTick;
      while (owed >= 1 && pump.sent < MESSAGES) {
        if (ws.readyState !== WebSocket.OPEN || ws.bufferedAmount > 1 << 20) break;
        ws.send(payload);
        pump.sent++;
        owed--;
        if (pump.sent === 100000) {
          pump.crossed100k = new Date().toISOString();
          say("pump crossed 100,000 messages sent");
          log({ ev: "pump_100k" });
        }
      }
      if (owed > perTick * 50) owed = perTick * 50; // don't burst after a stall
      if (pump.sent >= MESSAGES) {
        clearInterval(timer);
        ws.send("stat");
        setTimeout(() => ws.close(1000, "done"), 5000);
      }
    }, tickMs);
  };
  ws.onmessage = (m) => {
    try {
      const j = JSON.parse(m.data);
      pump.ack = j.n;
      if (j.n % 10000 === 0 || j.up_s !== undefined) say(`pump: room has counted ${j.n}`);
      if (j.up_s !== undefined) log({ ev: "pump_stat", room_n: j.n, up_s: j.up_s, sent: pump.sent });
    } catch {
      /* ignore */
    }
  };
  ws.onerror = (e) => log({ ev: "pump_error", error: errText(e.error ?? e), sent: pump.sent });
  ws.onclose = (e) => {
    clearInterval(timer);
    const c = log({ ev: "pump_close", code: e.code, reason: e.reason, sent: pump.sent, room_n: pump.ack });
    pump.closes.push(c);
    say(`pump closed code=${e.code} reason="${e.reason}" sent=${pump.sent} room=${pump.ack}`);
    if (pump.sent >= MESSAGES) {
      pump.done = true;
      return;
    }
    if (Date.now() < UNTIL.getTime()) setTimeout(openPump, 30000); // each retry is also a datapoint
  };
}

// ---- probes --------------------------------------------------------------
const probes = { ok: 0, fail: 0, firstFail: null, lastOk: null };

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
    probes.lastOk = new Date().toISOString();
  } else {
    probes.fail++;
    if (!probes.firstFail) {
      probes.firstFail = new Date().toISOString();
      say(`FIRST PROBE FAILURE at pump_sent=${pump.sent}`);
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
say(`pump ${MESSAGES} x ${SIZE} B at ${RATE}/s from ${START.toISOString()}; probes every ${PROBE_S}s until ${UNTIL.toISOString()}`);

await probe();
const probeTimer = setInterval(probe, PROBE_S * 1000);
setTimeout(openPump, Math.max(0, START.getTime() - Date.now()));

await new Promise((r) => setTimeout(r, UNTIL.getTime() - Date.now()));
clearInterval(probeTimer);
const summary = log({
  ev: "summary",
  pump_sent: pump.sent,
  pump_room_count: pump.ack,
  pump_opens: pump.opens,
  pump_closes: pump.closes.map((c) => ({ t: c.t, code: c.code, reason: c.reason, sent: c.sent })),
  pump_crossed_100k: pump.crossed100k,
  probes_ok: probes.ok,
  probes_failed: probes.fail,
  first_probe_failure: probes.firstFail,
});
console.log(JSON.stringify(summary, null, 2));
console.log("Now run ./analytics.sh for the raw counts Cloudflare recorded today.");
process.exit(0);
