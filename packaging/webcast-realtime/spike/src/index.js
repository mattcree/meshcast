// Throwaway platform spike for step 0 of the Worker-relay design ("Webcast
// Relay Design", section 11). Not part of the webcast build; deleted afterwards.
//
// Two ways in:
//
// 1. workers.dev, every route gated by header x-spike-key == SPIKE_KEY (404 before
//    any Durable Object otherwise). Driven by the node scripts in this folder.
//      G3  /pump /probe /probews       message counting (done 2026-12-12)
//      G2  /g2/send /g2/view?mode=     bufferedAmount for normal, slow, stalled viewers
//      G4  /g4/burn /g4/fan?role=      CPU limit per message; CPU for 1 MiB fan-out
//          /hold                       idle timeout, subprotocol echo, redeploy cut
//          /g1/report                  the G1 reports the browser runs left behind
//      D1  /d1/pub /d1/view?mode=      step 0b: a real-shaped room (bundles, the
//                                      design's send rule, a 60 s alarm that calls
//                                      a registry object) for duration and resets
//    and one unkeyed static page, /g1/cross, a cross-site page for G1.
//
// 2. SPIKE_HOST, a custom domain behind its own Cloudflare Access app (same policy
//    as go-live). G1: does a WebSocket upgrade carry a verifiable Access JWT?
//      /           the test page        /g1/ws    the upgrade under test
//      /g1/hold    a socket held open for the domain-detach test
//
// Room has no timers. Its state is memory only; the only storage it touches is
// the D1 room's alarm (one row write a minute), as in the design.

const enc = new TextEncoder();
const dec = new TextDecoder();
const SUBPROTO = "webcast.v1";

function keyOk(request, env) {
  const got = request.headers.get("x-spike-key") || "";
  const want = env.SPIKE_KEY || "";
  if (want.length < 32 || got.length !== want.length) return false;
  const a = enc.encode(got);
  const b = enc.encode(want);
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a[i] ^ b[i];
  return diff === 0;
}

const json = (obj, status = 200) =>
  new Response(JSON.stringify(obj), { status, headers: { "content-type": "application/json", "cache-control": "no-store" } });
const notFound = () => new Response("not found", { status: 404 });
const errText = (e) => String(e && e.message ? e.message : e);

function country(request) {
  return { cf_country: request.cf?.country ?? null, cf_ipcountry: request.headers.get("cf-ipcountry") };
}

// A run id keeps each test in a fresh room. Hex only.
function room(env, name, url) {
  const run = (url.searchParams.get("run") || "0").replace(/[^0-9a-f]/g, "").slice(0, 16) || "0";
  return env.ROOM.get(env.ROOM.idFromName(`${name}:${run}`));
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const isWs = request.headers.get("upgrade") === "websocket";
    try {
      if (env.SPIKE_HOST && url.hostname === env.SPIKE_HOST) return await g1Host(request, env, url, isWs);
      if (url.pathname === "/g1/cross" && env.SPIKE_HOST) return html(crossPage(env.SPIKE_HOST));
      if (!keyOk(request, env)) return notFound();

      const p = url.pathname;
      if (p === "/probe") {
        const r = await room(env, "registry", url).fetch("https://do/probe");
        return json({ ...(await r.json()), ...country(request) }, r.status);
      }
      if (p === "/g1/report") return room(env, "g1", url).fetch("https://do/g1/report");
      if (!isWs) return notFound();
      const rooms = {
        "/pump": "pump",
        "/probews": "probe-room",
        "/g2/send": "g2",
        "/g2/view": "g2",
        "/g4/burn": "g4burn",
        "/g4/fan": "g4fan",
        "/hold": "hold",
        "/d1/pub": "d1",
        "/d1/view": "d1",
      };
      if (!rooms[p]) return notFound();
      return await room(env, rooms[p], url).fetch(request);
    } catch (e) {
      // The text of this error is evidence; pass it back.
      return json({ ok: false, where: "worker", error: errText(e) }, 502);
    }
  },
};

