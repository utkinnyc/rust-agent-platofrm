//! Timestamps are stored with [`to_db`] so string order in SQLite is time order.

use std::sync::{Arc, Mutex};

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveTime, Offset, SecondsFormat, TimeZone, Utc};
use chrono_tz::Tz;

use crate::{Error, Result};

/// `2026-11-25T14:03:07.123Z`.
pub fn to_db(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn date_to_db(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// The device's local date for `t`, given its offset east of UTC in minutes.
pub fn local_date(t: DateTime<Utc>, tz_offset_minutes: i32) -> NaiveDate {
    match FixedOffset::east_opt(tz_offset_minutes * 60) {
        Some(off) => t.with_timezone(&off).date_naive(),
        None => t.date_naive(),
    }
}

pub const TZ_OFFSET_RANGE: std::ops::RangeInclusive<i32> = -14 * 60..=14 * 60;

pub fn parse_zone(name: &str) -> Result<Tz> {
    name.trim()
        .parse()
        .map_err(|_| Error::Config(format!("unknown time zone {name:?} (want an IANA name)")))
}

// `Config` validates `TZ` at startup; the UTC fallback is for hand-built configs.
fn zone_or_utc(name: &str) -> Tz {
    parse_zone(name).unwrap_or(Tz::UTC)
}

pub fn today_in(t: DateTime<Utc>, tz: &str) -> NaiveDate {
    t.with_timezone(&zone_or_utc(tz)).date_naive()
}

pub fn offset_minutes(t: DateTime<Utc>, tz: &str) -> i32 {
    zone_or_utc(tz)
        .offset_from_utc_datetime(&t.naive_utc())
        .fix()
        .local_minus_utc()
        / 60
}

/// The last local midnight at or before `t`; if midnight is in a DST gap, the hour after.
pub fn day_start_in(t: DateTime<Utc>, tz: &str) -> DateTime<Utc> {
    let zone = zone_or_utc(tz);
    let local = today_in(t, tz).and_time(NaiveTime::MIN);
    zone.from_local_datetime(&local)
        .earliest()
        .or_else(|| {
            zone.from_local_datetime(&(local + chrono::Duration::hours(1)))
                .earliest()
        })
        .map_or_else(|| local.and_utc(), |t| t.with_timezone(&Utc))
}

/// The wall clock, or with [`Clock::fixed`] one that tests move by hand. Clones share it.
#[derive(Debug, Clone)]
pub struct Clock(Option<Arc<Mutex<DateTime<Utc>>>>);

impl Clock {
    pub fn system() -> Self {
        Self(None)
    }

    pub fn fixed(at: DateTime<Utc>) -> Self {
        Self(Some(Arc::new(Mutex::new(at))))
    }

    pub fn now(&self) -> DateTime<Utc> {
        self.0
            .as_ref()
            .map_or_else(Utc::now, |t| *t.lock().unwrap())
    }

    /// Panics on the system clock.
    pub fn set(&self, at: DateTime<Utc>) {
        *self.0.as_ref().expect("fixed clock").lock().unwrap() = at;
    }

    pub fn advance(&self, by: std::time::Duration) {
        self.set(self.now() + by);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn db_format_roundtrips_and_sorts() {
        let a = at("2026-11-25T09:00:00-05:00");
        assert_eq!(to_db(a), "2026-11-25T14:00:00.000Z");
        assert_eq!(at(&to_db(a)), a);
        let b = a + chrono::Duration::milliseconds(1);
        assert!(to_db(a) < to_db(b));
    }

    #[test]
    fn zones_decide_today() {
        let t = at("2026-11-26T02:00:00Z");
        assert_eq!(today_in(t, "America/New_York").to_string(), "2026-11-25");
        assert_eq!(today_in(t, "UTC").to_string(), "2026-11-26");
        assert_eq!(
            to_db(day_start_in(t, "America/New_York")),
            "2026-11-25T05:00:00.000Z"
        );
        let summer = at("2026-07-01T12:00:00Z");
        assert_eq!(
            to_db(day_start_in(summer, "America/New_York")),
            "2026-07-01T04:00:00.000Z"
        );
        assert!(parse_zone("Mars/Base").is_err());
        assert_eq!(today_in(t, "Mars/Base").to_string(), "2026-11-26");
    }

    #[test]
    fn local_date_uses_offset() {
        let t = at("2026-11-26T02:00:00Z");
        assert_eq!(local_date(t, 0).to_string(), "2026-11-26");
        assert_eq!(local_date(t, -300).to_string(), "2026-11-25");
    }
}
