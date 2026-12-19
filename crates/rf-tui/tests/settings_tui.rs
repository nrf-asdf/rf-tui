//! The settings in the TUI: times in UTC, slow cable mode's start, the preferred port, the file picker's start, and a
//! line the file can't use on the status line. Scratch data dirs only.

use std::path::{Path, PathBuf};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rf_tui::app::{Action, App, Modal, Tab, on_key, update};
use rf_tui::radio_search::{Candidate, Found};
use rf_tui::releases::{Release, ReleaseSource};
use rf_tui::settings;
use rf_tui::sim;
use rf_tui::tui::editor_ui::codeplug_picker;
use rf_tui::tui::file_picker::FilePicker;
use rf_tui::tui::local_time;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");

struct NoNet;

impl ReleaseSource for NoNet {
    fn family(&self) -> dm32_proto::version::RadioFamily {
        dm32_proto::version::RadioFamily::Fork
    }
    fn list(&self) -> Result<Vec<Release>, String> {
        Err("no network in tests".into())
    }
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        Err(format!("no network in tests: {url}"))
    }
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rf-tui-settingstui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Held by whatever sets the process-wide UTC flag (`load_settings` does): `utc_times` must not see it change.
static UTC_FLAG: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn utc_flag() -> std::sync::MutexGuard<'static, ()> {
    UTC_FLAG.lock().unwrap_or_else(|e| e.into_inner())
}

/// A sim app (no port picked) on the Codeplug tab, its data dir `dir` holding `settings.txt` = `text`, loaded.
fn app_with(name: &str, text: &str) -> (App, PathBuf) {
    let _flag = utc_flag();
    let dir = scratch(name);
    std::fs::write(dir.join(settings::FILE), text).unwrap();
    let mut app = App::new(true, Box::new(NoNet));
    app.data_dir = Some(dir.clone());
    app.tab = Tab::Codeplug;
    app.load_settings();
    (app, dir)
}

fn real(app: &mut App, code: KeyCode) {
    assert_eq!(
        on_key(app, KeyEvent::new(code, KeyModifiers::NONE), false),
        None
    );
}

/// The only test that sets the process-wide UTC flag: every assertion about it is here.
#[test]
fn utc_times() {
    let _flag = utc_flag();
    local_time::set_utc(true);
    assert_eq!(
        local_time::from_utc_stamp("2026-12-19 01:02:03 UTC"),
        "2026-12-19 01:02:03"
    );
    assert_eq!(local_time::date_of("2026-12-19T23:30:00Z"), "2026-12-19");
    assert_eq!(local_time::date_of("not a date at all"), "not a date");
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(86_400 * 365);
    assert_eq!(local_time::minutes(t), "1971-01-01 00:00");
    local_time::set_utc(false);
}

#[test]
fn slow_cable_starts_on() {
    let (app, _dir) = app_with("slow", "slow_cable = on\n");
    assert!(app.flasher.forms.backup.slow_cable);
    assert!(app.flasher.forms.recover.slow_cable);
    let (app, _dir) = app_with("slow-off", "");
    assert!(!app.flasher.forms.backup.slow_cable);
}

fn two_radios() -> Found {
    let fw = sim::connect(sim::SIM_PORT).unwrap();
    let cand = |port: &str| Candidate {
        port: port.into(),
        firmware: fw.clone(),
    };
    Found {
        radios: vec![cand(sim::SIM_PORT), cand("sim:second")],
        ..Default::default()
    }
}

#[test]
fn the_preferred_port_is_taken_without_asking() {
    let (mut app, _dir) = app_with("port", "port = sim:second\n");
    app.finish_find_radio(two_radios());
    assert_eq!(app.port.as_deref(), Some("sim:second"));
    assert!(!matches!(app.modal, Some(Modal::Radio { .. })));
}

#[test]
fn a_missing_preferred_port_searches_as_before() {
    let (mut app, _dir) = app_with("port-gone", "port = gone\n");
    app.finish_find_radio(two_radios());
    assert!(matches!(app.modal, Some(Modal::Radio { .. })));
    assert_eq!(app.port, None);
}

#[test]
fn the_picker_opens_in_the_last_folder() {
    let (mut app, dir) = app_with("last", "");
    update(&mut app, Action::Select, &mut sim::connect);
    app.tab = Tab::Codeplug;
    let a = dir.join("a");
    std::fs::create_dir_all(&a).unwrap();
    let f = a.join("mine.bin");
    std::fs::write(&f, CORPUS).unwrap();
    real(&mut app, KeyCode::Char('f'));
    assert!(matches!(app.modal, Some(Modal::File { .. })));
    app.paste(&format!("{}\n", f.display()));
    real(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none(), "{:?}", app.codeplug.message);
    assert_eq!(settings::picker_last(&dir), Some(a.clone()));
    assert_eq!(codeplug_picker(&app, None).start, a);
}

#[test]
fn a_missing_start_folder_falls_back() {
    let dir = scratch("nope");
    let nope: &Path = &dir.join("nope");
    let (app, _d) = app_with("nope-app", &format!("picker_start = {}\n", nope.display()));
    let usual = rf_tui::tui::editor_ui::codeplugs_dir(&app).unwrap();
    let cfg = codeplug_picker(&app, None);
    assert_eq!(cfg.start, usual);
    let p = FilePicker::open(cfg);
    let note = p.note().unwrap_or_default().to_string();
    assert!(note.contains("nope"), "{note}");
}

#[test]
fn a_bad_line_is_on_the_status_line() {
    let (app, _dir) = app_with("bad", "tiems = utc\n");
    assert!(
        app.message
            .as_deref()
            .unwrap_or("")
            .contains("line 1 not used"),
        "{:?}",
        app.message
    );
}
