//! The Flasher tab (stage 7b Task 5), driven by key actions against the TUI's simulated radio (one `SimSession` per
//! app), rendered on a `TestBackend`. Every operation uses a scratch data dir; nothing touches a real port or the
//! network. Every wait on the worker has a deadline. Releases (Task 6) come from a fake `ReleaseSource` injected into
//! the app.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dm32_flash::ops::After;
use dm32_proto::identify::Firmware;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rf_tui::app::{
    Action, App, LogLine, Modal, PickTarget, Screen, Tab, action_for_app, on_key, update,
};
use rf_tui::flash_cmd::{BackupArgs, FlashCmd, SIM_DIR};
use rf_tui::gates::flash::{EXIT_NOT_CONFIRMED_AFTER, Flashed, PlanShown};
use rf_tui::releases::{Asset, Release, ReleaseSource, git_of_tag};
use rf_tui::tui::file_picker::FilePicker;
use rf_tui::tui::flasher::{
    ALREADY_HELD, Field, Focus, LOG_CAP, NO_PORT, RUN_RECOVER, Source, Step, result_for,
};
use rf_tui::tui::op::{EXIT_PANICKED, IDENTIFY_THREAD, NET_THREAD, WORKER_THREAD, is_quiet_worker};
use rf_tui::tui::picker::{DOWNLOADING, WORKER_GONE};
use rf_tui::{sim, ui};

const WAIT: Duration = Duration::from_secs(120);
/// The sim radio's chip UID (`SimConfig::firmware_dm32`), as `chip UID` prints it: synthetic.
const SIM_UID: &str = "11111111-22222222-33333333";
/// A second radio's (synthetic), set on the same sim with `configure`.
const OTHER_UID: [u32; 3] = [0xAAAA_0000, 0xBBBB_0000, 0xCCCC_9F2E];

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

fn screen(app: &App) -> Vec<String> {
    screen_w(app, 140)
}

/// The screen `width` columns wide (wide enough that a long command line is one row).
fn screen_w(app: &App, width: u16) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(width, 40)).unwrap();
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

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dm32-flasher-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn no_connect(_: &str) -> Result<Firmware, String> {
    unreachable!("no identify from the Flasher tab's keys")
}

fn act(app: &mut App, a: Action) {
    update(app, a, &mut no_connect);
}

/// A sim app with a scratch data dir and the sim port picked on the Radio tab, on the Flasher tab.
fn sim_app(name: &str) -> (App, PathBuf) {
    sim_app_with(name, no_net())
}

/// [`sim_app`] with its releases from `releases`.
fn sim_app_with(name: &str, releases: Box<dyn ReleaseSource + Send + Sync>) -> (App, PathBuf) {
    let dir = scratch(name);
    let mut app = App::new(true, releases);
    app.data_dir = Some(dir.clone());
    update(&mut app, Action::Select, &mut sim::connect);
    assert_eq!(app.port.as_deref(), Some(sim::SIM_PORT));
    app.tab = Tab::Flasher;
    (app, dir)
}

/// The `$ …` command line the form shows, read from a wide screen.
fn shown_command(app: &App) -> String {
    screen_w(app, 400)
        .iter()
        .find_map(|l| {
            l.find("$ rf-tui flash")
                .map(|i| l[i..].trim_end_matches([' ', '│']).to_string())
        })
        .expect("the form shows its command line")
}

/// Select `step` in the list and move into its form.
fn open_step(app: &mut App, step: Step) {
    if app.flasher.focus == Focus::Form {
        act(app, Action::Back);
    }
    for _ in 0..Step::ALL.len() {
        act(app, Action::Up);
    }
    while app.flasher.step != step {
        act(app, Action::Down);
    }
    act(app, Action::Select);
    assert_eq!(app.flasher.focus, Focus::Form);
}

/// Move the form's selection onto `field` with the arrow keys.
fn go_to(app: &mut App, field: Field) {
    for _ in 0..10 {
        act(app, Action::Up);
    }
    for _ in 0..10 {
        if app.flasher.current_field() == Some(field) {
            return;
        }
        act(app, Action::Down);
    }
    panic!("no {field:?} on {:?}", app.flasher.step);
}

fn key(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    assert_eq!(on_key(app, KeyEvent::new(code, mods), false), None);
}

/// The text a path field holds.
fn field_text(app: &App, step: Step, field: Field) -> String {
    let f = &app.flasher.forms;
    match (step, field) {
        (Step::Install, Field::Image) => &f.install.image,
        (Step::Install, Field::Manifest) => &f.install.manifest,
        (Step::Recover, Field::File) => &f.recover.file,
        (Step::Recover, Field::Manifest) => &f.recover.manifest,
        (Step::Verify, Field::Image) => &f.verify.image,
        (Step::Verify, Field::Manifest) => &f.verify.manifest,
        _ => panic!("{field:?} is no path field of {step:?}"),
    }
    .clone()
}

/// The open modal's file picker, opened for `step`'s `field` (fails when there is none).
fn picker(app: &App, step: Step, field: Field) -> &FilePicker {
    match &app.modal {
        Some(Modal::File { picker, target }) => {
            assert_eq!(*target, PickTarget::Flasher(step, field));
            picker
        }
        _ => panic!("no file picker: {:?}", app.message),
    }
}

/// Enter on `field` of the current step: the picker opens.
fn open_picker(app: &mut App, field: Field) {
    go_to(app, field);
    act(app, Action::Select);
    picker(app, app.flasher.step, field);
}

/// Type `text` into a path field: Enter opens the picker, the old text is backspaced away, `text` is typed (an
/// absolute path: the picker's path mode), Enter chooses it.
fn type_path(app: &mut App, field: Field, text: &str) {
    let step = app.flasher.step;
    open_picker(app, field);
    for _ in 0..field_text(app, step, field).chars().count() {
        key(app, KeyCode::Backspace, KeyModifiers::NONE);
    }
    for c in text.chars() {
        key(app, KeyCode::Char(c), KeyModifiers::NONE);
    }
    key(app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.modal.is_none(), "{:?}", app.message);
}

fn run(app: &mut App) {
    go_to(app, Field::Run);
    act(app, Action::Select);
}