// ------------------------------------------------------------------ G1 host

async function g1Host(request, env, url, isWs) {
  if (url.pathname === "/" && !isWs) return html(g1Page(env.CROSS_URL || ""));
  if (url.pathname === "/g1/hold" && isWs) return room(env, "hold", url).fetch(request);
  if (url.pathname !== "/g1/ws" || !isWs) return notFound();

  const header = request.headers.get("cf-access-jwt-assertion");
  const cookie = (request.headers.get("cookie") || "")
    .split(";")
    .map((c) => c.trim())
    .find((c) => c.startsWith("CF_Authorization="))
    ?.slice("CF_Authorization=".length);
  const offered = (request.headers.get("sec-websocket-protocol") || "").split(",").map((s) => s.trim()).filter(Boolean);
  const report = {
    t: new Date().toISOString(),
    origin: request.headers.get("origin"),
    sec_fetch_site: request.headers.get("sec-fetch-site"),
    ...country(request),
    offered_protocols: offered.map((s) => (s.startsWith("t.") ? "t.<ticket>" : s)),
    jwt_header: header ? await verifyAccess(header, env) : null,
    jwt_cookie: cookie ? await verifyAccess(cookie, env) : null,
    header_equals_cookie: header && cookie ? header === cookie : null,
  };
  // Keep it for ./g1.mjs; a failure to store must not hide the report.
  try {
    await room(env, "g1", url).fetch("https://do/g1/store", { method: "POST", body: JSON.stringify(report) });
  } catch (e) {
    report.store_error = errText(e);
  }

  const pair = new WebSocketPair();
  pair[1].accept();
  pair[1].send(JSON.stringify(report));
  pair[1].addEventListener("message", () => pair[1].close(1000, "done"));
  const headers = offered.includes(SUBPROTO) ? { "sec-websocket-protocol": SUBPROTO } : {};
  return new Response(null, { status: 101, webSocket: pair[0], headers });
}

const b64urlBytes = (s) => Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((s.length + 3) % 4)), (c) => c.charCodeAt(0));
let jwksCache = null;

