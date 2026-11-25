//! The broadcast state machine: who is connected, what we've used, and every
//! rule that protects the bill. Pure (no I/O, time passed in), so it's tested
//! exhaustively here; the Durable Object only persists this state and performs
//! the SFU calls it asks for.
//!
//! Money-safety rules:
//! - Every viewer session (including ones being set up or torn down) is charged
//!   at `Config::mbps` (pessimistic) for every millisecond it exists.
//! - Nobody is admitted unless the rolling-window budget has room for them for
//!   the next `ADMIT_HEADROOM_MS`; each tick, if the current audience would
//!   breach the budget within `STOP_HEADROOM_MS`, everything is stopped.
//! - Streams end after `max_stream_ms`; sessions that stop heartbeating are cut.
//! - Anything that fails to close stays in `closing`, keeps being charged, and is
//!   retried every tick.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ledger::{self, Buckets};

pub const TICK_MS: i64 = 30_000;
pub const HEARTBEAT_TIMEOUT_MS: i64 = 60_000;
/// Stop everything once the current audience would breach the budget within
/// this long. It covers alarm delays and SFU close calls that need retries
/// (sessions keep costing money until a close actually succeeds).
pub const STOP_HEADROOM_MS: i64 = 5 * 60_000;
/// Only admit someone if there's room for the new audience for this long, so a
/// new viewer isn't cut off moments after joining.
pub const ADMIT_HEADROOM_MS: i64 = 2 * STOP_HEADROOM_MS;

