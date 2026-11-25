//! webcast Worker: Access-gated browser screen sharing over Cloudflare Realtime SFU.
//!
//! - `ledger`, `access`, `policy`: pure logic, tested natively (`cargo test`).
//! - `worker_glue` (wasm32 only): HTTP routing, the Durable Object, SFU calls.

pub mod access;
pub mod ledger;
pub mod policy;

#[cfg(target_arch = "wasm32")]
mod glue;
