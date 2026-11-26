//! The broadcast state machine: who is connected, what we've used, and every
//! rule that protects the bill. Pure (no I/O, time passed in), so it's tested
//! exhaustively here; the Durable Object only persists this state and performs
//! the SFU calls it asks for.
//!
//! Several people can be live at once (one stream each). A viewer receives
//! nothing until they start a stream's feed; each feed is its own SFU session.
//!
//! Money-safety rules:
//! - Every feed (including ones being set up or torn down) is charged at
//!   `Config::mbps` (pessimistic) for every millisecond it exists.
//! - Nobody is admitted unless the rolling-window budget has room for them for
//!   the next `ADMIT_HEADROOM_MS`; each tick, if what is connected would breach
//!   the budget within `STOP_HEADROOM_MS`, everything is stopped. Both checks
//!   count live publisher sessions as well as feeds: a publisher costs nothing
//!   while live, but its session is charged like any other while it is closing.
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
/// A close the SFU refuses because the session "is not ready" (it never
/// connected, or the SFU has already let go of it) is dropped after this long.
/// Such a session isn't carrying media, and without this it would be charged
/// for ever.
pub const NOT_READY_GIVE_UP_MS: i64 = 5 * 60_000;
/// Any other close that keeps failing is given up this long after the longest
/// possible stream. By then every stream that could feed the session has been
/// ended and an honest page disconnected hours ago; charging on would only
/// lock everyone out.
pub const CLOSE_GIVE_UP_EXTRA_MS: i64 = 2 * 60 * 60_000;
/// How long (and how many) "why did it end" notes are kept for the pages.
const STOP_NOTE_MS: i64 = 60 * 60_000;
const STOP_NOTES_MAX: usize = 32;

