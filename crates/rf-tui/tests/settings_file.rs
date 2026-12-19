//! The settings file on disk: missing, saved, read back, and the picker's last folder beside it.

use std::path::PathBuf;

use rf_tui::settings::{FILE, Key, Times, load, picker_last, set_picker_last};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch(name: &str) -> Scratch {
    let d = std::env::temp_dir().join(format!("rf-tui-settings-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    Scratch(d)
}

#[test]
fn load_missing_is_defaults_and_creates_nothing() {
    let d = scratch("missing");
    std::fs::create_dir_all(&d.0).unwrap();
    let s = load(&d.0);
    assert_eq!(s.times, Times::Local);
    assert!(!s.slow_cable);
    assert!(s.warnings.is_empty());
    assert!(!d.0.join(FILE).exists());
}

#[test]
fn save_then_load_round_trips() {
    let d = scratch("round");
    std::fs::create_dir_all(&d.0).unwrap();
    let mut s = load(&d.0);
    s.set(Key::Times, "utc").unwrap();
    s.set(Key::Port, "/dev/cu.usbserial-10").unwrap();
    s.set(Key::Countries, "New Zealand, Australia").unwrap();
    s.save(&d.0).unwrap();
    let text = std::fs::read_to_string(d.0.join(FILE)).unwrap();
    assert_eq!(text, s.render());
    let back = load(&d.0);
    assert_eq!(back.times, Times::Utc);
    assert_eq!(back.port.as_deref(), Some("/dev/cu.usbserial-10"));
    assert_eq!(back.countries, ["New Zealand", "Australia"]);
    assert!(!d.0.join(format!("{FILE}.partial")).exists());
}

#[test]
fn save_creates_the_dir() {
    let d = scratch("fresh");
    let dir = d.0.join("not").join("yet");
    let mut s = load(&dir);
    s.set(Key::SlowCable, "on").unwrap();
    s.save(&dir).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join(FILE)).unwrap(),
        "slow_cable = on\n"
    );
}

#[test]
fn picker_last_round_trips() {
    let d = scratch("picker");
    std::fs::create_dir_all(&d.0).unwrap();
    assert_eq!(picker_last(&d.0), None);
    let folder = d.0.join("codeplugs");
    set_picker_last(&d.0, &folder).unwrap();
    assert_eq!(picker_last(&d.0), Some(folder));
}

/// The README's example file is one rf-tui reads without a warning.
#[test]
fn the_readme_example_reads_clean() {
    let readme = include_str!("../../../README.md");
    let after = &readme[readme.find("#### Settings").expect("a Settings section")..];
    let example: String = after
        .lines()
        .skip_while(|l| !l.starts_with("    "))
        .take_while(|l| l.starts_with("    "))
        .map(|l| format!("{}\n", &l[4..]))
        .collect();
    let s = rf_tui::settings::parse(&example);
    assert!(s.warnings.is_empty(), "{:?}\n{example}", s.warnings);
    assert_eq!(s.countries, ["New Zealand", "Australia"]);
}
