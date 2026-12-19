//! The settings file through the binary: slow cable mode for the flash commands, the countries for `iddb build`, a
//! flag winning, and a line the file can't use warned about without stopping the command.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[path = "common/bin.rs"]
mod isolated;

use rf_tui::gates::EXIT_REFUSED;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch(name: &str) -> Scratch {
    let d = std::env::temp_dir().join(format!("rf-tui-settingscli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Scratch(d)
}

#[derive(Debug)]
struct Out {
    code: i32,
    out: String,
    err: String,
}

fn bin(home: &Path, args: &[&str]) -> Out {
    let o = isolated::bin_at(home).args(args).output().unwrap();
    Out {
        code: o.status.code().unwrap(),
        out: String::from_utf8(o.stdout).unwrap(),
        err: String::from_utf8(o.stderr).unwrap(),
    }
}

/// `settings.txt` in the data dir `HOME/.local/share/rf-tui`.
fn settings(home: &Path, text: &str) {
    let d = home.join(".local").join("share").join("rf-tui");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("settings.txt"), text).unwrap();
}

/// As `tests/flash_cmd.rs`: a host whose 2 ms sleeps run far late can't meet slow cable mode's window at all.
fn coarse_timers() -> bool {
    let mut d: Vec<Duration> = (0..40)
        .map(|_| {
            let t = Instant::now();
            std::thread::sleep(Duration::from_millis(2));
            t.elapsed()
        })
        .collect();
    d.sort();
    d[37] > Duration::from_millis(10)
}

const ROM: [&str; 5] = ["flash", "backup", "--via-rom", "--port", "sim:latency=60"];

#[test]
fn slow_cable_from_settings() {
    let home = scratch("slow");
    settings(&home.0, "slow_cable = on\n");
    let r = bin(&home.0, &ROM);
    assert!(
        r.err.contains("slow cable mode: on (from settings)"),
        "{r:?}"
    );
    if coarse_timers() {
        eprintln!("slow cable mode's load not judged: this host's timers are too coarse");
        return;
    }
    // the sim follows real time: a scheduler-late answer may miss the window now and then (as tests/flash_cmd.rs)
    let ok = r.code == 0 || (0..2).any(|_| bin(&home.0, &ROM).code == 0);
    assert!(ok, "{r:?}");
}

#[test]
fn no_settings_no_note() {
    let home = scratch("none");
    let r = bin(&home.0, &ROM);
    assert!(!r.err.contains("(from settings)"), "{r:?}");
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("--slow-cable"), "{r:?}");
}

#[test]
fn a_bad_line_warns_once_and_runs() {
    let home = scratch("bad");
    let plain = bin(&home.0, &["flash", "backup", "--port", "sim"]);
    settings(&home.0, "tiems = utc\n");
    let r = bin(&home.0, &["flash", "backup", "--port", "sim"]);
    let warning = r#"line 1 not used: "tiems = utc" (unknown name)"#;
    assert_eq!(r.err.matches(warning).count(), 1, "{r:?}");
    assert_eq!(r.code, plain.code, "{r:?}\n{plain:?}");
}

/// Synthetic users only (never RadioID data), as `tests/iddb_cmd.rs`.
fn users_csv() -> String {
    let mut s = String::from("RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\n");
    for (i, country) in ["New Zealand", "New Zealand", "Australia"]
        .iter()
        .enumerate()
    {
        s.push_str(&format!(
            "{},ZZ{i}T{i},Test,User,Town,S,{country}\n",
            5_300_001 + i as u32
        ));
    }
    s
}

#[test]
fn countries_from_settings() {
    let home = scratch("countries");
    let csv = home.0.join("user.csv");
    std::fs::write(&csv, users_csv()).unwrap();
    settings(&home.0, "countries = New Zealand\n");
    let out = home.0.join("db.iddb");
    let r = bin(
        &home.0,
        &[
            "iddb",
            "build",
            "--csv",
            csv.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_eq!(r.code, 0, "{r:?}");
    assert!(
        r.err.contains("countries: New Zealand (from settings)"),
        "{r:?}"
    );
    assert!(r.out.contains("2 users"), "{r:?}");
    // a flag wins, and then the setting is not named
    let out2 = home.0.join("au.iddb");
    let r = bin(
        &home.0,
        &[
            "iddb",
            "build",
            "--countries",
            "Australia",
            "--csv",
            csv.to_str().unwrap(),
            "--out",
            out2.to_str().unwrap(),
        ],
    );
    assert_eq!(r.code, 0, "{r:?}");
    assert!(!r.err.contains("(from settings)"), "{r:?}");
    assert!(
        r.out.contains("1 users") || r.out.contains("1 user"),
        "{r:?}"
    );
}
