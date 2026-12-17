//! The known-good list: downloaded, cached under the data dir, and chosen against the embedded copy.
//!
//! The list is `known-good.toml` on the repo's `known-good` branch (a daily job keeps it current). A run uses the
//! newer, by its `updated` field and never by a file's mtime, of the cache (`<data_dir>/known-good.toml`) and the copy
//! compiled in ([`crate::compat::embedded_list`]). A malformed file is ignored whole, and so is one whose `updated` is
//! more than a day ahead of this machine's clock (a typo or a poisoned value would otherwise win every comparison and
//! freeze the client on it). The CLI refreshes only when this machine last fetched the list more than 24 h ago (or
//! never, or the cache is missing), gives the request 3 s, and is never stopped by a failure: it says so once and goes
//! on with what it has. Tests give a fake [`Fetch`] and a temp dir.
//!
//! **Staleness is the fetch time, not `updated`.** The job commits only when the list changes, so on quiet upstream
//! days the published `updated` stops moving; deciding by it would make every command fetch again. Each fetch that
//! gets a response (a valid list, newer, identical or older, or one that is refused, an HTTP error status included)
//! writes its time to `<data_dir>/known-good.fetched`. A sidecar rather than the cache file's mtime: an older or identical download leaves the cache as it is, so its mtime would
//! not move without rewriting it for nothing, and copying or restoring a data dir changes mtimes but not the
//! sidecar's text. `updated` only decides which list wins.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use known_good::{List, newest, parse, stamp_secs};

use crate::compat::embedded_list;

/// Where the daily job publishes the list.
pub const LIST_URL: &str =
    "https://raw.githubusercontent.com/nrf-asdf/rf-tui/known-good/known-good.toml";
/// The most a CLI run waits for the list.
pub const TIMEOUT: Duration = Duration::from_secs(3);
/// A list last fetched longer ago than this is fetched again.
pub const MAX_AGE: Duration = Duration::from_secs(24 * 3600);
/// The cache file's name under the data dir.
pub const CACHE_FILE: &str = "known-good.toml";
/// The sidecar holding when this machine last fetched the list (`YYYY-MM-DDTHH:MM:SSZ`), which decides staleness.
pub const FETCHED_FILE: &str = "known-good.fetched";
/// How far ahead of this machine's clock a list's `updated` may be before the list is ignored.
pub const MAX_AHEAD: Duration = Duration::from_secs(known_good::MAX_AHEAD_SECS);

/// Why a [`Fetch`] brought no list: what went wrong, and the HTTP status when the server did answer (a 404 or a 500
/// is a response, a timeout or no route is not).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchError {
    pub message: String,
    pub status: Option<u16>,
}

impl FetchError {
    /// The server answered with HTTP status `code`.
    pub fn status(code: u16) -> Self {
        FetchError {
            message: format!("HTTP {code}"),
            status: Some(code),
        }
    }

    /// Whether the server answered at all.
    pub fn responded(&self) -> bool {
        self.status.is_some()
    }
}

/// No response: a network failure, a timeout.
impl From<String> for FetchError {
    fn from(message: String) -> Self {
        FetchError {
            message,
            status: None,
        }
    }
}

impl From<&str> for FetchError {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Where the list text comes from: [`Https`] in the binary, a fake in tests.
pub trait Fetch {
    fn get(&self, url: &str, timeout: Duration) -> Result<Vec<u8>, FetchError>;
}

/// The real source: HTTPS only, the User-Agent of every other request, `timeout` for the whole request.
pub struct Https;

impl Fetch for Https {
    fn get(&self, url: &str, timeout: Duration) -> Result<Vec<u8>, FetchError> {
        let agent = crate::releases::agent_with(timeout, timeout);
        crate::releases::http_get_status(&agent, url, None)
            .map_err(|(message, status)| FetchError { message, status })
    }
}

fn cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CACHE_FILE)
}

