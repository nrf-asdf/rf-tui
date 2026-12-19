use dm32_proto::cps::RadioInfo;
use dm32_proto::identify::{Firmware, Link};
use dm32_proto::ports::PortInfo;
use dm32_proto::version::VersionInfo;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use rf_tui::app::{
    Action, App, Screen, Step, Tab, action_for, action_for_app, identify_settled, update,
};
use rf_tui::flash_cmd::{BackupArgs, FlashCmd, WriteArgs};
use rf_tui::releases::{Release, ReleaseSource};
use rf_tui::{sim, ui};

/// A release source that is never reached: these tests open no release list.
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

fn no_net() -> Box<dyn ReleaseSource + Send + Sync> {
    Box::new(NoNet)
}

fn text(app: &App) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| ui::render(app, f)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

fn port(path: &str, cable: bool) -> PortInfo {
    PortInfo {
        path: path.into(),
        vid: None,
        pid: None,
        product: None,
        likely_cable: cable,
    }
}

fn fw(git: &str) -> Firmware {
    Firmware::OpenFw {
        version: VersionInfo {
            git: git.into(),
            board: "DM-32UV".into(),
            codec: Some("dm32-048".into()),
            // a fork-only token, as every fork build sends
            features: vec!["FM".into(), "M17".into()],
            ..VersionInfo::default()
        },
        info: Some(RadioInfo {
            struct_version: 3,
            radio_type: 6,
            git: git.into(),
            build: "20261129205429".into(),
            flash_id: 0,
            features: None,
        }),
        via: Link::DebugLink,
    }
}

fn app_with(ports: Vec<PortInfo>) -> App {
    let mut a = App::new(false, no_net());
    a.ports = ports;
    a
}

#[test]
fn picker_lists_ports_cable_first() {
    let app = app_with(vec![
        port("/dev/cu.cable", true),
        port("/dev/cu.other", false),
    ]);
    let lines = text(&app);
    let cable = lines
        .iter()
        .position(|l| l.contains("/dev/cu.cable"))
        .unwrap();
    let other = lines
        .iter()
        .position(|l| l.contains("/dev/cu.other"))
        .unwrap();
    assert!(cable < other);
    assert!(lines[cable].contains("[cable]"), "{}", lines[cable]);
    assert!(!lines[other].contains("[cable]"));
}

#[test]
fn identity_screen_rw() {
    let mut app = app_with(vec![port("/dev/cu.cable", true)]);
    update(&mut app, Action::Select, &mut |_| Ok(fw("144fc773")));
    assert!(matches!(app.screen, Screen::Identity));
    let all = text(&app).join("\n");
    for s in ["DM-32UV", "144fc773", "dm32-048", "read & write"] {
        assert!(all.contains(s), "missing {s}: {all}");
    }
    let status = text(&app)[29].clone();
    assert!(status.contains("read & write"), "{status}");
    assert!(status.contains("debug link"), "{status}");
    assert!(status.contains("/dev/cu.cable"), "{status}");
}

#[test]
fn identity_screen_unknown_fw_ro() {
    let mut app = app_with(vec![port("/dev/cu.cable", true)]);
    update(&mut app, Action::Select, &mut |_| Ok(fw("deadbeef")));
    let lines = text(&app);
    let all = lines.join("\n");
    assert!(all.contains("which this build does not know"), "{all}");
    assert!(lines[29].contains("read-only"), "{}", lines[29]);
}

#[test]
fn connect_error_shows_message() {
    let mut app = app_with(vec![port("/dev/cu.cable", true)]);
    update(&mut app, Action::Select, &mut |_| {
        Err("port busy: another program has it open".into())
    });
    assert!(matches!(app.screen, Screen::Error(_)));
    assert!(text(&app).join("\n").contains("port busy: another program"));
    update(&mut app, Action::Back, &mut |_| unreachable!());
    assert!(matches!(app.screen, Screen::PortPicker));
}

#[test]
fn sim_flag_status() {
    let app = App::new(true, no_net());
    assert!(text(&app)[29].contains("sim"));
    assert_eq!(app.ports.len(), 1);
    assert_eq!(app.ports[0].path, "sim:dm32-144fc773");
}

#[test]
fn identifying_screen_and_no_port_status() {
    let mut app = App::new(false, no_net());
    app.screen = Screen::Identifying;
    let lines = text(&app);
    assert!(lines.join("\n").contains("Identifying…"));
    assert!(lines.join("\n").contains("q: quit"));
    assert!(lines[29].contains("port none"), "{}", lines[29]);
}