/// Drain until the operation's question opens the input line (or it ends).
fn wait_for_input(app: &mut App) {
    let until = Instant::now() + WAIT;
    while !app.input.open && app.op.is_some() {
        app.drain_events();
        assert!(Instant::now() < until, "no question: {:?}", app.log);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Drain until the operation chain and the identify after it are done.
fn wait_done(app: &mut App) {
    let until = Instant::now() + WAIT;
    while app.busy() {
        app.drain_events();
        assert!(Instant::now() < until, "no Done: {:?}", app.log);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The word the last `Type `X` (…)` prompt asks for.
fn asked_word(app: &App) -> String {
    let l = app
        .log
        .iter()
        .rev()
        .find(|l| l.text.contains("Type `"))
        .expect("a typed-word prompt");
    let rest = &l.text[l.text.find("Type `").unwrap() + 6..];
    rest[..rest.find('`').unwrap()].to_string()
}

fn answer(app: &mut App, text: &str) {
    for c in text.chars() {
        act(app, Action::Char(c));
    }
    act(app, Action::Select);
}

/// Answer every question with the word it asks for, until the chain ends.
fn answer_all(app: &mut App) {
    loop {
        wait_for_input(app);
        if !app.input.open {
            break;
        }
        let w = asked_word(app);
        answer(app, &w);
    }
    wait_done(app);
}

fn test_image(dir: &Path, git: &str, seed: u32) -> PathBuf {
    let img = dir.join(format!("{git}.bin"));
    std::fs::write(&img, dm32_sim::synthetic_app(git, 0x8000, seed)).unwrap();
    img
}

fn git_of(app: &App) -> Option<String> {
    match &app.firmware {
        Some(Firmware::OpenFw { version, .. }) => Some(version.git.clone()),
        _ => None,
    }
}

fn result_text(app: &App) -> String {
    app.flasher
        .result
        .as_ref()
        .map(|r| r.text.clone())
        .unwrap_or_default()
}

fn install(app: &mut App, img: &Path) {
    open_step(app, Step::Install);
    type_path(app, Field::Image, &img.display().to_string());
    run(app);
    assert!(app.op.is_some(), "{:?}", app.message);
}

#[test]
fn no_port_runs_nothing() {
    let mut app = App::new(true, no_net());
    app.data_dir = Some(scratch("noport"));
    app.tab = Tab::Flasher;
    for step in [
        Step::Backup,
        Step::Install,
        Step::Restore,
        Step::Recover,
        Step::Verify,
    ] {
        open_step(&mut app, step);
        let all = screen(&app).join("\n");
        assert!(all.contains(NO_PORT), "{step:?}: {all}");
        run(&mut app);
        assert!(app.op.is_none(), "{step:?} started an operation");
        assert_eq!(app.message.as_deref(), Some(NO_PORT), "{step:?}");
        assert!(app.log.is_empty(), "{step:?}: {:?}", app.log);
    }
}

#[test]
fn backup_step_runs_and_lists_bundle() {
    let (mut app, dir) = sim_app("backup");
    open_step(&mut app, Step::Backup);
    run(&mut app);
    wait_done(&mut app);
    let (step, f) = app.last_done.take().expect("done");
    assert_eq!((step, f.code), (Step::Backup, 0), "{:?}", app.log);
    let bundle = f.bundle.expect("a bundle");
    assert!(
        bundle.starts_with(
            dir.join(SIM_DIR)
                .join("radios")
                .join(SIM_UID)
                .join("backups")
        ),
        "{bundle:?}"
    );
    assert!(
        result_text(&app).starts_with("backup saved:"),
        "{}",
        result_text(&app)
    );
    // the status bar was read again after the operation
    assert_eq!(git_of(&app).as_deref(), Some("144fc773"));
    assert_eq!(app.screen, Screen::Identity);

    open_step(&mut app, Step::Backups);
    assert_eq!(app.flasher.backups.len(), 1);
    let row = &app.flasher.backups[0];
    assert_eq!(row.path, bundle);
    assert_eq!(row.git, "144fc773");
    assert!(!row.recovery);
    let all = screen(&app).join("\n");
    let name = bundle.file_name().unwrap().to_string_lossy().into_owned();
    let line = all
        .lines()
        .find(|l| l.contains(&name))
        .unwrap_or_else(|| panic!("{name} not listed: {all}"));
    assert!(line.contains("144fc773"), "{line}");
    assert!(line.contains(&row.created[..10]), "{line}");
    assert!(line.contains(row.calibration), "{line}");
}

#[test]
fn install_custom_file_typed_word_writes() {
    let (mut app, dir) = sim_app("install");
    let s = app.session.clone().unwrap();
    let before = s.handle().program_flash();
    let img = test_image(&dir, "deadbee1", 7);
    install(&mut app, &img);
    // `flash check` first, its lines in the log, then the write
    wait_for_input(&mut app);
    let texts: Vec<&str> = app.log.iter().map(|l| l.text.as_str()).collect();
    let check = texts
        .iter()
        .position(|t| t.starts_with("$ rf-tui flash check"))
        .expect("check ran");
    let write = texts
        .iter()
        .position(|t| t.starts_with("$ rf-tui flash write"))
        .expect("write ran");
    assert!(check < write);
    assert!(
        texts[check..write]
            .iter()
            .any(|t| t.starts_with("git: deadbee1")),
        "{texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("--backup")),
        "a new backup by default"
    );
    // the plan is in the log before the typed word
    assert!(asked_word(&app).starts_with("write "), "{texts:?}");
    let w = asked_word(&app);
    answer(&mut app, &w);
    wait_done(&mut app);
    let (_, f) = app.last_done.take().unwrap();
    assert!(f.report.is_some(), "{:?}", app.log);
    assert!(
        f.code == 0 || f.code == EXIT_NOT_CONFIRMED_AFTER,
        "{}",
        f.code
    );
    assert!(s.handle().program_flash() != before, "written");
    assert!(
        result_text(&app).starts_with("written"),
        "{}",
        result_text(&app)
    );
    // the status bar now names what the radio runs
    assert_eq!(git_of(&app).as_deref(), Some("deadbee1"));
    assert!(
        screen(&app)[39].contains("fw deadbee1"),
        "{}",
        screen(&app)[39]
    );
}

#[test]
fn install_check_refusal_stops_the_step() {
    let (mut app, dir) = sim_app("refuse");
    let img = dir.join("empty.bin");
    std::fs::write(&img, b"").unwrap();
    install(&mut app, &img);
    wait_done(&mut app);
    assert!(
        !app.log
            .iter()
            .any(|l| l.text.starts_with("$ rf-tui flash write")),
        "{:?}",
        app.log
    );
    let r = app.flasher.result.clone().unwrap();
    assert!(r.text.starts_with("flash check refused it"), "{}", r.text);
    assert!(!r.errors.is_empty());
}

#[test]
fn install_esc_writes_nothing() {
    let (mut app, dir) = sim_app("esc");
    let s = app.session.clone().unwrap();
    let before = s.handle().program_flash();
    let img = test_image(&dir, "deadbee1", 8);
    install(&mut app, &img);
    wait_for_input(&mut app);
    assert!(app.input.open);
    act(&mut app, Action::Back);
    wait_done(&mut app);
    let (_, f) = app.last_done.take().unwrap();
    assert_eq!(f.code, 0);
    assert!(f.report.is_none());
    assert!(s.handle().program_flash() == before, "nothing written");
    assert_eq!(result_text(&app), "not confirmed: nothing written");
    assert_eq!(git_of(&app).as_deref(), Some("144fc773"));
}

/// A Backup step run on the sim: its bundle.
fn backup_now(app: &mut App) -> PathBuf {
    open_step(app, Step::Backup);
    run(app);
    wait_done(app);
    let (step, f) = app.last_done.take().expect("done");
    assert_eq!((step, f.code), (Step::Backup, 0), "{:?}", app.log);
    f.bundle.expect("a bundle")
}

/// Spec §8.1: the Backups list shows every radio's folder and `unsorted`, each row labelled `...<last 4 hex>` of its
/// radio's chip UID, or `unsorted`.
#[test]
fn backups_list_shows_all_radios() {
    let (mut app, dir) = sim_app("radios");
    let sim = dir.join(SIM_DIR);
    let a = backup_now(&mut app);
    assert_eq!(
        a.parent().unwrap(),
        sim.join("radios").join(SIM_UID).join("backups")
    );
    app.session
        .as_ref()
        .unwrap()
        .handle()
        .configure(|c| c.uid = OTHER_UID);
    let b = backup_now(&mut app);
    assert_eq!(
        b.parent().unwrap(),
        sim.join("radios/AAAA0000-BBBB0000-CCCC9F2E/backups")
    );
    open_step(&mut app, Step::Backup);
    go_to(&mut app, Field::ViaRom);
    act(&mut app, Action::Select);
    assert!(app.flasher.forms.backup.via_rom);
    let c = backup_now(&mut app);
    assert_eq!(c.parent().unwrap(), sim.join("unsorted/backups"));

    open_step(&mut app, Step::Backups);
    let rows = &app.flasher.backups;
    assert_eq!(rows.len(), 3, "{rows:?}");
    let label = |p: &Path| {
        rows.iter()
            .find(|r| r.path == p)
            .unwrap_or_else(|| panic!("{} not listed: {rows:?}", p.display()))
            .radio
            .clone()
    };
    assert_eq!(label(&a), "...3333");
    assert_eq!(label(&b), "...9F2E");
    assert_eq!(label(&c), "unsorted");
    let all = screen(&app).join("\n");
    // bundles of two radios taken in the same second share a file name in their own folders (ruling R9): each
    // must be shown on a row of its own radio
    for (p, want) in [(&a, "...3333"), (&b, "...9F2E"), (&c, "unsorted")] {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            all.lines().any(|l| l.contains(&name) && l.contains(want)),
            "{name} not shown as {want}: {all}"
        );
    }
}

/// Using a backup still goes through the existing UID check: radio A's bundle, picked in the list while radio B is on
/// the cable, is refused, and nothing is written.
#[test]
fn other_radios_bundle_refused() {
    let (mut app, _dir) = sim_app("other-radio");
    let a = backup_now(&mut app);
    let s = app.session.clone().unwrap();
    s.handle().configure(|c| c.uid = OTHER_UID);
    let before = s.handle().program_flash();
    open_step(&mut app, Step::Backups);
    while app.flasher.backups[app.flasher.row].path != a {
        let row = app.flasher.row;
        act(&mut app, Action::Down);
        assert_ne!(row, app.flasher.row, "radio A's backup is listed");
    }
    act(&mut app, Action::Select);
    assert_eq!(app.flasher.step, Step::Restore);
    assert_eq!(app.flasher.forms.restore.bundle.as_ref(), Some(&a));
    act(&mut app, Action::Select); // Run is selected
    assert!(app.op.is_some(), "{:?}", app.message);
    answer_all(&mut app);
    let (step, f) = app.last_done.take().unwrap();
    assert_eq!(step, Step::Restore);
    assert_ne!(f.code, 0, "{:?}", app.log);
    assert!(f.report.is_none(), "{:?}", app.log);
    assert!(
        app.log
            .iter()
            .any(|l| l.text.contains("is of another radio")),
        "{:?}",
        app.log
    );
    assert!(s.handle().program_flash() == before, "nothing written");
}

#[test]
fn plan_only_with_an_existing_bundle_writes_nothing() {
    let (mut app, dir) = sim_app("plan");
    open_step(&mut app, Step::Backup);
    run(&mut app);
    wait_done(&mut app);
    let s = app.session.clone().unwrap();
    let before = s.handle().program_flash();
    open_step(&mut app, Step::Install);
    let img = test_image(&dir, "deadbee1", 9);
    type_path(&mut app, Field::Image, &img.display().to_string());
    assert!(
        !app.flasher
            .forms
            .fields(Step::Install)
            .contains(&Field::PlanOnly)
    );
    go_to(&mut app, Field::Backup);
    act(&mut app, Action::Select);
    assert!(app.flasher.forms.install.backup.is_some());
    // Run shows the write that asks `use NAME`; Plan only shows its own dry run
    go_to(&mut app, Field::Run);
    let run_cmd = shown_command(&app);
    assert!(!run_cmd.contains("--dry-run"), "{run_cmd}");
    assert!(
        screen(&app)
            .join("\n")
            .contains("the write asks `use NAME`")
    );
    go_to(&mut app, Field::PlanOnly);
    let plan_cmd = shown_command(&app);
    assert!(
        plan_cmd.contains("--use-backup") && plan_cmd.contains("--dry-run"),
        "{plan_cmd}"
    );
    act(&mut app, Action::Select);
    answer_all(&mut app);
    let write = app
        .log
        .iter()
        .find(|l| l.text.starts_with("$ rf-tui flash write"))
        .unwrap();
    assert_eq!(write.text, plan_cmd, "the command shown is the one run");
    assert!(write.text.contains("--use-backup") && write.text.contains("--dry-run"));
    // the gate stops a dry run right after the plan, before any typed word (`use NAME` included)
    assert!(
        app.log
            .iter()
            .any(|l| l.text.contains("dry run: nothing was written")),
        "{:?}",
        app.log
    );
    assert!(!app.log.iter().any(|l| l.text.contains("Type `")));
    let (_, f) = app.last_done.take().unwrap();
    assert_eq!(f.code, 0, "{:?}", app.log);
    assert!(f.report.is_none());
    assert!(s.handle().program_flash() == before);
    assert_eq!(result_text(&app), "plan only: nothing written");
}

#[test]
fn restore_from_backups_list() {
    let (mut app, dir) = sim_app("restore");
    open_step(&mut app, Step::Backup);
    run(&mut app);
    wait_done(&mut app);
    let first = app.last_done.take().unwrap().1.bundle.unwrap();
    let img = test_image(&dir, "deadbee1", 10);
    install(&mut app, &img);
    answer_all(&mut app);
    assert_eq!(git_of(&app).as_deref(), Some("deadbee1"));

    open_step(&mut app, Step::Backups);
    assert!(app.flasher.backups.len() >= 2, "{:?}", app.flasher.backups);
    while app.flasher.backups[app.flasher.row].path != first {
        let row = app.flasher.row;
        act(&mut app, Action::Down);
        assert_ne!(row, app.flasher.row, "the first backup is listed");
    }
    act(&mut app, Action::Select);
    assert_eq!(app.flasher.step, Step::Restore);
    assert_eq!(app.flasher.forms.restore.bundle.as_ref(), Some(&first));
    let all = screen(&app).join("\n");
    assert!(all.contains("$ rf-tui flash restore"), "{all}");
    act(&mut app, Action::Select); // Run is selected
    assert!(app.op.is_some(), "{:?}", app.message);
    answer_all(&mut app);
    let (step, f) = app.last_done.take().unwrap();
    assert_eq!(step, Step::Restore);
    assert!(f.report.is_some(), "{:?}", app.log);
    assert!(
        result_text(&app).starts_with("restored"),
        "{}",
        result_text(&app)
    );
    assert_eq!(git_of(&app).as_deref(), Some("144fc773"));
}

#[test]
fn verify_after_install_passes() {
    let (mut app, dir) = sim_app("verify");
    let img = test_image(&dir, "deadbee1", 11);
    install(&mut app, &img);
    answer_all(&mut app);
    assert!(app.last_done.as_ref().unwrap().1.report.is_some());
    open_step(&mut app, Step::Verify);
    assert_eq!(
        app.flasher.forms.verify.image,
        img.display().to_string(),
        "Verify defaults to the image just installed"
    );
    run(&mut app);
    wait_done(&mut app);
    let (step, f) = app.last_done.take().unwrap();
    assert_eq!((step, f.code), (Step::Verify, 0), "{:?}", app.log);
    assert!(
        result_text(&app).starts_with("verified"),
        "{}",
        result_text(&app)
    );

    // another image than the radio runs: not matched
    let other = test_image(&dir, "deadbee2", 12);
    type_path(&mut app, Field::Image, &other.display().to_string());
    run(&mut app);
    wait_done(&mut app);
    assert_eq!(
        app.last_done.as_ref().unwrap().1.code,
        EXIT_NOT_CONFIRMED_AFTER
    );
    assert_eq!(result_text(&app), "not matched or no codec");
}

#[test]
fn boot_rom_box_shown() {
    let (mut app, _dir) = sim_app("rom");
    open_step(&mut app, Step::Backup);
    go_to(&mut app, Field::ViaRom);
    act(&mut app, Action::Select);
    assert!(app.flasher.forms.backup.via_rom);
    run(&mut app);
    wait_done(&mut app);
    assert_eq!(app.last_done.as_ref().unwrap().1.code, 0, "{:?}", app.log);
    // the operation's real lines, as they arrived: replayed through a fresh app's log handling, one at a time, the
    // box shows each instruction (the sim never asks for the Enter, so it is the text that is detected)
    let lines: Vec<LogLine> = app.log.clone();
    assert!(lines.iter().any(|l| {
        l.text
            .contains("Switch the radio off now. Keep the cable in.")
    }));
    assert!(lines.iter().any(|l| l.text.contains("Switch it on.")));
    let mut seen_off = false;
    let mut seen_on = false;
    let mut replay = App::new(true, no_net());
    replay.tab = Tab::Flasher;
    for l in lines {
        replay.push_op_line(l.text, l.err);
        let all = screen(&replay).join("\n");
        if all.contains("Boot ROM") {
            seen_off |= all.contains("Switch the radio off now. Keep the cable in.");
            seen_on |= all.contains("Switch it on.");
        }
    }
    assert!(seen_off && seen_on, "the box showed both instructions");
    // and the backup it made is marked as taken during a recovery
    open_step(&mut app, Step::Backups);
    assert!(app.flasher.backups[0].recovery);
    assert!(screen(&app).join("\n").contains("recovery"));
}

#[test]
fn command_line_shown_matches_op() {
    let (mut app, _dir) = sim_app("cmdline");
    open_step(&mut app, Step::Backup);
    go_to(&mut app, Field::DataFlash);
    act(&mut app, Action::Select);
    let all = screen(&app);
    let shown = all
        .iter()
        .find_map(|l| {
            l.find("$ rf-tui flash")
                .map(|i| l[i..].trim_end_matches([' ', '│']).to_string())
        })
        .expect("the form shows its command line");
    assert!(shown.contains("--data-flash"), "{shown}");
    run(&mut app);
    assert_eq!(app.log[0].text, shown);
    wait_done(&mut app);
    // the CLI parses it back to the same command
    let words: Vec<&str> = shown.trim_start_matches("$ ").split(' ').collect();
    assert_eq!(words[..3], ["rf-tui", "flash", "backup"]);
}

#[test]
fn log_is_capped_at_5000() {
    let mut app = App::new(true, no_net());
    app.tab = Tab::Flasher;
    for i in 0..6000 {
        app.push_log(LogLine {
            text: format!("line {i}"),
            err: false,
        });
    }
    assert_eq!(app.log.len(), LOG_CAP);
    assert_eq!(app.log_dropped, 1000);
    assert_eq!(app.log[0].text, "line 1000");
    assert_eq!(app.log[LOG_CAP - 1].text, "line 5999");
    let all = screen(&app).join("\n");
    assert!(all.contains("line 5999") && !all.contains("earlier lines"));
    // PgUp all the way: the marker row first
    for _ in 0..1000 {
        act(&mut app, Action::PageUp);
    }
    let all = screen(&app).join("\n");
    assert!(all.contains("… 1000 earlier lines"), "{all}");
    assert!(all.contains("line 1000") && !all.contains("line 5999"));
    for _ in 0..1000 {
        act(&mut app, Action::PageDown);
    }
    assert_eq!(app.flasher.scroll, 0);
    assert!(screen(&app).join("\n").contains("line 5999"));
}

#[test]
fn progress_gauge_from_counts() {
    let mut app = App::new(true, no_net());
    app.tab = Tab::Flasher;
    app.push_op_line("write: sector 0x08010000 (3/5)".into(), true);
    assert_eq!(app.flasher.progress, Some((3, 5)));
    assert!(screen(&app).join("\n").contains("3/5"));
    app.push_op_line("unrelated (a/b) text".into(), false);
    assert_eq!(app.flasher.progress, Some((3, 5)));
}

#[test]
fn radio_esc_keeps_the_port_while_busy() {
    let (mut app, dir) = sim_app("radioesc");
    let fw_before = format!("{:?}", app.firmware);
    let img = test_image(&dir, "deadbee1", 13);
    install(&mut app, &img);
    // during the install's `flash check` (or its write): Esc on the Radio tab changes nothing
    // Flasher | Codeplug | DMR IDs | Radio
    act(&mut app, Action::NextTab);
    act(&mut app, Action::NextTab);
    act(&mut app, Action::NextTab);
    assert_eq!(app.tab, Tab::Radio);
    act(&mut app, Action::Back);
    assert_eq!(
        app.message.as_deref(),
        Some("an operation is running: wait for it to finish")
    );
    assert_eq!(app.port.as_deref(), Some(sim::SIM_PORT));
    assert_eq!(format!("{:?}", app.firmware), fw_before);
    assert_eq!(app.screen, Screen::Identity);
    answer_all(&mut app);
    let write = app
        .log
        .iter()
        .find(|l| l.text.starts_with("$ rf-tui flash write"))
        .expect("the chained write ran");
    assert!(
        write.text.contains(&format!("--port {}", sim::SIM_PORT)),
        "on the port shown: {}",
        write.text
    );
    assert_eq!(app.port.as_deref(), Some(sim::SIM_PORT));

    // while the identify after an operation runs: refused too
    let (_tx, rx) = std::sync::mpsc::channel();
    app.identifying = Some(rx);
    app.tab = Tab::Radio;
    act(&mut app, Action::Back);
    assert_eq!(app.message.as_deref(), Some(rf_tui::app::IDENTIFYING));
    assert_eq!(app.port.as_deref(), Some(sim::SIM_PORT));
    assert!(app.firmware.is_some());
}

#[test]
fn form_takes_no_keys_while_op_runs() {
    let (mut app, _dir) = sim_app("hidden");
    open_step(&mut app, Step::Install);
    go_to(&mut app, Field::Image);
    act(&mut app, Action::Select);
    assert!(app.modal.is_some());
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    let backup = FlashCmd::Backup(BackupArgs {
        port: sim::SIM_PORT.into(),
        any_cable: false,
        data_flash: false,
        via_rom: false,
        slow_cable: false,
        out: None,
    });
    app.start_op(Step::Backup, backup).unwrap();
    let (step, focus, field) = (app.flasher.step, app.flasher.focus, app.flasher.field);
    let forms = app.flasher.forms.clone();
    for a in [
        Action::Up,
        Action::Down,
        Action::Select,
        Action::Back,
        Action::Refresh,
    ] {
        act(&mut app, a);
        assert_eq!(
            (app.flasher.step, app.flasher.focus, app.flasher.field),
            (step, focus, field),
            "{a:?}"
        );
        assert_eq!(app.flasher.forms, forms, "{a:?}");
        assert!(app.modal.is_none(), "{a:?}");
    }
    // `q` is quit, refused with the message: it neither quits nor types
    let q = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
    let a = action_for_app(&app, q).unwrap();
    assert_eq!(a, Action::Quit);
    act(&mut app, a);
    assert!(!app.quit);
    assert_eq!(
        app.message.as_deref(),
        Some("an operation is running: wait for it to finish")
    );
    assert_eq!(app.flasher.forms, forms);
    // PgUp still scrolls the log
    for i in 0..30 {
        app.push_log(LogLine {
            text: format!("x {i}"),
            err: false,
        });
    }
    act(&mut app, Action::PageUp);
    assert!(app.flasher.scroll > 0);
    wait_done(&mut app);
}

// ---- releases (Task 6) ----

const KNOWN_TAG: &str = "v2026.11.29-144fc773";
const NEW_TAG: &str = "v2026.12.03-deadbee1";
const BAD_TAG: &str = "v2026.11.15-0badbeef";
const OLD_TAG: &str = "v2026.11.01-0badc0de";
const NEWER: &str = "newer than this rf-tui knows (144fc773): codeplug editing becomes read-only until rf-tui is \
                     updated";
const OLDER: &str = "older than this rf-tui knows (144fc773): codeplug editing becomes read-only until rf-tui is \
                     updated";

fn stem(tag: &str, variant: &str) -> String {
    let (date, git) = tag.trim_start_matches('v').split_once('-').unwrap();
    match variant {
        "full" => format!("rfoundry-dm32-{date}-{git}"),
        v => format!("rfoundry-dm32-{date}-{git}-{v}"),
    }
}

fn url(tag: &str, name: &str) -> String {
    format!("https://example.invalid/{tag}/{name}")
}

fn sha(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// The fork's releases as a fake source serves them: the list, and every asset's bytes by URL. `gate`: each `.bin`
/// fetch waits for one message on it (a download that is still running).
struct FakeReleases {
    family: dm32_proto::version::RadioFamily,
    /// `list` waits for one message on it (a list load that is still pending).
    list_gate: Option<Mutex<Receiver<()>>>,
    list: Result<Vec<Release>, String>,
    files: HashMap<String, Vec<u8>>,
    fetched: Arc<Mutex<Vec<String>>>,
    gate: Option<Mutex<Receiver<()>>>,
}

impl ReleaseSource for FakeReleases {
    fn family(&self) -> dm32_proto::version::RadioFamily {
        self.family
    }
    fn list(&self) -> Result<Vec<Release>, String> {
        if let Some(g) = &self.list_gate {
            g.lock()
                .unwrap()
                .recv_timeout(WAIT)
                .map_err(|e| format!("list gate: {e}"))?;
        }
        self.list.clone()
    }
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        self.fetched.lock().unwrap().push(url.to_string());
        if url.ends_with(".bin")
            && let Some(g) = &self.gate
        {
            g.lock()
                .unwrap()
                .recv_timeout(WAIT)
                .map_err(|e| format!("gate: {e}"))?;
        }
        self.files
            .get(url)
            .cloned()
            .ok_or_else(|| format!("HTTP 404 {url}"))
    }
}

/// A release of `variants` (in this asset order), each a sim-compatible image of the tag's git with its manifest; a
/// `SHA256SUMS` unless `sums` is false.
fn add_release(
    rels: &mut Vec<Release>,
    files: &mut HashMap<String, Vec<u8>>,
    tag: &str,
    published: &str,
    variants: &[&str],
    sums: bool,
) {
    let git = git_of_tag(tag).unwrap();
    let mut names = Vec::new();
    let mut sums_text = String::new();
    for (i, v) in variants.iter().enumerate() {
        let st = stem(tag, v);
        let img = dm32_sim::synthetic_app(&git, 0x8000, 40 + i as u32 + tag.len() as u32);
        let mut m = serde_json::to_value(dm32_flash::image::dev_build_manifest(&img)).unwrap();
        m["dev_build"] = serde_json::Value::Bool(false);
        m["git"] = git.clone().into();
        m["version"] = tag.into();
        m["image"]["file"] = format!("{st}.bin").into();
        m["variant"] = (*v).into();
        sums_text.push_str(&format!("{}  {st}.bin\n", sha(&img)));
        for (name, bytes) in [
            (format!("{st}.bin"), img),
            (format!("{st}.json"), serde_json::to_vec(&m).unwrap()),
        ] {
            files.insert(url(tag, &name), bytes);
            names.push(name);
        }
    }
    if sums {
        files.insert(url(tag, "SHA256SUMS"), sums_text.into_bytes());
        names.push("SHA256SUMS".into());
    }
    rels.push(Release {
        tag: tag.into(),
        published: published.into(),
        git: Some(git),
        assets: names
            .iter()
            .map(|n| Asset {
                name: n.clone(),
                url: url(tag, n),
                size: files[&url(tag, n)].len() as u64,
                unusable: None,
            })
            .collect(),
        unusable: None,
    });
}

/// Four releases, newest first: deadbee1 (lite listed before full; newer than known), 0badbeef (no SHA256SUMS),
/// 144fc773 (known, on the sim radio), 0badc0de (lite only; older).
fn fake_releases() -> FakeReleases {
    let (mut rels, mut files) = (Vec::new(), HashMap::new());
    add_release(
        &mut rels,
        &mut files,
        NEW_TAG,
        "2026-12-03T10:00:00Z",
        &["lite", "full"],
        true,
    );
    add_release(
        &mut rels,
        &mut files,
        BAD_TAG,
        "2026-11-15T10:00:00Z",
        &["full"],
        false,
    );
    add_release(
        &mut rels,
        &mut files,
        KNOWN_TAG,
        "2026-11-29T21:00:00Z",
        &["full"],
        true,
    );
    add_release(
        &mut rels,
        &mut files,
        OLD_TAG,
        "2026-11-01T10:00:00Z",
        &["lite"],
        true,
    );
    rels.sort_by(|a, b| b.published.cmp(&a.published));
    FakeReleases {
        family: dm32_proto::version::RadioFamily::Fork,
        list_gate: None,
        list: Ok(rels),
        files,
        fetched: Arc::new(Mutex::new(Vec::new())),
        gate: None,
    }
}

const UP_TAG: &str = "v26.11";
const UP_STEM: &str = "rfoundry-dm32-v26.11";
const UP_GIT: &str = "dd35ee19";

/// Upstream RadioFoundry's one DM-32 release `v26.11` (an image of git `dd35ee19`, its manifest, `SHA256SUMS`).
fn fake_upstream() -> FakeReleases {
    let img = dm32_sim::synthetic_app(UP_GIT, 0x8000, 9);
    let mut m = serde_json::to_value(dm32_flash::image::dev_build_manifest(&img)).unwrap();
    m["dev_build"] = serde_json::Value::Bool(false);
    m["git"] = UP_GIT.into();
    m["version"] = UP_TAG.into();
    m["image"]["file"] = format!("{UP_STEM}.bin").into();
    m["variant"] = "full".into();
    let mut files = HashMap::new();
    let mut assets = Vec::new();
    for (name, bytes) in [
        (format!("{UP_STEM}.bin"), img.clone()),
        (format!("{UP_STEM}.json"), serde_json::to_vec(&m).unwrap()),
        (
            "SHA256SUMS".to_string(),
            format!("{}  {UP_STEM}.bin\n", sha(&img)).into_bytes(),
        ),
    ] {
        files.insert(url(UP_TAG, &name), bytes.clone());
        assets.push(Asset {
            name: name.clone(),
            url: url(UP_TAG, &name),
            size: bytes.len() as u64,
            unusable: None,
        });
    }
    FakeReleases {
        family: dm32_proto::version::RadioFamily::Upstream,
        list_gate: None,
        list: Ok(vec![Release {
            tag: UP_TAG.into(),
            published: "2026-12-10T10:00:00Z".into(),
            git: Some(UP_GIT.into()),
            assets,
            unusable: None,
        }]),
        files,
        fetched: Arc::new(Mutex::new(Vec::new())),
        gate: None,
    }
}

/// [`sim_app_with`] with upstream's releases from `up`.
fn sim_app_two(name: &str, fork: FakeReleases, up: FakeReleases) -> (App, PathBuf) {
    let dir = scratch(name);
    let mut app = App::new(true, Box::new(fork)).with_upstream(Box::new(up));
    app.data_dir = Some(dir.clone());
    update(&mut app, Action::Select, &mut sim::connect);
    app.tab = Tab::Flasher;
    (app, dir)
}

/// Enter on `source` once; the list load it starts is waited for.
fn cycle_source(app: &mut App) {
    go_to(app, Field::Source);
    act(app, Action::Select);
    if app.flasher.picker.open {
        wait_net(app);
        act(app, Action::Back);
    }
}

/// Drain until the network work on its worker (list, variants, download) is done.
fn wait_net(app: &mut App) {
    let until = Instant::now() + WAIT;
    while app.fetching.is_some() {
        app.drain_events();
        assert!(
            Instant::now() < until,
            "network work never ended: {:?}",
            app.log
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Install, source `release`: the picker opens on the release list.
fn open_releases(app: &mut App) {
    open_step(app, Step::Install);
    // the fork's source: a radio that runs upstream is offered upstream's first
    loop {
        go_to(app, Field::Source);
        act(app, Action::Select);
        if app.flasher.forms.install.source == Source::ForkRelease {
            break;
        }
        if app.flasher.picker.open {
            wait_net(app);
            act(app, Action::Back);
        }
    }
    assert!(app.flasher.picker.open, "the picker opens");
    wait_net(app);
}

/// Move the release list onto `tag` and open its firmwares.
fn pick_release(app: &mut App, tag: &str) {
    let p = &app.flasher.picker;
    let i = p
        .releases
        .iter()
        .position(|r| r.tag == tag)
        .unwrap_or_else(|| panic!("{tag} listed"));
    while app.flasher.picker.row > i {
        act(app, Action::Up);
    }
    while app.flasher.picker.row < i {
        act(app, Action::Down);
    }
    act(app, Action::Select);
    wait_net(app);
    let v = app
        .flasher
        .picker
        .variants
        .as_ref()
        .expect("the release's firmwares");
    assert_eq!(v.release.tag, tag);
}

/// The stems of the open release's firmwares, in the order offered.
fn variant_stems(app: &App) -> Vec<String> {
    let v = app.flasher.picker.variants.as_ref().unwrap();
    v.rows.iter().map(|r| r.fw.stem.clone()).collect()
}

/// Download and check the open release's firmware `stem`.
fn pick_variant(app: &mut App, stem: &str) {
    let i = variant_stems(app)
        .iter()
        .position(|s| s == stem)
        .unwrap_or_else(|| panic!("{stem} offered"));
    while app.flasher.picker.variants.as_ref().unwrap().row > i {
        act(app, Action::Up);
    }
    while app.flasher.picker.variants.as_ref().unwrap().row < i {
        act(app, Action::Down);
    }
    act(app, Action::Select);
    wait_net(app);
}

fn set_preset(app: &mut App, preset: Option<&str>) {
    match &mut app.firmware {
        Some(Firmware::OpenFw { version, .. }) => version.preset = preset.map(String::from),
        other => panic!("no open firmware: {other:?}"),
    }
}

/// The screen row holding `needle`.
fn row_with<'a>(all: &'a [String], needle: &str) -> &'a str {
    all.iter()
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no row with {needle}: {}", all.join("\n")))
}

#[test]
fn release_list_shows_labels() {
    let fake = fake_releases();
    let fetched = fake.fetched.clone();
    let (mut app, _dir) = sim_app_with("rel-labels", Box::new(fake));
    open_releases(&mut app);
    let all = screen(&app);
    let known = row_with(&all, KNOWN_TAG);
    // the date it was published on in the screen's zone (local by default: 21:00 UTC is the next day east of UTC+3)
    let day = rf_tui::tui::local_time::date_of("2026-11-29T21:00:00Z");
    assert!(known.contains(&day), "{known}");
    assert!(known.contains("144fc773"), "{known}");
    assert!(known.contains("on the radio"), "{known}");
    assert!(known.contains("known to this rf-tui"), "{known}");
    let newer = row_with(&all, NEW_TAG);
    assert!(newer.contains("2026-12-03"), "{newer}");
    assert!(newer.contains("newer than this rf-tui knows"), "{newer}");
    assert!(!newer.contains("on the radio"), "{newer}");
    let older = row_with(&all, OLD_TAG);
    assert!(older.contains("older than this rf-tui knows"), "{older}");
    // newest first
    let at = |t: &str| all.iter().position(|l| l.contains(t)).unwrap();
    assert!(at(NEW_TAG) < at(KNOWN_TAG) && at(KNOWN_TAG) < at(OLD_TAG));
    // the list is one request; nothing is downloaded until a release is opened
    assert!(fetched.lock().unwrap().is_empty());
    assert!(app.message.is_none(), "{:?}", app.message);
}

#[test]
fn release_variant_prefers_preset() {
    let (mut app, _dir) = sim_app_with("rel-variant", Box::new(fake_releases()));
    open_releases(&mut app);
    // the sim radio reports no preset: `full` first, although the release lists `lite` first
    pick_release(&mut app, NEW_TAG);
    assert_eq!(
        variant_stems(&app),
        [stem(NEW_TAG, "full"), stem(NEW_TAG, "lite")]
    );
    let all = screen(&app);
    let at = |t: &str| all.iter().position(|l| l.contains(t)).unwrap();
    assert!(at("lite") > at(&format!("{}  ", stem(NEW_TAG, "full"))));
    act(&mut app, Action::Back);
    assert!(
        app.flasher.picker.variants.is_none(),
        "Esc: back to the list"
    );

    // a radio on the `lite` preset gets `lite` first
    set_preset(&mut app, Some("lite"));
    pick_release(&mut app, NEW_TAG);
    assert_eq!(
        variant_stems(&app),
        [stem(NEW_TAG, "lite"), stem(NEW_TAG, "full")]
    );
    act(&mut app, Action::Back);

    // a release with no build for the preset: listed, and said
    set_preset(&mut app, None);
    pick_release(&mut app, OLD_TAG);
    assert_eq!(variant_stems(&app), [stem(OLD_TAG, "lite")]);
    let all = screen(&app).join("\n");
    assert!(all.contains("no full build in this release"), "{all}");
}

#[test]
fn unusable_firmware_shown_not_selectable() {
    let fake = fake_releases();
    let fetched = fake.fetched.clone();
    let (mut app, _dir) = sim_app_with("rel-unusable", Box::new(fake));
    open_releases(&mut app);
    pick_release(&mut app, BAD_TAG);
    let all = screen(&app).join("\n");
    assert!(
        all.contains("unusable: the release has no SHA256SUMS"),
        "{all}"
    );
    act(&mut app, Action::Select);
    assert!(app.fetching.is_none(), "nothing downloaded");
    assert!(
        app.message
            .as_deref()
            .is_some_and(|m| m.contains("the release has no SHA256SUMS")),
        "{:?}",
        app.message
    );
    assert!(app.flasher.forms.install.image.is_empty());
    assert!(
        !fetched.lock().unwrap().iter().any(|u| u.ends_with(".bin")),
        "no .bin fetched"
    );
}

#[test]
fn release_install_form_shows_the_whole_command_line() {
    let (mut app, _dir) = sim_app_with("rel-cmdline", Box::new(fake_releases()));
    open_releases(&mut app);
    pick_release(&mut app, NEW_TAG);
    pick_variant(&mut app, &stem(NEW_TAG, "full"));
    assert!(!app.flasher.picker.open, "the form is back");
    // 80 columns (the app's minimum): the sim cache dir is shorter than the real one, so this wraps as the real path does at 120.
    // The right pane only (past the 14-column step list), borders and wrap breaks removed
    let right: String = screen_w(&app, 80)
        .iter()
        .flat_map(|l| l.chars().skip(14))
        .filter(|c| !c.is_whitespace() && *c != '\u{2502}')
        .collect();
    let bin = format!("{}.bin", stem(NEW_TAG, "full"));
    assert!(right.contains(&bin), "the .bin path is cut off: {right}");
}

#[test]
fn release_newer_label_before_run() {
    let (mut app, dir) = sim_app_with("rel-newer", Box::new(fake_releases()));
    open_releases(&mut app);
    pick_release(&mut app, NEW_TAG);
    pick_variant(&mut app, &stem(NEW_TAG, "full"));
    assert!(!app.flasher.picker.open, "the form is back");
    // the cached files, under the sim session's data dir
    let cached = dir.join(SIM_DIR).join("firmware").join(NEW_TAG);
    let i = &app.flasher.forms.install;
    assert_eq!(
        PathBuf::from(&i.image),
        cached.join(format!("{}.bin", stem(NEW_TAG, "full")))
    );
    assert_eq!(
        PathBuf::from(&i.manifest),
        cached.join(format!("{}.json", stem(NEW_TAG, "full")))
    );
    assert_eq!(app.flasher.current_field(), Some(Field::Run));
    let all = screen(&app);
    let label = all
        .iter()
        .position(|l| l.contains(NEWER))
        .unwrap_or_else(|| panic!("the label: {}", all.join("\n")));
    let run = all.iter().position(|l| l.contains("[ Run ]")).unwrap();
    assert!(label < run, "shown before Run");
    // the download's lines are in the log
    assert!(
        app.log.iter().any(|l| l.text.contains(".bin")),
        "{:?}",
        app.log
    );

    // older: the same sentence with "older"
    go_to(&mut app, Field::Release);
    act(&mut app, Action::Select);
    assert!(app.flasher.picker.open);
    pick_release(&mut app, OLD_TAG);
    pick_variant(&mut app, &stem(OLD_TAG, "lite"));
    let all = screen(&app).join("\n");
    assert!(all.contains(OLDER), "{all}");
    assert!(!all.contains(NEWER));

    // the known release: no label
    go_to(&mut app, Field::Release);
    act(&mut app, Action::Select);
    pick_release(&mut app, KNOWN_TAG);
    pick_variant(&mut app, &stem(KNOWN_TAG, "full"));
    let all = screen(&app).join("\n");
    assert!(!all.contains("codeplug editing becomes read-only"), "{all}");
}

/// The radio's VERSION made to name `f`'s repository (what `compat::radio_family` reads).
fn set_family(app: &mut App, f: &str) {
    match &mut app.firmware {
        Some(Firmware::OpenFw { version, .. }) => match f {
            "upstream" => {
                version.source = Some("local".into());
                version.repo = Some("RadioFoundry/RadioFoundry".into());
            }
            _ => {
                version.source = Some("fork".into());
                version.repo = Some("donttellmeimcute/DM32-nxdn-p25".into());
            }
        },
        other => panic!("no open firmware: {other:?}"),
    }
}

/// Ruling R23: the releases are the fork's. On a radio that runs upstream every release row says so beside its other
/// labels (the known release included), and the Install form warns before Run, naming the migration check; a warning
/// only. On a fork radio neither appears.
#[test]
fn release_for_other_family_warned() {
    const ROW: &str = "warning: for the DM32-nxdn-p25 fork, the radio runs upstream RadioFoundry";
    const FORM: &str = "warning: this firmware is for the DM32-nxdn-p25 fork, the radio runs upstream RadioFoundry";
    let (mut app, _dir) = sim_app_with("rel-family", Box::new(fake_releases()));
    set_family(&mut app, "upstream");
    open_releases(&mut app);
    let all = screen_w(&app, 400);
    for tag in [NEW_TAG, KNOWN_TAG, OLD_TAG] {
        assert!(
            row_with(&all, tag).contains(ROW),
            "{tag}: {}",
            all.join("\n")
        );
    }
    assert!(row_with(&all, KNOWN_TAG).contains("known to this rf-tui"));
    pick_release(&mut app, KNOWN_TAG);
    pick_variant(&mut app, &stem(KNOWN_TAG, "full"));
    assert!(!app.flasher.picker.open, "the form is back");
    let all = screen_w(&app, 400);
    let warned = all
        .iter()
        .position(|l| l.contains(FORM))
        .unwrap_or_else(|| panic!("the warning: {}", all.join("\n")));
    assert!(
        all[warned].contains(
            "the install reads it and runs the migration check before the loader is sent"
        ),
        "{}",
        all[warned]
    );
    let run = all.iter().position(|l| l.contains("[ Run ]")).unwrap();
    assert!(warned < run, "shown before Run");

    // a fork radio: no family warning anywhere
    set_family(&mut app, "fork");
    let all = screen_w(&app, 400).join("\n");
    assert!(!all.contains("this firmware is for"), "{all}");
    go_to(&mut app, Field::Release);
    act(&mut app, Action::Select);
    assert!(app.flasher.picker.open);
    let all = screen_w(&app, 400).join("\n");
    assert!(!all.contains("warning: for"), "{all}");
}

#[test]
fn release_install_writes_after_typed_word() {
    let (mut app, _dir) = sim_app_with("rel-install", Box::new(fake_releases()));
    let s = app.session.clone().unwrap();
    let before = s.handle().program_flash();
    open_releases(&mut app);
    pick_release(&mut app, NEW_TAG);
    pick_variant(&mut app, &stem(NEW_TAG, "full"));
    let image = app.flasher.forms.install.image.clone();
    assert_eq!(app.flasher.current_field(), Some(Field::Run));
    act(&mut app, Action::Select);
    assert!(app.op.is_some(), "{:?}", app.message);
    wait_for_input(&mut app);
    let check = app
        .log
        .iter()
        .find(|l| l.text.starts_with("$ rf-tui flash check"))
        .expect("flash check ran first");
    assert!(
        check.text.contains(&image) && check.text.contains("--manifest"),
        "{}",
        check.text
    );
    assert!(asked_word(&app).starts_with("write "));
    assert!(
        s.handle().program_flash() == before,
        "nothing before the word"
    );
    let w = asked_word(&app);
    answer(&mut app, &w);
    wait_done(&mut app);
    let (_, f) = app.last_done.take().unwrap();
    assert!(f.report.is_some(), "{:?}", app.log);
    assert!(s.handle().program_flash() != before, "written");
    assert!(
        result_text(&app).starts_with("written"),
        "{}",
        result_text(&app)
    );
    assert_eq!(git_of(&app).as_deref(), Some("deadbee1"));
}

#[test]
fn offline_banner_shown() {
    // a first refresh keeps the list
    let (mut app, dir) = sim_app_with("rel-offline", Box::new(fake_releases()));
    open_releases(&mut app);
    drop(app);

    // GitHub refuses (rate limit): the cached list, with the banner
    let offline = FakeReleases {
        list: Err("HTTP 403".into()),
        ..fake_releases()
    };
    let mut app = App::new(true, Box::new(offline));
    app.data_dir = Some(dir.clone());
    update(&mut app, Action::Select, &mut sim::connect);
    app.tab = Tab::Flasher;
    open_releases(&mut app);
    let all = screen(&app).join("\n");
    assert!(all.contains("offline: cached list from "), "{all}");
    assert!(all.contains(NEW_TAG), "{all}");
    // `r` asks again (and is offline again)
    act(&mut app, Action::Refresh);
    wait_net(&mut app);
    assert!(
        screen(&app)
            .join("\n")
            .contains("offline: cached list from ")
    );

    // nothing cached yet
    let none = FakeReleases {
        list: Err("HTTP 403".into()),
        ..fake_releases()
    };
    let (mut app, _dir) = sim_app_with("rel-offline-none", Box::new(none));
    open_releases(&mut app);
    let all = screen(&app).join("\n");
    assert!(all.contains("no releases cached yet: HTTP 403"), "{all}");
}

#[test]
fn download_counts_as_busy() {
    let (tx, rx): (Sender<()>, Receiver<()>) = mpsc::channel();
    let fake = FakeReleases {
        gate: Some(Mutex::new(rx)),
        ..fake_releases()
    };
    let (mut app, _dir) = sim_app_with("rel-busy", Box::new(fake));
    open_releases(&mut app);
    pick_release(&mut app, NEW_TAG);
    act(&mut app, Action::Select); // the full build: its .bin fetch waits on the gate
    assert!(app.fetching.is_some());
    assert!(app.busy());
    // q: refused with the message
    let q = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
    let a = action_for_app(&app, q).unwrap();
    act(&mut app, a);
    assert!(!app.quit);
    assert_eq!(app.message.as_deref(), Some(DOWNLOADING));
    // no operation starts
    let backup = FlashCmd::Backup(BackupArgs {
        port: sim::SIM_PORT.into(),
        any_cable: false,
        data_flash: false,
        via_rom: false,
        slow_cable: false,
        out: None,
    });
    assert_eq!(
        app.start_op(Step::Backup, backup),
        Err(DOWNLOADING.to_string())
    );
    assert!(app.op.is_none());
    // Radio-tab Esc keeps the port
    app.tab = Tab::Radio;
    act(&mut app, Action::Back);
    assert_eq!(app.message.as_deref(), Some(DOWNLOADING));
    assert_eq!(app.port.as_deref(), Some(sim::SIM_PORT));
    // the download ends: the form is filled
    tx.send(()).unwrap();
    wait_net(&mut app);
    assert!(!app.busy());
    assert!(app.flasher.forms.install.image.ends_with(".bin"));
}

// --- fix wave (whole-branch review) ---

/// Installing the image the radio already holds: the gate plans 0 sectors, asks nothing, writes nothing, restarts the
/// radio and reads its answer. The result says so (not "written", not "not confirmed"), and Verify is filled with the
/// image and passes.
#[test]
fn install_the_image_already_held_writes_nothing() {
    let (mut app, dir) = sim_app("held");
    let s = app.session.clone().unwrap();
    let img = test_image(&dir, "deadbee1", 13);
    install(&mut app, &img);
    answer_all(&mut app);
    assert!(app.last_done.as_ref().unwrap().1.report.is_some());
    assert_eq!(git_of(&app).as_deref(), Some("deadbee1"));

    // the radio now holds `img`: install it again
    app.flasher.forms.verify.image.clear();
    app.flasher.forms.verify.manifest.clear();
    let before = s.handle().program_flash();
    install(&mut app, &img);
    let until = Instant::now() + WAIT;
    while app.busy() {
        app.drain_events();
        assert!(
            !app.input.open,
            "nothing is asked at 0 sectors: {:?}",
            app.log
        );
        assert!(Instant::now() < until, "no Done: {:?}", app.log);
        std::thread::sleep(Duration::from_millis(5));
    }
    let (step, f) = app.last_done.take().unwrap();
    assert_eq!(step, Step::Install);
    assert!(f.report.is_none(), "{:?}", app.log);
    assert!(f.after.is_some(), "{:?}", app.log);
    assert_eq!(f.plan.as_ref().map(|p| p.sectors), Some(0), "{:?}", app.log);
    assert!(
        app.log.iter().any(|l| l
            .text
            .contains("the radio already holds this image: nothing to write")),
        "{:?}",
        app.log
    );
    assert!(s.handle().program_flash() == before, "nothing written");
    let text = result_text(&app);
    if f.code == 0 {
        assert_eq!(text, ALREADY_HELD);
    } else {
        assert_eq!(f.code, EXIT_NOT_CONFIRMED_AFTER, "{:?}", app.log);
        assert!(text.starts_with(ALREADY_HELD), "{text}");
        assert!(text.ends_with("power-cycle it, then Verify"), "{text}");
    }
    assert!(!text.contains("written,"), "{text}");
    assert_eq!(
        app.flasher.forms.verify.image,
        img.display().to_string(),
        "Verify defaults to the image found on the radio"
    );

    open_step(&mut app, Step::Verify);
    run(&mut app);
    wait_done(&mut app);
    let (step, f) = app.last_done.take().unwrap();
    assert_eq!((step, f.code), (Step::Verify, 0), "{:?}", app.log);
}

fn not_dry_run() -> FlashCmd {
    FlashCmd::Backup(BackupArgs {
        port: sim::SIM_PORT.into(),
        any_cable: false,
        data_flash: false,
        via_rom: false,
        slow_cable: false,
        out: None,
    })
}

/// The 0-sector outcome whose answer after the restart was not a success keeps the power-cycle advice; a real write
/// with the same answer still says it was written.
#[test]
fn already_held_not_confirmed_after_keeps_the_advice() {
    let held = Flashed {
        code: EXIT_NOT_CONFIRMED_AFTER,
        plan: Some(PlanShown {
            hash: "h".into(),
            sectors: 0,
            accepted: Vec::new(),
        }),
        after: Some(After::Silent),
        ..Flashed::default()
    };
    for step in [Step::Install, Step::Restore, Step::Recover] {
        let r = result_for(step, &not_dry_run(), &held, Vec::new());
        assert_eq!(
            r.text,
            format!(
                "{ALREADY_HELD}; the radio's answer after the restart was not a success: power-cycle it, then \
                 Verify"
            ),
            "{step:?}"
        );
        assert!(!r.ok);
    }
    let ok = Flashed { code: 0, ..held };
    assert_eq!(
        result_for(Step::Install, &not_dry_run(), &ok, Vec::new()).text,
        ALREADY_HELD
    );
}

/// A panicked worker on a writing step says to run Recover; on a step that writes nothing it does not.
#[test]
fn panic_on_a_writing_step_advises_recover() {
    let f = Flashed::code(EXIT_PANICKED);
    for step in [Step::Install, Step::Restore, Step::Recover] {
        let r = result_for(step, &not_dry_run(), &f, Vec::new());
        assert!(!r.ok);
        assert_eq!(
            r.text,
            format!("the operation stopped on an internal error; {RUN_RECOVER}"),
            "{step:?}"
        );
    }
    for step in [Step::Backup, Step::Verify] {
        let r = result_for(step, &not_dry_run(), &f, Vec::new());
        assert!(!r.text.contains(RUN_RECOVER), "{step:?}: {}", r.text);
    }
}

/// A release source whose list panics (on the network worker).
struct PanicNet;

impl ReleaseSource for PanicNet {
    fn family(&self) -> dm32_proto::version::RadioFamily {
        dm32_proto::version::RadioFamily::Fork
    }
    fn list(&self) -> Result<Vec<Release>, String> {
        panic!("a release source bug")
    }
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        panic!("a release source bug: {url}")
    }
}

/// The network and identify workers are named, and their panics are the ones the TUI's hook silences.
#[test]
fn tui_workers_are_silenced() {
    for name in [WORKER_THREAD, NET_THREAD, IDENTIFY_THREAD] {
        assert!(is_quiet_worker(Some(name)), "{name}");
    }
    assert!(!is_quiet_worker(Some("main")));
    assert!(!is_quiet_worker(None));
}

/// A panic on the network worker still reaches the UI: a message and a log line; the app goes on.
#[test]
fn network_worker_panic_shows_a_message() {
    let (mut app, _dir) = sim_app_with("netpanic", Box::new(PanicNet));
    open_step(&mut app, Step::Install);
    go_to(&mut app, Field::Source);
    act(&mut app, Action::Select);
    wait_net(&mut app);
    assert_eq!(app.message.as_deref(), Some(WORKER_GONE));
    assert!(
        app.log.iter().any(|l| l.err && l.text == WORKER_GONE),
        "{:?}",
        app.log
    );
    assert!(app.fetching.is_none());
}

// ---- R3 Task 3: three sources, the typed acceptance ----

#[test]
fn source_cycles_three_ways_radio_family_first() {
    let (mut app, _dir) = sim_app_two("src-cycle", fake_releases(), fake_upstream());
    set_family(&mut app, "upstream");
    open_step(&mut app, Step::Install);
    let order = [
        Source::UpstreamRelease,
        Source::CustomFile,
        Source::ForkRelease,
        Source::UpstreamRelease,
    ];
    for want in order {
        cycle_source(&mut app);
        assert_eq!(app.flasher.forms.install.source, want);
    }
    assert!(
        Source::UpstreamRelease
            .label()
            .contains("upstream RadioFoundry's GitHub releases")
    );
    assert_eq!(
        Source::ForkRelease.label(),
        "release (the fork's GitHub releases)"
    );
    assert_eq!(Source::CustomFile.label(), "custom file");

    // a fork radio starts on the fork's: fork, upstream, custom
    let (mut app, _dir) = sim_app_two("src-cycle-fork", fake_releases(), fake_upstream());
    set_family(&mut app, "fork");
    open_step(&mut app, Step::Install);
    for want in [
        Source::ForkRelease,
        Source::UpstreamRelease,
        Source::CustomFile,
        Source::ForkRelease,
    ] {
        cycle_source(&mut app);
        assert_eq!(app.flasher.forms.install.source, want);
    }
}

#[test]
fn upstream_list_empty_says_so() {
    let up = FakeReleases {
        list: Ok(Vec::new()),
        ..fake_upstream()
    };
    let (mut app, _dir) = sim_app_two("up-empty", fake_releases(), up);
    set_family(&mut app, "upstream");
    open_step(&mut app, Step::Install);
    go_to(&mut app, Field::Source);
    act(&mut app, Action::Select);
    wait_net(&mut app);
    assert_eq!(app.flasher.forms.install.source, Source::UpstreamRelease);
    let all = screen_w(&app, 200).join("\n");
    assert!(
        all.contains("no upstream RadioFoundry release yet (custom file works)"),
        "{all}"
    );
}

#[test]
fn other_family_rows_warn() {
    const ROW: &str = "warning: for upstream RadioFoundry, the radio runs the DM32-nxdn-p25 fork";
    let (mut app, _dir) = sim_app_two("up-warn", fake_releases(), fake_upstream());
    set_family(&mut app, "fork");
    open_step(&mut app, Step::Install);
    cycle_source(&mut app);
    cycle_source(&mut app);
    assert_eq!(app.flasher.forms.install.source, Source::UpstreamRelease);
    go_to(&mut app, Field::Release);
    act(&mut app, Action::Select);
    let all = screen_w(&app, 400);
    assert!(row_with(&all, UP_TAG).contains(ROW), "{}", all.join("\n"));
    assert!(!row_with(&all, UP_TAG).contains("(144fc773)"));
    // the row's git is upstream's pin, known to this build as upstream's (the labels follow the source's family)
    let row = row_with(&all, UP_TAG);
    assert!(row.contains(&format!("  {UP_GIT}  ")), "{row}");
    assert!(row.contains("known to this rf-tui"), "{row}");
}

/// A fork sim radio whose codeplug is `fork_class_a()`, an upstream release picked and Run: the form is on the
/// Install step with the migration check's question asked.
fn cross_family_run(name: &str) -> (App, PathBuf) {
    let (mut app, dir) = sim_app_two(name, fake_releases(), fake_upstream());
    app.session = Some(
        rf_tui::flash_cmd::sim_session_cfg("sim", |c| c.with_codeplug(&fork_class_a())).unwrap(),
    );
    update(&mut app, Action::Select, &mut sim::connect);
    app.tab = Tab::Flasher;
    set_family(&mut app, "fork");
    open_step(&mut app, Step::Install);
    cycle_source(&mut app);
    cycle_source(&mut app);
    assert_eq!(app.flasher.forms.install.source, Source::UpstreamRelease);
    go_to(&mut app, Field::Release);
    act(&mut app, Action::Select);
    pick_release(&mut app, UP_TAG);
    pick_variant(&mut app, UP_STEM);
    assert!(!app.flasher.picker.open);
    (app, dir)
}

fn fork_class_a() -> Vec<u8> {
    const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");
    use dm32_codeplug::Family;
    use dm32_codeplug::image::Image;
    use dm32_codeplug::model::{decode, encode};
    let mut cp = decode(&Image::from_bytes(MODES), Family::Fork);
    cp.remove_channel(8).unwrap();
    encode(&cp).unwrap().bytes().to_vec()
}

#[test]
fn install_cross_family_asks_clear_n() {
    let (mut app, _dir) = cross_family_run("up-clear");
    let s = app.session.clone().unwrap();
    let before = s.handle().program_flash();
    go_to(&mut app, Field::Run);
    act(&mut app, Action::Select);
    assert!(app.op.is_some(), "{:?}", app.message);
    wait_for_input(&mut app);
    let log: Vec<&str> = app.log.iter().map(|l| l.text.as_str()).collect();
    assert!(log.iter().any(|l| l.contains("A1")), "{log:#?}");
    assert!(log.iter().any(|l| l.contains("A2")), "{log:#?}");
    assert_eq!(asked_word(&app), "clear 2", "{log:#?}");
    assert!(s.handle().program_flash() == before);
    answer(&mut app, "clear 2");
    wait_for_input(&mut app);
    assert!(asked_word(&app).starts_with("write "), "{:?}", app.log);
    let w = asked_word(&app);
    answer(&mut app, &w);
    wait_done(&mut app);
    assert!(s.handle().program_flash() != before, "written");

    // Esc at the question: stopped, nothing written
    let (mut app, _dir) = cross_family_run("up-clear-esc");
    let s = app.session.clone().unwrap();
    let before = s.handle().program_flash();
    go_to(&mut app, Field::Run);
    act(&mut app, Action::Select);
    wait_for_input(&mut app);
    assert_eq!(asked_word(&app), "clear 2");
    act(&mut app, Action::Back);
    wait_done(&mut app);
    assert!(s.handle().program_flash() == before, "nothing written");
    assert!(app.last_done.is_some());

    // a wrong count (`clear 1` for two hits): refused, nothing written, no loader sent
    let (mut app, _dir) = cross_family_run("up-clear-wrong");
    let s = app.session.clone().unwrap();
    let before = s.handle().program_flash();
    let frames = s.handle().stub_frames().len();
    go_to(&mut app, Field::Run);
    act(&mut app, Action::Select);
    wait_for_input(&mut app);
    assert_eq!(asked_word(&app), "clear 2");
    answer(&mut app, "clear 1");
    wait_done(&mut app);
    assert!(s.handle().program_flash() == before, "nothing written");
    assert_eq!(s.handle().stub_frames().len(), frames, "no loader sent");
    let log: Vec<&str> = app.log.iter().map(|l| l.text.as_str()).collect();
    assert!(
        log.iter()
            .any(|l| l.contains("the class (a) hits were not accepted")),
        "{log:#?}"
    );
}

/// Ruling 8.2: Plan only lists the hits and shows the plan, asking nothing.
#[test]
fn plan_only_cross_family_shows_plan() {
    let (mut app, dir) = cross_family_run("up-plan");
    // a saved backup first
    open_step(&mut app, Step::Backup);
    go_to(&mut app, Field::Run);
    act(&mut app, Action::Select);
    answer_all(&mut app);
    open_step(&mut app, Step::Install);
    go_to(&mut app, Field::Backup);
    act(&mut app, Action::Select);
    assert!(
        app.flasher.forms.install.backup.is_some(),
        "{:?}",
        app.message
    );
    let s = app.session.clone().unwrap();
    let before = s.handle().program_flash();
    go_to(&mut app, Field::PlanOnly);
    act(&mut app, Action::Select);
    wait_done(&mut app);
    assert!(!app.input.open);
    let log: Vec<&str> = app.log.iter().map(|l| l.text.as_str()).collect();
    assert!(log.iter().any(|l| l.contains("A1")), "{log:#?}");
    assert!(log.iter().any(|l| l.contains("plan")), "{log:#?}");
    assert!(!log.iter().any(|l| l.contains("Type `clear")), "{log:#?}");
    assert!(s.handle().program_flash() == before);
    let _ = dir;
}

#[test]
fn source_switch_mid_load_discards_old_list() {
    let (tx, rx) = mpsc::channel();
    let fork = FakeReleases {
        list_gate: Some(Mutex::new(rx)),
        ..fake_releases()
    };
    let (mut app, _dir) = sim_app_two("src-switch", fork, fake_upstream());
    set_family(&mut app, "fork");
    open_step(&mut app, Step::Install);
    go_to(&mut app, Field::Source);
    act(&mut app, Action::Select);
    assert_eq!(app.flasher.forms.install.source, Source::ForkRelease);
    assert!(app.fetching.is_some(), "the fork's list is pending");
    // Esc leaves the picker while the list loads; the source can then be switched
    act(&mut app, Action::Back);
    assert!(!app.flasher.picker.open);
    go_to(&mut app, Field::Source);
    act(&mut app, Action::Select);
    assert_eq!(app.flasher.forms.install.source, Source::UpstreamRelease);
    wait_net(&mut app);
    let _ = tx.send(());
    std::thread::sleep(Duration::from_millis(50));
    app.drain_events();
    let tags: Vec<&str> = app
        .flasher
        .picker
        .releases
        .iter()
        .map(|r| r.tag.as_str())
        .collect();
    assert_eq!(tags, vec![UP_TAG], "only the new source's list");

    // a download in flight is refused a source switch
    let (gtx, grx) = mpsc::channel();
    let up = FakeReleases {
        gate: Some(Mutex::new(grx)),
        ..fake_upstream()
    };
    let (mut app, _dir) = sim_app_two("src-switch-dl", fake_releases(), up);
    set_family(&mut app, "upstream");
    open_step(&mut app, Step::Install);
    go_to(&mut app, Field::Source);
    act(&mut app, Action::Select);
    wait_net(&mut app);
    pick_release(&mut app, UP_TAG);
    act(&mut app, Action::Select);
    assert!(app.fetching.is_some(), "the download is running");
    act(&mut app, Action::Back);
    assert!(app.flasher.picker.open, "Esc refused during a download");
    assert_eq!(app.message.as_deref(), Some(DOWNLOADING));
    let _ = gtx.send(());
    wait_net(&mut app);
}

// ---- the path fields use the file picker ----

fn sim_images(dir: &Path) -> PathBuf {
    let d = dir.join(SIM_DIR).join("images");
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn sim_firmware(dir: &Path) -> PathBuf {
    let d = dir.join(SIM_DIR).join("firmware");
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn enter_on_image_opens_picker_and_fills_field() {
    let (mut app, dir) = sim_app("pick-image");
    let images = sim_images(&dir);
    std::fs::write(images.join("fw.bin"), [0u8; 16]).unwrap();
    open_step(&mut app, Step::Install);
    open_picker(&mut app, Field::Image);
    let p = picker(&app, Step::Install, Field::Image);
    assert_eq!(p.dir(), images);
    let row = p.rows().iter().position(|r| r.contains("fw.bin")).unwrap();
    for _ in 0..row {
        key(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    assert_eq!(
        app.flasher.forms.install.image,
        images.join("fw.bin").display().to_string()
    );
}

#[test]
fn manifest_shows_json_only() {
    let (mut app, dir) = sim_app("pick-manifest");
    let fw = sim_firmware(&dir);
    std::fs::write(fw.join("m.json"), "{}").unwrap();
    std::fs::write(fw.join("fw.bin"), [0u8; 16]).unwrap();
    open_step(&mut app, Step::Verify);
    open_picker(&mut app, Field::Manifest);
    let p = picker(&app, Step::Verify, Field::Manifest);
    assert_eq!(p.dir(), fw);
    assert!(p.rows().iter().any(|r| r.contains("m.json")));
    assert!(!p.rows().iter().any(|r| r.contains("fw.bin")));
    key(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    let p = picker(&app, Step::Verify, Field::Manifest);
    assert!(p.rows().iter().any(|r| r.contains("fw.bin")));
}

#[test]
fn recover_file_accepts_bin_and_zip() {
    let (mut app, dir) = sim_app("pick-recover");
    let images = sim_images(&dir);
    for n in ["a.bin", "b.zip", "c.json", "d.txt"] {
        std::fs::write(images.join(n), [0u8; 16]).unwrap();
    }
    open_step(&mut app, Step::Recover);
    open_picker(&mut app, Field::File);
    let p = picker(&app, Step::Recover, Field::File);
    let rows = p.rows();
    assert!(rows.iter().any(|r| r.contains("a.bin")), "{rows:?}");
    assert!(rows.iter().any(|r| r.contains("b.zip")), "{rows:?}");
    assert!(!rows.iter().any(|r| r.contains("c.json")), "{rows:?}");
    assert!(!rows.iter().any(|r| r.contains("d.txt")), "{rows:?}");
    assert!(
        rows.iter().any(|r| r.contains("backups (by radio)")),
        "{rows:?}"
    );
    // an image field takes no .zip, and offers no backups shortcut
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    open_step(&mut app, Step::Verify);
    open_picker(&mut app, Field::Image);
    let rows = picker(&app, Step::Verify, Field::Image).rows();
    assert!(!rows.iter().any(|r| r.contains("b.zip")), "{rows:?}");
    assert!(
        !rows.iter().any(|r| r.contains("backups (by radio)")),
        "{rows:?}"
    );
}

/// Recover's backups shortcut lists each radio's folder as `...ABCD`, and inside one nothing shows the full UID.
#[test]
fn recover_picker_masks_uid_folders() {
    let (mut app, dir) = sim_app("pick-uid");
    let uid = dir.join("sim/radios/11111111-22222222-3333ABCD");
    std::fs::create_dir_all(&uid).unwrap();
    open_step(&mut app, Step::Recover);
    open_picker(&mut app, Field::File);
    let rows = picker(&app, Step::Recover, Field::File).rows();
    let at = rows
        .iter()
        .position(|r| r.contains("backups (by radio)"))
        .unwrap();
    for _ in 0..at {
        key(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let rows = picker(&app, Step::Recover, Field::File).rows();
    assert!(rows.iter().any(|r| r.contains("...ABCD/")), "{rows:?}");
    let at = rows.iter().position(|r| r.contains("...ABCD/")).unwrap();
    let before = screen(&app).join("\n");
    assert!(!before.contains("3333ABCD"), "{before}");
    for _ in 0..at {
        key(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(picker(&app, Step::Recover, Field::File).dir(), uid);
    let inside = screen(&app).join("\n");
    assert!(inside.contains("...ABCD"), "{inside}");
    assert!(
        !inside.contains("3333ABCD") && !inside.contains("11111111"),
        "{inside}"
    );
}

/// Delete (or Backspace) on a manifest field clears it; Verify's manifest filled in by an Install can go, and
/// Verify then runs without it.
#[test]
fn delete_clears_a_manifest_and_verify_runs_without_it() {
    let (mut app, dir) = sim_app("clear-manifest");
    let img = test_image(&dir, "deadbee1", 11);
    install(&mut app, &img);
    answer_all(&mut app);
    open_step(&mut app, Step::Verify);
    // an Install's manifest is carried to Verify
    app.flasher.forms.verify.manifest = "/some/manifest.json".into();
    go_to(&mut app, Field::Manifest);
    key(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    assert_eq!(field_text(&app, Step::Verify, Field::Manifest), "");
    assert!(
        screen(&app)
            .join("\n")
            .contains("none (optional; Del clears)")
    );
    // Backspace clears too, and a required field is left alone
    app.flasher.forms.verify.manifest = "/some/manifest.json".into();
    key(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(field_text(&app, Step::Verify, Field::Manifest), "");
    go_to(&mut app, Field::Image);
    key(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    assert_eq!(
        field_text(&app, Step::Verify, Field::Image),
        img.display().to_string()
    );
    run(&mut app);
    wait_done(&mut app);
    let (step, f) = app.last_done.take().unwrap();
    assert_eq!((step, f.code), (Step::Verify, 0), "{:?}", app.log);
}

/// A path pasted (or a file dropped on the terminal) while a picker is open is that picker's typed path.
#[test]
fn a_paste_into_the_flasher_picker_chooses_that_file() {
    let (mut app, dir) = sim_app("pick-paste");
    let img = test_image(&dir, "deadbee1", 11);
    open_step(&mut app, Step::Verify);
    open_picker(&mut app, Field::Image);
    app.paste(&format!("'{}'\n", img.display()));
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.modal.is_none(), "{:?}", app.message);
    assert_eq!(
        field_text(&app, Step::Verify, Field::Image),
        img.display().to_string()
    );
}

#[test]
fn existing_value_prefilled_in_path_mode() {
    let (mut app, dir) = sim_app("pick-prefill");
    let img = test_image(&dir, "deadbee1", 11);
    install(&mut app, &img);
    answer_all(&mut app);
    open_step(&mut app, Step::Verify);
    let shown = img.display().to_string();
    assert_eq!(app.flasher.forms.verify.image, shown);
    open_picker(&mut app, Field::Image);
    // path mode lists no rows; the typed path is on screen
    assert!(picker(&app, Step::Verify, Field::Image).rows().is_empty());
    let on_screen = screen_w(&app, 400).join("\n");
    assert!(on_screen.contains(&shown), "{on_screen}");
}

#[test]
fn esc_leaves_field_unchanged() {
    let (mut app, dir) = sim_app("pick-esc");
    let img = test_image(&dir, "deadbee1", 11);
    open_step(&mut app, Step::Install);
    type_path(&mut app, Field::Image, &img.display().to_string());
    let before = app.flasher.forms.clone();
    open_picker(&mut app, Field::Image);
    key(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    assert_eq!(app.flasher.forms, before);
}

#[test]
fn missing_images_folder_note_names_firmware_images() {
    let (mut app, dir) = sim_app("pick-note");
    // the data dir exists (the fallback), its `images` and `firmware` were never made
    std::fs::create_dir_all(dir.join(SIM_DIR)).unwrap();
    open_step(&mut app, Step::Install);
    open_picker(&mut app, Field::Image);
    let note = picker(&app, Step::Install, Field::Image)
        .note()
        .unwrap()
        .to_string();
    assert!(note.contains("no firmware images saved yet"), "{note}");
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    open_picker(&mut app, Field::Manifest);
    let note = picker(&app, Step::Install, Field::Manifest)
        .note()
        .unwrap()
        .to_string();
    assert!(note.contains("no downloaded releases saved yet"), "{note}");
}
