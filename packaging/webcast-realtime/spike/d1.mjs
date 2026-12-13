#!/usr/bin/env node
// Step 0b, D1 and R1: a real-shaped stream room for duration and resets.
//
//   node d1.mjs --url https://webcast-spike.<sub>.workers.dev [options]
//
//   --minutes M      how long to stream (default 15)
//   --viewers N      viewers in total (default 8)
//   --slow K         how many of them read slowly (default 1)
//   --slow-kbs R     the slow viewers' read rate in KB/s (default 250, 2 Mbit/s)
//   --bundle-kb B    bundle size (default 190: about 6 Mbit/s at 4 a second)
//   --hz H           bundles a second (default 4, the design's 250 ms)
//   --key-every K    every Kth bundle is a KEY (default 8: a 2 s keyframe interval)
//   --thumb-every S  a 100 KB THUMB every S seconds (default 30)
//
// The publisher sends bundles of filler; the room applies the design's send rule
// (2 MiB backlog → wait for a KEY; 20 s over → close 4009), keeps the buffer since
// the latest KEY for joiners, and runs the 60 s alarm that reports to a registry
// object. Every socket reconnects 2 s after it closes, as a page would. The room
// reports once a second; a change of its instance id is a reset (R1).
//
// Bandwidth: N viewers × bundle-kb × hz down (default about 48 Mbit/s, about
// 5.5 GB over 15 minutes) and one stream up (about 6 Mbit/s). If the download
// can't keep up, every viewer looks slow and the run measures your link instead;
// the runner warns after 30 s.
//
// Afterwards (wait about 5 minutes for the analytics):
//   ./analytics.sh room <object-id> <from> <to>     the line printed at the end

import { parseArgs, logger, sleep, runId, rawWebSocket, errText } from "./common.mjs";

const usage = "usage: node d1.mjs --url https://webcast-spike.<sub>.workers.dev [--minutes 15] [--viewers 8] [--slow 1]";
const { args, wsBase, headers } = parseArgs(usage);
const MINUTES = Number(args.minutes ?? 15);
const VIEWERS = Number(args.viewers ?? 8);
const SLOW = Math.min(VIEWERS, Number(args.slow ?? 1));
const SLOW_BPS = Number(args["slow-kbs"] ?? 250) * 1000;
const BUNDLE = Number(args["bundle-kb"] ?? 190) * 1000;
const HZ = Number(args.hz ?? 4);
const KEY_EVERY = Number(args["key-every"] ?? 8);
const THUMB_S = Number(args["thumb-every"] ?? 30);
if (!(MINUTES > 0 && VIEWERS >= 0 && BUNDLE > 5 && HZ > 0 && KEY_EVERY >= 1)) {
  console.error(usage);
  process.exit(2);
}

const { log, say, file } = logger("d1");
const run = runId();
const q = `run=${run}`;
const t0 = Date.now();
const until = t0 + MINUTES * 60_000;
const running = () => Date.now() < until;
say(`log: ${file}`);
log({ ev: "start", run, minutes: MINUTES, viewers: VIEWERS, slow: SLOW, slow_bps: SLOW_BPS, bundle: BUNDLE, hz: HZ, key_every: KEY_EVERY });

// ---------------------------------------------------------------- viewers
// Each viewer counts bytes, bundles, KEYs, sequence gaps and closes. The room
// sends nothing but bundles to viewers.
const viewers = [];

function normalViewer(idx) {
  const v = { idx, kind: "normal", bytes: 0, bundles: 0, keys: 0, gaps: 0, lastSeq: null, opens: 0, closes: {}, firstKeyMs: [] };
  viewers.push(v);
  const connect = () => {
    if (!running()) return;
    v.opens++;
    const opened = Date.now();
    let sawKey = false;
    const ws = new WebSocket(`${wsBase}/d1/view?mode=normal&${q}`, { headers });
    ws.binaryType = "arraybuffer";
    ws.onmessage = (m) => {
      const b = new Uint8Array(m.data);
      v.bytes += b.byteLength;
      v.bundles++;
      const seq = new DataView(m.data).getUint32(1);
      if (b[0] & 1) {
        v.keys++;
        if (!sawKey) {
          sawKey = true;
          v.firstKeyMs.push(Date.now() - opened);
        }
      }
      if (v.lastSeq !== null && seq !== v.lastSeq + 1) v.gaps++;
      v.lastSeq = seq;
    };
    ws.onclose = (e) => {
      v.closes[e.code] = (v.closes[e.code] || 0) + 1;
      log({ ev: "viewer_close", idx, kind: v.kind, code: e.code, reason: e.reason, open_s: Math.round((Date.now() - opened) / 1000) });
      if (running()) setTimeout(connect, 2000);
    };
    v.ws = ws;
  };
  connect();
}

