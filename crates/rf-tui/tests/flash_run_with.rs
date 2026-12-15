//! `flash_cmd::run_with` (stage 7b Task 1): the CLI's flash commands with the caller's reader, writers and countdown
//! choice, returning the gate's outcome (`Flashed`: code, bundle, plan, report) instead of only an exit code; and
//! `sim_session`, one simulated radio kept across several commands (what the TUI's `--sim` drives).
//!
//! The data dir comes from `HOME` (as for the binary). Every test here takes one lock and points `HOME` at its own
//! scratch dir under it, so no two tests share a journal or run at once in this binary.
//!
//! Synthetic images only (`dm32_sim::synthetic_app`).

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use dm32_sim::synthetic_app;
use rf_tui::flash_cmd::{
    BackupArgs, FlashCmd, FlashIo, VerifyArgs, WriteArgs, run_with, run_with_session, sim_session,
};
use rf_tui::gates::flash::{EXIT_NOT_CONFIRMED_AFTER, Flashed};

const NEW_GIT: &str = "deadbee1";

struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The lock every test holds, and `HOME` at a fresh scratch dir for it.
fn home(name: &str) -> (MutexGuard<'static, ()>, Scratch) {
    static LOCK: Mutex<()> = Mutex::new(());
    let g = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let d = std::env::temp_dir().join(format!("dm32-runwith-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    // SAFETY: every test in this binary holds LOCK while it runs, so no other thread reads the environment meanwhile
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("HOME", &d);
        std::env::remove_var("RFTUI_ALLOW_SCRIPTED_WRITE");
    }
    (g, Scratch(d))
}

/// What a run returned and printed.
struct Ran {
    f: Flashed,
    out: String,
    err: String,
}

impl std::fmt::Debug for Ran {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "code {}\n--- out\n{}--- err\n{}",
            self.f.code, self.out, self.err
        )
    }
}

