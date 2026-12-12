// Throwaway platform spike, gate G3 of the Worker-relay design: does the
// Workers Free plan count each incoming Durable Object WebSocket message as one
// request against the 100,000/day pool, or at the 20:1 billing ratio?
//
// Not part of the webcast build. Deployed under its own name ("webcast-spike")
// on workers.dev, gated by a random key, and deleted after the test.
//
//   GET /pump      WebSocket to the pump room. Counts every incoming message;
//                  replies {"n":count} on every 1,000th and to the text "stat".
//   GET /probe     One fresh request into a second Durable Object (the
//                  "registry" stand-in). 200 {"ok":true,...} while the pool allows it.
//   GET /probews   A fresh WebSocket upgrade into a third room; echoes one message.
//
// Every route needs header x-spike-key == SPIKE_KEY. Anything else gets a 404
// before any Durable Object is touched.

const enc = new TextEncoder();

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
  new Response(JSON.stringify(obj), { status, headers: { "content-type": "application/json" } });

export default {
  async fetch(request, env) {
    if (!keyOk(request, env)) return new Response("not found", { status: 404 });
    const url = new URL(request.url);
    const isWs = request.headers.get("upgrade") === "websocket";
    try {
      if (url.pathname === "/pump" && isWs) {
        return await env.ROOM.get(env.ROOM.idFromName("pump")).fetch(request);
      }
      if (url.pathname === "/probews" && isWs) {
        return await env.ROOM.get(env.ROOM.idFromName("probe-room")).fetch(request);
      }
      if (url.pathname === "/probe") {
        const r = await env.ROOM.get(env.ROOM.idFromName("registry")).fetch("https://do/probe");
        return new Response(r.body, { status: r.status, headers: r.headers });
      }
    } catch (e) {
      // The text of this error is the evidence we are after; pass it back.
      return json({ ok: false, where: "worker", error: String(e && e.message ? e.message : e) }, 502);
    }
    return new Response("not found", { status: 404 });
  },
};

export class Room {
  constructor(ctx, env) {
    this.ctx = ctx;
    this.n = 0; // incoming messages since this instance started (memory only: no writes)
    this.started = Date.now();
  }

  async fetch(request) {
    if (request.headers.get("upgrade") === "websocket") {
      const pair = new WebSocketPair();
      // Hibernation API, as the real room will use. No auto-response.
      this.ctx.acceptWebSocket(pair[1]);
      return new Response(null, { status: 101, webSocket: pair[0] });
    }
    this.n++;
    return json({ ok: true, n: this.n, up_s: Math.round((Date.now() - this.started) / 1000) });
  }

  async webSocketMessage(ws, msg) {
    this.n++;
    if (typeof msg === "string") {
      // "stat" from the pump client, or the probe's single ping.
      ws.send(JSON.stringify({ n: this.n, up_s: Math.round((Date.now() - this.started) / 1000) }));
      return;
    }
    if (this.n % 1000 === 0) ws.send(JSON.stringify({ n: this.n }));
  }

  async webSocketClose(ws, code, reason) {
    try {
      ws.close(code === 1005 || code === 1006 ? 1000 : code, reason);
    } catch {
      // already closed
    }
  }
}
