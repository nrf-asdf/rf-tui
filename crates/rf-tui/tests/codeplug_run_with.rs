//! `codeplug_cmd::run_with_session` (stage 8a1 Task 3): `codeplug read` and `codeplug write` with the caller's reader
//! and writers, on the TUI's `--sim` radio, and the write's [`WriteOutcome`] beside its exit code.
//!
//! The data dir comes from `HOME` (as for the binary). Every test here takes one lock and points `HOME` at its own
//! scratch dir under it, so no two tests share a backup dir or run at once in this binary.
//!
//! The session's radio holds the conformance corpus (`sim_session_with_codeplug`).

use dm32_codeplug::Family;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use dm32_codeplug::csv::{CsvTable, cell, columns, set_cell};
use dm32_codeplug::image::{CODEPLUG_SPAN, EDITOR_REGIONS, Image};
use dm32_codeplug::model::{decode, encode};
use rf_tui::codeplug_cmd::{
    CodeplugCmd, CodeplugDone, CodeplugIo, ExportArgs, NOT_AVAILABLE_HERE, ReadArgs, SourceArgs,
    WriteArgs, WriteOutcome, run_with, run_with_session,
};
use rf_tui::flash_cmd::{SimSession, sim_session, sim_session_with_codeplug};
use rf_tui::gates::{EXIT_CLOSE_FAILED, EXIT_NOT_CONFIRMED, EXIT_USAGE, NOTHING_TO_WRITE};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");
/// The session radio's chip UID (`SimConfig::firmware_dm32`), as `chip UID` prints it: synthetic.
const SIM_UID: &str = "11111111-22222222-33333333";
/// The fast protocol's COMMIT request.
const COMMIT: u8 = 7;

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
    let d = std::env::temp_dir().join(format!("dm32-cprunwith-{}-{name}", std::process::id()));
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
    done: CodeplugDone,
    out: String,
    err: String,
}

impl std::fmt::Debug for Ran {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?}\n--- out\n{}--- err\n{}",
            self.done, self.out, self.err
        )
    }
}

