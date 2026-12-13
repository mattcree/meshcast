#!/usr/bin/env node
// G4: the CPU limit for one WebSocket message on Free, what happens past it,
// and the real CPU of fanning a 1 MiB bundle out to 8 viewers.
//
//   node g4.mjs --url https://webcast-spike.<sub>.workers.dev [--max-ms 35000] [--views 8] [--messages 30]
//
// Burn: inside one websocket message the room spins a loop calibrated here (same
// code, same V8) to 5, 15, 50, 200, 1000, 5000 and 35000 ms of CPU. A bystander
// socket on the same room shows whether a breach resets the room for everyone.
// Stops after two failures in a row.
//
// Fan-out: --messages 1 MiB messages at 1 a second to --views viewers. Downloads
// views x messages MiB (240 MiB by default). Per-message CPU comes from
// Cloudflare's analytics a few minutes later: run the analytics command printed.

import { parseArgs, logger, sleep, runId, errText } from "./common.mjs";

const { args, wsBase, headers } = parseArgs("usage: node g4.mjs --url https://webcast-spike.<sub>.workers.dev [--max-ms 35000] [--views 8] [--messages 30]");
const MAX_MS = Number(args["max-ms"] ?? 35000);
const VIEWS = Number(args.views ?? 8);
const MESSAGES = Number(args.messages ?? 30);
const { log, say, file } = logger("g4");
say(`log: ${file}`);

// Same loop as the room's burn().
function burn(iters) {
  let x = 0x9e3779b9 | 0;
  for (let i = 0; i < iters; i++) {
    x ^= x << 13;
    x ^= x >>> 17;
    x ^= x << 5;
  }
  return x;
}
burn(5e7); // warm up the JIT
let t = performance.now();
burn(2e8);
const itersPerMs = 2e8 / (performance.now() - t);
say(`calibration: ${(itersPerMs / 1e6).toFixed(0)}M iterations per ms on this machine`);
log({ ev: "calibration", iters_per_ms: itersPerMs });

function open(path) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(`${wsBase}${path}`, { headers });
    ws.binaryType = "arraybuffer";
    ws.closed = null;
    ws.onclose = (e) => (ws.closed = { code: e.code, reason: e.reason, at: new Date().toISOString() });
    ws.onopen = () => resolve(ws);
    ws.onerror = () => reject(new Error(`could not open ${path}`));
  });
}
function request(ws, text, timeoutMs) {
  return new Promise((resolve) => {
    const to = setTimeout(() => done({ ok: false, error: "timeout" }), timeoutMs);
    const done = (r) => {
      clearTimeout(to);
      ws.onmessage = null;
      ws.removeEventListener("close", onClose);
      resolve(r);
    };
    const onClose = (e) => done({ ok: false, error: `closed ${e.code} ${e.reason}` });
    ws.addEventListener("close", onClose);
    ws.onmessage = (m) => done({ ok: true, reply: JSON.parse(m.data) });
    ws.send(text);
  });
}

// ---- burn ------------------------------------------------------------------
const burnRun = runId();
const burnPath = `/g4/burn?run=${burnRun}`;
let burner = await open(burnPath);
let bystander = await open(burnPath);
const first = await request(burner, "id", 15000);
const burnRoom = first.reply;
say(`burn room ${burnRoom.id.slice(0, 12)}… instance ${burnRoom.inst}`);
const tBurn0 = new Date();
const levels = [5, 15, 50, 200, 1000, 5000, 35000].filter((ms) => ms <= MAX_MS);
const burns = [];
let fails = 0;
for (const ms of levels) {
  if (burner.readyState !== WebSocket.OPEN) burner = await open(burnPath);
  if (bystander.readyState !== WebSocket.OPEN) bystander = await open(burnPath);
  const iters = Math.round(ms * itersPerMs);
  const t0 = Date.now();
  const r = await request(burner, `burn:${iters}`, ms * 3 + 30000);
  const wall = Date.now() - t0;
  await sleep(1000);
  const bys = bystander.readyState === WebSocket.OPEN ? await request(bystander, "id", 15000) : { ok: false, error: `closed ${JSON.stringify(bystander.closed)}` };
  const entry = {
    target_ms: ms,
    iters,
    ok: r.ok,
    error: r.error ?? null,
    wall_ms: wall,
    instance_after: r.reply?.inst ?? null,
    reset: r.ok ? r.reply.inst !== burnRoom.inst : null,
    bystander_ok: bys.ok,
    bystander_instance: bys.reply?.inst ?? null,
    bystander_error: bys.error ?? null,
  };
  burns.push(entry);
  log({ ev: "burn", ...entry });
  say(
    `burn ${ms} ms: ${r.ok ? "ok" : "FAILED " + r.error} (wall ${wall} ms)` +
      ` bystander ${bys.ok ? "ok inst " + bys.reply.inst : "LOST " + bys.error}`,
  );
  fails = r.ok ? 0 : fails + 1;
  if (fails >= 2) break;
}
const tBurn1 = new Date();
burner.close(1000);
bystander.close(1000);

// ---- fan-out ---------------------------------------------------------------
const fanRun = runId();
const viewers = [];
const got = [];
for (let i = 0; i < VIEWS; i++) {
  const v = await open(`/g4/fan?role=view&run=${fanRun}`);
  got[i] = 0;
  v.onmessage = (m) => (got[i] += m.data.byteLength);
  viewers.push(v);
}
const sender = await open(`/g4/fan?role=send&run=${fanRun}`);
const fanRoom = (await request(sender, "id", 15000)).reply;
say(`fan-out room ${fanRoom.id.slice(0, 12)}…: ${fanRoom.views} viewers; sending ${MESSAGES} x 1 MiB`);
const tFan0 = new Date();
let acks = 0;
let maxBa = 0;
sender.onmessage = (m) => {
  const r = JSON.parse(m.data);
  acks++;
  maxBa = Math.max(maxBa, r.max_ba || 0);
};
const mib = new Uint8Array(1 << 20);
for (let i = 0; i < MESSAGES; i++) {
  mib[0] = i & 0xff;
  sender.send(mib);
  await sleep(1000);
}
await sleep(10000);
const tFan1 = new Date();
const fan = { messages: MESSAGES, acks, views: VIEWS, max_ba: maxBa, received_mib: got.map((b) => +(b / 1048576).toFixed(1)) };
log({ ev: "fan", ...fan });
say(`fan-out: ${acks}/${MESSAGES} acked, viewers received ${fan.received_mib.join(", ")} MiB, max backlog ${(maxBa / 1048576).toFixed(1)} MiB`);
sender.close(1000);
viewers.forEach((v) => v.close(1000));

const iso = (d) => d.toISOString().slice(0, 19) + "Z";
const summary = log({
  ev: "summary",
  burns,
  fan,
  burn_room: burnRoom.id,
  burn_window: [iso(tBurn0), iso(new Date(tBurn1.getTime() + 60000))],
  fan_room: fanRoom.id,
  fan_window: [iso(tFan0), iso(new Date(tFan1.getTime() + 60000))],
});
console.log(JSON.stringify(summary, null, 2));
console.log(`\nIn about 5 minutes, per-message CPU from Cloudflare:
  ./analytics.sh cpu ${burnRoom.id} ${summary.burn_window.join(" ")}
  ./analytics.sh cpu ${fanRoom.id} ${summary.fan_window.join(" ")}`);
process.exit(0);