/// Unix seconds of `t`.
fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Why `list` is refused at `now`: its `updated` more than [`MAX_AHEAD`] in the future.
fn too_far_ahead(list: &List, now: SystemTime) -> Option<String> {
    known_good::too_far_ahead(list, secs(now))
}

/// The cache, when there is one, it parses and its `updated` is not too far ahead of `now`.
fn cached(data_dir: &Path, now: SystemTime) -> Option<List> {
    let list = parse(&fs::read_to_string(cache_path(data_dir)).ok()?).ok()?;
    too_far_ahead(&list, now).is_none().then_some(list)
}

/// The newest of the cache and the embedded copy, at the current time.
pub fn current(data_dir: &Path) -> List {
    current_at(data_dir, SystemTime::now())
}

/// [`current`] at `now` (a cache too far ahead of it is ignored).
pub fn current_at(data_dir: &Path, now: SystemTime) -> List {
    let cache = cached(data_dir, now);
    let embedded = embedded_list();
    newest(cache.as_ref(), Some(&embedded))
        .cloned()
        .unwrap_or(embedded)
}

/// When this machine last fetched the list (Unix seconds), from [`FETCHED_FILE`].
fn last_fetched(data_dir: &Path) -> Option<u64> {
    stamp_secs(fs::read_to_string(data_dir.join(FETCHED_FILE)).ok()?.trim())
}