function slowViewer(idx) {
  const v = { idx, kind: "slow", bytes: 0, opens: 0, closes: {}, connectErrors: 0 };
  viewers.push(v);
  const connect = async () => {
    if (!running()) return;
    v.opens++;
    const opened = Date.now();
    let conn;
    try {
      conn = await rawWebSocket(`${wsBase}/d1/view?mode=slow&${q}`, headers);
      if (conn.status !== 101) throw new Error(conn.statusLine);
    } catch (e) {
      v.connectErrors++;
      log({ ev: "viewer_connect_error", idx, kind: "slow", error: errText(e) });
      if (running()) setTimeout(connect, 2000);
      return;
    }
    v.bytes += conn.early;
    // Pull at most SLOW_BPS/10 bytes every 100 ms: real TCP backpressure.
    const timer = setInterval(() => {
      let budget = SLOW_BPS / 10;
      while (budget > 0) {
        const n = Math.min(budget, conn.socket.readableLength);
        if (n === 0) {
          conn.socket.read(0);
          break;
        }
        const c = conn.socket.read(n);
        if (!c) break;
        v.bytes += c.length;
        budget -= c.length;
      }
    }, 100);
    conn.socket.once("close", () => {
      clearInterval(timer);
      // Raw frames are not parsed, so the close code is unknown here; the
      // room's own close counts (4009) are in its reports.
      v.closes.socket = (v.closes.socket || 0) + 1;
      log({ ev: "viewer_close", idx, kind: "slow", open_s: Math.round((Date.now() - opened) / 1000) });
      if (running()) setTimeout(connect, 2000);
    });
    conn.socket.on("error", () => {});
    v.conn = conn;
  };
  connect();
}

// ---------------------------------------------------------------- publisher
const pub = { opens: 0, closes: {}, sent: 0, sentBytes: 0, skipped: 0, seq: 0, objectId: null };
const insts = []; // [{inst, first, last}] in order seen
let lastReport = null;
let reports = 0;

function noteInst(inst) {
  const cur = insts[insts.length - 1];
  const now = new Date().toISOString();
  if (!cur || cur.inst !== inst) {
    insts.push({ inst, first: now, last: now });
    if (cur) {
      say(`ROOM RESET: instance ${cur.inst} → ${inst}`);
      log({ ev: "reset", from: cur.inst, to: inst });
    }
  } else cur.last = now;
}

const filler = new Uint8Array(BUNDLE);
for (let i = 0; i < filler.length; i++) filler[i] = (i * 2654435761) >>> 24; // not compressible-looking
const thumb = new Uint8Array(100_000);
thumb[0] = 2;

function connectPub() {
  return new Promise((resolve) => {
    if (!running()) return resolve(null);
    pub.opens++;
    const opened = Date.now();
    const ws = new WebSocket(`${wsBase}/d1/pub?${q}`, { headers });
    ws.binaryType = "arraybuffer";
    ws.onopen = () => {
      ws.send("hello");
      resolve(ws);
    };
    ws.onmessage = (m) => {
      const r = JSON.parse(m.data);
      if (r.id && !pub.objectId) {
        pub.objectId = r.id;
        log({ ev: "object", id: r.id });
      }
      noteInst(r.inst);
      if (r.views) {
        reports++;
        lastReport = r;
        log({ ev: "room", ...r });
      }
    };
    ws.onerror = () => {};
    ws.onclose = (e) => {
      pub.closes[e.code] = (pub.closes[e.code] || 0) + 1;
      log({ ev: "pub_close", code: e.code, reason: e.reason, open_s: Math.round((Date.now() - opened) / 1000) });
      say(`publisher closed ${e.code} ${e.reason}`);
      pub.ws = null;
      if (running()) setTimeout(async () => (pub.ws = await connectPub()), 2000);
      resolve(null);
    };
  });
}

