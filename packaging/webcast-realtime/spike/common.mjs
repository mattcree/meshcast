// Shared by the spike's node runners: arguments, the spike key, a JSONL log,
// and a minimal raw WebSocket client whose reading we control (for viewers that
// read slowly or not at all, which the WebSocket API cannot do).

import { readFileSync, mkdirSync, appendFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import net from "node:net";
import tls from "node:tls";
import crypto from "node:crypto";

export function parseArgs(usage) {
  const args = Object.fromEntries(
    process.argv.slice(2).reduce((acc, a, i, all) => {
      if (a.startsWith("--")) acc.push([a.slice(2), all[i + 1]]);
      return acc;
    }, []),
  );
  const base = (args.url || process.env.SPIKE_URL || "").replace(/\/$/, "");
  if (!/^https?:\/\/[^/]+$/.test(base)) {
    console.error(usage);
    process.exit(2);
  }
  const key = readFileSync(args["key-file"] || join(homedir(), ".config/webcast/spike-key"), "utf8").trim();
  if (key.length < 32) throw new Error("spike key too short");
  return { args, base, wsBase: base.replace(/^http/, "ws"), key, headers: { "x-spike-key": key } };
}

export function logger(name) {
  const here = dirname(fileURLToPath(import.meta.url));
  mkdirSync(join(here, "results"), { recursive: true });
  const file = join(here, "results", `${name}-${new Date().toISOString().slice(0, 19).replace(/:/g, "")}.jsonl`);
  const log = (ev) => {
    const line = { t: new Date().toISOString(), ...ev };
    appendFileSync(file, JSON.stringify(line) + "\n");
    return line;
  };
  const say = (s) => console.log(`${new Date().toISOString().slice(11, 19)}  ${s}`);
  return { file, log, say };
}

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
export const runId = () => crypto.randomBytes(6).toString("hex");
export const errText = (e) => String(e?.cause?.message || e?.message || e);

// Open a WebSocket over a raw TCP/TLS socket. Resolves with
// { status, headers, socket } once the response head arrives; the socket is
// then paused and nothing reads it unless the caller does. Server frames are
// not parsed: callers only count bytes.
export function rawWebSocket(wsUrl, extraHeaders = {}, { timeoutMs = 15000 } = {}) {
  const u = new URL(wsUrl);
  const secure = u.protocol === "wss:";
  const port = Number(u.port) || (secure ? 443 : 80);
  return new Promise((resolve, reject) => {
    const socket = secure
      ? tls.connect({ host: u.hostname, port, servername: u.hostname, ALPNProtocols: ["http/1.1"] })
      : net.connect({ host: u.hostname, port });
    const timer = setTimeout(() => {
      socket.destroy();
      reject(new Error("handshake timeout"));
    }, timeoutMs);
    socket.once(secure ? "secureConnect" : "connect", () => {
      const lines = [
        `GET ${u.pathname}${u.search} HTTP/1.1`,
        `Host: ${u.host}`,
        "Upgrade: websocket",
        "Connection: Upgrade",
        `Sec-WebSocket-Key: ${crypto.randomBytes(16).toString("base64")}`,
        "Sec-WebSocket-Version: 13",
        ...Object.entries(extraHeaders).map(([k, v]) => `${k}: ${v}`),
        "",
        "",
      ];
      socket.write(lines.join("\r\n"));
    });
    let head = Buffer.alloc(0);
    const onData = (chunk) => {
      head = Buffer.concat([head, chunk]);
      const end = head.indexOf("\r\n\r\n");
      if (end < 0) return;
      socket.off("data", onData);
      socket.pause();
      clearTimeout(timer);
      const [statusLine, ...hs] = head.subarray(0, end).toString("latin1").split("\r\n");
      const headers = Object.fromEntries(hs.map((h) => [h.slice(0, h.indexOf(":")).toLowerCase(), h.slice(h.indexOf(":") + 1).trim()]));
      resolve({ status: Number(statusLine.split(" ")[1]), statusLine, headers, socket, early: head.length - end - 4 });
    };
    socket.on("data", onData);
    socket.once("error", (e) => {
      clearTimeout(timer);
      reject(e);
    });
  });
}
