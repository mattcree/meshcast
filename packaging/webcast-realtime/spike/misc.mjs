#!/usr/bin/env node
// The smaller step-0 questions, over workers.dev:
//   - is request.cf.country (and CF-IPCountry) present?
//   - does a 101 from the room carry Sec-WebSocket-Protocol back to the client?
//   - is a silent WebSocket cut by an edge idle timeout?
//
//   node misc.mjs --url https://webcast-spike.<sub>.workers.dev [--idle-min 11]
//
// The socket sends nothing for --idle-min minutes (no pings: the room has no
// auto-response, and browsers cannot send pings either), then one message to
// prove it is still alive. redeploy-test.sh reuses this to watch a deploy.

import { parseArgs, logger, sleep, runId } from "./common.mjs";

const { args, base, wsBase, headers } = parseArgs("usage: node misc.mjs --url https://webcast-spike.<sub>.workers.dev [--idle-min 11]");
const IDLE_MIN = Number(args["idle-min"] ?? 11);
const TAG = args.tag || "misc";
const BUSY_MS = Number(args["busy-ms"] ?? 0); // >0: send a message this often, like a live stream
const { log, say, file } = logger(TAG);
say(`log: ${file}`);

const probe = await (await fetch(`${base}/probe`, { headers })).json();
log({ ev: "country", cf_country: probe.cf_country, cf_ipcountry: probe.cf_ipcountry });
say(`country: request.cf.country=${probe.cf_country} CF-IPCountry=${probe.cf_ipcountry}`);

const ws = new WebSocket(`${wsBase}/hold?run=${runId()}`, { headers, protocols: ["webcast.v1", "t.0123abcd"] });
await new Promise((r, j) => ((ws.onopen = r), (ws.onerror = () => j(new Error("hold socket failed")))));
const opened = Date.now();
log({ ev: "subprotocol", protocol: ws.protocol, ok: ws.protocol === "webcast.v1" });
say(`subprotocol echoed: ${JSON.stringify(ws.protocol)} ${ws.protocol === "webcast.v1" ? "(ok)" : "(MISSING)"}`);

let closed = null;
ws.onclose = (e) => {
  closed = { code: e.code, reason: e.reason, after_s: Math.round((Date.now() - opened) / 1000) };
  log({ ev: "hold_close", ...closed });
  say(`held socket CLOSED after ${closed.after_s} s: code=${e.code} reason="${e.reason}"`);
};
const insts = new Set();
let replies = 0;
if (BUSY_MS > 0) {
  ws.onmessage = (m) => {
    replies++;
    const inst = JSON.parse(m.data).inst;
    if (!insts.has(inst)) log({ ev: "instance", inst, after_s: Math.round((Date.now() - opened) / 1000) });
    if (insts.size && !insts.has(inst)) say(`room instance CHANGED to ${inst} after ${Math.round((Date.now() - opened) / 1000)} s (the room was reset)`);
    insts.add(inst);
  };
}
say(`holding a ${BUSY_MS > 0 ? `busy socket (a message every ${BUSY_MS} ms)` : "silent socket"} for ${IDLE_MIN} min…`);
const until = opened + IDLE_MIN * 60000;
let next = Date.now();
while (Date.now() < until && !closed) {
  if (BUSY_MS > 0 && Date.now() >= next && ws.readyState === WebSocket.OPEN) {
    ws.send("ping");
    next += BUSY_MS;
  }
  await sleep(BUSY_MS > 0 ? Math.min(BUSY_MS, 50) : 1000);
}

let alive = false;
if (!closed) {
  await sleep(500);
  alive = await new Promise((resolve) => {
    const to = setTimeout(() => resolve(false), 15000);
    ws.onmessage = () => {
      clearTimeout(to);
      resolve(true);
    };
    ws.send("ping");
  });
}
const summary = log({ ev: "summary", idle_min: IDLE_MIN, busy_ms: BUSY_MS, replies, instances: [...insts], closed, alive_after_idle: alive, protocol: ws.protocol, country: probe.cf_country });
console.log(JSON.stringify(summary, null, 2));
if (!closed) ws.close(1000);
process.exit(0);
