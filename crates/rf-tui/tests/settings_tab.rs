//! The Settings tab: the five settings shown, changed with Enter, saved at once to the scratch data dir's
//! `settings.txt`; a line the file can't use shown under them and fixed in place.

use std::path::PathBuf;

use dm32_proto::ports::PortInfo;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rf_tui::app::{App, Tab, on_key};
use rf_tui::releases::{Release, ReleaseSource};
use rf_tui::settings::{self, PickerStart, Times};
use rf_tui::ui;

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

/// Held by every test here: the Times row and `load_settings` set the process-wide UTC flag.
static UTC_FLAG: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn utc_flag() -> std::sync::MutexGuard<'static, ()> {
    UTC_FLAG.lock().unwrap_or_else(|e| e.into_inner())
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rf-tui-settingstab-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn two_ports() -> Vec<PortInfo> {
    ["sim-a", "sim-b"]
        .into_iter()
        .map(|p| PortInfo {
            path: p.into(),
            vid: None,
            pid: None,
            product: None,
            likely_cable: true,
        })
        .collect()
}

/// A sim app on the Settings tab, its data dir holding `settings.txt` = `text` (none when `None`), loaded.
fn app_with(name: &str, text: Option<&str>) -> (App, PathBuf) {
    let dir = scratch(name);
    if let Some(t) = text {
        std::fs::write(dir.join(settings::FILE), t).unwrap();
    }
    let mut app = App::new(true, Box::new(NoNet));
    app.port_source = two_ports;
    app.data_dir = Some(dir.clone());
    app.load_settings();
    app.tab = Tab::Settings;
    (app, dir)
}

fn press(app: &mut App, code: KeyCode) {
    assert_eq!(
        on_key(app, KeyEvent::new(code, KeyModifiers::NONE), false),
        None
    );
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn file(dir: &std::path::Path) -> String {
    std::fs::read_to_string(dir.join(settings::FILE)).unwrap_or_default()
}

fn screen(app: &App) -> String {
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| ui::render(app, f)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_tab_shows_the_settings() {
    let _f = utc_flag();
    let (app, _dir) = app_with("shows", None);
    let s = screen(&app);
    for want in [
        "Times",
        "Local",
        "Slow cable mode",
        "Off",
        "Preferred radio port",
        "(search every time)",
        "File picker starts in",
        "last folder used",
        "ID database countries",
        "(all)",
        "settings.txt",
    ] {
        assert!(s.contains(want), "no {want:?} in\n{s}");
    }
    let bar = s.lines().next().unwrap();
    let at = |t: &str| bar.find(t).unwrap_or_else(|| panic!("no {t} in {bar}"));
    assert!(at("Flasher") < at("Codeplug"));
    assert!(at("Codeplug") < at("Radio"));
    assert!(at("Radio") < at("Settings"));
    assert!(at("Settings") < at("About"));
}

#[test]
fn enter_flips_and_saves() {
    let _f = utc_flag();
    let (mut app, dir) = app_with("flip", None);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.settings.times, Times::Utc);
    assert_eq!(file(&dir), "times = utc\n");
    assert!(screen(&app).contains("UTC"));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.settings.times, Times::Local);
    assert_eq!(file(&dir), "times = local\n");
}

#[test]
fn down_then_enter_on_slow_cable() {
    let _f = utc_flag();
    let (mut app, dir) = app_with("slow", None);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(file(&dir), "slow_cable = on\n");
    assert!(app.flasher.forms.backup.slow_cable);
    assert!(app.flasher.forms.recover.slow_cable);
}

#[test]
fn port_list() {
    let _f = utc_flag();
    let (mut app, dir) = app_with("ports", None);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let s = screen(&app);
    for want in ["(search every time)", "sim-a", "sim-b"] {
        assert!(s.contains(want), "no {want:?} in\n{s}");
    }
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(file(&dir), "port = sim-b\n");
    assert_eq!(app.settings.port.as_deref(), Some("sim-b"));
    // the list opens on the port set; Up Up is the search
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert_eq!(file(&dir), "port = \n");
    assert_eq!(app.settings.port, None);
    assert!(screen(&app).contains("(search every time)"));
}

