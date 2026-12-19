//! The DMR ID files in the data dir: RadioID's downloaded user lists and the databases built from them.
//!
//! Everything lives in `<data dir>/iddb`. A list is `user-<YYYYMMDD>.csv`; a built database is
//! `db-<YYYYMMDD>-<hash>[-<n>].bin`, the file `iddb write` takes (whole 4096-byte pages, see [`crate::iddb_cmd`]).
//! Only the newest two of each are kept. The user list names real people: nothing here prints a row, and every file
//! is written mode 0600 as a partial file first and then renamed, so a failed write leaves the old file whole.
//!
//! The list is RadioID's public user list, [`USER_CSV_URL`] (checked 2026-12-19: HTTP 200, about 17 MB, refreshed
//! daily). It is fetched only when the operator asks, never when `RF_TUI_OFFLINE` is set.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dm32_codeplug::iddb::PAGE;
use sha2::{Digest, Sha256};

use crate::known_good_fetch::{Fetch, offline};
use crate::safe_write::{create_partial, partial_path};

/// RadioID's public user list, with a `RADIO_ID,` header line.
pub const USER_CSV_URL: &str = "https://radioid.net/static/user.csv";

/// The list is about 17 MB: it gets a long timeout.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);

/// The first bytes of a real list; anything else (an error page) is not one.
const HEADER: &[u8] = b"RADIO_ID,";

/// How many lists and how many built databases are kept.
const KEEP: usize = 2;

/// The folder of the DMR ID files.
pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("iddb")
}

/// Today's date in UTC as `YYYYMMDD`, for the file names.
pub fn utc_today() -> String {
    jiff::Timestamp::now().strftime("%Y%m%d").to_string()
}

/// `bytes` written to `path` (its folder made if missing): a partial file, mode 0600, synced, then renamed over it.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let partial = partial_path(path);
    // A partial file left by a crash is only ever ours.
    let _ = std::fs::remove_file(&partial);
    let mut f = create_partial(&partial)?;
    let r = f
        .write_all(bytes)
        .and_then(|()| f.sync_all())
        .and_then(|()| {
            drop(f);
            std::fs::rename(&partial, path)
        });
    if r.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    r
}

/// `YYYYMMDD` when `s` is eight digits.
fn is_date(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|b| b.is_ascii_digit())
}

/// The lists in the folder, oldest first: path and date.
fn lists(data_dir: &Path) -> Vec<(PathBuf, String)> {
    let Ok(rd) = std::fs::read_dir(dir(data_dir)) else {
        return Vec::new();
    };
    let mut v: Vec<(PathBuf, String)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let date = name.strip_prefix("user-")?.strip_suffix(".csv")?;
            is_date(date).then(|| (e.path(), date.to_string()))
        })
        .collect();
    v.sort_by(|a, b| a.1.cmp(&b.1));
    v
}

/// The newest downloaded list and its date.
pub fn newest_list(data_dir: &Path) -> Option<(PathBuf, String)> {
    lists(data_dir).pop()
}

/// Download RadioID's list as `user-<today>.csv` (`today` is `YYYYMMDD`), keep the newest two lists, and say where it
/// went. Refused when `RF_TUI_OFFLINE` is set. A failed or bad download changes nothing.
pub fn download(data_dir: &Path, f: &dyn Fetch, today: &str) -> Result<PathBuf, String> {
    download_with(data_dir, f, today, offline())
}

/// [`download`] with `offline` given, so a test need not set the variable.
pub fn download_with(
    data_dir: &Path,
    f: &dyn Fetch,
    today: &str,
    offline: bool,
) -> Result<PathBuf, String> {
    if offline {
        return Err("RF_TUI_OFFLINE is set: rf-tui does not download".into());
    }
    if !is_date(today) {
        return Err(format!("{today:?} is not a date (YYYYMMDD)"));
    }
    let body = f
        .get(USER_CSV_URL, DOWNLOAD_TIMEOUT)
        .map_err(|e| format!("cannot download {USER_CSV_URL}: {e}"))?;
    if !body.starts_with(HEADER) {
        return Err(format!(
            "{USER_CSV_URL} did not return a user list (it does not start with the RADIO_ID header); nothing kept"
        ));
    }
    // A list cut off in transit, or with no users, must not replace a good one.
    let has_row = body
        .iter()
        .position(|&b| b == b'\n')
        .is_some_and(|i| body.len() > i + 1);
    if !body.ends_with(b"\n") || !has_row {
        return Err(format!(
            "{USER_CSV_URL} returned a list that is cut off or has no users; nothing kept"
        ));
    }
    let path = dir(data_dir).join(format!("user-{today}.csv"));
    write_private(&path, &body).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let all = lists(data_dir);
    for (old, _) in all.iter().take(all.len().saturating_sub(KEEP)) {
        let _ = std::fs::remove_file(old);
    }
    Ok(path)
}

/// What names a set of countries in a file name: eight hex digits of the lowercased names, sorted, joined with
/// commas, hashed; or `all` when there are none (blank entries do not count), which no hash can equal.
fn countries_hash(countries: &[String]) -> String {
    let mut c: Vec<String> = countries
        .iter()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if c.is_empty() {
        return "all".into();
    }
    c.sort();
    let d = Sha256::digest(c.join(",").as_bytes());
    d[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// Keep a built database as `db-<today>-<hash of the countries>.bin`. The same bytes again give the same file; other
/// bytes for the same day and countries get `-2`, `-3`, ... Afterwards only the newest two `db-*.bin` remain (the
/// one just saved among them).
pub fn save_db(
    data_dir: &Path,
    pages: &[[u8; PAGE]],
    countries: &[String],
    today: &str,
) -> std::io::Result<PathBuf> {
    let bytes = pages.concat();
    let base = format!("db-{today}-{}", countries_hash(countries));
    let d = dir(data_dir);
    let mut n = 1;
    let path = loop {
        let name = if n == 1 {
            format!("{base}.bin")
        } else {
            format!("{base}-{n}.bin")
        };
        let p = d.join(name);
        match std::fs::read(&p) {
            Ok(b) if b == bytes => return Ok(p),
            Ok(_) => n += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break p,
            Err(e) => return Err(e),
        }
    };
    write_private(&path, &bytes)?;
    prune_dbs(&d, &path);
    Ok(path)
}

/// Remove all but the newest [`KEEP`] databases in `d` (newest by the date in the name, then by when it was
/// written), never `keep`.
fn prune_dbs(d: &Path, keep: &Path) {
    let Ok(rd) = std::fs::read_dir(d) else { return };
    let mut v: Vec<_> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let rest = name.strip_prefix("db-")?.strip_suffix(".bin")?;
            let date = rest.get(..8).filter(|s| is_date(s))?.to_string();
            let t = e.metadata().and_then(|m| m.modified()).ok()?;
            Some((date, t, e.path()))
        })
        .collect();
    v.sort();
    let extra = v.len().saturating_sub(KEEP);
    for (_, _, p) in v.iter().take(extra) {
        if p != keep {
            let _ = std::fs::remove_file(p);
        }
    }
}
