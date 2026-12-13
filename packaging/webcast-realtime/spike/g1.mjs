#!/usr/bin/env node
// G1, the parts a script can do. The browser part is the page at
// https://<SPIKE_HOST>/ (log in first); this script then reads what it saw.
//
//   node g1.mjs --url https://webcast-spike.<sub>.workers.dev --spike-host <SPIKE_HOST>
//
// 1. An upgrade with no login cookie, and one with a junk cookie: Access must
//    refuse both before the Worker runs (no 101).
// 2. The reports the browser runs left in the room: was a JWT present on the
//    upgrade (header, cookie or both), did it verify, what Origin came with it.

import { parseArgs, logger, rawWebSocket, errText } from "./common.mjs";

const { args, base, headers } = parseArgs("usage: node g1.mjs --url https://webcast-spike.<sub>.workers.dev --spike-host <SPIKE_HOST>");
const host = args["spike-host"];
if (!/^[a-z0-9.-]+$/.test(host || "")) throw new Error("--spike-host is required");
const { log, say, file } = logger("g1");
say(`log: ${file}`);

const results = [];
for (const [name, extra] of [
  ["no cookie", {}],
  ["junk cookie", { Cookie: "CF_Authorization=eyJhbGciOiJSUzI1NiJ9.e30.junk" }],
  ["junk header", { "Cf-Access-Jwt-Assertion": "eyJhbGciOiJSUzI1NiJ9.e30.junk" }],
]) {
  let r;
  try {
    const h = await rawWebSocket(`wss://${host}/g1/ws`, { Origin: `https://${host}`, ...extra });
    const loc = h.headers.location ? new URL(h.headers.location).host : null;
    h.socket.destroy();
    r = { case: name, status: h.status, location_host: loc, refused: h.status !== 101 };
  } catch (e) {
    r = { case: name, error: errText(e), refused: true };
  }
  results.push(r);
  log({ ev: "unauthenticated", ...r });
  say(`${name}: ${r.status ?? r.error}${r.location_host ? " → " + r.location_host : ""} ${r.refused ? "(refused)" : "(REACHED THE WORKER)"}`);
}

const rep = await (await fetch(`${base}/g1/report`, { headers })).json();
log({ ev: "browser_reports", ...rep });
say(`browser reports stored in the room: ${rep.reports.length}`);
for (const r of rep.reports) {
  say(
    `  ${r.t} origin=${r.origin} site=${r.sec_fetch_site} country=${r.cf_country}` +
      ` header=${r.jwt_header ? (r.jwt_header.verified ? "VERIFIED" : "present, NOT verified") : "absent"}` +
      ` cookie=${r.jwt_cookie ? (r.jwt_cookie.verified ? "VERIFIED" : "present, NOT verified") : "absent"}`,
  );
}
const sameOrigin = rep.reports.filter((r) => r.origin === `https://${host}`);
const pass = results.every((r) => r.refused) && sameOrigin.some((r) => r.jwt_header?.verified || r.jwt_cookie?.verified);
const summary = log({ ev: "summary", unauthenticated: results, same_origin_reports: sameOrigin.length, pass });
console.log(
  pass
    ? "G1 PASS: Access refuses upgrades without a login, and a logged-in upgrade carries a JWT the Worker verifies."
    : sameOrigin.length === 0
      ? "G1 not run yet: open the spike page in the browser first, then run this again."
      : "G1 FAIL: see the log.",
);
console.log(JSON.stringify(summary, null, 2));
process.exit(0);