#[test]
fn navigation_clamps_and_refresh_keeps_sim_port() {
    let mut app = app_with(vec![port("a", false), port("b", false)]);
    let mut c = |_: &str| -> Result<Firmware, String> { unreachable!() };
    update(&mut app, Action::Up, &mut c);
    assert_eq!(app.selected, 0);
    update(&mut app, Action::Down, &mut c);
    update(&mut app, Action::Down, &mut c);
    assert_eq!(app.selected, 1);
    let mut s = App::new(true, no_net());
    update(&mut s, Action::Refresh, &mut c);
    assert_eq!(s.ports[0].path, "sim:dm32-144fc773");
}

#[test]
fn quit_sets_flag() {
    let mut app = App::new(true, no_net());
    update(&mut app, Action::Quit, &mut |_| unreachable!());
    assert!(app.quit);
}

#[test]
fn sim_end_to_end_through_update() {
    let mut app = App::new(true, no_net());
    update(&mut app, Action::Select, &mut sim::connect);
    assert!(matches!(app.screen, Screen::Identity), "{:?}", app.screen);
    let lines = text(&app);
    let all = lines.join("\n");
    for s in ["DM-32UV", "144fc773", "dm32-048", "read & write"] {
        assert!(all.contains(s), "missing {s}: {all}");
    }
    assert!(
        lines[29].contains("read & write") && lines[29].trim_end().ends_with("sim"),
        "{}",
        lines[29]
    );
    assert!(lines[29].contains("sim:dm32-144fc773"));
}

#[test]
fn shim_status_bar_is_ro() {
    let mut app = app_with(vec![port("/dev/cu.cable", true)]);
    let shim = match fw("144fc773") {
        Firmware::OpenFw { version, info, .. } => Firmware::OpenFw {
            version,
            info,
            via: Link::CpsShim,
        },
        other => other,
    };
    update(&mut app, Action::Select, &mut |_| Ok(shim.clone()));
    let lines = text(&app);
    assert!(lines[29].contains("read-only"), "{}", lines[29]);
    assert!(lines[29].contains("CPS shim"), "{}", lines[29]);
}

