//! Cloudflare glue (wasm32 only): HTTP routing with Access verification, the
//! Realtime SFU client, and the `Broadcast` Durable Object that persists
//! `policy::State` and performs the SFU calls it decides on.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use worker::wasm_bindgen::JsValue;
use worker::{
    Date, Delay, DurableObject, Env, Fetch, Headers, Method, Request, RequestInit, Response,
    Result, console_error, console_log, durable_object, event,
};

use futures_util::future::{Either, select};

use crate::access::{self, AuthError, KeySet, Role};
use crate::policy::{self, Config, TICK_MS};

const GO_HTML: &str = include_str!("../pages/go.html");
const WATCH_HTML: &str = include_str!("../pages/watch.html");

fn now_ms() -> i64 {
    i64::try_from(Date::now().as_millis()).unwrap_or(i64::MAX)
}

fn var(env: &Env, name: &str) -> Result<String> {
    Ok(env.var(name)?.to_string())
}

// ============================================================== HTTP responses

const SECURITY_HEADERS: [(&str, &str); 5] = [
    ("X-Content-Type-Options", "nosniff"),
    ("Referrer-Policy", "no-referrer"),
    ("X-Frame-Options", "DENY"),
    (
        "Permissions-Policy",
        "camera=(), microphone=(), geolocation=(), display-capture=(self)",
    ),
    ("Strict-Transport-Security", "max-age=31536000"),
];

fn harden(mut resp: Response) -> Result<Response> {
    let h = resp.headers_mut();
    for (k, v) in SECURITY_HEADERS {
        h.set(k, v)?;
    }
    h.set("Cache-Control", "no-store")?;
    Ok(resp)
}

fn text(body: &str, status: u16) -> Result<Response> {
    harden(Response::ok(body)?.with_status(status))
}

fn json_resp(v: &Value, status: u16) -> Result<Response> {
    harden(Response::from_json(v)?.with_status(status))
}

/// Pages carry exactly one inline script; the CSP only allows that script (by hash).
fn page(html: &str) -> Result<Response> {
    let start = html.find("<script>").map(|i| i + "<script>".len());
    let end = html.rfind("</script>");
    let (Some(start), Some(end)) = (start, end) else {
        return Err("page has no script".into());
    };
    let hash = STANDARD.encode(Sha256::digest(&html.as_bytes()[start..end]));
    let csp = [
        "default-src 'none'".to_string(),
        format!("script-src 'sha256-{hash}'"),
        "style-src 'unsafe-inline'".into(),
        "connect-src 'self'".into(),
        "img-src 'self' data:".into(),
        "media-src 'self' blob:".into(),
        "base-uri 'none'".into(),
        "form-action 'none'".into(),
        "frame-ancestors 'none'".into(),
    ]
    .join("; ");
    let mut resp = harden(Response::from_html(html)?)?;
    resp.headers_mut().set("Content-Security-Policy", &csp)?;
    Ok(resp)
}

// ============================================================== Access keys

thread_local! {
    /// (fetched_at_ms, keys). Per isolate.
    static KEYS: RefCell<Option<(i64, KeySet)>> = const { RefCell::new(None) };
}
const KEYS_TTL_MS: i64 = 60 * 60 * 1000;
const KEYS_MIN_REFETCH_MS: i64 = 30 * 1000;

async fn keys_for(team_domain: &str, kid: Option<&str>) -> Result<KeySet> {
    let now = now_ms();
    let cached = KEYS.with(|k| k.borrow().clone());
    if let Some((at, keys)) = &cached {
        let fresh = now - at < KEYS_TTL_MS;
        let knows_kid = kid.is_none_or(|kid| keys.has(kid));
        // Refetch on expiry or an unknown kid (key rotation), but at most every 30 s.
        if (fresh && knows_kid) || now - at < KEYS_MIN_REFETCH_MS {
            return Ok(keys.clone());
        }
    }
    let url = format!("{team_domain}/cdn-cgi/access/certs");
    let mut resp = Fetch::Url(url.parse()?).send().await?;
    if resp.status_code() != 200 {
        return Err(format!("certs fetch: HTTP {}", resp.status_code()).into());
    }
    let keys = KeySet::from_certs_json(&resp.text().await?).map_err(worker::Error::from)?;
    KEYS.with(|k| *k.borrow_mut() = Some((now, keys.clone())));
    Ok(keys)
}