fn go(cmd: CodeplugCmd, typed: &str, s: &SimSession) -> Ran {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut confirm = Cursor::new(typed.as_bytes().to_vec());
    let done = run_with_session(
        cmd,
        CodeplugIo {
            confirm: &mut confirm,
            out: &mut out,
            err: &mut err,
        },
        s,
    );
    Ran {
        done,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

fn write_args(file: &Path) -> WriteArgs {
    WriteArgs {
        port: "sim".into(),
        file: Some(file.to_path_buf()),
        keep_identity: false,
        backup: None,
        dry_run: false,
        yes: false,
        expect_plan: None,
        replace_keys: false,
        touch: None,
        cps: false,
        family: None,
        accept_clear_transmit: false,
        accept_unknown_build: false,
    }
}

/// A fresh backup path in `d` (a backup is never overwritten, and the default one is stamped to the second).
fn backup(d: &Path) -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    d.join(format!(
        "backup-{}.bin",
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

/// The sector count a dry run of `a` plans ("plan: N sectors, ...").
fn planned(a: &WriteArgs, d: &Path, s: &SimSession) -> usize {
    let dry = WriteArgs {
        port: a.port.clone(),
        file: a.file.clone(),
        keep_identity: a.keep_identity,
        backup: Some(backup(d)),
        dry_run: true,
        yes: false,
        expect_plan: None,
        replace_keys: a.replace_keys,
        touch: a.touch,
        cps: a.cps,
        family: a.family,
        accept_clear_transmit: a.accept_clear_transmit,
        accept_unknown_build: a.accept_unknown_build,
    };
    let r = go(CodeplugCmd::Write(dry), "", s);
    assert_eq!(r.done.outcome, Some(WriteOutcome::DryRun), "{r:?}");
    let n = r
        .out
        .lines()
        .find_map(|l| l.strip_prefix("plan: "))
        .and_then(|l| l.split(' ').next())
        .and_then(|n| n.parse().ok());
    n.unwrap_or_else(|| panic!("no plan line: {r:?}"))
}

/// `a` written with the `write N` its dry run plans.
fn write_typed(a: WriteArgs, d: &Path, s: &SimSession) -> (Ran, usize) {
    let n = planned(&a, d, s);
    let a = WriteArgs {
        backup: Some(backup(d)),
        ..a
    };
    (go(CodeplugCmd::Write(a), &format!("write {n}\n"), s), n)
}

fn file(d: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = d.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

/// A session whose radio holds the corpus.
fn seeded() -> SimSession {
    sim_session_with_codeplug("sim", CORPUS).unwrap()
}

fn name_col() -> usize {
    columns(CsvTable::Channels, Family::Fork)
        .iter()
        .position(|c| *c == "Name")
        .unwrap()
}

/// The radio's channel 1 name, from what it stores.
fn radio_name(s: &SimSession) -> String {
    cell(
        &decode(&Image::from_bytes(&s.handle().image()), Family::Fork),
        CsvTable::Channels,
        0,
        name_col(),
    )
}

/// The corpus with channel 1 renamed to `name`, encoded.
fn renamed(name: &str) -> Vec<u8> {
    let mut cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    set_cell(&mut cp, CsvTable::Channels, 0, name_col(), name).unwrap();
    encode(&cp).unwrap().bytes().to_vec()
}

/// What a fresh read of the radio gives now: the editor regions with the live VFO A overlaid, 0xFF elsewhere.
fn fresh(s: &SimSession) -> Vec<u8> {
    let h = s.handle();
    let mut img = h.image();
    if let Some(live) = h.live_vfo() {
        img[0x7590..0x7590 + 56].copy_from_slice(&live);
    }
    let mut have = vec![0xFF; CODEPLUG_SPAN];
    for (a, b) in EDITOR_REGIONS {
        have[a..b].copy_from_slice(&img[a..b]);
    }
    have
}

#[test]
fn write_with_typed_word_writes() {
    let (_g, h) = home("typed");
    let s = seeded();
    assert_ne!(radio_name(&s), "RENAMED");
    let f = file(&h, "renamed.bin", &renamed("RENAMED"));
    let (r, n) = write_typed(write_args(&f), &h, &s);
    assert_eq!(r.done.code, 0, "{r:?}");
    assert_eq!(
        r.done.outcome,
        Some(WriteOutcome::Written { sectors: n }),
        "{r:?}"
    );
    assert!(r.err.contains(&format!("Type `write {n}`")), "{r:?}");
    assert_eq!(radio_name(&s), "RENAMED", "{r:?}");
}

/// Written and verified, but the fast protocol's COMMIT failed (every COMMIT frame lost on the line): exit 7 as the
/// CLI, and the outcome stays `Written`: the radio holds the verified codeplug and loads it when its session ends.
#[test]
fn close_failed_is_still_written() {
    let (_g, h) = home("commit");
    let s = seeded();
    let f = file(&h, "renamed.bin", &renamed("RENAMED"));
    let a = write_args(&f);
    let n = planned(&a, &h, &s);
    let hd = s.handle();
    let mut faults = hd.faults();
    faults.drop_fast_frame = (1..=16).map(|k| (COMMIT, k)).collect();
    hd.set_faults(faults);
    let a = WriteArgs {
        backup: Some(backup(&h)),
        ..a
    };
    let r = go(CodeplugCmd::Write(a), &format!("write {n}\n"), &s);
    assert_eq!(r.done.code, EXIT_CLOSE_FAILED, "{r:?}");
    assert!(
        r.err.contains("written and verified, but COMMIT failed"),
        "{r:?}"
    );
    assert_eq!(
        r.done.outcome,
        Some(WriteOutcome::Written { sectors: n }),
        "{r:?}"
    );
}

/// A codeplug very different from the radio's (the modes corpus over the plain sim's synthetic codeplug) writes on
/// the path given (Task 3b): its changed sector 0x7000 runs to the sector's end and the next sectors are changed too,
/// so a run that carries the VFO window must stop at 0x8000. Afterwards the radio holds it: the same file plans
/// nothing.
fn very_different_writes(cps: bool) {
    let (_g, h) = home(if cps {
        "different-cps"
    } else {
        "different-fast"
    });
    let s = sim_session("sim").unwrap();
    let f = file(&h, "modes.bin", MODES_CORPUS);
    // the plain sim's settings area is unreadable: replacing it takes --replace-keys
    let a = WriteArgs {
        cps,
        replace_keys: true,
        ..write_args(&f)
    };
    let (r, n) = write_typed(a, &h, &s);
    assert_eq!(r.done.code, 0, "{r:?}");
    assert_eq!(
        r.done.outcome,
        Some(WriteOutcome::Written { sectors: n }),
        "{r:?}"
    );
    let a = WriteArgs {
        cps,
        replace_keys: true,
        backup: Some(backup(&h)),
        ..write_args(&f)
    };
    let r = go(CodeplugCmd::Write(a), "", &s);
    assert_eq!(r.done.outcome, Some(WriteOutcome::AlreadyHeld), "{r:?}");
}

#[test]
fn very_different_codeplug_writes_fast() {
    very_different_writes(false);
}

#[test]
fn very_different_codeplug_writes_cps() {
    very_different_writes(true);
}

#[test]
fn end_of_input_is_dry_run() {
    let (_g, h) = home("eof");
    let s = seeded();
    let before = s.handle().image();
    let f = file(&h, "renamed.bin", &renamed("RENAMED"));
    // the default backup: under the session's own data dir, never the real one
    let r = go(CodeplugCmd::Write(write_args(&f)), "", &s);
    assert_eq!(r.done.code, 0, "{r:?}");
    assert_eq!(r.done.outcome, Some(WriteOutcome::DryRun), "{r:?}");
    assert!(r.out.contains("nothing was sent"), "{r:?}");
    assert!(s.handle().image() == before, "the radio changed: {r:?}");
    let dir = h.join(format!(
        ".local/share/{}/sim/radios/{SIM_UID}/backups",
        rf_tui::data_dir::NAME
    ));
    let saved: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}: {r:?}", dir.display()))
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(
        saved.len() == 1 && saved[0].starts_with("codeplug-before-write-"),
        "{saved:?}"
    );
    assert!(
        !h.join(format!(".local/share/{}/backups", rf_tui::data_dir::NAME))
            .exists()
    );
}

/// Spec §8.1: the write gate files its default backup under the radio it read the chip UID of, never in a shared
/// `backups/`; and a second radio's write goes in its own folder.
#[test]
fn codeplug_backup_in_radio_folder() {
    let (_g, h) = home("radio-folder");
    let data = h.join(format!(".local/share/{}/sim", rf_tui::data_dir::NAME));
    let s = seeded();
    let f = file(&h, "renamed.bin", &renamed("RENAMED"));
    let r = go(CodeplugCmd::Write(write_args(&f)), "", &s);
    assert_eq!(r.done.outcome, Some(WriteOutcome::DryRun), "{r:?}");
    let ours = data.join("radios").join(SIM_UID).join("backups");
    let saved: Vec<_> = std::fs::read_dir(&ours)
        .unwrap_or_else(|e| panic!("{}: {e}: {r:?}", ours.display()))
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert!(
        r.out.contains(&saved[0].display().to_string()),
        "the backup line names it: {r:?}"
    );
    assert!(!data.join("backups").exists() && !data.join("unsorted").exists());
    // another radio on the cable: its own folder
    s.handle()
        .configure(|c| c.uid = [0xAAAA_0000, 0xBBBB_0000, 0xCCCC_0001]);
    let r = go(CodeplugCmd::Write(write_args(&f)), "", &s);
    assert_eq!(r.done.outcome, Some(WriteOutcome::DryRun), "{r:?}");
    let theirs = data.join("radios/AAAA0000-BBBB0000-CCCC0001/backups");
    assert_eq!(std::fs::read_dir(&theirs).unwrap().count(), 1, "{r:?}");
    assert_eq!(std::fs::read_dir(&ours).unwrap().count(), 1, "{r:?}");
}

#[test]
fn same_image_is_already_held() {
    let (_g, h) = home("held");
    let s = seeded();
    let mut a = write_args(&file(&h, "same.bin", CORPUS));
    a.backup = Some(backup(&h));
    let r = go(CodeplugCmd::Write(a), "", &s);
    assert_eq!(r.done.code, 0, "{r:?}");
    assert_eq!(r.done.outcome, Some(WriteOutcome::AlreadyHeld), "{r:?}");
    assert!(r.out.contains(NOTHING_TO_WRITE), "{r:?}");
}

#[test]
fn wrong_word_refused() {
    let (_g, h) = home("wrong");
    let s = seeded();
    let before = s.handle().image();
    let mut a = write_args(&file(&h, "renamed.bin", &renamed("RENAMED")));
    a.backup = Some(backup(&h));
    let r = go(CodeplugCmd::Write(a), "write 99\n", &s);
    assert_eq!(r.done.code, EXIT_NOT_CONFIRMED, "{r:?}");
    assert_eq!(r.done.outcome, Some(WriteOutcome::Refused), "{r:?}");
    assert!(s.handle().image() == before, "the radio changed: {r:?}");
}

#[test]
fn read_with_writes_file() {
    let (_g, h) = home("read");
    let s = seeded();
    let out = h.join("read.bin");
    let r = go(
        CodeplugCmd::Read(ReadArgs {
            port: "sim".into(),
            out: out.clone(),
            cps: false,
        }),
        "",
        &s,
    );
    assert_eq!(
        r.done,
        CodeplugDone {
            code: 0,
            outcome: None
        },
        "{r:?}"
    );
    assert!(std::fs::read(&out).unwrap() == fresh(&s), "{r:?}");
}

/// `--yes` is never taken from the TUI, and a real port is refused on the session: exit 2, nothing sent.
#[test]
fn yes_and_real_port_refused_on_session() {
    let (_g, h) = home("yes");
    let s = seeded();
    let before = s.handle().image();
    let f = file(&h, "renamed.bin", &renamed("RENAMED"));
    let mut a = write_args(&f);
    a.yes = true;
    let r = go(CodeplugCmd::Write(a), "", &s);
    assert_eq!(r.done.code, EXIT_USAGE, "{r:?}");
    assert!(r.err.contains("--yes"), "{r:?}");
    let mut a = write_args(&f);
    a.port = "/dev/cu.not-a-port".into();
    let r = go(CodeplugCmd::Write(a), "write 1\n", &s);
    assert_eq!(r.done.code, EXIT_USAGE, "{r:?}");
    assert!(r.err.contains("is not the simulator"), "{r:?}");
    assert!(s.handle().image() == before);
}

/// Only `read` and `write` run here; the others are a usage error (on the session and off it).
#[test]
fn other_subcommands_not_available() {
    let (_g, h) = home("others");
    let export = || {
        CodeplugCmd::ExportCsv(ExportArgs {
            source: SourceArgs {
                port: None,
                file: Some(h.join("x.bin")),
            },
            out: h.join("csv"),
            family: None,
        })
    };
    let r = go(export(), "", &sim_session("sim").unwrap());
    assert_eq!(r.done.code, EXIT_USAGE, "{r:?}");
    assert!(r.err.contains(NOT_AVAILABLE_HERE), "{r:?}");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let done = run_with(
        export(),
        CodeplugIo {
            confirm: &mut Cursor::new(Vec::new()),
            out: &mut out,
            err: &mut err,
        },
    );
    assert_eq!(done.code, EXIT_USAGE);
    assert!(String::from_utf8(err).unwrap().contains(NOT_AVAILABLE_HERE));
    assert!(!h.join("csv").exists());
}