/// Writes `path` whole or not at all: a temp file beside it, synced, then renamed over it.
fn put_atomic(data_dir: &Path, path: &Path, text: &str) -> Result<(), String> {
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let tmp = data_dir.join(format!("{name}.{}.partial", std::process::id()));
    let put = fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
        .and_then(|()| fs::rename(&tmp, path));
    put.map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// Whether the list is the compiled-in one rather than a downloaded one (what About says).
pub fn is_embedded(list: &List) -> bool {
    *list == embedded_list()
}

/// Fetch the list now and keep it: written to the cache atomically, and only after it parses and its `updated` is not
/// too far ahead of `now`. Any completed response records `now` as the last fetch: a valid list (newer, identical or
/// older than the cache) once the cache is settled, and a refused one (an HTTP error status, not UTF-8, malformed,
/// dated too far ahead) at once, since the server answered and asking it again on every command until it is fixed
/// would only cost each one the wait. No response (a network failure, a timeout) records nothing, and neither does a
/// valid list the cache could not take. The result is [`current_at`], so a download older than the embedded copy does
/// not win.
pub fn refresh(
    data_dir: &Path,
    f: &dyn Fetch,
    timeout: Duration,
    now: SystemTime,
) -> Result<List, String> {
    let note_fetch = || {
        // a failure to note it only costs a fetch
        if fs::create_dir_all(data_dir).is_ok() {
            let _ = put_atomic(
                data_dir,
                &data_dir.join(FETCHED_FILE),
                &known_good::utc_stamp(secs(now)),
            );
        }
    };
    let refused = |why: String| {
        note_fetch();
        why
    };
    let bytes = f.get(LIST_URL, timeout).map_err(|e| {
        if e.responded() {
            note_fetch();
        }
        e.message
    })?;
    let text = String::from_utf8(bytes).map_err(|_| refused("the list is not UTF-8".into()))?;
    let downloaded =
        parse(&text).map_err(|e| refused(format!("the downloaded list is refused: {e}")))?;
    if let Some(why) = too_far_ahead(&downloaded, now) {
        return Err(refused(format!("the downloaded list is refused: {why}")));
    }
    fs::create_dir_all(data_dir).map_err(|e| format!("{}: {e}", data_dir.display()))?;
    // a CDN may serve a list older than the cache: the newest `updated` wins, so an older download is not kept
    // (it could undo a hold the cached list has)
    if !cached(data_dir, now).is_some_and(|c| downloaded.updated < c.updated) {
        put_atomic(data_dir, &cache_path(data_dir), &text)?;
    }
    // the fetch happened and the cache holds what it should: not fetched again for a day
    note_fetch();
    Ok(current_at(data_dir, now))
}

/// Whether the list must be fetched again: no usable cache, no record of a fetch, the last fetch more than
/// [`MAX_AGE`] before `now`, or recorded more than [`MAX_AHEAD`] after it (the clock was set back, or the record is
/// bad).
fn stale(data_dir: &Path, now: SystemTime) -> bool {
    if cached(data_dir, now).is_none() {
        return true;
    }
    let Some(fetched) = last_fetched(data_dir) else {
        return true;
    };
    let now = secs(now);
    fetched > now + MAX_AHEAD.as_secs() || now.saturating_sub(fetched) > MAX_AGE.as_secs()
}

/// The list a CLI command decides by: [`current_at`], after a refresh when the cache is missing or this machine last
/// fetched the list more than 24 h ago (3 s limit). A failed refresh is never fatal: one `note:` line on `err` says why and which list is used.
pub fn ensure_fresh(data_dir: &Path, f: &dyn Fetch, now: SystemTime, err: &mut dyn Write) -> List {
    if !stale(data_dir, now) {
        return current_at(data_dir, now);
    }
    match refresh(data_dir, f, TIMEOUT, now) {
        Ok(list) => list,
        Err(why) => {
            let list = current_at(data_dir, now);
            let _ = writeln!(
                err,
                "note: known-good list not refreshed ({why}); using the list of {}",
                list.updated.get(..10).unwrap_or(&list.updated)
            );
            list
        }
    }
}

/// The environment variable that turns rf-tui's network use off: set to anything non-empty, nothing is fetched (no
/// known-good refresh, no release list or download) and the lists already on this machine are used. For a machine
/// with no network, and for the tests, which must never reach it.
pub const OFFLINE_VAR: &str = "RF_TUI_OFFLINE";

/// Whether a value of [`OFFLINE_VAR`] turns the network off: set and non-empty.
pub fn is_offline(v: Option<&std::ffi::OsStr>) -> bool {
    v.is_some_and(|v| !v.is_empty())
}

/// Whether [`OFFLINE_VAR`] is set (non-empty) in this process's environment.
pub fn offline() -> bool {
    is_offline(std::env::var_os(OFFLINE_VAR).as_deref())
}

/// [`ensure_fresh`], unless `offline`: then [`current_at`] as it is, with no fetch, no record of one and no note.
pub fn ensure_fresh_or_offline(
    data_dir: &Path,
    f: &dyn Fetch,
    now: SystemTime,
    err: &mut dyn Write,
    offline: bool,
) -> List {
    if offline {
        return current_at(data_dir, now);
    }
    ensure_fresh(data_dir, f, now, err)
}

/// [`ensure_fresh`] on the real data dir, over HTTPS, at the current time, or no fetch at all when [`OFFLINE_VAR`] is
/// set. With no data dir there is nothing to cache and nobody to ask: the embedded list.
pub fn ensure_fresh_real(err: &mut dyn Write) -> List {
    match crate::data_dir::data_dir() {
        Some(d) => ensure_fresh_or_offline(&d, &Https, SystemTime::now(), err, offline()),
        None => embedded_list(),
    }
}

/// [`current`] on the real data dir, with no network (the TUI's list until its background refresh answers).
pub fn current_real() -> List {
    crate::data_dir::data_dir().map_or_else(embedded_list, |d| current(&d))
}

/// How many distinct builds the list admits (one build is usually in an epoch of every area).
pub fn builds(list: &List) -> usize {
    list.epochs
        .iter()
        .flat_map(|e| e.gits.iter())
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

/// `known-good list <updated>, upstream head <8hex>, N builds`.
pub fn summary(list: &List) -> String {
    format!(
        "known-good list {}, upstream head {}, {} builds",
        list.updated,
        head8(list),
        builds(list)
    )
}

/// The first 8 characters of the list's upstream head.
pub fn head8(list: &List) -> &str {
    list.upstream_head.get(..8).unwrap_or(&list.upstream_head)
}
