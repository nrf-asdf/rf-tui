//! Times for the screen, in the machine's local zone (jiff reads the system zone database). Display only: file
//! names and what is written to disk keep their UTC stamps ([`super::editor::file_stamp`], [`super::editor::utc_stamp`]).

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

/// `YYYY-MM-DD HH:MM`, local.
pub fn minutes(t: SystemTime) -> String {
    in_zone(t, &TimeZone::system(), false)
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

/// [`from_utc_stamp_in`], in the local zone.
pub fn from_utc_stamp(stamp: &str) -> String {
    from_utc_stamp_in(stamp, &TimeZone::system())
}