#[test]
fn ctrl_c_quits_like_q() {
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(action_for(ctrl_c), Some(Action::Quit));
    let q = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
    assert_eq!(action_for(q), Some(Action::Quit));
    let plain_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE);
    assert_eq!(action_for(plain_c), None);
    let mut release = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    release.kind = KeyEventKind::Release;
    assert_eq!(action_for(release), None);
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn scratch(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dm32-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_args(img: &std::path::Path) -> WriteArgs {
    WriteArgs {
        port: "sim".into(),
        any_cable: false,
        image: img.to_path_buf(),
        slow_cable: false,
        manifest: None,
        backup: true,
        use_backup: None,
        data_flash: false,
        dry_run: false,
        yes: false,
        expect_plan: None,
        accept_clear_transmit: false,
    }
}

fn backup_cmd() -> FlashCmd {
    FlashCmd::Backup(BackupArgs {
        port: "sim".into(),
        any_cable: false,
        data_flash: false,
        via_rom: false,
        slow_cable: false,
        out: None,
    })
}

/// Drain until the op is gone (its `Done` arrived), failing after a minute.
fn drain_until_done(app: &mut App) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while app.op.is_some() {
        app.drain_events();
        assert!(std::time::Instant::now() < until, "no Done: {:?}", app.log);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn tabs_switch_with_tab_key() {
    let mut app = App::new(true, no_net());
    assert_eq!(app.tab, Tab::Radio);
    let tab = action_for(key(KeyCode::Tab)).unwrap();
    assert_eq!(tab, Action::NextTab);
    let back = action_for(key(KeyCode::BackTab)).unwrap();
    assert_eq!(back, Action::PrevTab);
    let mut c = |_: &str| -> Result<Firmware, String> { unreachable!() };
    update(&mut app, tab, &mut c);
    assert_eq!(app.tab, Tab::Settings);
    update(&mut app, tab, &mut c);
    assert_eq!(app.tab, Tab::About);
    update(&mut app, tab, &mut c);
    assert_eq!(app.tab, Tab::Flasher);
    update(&mut app, back, &mut c);
    assert_eq!(app.tab, Tab::About);
    // Flasher | Codeplug | DMR IDs | Radio | Settings | About
    update(&mut app, tab, &mut c);
    update(&mut app, tab, &mut c);
    assert_eq!(app.tab, Tab::Codeplug);
    update(&mut app, tab, &mut c);
    assert_eq!(app.tab, Tab::DmrIds);
    update(&mut app, tab, &mut c);
    assert_eq!(app.tab, Tab::Radio);
    update(&mut app, back, &mut c);
    update(&mut app, back, &mut c);
    update(&mut app, back, &mut c);
    assert_eq!(app.tab, Tab::Flasher);
    update(&mut app, back, &mut c);
    assert_eq!(app.tab, Tab::About);
    let all = text(&app).join("\n");
    for s in [
        "Flasher",
        "Codeplug",
        "DMR IDs",
        "Radio",
        "About",
        "144fc773",
        "DM32-nxdn-p25",
        "rf-tui",
    ] {
        assert!(all.contains(s), "missing {s}: {all}");
    }
    // the Radio tab's keys do nothing on another tab
    update(&mut app, Action::Select, &mut c);
    assert_eq!(app.screen, Screen::PortPicker);
}

#[test]
fn status_bar_shows_identity() {
    let mut app = App::new(true, no_net());
    update(&mut app, Action::Select, &mut sim::connect);
    let status = text(&app)[29].clone();
    for s in [
        "port sim:dm32-144fc773",
        "debug link",
        "fw 144fc773",
        "read & write",
        "sim",
    ] {
        assert!(status.contains(s), "missing {s}: {status}");
    }
    let bare = text(&App::new(false, no_net()))[29].clone();
    assert!(!bare.contains("fw") && !bare.contains("sim"), "{bare}");
}

#[test]
fn quit_refused_while_op_runs() {
    let mut app = App::new(true, no_net());
    app.data_dir = Some(scratch("quit"));
    app.start_op(Step::Backup, backup_cmd()).unwrap();
    update(&mut app, Action::Quit, &mut |_| unreachable!());
    assert!(!app.quit);
    assert!(app.op.is_some());
    assert_eq!(
        app.message.as_deref(),
        Some("an operation is running: wait for it to finish")
    );
    assert!(text(&app)[29].contains("an operation is running"));
    drain_until_done(&mut app);
    assert!(app.log.iter().any(|l| l.text.contains("backup saved:")));
    assert_eq!(
        app.last_done.as_ref().map(|(s, f)| (*s, f.code)),
        Some((Step::Backup, 0))
    );
    update(&mut app, Action::Quit, &mut |_| unreachable!());
    assert!(app.quit);
}

#[test]
fn small_terminal_keeps_operation() {
    let mut app = App::new(true, no_net());
    app.data_dir = Some(scratch("small"));
    app.start_op(Step::Backup, backup_cmd()).unwrap();
    let mut term = Terminal::new(TestBackend::new(60, 20)).unwrap();
    term.draw(|f| ui::render(&app, f)).unwrap();
    let small: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(small.contains("make the window bigger"), "{small}");
    assert!(small.contains("needs 80x24"), "{small}");
    // drained while small: the log grows while the operation still runs
    let before = app.log.len();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while app.log.len() == before {
        app.drain_events();
        assert!(std::time::Instant::now() < until, "nothing streamed");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(app.op.is_some(), "still running after the first lines");
    let all = text(&app).join("\n");
    assert!(!all.contains("make the window bigger"));
    assert!(all.contains("Radio"));
    drain_until_done(&mut app);
    assert!(app.log.iter().any(|l| l.text.contains("backup saved:")));
}

#[test]
fn input_line_only_after_wants_input() {
    let mut app = App::new(true, no_net());
    let mut c = |_: &str| -> Result<Firmware, String> { unreachable!() };
    // not open: typing is ignored
    update(&mut app, Action::Char('x'), &mut c);
    assert_eq!(app.input.text, "");
    assert_eq!(
        action_for_app(&app, key(KeyCode::Char('q'))),
        Some(Action::Quit)
    );
    app.paste("abc");
    assert_eq!(app.input.text, "");
    app.input.open = true;
    assert_eq!(
        action_for_app(&app, key(KeyCode::Char('q'))),
        Some(Action::Char('q'))
    );
    update(&mut app, Action::Char('w'), &mut c);
    update(&mut app, Action::Char('\n'), &mut c);
    update(&mut app, Action::Char('r'), &mut c);
    update(&mut app, Action::Backspace, &mut c);
    assert_eq!(app.input.text, "w");
    app.paste("rite 5\nsecond line");
    assert_eq!(app.input.text, "write 5");
}

#[test]
fn typed_answer_through_the_app() {
    let mut app = App::new(true, no_net());
    let dir = scratch("typed");
    app.data_dir = Some(dir.clone());
    let img = dir.join("fw.bin");
    std::fs::write(&img, dm32_sim::synthetic_app("deadbee1", 0x8000, 7)).unwrap();
    let w = write_args(&img);
    app.start_op(Step::Install, FlashCmd::Write(w)).unwrap();
    // wait for the question, answer with the wrong word (verbatim): not confirmed
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !app.input.open {
        app.drain_events();
        assert!(std::time::Instant::now() < until, "{:?}", app.log);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        app.tab,
        Tab::Flasher,
        "a question brings the Flasher tab up"
    );
    assert!(text(&app).join("\n").contains("> "), "input line shown");
    let mut c = |_: &str| -> Result<Firmware, String> { unreachable!() };
    for ch in "write 999".chars() {
        update(&mut app, Action::Char(ch), &mut c);
    }
    update(&mut app, Action::Select, &mut c);
    assert!(!app.input.open && app.input.text.is_empty());
    drain_until_done(&mut app);
    assert_eq!(
        app.last_done.as_ref().map(|(_, f)| f.code),
        Some(rf_tui::gates::EXIT_NOT_CONFIRMED)
    );
    assert!(app.log.iter().any(|l| l.text == "write 999" && !l.err));
}

#[test]
fn esc_cancels_input_and_sim_uses_one_session() {
    let mut app = App::new(true, no_net());
    let dir = scratch("esc");
    app.data_dir = Some(dir.clone());
    let img = dir.join("fw.bin");
    std::fs::write(&img, dm32_sim::synthetic_app("deadbee1", 0x8000, 8)).unwrap();
    let w = write_args(&img);
    let s = app.session.clone().expect("sim mode has one session");
    let before = s.handle().program_flash();
    app.start_op(Step::Install, FlashCmd::Write(w)).unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !app.input.open {
        app.drain_events();
        assert!(std::time::Instant::now() < until, "{:?}", app.log);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    update(&mut app, Action::Back, &mut |_| unreachable!());
    drain_until_done(&mut app);
    assert_eq!(app.last_done.as_ref().map(|(_, f)| f.code), Some(0));
    assert!(s.handle().program_flash() == before, "nothing written");
    assert!(App::new(false, no_net()).session.is_none());
}

fn via(git: &str, link: Link) -> Firmware {
    match fw(git) {
        Firmware::OpenFw { version, info, .. } => Firmware::OpenFw {
            version,
            info,
            via: link,
        },
        other => other,
    }
}

#[test]
fn identify_after_an_operation_waits_for_the_debug_link() {
    // the radio restarting: nothing, then the CPS shim (read-only), then its debug link
    let mut answers = vec![
        Err("no answer".to_string()),
        Ok(via("144fc773", Link::CpsShim)),
        Ok(via("144fc773", Link::DebugLink)),
        Ok(via("144fc773", Link::CpsShim)),
    ]
    .into_iter();
    let mut asked = 0;
    let got = identify_settled(
        || {
            asked += 1;
            answers.next().unwrap()
        },
        8,
        std::time::Duration::ZERO,
    );
    assert_eq!(asked, 3);
    assert!(matches!(
        got,
        Ok(Firmware::OpenFw {
            via: Link::DebugLink,
            ..
        })
    ));
}

#[test]
fn identify_after_an_operation_gives_the_last_answer_when_it_never_settles() {
    let mut asked = 0;
    let got = identify_settled(
        || {
            asked += 1;
            Ok(via("144fc773", Link::CpsShim))
        },
        4,
        std::time::Duration::ZERO,
    );
    assert_eq!(asked, 4);
    assert!(matches!(
        got,
        Ok(Firmware::OpenFw {
            via: Link::CpsShim,
            ..
        })
    ));
    let mut asked = 0;
    let stock = identify_settled(
        || {
            asked += 1;
            Ok(Firmware::Stock {
                model: "DM-32UV".into(),
            })
        },
        4,
        std::time::Duration::ZERO,
    );
    assert_eq!(asked, 1);
    assert!(matches!(stock, Ok(Firmware::Stock { .. })));
    let never = identify_settled(
        || Err("no answer".to_string()),
        2,
        std::time::Duration::ZERO,
    );
    assert_eq!(never.unwrap_err(), "no answer");
}

#[test]
fn status_bar_shows_family() {
    let mut upstream = |_: &str| {
        let mut t = dm32_proto::guard::ReadOnlyGuard::new(dm32_sim::SimRadio::new(
            dm32_sim::SimConfig::upstream(),
        ));
        dm32_proto::identify::identify(&mut t, &dm32_proto::identify::Timing::default())
            .map_err(|e| e.to_string())
    };
    let mut app = App::new(true, no_net());
    update(&mut app, Action::Select, &mut upstream);
    assert!(matches!(app.screen, Screen::Identity), "{:?}", app.screen);
    let lines = text(&app);
    let status = &lines[29];
    let date = rf_tui::compat::embedded_list().updated[..10].to_string();
    for s in ["fw dd35ee19", "upstream", &format!("known-good {date}")] {
        assert!(status.contains(s), "missing {s}: {status}");
    }
    let all = lines.join("\n");
    assert!(all.contains("family:   upstream RadioFoundry"), "{all}");
    assert!(all.contains("areas:  read & write"), "{all}");
    assert!(
        all.contains(&format!("upstream dd35ee19, known-good (list {date})")),
        "{all}"
    );
    // not on the list: the Radio tab and the status bar (in its short form) say the codeplug is writable after a
    // round-trip check
    let mut app = App::new(true, no_net());
    app.known_good.epochs.clear();
    update(&mut app, Action::Select, &mut upstream);
    let lines = text(&app);
    let all = lines.join("\n");
    assert!(
        all.contains("upstream dd35ee19, not on the known-good list"),
        "{all}"
    );
    assert!(
        all.contains("areas:  read-only (codeplug writable after a round-trip check)"),
        "{all}"
    );
    assert!(lines[29].contains("read-only, round-trip"), "{}", lines[29]);

    let mut app = App::new(true, no_net());
    update(&mut app, Action::Select, &mut sim::connect);
    let lines = text(&app);
    assert!(lines[29].contains("fork"), "{}", lines[29]);
    assert!(
        lines.join("\n").contains("family:   DM32-nxdn-p25 fork"),
        "{}",
        lines.join("\n")
    );
}

fn text_at(app: &App, w: u16, h: u16) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| ui::render(app, f)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

#[test]
fn status_bar_fits_80_columns_with_family() {
    let upstream = || {
        let mut t = dm32_proto::guard::ReadOnlyGuard::new(dm32_sim::SimRadio::new(
            dm32_sim::SimConfig::upstream(),
        ));
        dm32_proto::identify::identify(&mut t, &dm32_proto::identify::Timing::default()).unwrap()
    };
    let long = format!("/dev/cu.usbserial-{}", "x".repeat(60));
    for path in [
        "/dev/cu.wchusbserial14230",
        "/dev/cu.usbserial-1420",
        long.as_str(),
    ] {
        let mut app = app_with(vec![port(path, true)]);
        let up = upstream();
        update(&mut app, Action::Select, &mut |_| Ok(up.clone()));
        let status = text_at(&app, 80, 24)[23].clone();
        let date = &rf_tui::compat::embedded_list().updated[..10];
        assert!(
            status
                .trim_end()
                .ends_with(&format!("fw dd35ee19 full · upstream · known-good {date}")),
            "{path}: {status}"
        );
        assert!(status.contains(" port …"), "{path}: {status}");
        // the wider bar shows the path whole
        let wide = text_at(&app, 160, 24)[23].clone();
        assert!(wide.contains(&format!("port {path} ·")), "{wide}");
    }
    // the longest family field, and read-only
    let mut app = app_with(vec![port("/dev/cu.wchusbserial14230", true)]);
    let unknown = match fw("144fc773") {
        Firmware::OpenFw {
            mut version,
            info,
            via,
        } => {
            version.features = vec!["FM".into()];
            Firmware::OpenFw { version, info, via }
        }
        other => other,
    };
    update(&mut app, Action::Select, &mut |_| Ok(unknown.clone()));
    let status = text_at(&app, 80, 24)[23].clone();
    assert!(
        status.trim_end().ends_with("· unknown family · read-only"),
        "{status}"
    );
    assert!(
        status.contains(" port …") && status.contains("14230 · debug link"),
        "{status}"
    );
}

/// An upstream build not on the list: the bar says the codeplug is read-only and writable after a round-trip check,
/// in its short form, and the firmware, family and access fields all fit 80 columns.
#[test]
fn status_bar_fits_80_columns_unlisted_upstream() {
    let up = {
        let mut t = dm32_proto::guard::ReadOnlyGuard::new(dm32_sim::SimRadio::new(
            dm32_sim::SimConfig::upstream(),
        ));
        dm32_proto::identify::identify(&mut t, &dm32_proto::identify::Timing::default()).unwrap()
    };
    let long = format!("/dev/cu.usbserial-{}", "x".repeat(60));
    for path in ["/dev/cu.wchusbserial14230", long.as_str()] {
        let mut app = app_with(vec![port(path, true)]);
        app.known_good.epochs.clear();
        update(&mut app, Action::Select, &mut |_| Ok(up.clone()));
        let status = text_at(&app, 80, 24)[23].clone();
        assert!(
            status
                .trim_end()
                .ends_with("fw dd35ee19 full · upstream · read-only, round-trip"),
            "{path}: {status}"
        );
        assert!(status.contains(" port …"), "{path}: {status}");
        assert!(
            ui::status_text_fit(&app, 80).chars().count() <= 80,
            "{}",
            ui::status_text_fit(&app, 80)
        );
        // the Radio tab keeps the long form
        let all = text(&app).join("\n");
        assert!(
            all.contains("areas:  read-only (codeplug writable after a round-trip check)"),
            "{all}"
        );
    }
}

/// The background refresh brings a newer list in without blocking, and About then says `downloaded`.
#[test]
fn known_good_refresh_updates_the_list_in_the_background() {
    use rf_tui::known_good_fetch::Fetch;
    use std::time::Duration;
    struct Served(String);
    impl Fetch for Served {
        fn get(
            &self,
            _: &str,
            _: Duration,
        ) -> Result<Vec<u8>, rf_tui::known_good_fetch::FetchError> {
            Ok(self.0.clone().into_bytes())
        }
    }
    // newer than the embedded list, and not in the future (a list dated more than a day ahead is ignored)
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let updated = known_good::utc_stamp(secs);
    let body = format!(
        "format = 1\nupdated = \"{updated}\"\nupstream_head = \"cafef00dcafef00dcafef00dcafef00dcafef00d\"\n"
    );
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(false, no_net());
    assert!(rf_tui::known_good_fetch::is_embedded(&app.known_good));
    app.start_known_good_refresh(dir.path().to_path_buf(), Box::new(Served(body)));
    let t0 = std::time::Instant::now();
    while app.known_good.updated != updated {
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "the list never arrived"
        );
        app.drain_events();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!rf_tui::known_good_fetch::is_embedded(&app.known_good));
    assert!(dir.path().join("known-good.toml").exists());
}

/// About shows how many builds the list holds; a background refresh that fails says so in the status line (once),
/// rather than nowhere.
#[test]
fn about_counts_builds_and_a_failed_refresh_is_noted() {
    use rf_tui::known_good_fetch::Fetch;
    use std::time::Duration;
    struct Down;
    impl Fetch for Down {
        fn get(
            &self,
            _: &str,
            _: Duration,
        ) -> Result<Vec<u8>, rf_tui::known_good_fetch::FetchError> {
            Err("no route to host".into())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(false, no_net());
    app.tab = Tab::About;
    let builds = rf_tui::known_good_fetch::summary(&app.known_good)
        .rsplit(", ")
        .next()
        .unwrap()
        .to_string();
    let all = text(&app).join("\n");
    assert!(all.contains(&builds), "missing {builds}: {all}");
    app.start_known_good_refresh(dir.path().to_path_buf(), Box::new(Down));
    let t0 = std::time::Instant::now();
    while app.message.is_none() {
        assert!(t0.elapsed() < Duration::from_secs(10), "no note came");
        app.drain_events();
        std::thread::sleep(Duration::from_millis(10));
    }
    let msg = app.message.clone().unwrap();
    assert!(
        msg.contains("known-good list not refreshed (no route to host)"),
        "{msg}"
    );
}
