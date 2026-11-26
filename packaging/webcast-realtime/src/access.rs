//! Cloudflare Access JWT verification (RS256) and the allowlist. No I/O: the
//! caller fetches `https://<team>.cloudflareaccess.com/cdn-cgi/access/certs`
//! and passes the JSON in.
//!
//! Access already sits in front of both hostnames; the Worker verifies the token
//! itself (signature, team issuer, this hostname's audience, expiry) so that a
//! misconfigured Access app, a workers.dev/preview URL, or a token for the other
//! hostname can never get through.

use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rsa::pkcs1v15::{Signature, VerifyingKey};
use rsa::signature::Verifier;
use rsa::{BigUint, RsaPublicKey};
use serde::Deserialize;
use sha2::Sha256;

/// Allowed clock skew for exp/nbf.
const SKEW_S: i64 = 60;

#[derive(Debug, PartialEq, Eq)]
pub enum AuthError {
    Missing,
    Malformed,
    Alg,
    UnknownKey,
    Signature,
    Issuer,
    Audience,
    Expired,
    NotYetValid,
    NoEmail,
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

/// Signing keys by `kid`.
#[derive(Clone, Default)]
pub struct KeySet(HashMap<String, RsaPublicKey>);

#[derive(Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    kid: Option<String>,
    kty: String,
    n: Option<String>,
    e: Option<String>,
}

impl KeySet {
    /// Parse the certs endpoint's JSON (`keys` array of RSA JWKs). Non-RSA or
    /// incomplete keys are skipped; an empty result is an error.
    pub fn from_certs_json(json: &str) -> Result<Self, String> {
        let jwks: Jwks = serde_json::from_str(json).map_err(|e| format!("certs json: {e}"))?;
        let mut keys = HashMap::new();
        for k in jwks.keys {
            let (Some(kid), "RSA", Some(n), Some(e)) = (k.kid, k.kty.as_str(), k.n, k.e) else {
                continue;
            };
            let n = URL_SAFE_NO_PAD
                .decode(n)
                .map_err(|e| format!("jwk n: {e}"))?;
            let e = URL_SAFE_NO_PAD
                .decode(e)
                .map_err(|e| format!("jwk e: {e}"))?;
            let key = RsaPublicKey::new(BigUint::from_bytes_be(&n), BigUint::from_bytes_be(&e))
                .map_err(|e| format!("jwk key: {e}"))?;
            keys.insert(kid, key);
        }
        if keys.is_empty() {
            return Err("no usable keys in certs".into());
        }
        Ok(Self(keys))
    }