// ============================================================== the Worker

struct Site {
    kind: &'static str,
    aud: String,
    need: Role,
}

fn site_for(env: &Env, host: &str) -> Result<Option<Site>> {
    if host == var(env, "STREAMER_HOST")? {
        return Ok(Some(Site {
            kind: "golive",
            aud: var(env, "STREAMER_AUD")?,
            need: Role::Streamer,
        }));
    }
    if host == var(env, "VIEWER_HOST")? {
        return Ok(Some(Site {
            kind: "watch",
            aud: var(env, "VIEWER_AUD")?,
            need: Role::Viewer,
        }));
    }
    Ok(None)
}

#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: worker::Context) -> Result<Response> {
    match handle(req, &env).await {
        Ok(r) => Ok(r),
        Err(e) => {
            console_error!("unhandled: {e}");
            json_resp(&json!({ "error": "server error, try again" }), 500)
        }
    }
}

async fn handle(mut req: Request, env: &Env) -> Result<Response> {
    let url = req.url()?;
    let host = url.host_str().unwrap_or_default().to_string();
    let Some(site) = site_for(env, &host)? else {
        return text("Not found", 404);
    };

    // 1. Cloudflare Access token for *this hostname's* application.
    let token = req.headers().get("Cf-Access-Jwt-Assertion")?;
    let team = var(env, "TEAM_DOMAIN")?;
    let kid = token.as_deref().and_then(access::token_kid);
    let keys = keys_for(&team, kid.as_deref()).await?; // certs failure → 500, fail closed
    let now_s = now_ms() / 1000;
    let email = match access::verify(token.as_deref(), &keys, &team, &site.aud, now_s) {
        Ok(e) => e,
        Err(e) => {
            log_reject(&site, &e);
            return text("Forbidden", 403);
        }
    };
    // 2. Our allowlist and role.
    let allow =
        access::parse_allowlist(&var(env, "ALLOWED_USERS")?).map_err(worker::Error::from)?;
    if !allow.get(&email).is_some_and(|r| r.allows(site.need)) {
        console_log!("allowlist rejected {email} on {}", site.kind);
        return text(
            "Forbidden: you're signed in, but not on this server's list.",
            403,
        );
    }

    let path = url.path().to_string();
    if req.method() == Method::Get && path == "/" {
        return page(if site.kind == "golive" {
            GO_HTML
        } else {
            WATCH_HTML
        });
    }
    if req.method() == Method::Get && path == "/api/status" {
        let (mut v, _) = call_do(env, "status", json!({ "email": email })).await?;
        v["watch_url"] = json!(format!("https://{}/", var(env, "VIEWER_HOST")?));
        v["golive_url"] = json!(format!("https://{}/", var(env, "STREAMER_HOST")?));
        return json_resp(&v, 200);
    }

    if req.method() == Method::Get && path == "/api/thumb" && site.kind == "watch" {
        let stream = url
            .query_pairs()
            .find(|(k, _)| k == "s")
            .map(|(_, v)| json!(v));
        if !valid_stream_id(stream.as_ref()) {
            return text("Not found", 404);
        }
        let (v, status) = call_do(env, "thumb", json!({ "stream": stream })).await?;
        let jpeg = v["jpeg"].as_str().and_then(decode_thumb);
        return match (status, jpeg) {
            (200, Some(bytes)) => {
                let mut resp = harden(Response::from_bytes(bytes)?)?;
                resp.headers_mut().set("Content-Type", "image/jpeg")?;
                Ok(resp)
            }
            _ => text("Not found", 404),
        };
    }

    // State-changing calls: same-origin JSON POSTs only.
    if req.method() != Method::Post {
        return text("Method not allowed", 405);
    }
    // In production this is exactly https://<host>.
    let origin = url.origin().ascii_serialization();
    if req.headers().get("Origin")?.as_deref() != Some(origin.as_str()) {
        return text("Forbidden", 403);
    }
    let is_json = req
        .headers()
        .get("Content-Type")?
        .is_some_and(|c| c.starts_with("application/json"));
    let body = req.text().await?;
    if !is_json || body.len() > 200_000 {
        return json_resp(&json!({ "error": "bad request" }), 400);
    }
    let Ok(mut body) = serde_json::from_str::<Value>(&body) else {
        return json_resp(&json!({ "error": "bad request" }), 400);
    };
    if !body.is_object() {
        return json_resp(&json!({ "error": "bad request" }), 400);
    }

    let op = match (site.kind, path.as_str()) {
        ("golive", "/api/publish") => "publish",
        ("golive", "/api/stop") => "stop",
        ("golive", "/api/heartbeat") | ("watch", "/api/heartbeat") => "heartbeat",
        ("watch", "/api/watch") => "watch",
        ("watch", "/api/watch/answer") => "answer",
        ("watch", "/api/leave") => "leave",
        _ => return text("Not found", 404),
    };
    if matches!(op, "answer" | "stop") && !valid_session_id(body.get("session_id")) {
        return json_resp(&json!({ "error": "bad request" }), 400);
    }
    // One call covers every feed a page has.
    if matches!(op, "heartbeat" | "leave") {
        let ids = body.get("session_ids").and_then(Value::as_array);
        let ok = ids.is_some_and(|a| {
            (1..=MAX_SESSIONS_PER_CALL).contains(&a.len())
                && a.iter().all(|v| valid_session_id(Some(v)))
        });
        if !ok {
            return json_resp(&json!({ "error": "bad request" }), 400);
        }
    }
    if op == "watch" && !valid_stream_id(body.get("stream")) {
        return json_resp(&json!({ "error": "bad request" }), 400);
    }
    // A screenshot may ride along with a streamer's heartbeat. A bad one is
    // dropped, never allowed to fail the heartbeat that keeps the stream alive.
    if let Some(obj) = body.as_object_mut()
        && let Some(thumb) = obj.remove("thumb")
        && site.kind == "golive"
        && op == "heartbeat"
        && thumb.as_str().and_then(decode_thumb).is_some()
    {
        obj.insert("thumb".into(), thumb);
    }
    // The identity comes from the verified token, never from the client.
    body["email"] = json!(email);
    let (v, status) = call_do(env, op, body).await?;
    json_resp(&v, status)
}

