//! The downloaded RadioID lists and the built databases in the data dir (scratch dirs, a fake fetch, no network).

use std::cell::Cell;
use std::path::PathBuf;
use std::time::Duration;

use dm32_codeplug::iddb::PAGE;
use rf_tui::iddb_files::{dir, download_with, newest_list, save_db};
use rf_tui::known_good_fetch::{Fetch, FetchError};

struct Fake {
    body: Result<Vec<u8>, FetchError>,
    calls: Cell<usize>,
}

impl Fake {
    fn ok(b: &str) -> Self {
        Fake {
            body: Ok(b.as_bytes().to_vec()),
            calls: Cell::new(0),
        }
    }
    fn err() -> Self {
        Fake {
            body: Err("no route".into()),
            calls: Cell::new(0),
        }
    }
}

impl Fetch for Fake {
    fn get(&self, _url: &str, timeout: Duration) -> Result<Vec<u8>, FetchError> {
        assert_eq!(timeout, Duration::from_secs(300));
        self.calls.set(self.calls.get() + 1);
        self.body.clone()
    }
}

const LIST: &str = "RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\n10000001,ZZ1AAA,A,B,C,D,New Zealand\n";

fn scratch(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("rf-tui-iddb-files-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn names(d: &std::path::Path, prefix: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir(d))
        .map(|r| {
            r.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with(prefix))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
fn download_saves_a_private_list() {
    let d = scratch("dl");
    let p = download_with(&d, &Fake::ok(LIST), "20261219", false).unwrap();
    assert_eq!(p, dir(&d).join("user-20261219.csv"));
    assert_eq!(std::fs::read(&p).unwrap(), LIST.as_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(p.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert!(names(&d, "").iter().all(|n| !n.ends_with(".partial")));
}

#[test]
fn a_failed_download_keeps_the_old_list() {
    let d = scratch("fail");
    std::fs::create_dir_all(dir(&d)).unwrap();
    std::fs::write(dir(&d).join("user-20261201.csv"), LIST).unwrap();
    assert!(download_with(&d, &Fake::err(), "20261219", false).is_err());
    assert!(download_with(&d, &Fake::ok("<html>oops</html>"), "20261219", false).is_err());
    assert_eq!(newest_list(&d).unwrap().1, "20261201");
    assert_eq!(names(&d, ""), vec!["user-20261201.csv".to_string()]);
}

#[test]
fn offline_never_fetches() {
    let d = scratch("off");
    let f = Fake::ok(LIST);
    let e = download_with(&d, &f, "20261219", true).unwrap_err();
    assert!(e.contains("RF_TUI_OFFLINE"), "{e}");
    assert_eq!(f.calls.get(), 0);
}

#[test]
fn keeps_two_lists() {
    let d = scratch("two");
    for day in ["20261201", "20261210", "20261219"] {
        download_with(&d, &Fake::ok(LIST), day, false).unwrap();
    }
    assert_eq!(
        names(&d, "user-"),
        vec!["user-20261210.csv", "user-20261219.csv"]
    );
}

#[test]
fn newest_list_by_date() {
    let d = scratch("newest");
    assert!(newest_list(&d).is_none());
    std::fs::create_dir_all(dir(&d)).unwrap();
    for n in ["user-20261201.csv", "user-20261219.csv", "notes.txt"] {
        std::fs::write(dir(&d).join(n), "x").unwrap();
    }
    let (p, day) = newest_list(&d).unwrap();
    assert_eq!(day, "20261219");
    assert_eq!(p, dir(&d).join("user-20261219.csv"));
}

fn pages(b: u8) -> Vec<[u8; PAGE]> {
    vec![[b; PAGE]]
}

#[test]
fn save_db_names_reuses_and_keeps_two() {
    let d = scratch("db");
    let c = vec!["New Zealand".to_string(), "australia".to_string()];
    let a = save_db(&d, &pages(1), &c, "20261219").unwrap();
    let name = a.file_name().unwrap().to_string_lossy().into_owned();
    let h = name
        .strip_prefix("db-20261219-")
        .and_then(|s| s.strip_suffix(".bin"))
        .unwrap();
    assert_eq!(h.len(), 8, "{name}");
    assert!(h.bytes().all(|b| b.is_ascii_hexdigit()));
    // The order and case of the countries do not matter.
    let rev = vec!["AUSTRALIA".to_string(), "new zealand".to_string()];
    assert_eq!(save_db(&d, &pages(1), &rev, "20261219").unwrap(), a);
    assert_eq!(names(&d, "db-").len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(a.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    let b = save_db(&d, &pages(2), &c, "20261219").unwrap();
    assert_eq!(
        b.file_name().unwrap().to_string_lossy(),
        format!("db-20261219-{h}-2.bin")
    );
    assert_eq!(std::fs::read(&b).unwrap(), vec![2u8; PAGE]);
    let e = save_db(&d, &pages(3), &c, "20261219").unwrap();
    assert_eq!(
        e.file_name().unwrap().to_string_lossy(),
        format!("db-20261219-{h}-3.bin")
    );
    let left = names(&d, "db-");
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(b.exists() && e.exists() && !a.exists());
}

#[test]
fn utc_today_is_eight_digits() {
    let t = rf_tui::iddb_files::utc_today();
    assert!(t.len() == 8 && t.bytes().all(|b| b.is_ascii_digit()), "{t}");
}

#[test]
fn no_countries_is_all() {
    let d = scratch("all");
    let a = save_db(&d, &pages(1), &[], "20261219").unwrap();
    assert_eq!(
        a.file_name().unwrap().to_string_lossy(),
        "db-20261219-all.bin"
    );
    let blank = vec![" ".to_string(), String::new()];
    assert_eq!(save_db(&d, &pages(1), &blank, "20261219").unwrap(), a);
    let some = save_db(&d, &pages(1), &["australia".to_string()], "20261219").unwrap();
    assert_ne!(some, a);
}

#[test]
fn a_truncated_list_is_refused() {
    let d = scratch("trunc");
    std::fs::create_dir_all(dir(&d)).unwrap();
    std::fs::write(dir(&d).join("user-20261201.csv"), LIST).unwrap();
    let header = LIST.lines().next().unwrap();
    let cut = &LIST[..LIST.len() - 6];
    for body in [format!("{header}\n"), header.to_string(), cut.to_string()] {
        assert!(
            download_with(&d, &Fake::ok(&body), "20261219", false).is_err(),
            "{body:?}"
        );
        assert_eq!(newest_list(&d).unwrap().1, "20261201");
        assert_eq!(names(&d, ""), vec!["user-20261201.csv".to_string()]);
    }
}