fn go(cmd: FlashCmd, typed: &str, rom_countdown: bool) -> Ran {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut confirm = Cursor::new(typed.as_bytes().to_vec());
    let f = run_with(
        cmd,
        FlashIo {
            confirm: &mut confirm,
            out: &mut out,
            err: &mut err,
            rom_countdown,
        },
    );
    Ran {
        f,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

fn go_session(cmd: FlashCmd, s: &rf_tui::flash_cmd::SimSession) -> Ran {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut confirm = Cursor::new(Vec::new());
    let f = run_with_session(
        cmd,
        FlashIo {
            confirm: &mut confirm,
            out: &mut out,
            err: &mut err,
            rom_countdown: false,
        },
        s,
    );
    Ran {
        f,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

fn backup_args() -> BackupArgs {
    BackupArgs {
        port: "sim".into(),
        any_cable: false,
        data_flash: false,
        via_rom: false,
        slow_cable: false,
        out: None,
    }
}

fn write_args(img: &Path) -> WriteArgs {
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

fn image(dir: &Path, seed: u32) -> PathBuf {
    let p = dir.join("fw.bin");
    std::fs::write(&p, synthetic_app(NEW_GIT, 0x8000, seed)).unwrap();
    p
}

#[test]
fn run_with_backup_on_sim_returns_bundle() {
    let (_g, h) = home("backup");
    let r = go(FlashCmd::Backup(backup_args()), "", false);
    assert_eq!(r.f.code, 0, "{r:?}");
    let b =
        r.f.bundle
            .clone()
            .unwrap_or_else(|| panic!("no bundle: {r:?}"));
    assert!(b.is_file(), "{}: {r:?}", b.display());
    assert!(b.starts_with(&*h), "under HOME: {}", b.display());
    assert!(r.out.contains(&b.display().to_string()), "{r:?}");
}

#[test]
fn run_with_write_dry_run_returns_plan_hash() {
    let (_g, h) = home("dry");
    let mut a = write_args(&image(&h, 2));
    a.dry_run = true;
    let r = go(FlashCmd::Write(a), "", false);
    assert_eq!(r.f.code, 0, "{r:?}");
    let plan = r.f.plan.clone().unwrap_or_else(|| panic!("no plan: {r:?}"));
    assert_eq!(plan.hash.len(), 64, "{r:?}");
    assert!(
        r.out.contains(&plan.hash),
        "the hash printed is the one returned: {r:?}"
    );
    assert!(r.f.report.is_none(), "{r:?}");
}

#[test]
fn run_with_eof_at_typed_word_writes_nothing() {
    let (_g, h) = home("eof");
    let r = go(FlashCmd::Write(write_args(&image(&h, 3))), "", false);
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.f.report.is_none(), "{r:?}");
    assert!(
        r.f.plan.is_some(),
        "the plan was shown before the question: {r:?}"
    );
    assert!(
        r.out.to_lowercase().contains("nothing was written"),
        "{r:?}"
    );
    assert!(
        !h.join(format!(
            ".local/share/{}/flash-journal.json",
            rf_tui::data_dir::NAME
        ))
        .exists()
    );
}

/// `rom_countdown` on the boot ROM path: the first time-left line is said as soon as "Switch it on." is (then every
/// 10 s), so `true` prints one even on the simulator's short wait and `false` none.
#[test]
fn run_with_rom_countdown_flag_is_used() {
    let (_g, _h) = home("countdown");
    let mut a = backup_args();
    a.via_rom = true;
    let r = go(FlashCmd::Backup(a.clone()), "", false);
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.err.contains("Switch it on."), "{r:?}");
    assert!(!r.err.contains("s left"), "{r:?}");
    let r = go(FlashCmd::Backup(a), "", true);
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(
        r.err.contains("waiting for the radio's boot ROM: "),
        "{r:?}"
    );
}

/// One radio across commands: an install, then a verify of the same image on it, passes; a fresh radio (plain
/// `run_with`) runs its own image, so the same verify does not.
#[test]
fn sim_session_persists_flash() {
    let (_g, h) = home("session");
    let img = image(&h, 4);
    let s = sim_session("sim").unwrap();
    // a dry run for the plan's hash, then the scripted install (the simulator needs no RFTUI_ALLOW_SCRIPTED_WRITE)
    let mut a = write_args(&img);
    a.dry_run = true;
    let r = go_session(FlashCmd::Write(a.clone()), &s);
    assert_eq!(r.f.code, 0, "{r:?}");
    let hash = r.f.plan.unwrap().hash;
    a.dry_run = false;
    a.yes = true;
    a.expect_plan = Some(hash);
    let r = go_session(FlashCmd::Write(a), &s);
    // the DM-32UV's link stays silent after the loader's reset: written, then "power-cycle it, then verify"
    assert_eq!(r.f.code, EXIT_NOT_CONFIRMED_AFTER, "{r:?}");
    assert!(r.f.report.is_some(), "{r:?}");
    let verify = || {
        FlashCmd::Verify(VerifyArgs {
            port: "sim".into(),
            any_cable: false,
            image: img.clone(),
            manifest: None,
        })
    };
    let r = go_session(verify(), &s);
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.out.contains("identity matched"), "{r:?}");
    let r = go(verify(), "", false);
    assert_eq!(r.f.code, EXIT_NOT_CONFIRMED_AFTER, "a fresh radio: {r:?}");
}

#[test]
fn sim_session_refuses_bad_options_and_real_ports() {
    let (_g, h) = home("session-bad");
    assert!(sim_session("sim:nonsense").is_err());
    assert!(sim_session("/dev/cu.usbserial-0").is_err());
    let s = sim_session("sim:cut=2,latency=0").unwrap();
    let mut a = write_args(&image(&h, 5));
    a.port = "/nonexistent/cu.usbserial-0".into();
    a.dry_run = true;
    let r = go_session(FlashCmd::Write(a), &s);
    assert_eq!(r.f.code, rf_tui::gates::EXIT_USAGE, "{r:?}");
    assert!(r.out.is_empty(), "{r:?}");
}

#[test]
fn sim_session_is_shareable_across_threads() {
    fn send_sync<T: Send + Sync + Clone>() {}
    send_sync::<rf_tui::flash_cmd::SimSession>();
}

/// A session keeps its backups and journal under `<data_dir>/sim`, never the real data dir: a simulated interrupted
/// write must never leave a journal a later real `flash recover` would act on.
#[test]
fn session_uses_its_own_data_dir() {
    let (_g, h) = home("session-dir");
    let s = sim_session("sim").unwrap();
    let r = go_session(FlashCmd::Backup(backup_args()), &s);
    assert_eq!(r.f.code, 0, "{r:?}");
    let b =
        r.f.bundle
            .clone()
            .unwrap_or_else(|| panic!("no bundle: {r:?}"));
    let sim_dir = h.join(format!(".local/share/{}/sim", rf_tui::data_dir::NAME));
    assert!(
        b.starts_with(&sim_dir),
        "{} not under {}",
        b.display(),
        sim_dir.display()
    );
    assert!(b.is_file(), "{r:?}");
    // a cut write on the session: its journal is the session's, not the real one
    let s = sim_session("sim:cut=1").unwrap();
    let mut a = write_args(&image(&h, 6));
    a.port = "sim:cut=1".into();
    a.dry_run = true;
    let r = go_session(FlashCmd::Write(a.clone()), &s);
    assert_eq!(r.f.code, 0, "{r:?}");
    a.dry_run = false;
    a.yes = true;
    a.expect_plan = Some(r.f.plan.unwrap().hash);
    let r = go_session(FlashCmd::Write(a), &s);
    assert_eq!(r.f.code, rf_tui::gates::EXIT_WRITE_FAILED, "{r:?}");
    assert!(
        h.join(format!(
            ".local/share/{}/sim/flash-journal.json",
            rf_tui::data_dir::NAME
        ))
        .is_file(),
        "{r:?}"
    );
    assert!(
        !h.join(format!(
            ".local/share/{}/flash-journal.json",
            rf_tui::data_dir::NAME
        ))
        .exists(),
        "{r:?}"
    );
}

/// A command whose own `--port sim:OPTIONS` are not the session's is refused (exit 2, nothing sent) rather than run
/// with options it did not ask for.
#[test]
fn session_refuses_other_sim_options() {
    let (_g, _h) = home("session-opts");
    let s = sim_session("sim").unwrap();
    let mut a = backup_args();
    a.port = "sim:cut=2".into();
    let r = go_session(FlashCmd::Backup(a), &s);
    assert_eq!(r.f.code, rf_tui::gates::EXIT_USAGE, "{r:?}");
    assert!(r.err.contains("Nothing was sent"), "{r:?}");
    assert!(r.out.is_empty(), "{r:?}");
    assert!(r.f.bundle.is_none(), "{r:?}");
    assert_eq!(
        s.handle().line(),
        dm32_sim::Line::Firmware,
        "the radio was not spoken to: {r:?}"
    );
    // the same options spelled the same, or the default radio's name: accepted
    let s = sim_session("sim:latency=5").unwrap();
    let mut a = backup_args();
    a.port = "sim:latency=5".into();
    let r = go_session(FlashCmd::Backup(a), &s);
    assert_eq!(r.f.code, 0, "{r:?}");
    let s = sim_session("sim").unwrap();
    let mut a = backup_args();
    a.port = "sim:dm32-144fc773".into();
    let r = go_session(FlashCmd::Backup(a), &s);
    assert_eq!(r.f.code, 0, "{r:?}");
}

/// The session radio's chip UID (`SimConfig::firmware_dm32`), as `chip UID` prints it: synthetic.
const SIM_UID: &str = "11111111-22222222-33333333";

/// Spec §8.1: `flash backup` files its bundle under the radio whose chip UID the loader hand-off reported:
/// `radios/<UID>/backups/`, for a fresh sim radio (the data dir) and a session's (its `sim/`).
#[test]
fn flash_backup_in_radio_folder() {
    let (_g, h) = home("radio-folder");
    let data = h.join(format!(".local/share/{}", rf_tui::data_dir::NAME));
    let r = go(FlashCmd::Backup(backup_args()), "", false);
    assert_eq!(r.f.code, 0, "{r:?}");
    let b =
        r.f.bundle
            .clone()
            .unwrap_or_else(|| panic!("no bundle: {r:?}"));
    assert_eq!(
        b.parent().unwrap(),
        data.join("radios").join(SIM_UID).join("backups"),
        "{r:?}"
    );
    let s = sim_session("sim").unwrap();
    let r = go_session(FlashCmd::Backup(backup_args()), &s);
    assert_eq!(r.f.code, 0, "{r:?}");
    let b =
        r.f.bundle
            .clone()
            .unwrap_or_else(|| panic!("no bundle: {r:?}"));
    assert_eq!(
        b.parent().unwrap(),
        data.join("sim/radios").join(SIM_UID).join("backups"),
        "{r:?}"
    );
    assert!(!data.join("backups").exists() && !data.join("sim/backups").exists());
}

/// A backup through the boot ROM, before any identify: the connection knows no chip UID, so the bundle goes to
/// `unsorted/backups/`.
#[test]
fn no_uid_goes_unsorted() {
    let (_g, h) = home("unsorted");
    let mut a = backup_args();
    a.via_rom = true;
    let r = go(FlashCmd::Backup(a), "", false);
    assert_eq!(r.f.code, 0, "{r:?}");
    let b =
        r.f.bundle
            .clone()
            .unwrap_or_else(|| panic!("no bundle: {r:?}"));
    assert_eq!(
        b.parent().unwrap(),
        h.join(format!(
            ".local/share/{}/unsorted/backups",
            rf_tui::data_dir::NAME
        )),
        "{r:?}"
    );
    let meta = dm32_flash::bundle::open_bundle(&b).unwrap().meta;
    assert_eq!(meta.radio.chip, None, "the bundle carries no UID either");
    assert!(
        !h.join(format!(".local/share/{}/radios", rf_tui::data_dir::NAME))
            .exists()
    );
}

/// The fork's modes corpus without its AM channel: on its way to upstream, two class (a) hits (A1, A2).
fn fork_class_a() -> Vec<u8> {
    const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");
    use dm32_codeplug::Family;
    use dm32_codeplug::image::Image;
    use dm32_codeplug::model::{decode, encode};
    let mut cp = decode(&Image::from_bytes(MODES), Family::Fork);
    cp.remove_channel(8).unwrap();
    encode(&cp).unwrap().bytes().to_vec()
}

/// An image of upstream's pinned git (`dd35ee19`).
fn upstream_image() -> Vec<u8> {
    synthetic_app("dd35ee19", 0x8000, 7)
}

/// R3 final review, ruling R8: the TUI's Recover (`run_with_session`, whose class (a) hits are accepted by the typed `clear N`) of a healthy fork
/// radio holding the two hits, with the upstream image: a wrong count refuses with nothing sent; `clear 2` (then the
/// override's `use NAME` and `write N`) recovers through the boot ROM.
#[test]
fn tui_recover_asks_typed_clear() {
    use rf_tui::flash_cmd::{RecoverArgs, sim_session_cfg};
    let (_g, home) = home("tui-recover");
    let s = sim_session_cfg("sim", |c| c.with_codeplug(&fork_class_a())).unwrap();
    let img = home.join("up.bin");
    std::fs::write(&img, upstream_image()).unwrap();
    let go = |cmd: FlashCmd, typed: &str| {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut confirm = Cursor::new(typed.as_bytes().to_vec());
        let f = run_with_session(
            cmd,
            FlashIo {
                confirm: &mut confirm,
                out: &mut out,
                err: &mut err,
                rom_countdown: false,
            },
            &s,
        );
        (
            f,
            String::from_utf8(out).unwrap()
                + "\n--- stderr ---\n"
                + &String::from_utf8(err).unwrap(),
        )
    };
    let (b, text) = go(
        FlashCmd::Backup(BackupArgs {
            port: "sim".into(),
            any_cable: false,
            data_flash: false,
            via_rom: false,
            slow_cable: false,
            out: None,
        }),
        "",
    );
    assert_eq!(b.code, 0, "{text}");
    let bundle = b.bundle.unwrap();
    let rec = RecoverArgs {
        port: "sim".into(),
        any_cable: false,
        file: img.clone(),
        slow_cable: false,
        manifest: None,
        use_backup: Some(bundle.clone()),
        dry_run: false,
        yes: false,
        expect_plan: None,
        accept_unproven: false,
        accept_clear_transmit: false,
    };
    let before = s.handle().program_flash();
    let frames = s.handle().stub_frames().len();
    let (f, text) = go(FlashCmd::Recover(rec.clone()), "clear 1\n");
    assert_eq!(f.code, rf_tui::gates::EXIT_REFUSED, "{text}");
    assert!(text.contains("Type `clear 2`"), "{text}");
    assert!(!text.contains("Switch the radio off"), "{text}");
    assert_eq!(
        s.handle().stub_frames().len(),
        frames,
        "no loader sent: {text}"
    );
    assert_eq!(s.handle().program_flash(), before);
    let name = bundle.file_name().unwrap().to_string_lossy().into_owned();
    let (f, text) = go(
        FlashCmd::Recover(rec),
        &format!("clear 2\nuse {name}\nwrite 8\n"),
    );
    assert!(f.report.is_some(), "{text}");
    assert_eq!(
        f.plan
            .as_ref()
            .map(|p| p.accepted.iter().map(|h| h.id).collect::<Vec<_>>()),
        Some(vec!["A1", "A2"]),
        "{text}"
    );
    assert!(text.contains("through the boot ROM"), "{text}");
    let pm = s.handle().program_flash();
    let want = upstream_image();
    assert_eq!(&pm[0xC000..0xC000 + want.len()], &want[..], "{text}");
}
