//! Pure budget accounting for Realtime SFU egress. No I/O.
//!
//! Cloudflare bills SFU egress (Cloudflare → viewers) per GB beyond 1,000 GB a
//! month, and offers neither a usage API nor a spend cap for Realtime. So we keep
//! our own ledger: every admitted viewer is charged at a deliberately pessimistic
//! bitrate for every millisecond they hold a session, and service is refused or
//! stopped before a budget is reached.
//!
//! The budget applies to a *rolling* window (31 days) rather than a calendar
//! month. Cloudflare doesn't say whether "month" means calendar month or billing
//! cycle; a rolling 31-day window bounds both.

use std::collections::BTreeMap;

pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;
pub const WINDOW_DAYS: i64 = 31;
/// Buckets older than this are dropped.
const KEEP_DAYS: i64 = 40;

/// Usage per UTC day (days since the Unix epoch → GB).
pub type Buckets = BTreeMap<i64, f64>;

/// GB moved by `viewers` viewers at `mbps` Mbit/s for `ms` milliseconds.
/// Cloudflare bills decimal GB: Mbit/s × s = Mbit; ÷ 8 = MB; ÷ 1000 = GB.
pub fn gb_for(viewers: u32, mbps: f64, ms: i64) -> f64 {
    if viewers == 0 || ms <= 0 {
        return 0.0;
    }
    f64::from(viewers) * mbps * (ms as f64 / 1000.0) / 8.0 / 1000.0
}

pub fn day_of(ms: i64) -> i64 {
    ms.div_euclid(DAY_MS)
}

/// Add usage between `from_ms` and `to_ms`, split across UTC midnights.
pub fn charge(buckets: &mut Buckets, from_ms: i64, to_ms: i64, viewers: u32, mbps: f64) {
    let mut t = from_ms;
    while t < to_ms {
        let end = to_ms.min((day_of(t) + 1) * DAY_MS);
        let gb = gb_for(viewers, mbps, end - t);
        if gb > 0.0 {
            *buckets.entry(day_of(t)).or_insert(0.0) += gb;
        }
        t = end;
    }
    let cutoff = day_of(to_ms) - KEEP_DAYS;
    buckets.retain(|day, _| *day >= cutoff);
}

/// GB used in the rolling window ending today (inclusive).
pub fn window_total(buckets: &Buckets, now_ms: i64) -> f64 {
    let first = day_of(now_ms) - (WINDOW_DAYS - 1);
    buckets.range(first..).map(|(_, gb)| gb).sum()
}

/// Would `viewers` viewers for the next `horizon_ms` keep the window within budget?
pub fn within_budget(
    buckets: &Buckets,
    now_ms: i64,
    viewers: u32,
    mbps: f64,
    horizon_ms: i64,
    budget_gb: f64,
) -> bool {
    window_total(buckets, now_ms) + gb_for(viewers, mbps, horizon_ms) <= budget_gb
}

/// The day the oldest usage in the window drops out (for "frees up on …" messages).
pub fn relief_day(buckets: &Buckets, now_ms: i64) -> Option<String> {
    let first = day_of(now_ms) - (WINDOW_DAYS - 1);
    buckets
        .range(first..)
        .find(|(_, gb)| **gb > 0.0)
        .map(|(day, _)| iso_date(day + WINDOW_DAYS))
}

/// Days since 1970-01-01 → "YYYY-MM-DD" (Howard Hinnant's civil_from_days).
pub fn iso_date(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = 60 * 60 * 1000;
    // 2026-11-25T12:00:00Z
    const T0: i64 = 1_795_608_000_000;

    #[test]
    fn iso_dates() {
        assert_eq!(iso_date(0), "1970-01-01");
        assert_eq!(iso_date(day_of(T0)), "2026-11-25");
        assert_eq!(iso_date(day_of(951_782_400_000)), "2000-02-29");
        assert_eq!(iso_date(-1), "1969-12-31");
    }

    #[test]
    fn one_viewer_at_8_mbps_for_an_hour_is_3_6_gb() {
        assert!((gb_for(1, 8.0, H) - 3.6).abs() < 1e-12);
        assert!((gb_for(5, 10.0, H) - 22.5).abs() < 1e-12);
        assert_eq!(gb_for(0, 10.0, H), 0.0);
        assert_eq!(gb_for(3, 10.0, -5), 0.0);
    }

    #[test]
    fn charge_splits_across_midnight() {
        let midnight = (day_of(T0) + 1) * DAY_MS;
        let mut b = Buckets::new();
        charge(&mut b, midnight - H / 2, midnight + H / 2, 1, 8.0);
        assert!((b[&day_of(T0)] - 1.8).abs() < 1e-9);
        assert!((b[&(day_of(T0) + 1)] - 1.8).abs() < 1e-9);
    }

    #[test]
    fn charge_drops_old_buckets() {
        let mut b = Buckets::from([(day_of(T0) - 100, 500.0)]);
        charge(&mut b, T0, T0 + H, 1, 8.0);
        assert!(!b.contains_key(&(day_of(T0) - 100)));
    }

    #[test]
    fn window_is_31_days_inclusive() {
        let d = day_of(T0);
        let b = Buckets::from([(d, 10.0), (d - 30, 20.0), (d - 31, 999.0)]);
        assert_eq!(window_total(&b, T0), 30.0);
    }

    #[test]
    fn admission_stops_at_budget() {
        let b = Buckets::from([(day_of(T0), 690.0)]);
        let five_min = 5 * 60 * 1000;
        assert!(within_budget(&b, T0, 1, 10.0, five_min, 700.0)); // +0.375 GB
        assert!(!within_budget(&b, T0, 30, 10.0, five_min, 700.0)); // +11.25 GB
        let over = Buckets::from([(day_of(T0), 700.01)]);
        assert!(!within_budget(&over, T0, 0, 10.0, 1, 700.0));
    }

    /// Greedy worst case: 6 viewers whenever allowed, 30 s ticks, 90 days.
    /// No 31-day window may ever exceed the budget.
    #[test]
    fn rolling_window_bounds_every_31_day_period() {
        let (budget, tick, horizon) = (700.0, 30_000, 5 * 60 * 1000);
        let mut b = Buckets::new();
        let mut t = T0;
        for _ in 0..(90 * DAY_MS / tick) {
            if within_budget(&b, t, 6, 10.0, horizon, budget) {
                charge(&mut b, t, t + tick, 6, 10.0);
            }
            t += tick;
            assert!(window_total(&b, t) <= budget + 1e-6, "over budget at {t}");
        }
        // And it did actually use most of the budget, i.e. the test isn't vacuous.
        assert!(window_total(&b, t) > budget * 0.9);
    }

    #[test]
    fn relief_day_is_when_oldest_usage_leaves() {
        let d = day_of(T0);
        let b = Buckets::from([(d - 24, 5.0), (d - 5, 5.0)]);
        assert_eq!(
            relief_day(&b, T0).as_deref(),
            Some(iso_date(d - 24 + 31).as_str())
        );
        assert_eq!(relief_day(&Buckets::new(), T0), None);
    }
}