// The same checks access.rs makes: RS256 signature against the team's certs,
// issuer, this app's audience, expiry. Returns what passed, never the token.
async function verifyAccess(token, env) {
  try {
    const [h, p, s] = token.split(".");
    const head = JSON.parse(dec.decode(b64urlBytes(h)));
    const claims = JSON.parse(dec.decode(b64urlBytes(p)));
    if (!jwksCache || Date.now() - jwksCache.t > 600_000) {
      const r = await fetch(`${env.TEAM_DOMAIN}/cdn-cgi/access/certs`);
      jwksCache = { t: Date.now(), keys: (await r.json()).keys || [] };
    }
    const jwk = jwksCache.keys.find((k) => k.kid === head.kid);
    let signature = false;
    if (jwk && head.alg === "RS256") {
      const key = await crypto.subtle.importKey("jwk", jwk, { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" }, false, ["verify"]);
      signature = await crypto.subtle.verify("RSASSA-PKCS1-v1_5", key, b64urlBytes(s), enc.encode(`${h}.${p}`));
    }
    const auds = Array.isArray(claims.aud) ? claims.aud : [claims.aud];
    const email = String(claims.email || "");
    const valid = {
      signature,
      issuer: claims.iss === env.TEAM_DOMAIN,
      audience: auds.includes(env.SPIKE_AUD),
      unexpired: Number(claims.exp) * 1000 > Date.now(),
    };
    return {
      ...valid,
      verified: Object.values(valid).every(Boolean),
      kid_known: Boolean(jwk),
      email: email.replace(/^(.).*(@.*)$/, "$1***$2"),
      exp: claims.exp ? new Date(claims.exp * 1000).toISOString() : null,
    };
  } catch (e) {
    return { verified: false, error: errText(e) };
  }
}

const html = (body) =>
  new Response(body, {
    headers: { "content-type": "text/html; charset=utf-8", "cache-control": "no-store", "x-content-type-options": "nosniff" },
  });

function g1Page(crossUrl) {
  return `<!doctype html><meta charset=utf-8><meta name=viewport content="width=device-width">
<title>Spike G1</title>
<style>body{font:15px system-ui;margin:24px;max-width:900px}pre{background:#eee;padding:12px;white-space:pre-wrap;word-break:break-all}b.ok{color:#080}b.bad{color:#b00}</style>
<h1>Spike: Access on WebSocket upgrades (G1)</h1>
<p>Runs by itself. Leave this tab open while the domain-detach test runs.</p>
<h2>1. Same-origin upgrade</h2><pre id=same>running…</pre>
<h2>2. Held socket (for the domain-detach test)</h2><pre id=hold>connecting…</pre>
<h2>3. Cross-site upgrade</h2><p><a id=cross target=_blank>Open the cross-site page</a> (on workers.dev). It tries the same upgrade from another site.</p>
<script>
const out = (id, s) => { document.getElementById(id).textContent = s; };
const t0 = Date.now(); const ago = () => ((Date.now() - t0) / 1000).toFixed(1) + " s";
const ws = new WebSocket("wss://" + location.host + "/g1/ws", ["${SUBPROTO}", "t.abc123"]);
ws.onmessage = (m) => { const r = JSON.parse(m.data);
  out("same", "ws.protocol = " + JSON.stringify(ws.protocol) + "\\n\\n" + JSON.stringify(r, null, 2)); ws.send("bye"); };
ws.onerror = () => out("same", "error (see the console)");
ws.onclose = (e) => { if (document.getElementById("same").textContent === "running…") out("same", "closed " + e.code + " " + e.reason); };
const run = Math.floor(Math.random() * 2 ** 32).toString(16);
const hold = new WebSocket("wss://" + location.host + "/g1/hold?run=" + run);
let last = "never";
hold.onopen = () => { out("hold", "OPEN at " + new Date().toISOString()); setInterval(() => hold.readyState === 1 && hold.send("ping"), 20000); };
hold.onmessage = () => { last = new Date().toISOString(); out("hold", "OPEN, last reply " + last); };
hold.onclose = (e) => out("hold", "CLOSED at " + new Date().toISOString() + " code=" + e.code + " reason=" + JSON.stringify(e.reason) + " (last reply " + last + ")");
document.getElementById("cross").href = ${JSON.stringify(crossUrl)};
</script>`;
}

function crossPage(spikeHost) {
  return `<!doctype html><meta charset=utf-8><title>Spike G1 cross-site</title>
<style>body{font:15px system-ui;margin:24px}pre{background:#eee;padding:12px;white-space:pre-wrap}</style>
<h1>Cross-site upgrade to ${spikeHost}</h1><pre id=o>running…</pre>
<script>
const o = document.getElementById("o");
const ws = new WebSocket("wss://${spikeHost}/g1/ws", ["${SUBPROTO}"]);
ws.onmessage = (m) => { o.textContent = "CONNECTED from another site. Report:\\n" + JSON.stringify(JSON.parse(m.data), null, 2); ws.send("bye"); };
ws.onerror = () => { if (o.textContent === "running…") o.textContent = "upgrade failed (no 101; Access probably refused it)"; };
ws.onclose = (e) => { if (o.textContent.startsWith("upgrade failed")) o.textContent += "\\nclose code " + e.code; };
</script>`;
}

// ------------------------------------------------------------------ the room

const G2_BA_STOP = 16 << 20; // stop sending to a viewer whose backlog passes this
const G2_SENT_CAP = 32 << 20; // and never send any viewer more than this

// D1: the design's room limits (section 5).
const D1 = {
  BUFFER_MAX: 3 << 20, // bundles kept since the latest KEY
  JOIN_BUFFER_MAX: 1.5 * (1 << 20), // a joiner gets the buffer only up to this
  BA_LIMIT: 2 << 20, // a viewer past this backlog waits for the next KEY
  SLOW_CLOSE_MS: 20_000, // and is closed with 4009 after this long over it
  ALARM_MS: 60_000,
};

function burn(iters) {
  let x = 0x9e3779b9 | 0;
  for (let i = 0; i < iters; i++) {
    x ^= x << 13;
    x ^= x >>> 17;
    x ^= x << 5;
  }
  return x;
}

export class Room {
  constructor(ctx, env) {
    this.ctx = ctx;
    this.env = env;
    this.inst = crypto.randomUUID().slice(0, 8); // changes when the object is reset
    this.n = 0;
    this.started = Date.now();
    this.sent = new Map(); // socket id -> bytes sent (G2)
    this.lastReport = 0;
    this.reports = []; // G1
    this.d1 = null; // D1 relay state, made on the first publisher
    this.reg = { reports: 0, msgs: 0 }; // D1 registry side
  }

  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/probe") {
      this.n++;
      return json({ ok: true, n: this.n, up_s: Math.round((Date.now() - this.started) / 1000) });
    }
    if (url.pathname === "/g1/store") {
      this.reports.push(await request.json());
      this.reports = this.reports.slice(-20);
      return json({ ok: true });
    }
    if (url.pathname === "/g1/report") return json({ inst: this.inst, reports: this.reports });
    if (url.pathname === "/d1/report") {
      // The registry object: count the room's report, answer as the real one would.
      const r = await request.json();
      this.reg.reports++;
      this.reg.msgs += Number(r.msgs) || 0;
      return json({ ok: true, inst: this.inst, reports: this.reg.reports, msgs: this.reg.msgs, stop: false });
    }
    if (request.headers.get("upgrade") !== "websocket") return notFound();

    const role =
      {
        "/pump": "pump",
        "/probews": "probe",
        "/g2/send": "g2send",
        "/g2/view": "g2view",
        "/g4/burn": "g4burn",
        "/hold": "hold",
        "/g1/hold": "hold",
        "/d1/pub": "d1pub",
        "/d1/view": "d1view",
      }[url.pathname] || (url.pathname === "/g4/fan" && url.searchParams.get("role") === "send" ? "g4send" : "g4view");
    const mode = (url.searchParams.get("mode") || "").replace(/[^a-z0-9]/g, "").slice(0, 16);
    const pair = new WebSocketPair();
    // Hibernation API, as the real room will use. No auto-response.
    this.ctx.acceptWebSocket(pair[1], [role]);
    const id = crypto.randomUUID();
    pair[1].serializeAttachment({ role, mode, id });
    if (role === "d1pub" || role === "d1view") await this.d1Join(pair[1], role, mode, id);
    const offered = (request.headers.get("sec-websocket-protocol") || "").split(",").map((s) => s.trim());
    const headers = offered.includes(SUBPROTO) ? { "sec-websocket-protocol": SUBPROTO } : {};
    return new Response(null, { status: 101, webSocket: pair[0], headers });
  }

  async webSocketMessage(ws, msg) {
    this.n++;
    const att = ws.deserializeAttachment() || {};
    switch (att.role) {
      case "pump":
      case "probe":
        if (typeof msg === "string") ws.send(JSON.stringify({ n: this.n, up_s: Math.round((Date.now() - this.started) / 1000) }));
        else if (this.n % 1000 === 0) ws.send(JSON.stringify({ n: this.n }));
        return;
      case "g2send":
        return this.g2(ws, msg);
      case "g4burn":
        return this.g4burn(ws, msg);
      case "g4send":
        return this.g4fan(ws, msg);
      case "d1pub":
        return this.d1Bundle(ws, msg);
      case "hold":
        ws.send(JSON.stringify({ inst: this.inst, t: Date.now(), up_s: Math.round((Date.now() - this.started) / 1000) }));
        return;
      default:
        return; // viewers send nothing we act on
    }
  }

  // G2: fan the sender's binary out, read each viewer's bufferedAmount first,
  // and report to the sender at most once a second.
  g2(sender, msg) {
    if (typeof msg === "string") return;
    const views = [];
    for (const v of this.ctx.getWebSockets("g2view")) {
      const att = v.deserializeAttachment() || {};
      const raw = v.bufferedAmount;
      const ba = typeof raw === "number" ? raw : 0;
      const sent = this.sent.get(att.id) || 0;
      let action = "sent";
      if (ba >= G2_BA_STOP) action = "held";
      else if (sent >= G2_SENT_CAP) action = "capped";
      else {
        try {
          v.send(msg);
          this.sent.set(att.id, sent + msg.byteLength);
        } catch (e) {
          action = "send_error: " + errText(e);
        }
      }
      views.push({ mode: att.mode, ba_type: typeof raw, ba, sent: this.sent.get(att.id) || 0, action });
    }
    const now = Date.now();
    if (now - this.lastReport >= 1000) {
      this.lastReport = now;
      sender.send(JSON.stringify({ t: now, inst: this.inst, views }));
    }
  }

  // G4: burn a calibrated number of iterations inside one message handler.
  g4burn(ws, msg) {
    if (typeof msg !== "string" || !msg.startsWith("burn:")) {
      ws.send(JSON.stringify({ inst: this.inst, id: this.ctx.id.toString() }));
      return;
    }
    const iters = Math.min(Number(msg.slice(5)) || 0, 2e11);
    const x = burn(iters);
    ws.send(JSON.stringify({ inst: this.inst, iters, x }));
  }

  // G4: fan a 1 MiB message out to every viewer, as the real room will.
  g4fan(sender, msg) {
    if (typeof msg === "string") {
      sender.send(JSON.stringify({ inst: this.inst, id: this.ctx.id.toString(), views: this.ctx.getWebSockets("g4view").length }));
      return;
    }
    let maxBa = 0;
    let views = 0;
    for (const v of this.ctx.getWebSockets("g4view")) {
      views++;
      const ba = v.bufferedAmount;
      if (typeof ba === "number" && ba > maxBa) maxBa = ba;
      if (!(typeof ba === "number" && ba > G2_BA_STOP)) v.send(msg);
    }
    sender.send(JSON.stringify({ n: this.n, views, max_ba: maxBa }));
  }

  // ---------------------------------------------------------------- D1 / R1
  // A real-shaped stream room: the design's section 5 with the media replaced by
  // filler. A bundle is binary: byte 0 flags (1 KEY, 2 THUMB), bytes 1-4 seq.

  d1State() {
    if (!this.d1) {
      this.d1 = {
        buffer: [], // bundles since the latest KEY
        bufBytes: 0,
        thumb: null,
        viewers: new Map(), // id -> { mode, over_since, sent }
        msgs: 0,
        bytesIn: 0,
        closes: {}, // code -> count, closes the room made
        alarms: 0,
        regOk: 0,
        regFail: 0,
        regMs: null,
        lastStats: 0,
        gopTooLarge: 0,
      };
    }
    return this.d1;
  }

  async d1Join(ws, role, mode, id) {
    const d = this.d1State();
    if (role === "d1pub") {
      // The 60 s alarm, as in the design: one row write each time it is set.
      if ((await this.ctx.storage.getAlarm()) == null) await this.ctx.storage.setAlarm(Date.now() + D1.ALARM_MS);
      return;
    }
    // A joiner gets the buffer only if it is small; otherwise it waits for a KEY.
    const v = { mode: "WAITING_KEY", over_since: null, sent: 0, mode_q: mode };
    if (d.buffer.length && d.bufBytes <= D1.JOIN_BUFFER_MAX) {
      for (const b of d.buffer) {
        ws.send(b);
        v.sent += b.byteLength;
      }
      v.mode = "LIVE";
    }
    d.viewers.set(id, v);
  }

  d1Bundle(pub, msg) {
    const d = this.d1State();
    if (typeof msg === "string") {
      pub.send(JSON.stringify({ inst: this.inst, id: this.ctx.id.toString() }));
      return;
    }
    const b = new Uint8Array(msg);
    d.msgs++;
    d.bytesIn += b.byteLength;
    const flags = b[0];
    if (flags & 2) {
      d.thumb = msg; // THUMB: kept, never fanned out
      return;
    }
    const key = (flags & 1) === 1;
    if (key) {
      d.buffer = [msg];
      d.bufBytes = b.byteLength;
    } else if (d.bufBytes + b.byteLength <= D1.BUFFER_MAX) {
      d.buffer.push(msg);
      d.bufBytes += b.byteLength;
    } else d.gopTooLarge++;

    // The send rule (design section 5).
    const now = Date.now();
    for (const v of this.ctx.getWebSockets("d1view")) {
      const att = v.deserializeAttachment() || {};
      let st = d.viewers.get(att.id);
      if (!st) {
        st = { mode: "WAITING_KEY", over_since: null, sent: 0, mode_q: att.mode };
        d.viewers.set(att.id, st);
      }
      const ba = typeof v.bufferedAmount === "number" ? v.bufferedAmount : 0;
      if (ba > D1.BA_LIMIT) {
        st.over_since ??= now;
        if (now - st.over_since > D1.SLOW_CLOSE_MS) {
          this.d1Close(v, att.id, 4009, "connection too slow");
          continue;
        }
        st.mode = "WAITING_KEY";
        continue;
      }
      st.over_since = null;
      if (st.mode === "WAITING_KEY" && !key) continue;
      if (key) st.mode = "LIVE";
      v.send(msg);
      st.sent += b.byteLength;
    }

    if (now - d.lastStats >= 1000) {
      d.lastStats = now;
      const views = [];
      for (const v of this.ctx.getWebSockets("d1view")) {
        const att = v.deserializeAttachment() || {};
        const st = d.viewers.get(att.id) || {};
        views.push({ q: att.mode, mode: st.mode, ba: v.bufferedAmount, sent: st.sent });
      }
      pub.send(
        JSON.stringify({
          t: now,
          inst: this.inst,
          up_s: Math.round((now - this.started) / 1000),
          msgs: d.msgs,
          buf: d.bufBytes,
          gop_too_large: d.gopTooLarge,
          closes: d.closes,
          alarms: d.alarms,
          reg_ok: d.regOk,
          reg_fail: d.regFail,
          reg_ms: d.regMs,
          views,
        }),
      );
    }
  }

  d1Close(ws, id, code, reason) {
    const d = this.d1State();
    d.closes[code] = (d.closes[code] || 0) + 1;
    d.viewers.delete(id);
    try {
      ws.close(code, reason);
    } catch {
      // already closing
    }
  }

  // The 60 s alarm: re-arm first, report to the registry object, stop when empty.
  async alarm() {
    const d = this.d1State();
    d.alarms++;
    const live = this.ctx.getWebSockets("d1pub").length + this.ctx.getWebSockets("d1view").length;
    if (live === 0) return; // no re-arm: the room stops
    await this.ctx.storage.setAlarm(Date.now() + D1.ALARM_MS);
    const t0 = Date.now();
    try {
      const r = await this.env.ROOM.get(this.env.ROOM.idFromName("registry:d1")).fetch("https://do/d1/report", {
        method: "POST",
        body: JSON.stringify({ msgs: d.msgs, viewers: this.ctx.getWebSockets("d1view").length }),
      });
      await r.json();
      d.regOk++;
    } catch {
      d.regFail++;
    }
    d.regMs = Date.now() - t0;
  }

  async webSocketClose(ws, code, reason) {
    const att = ws.deserializeAttachment() || {};
    if (att.role === "d1view" && this.d1) this.d1.viewers.delete(att.id);
    try {
      ws.close(code === 1005 || code === 1006 ? 1000 : code, reason);
    } catch {
      // already closed
    }
  }
}