#[derive(Clone, Debug)]
pub struct Config {
    pub budget_gb: f64,
    pub mbps: f64,
    pub max_viewers: u32,
    pub max_per_email: u32,
    pub max_stream_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub publisher: Option<Publisher>,
    /// Keyed by SFU session id (or a `pending-…` placeholder while being set up).
    pub viewers: BTreeMap<String, Viewer>,
    pub closing: Vec<Closing>,
    pub buckets: Buckets,
    pub last_charge: i64,
    pub last_stop: Option<Stop>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Publisher {
    pub email: String,
    /// `None` while the SFU session is being created.
    pub session_id: Option<String>,
    pub mids: Vec<String>,
    pub track_names: Vec<String>,
    pub started_at: i64,
    pub last_seen: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Viewer {
    pub email: String,
    pub mids: Vec<String>,
    pub joined_at: i64,
    pub last_seen: i64,
    pub pending: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Closing {
    pub session_id: String,
    pub mids: Vec<String>,
    pub since: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stop {
    pub reason: String,
    pub at: i64,
}

/// A refusal the client should see (stream full, budget used, …).
#[derive(Debug, PartialEq)]
pub struct Refusal(pub String);

#[derive(Debug, Serialize, PartialEq)]
pub struct Status {
    pub live: bool,
    pub started_at: Option<i64>,
    pub ends_at: Option<i64>,
    pub viewers: u32,
    pub max_viewers: u32,
    pub last_stop: Option<Stop>,
    pub used_gb: f64,
    pub budget_gb: f64,
    pub relief_day: Option<String>,
}

/// What a viewer needs to subscribe.
#[derive(Debug, PartialEq)]
pub struct ViewTicket {
    pub publisher_session: String,
    pub track_names: Vec<String>,
}

impl State {
    pub fn new(now: i64) -> Self {
        Self {
            last_charge: now,
            ..Self::default()
        }
    }

    /// Sessions we must assume are receiving media right now.
    pub fn audience(&self) -> u32 {
        u32::try_from(self.viewers.len() + self.closing.len()).unwrap_or(u32::MAX)
    }

    fn active_viewers(&self, email: Option<&str>) -> u32 {
        let n = self
            .viewers
            .values()
            .filter(|v| email.is_none_or(|e| v.email == e))
            .count();
        u32::try_from(n).unwrap_or(u32::MAX)
    }

    /// Charge the ledger up to `now`. Every operation starts with this.
    pub fn settle(&mut self, now: i64, cfg: &Config) {
        if now > self.last_charge {
            let audience = self.audience();
            ledger::charge(&mut self.buckets, self.last_charge, now, audience, cfg.mbps);
            self.last_charge = now;
        }
    }

    fn room_for(&self, viewers: u32, horizon_ms: i64, now: i64, cfg: &Config) -> bool {
        ledger::within_budget(
            &self.buckets,
            now,
            viewers,
            cfg.mbps,
            horizon_ms,
            cfg.budget_gb,
        )
    }

    fn budget_refusal(&self, now: i64) -> Refusal {
        let used = ledger::window_total(&self.buckets, now);
        let when = ledger::relief_day(&self.buckets, now)
            .map(|d| format!("; it frees up from {d}"))
            .unwrap_or_default();
        Refusal(format!(
            "the monthly safety budget is used up ({used:.0} GB){when}"
        ))
    }

    // ------------------------------------------------------------ streamer

    /// Reserve the stream for `email`. Call `complete_publish` or `abort_publish` after the SFU call.
    pub fn begin_publish(&mut self, email: &str, now: i64, cfg: &Config) -> Result<(), Refusal> {
        self.settle(now, cfg);
        if let Some(p) = &self.publisher {
            if p.email != email {
                return Err(Refusal("someone else is already live".into()));
            }
            self.stop_all("restarted", now);
        }
        if !self.room_for(self.audience() + 1, ADMIT_HEADROOM_MS, now, cfg) {
            return Err(self.budget_refusal(now));
        }
        self.publisher = Some(Publisher {
            email: email.into(),
            session_id: None,
            mids: vec![],
            track_names: vec![],
            started_at: now,
            last_seen: now,
        });
        Ok(())
    }

    /// Returns false if the reservation is gone (caller must close the new session).
    pub fn complete_publish(
        &mut self,
        email: &str,
        session_id: String,
        mids: Vec<String>,
        track_names: Vec<String>,
        now: i64,
    ) -> bool {
        match &mut self.publisher {
            Some(p) if p.email == email && p.session_id.is_none() => {
                p.session_id = Some(session_id);
                p.mids = mids;
                p.track_names = track_names;
                p.last_seen = now;
                self.last_stop = None;
                true
            }
            _ => {
                self.closing.push(Closing {
                    session_id,
                    mids,
                    since: now,
                });
                false
            }
        }
    }

    pub fn abort_publish(&mut self, email: &str) {
        if self
            .publisher
            .as_ref()
            .is_some_and(|p| p.email == email && p.session_id.is_none())
        {
            self.publisher = None;
        }
    }

    pub fn end_stream(&mut self, email: &str, now: i64, cfg: &Config) {
        self.settle(now, cfg);
        if self.publisher.as_ref().is_some_and(|p| p.email == email) {
            self.stop_all("stopped by the streamer", now);
        }
    }

    // ------------------------------------------------------------ viewers

    /// Reserve a viewer slot under `placeholder`.
    pub fn begin_view(
        &mut self,
        email: &str,
        placeholder: &str,
        now: i64,
        cfg: &Config,
    ) -> Result<ViewTicket, Refusal> {
        self.settle(now, cfg);
        let Some((publisher_session, track_names)) = self
            .publisher
            .as_ref()
            .and_then(|p| p.session_id.clone().map(|s| (s, p.track_names.clone())))
        else {
            return Err(Refusal("not live right now".into()));
        };
        if self.active_viewers(None) >= cfg.max_viewers {
            return Err(Refusal(format!(
                "the stream is full ({} viewers)",
                cfg.max_viewers
            )));
        }
        if self.active_viewers(Some(email)) >= cfg.max_per_email {
            return Err(Refusal(format!(
                "you already have {} windows watching; close one first",
                cfg.max_per_email
            )));
        }
        if !self.room_for(self.audience() + 1, ADMIT_HEADROOM_MS, now, cfg) {
            return Err(self.budget_refusal(now));
        }
        self.viewers.insert(
            placeholder.into(),
            Viewer {
                email: email.into(),
                mids: vec![],
                joined_at: now,
                last_seen: now,
                pending: true,
            },
        );
        Ok(ViewTicket {
            publisher_session,
            track_names,
        })
    }

    /// Returns false if the stream changed meanwhile (the new session is queued for closing).
    pub fn complete_view(
        &mut self,
        placeholder: &str,
        session_id: String,
        mids: Vec<String>,
        publisher_session: &str,
        now: i64,
        cfg: &Config,
    ) -> bool {
        self.settle(now, cfg);
        let Some(reserved) = self.viewers.remove(placeholder) else {
            self.closing.push(Closing {
                session_id,
                mids,
                since: now,
            });
            return false;
        };
        let same_stream = self
            .publisher
            .as_ref()
            .is_some_and(|p| p.session_id.as_deref() == Some(publisher_session));
        if !same_stream {
            self.closing.push(Closing {
                session_id,
                mids,
                since: now,
            });
            return false;
        }
        self.viewers.insert(
            session_id,
            Viewer {
                mids,
                pending: false,
                last_seen: now,
                ..reserved
            },
        );
        true
    }

    pub fn abort_view(&mut self, placeholder: &str) {
        self.viewers.remove(placeholder);
    }

    pub fn owns_viewer(&self, email: &str, session_id: &str) -> bool {
        self.viewers
            .get(session_id)
            .is_some_and(|v| v.email == email && !v.pending)
    }

    pub fn leave(&mut self, email: &str, session_id: &str, now: i64, cfg: &Config) {
        self.settle(now, cfg);
        if self.owns_viewer(email, session_id)
            && let Some(v) = self.viewers.remove(session_id)
        {
            self.closing.push(Closing {
                session_id: session_id.into(),
                mids: v.mids,
                since: now,
            });
        }
    }

    // ------------------------------------------------------------ shared

    /// Returns true if `session_id` belongs to `email` and is still live.
    pub fn heartbeat(&mut self, email: &str, session_id: &str, now: i64, cfg: &Config) -> bool {
        self.settle(now, cfg);
        if let Some(p) = &mut self.publisher
            && p.email == email
            && p.session_id.as_deref() == Some(session_id)
        {
            p.last_seen = now;
            return true;
        }
        match self.viewers.get_mut(session_id) {
            Some(v) if v.email == email && !v.pending => {
                v.last_seen = now;
                true
            }
            _ => false,
        }
    }

    /// Move everything to `closing`.
    pub fn stop_all(&mut self, reason: &str, now: i64) {
        if let Some(p) = self.publisher.take()
            && let Some(session_id) = p.session_id
        {
            self.closing.push(Closing {
                session_id,
                mids: p.mids,
                since: now,
            });
        }
        for (session_id, v) in std::mem::take(&mut self.viewers) {
            if !v.pending {
                self.closing.push(Closing {
                    session_id,
                    mids: v.mids,
                    since: now,
                });
            }
        }
        self.last_stop = Some(Stop {
            reason: reason.into(),
            at: now,
        });
    }

    /// The periodic safety check.
    pub fn tick(&mut self, now: i64, cfg: &Config) {
        self.settle(now, cfg);
        let audience = self.audience();
        if audience > 0 && !self.room_for(audience, STOP_HEADROOM_MS, now, cfg) {
            self.stop_all("the monthly safety budget was reached", now);
        }
        if let Some(p) = &self.publisher {
            if p.session_id.is_none() {
                if now - p.started_at > HEARTBEAT_TIMEOUT_MS {
                    self.publisher = None; // a start that never completed
                }
            } else if now - p.started_at >= cfg.max_stream_ms {
                self.stop_all("the maximum stream length was reached", now);
            } else if now - p.last_seen > HEARTBEAT_TIMEOUT_MS {
                self.stop_all("the streamer disconnected", now);
            }
        }
        let stale: Vec<String> = self
            .viewers
            .iter()
            .filter(|(_, v)| now - v.last_seen > HEARTBEAT_TIMEOUT_MS)
            .map(|(k, _)| k.clone())
            .collect();
        for k in stale {
            if let Some(v) = self.viewers.remove(&k)
                && !v.pending
            {
                self.closing.push(Closing {
                    session_id: k,
                    mids: v.mids,
                    since: now,
                });
            }
        }
    }

    /// Record which mids of a closing session are now closed.
    pub fn closed(&mut self, session_id: &str, closed_mids: &[String]) {
        for c in &mut self.closing {
            if c.session_id == session_id {
                c.mids.retain(|m| !closed_mids.contains(m));
            }
        }
        self.closing
            .retain(|c| !(c.session_id == session_id && c.mids.is_empty()));
    }

    /// The SFU no longer knows the session at all: nothing left to close.
    pub fn session_gone(&mut self, session_id: &str) {
        self.closing.retain(|c| c.session_id != session_id);
    }

    pub fn needs_tick(&self) -> bool {
        self.publisher.is_some() || !self.viewers.is_empty() || !self.closing.is_empty()
    }

    pub fn status(&self, now: i64, cfg: &Config) -> Status {
        let live = self.publisher.as_ref().filter(|p| p.session_id.is_some());
        Status {
            live: live.is_some(),
            started_at: live.map(|p| p.started_at),
            ends_at: live.map(|p| p.started_at + cfg.max_stream_ms),
            viewers: self.active_viewers(None),
            max_viewers: cfg.max_viewers,
            last_stop: self.last_stop.clone(),
            used_gb: (ledger::window_total(&self.buckets, now) * 10.0).round() / 10.0,
            budget_gb: cfg.budget_gb,
            relief_day: ledger::relief_day(&self.buckets, now),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::{DAY_MS, day_of, window_total};

    const T0: i64 = 1_795_608_000_000;
    const MIN: i64 = 60_000;

    fn cfg() -> Config {
        Config {
            budget_gb: 700.0,
            mbps: 10.0,
            max_viewers: 6,
            max_per_email: 2,
            max_stream_ms: 240 * MIN,
        }
    }

    /// A live stream by matt with session "pub".
    fn live() -> State {
        let mut s = State::new(T0);
        s.begin_publish("matt@x.co", T0, &cfg()).unwrap();
        assert!(s.complete_publish(
            "matt@x.co",
            "pub".into(),
            vec!["0".into(), "1".into()],
            vec!["video".into(), "audio".into()],
            T0
        ));
        s
    }

    fn join(s: &mut State, email: &str, sid: &str, now: i64) -> Result<(), Refusal> {
        let ph = format!("pending-{sid}");
        let t = s.begin_view(email, &ph, now, &cfg())?;
        assert!(s.complete_view(
            &ph,
            sid.into(),
            vec!["0".into(), "1".into()],
            &t.publisher_session,
            now,
            &cfg()
        ));
        Ok(())
    }

    #[test]
    fn publish_then_view() {
        let mut s = live();
        assert!(s.status(T0, &cfg()).live);
        join(&mut s, "f@x.co", "v1", T0).unwrap();
        assert_eq!(s.status(T0, &cfg()).viewers, 1);
        assert!(s.owns_viewer("f@x.co", "v1"));
        assert!(!s.owns_viewer("other@x.co", "v1"));
    }

    #[test]
    fn only_one_streamer() {
        let mut s = live();
        assert_eq!(
            s.begin_publish("other@x.co", T0, &cfg()),
            Err(Refusal("someone else is already live".into()))
        );
        // Same streamer restarting closes the old session.
        s.begin_publish("matt@x.co", T0 + 1, &cfg()).unwrap();
        assert_eq!(s.closing.len(), 1);
        assert_eq!(s.closing[0].session_id, "pub");
    }

    #[test]
    fn nothing_to_watch_when_not_live() {
        let mut s = State::new(T0);
        assert!(s.begin_view("f@x.co", "p", T0, &cfg()).is_err());
        // Pending (not yet confirmed) publisher isn't watchable either.
        s.begin_publish("matt@x.co", T0, &cfg()).unwrap();
        assert!(s.begin_view("f@x.co", "p", T0, &cfg()).is_err());
    }

    #[test]
    fn viewer_limits() {
        let mut s = live();
        join(&mut s, "a@x.co", "v1", T0).unwrap();
        join(&mut s, "a@x.co", "v2", T0).unwrap();
        assert!(
            join(&mut s, "a@x.co", "v3", T0)
                .unwrap_err()
                .0
                .contains("already have 2")
        );
        for (i, e) in ["b", "c", "d", "e"].iter().enumerate() {
            join(&mut s, &format!("{e}@x.co"), &format!("w{i}"), T0).unwrap();
        }
        assert!(
            join(&mut s, "z@x.co", "full", T0)
                .unwrap_err()
                .0
                .contains("full")
        );
    }

    #[test]
    fn pending_viewers_count_toward_limits() {
        let mut s = live();
        for i in 0..6 {
            s.begin_view(&format!("u{i}@x.co"), &format!("p{i}"), T0, &cfg())
                .unwrap();
        }
        assert!(
            s.begin_view("late@x.co", "p7", T0, &cfg())
                .unwrap_err()
                .0
                .contains("full")
        );
    }

    #[test]
    fn view_completing_after_stream_ended_is_closed() {
        let mut s = live();
        let t = s.begin_view("f@x.co", "p", T0, &cfg()).unwrap();
        s.end_stream("matt@x.co", T0 + 1, &cfg());
        assert!(!s.complete_view(
            "p",
            "v1".into(),
            vec!["0".into()],
            &t.publisher_session,
            T0 + 2,
            &cfg()
        ));
        assert!(s.closing.iter().any(|c| c.session_id == "v1"));
        assert!(s.viewers.is_empty());
    }

    #[test]
    fn publish_completing_after_reservation_lost_is_closed() {
        let mut s = State::new(T0);
        s.begin_publish("matt@x.co", T0, &cfg()).unwrap();
        s.tick(T0 + 2 * MIN, &cfg()); // start never completed → reservation dropped
        assert!(s.publisher.is_none());
        assert!(!s.complete_publish(
            "matt@x.co",
            "late".into(),
            vec!["0".into()],
            vec!["video".into()],
            T0 + 2 * MIN
        ));
        assert!(s.closing.iter().any(|c| c.session_id == "late"));
    }

    #[test]
    fn charging_counts_viewers_and_closing_sessions() {
        let mut s = live();
        join(&mut s, "a@x.co", "v1", T0).unwrap();
        s.leave("a@x.co", "v1", T0, &cfg()); // now closing, still charged
        s.settle(T0 + 60 * MIN, &cfg());
        assert!((window_total(&s.buckets, T0 + 60 * MIN) - 4.5).abs() < 1e-9); // 10 Mbit/s × 1 h
        s.closed("v1", &["0".into(), "1".into()]);
        assert!(s.closing.is_empty());
        s.settle(T0 + 120 * MIN, &cfg());
        assert!((window_total(&s.buckets, T0 + 120 * MIN) - 4.5).abs() < 1e-9); // no more charge
    }

    #[test]
    fn partial_close_keeps_remaining_mids() {
        let mut s = live();
        s.stop_all("test", T0);
        s.closed("pub", &["0".into()]);
        assert_eq!(s.closing[0].mids, vec!["1".to_string()]);
        s.closed("pub", &["1".into()]);
        assert!(s.closing.is_empty());
    }

    #[test]
    fn heartbeats_and_stale_sessions() {
        let mut s = live();
        join(&mut s, "a@x.co", "v1", T0).unwrap();
        assert!(s.heartbeat("matt@x.co", "pub", T0 + 50_000, &cfg()));
        assert!(!s.heartbeat("a@x.co", "pub", T0 + 50_000, &cfg())); // not theirs
        assert!(!s.heartbeat("b@x.co", "v1", T0 + 50_000, &cfg()));
        s.tick(T0 + 70_000, &cfg()); // viewer last seen at T0 → stale; streamer fine
        assert!(s.viewers.is_empty());
        assert!(s.closing.iter().any(|c| c.session_id == "v1"));
        assert!(s.publisher.is_some());
        s.tick(T0 + 50_000 + 61_000, &cfg()); // streamer stale now
        assert!(s.publisher.is_none());
        assert_eq!(
            s.last_stop.as_ref().unwrap().reason,
            "the streamer disconnected"
        );
    }

    #[test]
    fn max_stream_length() {
        let mut s = live();
        let mut t = T0;
        while t < T0 + 240 * MIN {
            t += TICK_MS;
            s.heartbeat("matt@x.co", "pub", t, &cfg());
            s.tick(t, &cfg());
        }
        assert!(s.publisher.is_none());
        assert_eq!(
            s.last_stop.as_ref().unwrap().reason,
            "the maximum stream length was reached"
        );
    }

    #[test]
    fn budget_stops_everything_and_refuses_new() {
        let mut s = live();
        s.buckets.insert(day_of(T0), 696.0); // room to admit 4 viewers for 10 min (3 GB)
        for i in 0..4 {
            join(&mut s, &format!("u{i}@x.co"), &format!("v{i}"), T0).unwrap();
        }
        // 4 viewers × 10 Mbit/s = 4.5 GB/15 min → budget breached well within the hour.
        let mut t = T0;
        while s.publisher.is_some() && t < T0 + 60 * MIN {
            t += TICK_MS;
            s.heartbeat("matt@x.co", "pub", t, &cfg());
            for i in 0..4 {
                s.heartbeat(&format!("u{i}@x.co"), &format!("v{i}"), t, &cfg());
            }
            s.tick(t, &cfg());
        }
        assert!(s.publisher.is_none(), "budget stop never happened");
        assert!(window_total(&s.buckets, t) <= 700.0);
        assert!(
            s.begin_publish("matt@x.co", t, &cfg())
                .unwrap_err()
                .0
                .contains("budget")
        );
    }

    /// Greedy adversary for 70 days: always streaming, always 6 viewers, closes
    /// sometimes failing. Every 31-day window must stay within budget.
    #[test]
    fn simulated_abuse_never_exceeds_budget() {
        let c = cfg();
        let mut s = State::new(T0);
        let mut t = T0;
        let mut n = 0u64;
        while t < T0 + 70 * DAY_MS {
            t += TICK_MS;
            n += 1;
            if s.publisher.is_none() && s.begin_publish("matt@x.co", t, &c).is_ok() {
                s.complete_publish(
                    "matt@x.co",
                    format!("pub{n}"),
                    vec!["0".into()],
                    vec!["video".into()],
                    t,
                );
            }
            if let Some(p) = s.publisher.clone() {
                s.heartbeat("matt@x.co", p.session_id.as_deref().unwrap_or(""), t, &c);
            }
            for i in 0..6 {
                let email = format!("u{i}@x.co");
                let ph = format!("pending-{n}-{i}");
                if let Ok(tk) = s.begin_view(&email, &ph, t, &c) {
                    s.complete_view(
                        &ph,
                        format!("v{n}-{i}"),
                        vec!["0".into()],
                        &tk.publisher_session,
                        t,
                        &c,
                    );
                }
            }
            let ids: Vec<(String, String)> = s
                .viewers
                .iter()
                .map(|(k, v)| (k.clone(), v.email.clone()))
                .collect();
            for (sid, email) in ids {
                s.heartbeat(&email, &sid, t, &c);
            }
            s.tick(t, &c);
            // Closes succeed only every third tick (flaky SFU).
            if n.is_multiple_of(3) {
                for cl in s.closing.clone() {
                    s.closed(&cl.session_id, &cl.mids);
                }
            }
            assert!(
                window_total(&s.buckets, t) <= c.budget_gb + 1e-6,
                "over budget at {t}"
            );
        }
        assert!(
            window_total(&s.buckets, t) > c.budget_gb * 0.8,
            "simulation didn't push the budget"
        );
    }

    #[test]
    fn state_roundtrips_through_json() {
        let mut s = live();
        join(&mut s, "a@x.co", "v1", T0).unwrap();
        s.settle(T0 + MIN, &cfg());
        let back: State = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }
}