    pub fn has(&self, kid: &str) -> bool {
        self.0.contains_key(kid)
    }
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Aud {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
struct Claims {
    iss: Option<String>,
    aud: Option<Aud>,
    exp: Option<i64>,
    nbf: Option<i64>,
    email: Option<String>,
}

fn b64json<T: serde::de::DeserializeOwned>(part: &str) -> Result<T, AuthError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(part)
        .map_err(|_| AuthError::Malformed)?;
    serde_json::from_slice(&bytes).map_err(|_| AuthError::Malformed)
}

/// The `kid` a token claims, so the caller can refresh keys on rotation.
pub fn token_kid(token: &str) -> Option<String> {
    let header: Header = b64json(token.split('.').next()?).ok()?;
    header.kid
}

/// Verify an Access JWT; returns the lowercased email.
pub fn verify(
    token: Option<&str>,
    keys: &KeySet,
    team_domain: &str,
    aud: &str,
    now_s: i64,
) -> Result<String, AuthError> {
    let token = token.filter(|t| !t.is_empty()).ok_or(AuthError::Missing)?;
    let mut parts = token.split('.');
    let (Some(h), Some(p), Some(s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(AuthError::Malformed);
    };

    let header: Header = b64json(h)?;
    if header.alg != "RS256" {
        return Err(AuthError::Alg);
    }
    let key = header
        .kid
        .as_deref()
        .and_then(|kid| keys.0.get(kid))
        .ok_or(AuthError::UnknownKey)?;
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(s)
        .map_err(|_| AuthError::Malformed)?;
    let sig = Signature::try_from(sig_bytes.as_slice()).map_err(|_| AuthError::Signature)?;
    VerifyingKey::<Sha256>::new(key.clone())
        .verify(format!("{h}.{p}").as_bytes(), &sig)
        .map_err(|_| AuthError::Signature)?;

    // Only trust the claims once the signature checks out.
    let c: Claims = b64json(p)?;
    if c.iss.as_deref() != Some(team_domain) {
        return Err(AuthError::Issuer);
    }
    let aud_ok = match &c.aud {
        Some(Aud::One(a)) => a == aud,
        Some(Aud::Many(v)) => v.iter().any(|a| a == aud),
        None => false,
    };
    if !aud_ok {
        return Err(AuthError::Audience);
    }
    match c.exp {
        Some(exp) if exp + SKEW_S >= now_s => {}
        _ => return Err(AuthError::Expired),
    }
    if c.nbf.is_some_and(|nbf| nbf - SKEW_S > now_s) {
        return Err(AuthError::NotYetValid);
    }
    // ASCII only: Unicode lowercasing folds some other characters onto ASCII
    // letters (the Kelvin sign becomes "k"), which must never produce an
    // address that matches the allowlist.
    let email = c.email.unwrap_or_default();
    if !email.is_ascii() || !email.contains('@') {
        return Err(AuthError::NoEmail);
    }
    let email = email.trim().to_ascii_lowercase();
    Ok(email)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Streamer,
    Viewer,
}

impl Role {
    /// Streamers may also watch; viewers may not stream.
    pub fn allows(self, needed: Role) -> bool {
        self == Role::Streamer || needed == Role::Viewer
    }
}

/// `ALLOWED_USERS`: JSON object `{ "email": "streamer" | "viewer" }`.
/// Fails closed on anything unexpected.
pub fn parse_allowlist(raw: &str) -> Result<HashMap<String, Role>, String> {
    let map: HashMap<String, Role> =
        serde_json::from_str(raw).map_err(|e| format!("ALLOWED_USERS: {e}"))?;
    for email in map.keys() {
        if !valid_email(email) {
            return Err(format!("ALLOWED_USERS: bad email {email:?}"));
        }
    }
    if map.is_empty() {
        return Err("ALLOWED_USERS is empty".into());
    }
    Ok(map)
}

/// Lowercase, one '@', local part and dotted domain from a conservative charset.
fn valid_email(e: &str) -> bool {
    let Some((local, domain)) = e.split_once('@') else {
        return false;
    };
    let local_ok = !local.is_empty()
        && local
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._%+-".contains(&b));
    let labels: Vec<&str> = domain.split('.').collect();
    let domain_ok = labels.len() >= 2
        && labels.iter().all(|l| {
            !l.is_empty()
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    local_ok && domain_ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::RsaPrivateKey;
    use rsa::pkcs1v15::SigningKey;
    use rsa::signature::{SignatureEncoding, Signer};
    use rsa::traits::PublicKeyParts;
    use serde_json::json;
    use std::sync::OnceLock;

    const TEAM: &str = "https://team.cloudflareaccess.com";
    const NOW: i64 = 1_795_608_000;

    fn aud() -> String {
        "a".repeat(64)
    }

    fn key(seed: u64) -> &'static RsaPrivateKey {
        use rand::SeedableRng;
        static K1: OnceLock<RsaPrivateKey> = OnceLock::new();
        static K2: OnceLock<RsaPrivateKey> = OnceLock::new();
        let cell = if seed == 1 { &K1 } else { &K2 };
        cell.get_or_init(|| {
            let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
            RsaPrivateKey::new(&mut rng, 2048).unwrap()
        })
    }

    fn certs_for(k: &RsaPrivateKey, kid: &str) -> String {
        let p = k.to_public_key();
        json!({ "keys": [
            { "kid": kid, "kty": "RSA", "alg": "RS256", "use": "sig",
              "n": URL_SAFE_NO_PAD.encode(p.n().to_bytes_be()),
              "e": URL_SAFE_NO_PAD.encode(p.e().to_bytes_be()) },
            { "kid": "ec", "kty": "EC" }
        ], "public_cert": {}, "public_certs": [] })
        .to_string()
    }

    fn sign(k: &RsaPrivateKey, header: serde_json::Value, claims: serde_json::Value) -> String {
        let h = URL_SAFE_NO_PAD.encode(header.to_string());
        let p = URL_SAFE_NO_PAD.encode(claims.to_string());
        let sig = SigningKey::<Sha256>::new(k.clone()).sign(format!("{h}.{p}").as_bytes());
        format!("{h}.{p}.{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()))
    }

    fn good_claims() -> serde_json::Value {
        json!({ "iss": TEAM, "aud": [aud()], "exp": NOW + 3600, "iat": NOW, "nbf": NOW,
                "email": "Matt@Example.com", "type": "app" })
    }

    fn check(token: &str) -> Result<String, AuthError> {
        let keys = KeySet::from_certs_json(&certs_for(key(1), "k1")).unwrap();
        verify(Some(token), &keys, TEAM, &aud(), NOW)
    }

    fn with(mut c: serde_json::Value, k: &str, v: serde_json::Value) -> serde_json::Value {
        c[k] = v;
        c
    }

    fn hdr() -> serde_json::Value {
        json!({ "alg": "RS256", "kid": "k1", "typ": "JWT" })
    }

    #[test]
    fn valid_token_gives_lowercase_email() {
        assert_eq!(
            check(&sign(key(1), hdr(), good_claims())),
            Ok("matt@example.com".into())
        );
    }

    #[test]
    fn aud_as_string_accepted() {
        let t = sign(key(1), hdr(), with(good_claims(), "aud", json!(aud())));
        assert_eq!(check(&t), Ok("matt@example.com".into()));
    }

    #[test]
    fn rejects_other_apps_audience() {
        let t = sign(
            key(1),
            hdr(),
            with(good_claims(), "aud", json!(["b".repeat(64)])),
        );
        assert_eq!(check(&t), Err(AuthError::Audience));
    }

    #[test]
    fn rejects_wrong_issuer() {
        let t = sign(
            key(1),
            hdr(),
            with(
                good_claims(),
                "iss",
                json!("https://evil.cloudflareaccess.com"),
            ),
        );
        assert_eq!(check(&t), Err(AuthError::Issuer));
    }

    #[test]
    fn rejects_expired_and_future() {
        let t = sign(key(1), hdr(), with(good_claims(), "exp", json!(NOW - 3600)));
        assert_eq!(check(&t), Err(AuthError::Expired));
        let t = sign(key(1), hdr(), with(good_claims(), "exp", json!(null)));
        assert_eq!(check(&t), Err(AuthError::Expired));
        let t = sign(key(1), hdr(), with(good_claims(), "nbf", json!(NOW + 3600)));
        assert_eq!(check(&t), Err(AuthError::NotYetValid));
    }

    #[test]
    fn rejects_missing_email() {
        let mut c = good_claims();
        c.as_object_mut().unwrap().remove("email");
        assert_eq!(check(&sign(key(1), hdr(), c)), Err(AuthError::NoEmail));
    }

    #[test]
    fn rejects_non_ascii_email() {
        // U+212A (Kelvin sign) lowercases to "k" under Unicode rules.
        let mut c = good_claims();
        c["email"] = serde_json::json!("\u{212A}ate@example.com");
        assert_eq!(check(&sign(key(1), hdr(), c)), Err(AuthError::NoEmail));
        // Plain upper case is still accepted and lowercased.
        let mut c = good_claims();
        c["email"] = serde_json::json!(" Matt@Example.com ");
        assert_eq!(
            check(&sign(key(1), hdr(), c)).as_deref(),
            Ok("matt@example.com")
        );
    }

    #[test]
    fn rejects_other_key_with_same_kid() {
        assert_eq!(
            check(&sign(key(2), hdr(), good_claims())),
            Err(AuthError::Signature)
        );
    }

    #[test]
    fn rejects_unknown_kid() {
        let t = sign(
            key(1),
            json!({ "alg": "RS256", "kid": "nope" }),
            good_claims(),
        );
        assert_eq!(check(&t), Err(AuthError::UnknownKey));
    }

    #[test]
    fn rejects_alg_none_and_hs256() {
        let t = sign(key(1), hdr(), good_claims());
        let rest: Vec<&str> = t.split('.').collect();
        for alg in ["none", "HS256", "rs256"] {
            let h = URL_SAFE_NO_PAD.encode(json!({ "alg": alg, "kid": "k1" }).to_string());
            assert_eq!(
                check(&format!("{h}.{}.{}", rest[1], rest[2])),
                Err(AuthError::Alg)
            );
        }
    }

    #[test]
    fn rejects_tampered_payload() {
        let t = sign(key(1), hdr(), good_claims());
        let rest: Vec<&str> = t.split('.').collect();
        let evil =
            URL_SAFE_NO_PAD.encode(with(good_claims(), "email", json!("evil@x.com")).to_string());
        assert_eq!(
            check(&format!("{}.{evil}.{}", rest[0], rest[2])),
            Err(AuthError::Signature)
        );
    }

    #[test]
    fn rejects_garbage() {
        let keys = KeySet::from_certs_json(&certs_for(key(1), "k1")).unwrap();
        assert_eq!(
            verify(None, &keys, TEAM, &aud(), NOW),
            Err(AuthError::Missing)
        );
        assert_eq!(
            verify(Some(""), &keys, TEAM, &aud(), NOW),
            Err(AuthError::Missing)
        );
        assert_eq!(check("a.b"), Err(AuthError::Malformed));
        assert_eq!(check("a.b.c.d"), Err(AuthError::Malformed));
        assert_eq!(check("!!.!!.!!"), Err(AuthError::Malformed));
    }

    #[test]
    fn keyset_rejects_empty_or_bad_certs() {
        assert!(KeySet::from_certs_json("{\"keys\":[]}").is_err());
        assert!(KeySet::from_certs_json("nope").is_err());
        assert!(
            KeySet::from_certs_json(&certs_for(key(1), "k1"))
                .unwrap()
                .has("k1")
        );
        assert_eq!(
            token_kid(&sign(key(1), hdr(), good_claims())).as_deref(),
            Some("k1")
        );
    }

    #[test]
    fn allowlist_fails_closed() {
        let m = parse_allowlist(r#"{"matt@example.com":"streamer","f+1@x.co":"viewer"}"#).unwrap();
        assert_eq!(m["matt@example.com"], Role::Streamer);
        assert!(parse_allowlist(r#"{"Matt@example.com":"streamer"}"#).is_err());
        assert!(parse_allowlist(r#"{"m@x.co":"admin"}"#).is_err());
        assert!(parse_allowlist(r#"{"m@x":"viewer"}"#).is_err());
        assert!(parse_allowlist(r#"{"a|b@x.co":"viewer"}"#).is_err());
        assert!(parse_allowlist(r#"["m@x.co"]"#).is_err());
        assert!(parse_allowlist("{}").is_err());
        assert!(parse_allowlist("nope").is_err());
    }

    #[test]
    fn roles() {
        assert!(Role::Streamer.allows(Role::Viewer));
        assert!(Role::Streamer.allows(Role::Streamer));
        assert!(Role::Viewer.allows(Role::Viewer));
        assert!(!Role::Viewer.allows(Role::Streamer));
    }
}