// Viewers first, so the first KEY reaches them; then the publisher.
for (let i = 0; i < VIEWERS; i++) (i < SLOW ? slowViewer : normalViewer)(i);
await sleep(1500);
pub.ws = await connectPub();
if (!pub.ws) throw new Error("publisher could not connect");
say(`streaming ${MINUTES} min: ${HZ} bundles/s of ${(BUNDLE / 1000).toFixed(0)} KB to ${VIEWERS} viewers (${SLOW} slow)`);

// Publisher loop: a bundle every 1000/HZ ms, a THUMB every THUMB_S seconds.
let lastThumb = 0;
let warned = false;
let lastPrint = 0;
const tick = 1000 / HZ;
let next = Date.now();
while (running()) {
  next += tick;
  const ws = pub.ws;
  if (ws && ws.readyState === WebSocket.OPEN) {
    if (ws.bufferedAmount > 4 * BUNDLE) pub.skipped++; // our upload is behind: drop, as a real encoder would
    else {
      const key = pub.seq % KEY_EVERY === 0;
      filler[0] = key ? 1 : 0;
      new DataView(filler.buffer).setUint32(1, pub.seq);
      ws.send(filler);
      pub.sent++;
      pub.sentBytes += filler.byteLength;
      pub.seq++;
    }
    if (Date.now() - lastThumb >= THUMB_S * 1000) {
      lastThumb = Date.now();
      ws.send(thumb);
    }
  }
  const el = Date.now() - t0;
  if (!warned && el > 30_000) {
    warned = true;
    const want = (pub.sentBytes / el) * 0.9;
    const slowOnes = viewers.filter((v) => v.kind === "normal" && v.bytes / el < want);
    if (slowOnes.length) {
      say(`WARNING: ${slowOnes.length} normal viewer(s) are getting under 90% of the stream; your download may be the bottleneck`);
      log({ ev: "bandwidth_warning", slow_normals: slowOnes.length });
    }
  }
  if (Date.now() - lastPrint >= 10_000 && lastReport) {
    lastPrint = Date.now();
    const modes = lastReport.views.map((v) => `${v.q[0]}:${v.mode === "LIVE" ? "L" : "W"}${(v.ba / 1048576).toFixed(1)}`).join(" ");
    const down = viewers.reduce((a, v) => a + v.bytes, 0);
    say(
      `${Math.round(el / 1000)}s inst=${lastReport.inst} msgs=${lastReport.msgs} alarms=${lastReport.alarms} reg=${lastReport.reg_ok}/${lastReport.reg_fail}` +
        ` closes=${JSON.stringify(lastReport.closes)} | ${modes} | down ${(down / 1e9).toFixed(2)} GB, skipped ${pub.skipped}`,
    );
  }
  await sleep(Math.max(0, next - Date.now()));
}

// Wrap up: one last report, then close everything.
await sleep(2000);
const end = new Date();
const summary = log({
  ev: "summary",
  run,
  object_id: pub.objectId,
  wall_s: Math.round((end - t0) / 1000),
  from: new Date(t0).toISOString().slice(0, 19) + "Z",
  to: new Date(end.getTime() + 60_000).toISOString().slice(0, 19) + "Z",
  instances: insts,
  resets: Math.max(0, insts.length - 1),
  room_reports: reports,
  last_room_report: lastReport,
  publisher: { opens: pub.opens, closes: pub.closes, bundles: pub.sent, bytes: pub.sentBytes, skipped: pub.skipped },
  viewers: viewers.map(({ ws, conn, lastSeq, ...v }) => v), // eslint-disable-line no-unused-vars
  downloaded_gb: viewers.reduce((a, v) => a + v.bytes, 0) / 1e9,
});
console.log(JSON.stringify(summary, null, 2));
const from = new Date(t0 - 60_000).toISOString().slice(0, 19) + "Z";
console.log(`\nResets seen: ${summary.resets}. In about 5 minutes, for active time and CPU per message:`);
console.log(`  ./analytics.sh room ${pub.objectId} ${from} ${summary.to}`);
try {
  pub.ws?.close(1000, "done");
} catch {
  /* closed */
}
for (const v of viewers) {
  try {
    v.ws?.close(1000);
    v.conn?.socket.destroy();
  } catch {
    /* closed */
  }
}
process.exit(0);
