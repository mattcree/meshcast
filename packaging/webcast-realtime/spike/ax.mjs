#!/usr/bin/env node
// Step 0b, AX: do requests that Cloudflare Access refuses use the account's
// Worker requests? If they do, a stranger can use up the day's allowance
// without logging in.
//
//   node ax.mjs --url https://webcast-spike.<sub>.workers.dev --spike-host spike.<domain> [--count 1000] [--control 200]
//
// Sends --count requests with no login to the spike host (half page loads, half
// WebSocket upgrades, at about 20 a second), then --control requests with no key
// to workers.dev, which do run the Worker (it answers 404). Nothing else may use
// the spike during the run: keep the G1 page closed.
//
// Pass: every spike-host request is refused by Access (a redirect to the login,
// never a 101 or a 200), and about 5 minutes later
//   ./analytics.sh workers <from> <to>
// shows webcast-spike requests near --control, not near --count + --control.

import { parseArgs, logger, sleep, rawWebSocket, errText } from "./common.mjs";

const usage = "usage: node ax.mjs --url https://webcast-spike.<sub>.workers.dev --spike-host spike.<domain> [--count 1000] [--control 200]";
const { args, base } = parseArgs(usage);
const HOST = args["spike-host"];
if (!HOST || !/^[a-z0-9.-]+$/.test(HOST)) {
  console.error(usage);
  process.exit(2);
}
const COUNT = Number(args.count ?? 1000);
const CONTROL = Number(args.control ?? 200);
const PER_S = 20;
const { log, say, file } = logger("ax");
say(`log: ${file}`);

const from = new Date(Date.now() - 60_000);
log({ ev: "start", host: HOST, count: COUNT, control: CONTROL });

const tally = { page: {}, upgrade: {}, control: {} };
const bump = (k, v) => (tally[k][v] = (tally[k][v] || 0) + 1);
let leaks = 0;

async function page(i) {
  try {
    const r = await fetch(`https://${HOST}/?ax=${i}`, { redirect: "manual", signal: AbortSignal.timeout(15000) });
    const loc = r.headers.get("location") || "";
    const ok = r.status >= 300 && r.status < 400 && /^https:\/\/[^/]+\.cloudflareaccess\.com\//.test(loc);
    bump("page", ok ? "access_redirect" : `other_${r.status}`);
    if (!ok) {
      log({ ev: "page_unexpected", i, status: r.status, location: loc.slice(0, 120) });
      if (r.status === 200) leaks++;
    }
    await r.arrayBuffer().catch(() => {});
  } catch (e) {
    bump("page", "error");
    log({ ev: "page_error", i, error: errText(e) });
  }
}

async function upgrade(i) {
  try {
    const c = await rawWebSocket(`wss://${HOST}/g1/ws?ax=${i}`, { Origin: `https://${HOST}` });
    const loc = c.headers.location || "";
    const ok = c.status >= 300 && c.status < 400 && /cloudflareaccess\.com/.test(loc);
    bump("upgrade", ok ? "access_redirect" : `other_${c.status}`);
    if (!ok) {
      log({ ev: "upgrade_unexpected", i, status: c.status, location: loc.slice(0, 120) });
      if (c.status === 101) leaks++;
    }
    c.socket.destroy();
  } catch (e) {
    bump("upgrade", "error");
    log({ ev: "upgrade_error", i, error: errText(e) });
  }
}

async function control(i) {
  try {
    const r = await fetch(`${base}/probe?ax=${i}`, { signal: AbortSignal.timeout(15000) }); // no key: our Worker answers 404
    bump("control", String(r.status));
    await r.arrayBuffer().catch(() => {});
  } catch (e) {
    bump("control", "error");
    log({ ev: "control_error", i, error: errText(e) });
  }
}

async function paced(n, fn) {
  const batch = [];
  for (let i = 0; i < n; i++) {
    batch.push(fn(i));
    if (batch.length >= PER_S) {
      await Promise.all(batch.splice(0));
      await sleep(1000);
    }
  }
  await Promise.all(batch);
}

say(`sending ${COUNT} requests with no login to ${HOST} (half pages, half upgrades)`);
await paced(COUNT, (i) => (i % 2 ? upgrade(i) : page(i)));
say(`spike host: pages ${JSON.stringify(tally.page)}, upgrades ${JSON.stringify(tally.upgrade)}`);
await sleep(5000);
const controlFrom = new Date();
say(`sending ${CONTROL} requests with no key to workers.dev (these run the Worker)`);
await paced(CONTROL, control);
say(`control: ${JSON.stringify(tally.control)}`);
const to = new Date(Date.now() + 60_000);

const iso = (d) => d.toISOString().slice(0, 19) + "Z";
const summary = log({
  ev: "summary",
  tally,
  leaks,
  refused_by_access: (tally.page.access_redirect || 0) + (tally.upgrade.access_redirect || 0),
  window: { from: iso(from), control_from: iso(controlFrom), to: iso(to) },
  pass_part1: leaks === 0 && (tally.page.access_redirect || 0) + (tally.upgrade.access_redirect || 0) === COUNT,
});
console.log(JSON.stringify(summary, null, 2));
if (leaks) console.log(`\nFAIL: ${leaks} request(s) reached the spike without a login. Run ./detach.sh now.`);
console.log(`\nIn about 5 minutes, the Worker requests Cloudflare counted in the window:`);
console.log(`  ./analytics.sh workers ${iso(from)} ${iso(to)}`);
console.log(`Expected near ${CONTROL} (the control) if refused requests are free; near ${COUNT + CONTROL} if they count.`);
process.exit(leaks ? 1 : 0);