#[test]
fn countries_text() {
    let _f = utc_flag();
    let (mut app, dir) = app_with("countries", None);
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    typed(&mut app, "NZ, Australia");
    press(&mut app, KeyCode::Enter);
    assert_eq!(file(&dir), "countries = NZ, Australia\n");
    assert_eq!(app.settings.countries, ["NZ", "Australia"]);
    // the field opens on the value; Esc leaves the file as it is
    press(&mut app, KeyCode::Enter);
    assert!(screen(&app).contains("NZ, Australia"));
    typed(&mut app, ", Fiji");
    press(&mut app, KeyCode::Esc);
    assert_eq!(file(&dir), "countries = NZ, Australia\n");
    assert_eq!(app.tab, Tab::Settings, "Esc closed the field, not the tab");
}

#[test]
fn picker_start_text() {
    let _f = utc_flag();
    let (mut app, dir) = app_with("picker", None);
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    assert!(screen(&app).contains("last"));
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Backspace);
    typed(&mut app, "/tmp/codeplugs");
    press(&mut app, KeyCode::Enter);
    assert_eq!(file(&dir), "picker_start = /tmp/codeplugs\n");
    assert_eq!(
        app.settings.picker_start,
        PickerStart::Folder("/tmp/codeplugs".into())
    );
    // emptied: back to the last folder used
    press(&mut app, KeyCode::Enter);
    for _ in 0.."/tmp/codeplugs".len() {
        press(&mut app, KeyCode::Backspace);
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(file(&dir), "picker_start = last\n");
}

#[test]
fn keys_while_typing_are_text() {
    let _f = utc_flag();
    let (mut app, dir) = app_with("typing", None);
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    typed(&mut app, "q");
    press(&mut app, KeyCode::Tab);
    assert!(!app.quit, "q typed, not quit");
    assert_eq!(app.tab, Tab::Settings, "Tab while typing stays");
    app.paste("Japan\nignored");
    press(&mut app, KeyCode::Enter);
    assert_eq!(file(&dir), "countries = qJapan\n");
}

#[test]
fn a_warned_line_is_shown_and_fixed_in_place() {
    let _f = utc_flag();
    let (mut app, dir) = app_with("warned", Some("slow_cable = maybe\n"));
    let s = screen(&app);
    assert!(
        s.contains(r#"line 1 not used: "slow_cable = maybe" (off or on)"#),
        "{s}"
    );
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(file(&dir), "slow_cable = on\n");
    assert!(!screen(&app).contains("not used"));
}

#[test]
fn tab_cycles_through_settings() {
    let _f = utc_flag();
    let (mut app, _dir) = app_with("cycle", None);
    app.tab = Tab::Radio;
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.tab, Tab::Settings);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.tab, Tab::About);
}

/// A file that can't be read is never overwritten: the change holds for this run only, and the status line says why.
#[test]
fn an_unreadable_file_is_not_overwritten() {
    let _f = utc_flag();
    let (mut app, dir) = app_with("unreadable", None);
    let bytes = b"# Jos\xe9's radio\ntimes = utc\n";
    std::fs::write(dir.join(settings::FILE), bytes).unwrap();
    app.load_settings();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(std::fs::read(dir.join(settings::FILE)).unwrap(), bytes);
    assert!(app.settings.slow_cable, "in use for this run");
    let m = app.message.clone().unwrap_or_default();
    assert!(m.contains("not overwritten"), "{m}");
}

/// A line added by hand while the TUI runs survives a change made in the tab.
#[test]
fn a_hand_edit_meanwhile_is_kept() {
    let _f = utc_flag();
    let (mut app, dir) = app_with("meanwhile", Some("# mine\n"));
    std::fs::write(dir.join(settings::FILE), "# mine\ncountries = NZ\n").unwrap();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(file(&dir), "# mine\ncountries = NZ\nslow_cable = on\n");
    assert_eq!(app.settings.countries, ["NZ"]);
}
