//! Fetching and caching the known-good list: a fake `Fetch` and temp dirs; no network, no real data dir.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rf_tui::compat::embedded_list;
use rf_tui::known_good_fetch::{
    CACHE_FILE, FETCHED_FILE, Fetch, FetchError, LIST_URL, current_at, ensure_fresh,
    ensure_fresh_or_offline, is_offline, refresh, summary,
};

/// A list text with the given `updated` and upstream head (a few lines of epochs are enough).
fn text(updated: &str, head: &str) -> String {
    format!(
        "format = 1\nupdated = \"{updated}\"\nupstream_head = \"{head}\"\n\
         [[epoch]]\narea = \"codeplug\"\nid = \"codeplug-1\"\nfrom = \"{head}\"\ngits = [\"{}\"]\nheld_at = \"\"\nclosed_by = \"\"\n",
        &head[..8]
    )
}

const HEAD_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// `YYYY-MM-DDTHH:MM:SSZ` of `t` (UTC).
fn stamp(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil_from_days (Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

fn now() -> SystemTime {
    // after the embedded list's date, so a cache stamped relative to it is newer than the embedded copy
    UNIX_EPOCH + Duration::from_secs(1_800_000_000 + 86_400 * 365)
}

struct Fake {
    answer: Result<String, FetchError>,
    calls: Cell<u32>,
    timeouts: RefCell<Vec<Duration>>,
    urls: RefCell<Vec<String>>,
}

impl Fake {
    fn new(answer: Result<String, FetchError>) -> Self {
        Fake {
            answer,
            calls: Cell::new(0),
            timeouts: RefCell::new(Vec::new()),
            urls: RefCell::new(Vec::new()),
        }
    }
}

impl Fetch for Fake {
    fn get(&self, url: &str, timeout: Duration) -> Result<Vec<u8>, FetchError> {
        self.calls.set(self.calls.get() + 1);
        self.timeouts.borrow_mut().push(timeout);
        self.urls.borrow_mut().push(url.to_string());
        self.answer.clone().map(String::into_bytes)
    }
}

/// A fetch that must not be called.
struct Never;
impl Fetch for Never {
    fn get(&self, _: &str, _: Duration) -> Result<Vec<u8>, FetchError> {
        panic!("the list must not be fetched");
    }
}

fn put_cache(dir: &Path, body: &str) {
    std::fs::write(dir.join(CACHE_FILE), body).unwrap();
}

/// This machine last fetched the list at `t`.
fn put_fetched(dir: &Path, t: SystemTime) {
    std::fs::write(dir.join(FETCHED_FILE), stamp(t)).unwrap();
}

#[test]
fn offline_uses_embedded() {
    let d = tempfile::tempdir().unwrap();
    let f = Fake::new(Err("no route to host".into()));
    let mut err = Vec::new();
    let list = ensure_fresh(d.path(), &f, now(), &mut err);
    assert_eq!(list, embedded_list());
    let err = String::from_utf8(err).unwrap();
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(
        err.starts_with(
            "note: known-good list not refreshed (no route to host); using the list of 2026-"
        ),
        "{err}"
    );
    assert!(!d.path().join(CACHE_FILE).exists());
    assert_eq!(f.calls.get(), 1);
}

#[test]
fn cache_newer_than_embedded_used() {
    let d = tempfile::tempdir().unwrap();
    let t = stamp(now() - Duration::from_secs(3600));
    put_cache(d.path(), &text(&t, HEAD_A));
    let list = current_at(d.path(), now());
    assert_eq!(list.updated, t);
    assert_eq!(list.upstream_head, HEAD_A);
}

#[test]
fn cache_older_than_embedded_loses() {
    let d = tempfile::tempdir().unwrap();
    put_cache(d.path(), &text("2020-01-01T00:00:00Z", HEAD_A));
    assert_eq!(current_at(d.path(), now()), embedded_list());
}

#[test]
fn malformed_download_ignored_cache_kept() {
    let d = tempfile::tempdir().unwrap();
    let t = stamp(now() - Duration::from_secs(30 * 3600));
    let good = text(&t, HEAD_A);
    put_cache(d.path(), &good);
    let f = Fake::new(Ok("format = 7\nthis is not a list".into()));
    let mut err = Vec::new();
    let list = ensure_fresh(d.path(), &f, now(), &mut err);
    assert_eq!(f.calls.get(), 1);
    assert_eq!(list.updated, t);
    assert_eq!(
        std::fs::read_to_string(d.path().join(CACHE_FILE)).unwrap(),
        good
    );
    assert!(
        String::from_utf8(err)
            .unwrap()
            .starts_with("note: known-good list not refreshed (")
    );
    // no partial file left behind: the cache, and the record of the fetch (a refused response still counts)
    let mut names: Vec<_> = std::fs::read_dir(d.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, [FETCHED_FILE, CACHE_FILE]);
}

#[test]
fn fresh_cache_no_fetch() {
    let d = tempfile::tempdir().unwrap();
    let t = stamp(now() - Duration::from_secs(3600));
    put_cache(d.path(), &text(&t, HEAD_A));
    put_fetched(d.path(), now() - Duration::from_secs(3600));
    let mut err = Vec::new();
    let list = ensure_fresh(d.path(), &Never, now(), &mut err);
    assert_eq!(list.updated, t);
    assert!(err.is_empty());
}

#[test]
fn stale_cache_refetched() {
    let d = tempfile::tempdir().unwrap();
    let old = stamp(now() - Duration::from_secs(25 * 3600));
    put_cache(d.path(), &text(&old, HEAD_A));
    put_fetched(d.path(), now() - Duration::from_secs(25 * 3600));
    let new = stamp(now() - Duration::from_secs(60));
    let f = Fake::new(Ok(text(&new, HEAD_A)));
    let mut err = Vec::new();
    let list = ensure_fresh(d.path(), &f, now(), &mut err);
    assert_eq!(f.calls.get(), 1);
    assert_eq!(list.updated, new);
    assert!(err.is_empty());
    assert_eq!(f.urls.borrow()[0], LIST_URL);
    // the cache was replaced
    assert_eq!(current_at(d.path(), now()).updated, new);
}

#[test]
fn refresh_timeout_is_3s() {
    let d = tempfile::tempdir().unwrap();
    let f = Fake::new(Err("timed out".into()));
    let mut err = Vec::new();
    ensure_fresh(d.path(), &f, now(), &mut err);
    assert_eq!(*f.timeouts.borrow(), vec![Duration::from_secs(3)]);
}

#[test]
fn refresh_writes_cache_and_summary_counts_builds() {
    let d = tempfile::tempdir().unwrap();
    let new = stamp(now());
    let f = Fake::new(Ok(text(&new, HEAD_A)));
    let list = refresh(d.path(), &f, Duration::from_secs(5), now()).unwrap();
    assert_eq!(*f.timeouts.borrow(), vec![Duration::from_secs(5)]);
    assert_eq!(
        summary(&list),
        format!("known-good list {new}, upstream head aaaaaaaa, 1 builds")
    );
    assert!(d.path().join(CACHE_FILE).exists());
}

#[test]
fn older_download_does_not_replace_newer_cache() {
    let d = tempfile::tempdir().unwrap();
    let newer = text(&stamp(now() - Duration::from_secs(30 * 3600)), HEAD_A);
    put_cache(d.path(), &newer);
    let older = text(
        &stamp(now() - Duration::from_secs(60 * 3600)),
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    );
    let f = Fake::new(Ok(older));
    let list = refresh(d.path(), &f, Duration::from_secs(3), now()).unwrap();
    assert_eq!(f.calls.get(), 1);
    assert_eq!(list.upstream_head, HEAD_A);
    assert_eq!(
        std::fs::read_to_string(d.path().join(CACHE_FILE)).unwrap(),
        newer
    );
}

/// Staleness is when this machine last fetched, not the list's `updated`: on quiet upstream days the job publishes no
/// new commit, so `updated` stops moving. A fetch that brings the same list back still counts, and no command fetches
/// again within 24 h.
#[test]
fn quiet_upstream_same_list_not_refetched_within_24h() {
    let d = tempfile::tempdir().unwrap();
    let same = text(&stamp(now() - Duration::from_secs(72 * 3600)), HEAD_A);
    put_cache(d.path(), &same);
    put_fetched(d.path(), now() - Duration::from_secs(25 * 3600));
    let f = Fake::new(Ok(same.clone()));
    let mut err = Vec::new();
    ensure_fresh(d.path(), &f, now(), &mut err);
    assert_eq!(f.calls.get(), 1);
    assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
    // an hour later, and 23 h later: the cache's `updated` is three days old, but this machine fetched just now
    for later in [3600, 23 * 3600] {
        let list = ensure_fresh(
            d.path(),
            &Never,
            now() + Duration::from_secs(later),
            &mut err,
        );
        assert_eq!(list.upstream_head, HEAD_A);
    }
    assert!(err.is_empty());
    // an older list counts as a fetch too
    let d = tempfile::tempdir().unwrap();
    put_cache(d.path(), &same);
    put_fetched(d.path(), now() - Duration::from_secs(25 * 3600));
    let older = text(&stamp(now() - Duration::from_secs(96 * 3600)), HEAD_A);
    let f = Fake::new(Ok(older));
    ensure_fresh(d.path(), &f, now(), &mut err);
    assert_eq!(f.calls.get(), 1);
    ensure_fresh(
        d.path(),
        &Never,
        now() + Duration::from_secs(3600),
        &mut err,
    );
    // and a day later it is fetched again
    let f = Fake::new(Ok(same));
    ensure_fresh(
        d.path(),
        &f,
        now() + Duration::from_secs(25 * 3600),
        &mut err,
    );
    assert_eq!(f.calls.get(), 1);
}

/// A list whose `updated` is more than a day ahead (a typo, or a poisoned file) would win every comparison until then
/// and freeze the client on it: it is ignored, downloaded or cached.
#[test]
fn future_updated_rejected() {
    let d = tempfile::tempdir().unwrap();
    let good = text(&stamp(now() - Duration::from_secs(30 * 3600)), HEAD_A);
    put_cache(d.path(), &good);
    let ahead = text(
        &stamp(now() + Duration::from_secs(49 * 3600)),
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    );
    let f = Fake::new(Ok(ahead.clone()));
    let mut err = Vec::new();
    let list = ensure_fresh(d.path(), &f, now(), &mut err);
    assert_eq!(list.upstream_head, HEAD_A);
    let err = String::from_utf8(err).unwrap();
    assert!(err.contains("in the future"), "{err}");
    assert_eq!(
        std::fs::read_to_string(d.path().join(CACHE_FILE)).unwrap(),
        good
    );
    // a cache holding one is ignored: the embedded list is used
    put_cache(d.path(), &ahead);
    assert_eq!(current_at(d.path(), now()), embedded_list());
    // within a day ahead (clock skew) is accepted
    let skew = text(&stamp(now() + Duration::from_secs(3600)), HEAD_A);
    put_cache(d.path(), &skew);
    assert_eq!(current_at(d.path(), now()).upstream_head, HEAD_A);
}

/// A response that came back but was refused (an HTTP error status, malformed, not UTF-8, dated more than a day
/// ahead) still counts as a fetch: the cache goes on being used and no command fetches again for 24 h (each would otherwise wait on the
/// server, up to 3 s, every time). A request that got no response does not count.
#[test]
fn refused_download_counts_as_a_fetch() {
    let ahead = text(
        &stamp(now() + Duration::from_secs(49 * 3600)),
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    );
    for (what, body) in [
        ("malformed", "format = 7\nthis is not a list".to_string()),
        ("future-dated", ahead),
        ("not UTF-8", String::new()),
        ("HTTP 404", String::new()),
        ("HTTP 500", String::new()),
    ] {
        let d = tempfile::tempdir().unwrap();
        let good = text(&stamp(now() - Duration::from_secs(30 * 3600)), HEAD_A);
        put_cache(d.path(), &good);
        put_fetched(d.path(), now() - Duration::from_secs(25 * 3600));
        let f = match what {
            "not UTF-8" => NotUtf8::default(),
            "HTTP 404" => NotUtf8::status(404),
            "HTTP 500" => NotUtf8::status(500),
            _ => NotUtf8::text(body),
        };
        let mut err = Vec::new();
        let list = ensure_fresh(d.path(), &f, now(), &mut err);
        assert_eq!(f.calls.get(), 1, "{what}");
        assert_eq!(list.upstream_head, HEAD_A, "{what}");
        assert!(
            String::from_utf8_lossy(&err).starts_with("note: known-good list not refreshed ("),
            "{what}: {}",
            String::from_utf8_lossy(&err)
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join(CACHE_FILE)).unwrap(),
            good,
            "{what}"
        );
        // within the day: the cache, and no fetch
        let mut err = Vec::new();
        let list = ensure_fresh(
            d.path(),
            &Never,
            now() + Duration::from_secs(23 * 3600),
            &mut err,
        );
        assert_eq!(list.upstream_head, HEAD_A, "{what}");
        assert!(err.is_empty(), "{what}");
    }
    // no response at all: tried again on the next command
    let d = tempfile::tempdir().unwrap();
    put_cache(
        d.path(),
        &text(&stamp(now() - Duration::from_secs(30 * 3600)), HEAD_A),
    );
    put_fetched(d.path(), now() - Duration::from_secs(25 * 3600));
    let f = Fake::new(Err("timed out".into()));
    let mut err = Vec::new();
    ensure_fresh(d.path(), &f, now(), &mut err);
    ensure_fresh(d.path(), &f, now() + Duration::from_secs(60), &mut err);
    assert_eq!(f.calls.get(), 2);
}

/// Serves the given body, or two bytes that are not UTF-8.
#[derive(Default)]
struct NotUtf8 {
    body: Option<String>,
    status: Option<u16>,
    calls: Cell<u32>,
}

impl NotUtf8 {
    fn text(body: String) -> Self {
        NotUtf8 {
            body: Some(body),
            ..NotUtf8::default()
        }
    }

    /// An HTTP error status instead of a body.
    fn status(code: u16) -> Self {
        NotUtf8 {
            status: Some(code),
            ..NotUtf8::default()
        }
    }
}

impl Fetch for NotUtf8 {
    fn get(&self, _: &str, _: Duration) -> Result<Vec<u8>, FetchError> {
        self.calls.set(self.calls.get() + 1);
        if let Some(code) = self.status {
            return Err(FetchError::status(code));
        }
        Ok(self
            .body
            .clone()
            .map_or_else(|| vec![0xff, 0xfe], String::into_bytes))
    }
}

/// A valid list is recorded as fetched only once the cache holds it: a cache that cannot be written leaves no record,
/// so the next command tries again.
#[test]
fn valid_list_recorded_only_after_the_cache_is_written() {
    let d = tempfile::tempdir().unwrap();
    // the cache's path is a directory with something in it: the rename over it fails
    std::fs::create_dir_all(d.path().join(CACHE_FILE).join("x")).unwrap();
    let f = Fake::new(Ok(text(&stamp(now()), HEAD_A)));
    assert!(refresh(d.path(), &f, Duration::from_secs(3), now()).is_err());
    assert!(
        !d.path().join(FETCHED_FILE).exists(),
        "a fetch was recorded though the list was not kept"
    );
}

/// `RF_TUI_OFFLINE` (any non-empty value): no fetch at all, no record of one and no note; the newest of the cache and
/// the embedded list is used as it is, however stale.
#[test]
fn offline_switch_fetches_nothing() {
    let d = tempfile::tempdir().unwrap();
    // stale on every count: no cache, no record of a fetch
    let mut err = Vec::new();
    let list = ensure_fresh_or_offline(d.path(), &Never, now(), &mut err, true);
    assert_eq!(list, embedded_list());
    assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
    assert!(!d.path().join(FETCHED_FILE).exists());
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
    // a cache is still read
    let t = stamp(now() - Duration::from_secs(72 * 3600));
    put_cache(d.path(), &text(&t, HEAD_A));
    let list = ensure_fresh_or_offline(d.path(), &Never, now(), &mut err, true);
    assert_eq!(list.updated, t);
    assert!(!d.path().join(FETCHED_FILE).exists());
    // without the switch the same stale dir is fetched
    let f = Fake::new(Err("no route to host".into()));
    ensure_fresh_or_offline(d.path(), &f, now(), &mut err, false);
    assert_eq!(f.calls.get(), 1);
    // the variable: set and non-empty
    assert!(is_offline(Some(std::ffi::OsStr::new("1"))));
    assert!(is_offline(Some(std::ffi::OsStr::new("yes"))));
    assert!(!is_offline(Some(std::ffi::OsStr::new(""))));
    assert!(!is_offline(None));
}
