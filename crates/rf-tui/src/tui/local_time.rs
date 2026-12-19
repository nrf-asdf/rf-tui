//! Times for the screen, in the machine's local zone (or UTC, by the `times` setting) (jiff reads the system zone database). Display only: file
//! names and what is written to disk keep their UTC stamps ([`super::editor::file_stamp`], [`super::editor::utc_stamp`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;

/// `YYYY-MM-DD HH:MM` (`seconds` false) or `YYYY-MM-DD HH:MM:SS`, of `t` in `tz`.
pub fn in_zone(t: SystemTime, tz: &TimeZone, seconds: bool) -> String {
    let fmt = if seconds {
        "%Y-%m-%d %H:%M:%S"
    } else {
        "%Y-%m-%d %H:%M"
    };
    match Timestamp::try_from(t) {
        Ok(ts) => ts.to_zoned_datetime(tz.clone()).strftime(fmt).to_string(),
        Err(_) => String::new(),
    }
}

/// `YYYY-MM-DD HH:MM`, in the screen's zone (local, or UTC by the `times` setting).
pub fn minutes(t: SystemTime) -> String {
    in_zone(t, &zone(), false)
}

/// A stored `YYYY-MM-DD HH:MM:SS UTC` ([`super::editor::utc_stamp`]) shown as local `YYYY-MM-DD HH:MM:SS`, in
/// `tz`; text of any other shape is returned as it is.
pub fn from_utc_stamp_in(stamp: &str, tz: &TimeZone) -> String {
    let parsed = stamp
        .strip_suffix(" UTC")
        .and_then(|s| DateTime::strptime("%Y-%m-%d %H:%M:%S", s).ok())
        .and_then(|dt| TimeZone::UTC.to_zoned_datetime(dt).ok());
    match parsed {
        Some(z) => z
            .timestamp()
            .to_zoned_datetime(tz.clone())
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string(),
        None => stamp.to_string(),
    }
}

/// [`from_utc_stamp_in`], in the screen's zone (local, or UTC by the `times` setting).
pub fn from_utc_stamp(stamp: &str) -> String {
    from_utc_stamp_in(stamp, &zone())
}

/// The `times` setting (`crate::settings`): the screen's times in UTC instead of the local zone. Process-wide, set
/// once the settings are read and when the Settings tab changes it.
static UTC: AtomicBool = AtomicBool::new(false);

pub fn set_utc(on: bool) {
    UTC.store(on, Ordering::Relaxed);
}

/// The zone the screen shows times in: the local one, or UTC by the `times` setting.
fn zone() -> TimeZone {
    if UTC.load(Ordering::Relaxed) {
        TimeZone::UTC
    } else {
        TimeZone::system()
    }
}

/// A release's RFC 3339 `published` time as the date it was in the screen's zone (`YYYY-MM-DD`); text of any other
/// shape cut to its first 10 characters.
pub fn date_of(rfc3339: &str) -> String {
    match rfc3339.parse::<Timestamp>() {
        Ok(ts) => ts
            .to_zoned_datetime(zone())
            .strftime("%Y-%m-%d")
            .to_string(),
        Err(_) => rfc3339.chars().take(10).collect(),
    }
}
