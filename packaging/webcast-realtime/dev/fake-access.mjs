// LOCAL TESTING ONLY. Stands in for Cloudflare Access in front of `wrangler dev`:
// - serves a JWKS for a throwaway RSA key at http://127.0.0.1:9999/cdn-cgi/access/certs
// - reverse-proxies browser ports to wrangler dev (127.0.0.1:8787), injecting a
//   signed Cf-Access-Jwt-Assertion for a fixed identity, exactly like Access does.
//
//   http://golive.localhost:9081  → go-live site as STREAMER_EMAIL (streamer app aud)
//   http://watch.localhost:9080   → watch site as VIEWER_EMAIL     (viewer app aud)
//   http://watch.localhost:9082   → watch site as a stranger (not on the list)
//   http://golive.localhost:9083  → go-live site with a *viewer-app* token (wrong aud)
//   http://golive.localhost:9084  → go-live site as STREAMER2_EMAIL  (a second streamer)
//   http://watch.localhost:9085   → watch site as STREAMER_EMAIL     (a streamer watching)
//
// The Worker under test is configured with TEAM_DOMAIN=http://127.0.0.1:9999 and
// these AUDs only by dev.sh; production config never trusts this issuer.

import http from "node:http";
import crypto from "node:crypto";

const TEAM = "http://127.0.0.1:9999";
const UPSTREAM = { host: "127.0.0.1", port: 8787 };
const AUD = { viewer: "d".repeat(64), streamer: "e".repeat(64) };
const STREAMER_EMAIL = process.env.STREAMER_EMAIL || "streamer@example.com";
const STREAMER2_EMAIL = process.env.STREAMER2_EMAIL || "second.streamer@example.com";
const VIEWER_EMAIL = process.env.VIEWER_EMAIL || "viewer@example.com";

const { publicKey, privateKey } = crypto.generateKeyPairSync("rsa", { modulusLength: 2048 });
const jwk = { ...publicKey.export({ format: "jwk" }), kid: "dev-1", alg: "RS256", use: "sig" };

const b64url = (b) => Buffer.from(b).toString("base64url");
function token(email, aud) {
	const now = Math.floor(Date.now() / 1000);
	const h = b64url(JSON.stringify({ alg: "RS256", kid: "dev-1", typ: "JWT" }));
	const p = b64url(JSON.stringify({ iss: TEAM, aud: [aud], email, exp: now + 3600, iat: now, nbf: now, type: "app" }));
	const sig = crypto.sign("RSA-SHA256", Buffer.from(`${h}.${p}`), privateKey);
	return `${h}.${p}.${b64url(sig)}`;
}

http
	.createServer((req, res) => {
		if (req.url === "/cdn-cgi/access/certs") {
			res.writeHead(200, { "Content-Type": "application/json" });
			return res.end(JSON.stringify({ keys: [jwk], public_cert: {}, public_certs: [] }));
		}
		res.writeHead(404).end();
	})
	.listen(9999, "127.0.0.1");

function proxy(port, email, aud) {
	http
		.createServer((req, res) => {
			const headers = { ...req.headers };
			for (const k of Object.keys(headers)) if (k.startsWith("cf-access-")) delete headers[k]; // like Access
			headers["cf-access-jwt-assertion"] = token(email, aud);
			const up = http.request({ ...UPSTREAM, method: req.method, path: req.url, headers }, (r) => {
				res.writeHead(r.statusCode, r.headers);
				r.pipe(res);
			});
			up.on("error", (e) => res.writeHead(502).end(String(e)));
			req.pipe(up);
		})
		.listen(port, "127.0.0.1");
}

proxy(9081, STREAMER_EMAIL, AUD.streamer);
proxy(9080, VIEWER_EMAIL, AUD.viewer);
proxy(9082, "stranger@example.com", AUD.viewer);
proxy(9083, VIEWER_EMAIL, AUD.viewer); // used against the go-live host: wrong audience
proxy(9084, STREAMER2_EMAIL, AUD.streamer);
proxy(9085, STREAMER_EMAIL, AUD.viewer);
console.log(`fake Access up: streamer=${STREAMER_EMAIL} viewer=${VIEWER_EMAIL}`);