#[derive(Clone, Debug)]
pub struct Config {
    pub budget_gb: f64,
    pub mbps: f64,
    /// Streams live at once (one per person).
    pub max_streams: u32,
    /// Feeds (one viewer receiving one stream) across all streams.
    pub max_feeds: u32,
    /// Feeds one person may have at once.
    pub max_per_email: u32,
    pub max_stream_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// Live or starting streams, keyed by stream id.
    #[serde(default)]
    pub streams: BTreeMap<String, Publisher>,
    /// Feeds, keyed by SFU session id (or a `pending-…` placeholder while being set up).
    pub viewers: BTreeMap<String, Viewer>,
    pub closing: Vec<Closing>,
    pub buckets: Buckets,
    pub last_charge: i64,
    /// Why recently ended streams ended, keyed by stream id.
    #[serde(default)]
    pub stops: BTreeMap<String, Stop>,
    /// The single-stream shape stored by earlier versions. Only read, by `migrate`.
    #[serde(default, skip_serializing)]
    publisher: Option<LegacyPublisher>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Publisher {
    pub email: String,
    /// Shown to viewers instead of the email.
    pub name: String,
    /// `None` while the SFU session is being created.
    pub session_id: Option<String>,
    pub mids: Vec<String>,
    pub track_names: Vec<String>,
    pub started_at: i64,
    pub last_seen: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
struct LegacyPublisher {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    mids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Viewer {
    pub email: String,
    /// The stream this feed receives. Empty only in state from earlier versions.
    #[serde(default)]
    pub stream: String,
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
    /// For a feed: the stream it was receiving. `None` for publisher sessions
    /// and for sessions from state stored by earlier versions.
    #[serde(default)]
    pub stream: Option<String>,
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
pub struct StreamInfo {
    pub id: String,
    pub name: String,
    pub started_at: i64,
    pub ends_at: i64,
    pub viewers: u32,
    pub audio: bool,
    /// It is the asking person's own stream.
    pub mine: bool,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Status {
    pub live: bool,
    pub streams: Vec<StreamInfo>,
    pub max_streams: u32,
    pub feeds: u32,
    pub max_feeds: u32,
    pub max_per_person: u32,
    /// Stream id → why it ended, for streams that ended recently.
    pub stops: BTreeMap<String, String>,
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

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl State {
    pub fn new(now: i64) -> Self {
        Self {
            last_charge: now,
            ..Self::default()
        }
    }

    /// Bring state stored by an earlier (single-stream) version up to date.
    /// Nothing is forgotten: every old session is queued for closing and keeps
    /// being charged until the SFU confirms. Returns true if anything changed.
    pub fn migrate(&mut self, now: i64) -> bool {
        let mut changed = false;
        if let Some(p) = self.publisher.take() {
            changed = true;
            if let Some(session_id) = p.session_id {
                self.closing.push(Closing {
                    session_id,
                    mids: p.mids,
                    since: now,
                    stream: None,
                });
            }
        }
        let old: Vec<String> = self
            .viewers
            .iter()
            .filter(|(_, v)| v.stream.is_empty())
            .map(|(k, _)| k.clone())
            .collect();
        for k in old {
            changed = true;
            if let Some(v) = self.viewers.remove(&k)
                && !v.pending
            {
                self.closing.push(Closing {
                    session_id: k,
                    mids: v.mids,
                    since: now,
                    stream: None,
                });
            }
        }
        changed
    }

    /// Sessions we must assume are receiving media right now.
    pub fn audience(&self) -> u32 {
        count(self.viewers.len() + self.closing.len())
    }

    /// Sessions that would be charged if everything were stopped now: the
    /// audience plus every publisher session (see the module docs).
    pub fn exposure(&self) -> u32 {
        self.audience().saturating_add(count(self.streams.len()))
    }

    fn feeds(&self, email: Option<&str>, stream: Option<&str>) -> u32 {
        count(
            self.viewers
                .values()
                .filter(|v| email.is_none_or(|e| v.email == e))
                .filter(|v| stream.is_none_or(|s| v.stream == s))
                .count(),
        )
    }

    /// The id of `email`'s stream (live or starting), if any.
    pub fn stream_of(&self, email: &str) -> Option<String> {
        self.streams
            .iter()
            .find(|(_, p)| p.email == email)
            .map(|(id, _)| id.clone())
    }

    /// The stream id if `session_id` is `email`'s live publisher session.
    pub fn owns_stream(&self, email: &str, session_id: &str) -> Option<String> {
        self.streams
            .iter()
            .find(|(_, p)| p.email == email && p.session_id.as_deref() == Some(session_id))
            .map(|(id, _)| id.clone())
    }

    pub fn is_live(&self, stream_id: &str) -> bool {
        self.streams
            .get(stream_id)
            .is_some_and(|p| p.session_id.is_some())
    }

    /// Whether this state must be written back, given what was loaded. With
    /// nobody connected, the charge clock moving on is not worth a storage
    /// write: an idle gap costs nothing however long it is.
    pub fn needs_saving(&self, loaded: &State) -> bool {
        if self.audience() > 0 || loaded.audience() > 0 {
            return self != loaded;
        }
        let mut same_clock = loaded.clone();
        same_clock.last_charge = self.last_charge;
        same_clock != *self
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

    // ------------------------------------------------------------ streamers

    /// Reserve a stream for `email` under `stream_id`. Call `complete_publish`
    /// or `abort_publish` after the SFU call. A person has one stream: starting
    /// again replaces their previous one.
    pub fn begin_publish(
        &mut self,
        email: &str,
        name: &str,
        stream_id: &str,
        now: i64,
        cfg: &Config,
    ) -> Result<(), Refusal> {
        self.settle(now, cfg);
        // Every check comes before the old stream is touched, so a refused
        // start leaves a running stream alone. Replacing a stream moves its
        // sessions to `closing` and adds one publisher: exposure + 1 either way.
        let old = self.stream_of(email);
        let others = count(self.streams.len()) - u32::from(old.is_some());
        if others >= cfg.max_streams {
            return Err(Refusal(format!(
                "{} people are already live, which is the limit",
                cfg.max_streams
            )));
        }
        if !self.room_for(self.exposure() + 1, ADMIT_HEADROOM_MS, now, cfg) {
            return Err(self.budget_refusal(now));
        }
        if let Some(old) = old {
            self.stop_stream(&old, "restarted", now);
        }
        self.streams.insert(
            stream_id.into(),
            Publisher {
                email: email.into(),
                name: name.into(),
                session_id: None,
                mids: vec![],
                track_names: vec![],
                started_at: now,
                last_seen: now,
            },
        );
        Ok(())
    }

    /// Returns false if the reservation is gone (the new session is queued for closing).
    pub fn complete_publish(
        &mut self,
        stream_id: &str,
        session_id: String,
        mids: Vec<String>,
        track_names: Vec<String>,
        now: i64,
    ) -> bool {
        match self.streams.get_mut(stream_id) {
            Some(p) if p.session_id.is_none() => {
                p.session_id = Some(session_id);
                p.mids = mids;
                p.track_names = track_names;
                p.last_seen = now;
                true
            }
            _ => {
                self.closing.push(Closing {
                    session_id,
                    mids,
                    since: now,
                    stream: None,
                });
                false
            }
        }
    }

    pub fn abort_publish(&mut self, stream_id: &str) {
        if self
            .streams
            .get(stream_id)
            .is_some_and(|p| p.session_id.is_none())
        {
            self.streams.remove(stream_id);
        }
    }

    /// Ends `email`'s stream, but only if `session_id` is its live publisher
    /// session: a page whose stream was replaced (a restart in another tab)
    /// must not end the replacement.
    pub fn end_stream(&mut self, email: &str, session_id: &str, now: i64, cfg: &Config) {
        self.settle(now, cfg);
        if let Some(id) = self.owns_stream(email, session_id) {
            self.stop_stream(&id, "stopped by the streamer", now);
        }
    }

    // ------------------------------------------------------------ viewers

    /// Reserve a feed of `stream_id` under `placeholder`.
    pub fn begin_view(
        &mut self,
        email: &str,
        stream_id: &str,
        placeholder: &str,
        now: i64,
        cfg: &Config,
    ) -> Result<ViewTicket, Refusal> {
        self.settle(now, cfg);
        let Some((publisher_session, track_names)) = self
            .streams
            .get(stream_id)
            .and_then(|p| p.session_id.clone().map(|s| (s, p.track_names.clone())))
        else {
            return Err(Refusal("that stream isn't live".into()));
        };
        if self.feeds(None, None) >= cfg.max_feeds {
            return Err(Refusal(format!(
                "all {} viewing slots are in use",
                cfg.max_feeds
            )));
        }
        if self.feeds(Some(email), None) >= cfg.max_per_email {
            return Err(Refusal(format!(
                "you are already watching {} streams; pause one first",
                cfg.max_per_email
            )));
        }
        if !self.room_for(self.exposure() + 1, ADMIT_HEADROOM_MS, now, cfg) {
            return Err(self.budget_refusal(now));
        }
        self.viewers.insert(
            placeholder.into(),
            Viewer {
                email: email.into(),
                stream: stream_id.into(),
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
        let reserved = self.viewers.remove(placeholder);
        let same_stream = reserved.as_ref().is_some_and(|r| {
            self.streams
                .get(&r.stream)
                .is_some_and(|p| p.session_id.as_deref() == Some(publisher_session))
        });
        match reserved {
            Some(reserved) if same_stream => {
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
            _ => {
                self.closing.push(Closing {
                    session_id,
                    mids,
                    since: now,
                    stream: None,
                });
                false
            }
        }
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
        if self.owns_viewer(email, session_id) {
            self.drop_viewer(session_id, now);
        }
    }

    // ------------------------------------------------------------ shared

    /// Returns true if `session_id` belongs to `email` and is still live.
    pub fn heartbeat(&mut self, email: &str, session_id: &str, now: i64, cfg: &Config) -> bool {
        self.settle(now, cfg);
        if let Some(p) = self
            .streams
            .values_mut()
            .find(|p| p.email == email && p.session_id.as_deref() == Some(session_id))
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

    /// End one stream: its publisher session and every feed of it go to `closing`.
    pub fn stop_stream(&mut self, stream_id: &str, reason: &str, now: i64) {
        let Some(p) = self.streams.remove(stream_id) else {
            return;
        };
        if let Some(session_id) = p.session_id {
            self.closing.push(Closing {
                session_id,
                mids: p.mids,
                since: now,
                stream: None,
            });
        }
        let feeds: Vec<String> = self
            .viewers
            .iter()
            .filter(|(_, v)| v.stream == stream_id)
            .map(|(k, _)| k.clone())
            .collect();
        for k in feeds {
            self.drop_viewer(&k, now);
        }
        self.stops.insert(
            stream_id.into(),
            Stop {
                reason: reason.into(),
                at: now,
            },
        );
        self.prune_stops(now);
    }

    /// Move everything to `closing`.
    pub fn stop_all(&mut self, reason: &str, now: i64) {
        let ids: Vec<String> = self.streams.keys().cloned().collect();
        for id in ids {
            self.stop_stream(&id, reason, now);
        }
        // Feeds always belong to a stream, but never leave one behind.
        let rest: Vec<String> = self.viewers.keys().cloned().collect();
        for k in rest {
            self.drop_viewer(&k, now);
        }
    }

    fn drop_viewer(&mut self, key: &str, now: i64) {
        if let Some(v) = self.viewers.remove(key)
            && !v.pending
        {
            self.closing.push(Closing {
                session_id: key.into(),
                mids: v.mids,
                since: now,
                stream: Some(v.stream),
            });
        }
    }

    fn prune_stops(&mut self, now: i64) {
        self.stops.retain(|_, s| now - s.at <= STOP_NOTE_MS);
        while self.stops.len() > STOP_NOTES_MAX {
            let oldest = self
                .stops
                .iter()
                .min_by_key(|(_, s)| s.at)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => self.stops.remove(&k),
                None => break,
            };
        }
    }

    /// The periodic safety check. Returns the closing sessions it gave up on
    /// (see `CLOSE_GIVE_UP_EXTRA_MS`), for the caller to log.
    pub fn tick(&mut self, now: i64, cfg: &Config) -> Vec<Closing> {
        self.settle(now, cfg);
        let exposure = self.exposure();
        if exposure > 0 && !self.room_for(exposure, STOP_HEADROOM_MS, now, cfg) {
            self.stop_all("the monthly safety budget was reached", now);
        }
        let ids: Vec<String> = self.streams.keys().cloned().collect();
        for id in ids {
            let Some(p) = self.streams.get(&id) else {
                continue;
            };
            if p.session_id.is_none() {
                if now - p.started_at > HEARTBEAT_TIMEOUT_MS {
                    self.streams.remove(&id); // a start that never completed
                }
            } else if now - p.started_at >= cfg.max_stream_ms {
                self.stop_stream(&id, "the maximum stream length was reached", now);
            } else if now - p.last_seen > HEARTBEAT_TIMEOUT_MS {
                self.stop_stream(&id, "the streamer disconnected", now);
            }
        }
        let stale: Vec<String> = self
            .viewers
            .iter()
            .filter(|(_, v)| now - v.last_seen > HEARTBEAT_TIMEOUT_MS)
            .map(|(k, _)| k.clone())
            .collect();
        for k in stale {
            self.drop_viewer(&k, now);
        }
        self.prune_stops(now);
        let limit = cfg.max_stream_ms + CLOSE_GIVE_UP_EXTRA_MS;
        let (given_up, keep) = std::mem::take(&mut self.closing)
            .into_iter()
            .partition(|c| now - c.since > limit);
        self.closing = keep;
        given_up
    }

    /// The SFU refused a close because the session isn't connected. Returns
    /// true once the session has been dropped (see `NOT_READY_GIVE_UP_MS`).
    ///
    /// A feed is never dropped while the stream it was receiving still exists:
    /// a session that is not connected now could connect later, and only that
    /// stream could send it anything. Until the stream ends it stays charged.
    pub fn close_not_ready(&mut self, session_id: &str, now: i64) -> bool {
        let before = self.closing.len();
        let streams = &self.streams;
        self.closing.retain(|c| {
            let fed = c.stream.as_ref().is_some_and(|s| streams.contains_key(s));
            !(c.session_id == session_id && !fed && now - c.since > NOT_READY_GIVE_UP_MS)
        });
        self.closing.len() != before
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
        !self.streams.is_empty() || !self.viewers.is_empty() || !self.closing.is_empty()
    }

    /// `email` is the person asking (marks their own stream).
    pub fn status(&self, now: i64, cfg: &Config, email: Option<&str>) -> Status {
        let mut streams: Vec<StreamInfo> = self
            .streams
            .iter()
            .filter(|(_, p)| p.session_id.is_some())
            .map(|(id, p)| StreamInfo {
                id: id.clone(),
                name: p.name.clone(),
                started_at: p.started_at,
                ends_at: p.started_at + cfg.max_stream_ms,
                viewers: self.feeds(None, Some(id)),
                audio: p.track_names.iter().any(|t| t == "audio"),
                mine: email == Some(p.email.as_str()),
            })
            .collect();
        streams.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
        Status {
            live: !streams.is_empty(),
            streams,
            max_streams: cfg.max_streams,
            feeds: self.feeds(None, None),
            max_feeds: cfg.max_feeds,
            max_per_person: cfg.max_per_email,
            stops: self
                .stops
                .iter()
                .map(|(k, s)| (k.clone(), s.reason.clone()))
                .collect(),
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
            max_streams: 4,
            max_feeds: 6,
            max_per_email: 2,
            max_stream_ms: 240 * MIN,
        }
    }

    /// Start a stream `id` by `email` with publisher session `pub-<id>`.
    fn go_live(s: &mut State, email: &str, id: &str, now: i64) -> Result<(), Refusal> {
        s.begin_publish(email, email.split('@').next().unwrap(), id, now, &cfg())?;
        assert!(s.complete_publish(
            id,
            format!("pub-{id}"),
            vec!["0".into(), "1".into()],
            vec!["video".into(), "audio".into()],
            now
        ));
        Ok(())
    }

    /// A live stream "s1" by matt with session "pub-s1".
    fn live() -> State {
        let mut s = State::new(T0);
        go_live(&mut s, "matt@x.co", "s1", T0).unwrap();
        s
    }

    fn join_stream(
        s: &mut State,
        email: &str,
        stream: &str,
        sid: &str,
        now: i64,
    ) -> Result<(), Refusal> {
        let ph = format!("pending-{sid}");
        let t = s.begin_view(email, stream, &ph, now, &cfg())?;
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

    fn join(s: &mut State, email: &str, sid: &str, now: i64) -> Result<(), Refusal> {
        join_stream(s, email, "s1", sid, now)
    }

    fn closing_ids(s: &State) -> Vec<&str> {
        s.closing.iter().map(|c| c.session_id.as_str()).collect()
    }

    #[test]
    fn publish_then_view() {
        let mut s = live();
        let st = s.status(T0, &cfg(), Some("matt@x.co"));
        assert!(st.live);
        assert_eq!(st.streams.len(), 1);
        assert_eq!(st.streams[0].name, "matt");
        assert!(st.streams[0].mine && st.streams[0].audio);
        join(&mut s, "f@x.co", "v1", T0).unwrap();
        let st = s.status(T0, &cfg(), Some("f@x.co"));
        assert_eq!((st.feeds, st.streams[0].viewers), (1, 1));
        assert!(!st.streams[0].mine);
        assert!(s.owns_viewer("f@x.co", "v1"));
        assert!(!s.owns_viewer("other@x.co", "v1"));
        assert_eq!(s.owns_stream("matt@x.co", "pub-s1").as_deref(), Some("s1"));
        assert_eq!(s.owns_stream("f@x.co", "pub-s1"), None);
    }

    #[test]
    fn several_people_can_be_live_up_to_the_limit() {
        let mut s = live();
        for (i, e) in ["a", "b", "c"].iter().enumerate() {
            go_live(&mut s, &format!("{e}@x.co"), &format!("t{i}"), T0).unwrap();
        }
        assert_eq!(s.status(T0, &cfg(), None).streams.len(), 4);
        assert!(
            go_live(&mut s, "late@x.co", "t9", T0)
                .unwrap_err()
                .0
                .contains("4 people are already live")
        );
        // A starting (not yet confirmed) stream holds a slot too.
        s.end_stream("a@x.co", "pub-t0", T0, &cfg());
        s.begin_publish("d@x.co", "d", "t5", T0, &cfg()).unwrap();
        assert!(go_live(&mut s, "late@x.co", "t9", T0).is_err());
    }

    #[test]
    fn restarting_replaces_only_your_own_stream() {
        let mut s = live();
        go_live(&mut s, "bea@x.co", "s2", T0).unwrap();
        join_stream(&mut s, "f@x.co", "s1", "v1", T0).unwrap();
        join_stream(&mut s, "f@x.co", "s2", "v2", T0).unwrap();
        go_live(&mut s, "matt@x.co", "s3", T0 + 1).unwrap();
        // matt's old publisher session and its feed are closing; bea's are untouched.
        assert_eq!(closing_ids(&s), vec!["pub-s1", "v1"]);
        assert!(s.is_live("s2") && s.is_live("s3") && !s.is_live("s1"));
        assert!(s.owns_viewer("f@x.co", "v2"));
        assert_eq!(s.stops["s1"].reason, "restarted");
    }

    #[test]
    fn stopping_one_stream_closes_only_its_feeds() {
        let mut s = live();
        go_live(&mut s, "bea@x.co", "s2", T0).unwrap();
        join_stream(&mut s, "f@x.co", "s1", "v1", T0).unwrap();
        join_stream(&mut s, "g@x.co", "s2", "v2", T0).unwrap();
        s.end_stream("bea@x.co", "pub-s2", T0 + 1, &cfg());
        assert_eq!(closing_ids(&s), vec!["pub-s2", "v2"]);
        assert!(s.is_live("s1") && s.owns_viewer("f@x.co", "v1"));
        let st = s.status(T0 + 1, &cfg(), None);
        assert_eq!(st.stops["s2"], "stopped by the streamer");
        assert!(!st.stops.contains_key("s1"));
        // Someone who isn't live can't stop anything.
        s.end_stream("f@x.co", "pub-s1", T0 + 2, &cfg());
        assert!(s.is_live("s1"));
    }

    #[test]
    fn a_replaced_page_cannot_stop_the_new_stream() {
        let mut s = live();
        go_live(&mut s, "matt@x.co", "s2", T0 + 1).unwrap(); // restarted in another tab
        // The old tab finds out and says stop, with its own (dead) session.
        s.end_stream("matt@x.co", "pub-s1", T0 + 2, &cfg());
        assert!(s.is_live("s2"));
        // The new tab's stop does end it.
        s.end_stream("matt@x.co", "pub-s2", T0 + 3, &cfg());
        assert!(s.streams.is_empty());
    }

    #[test]
    fn a_refused_restart_leaves_the_running_stream_alone() {
        let mut s = live();
        join(&mut s, "f@x.co", "v1", T0).unwrap();
        // Room for what is connected to carry on, but not to admit anything new.
        s.buckets.insert(day_of(T0), 698.0);
        assert!(
            go_live(&mut s, "matt@x.co", "s2", T0 + 1)
                .unwrap_err()
                .0
                .contains("budget")
        );
        assert!(s.is_live("s1") && s.owns_viewer("f@x.co", "v1"));
        assert!(s.closing.is_empty());
        // Being at the stream limit doesn't stop someone replacing their own stream.
        let mut s = live();
        for (i, e) in ["a", "b", "c"].iter().enumerate() {
            go_live(&mut s, &format!("{e}@x.co"), &format!("t{i}"), T0).unwrap();
        }
        go_live(&mut s, "matt@x.co", "s2", T0 + 1).unwrap();
        assert_eq!(s.streams.len(), 4);
    }

    #[test]
    fn closes_that_never_succeed_are_given_up_eventually() {
        let mut s = live();
        join(&mut s, "f@x.co", "v1", T0).unwrap();
        s.leave("f@x.co", "v1", T0, &cfg());
        // "Not connected" is never dropped while the stream it was receiving is
        // live: it could still connect, so it stays charged.
        assert!(!s.close_not_ready("v1", T0 + 4 * MIN));
        assert!(!s.close_not_ready("v1", T0 + 30 * MIN));
        assert_eq!(closing_ids(&s), vec!["v1"]);
        s.settle(T0 + 60 * MIN, &cfg());
        assert!((window_total(&s.buckets, T0 + 60 * MIN) - 4.5).abs() < 1e-9);
        // Once that stream has ended (and five minutes have passed), it goes.
        s.end_stream("matt@x.co", "pub-s1", T0 + 60 * MIN, &cfg());
        s.closed("pub-s1", &["0".into(), "1".into()]);
        assert!(s.close_not_ready("v1", T0 + 61 * MIN));
        assert!(s.closing.is_empty());
        // A publisher session nobody can pull from is dropped after five minutes.
        let mut s = live();
        s.end_stream("matt@x.co", "pub-s1", T0, &cfg());
        assert!(!s.close_not_ready("pub-s1", T0 + 4 * MIN));
        assert!(s.close_not_ready("pub-s1", T0 + 5 * MIN + 1));
        // Any other failure keeps being charged until two hours past the
        // longest possible stream, then is handed back for logging.
        let mut s = live();
        join(&mut s, "f@x.co", "v1", T0).unwrap();
        s.leave("f@x.co", "v1", T0, &cfg());
        let mut t = T0;
        let mut given_up = vec![];
        while t < T0 + 361 * MIN {
            t += TICK_MS;
            s.heartbeat("matt@x.co", "pub-s1", t, &cfg());
            given_up.extend(s.tick(t, &cfg()));
            if t <= T0 + 360 * MIN {
                assert!(given_up.is_empty(), "gave up too early at {t}");
            }
        }
        // The feed (closing for six hours) has been given up. The publisher
        // session, stopped at the four-hour limit, is still being retried.
        assert_eq!(given_up[0].session_id, "v1");
        assert!(s.closing.iter().all(|c| c.session_id == "pub-s1"));
        let before = window_total(&s.buckets, t);
        assert!(
            (before - 4.5 * 6.0 - 4.5 * 2.0).abs() < 0.2,
            "charged {before}"
        );
    }

    #[test]
    fn nothing_to_watch_when_not_live() {
        let mut s = State::new(T0);
        assert!(s.begin_view("f@x.co", "s1", "p", T0, &cfg()).is_err());
        // Pending (not yet confirmed) publisher isn't watchable either.
        s.begin_publish("matt@x.co", "matt", "s1", T0, &cfg())
            .unwrap();
        assert!(s.begin_view("f@x.co", "s1", "p", T0, &cfg()).is_err());
        assert!(!s.status(T0, &cfg(), None).live);
        // Nor is a stream id that doesn't exist.
        let mut s = live();
        assert!(s.begin_view("f@x.co", "nope", "p", T0, &cfg()).is_err());
    }

    #[test]
    fn feed_limits_count_across_streams() {
        let mut s = live();
        go_live(&mut s, "bea@x.co", "s2", T0).unwrap();
        go_live(&mut s, "cy@x.co", "s3", T0).unwrap();
        // Per person: 2 feeds, whichever streams they are.
        join_stream(&mut s, "a@x.co", "s1", "v1", T0).unwrap();
        join_stream(&mut s, "a@x.co", "s2", "v2", T0).unwrap();
        assert!(
            join_stream(&mut s, "a@x.co", "s3", "v3", T0)
                .unwrap_err()
                .0
                .contains("already watching 2")
        );
        // In total: 6 feeds across all streams.
        for (i, e) in ["b", "c", "d", "e"].iter().enumerate() {
            let stream = ["s1", "s2", "s3"][i % 3];
            join_stream(&mut s, &format!("{e}@x.co"), stream, &format!("w{i}"), T0).unwrap();
        }
        assert!(
            join_stream(&mut s, "z@x.co", "s3", "full", T0)
                .unwrap_err()
                .0
                .contains("slots are in use")
        );
        // Pausing frees a slot straight away for the caps (it is still charged while closing).
        s.leave("a@x.co", "v1", T0, &cfg());
        join_stream(&mut s, "z@x.co", "s3", "ok", T0).unwrap();
    }

    #[test]
    fn pending_feeds_count_toward_limits() {
        let mut s = live();
        for i in 0..6 {
            s.begin_view(&format!("u{i}@x.co"), "s1", &format!("p{i}"), T0, &cfg())
                .unwrap();
        }
        assert!(
            s.begin_view("late@x.co", "s1", "p7", T0, &cfg())
                .unwrap_err()
                .0
                .contains("slots are in use")
        );
    }

    #[test]
    fn view_completing_after_stream_ended_is_closed() {
        let mut s = live();
        let t = s.begin_view("f@x.co", "s1", "p", T0, &cfg()).unwrap();
        s.end_stream("matt@x.co", "pub-s1", T0 + 1, &cfg());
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
    fn view_completing_after_stream_restarted_is_closed() {
        let mut s = live();
        let t = s.begin_view("f@x.co", "s1", "p", T0, &cfg()).unwrap();
        go_live(&mut s, "matt@x.co", "s2", T0 + 1).unwrap(); // s1 replaced by s2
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
        s.begin_publish("matt@x.co", "matt", "s1", T0, &cfg())
            .unwrap();
        s.tick(T0 + 2 * MIN, &cfg()); // start never completed → reservation dropped
        assert!(s.streams.is_empty());
        assert!(!s.complete_publish(
            "s1",
            "late".into(),
            vec!["0".into()],
            vec!["video".into()],
            T0 + 2 * MIN
        ));
        assert!(s.closing.iter().any(|c| c.session_id == "late"));
        // An aborted start frees the slot; aborting a live stream does nothing.
        s.begin_publish("matt@x.co", "matt", "s2", T0 + 3 * MIN, &cfg())
            .unwrap();
        s.abort_publish("s2");
        assert!(s.streams.is_empty());
        let mut s = live();
        s.abort_publish("s1");
        assert!(s.is_live("s1"));
    }

    #[test]
    fn charging_counts_every_feed_and_closing_session() {
        let mut s = live();
        go_live(&mut s, "bea@x.co", "s2", T0).unwrap();
        // One person watching two streams is two feeds.
        join_stream(&mut s, "a@x.co", "s1", "v1", T0).unwrap();
        join_stream(&mut s, "a@x.co", "s2", "v2", T0).unwrap();
        s.settle(T0 + 60 * MIN, &cfg());
        assert!((window_total(&s.buckets, T0 + 60 * MIN) - 9.0).abs() < 1e-9); // 2 × 10 Mbit/s × 1 h
        s.leave("a@x.co", "v1", T0 + 60 * MIN, &cfg()); // now closing, still charged
        s.settle(T0 + 120 * MIN, &cfg());
        assert!((window_total(&s.buckets, T0 + 120 * MIN) - 18.0).abs() < 1e-9);
        s.closed("v1", &["0".into(), "1".into()]);
        s.settle(T0 + 180 * MIN, &cfg());
        assert!((window_total(&s.buckets, T0 + 180 * MIN) - 22.5).abs() < 1e-9); // one feed left
    }

    #[test]
    fn streams_without_viewers_cost_nothing() {
        let mut s = live();
        go_live(&mut s, "bea@x.co", "s2", T0).unwrap();
        s.settle(T0 + 60 * MIN, &cfg());
        assert_eq!(window_total(&s.buckets, T0 + 60 * MIN), 0.0);
    }

    #[test]
    fn partial_close_keeps_remaining_mids() {
        let mut s = live();
        s.stop_all("test", T0);
        s.closed("pub-s1", &["0".into()]);
        assert_eq!(s.closing[0].mids, vec!["1".to_string()]);
        s.closed("pub-s1", &["1".into()]);
        assert!(s.closing.is_empty());
    }

    #[test]
    fn heartbeats_and_stale_sessions() {
        let mut s = live();
        go_live(&mut s, "bea@x.co", "s2", T0).unwrap();
        join(&mut s, "a@x.co", "v1", T0).unwrap();
        join_stream(&mut s, "b@x.co", "s2", "v2", T0).unwrap();
        assert!(s.heartbeat("matt@x.co", "pub-s1", T0 + 50_000, &cfg()));
        assert!(s.heartbeat("b@x.co", "v2", T0 + 50_000, &cfg()));
        assert!(!s.heartbeat("a@x.co", "pub-s1", T0 + 50_000, &cfg())); // not theirs
        assert!(!s.heartbeat("bea@x.co", "pub-s1", T0 + 50_000, &cfg())); // another streamer's
        assert!(!s.heartbeat("b@x.co", "v1", T0 + 50_000, &cfg()));
        // v1 and bea were last seen at T0 → stale; matt and v2 are fine. bea's
        // stream ending takes its feed v2 with it.
        s.tick(T0 + 70_000, &cfg());
        assert!(s.is_live("s1") && !s.is_live("s2"));
        assert!(s.viewers.is_empty());
        assert_eq!(closing_ids(&s), vec!["pub-s2", "v2", "v1"]);
        assert_eq!(s.stops["s2"].reason, "the streamer disconnected");
        s.tick(T0 + 50_000 + 61_000, &cfg()); // matt stale now
        assert!(s.streams.is_empty());
        assert_eq!(s.stops["s1"].reason, "the streamer disconnected");
    }

    #[test]
    fn max_stream_length_is_per_stream() {
        let mut s = live();
        let mut t = T0;
        let mut bea_started = false;
        while t < T0 + 240 * MIN {
            t += TICK_MS;
            if !bea_started && t >= T0 + 60 * MIN {
                go_live(&mut s, "bea@x.co", "s2", t).unwrap();
                bea_started = true;
            }
            s.heartbeat("matt@x.co", "pub-s1", t, &cfg());
            s.heartbeat("bea@x.co", "pub-s2", t, &cfg());
            s.tick(t, &cfg());
        }
        assert!(!s.is_live("s1") && s.is_live("s2"));
        assert_eq!(
            s.stops["s1"].reason,
            "the maximum stream length was reached"
        );
    }

    #[test]
    fn budget_stops_everything_and_refuses_new() {
        let mut s = live();
        go_live(&mut s, "bea@x.co", "s2", T0).unwrap();
        // Room to admit 4 feeds next to 2 publishers for 10 min (6 sessions → 4.5 GB).
        s.buckets.insert(day_of(T0), 695.0);
        for i in 0..4 {
            let stream = if i % 2 == 0 { "s1" } else { "s2" };
            join_stream(&mut s, &format!("u{i}@x.co"), stream, &format!("v{i}"), T0).unwrap();
        }
        // 4 feeds × 10 Mbit/s = 4.5 GB/15 min → budget breached well within the hour.
        let mut t = T0;
        while !s.streams.is_empty() && t < T0 + 60 * MIN {
            t += TICK_MS;
            s.heartbeat("matt@x.co", "pub-s1", t, &cfg());
            s.heartbeat("bea@x.co", "pub-s2", t, &cfg());
            for i in 0..4 {
                s.heartbeat(&format!("u{i}@x.co"), &format!("v{i}"), t, &cfg());
            }
            s.tick(t, &cfg());
        }
        assert!(s.streams.is_empty(), "budget stop never happened");
        assert!(s.viewers.is_empty());
        assert_eq!(s.closing.len(), 6); // both publishers and all four feeds
        assert!(window_total(&s.buckets, t) <= 700.0);
        assert!(
            s.stops
                .values()
                .all(|x| x.reason == "the monthly safety budget was reached")
        );
        assert!(
            go_live(&mut s, "matt@x.co", "s9", t)
                .unwrap_err()
                .0
                .contains("budget")
        );
    }

    /// Closing publisher sessions are charged like any other, so the budget
    /// stop has to leave room for them too, even when hardly anyone is watching.
    #[test]
    fn closing_publishers_cannot_push_past_the_budget() {
        let people = ["a@x.co", "b@x.co", "c@x.co", "d@x.co"];
        let mut s = State::new(T0);
        s.buckets.insert(day_of(T0), 690.0);
        for (i, e) in people.iter().enumerate() {
            go_live(&mut s, e, &format!("s{i}"), T0).unwrap();
        }
        let beat = |s: &mut State, t: i64| {
            for (i, e) in people.iter().enumerate() {
                s.heartbeat(e, &format!("pub-s{i}"), t, &cfg());
            }
            s.heartbeat("f@x.co", "v1", t, &cfg());
            s.tick(t, &cfg());
        };
        // With nobody watching, four live streams cost nothing and run on.
        let mut t = T0;
        for _ in 0..20 {
            t += TICK_MS;
            beat(&mut s, t);
        }
        assert_eq!(s.streams.len(), 4);
        assert_eq!(window_total(&s.buckets, t), 690.0);
        // One feed slowly uses the budget up; then all five sessions are stopped.
        join_stream(&mut s, "f@x.co", "s0", "v1", t).unwrap();
        let mut ticks = 0;
        while !s.streams.is_empty() {
            t += TICK_MS;
            ticks += 1;
            beat(&mut s, t);
            assert!(ticks < 5000, "budget stop never happened");
        }
        assert_eq!(s.closing.len(), 5);
        // Every close fails for three more ticks before succeeding.
        for _ in 0..3 {
            t += TICK_MS;
            s.tick(t, &cfg());
        }
        for cl in s.closing.clone() {
            s.closed(&cl.session_id, &cl.mids);
        }
        s.settle(t + 60 * MIN, &cfg());
        let total = window_total(&s.buckets, t + 60 * MIN);
        assert!(total <= 700.0, "ledger went past the budget: {total}");
        assert!(total > 695.0, "stopped far too early: {total}");
    }

    /// Greedy adversaries for 70 days: four people always streaming, everyone
    /// always trying to watch everything, closes sometimes failing. Every
    /// 31-day window must stay within budget.
    #[test]
    fn simulated_abuse_never_exceeds_budget() {
        let c = Config {
            max_feeds: 12,
            max_per_email: 4,
            ..cfg()
        };
        let streamers = ["s0@x.co", "s1@x.co", "s2@x.co", "s3@x.co", "s4@x.co"];
        let mut s = State::new(T0);
        let mut t = T0;
        let mut n = 0u64;
        let mut peak_feeds = 0;
        while t < T0 + 70 * DAY_MS {
            t += TICK_MS;
            n += 1;
            for (i, email) in streamers.iter().enumerate() {
                // Every so often a streamer restarts instead of carrying on.
                let restart = (n + i as u64).is_multiple_of(977);
                if (s.stream_of(email).is_none() || restart)
                    && s.begin_publish(email, "x", &format!("st{n}-{i}"), t, &c)
                        .is_ok()
                {
                    s.complete_publish(
                        &format!("st{n}-{i}"),
                        format!("pub{n}-{i}"),
                        vec!["0".into()],
                        vec!["video".into()],
                        t,
                    );
                }
            }
            let live: Vec<(String, Publisher)> = s
                .streams
                .iter()
                .map(|(k, p)| (k.clone(), p.clone()))
                .collect();
            for (_, p) in &live {
                s.heartbeat(&p.email, p.session_id.as_deref().unwrap_or(""), t, &c);
            }
            for i in 0..8 {
                let email = format!("u{i}@x.co");
                for (j, (stream, _)) in live.iter().enumerate() {
                    let ph = format!("pending-{n}-{i}-{j}");
                    if let Ok(tk) = s.begin_view(&email, stream, &ph, t, &c) {
                        s.complete_view(
                            &ph,
                            format!("v{n}-{i}-{j}"),
                            vec!["0".into()],
                            &tk.publisher_session,
                            t,
                            &c,
                        );
                    }
                }
            }
            peak_feeds = peak_feeds.max(s.viewers.len());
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
            assert!(s.streams.len() <= 4, "too many streams at {t}");
            assert!(s.viewers.len() <= 12, "too many feeds at {t}");
            assert!(
                window_total(&s.buckets, t) <= c.budget_gb + 1e-6,
                "over budget at {t}"
            );
        }
        assert_eq!(peak_feeds, 12, "simulation never filled the feed slots");
        assert!(
            window_total(&s.buckets, t) > c.budget_gb * 0.8,
            "simulation didn't push the budget"
        );
    }

    #[test]
    fn stop_notes_are_pruned() {
        let mut s = State::new(T0);
        for i in 0..40 {
            let id = format!("s{i}");
            go_live(&mut s, "matt@x.co", &id, T0 + i).unwrap();
        }
        // 39 restarts → 39 notes, capped at 32 (the oldest dropped).
        assert_eq!(s.stops.len(), 32);
        assert!(!s.stops.contains_key("s0") && s.stops.contains_key("s38"));
        s.heartbeat("matt@x.co", "pub-s39", T0 + 61 * MIN, &cfg());
        s.tick(T0 + 61 * MIN + 1, &cfg());
        assert!(s.stops.is_empty());
    }

    #[test]
    fn idle_clock_alone_is_not_worth_saving() {
        // Nobody connected: a status check only moves the charge clock.
        let loaded = State::new(T0);
        let mut s = loaded.clone();
        s.settle(T0 + MIN, &cfg());
        assert!(!s.needs_saving(&loaded));
        // Skipping that write loses nothing: the idle gap is charged as zero later.
        let mut later = loaded.clone();
        go_live(&mut later, "matt@x.co", "s1", T0 + 600 * MIN).unwrap();
        join(&mut later, "f@x.co", "v1", T0 + 600 * MIN).unwrap();
        later.settle(T0 + 660 * MIN, &cfg());
        assert!((window_total(&later.buckets, T0 + 660 * MIN) - 4.5).abs() < 1e-9);
        // Anything else is saved: a stream starting, a heartbeat, a feed, a charge.
        let mut s = loaded.clone();
        go_live(&mut s, "matt@x.co", "s1", T0).unwrap();
        assert!(s.needs_saving(&loaded));
        let live = s.clone();
        s.heartbeat("matt@x.co", "pub-s1", T0 + MIN, &cfg());
        assert!(s.needs_saving(&live));
        join(&mut s, "f@x.co", "v1", T0 + MIN).unwrap();
        let watching = s.clone();
        s.settle(T0 + 2 * MIN, &cfg());
        assert!(s.needs_saving(&watching));
        // The last feed going away is saved too (it was charged up to now).
        let mut gone = watching.clone();
        gone.viewers.clear();
        assert!(gone.needs_saving(&watching));
    }

    #[test]
    fn state_roundtrips_through_json() {
        let mut s = live();
        go_live(&mut s, "bea@x.co", "s2", T0).unwrap();
        join(&mut s, "a@x.co", "v1", T0).unwrap();
        s.end_stream("bea@x.co", "pub-s2", T0 + 1, &cfg());
        s.settle(T0 + MIN, &cfg());
        // A value that prints exactly; float formatting isn't what this test is about.
        s.buckets.insert(day_of(T0), 1.5);
        let back: State = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    /// State exactly as the single-stream version stored it, mid-stream.
    #[test]
    fn state_from_the_single_stream_version_is_migrated_not_forgotten() {
        let day = day_of(T0);
        let old = format!(
            r#"{{
              "publisher": {{"email":"matt@x.co","session_id":"oldpub","mids":["0","1"],
                             "track_names":["video","audio"],"started_at":{T0},"last_seen":{T0}}},
              "viewers": {{
                "oldv1": {{"email":"f@x.co","mids":["0","1"],"joined_at":{T0},"last_seen":{T0},"pending":false}},
                "pending-x": {{"email":"g@x.co","mids":[],"joined_at":{T0},"last_seen":{T0},"pending":true}}
              }},
              "closing": [{{"session_id":"oldc","mids":["0"],"since":{T0}}}],
              "buckets": {{"{day}": 123.5}},
              "last_charge": {T0},
              "last_stop": {{"reason":"stopped by the streamer","at":{T0}}}
            }}"#
        );
        let mut s: State = serde_json::from_str(&old).unwrap();
        assert!(s.migrate(T0 + 1));
        // The ledger is intact, and every old session is queued for closing.
        assert_eq!(window_total(&s.buckets, T0), 123.5);
        assert_eq!(closing_ids(&s), vec!["oldc", "oldpub", "oldv1"]);
        assert!(s.streams.is_empty() && s.viewers.is_empty());
        assert!(s.needs_tick());
        // They keep being charged until the SFU confirms each close.
        s.settle(T0 + 60 * MIN, &cfg());
        assert!((window_total(&s.buckets, T0 + 60 * MIN) - (123.5 + 13.5)).abs() < 1e-6);
        // Migrating again changes nothing, and the new shape round-trips.
        assert!(!s.migrate(T0 + 60 * MIN));
        let back: State = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        // State with nothing live (the usual case) loads cleanly too.
        let idle = format!(
            r#"{{"publisher":null,"viewers":{{}},"closing":[],"buckets":{{"{day}":0.4}},
                 "last_charge":{T0},"last_stop":null}}"#
        );
        let mut s: State = serde_json::from_str(&idle).unwrap();
        assert!(!s.migrate(T0));
        assert_eq!(window_total(&s.buckets, T0), 0.4);
    }
}
