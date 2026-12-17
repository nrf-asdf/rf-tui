//! The known-good list: downloaded, cached under the data dir, and chosen against the embedded copy.
//!
//! The list is `known-good.toml` on the repo's `known-good` branch (a daily job keeps it current). A run uses the
//! newer, by its `updated` field and never by a file's mtime, of the cache (`<data_dir>/known-good.toml`) and the copy
//! compiled in ([`crate::compat::embedded_list`]). A malformed file is ignored whole. The CLI refreshes only when the
//! cache is more than 24 h old (or missing), gives the request 3 s, and is never stopped by a failure: it says so once
//! and goes on with what it has. Tests give a fake [`Fetch`] and a temp dir.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use known_good::{List, newest, parse};

use crate::compat::embedded_list;

/// Where the daily job publishes the list.
pub const LIST_URL: &str =
    "https://raw.githubusercontent.com/nrf-asdf/rf-tui/known-good/known-good.toml";
/// The most a CLI run waits for the list.
pub const TIMEOUT: Duration = Duration::from_secs(3);
/// A cache whose `updated` is older than this is fetched again.
pub const MAX_AGE: Duration = Duration::from_secs(24 * 3600);
/// The cache file's name under the data dir.
pub const CACHE_FILE: &str = "known-good.toml";

/// Where the list text comes from: [`Https`] in the binary, a fake in tests.
pub trait Fetch {
    fn get(&self, url: &str, timeout: Duration) -> Result<Vec<u8>, String>;
}

/// The real source: HTTPS only, the User-Agent of every other request, `timeout` for the whole request.
pub struct Https;

impl Fetch for Https {
    fn get(&self, url: &str, timeout: Duration) -> Result<Vec<u8>, String> {
        let agent = crate::releases::agent_with(timeout, timeout);
        crate::releases::http_get(&agent, url, None)
    }
}

fn cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CACHE_FILE)
}

/// The cache, when there is one and it parses.
fn cached(data_dir: &Path) -> Option<List> {
    parse(&fs::read_to_string(cache_path(data_dir)).ok()?).ok()
}

/// The newest of the cache and the embedded copy.
pub fn current(data_dir: &Path) -> List {
    let cache = cached(data_dir);
    let embedded = embedded_list();
    newest(cache.as_ref(), Some(&embedded))
        .cloned()
        .unwrap_or(embedded)
}

/// Whether the list is the compiled-in one rather than a downloaded one (what About says).
pub fn is_embedded(list: &List) -> bool {
    *list == embedded_list()
}

/// Fetch the list now and keep it: written to the cache atomically, and only after it parses. The result is
/// [`current`], so a download older than the embedded copy does not win.
pub fn refresh(data_dir: &Path, f: &dyn Fetch, timeout: Duration) -> Result<List, String> {
    let bytes = f.get(LIST_URL, timeout)?;
    let text = String::from_utf8(bytes).map_err(|_| "the list is not UTF-8".to_string())?;
    let downloaded = parse(&text).map_err(|e| format!("the downloaded list is refused: {e}"))?;
    // a CDN may serve a list older than the cache: the newest `updated` wins, so an older download is not kept
    // (it could undo a hold the cached list has)
    if cached(data_dir).is_some_and(|c| downloaded.updated < c.updated) {
        return Ok(current(data_dir));
    }
    fs::create_dir_all(data_dir).map_err(|e| format!("{}: {e}", data_dir.display()))?;
    let path = cache_path(data_dir);
    let tmp = data_dir.join(format!("{CACHE_FILE}.{}.partial", std::process::id()));
    let put = fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
        .and_then(|()| fs::rename(&tmp, &path));
    if let Err(e) = put {
        let _ = fs::remove_file(&tmp);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(current(data_dir))
}

/// Seconds since the epoch of `YYYY-MM-DDTHH:MM:SSZ` (what [`known_good::parse`] guarantees `updated` to be).
fn stamp_secs(s: &str) -> Option<u64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (hh, mm, ss) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    // days from civil (Hinnant)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()
}

/// Whether the cache must be fetched again: none (or a malformed one), or `updated` more than [`MAX_AGE`] before
/// `now`.
fn stale(data_dir: &Path, now: SystemTime) -> bool {
    let Some(cache) = cached(data_dir) else {
        return true;
    };
    let Some(updated) = stamp_secs(&cache.updated) else {
        return true;
    };
    let now = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    now.saturating_sub(updated) > MAX_AGE.as_secs()
}

/// The list a CLI command decides by: [`current`], after a refresh when the cache is missing or more than 24 h old
/// (3 s limit). A failed refresh is never fatal: one `note:` line on `err` says why and which list is used.
pub fn ensure_fresh(data_dir: &Path, f: &dyn Fetch, now: SystemTime, err: &mut dyn Write) -> List {
    if !stale(data_dir, now) {
        return current(data_dir);
    }
    match refresh(data_dir, f, TIMEOUT) {
        Ok(list) => list,
        Err(why) => {
            let list = current(data_dir);
            let _ = writeln!(
                err,
                "note: known-good list not refreshed ({why}); using the list of {}",
                list.updated.get(..10).unwrap_or(&list.updated)
            );
            list
        }
    }
}

/// [`ensure_fresh`] on the real data dir, over HTTPS, at the current time. With no data dir there is nothing to cache
/// and nobody to ask: the embedded list.
pub fn ensure_fresh_real(err: &mut dyn Write) -> List {
    match crate::data_dir::data_dir() {
        Some(d) => ensure_fresh(&d, &Https, SystemTime::now(), err),
        None => embedded_list(),
    }
}

/// [`current`] on the real data dir, with no network (the TUI's list until its background refresh answers).
pub fn current_real() -> List {
    crate::data_dir::data_dir().map_or_else(embedded_list, |d| current(&d))
}

/// `known-good list <updated>, upstream head <8hex>, N builds`.
pub fn summary(list: &List) -> String {
    // distinct builds: one build is usually in an epoch of every area
    let builds = list
        .epochs
        .iter()
        .flat_map(|e| e.gits.iter())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    format!(
        "known-good list {}, upstream head {}, {builds} builds",
        list.updated,
        head8(list)
    )
}

/// The first 8 characters of the list's upstream head.
pub fn head8(list: &List) -> &str {
    list.upstream_head.get(..8).unwrap_or(&list.upstream_head)
}