fn log_reject(site: &Site, e: &AuthError) {
    console_log!("auth rejected on {}: {e}", site.kind);
}

const MAX_SESSIONS_PER_CALL: usize = 16;

fn valid_session_id(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(|s| {
        (8..=128).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

const MAX_THUMB_BYTES: usize = 80_000;

/// Base64 → bytes, only if it is a JPEG of a sane size.
fn decode_thumb(b64: &str) -> Option<Vec<u8>> {
    if b64.len() > MAX_THUMB_BYTES * 4 / 3 + 4 {
        return None;
    }
    let bytes = STANDARD.decode(b64).ok()?;
    let jpeg = bytes.len() >= 4
        && bytes.len() <= MAX_THUMB_BYTES
        && bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        && bytes.ends_with(&[0xFF, 0xD9]);
    jpeg.then_some(bytes)
}

/// Stream ids are ours: 24 lowercase hex characters.
fn valid_stream_id(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(|s| {
        s.len() == 24
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Forward to the single Broadcast object. Returns (json, http status).
async fn call_do(env: &Env, op: &str, body: Value) -> Result<(Value, u16)> {
    let stub = env
        .durable_object("BROADCAST")?
        .id_from_name("main")?
        .get_stub()?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_body(Some(JsValue::from_str(&body.to_string())));
    let req = Request::new_with_init(&format!("https://broadcast/{op}"), &init)?;
    let mut resp = stub.fetch_with_request(req).await?;
    let status = resp.status_code();
    let v: Value =
        serde_json::from_str(&resp.text().await?).unwrap_or(json!({ "error": "server error" }));
    Ok((v, status))
}

// ============================================================== SFU client

const SFU_TIMEOUT_SECS: u64 = 10;

struct Sfu {
    app_id: String,
    token: String,
}

#[derive(Debug)]
struct SfuError {
    status: u16,
    code: Option<String>,
    msg: String,
}

impl From<SfuError> for worker::Error {
    fn from(e: SfuError) -> Self {
        worker::Error::from(e.msg)
    }
}

impl Sfu {
    fn from_env(env: &Env) -> Result<Self> {
        Ok(Self {
            app_id: var(env, "REALTIME_APP_ID")?,
            token: env.secret("REALTIME_APP_TOKEN")?.to_string(),
        })
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> std::result::Result<Value, SfuError> {
        let err = |status, code, msg: String| SfuError { status, code, msg };
        let headers = Headers::new();
        let set = |k: &str, v: &str| headers.set(k, v).map_err(|e| err(0, None, e.to_string()));
        set("Authorization", &format!("Bearer {}", self.token))?;
        set("Content-Type", "application/json")?;
        let mut init = RequestInit::new();
        init.with_method(method.clone())
            .with_headers(headers.clone());
        if let Some(b) = body {
            init.with_body(Some(JsValue::from_str(&b.to_string())));
        }
        let url = format!(
            "https://rtc.live.cloudflare.com/v1/apps/{}{path}",
            self.app_id
        );
        let req = Request::new_with_init(&url, &init).map_err(|e| err(0, None, e.to_string()))?;
        // Every operation, and the safety timer, waits on one lock while this
        // runs, so a stalled SFU must not be able to hold it for long.
        let exchange = async {
            let mut resp = Fetch::Request(req).send().await?;
            let status = resp.status_code();
            Ok::<_, worker::Error>((status, resp.text().await.unwrap_or_default()))
        };
        let timeout = Delay::from(Duration::from_secs(SFU_TIMEOUT_SECS));
        let (status, text) = match select(Box::pin(exchange), Box::pin(timeout)).await {
            Either::Left((done, _)) => done.map_err(|e| err(0, None, e.to_string()))?,
            Either::Right(_) => {
                return Err(err(0, None, format!("SFU {method:?} {path}: timed out")));
            }
        };
        let v: Value = serde_json::from_str(&text).unwrap_or(json!({}));
        let code = v
            .get("errorCode")
            .and_then(Value::as_str)
            .map(str::to_string);
        if !(200..300).contains(&status) || code.is_some() {
            let desc = v
                .get("errorDescription")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return Err(err(
                status,
                code.clone(),
                format!(
                    "SFU {method:?} {path}: {status} {} {desc}",
                    code.unwrap_or_default()
                ),
            ));
        }
        Ok(v)
    }

    fn check_tracks(v: &Value, what: &str) -> std::result::Result<(), SfuError> {
        let bad: Vec<String> = v["tracks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| {
                t.get("errorCode")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();
        if bad.is_empty() {
            Ok(())
        } else {
            Err(SfuError {
                status: 200,
                code: None,
                msg: format!("{what}: {}", bad.join(", ")),
            })
        }
    }

    async fn new_session(&self) -> std::result::Result<String, SfuError> {
        let v = self.call(Method::Post, "/sessions/new", None).await?;
        v["sessionId"].as_str().map(str::to_string).ok_or(SfuError {
            status: 200,
            code: None,
            msg: "no sessionId".into(),
        })
    }

    async fn push(
        &self,
        sid: &str,
        offer: &str,
        tracks: &[(String, String)],
    ) -> std::result::Result<String, SfuError> {
        let tracks: Vec<Value> = tracks
            .iter()
            .map(|(mid, name)| json!({ "location": "local", "mid": mid, "trackName": name }))
            .collect();
        let v = self
            .call(
                Method::Post,
                &format!("/sessions/{sid}/tracks/new"),
                Some(json!({ "sessionDescription": { "type": "offer", "sdp": offer }, "tracks": tracks })),
            )
            .await?;
        Self::check_tracks(&v, "push")?;
        v["sessionDescription"]["sdp"]
            .as_str()
            .map(str::to_string)
            .ok_or(SfuError {
                status: 200,
                code: None,
                msg: "no answer".into(),
            })
    }

    /// Returns (sfu offer sdp, mids).
    async fn pull(
        &self,
        sid: &str,
        publisher: &str,
        names: &[String],
    ) -> std::result::Result<(String, Vec<String>), SfuError> {
        let tracks: Vec<Value> = names
            .iter()
            .map(|n| json!({ "location": "remote", "sessionId": publisher, "trackName": n }))
            .collect();
        let v = self
            .call(
                Method::Post,
                &format!("/sessions/{sid}/tracks/new"),
                Some(json!({ "tracks": tracks })),
            )
            .await?;
        Self::check_tracks(&v, "pull")?;
        let offer = v["sessionDescription"]["sdp"]
            .as_str()
            .map(str::to_string)
            .ok_or(SfuError {
                status: 200,
                code: None,
                msg: "no offer".into(),
            })?;
        let mids = v["tracks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.get("mid").map(mid_string))
            .collect();
        Ok((offer, mids))
    }

    async fn renegotiate(&self, sid: &str, answer: &str) -> std::result::Result<(), SfuError> {
        self.call(
            Method::Put,
            &format!("/sessions/{sid}/renegotiate"),
            Some(json!({ "sessionDescription": { "type": "answer", "sdp": answer } })),
        )
        .await
        .map(|_| ())
    }

    /// Force-close; returns the mids now closed ("already closed" counts).
    async fn force_close(
        &self,
        sid: &str,
        mids: &[String],
    ) -> std::result::Result<Vec<String>, SfuError> {
        if mids.is_empty() {
            return Ok(vec![]);
        }
        let tracks: Vec<Value> = mids.iter().map(|m| json!({ "mid": m })).collect();
        let v = self
            .call(
                Method::Put,
                &format!("/sessions/{sid}/tracks/close"),
                Some(json!({ "tracks": tracks, "force": true })),
            )
            .await?;
        let reported: HashMap<String, Option<String>> = v["tracks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| {
                let mid = t.get("mid").map(mid_string)?;
                Some((
                    mid,
                    t.get("errorCode")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                ))
            })
            .collect();
        Ok(mids
            .iter()
            .filter(|m| {
                matches!(reported.get(*m), Some(None))
                    || matches!(reported.get(*m), Some(Some(c)) if c == "close_track_error")
            })
            .cloned()
            .collect())
    }
}

fn mid_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

// ============================================================== Durable Object

const STATE_KEY: &str = "state";

#[durable_object]
pub struct Broadcast {
    state: worker::State,
    env: Env,
    /// Serializes every operation (incl. alarms) so read-modify-write across an
    /// SFU await can never interleave and lose an update.
    lock: futures_util::lock::Mutex<()>,
}

#[derive(Deserialize)]
struct PublishBody {
    email: String,
    sdp: String,
    tracks: Vec<TrackIn>,
}

#[derive(Deserialize)]
struct TrackIn {
    mid: Value,
    track_name: String,
}

#[derive(Deserialize)]
struct SessionBody {
    email: String,
    session_id: String,
    #[serde(default)]
    sdp: Option<String>,
}

#[derive(Deserialize)]
struct SessionsBody {
    email: String,
    session_ids: Vec<String>,
    /// A streamer's latest screenshot (base64 JPEG, already validated).
    #[serde(default)]
    thumb: Option<String>,
}

#[derive(Deserialize)]
struct StreamBody {
    stream: String,
}

fn thumb_key(stream_id: &str) -> String {
    format!("thumb:{stream_id}")
}

#[derive(Deserialize)]
struct EmailBody {
    email: String,
}

#[derive(Deserialize)]
struct WatchBody {
    email: String,
    stream: String,
}

/// What other people see instead of an email address: its part before the `@`.
fn display_name(email: &str) -> String {
    let name: String = email
        .split('@')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(24)
        .collect();
    if name.is_empty() {
        "someone".into()
    } else {
        name
    }
}

fn refusal(msg: impl Into<String>) -> Result<Response> {
    Ok(Response::from_json(&json!({ "error": msg.into() }))?.with_status(409))
}

impl Broadcast {
    fn cfg(&self) -> Result<Config> {
        let num = |k: &str| -> Result<f64> {
            let v: f64 = var(&self.env, k)?.parse().map_err(|_| format!("bad {k}"))?;
            if v.is_finite() && v > 0.0 {
                Ok(v)
            } else {
                Err(format!("bad {k}").into())
            }
        };
        Ok(Config {
            budget_gb: num("BUDGET_GB")?,
            mbps: num("ACCOUNTING_MBPS")?,
            max_streams: num("MAX_STREAMS")? as u32,
            max_feeds: num("MAX_FEEDS")? as u32,
            max_per_email: num("MAX_FEEDS_PER_PERSON")? as u32,
            max_stream_ms: (num("MAX_STREAM_MINUTES")? * 60_000.0) as i64,
        })
    }

    async fn load(&self) -> Result<policy::State> {
        let mut st: policy::State = self
            .state
            .storage()
            .get(STATE_KEY)
            .await?
            .unwrap_or_else(|| policy::State::new(now_ms()));
        if st.migrate(now_ms()) {
            console_log!("migrated state from the single-stream version");
            self.save(&st).await?;
        }
        Ok(st)
    }

    /// Persist what changed since `loaded` and drop the screenshots of streams that ended.
    async fn persist(&self, loaded: &policy::State, st: &policy::State) -> Result<()> {
        if st.needs_saving(loaded) {
            self.save(st).await?;
        }
        for id in loaded
            .streams
            .keys()
            .filter(|id| !st.streams.contains_key(*id))
        {
            self.state.storage().delete(&thumb_key(id)).await?;
        }
        Ok(())
    }

    /// End of an operation: persist, and make sure the safety timer is running.
    async fn finish(&self, loaded: &policy::State, st: &policy::State) -> Result<()> {
        self.persist(loaded, st).await?;
        if st.needs_tick() {
            self.ensure_alarm().await?;
        }
        Ok(())
    }

    async fn save(&self, st: &policy::State) -> Result<()> {
        self.state.storage().put(STATE_KEY, st).await
    }

    async fn ensure_alarm(&self) -> Result<()> {
        if self.state.storage().get_alarm().await?.is_none() {
            self.state.storage().set_alarm(TICK_MS).await?;
        }
        Ok(())
    }

    /// Try to close everything queued; failures stay queued (and keep being charged).
    async fn drain_closing(&self, st: &mut policy::State) {
        if st.closing.is_empty() {
            return;
        }
        let sfu = match Sfu::from_env(&self.env) {
            Ok(s) => s,
            Err(e) => {
                console_error!("close: SFU not configured: {e}");
                return;
            }
        };
        for c in st.closing.clone() {
            match sfu.force_close(&c.session_id, &c.mids).await {
                Ok(closed) => st.closed(&c.session_id, &closed),
                Err(e)
                    if matches!(e.status, 404 | 410) || e.code.as_deref() == Some("not_found") =>
                {
                    st.session_gone(&c.session_id)
                }
                // 425 session_error: the session isn't connected. That is what the
                // SFU answers for one that never connected and for one it no
                // longer knows, so it is retried for a while and then dropped.
                Err(e) if e.status == 425 => {
                    if st.close_not_ready(&c.session_id, now_ms()) {
                        console_error!("close {}: never connected, dropped", c.session_id);
                    }
                }
                Err(e) => {
                    console_error!("close {} failed: {}", c.session_id, e.msg);
                    if e.status == 0 {
                        break; // unreachable or timed out: try again on the next tick
                    }
                }
            }
        }
    }

    fn random_hex() -> Result<String> {
        let mut b = [0u8; 12];
        getrandom::getrandom(&mut b).map_err(|e| format!("no randomness: {e}"))?;
        Ok(b.iter().map(|x| format!("{x:02x}")).collect())
    }

    async fn op(&self, op: &str, body: &str) -> Result<Response> {
        let cfg = self.cfg()?;
        let mut st = self.load().await?;
        let loaded = st.clone();
        let resp = match op {
            // Read-only: a screenshot is served only while its stream is live.
            "thumb" => {
                let b: StreamBody = serde_json::from_str(body)?;
                let jpeg: Option<String> = if st.is_live(&b.stream) {
                    self.state.storage().get(&thumb_key(&b.stream)).await?
                } else {
                    None
                };
                return match jpeg {
                    Some(j) => Response::from_json(&json!({ "jpeg": j })),
                    None => Ok(Response::from_json(&json!({}))?.with_status(404)),
                };
            }
            "status" => {
                let b: EmailBody = serde_json::from_str(body)?;
                st.settle(now_ms(), &cfg);
                Response::from_json(&st.status(now_ms(), &cfg, Some(&b.email)))
            }
            "publish" => {
                let resp = self.publish(&mut st, &cfg, body).await;
                self.finish(&loaded, &st).await?;
                return resp;
            }
            "stop" => {
                let b: SessionBody = serde_json::from_str(body)?;
                st.end_stream(&b.email, &b.session_id, now_ms(), &cfg);
                self.drain_closing(&mut st).await;
                Response::from_json(&json!({ "ok": true }))
            }
            "watch" => {
                let resp = self.watch(&mut st, &cfg, body).await;
                self.finish(&loaded, &st).await?;
                return resp;
            }
            "answer" => {
                let b: SessionBody = serde_json::from_str(body)?;
                let Some(sdp) = b.sdp.filter(|s| s.len() <= 100_000) else {
                    return refusal("bad answer");
                };
                if !st.owns_viewer(&b.email, &b.session_id) {
                    return refusal("unknown session");
                }
                Sfu::from_env(&self.env)?
                    .renegotiate(&b.session_id, &sdp)
                    .await?;
                Response::from_json(&json!({ "ok": true }))
            }
            "leave" => {
                let b: SessionsBody = serde_json::from_str(body)?;
                for sid in &b.session_ids {
                    st.leave(&b.email, sid, now_ms(), &cfg);
                }
                self.drain_closing(&mut st).await;
                Response::from_json(&json!({ "ok": true }))
            }
            "heartbeat" => {
                let b: SessionsBody = serde_json::from_str(body)?;
                let now = now_ms();
                let alive: Vec<&String> = b
                    .session_ids
                    .iter()
                    .filter(|sid| st.heartbeat(&b.email, sid, now, &cfg))
                    .collect();
                let mut v = serde_json::to_value(st.status(now, &cfg, Some(&b.email)))?;
                v["alive"] = json!(alive);
                // Only the owner of a live stream can set its screenshot.
                if let (Some(thumb), [sid]) = (&b.thumb, b.session_ids.as_slice())
                    && let Some(stream) = st.owns_stream(&b.email, sid)
                {
                    self.state.storage().put(&thumb_key(&stream), thumb).await?;
                }
                Response::from_json(&v)
            }
            _ => return Response::error("Not found", 404),
        };
        self.finish(&loaded, &st).await?;
        resp
    }

    async fn publish(&self, st: &mut policy::State, cfg: &Config, body: &str) -> Result<Response> {
        let b: PublishBody = serde_json::from_str(body)?;
        if b.sdp.len() > 100_000 || b.tracks.is_empty() || b.tracks.len() > 2 {
            return refusal("bad offer");
        }
        let tracks: Vec<(String, String)> = b
            .tracks
            .iter()
            .map(|t| (mid_string(&t.mid), t.track_name.clone()))
            .collect();
        let names: Vec<String> = tracks.iter().map(|(_, n)| n.clone()).collect();
        let unique = names.iter().collect::<std::collections::HashSet<_>>().len() == names.len();
        if !unique || names.iter().any(|n| n != "video" && n != "audio") {
            return refusal("bad tracks");
        }
        let now = now_ms();
        let stream_id = Self::random_hex()?;
        if let Err(r) = st.begin_publish(&b.email, &display_name(&b.email), &stream_id, now, cfg) {
            self.drain_closing(st).await;
            self.save(st).await?;
            return refusal(r.0);
        }
        self.drain_closing(st).await; // e.g. our own previous stream
        self.save(st).await?; // reservation persisted before any SFU call
        self.ensure_alarm().await?;

        let sfu = Sfu::from_env(&self.env)?;
        let result = async {
            let sid = sfu.new_session().await?;
            let answer = sfu.push(&sid, &b.sdp, &tracks).await?;
            Ok::<_, SfuError>((sid, answer))
        }
        .await;
        match result {
            Ok((sid, answer)) => {
                let mids = tracks.iter().map(|(m, _)| m.clone()).collect();
                let ok = st.complete_publish(&stream_id, sid.clone(), mids, names, now_ms());
                self.save(st).await?;
                if !ok {
                    return refusal("stream start was cancelled");
                }
                Response::from_json(
                    &json!({ "session_id": sid, "stream": stream_id, "answer": answer, "ends_at": now + cfg.max_stream_ms }),
                )
            }
            Err(e) => {
                st.abort_publish(&stream_id);
                self.save(st).await?;
                Err(e.into())
            }
        }
    }

    async fn watch(&self, st: &mut policy::State, cfg: &Config, body: &str) -> Result<Response> {
        let b: WatchBody = serde_json::from_str(body)?;
        let placeholder = format!("pending-{}", Self::random_hex()?);
        let ticket = match st.begin_view(&b.email, &b.stream, &placeholder, now_ms(), cfg) {
            Ok(t) => t,
            Err(r) => {
                self.save(st).await?;
                return refusal(r.0);
            }
        };
        self.save(st).await?; // reserved slot is persisted (and charged) before the SFU call
        self.ensure_alarm().await?;

        let sfu = Sfu::from_env(&self.env)?;
        let result = async {
            let sid = sfu.new_session().await?;
            let (offer, mids) = sfu
                .pull(&sid, &ticket.publisher_session, &ticket.track_names)
                .await?;
            Ok::<_, SfuError>((sid, offer, mids))
        }
        .await;
        match result {
            Ok((sid, offer, mids)) => {
                let ok = st.complete_view(
                    &placeholder,
                    sid.clone(),
                    mids,
                    &ticket.publisher_session,
                    now_ms(),
                    cfg,
                );
                if !ok {
                    self.drain_closing(st).await;
                }
                self.save(st).await?;
                if !ok {
                    return refusal("the stream ended");
                }
                Response::from_json(&json!({ "session_id": sid, "offer": offer }))
            }
            Err(e) => {
                st.abort_view(&placeholder);
                self.save(st).await?;
                Err(e.into())
            }
        }
    }
}

impl DurableObject for Broadcast {
    fn new(state: worker::State, env: Env) -> Self {
        Self {
            state,
            env,
            lock: futures_util::lock::Mutex::new(()),
        }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        let _guard = self.lock.lock().await;
        let op = req.path().trim_start_matches('/').to_string();
        let body = req.text().await?;
        match self.op(&op, &body).await {
            Ok(r) => Ok(r),
            Err(e) => {
                console_error!("broadcast {op}: {e}");
                Ok(
                    Response::from_json(&json!({ "error": "server error, try again" }))?
                        .with_status(500),
                )
            }
        }
    }

    async fn alarm(&self) -> Result<Response> {
        // The next run is scheduled before anything that can fail or wait, so
        // no error below can leave the timer stopped. It is only cancelled at
        // the very end, once nothing is left to watch.
        self.state.storage().set_alarm(TICK_MS).await?;
        let _guard = self.lock.lock().await;
        let cfg = self.cfg()?;
        let mut st = self.load().await?;
        let loaded = st.clone();
        for c in st.tick(now_ms(), &cfg) {
            console_error!(
                "gave up closing {} after {} minutes of failures; no longer charged",
                c.session_id,
                (now_ms() - c.since) / 60_000
            );
        }
        self.drain_closing(&mut st).await;
        self.persist(&loaded, &st).await?;
        if !st.needs_tick() {
            self.state.storage().delete_alarm().await?;
        }
        Response::ok("ok")
    }
}
