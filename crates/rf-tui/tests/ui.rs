use dm32_proto::cps::RadioInfo;
use dm32_proto::identify::{Firmware, Link};
use dm32_proto::ports::PortInfo;
use dm32_proto::version::VersionInfo;
use rf_tui::app::{Action, App, Screen, action_for, update};
use rf_tui::{sim, ui};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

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
    let mut a = App::new(false);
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
    assert!(status.contains("RW"), "{status}");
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
    assert!(lines[29].contains("RO"), "{}", lines[29]);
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
    let app = App::new(true);
    assert!(text(&app)[29].contains("SIM"));
    assert_eq!(app.ports.len(), 1);
    assert_eq!(app.ports[0].path, "sim:dm32-144fc773");
}

#[test]
fn identifying_screen_and_no_port_status() {
    let mut app = App::new(false);
    app.screen = Screen::Identifying;
    let lines = text(&app);
    assert!(lines.join("\n").contains("Identifying…"));
    assert!(lines.join("\n").contains("q: quit"));
    assert!(lines[29].contains("no port"));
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
    let mut s = App::new(true);
    update(&mut s, Action::Refresh, &mut c);
    assert_eq!(s.ports[0].path, "sim:dm32-144fc773");
}

#[test]
fn quit_sets_flag() {
    let mut app = App::new(true);
    update(&mut app, Action::Quit, &mut |_| unreachable!());
    assert!(app.quit);
}

#[test]
fn sim_end_to_end_through_update() {
    let mut app = App::new(true);
    update(&mut app, Action::Select, &mut sim::connect);
    assert!(matches!(app.screen, Screen::Identity), "{:?}", app.screen);
    let lines = text(&app);
    let all = lines.join("\n");
    for s in ["DM-32UV", "144fc773", "dm32-048", "read & write"] {
        assert!(all.contains(s), "missing {s}: {all}");
    }
    assert!(
        lines[29].contains("RW") && lines[29].contains("SIM"),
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
    assert!(lines[29].contains("RO"), "{}", lines[29]);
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
