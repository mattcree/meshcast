#!/usr/bin/env node
// G2: is the room's view of each viewer's backlog (ws.bufferedAmount) real?
//
//   node g2.mjs --url https://webcast-spike.<sub>.workers.dev [--seconds 45] [--rate-kbs 1024]
//
// One sender pushes 64 KiB messages at --rate-kbs (default 1 MiB/s) into a room
// with three viewers: "normal" reads everything, "slow" reads 2 Mbit/s with real
// TCP backpressure, "stall" completes the handshake and never reads again. The
// room reads bufferedAmount for each viewer before every send and reports it once
// a second. It stops sending to a viewer past 16 MiB of backlog or 32 MiB sent.
//
// Pass: the stalled viewer's bufferedAmount rises above 2 MiB.

import { parseArgs, logger, sleep, runId, rawWebSocket, errText } from "./common.mjs";

const { args, wsBase, headers } = parseArgs("usage: node g2.mjs --url https://webcast-spike.<sub>.workers.dev [--seconds 45] [--rate-kbs 1024]");
const SECONDS = Number(args.seconds ?? 45);
const RATE = Number(args["rate-kbs"] ?? 1024) * 1024;
const MSG = 64 * 1024;
const SLOW_BPS = 250_000; // 2 Mbit/s
const { log, say, file } = logger("g2");
const run = runId();
const q = `run=${run}`;
say(`log: ${file}`);
log({ ev: "start", seconds: SECONDS, rate: RATE, run });

// Viewers.
const got = { normal: 0, slow: 0, stall: 0 };
const closed = {};
const normal = new WebSocket(`${wsBase}/g2/view?mode=normal&${q}`, { headers });
normal.binaryType = "arraybuffer";
normal.onmessage = (m) => (got.normal += m.data.byteLength ?? m.data.length);
normal.onclose = (e) => (closed.normal = `${e.code} ${e.reason}`);
await new Promise((r, j) => ((normal.onopen = r), (normal.onerror = () => j(new Error("normal viewer failed")))));

const slow = await rawWebSocket(`${wsBase}/g2/view?mode=slow&${q}`, headers);
const stall = await rawWebSocket(`${wsBase}/g2/view?mode=stall&${q}`, headers);
for (const [name, v] of [["slow", slow], ["stall", stall]]) {
  if (v.status !== 101) throw new Error(`${name} viewer: ${v.statusLine}`);
  v.socket.on("close", () => (closed[name] = "socket closed"));
  v.socket.on("error", (e) => (closed[name] = errText(e)));
}
got.slow += slow.early;
got.stall += stall.early;
// Slow: pull at most SLOW_BPS/10 bytes every 100 ms; node stops reading the
// kernel when its own buffer is full, so TCP backpressure is real.
const slowTimer = setInterval(() => {
  let budget = SLOW_BPS / 10;
  while (budget > 0) {
    const n = Math.min(budget, slow.socket.readableLength);
    if (n === 0) {
      slow.socket.read(0); // ask node to refill from the kernel, up to its own buffer size
      break;
    }
    const c = slow.socket.read(n);
    if (!c) break;
    got.slow += c.length;
    budget -= c.length;
  }
}, 100);
// Stall: never read again.
say("viewers connected: normal, slow (2 Mbit/s), stall (never reads)");

// Sender.
const maxBa = { normal: 0, slow: 0, stall: 0 };
let baType = null;
let reports = 0;
const sender = new WebSocket(`${wsBase}/g2/send?${q}`, { headers });
sender.binaryType = "arraybuffer";
sender.onmessage = (m) => {
  const r = JSON.parse(m.data);
  reports++;
  const line = r.views.map((v) => {
    maxBa[v.mode] = Math.max(maxBa[v.mode] || 0, v.ba);
    baType = v.ba_type;
    return `${v.mode}: ba=${(v.ba / 1048576).toFixed(2)}MiB sent=${(v.sent / 1048576).toFixed(1)}MiB ${v.action}`;
  });
  log({ ev: "room", ...r, client_got: { ...got } });
  say(`${line.join(" | ")} | got n=${(got.normal / 1048576).toFixed(1)} s=${(got.slow / 1048576).toFixed(1)} st=${(got.stall / 1048576).toFixed(1)}MiB`);
};
sender.onclose = (e) => log({ ev: "sender_close", code: e.code, reason: e.reason });
await new Promise((r, j) => ((sender.onopen = r), (sender.onerror = () => j(new Error("sender failed")))));

const payload = new Uint8Array(MSG);
const perTick = RATE / MSG / 10;
let owed = 0;
let sent = 0;
const end = Date.now() + SECONDS * 1000;
while (Date.now() < end) {
  owed += perTick;
  while (owed >= 1) {
    if (sender.bufferedAmount < 4 * MSG) {
      payload[0] = sent & 0xff;
      sender.send(payload);
      sent++;
    }
    owed--;
  }
  await sleep(100);
}
say(`sender done: ${sent} messages, ${((sent * MSG) / 1048576).toFixed(0)} MiB`);
// One more message after a pause, so the room reports the backlog once traffic settles.
await sleep(5000);
sender.send(payload);
await sleep(3000);

clearInterval(slowTimer);
const summary = log({
  ev: "summary",
  ba_type: baType,
  max_buffered_amount: maxBa,
  client_received: got,
  closed,
  room_reports: reports,
  pass: maxBa.stall > 2 * 1048576,
});
console.log(JSON.stringify(summary, null, 2));
console.log(
  summary.pass
    ? "G2 PASS: the room sees the stalled viewer's backlog."
    : `G2 FAIL: the stalled viewer's bufferedAmount never passed 2 MiB (type ${baType}).`,
);
sender.close(1000);
normal.close(1000);
slow.socket.destroy();
stall.socket.destroy();
process.exit(0);
