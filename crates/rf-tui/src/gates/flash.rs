//! The flash gates (stage 6, design 5.6-5.8 and 6): backup, write, restore and recovery of the DM-32UV's program flash,
//! and the one place a [`FlashPermit`] is minted. A child of the gate module, so it shares stage 4's flag rules
//! (`check_scripted`: `--expect-plan`'s shape, `--yes` on a real port only with `DM32_ALLOW_SCRIPTED_WRITE=1` and
//! `--expect-plan`), its exit codes and its typed `write N` confirmation.
//!
//! # Simulator only
//!
//! Every function here refuses a transport that is not the simulated radio ([`Simulated`]) before anything is sent,
//! with exit 2 and [`REAL_PORT_REFUSED`]: even a backup loads the stub into the radio's RAM and parks its codec. The
//! refusal is here, not only in the CLI. The first real flash is stage 7's.
//!
//! # The write gates, in order
//!
//! 0. **Simulator only** (above), and the scripted-write flags.
//! 1. **The image** (`check_image`: manifest, size, board string, stock magic): before anything is sent, so a refused
//!    image sends no frame at all.
//! 2. **The journal and the backup gate's route**, before anything is sent. With no journal: a backup made now
//!    (`--backup`, not through the boot ROM, whose radio may be half-written) or a typed override naming an existing
//!    bundle (`--use-backup BUNDLE`), else refused. With a journal of this same image (an interrupted write): the
//!    journal's bundle (or a named one); a fresh backup is refused, because a backup of a half-written radio is never
//!    a backup. With a journal of anything else: only a named bundle. A named bundle must open, hold a whole program
//!    memory whose bootloader names a DM-32UV, and not name another board.
//! 3. **The loader**: the hand-off (debug link, boot ROM, or a loader left running), CONFIG and its echo, the chips'
//!    IDs. From here every refusal restarts the radio (the loader parked its codec).
//! 4. **Which radio**: a journal's or a named bundle's chip UID against the connection's, when both have one.
//! 5. **The backup**, when made now: program flash and calibration, saved (mode 0600, never overwritten) under
//!    `DATA/backups/`; calibration found, or refused (fallback only, or missing: the bundle is saved and the refusal
//!    names it, for `--use-backup`).
//! 6. **The codec slot** kept: the radio's slot must pass `parse_slot`, or the write is refused (no DMR voice after).
//! 7. **The plan**: the radio's sums over the image's sectors, only the differing ones, 0x0300C000 last; shown with its
//!    hash. `--expect-plan` must match it; `--dry-run` stops here.
//! 8. **Confirmation**: `use NAME` for a named override, then `write N` (N the sector count); `--yes` stands for both
//!    (on the simulator, or with `DM32_ALLOW_SCRIPTED_WRITE=1` and `--expect-plan`). Then the radio's sums again: a
//!    change since the plan refuses.
//!
//! Only then is the permit minted and the [`StubWriter`] built. [`dm32_flash::ops::write`] keeps the journal, verifies
//! every sector and the bootloader; then the stub restarts the radio and VERSION is checked (design 5.7: success is
//! the full verify, `git=` the image's own git string, and a codec present).
//!
//! A restore ([`run_flash_restore`]) is the same with a backup's application area and slot as the target: the bundle
//! named on the command line stands for the backup gate (`--backup` adds a fresh one), and the chip UID decides which
//! radio it is: the same UID passes, another refuses, and a bundle or connection without one (the web flasher's
//! bundles, the boot ROM path) needs the bootloader-model check and a typed `restore NAME` saying the bundle can't
//! prove it came from this radio (`--accept-unproven` with `--yes`).
//!
//! # What makes the permit hard to mint
//!
//! As stage 4's `gates.rs`: the one [`FlashGatesPassed`] is `Passed`, private to this file, built only in [`permit`]
//! and [`permit_restore`], which take one token per gate; the tokens are private here and each is built in its gate's
//! code after that gate passed. Nothing outside this file can build one; inside it, that discipline is held by review
//! and by `dm32-proto/tests/permit_callers.rs` (no other file mints a `FlashPermit` or implements the trait).
//!
//! # Exit codes
//!
//! 0 written, verified, identity matched and codec present; or nothing sent (a dry run, no confirmation); 2 a real
//! port, or flags that cannot be met; 3 refused (before anything was written); 5 the typed answer was wrong, nothing
//! written; 6 the write or its verify failed after something was written (the journal stays: run it again, or recover
//! through the boot ROM); [`EXIT_NOT_CONFIRMED_AFTER`] written and verified, but the radio's answer after the restart
//! is not a success (silent until a power cycle, identity not checked or not matched, no codec).

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use dm32_flash::bundle::{Bundle, Calibration, open_bundle};
use dm32_flash::handoff::{Entry, enter_with};
use dm32_flash::image::{CheckedImage, Manifest, check_image};
use dm32_flash::journal::{Journal, JournalStore};
use dm32_flash::map;
use dm32_flash::ops::{self, After, BackupOpts, Progress, RestartTiming, WriteReport};
use dm32_flash::permit::{FlashGatesPassed, FlashPermit};
use dm32_flash::plan::{self, APP_OFF, SLOT_OFF, WritePlan};
use dm32_flash::stub::{BoardProfile, SECTOR, StubLink, StubWriter, Timing};
use dm32_proto::transport::Transport;
use sha2::{Digest, Sha256};

use super::{
    EXIT_NOT_CONFIRMED, EXIT_REFUSED, EXIT_USAGE, EXIT_WRITE_FAILED, Simulated, check_scripted,
};

/// Written and verified, but what the radio said after the restart is not a success (see the module docs).
pub const EXIT_NOT_CONFIRMED_AFTER: i32 = 7;

/// What every flash function says to a real port in this stage.
pub const REAL_PORT_REFUSED: &str = "flashing a real radio comes in stage 7: in this stage every flash command runs on \
     the simulated radio only (--port sim), backup included, because even a backup loads the loader into the radio's \
     RAM and parks its codec. Nothing was sent";

/// Said when the radio did not answer after the restart.
pub const POWER_CYCLE: &str = "the radio does not answer after the restart. The DM-32UV's host link is often silent \
     after the loader's reset: switch the radio off and on, then check it again (flash verify). This is not reported \
     as a success";

/// The data dir: `$HOME/.local/share/rf-tui` (`%LOCALAPPDATA%\rf-tui` on Windows): backups under `backups/`, the
/// journal at `flash-journal.json`.
pub fn default_data_dir() -> Option<PathBuf> {
    super::default_backup_dir().and_then(|d| d.parent().map(Path::to_path_buf))
}

/// Timings and the data dir: the defaults are the real ones; tests shorten the waits and give a scratch dir.
#[derive(Debug, Clone)]
pub struct FlashEnv {
    pub timing: Timing,
    pub restart: RestartTiming,
    pub data_dir: PathBuf,
}

impl FlashEnv {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            timing: Timing::default(),
            restart: RestartTiming::default(),
            data_dir,
        }
    }

    pub fn backups(&self) -> PathBuf {
        self.data_dir.join("backups")
    }

    pub fn journal(&self) -> JournalStore {
        JournalStore::new(&self.data_dir)
    }
}

/// How a write meets the backup gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupChoice {
    /// `--backup`: back the radio up now.
    Fresh,
    /// `--use-backup BUNDLE`: the typed override naming an existing bundle.
    Use(PathBuf),
    /// Neither: only an interrupted write's journal can satisfy the gate.
    Neither,
}

#[derive(Debug, Clone)]
pub struct FlashWriteRequest {
    /// The image file's bytes, and its manifest when one was given.
    pub image: Vec<u8>,
    pub manifest: Option<Manifest>,
    /// How to reach the loader: the debug link, or the boot ROM (recovery).
    pub entry: Entry,
    pub backup: BackupChoice,
    /// A fresh backup also reads the whole data flash.
    pub data_flash: bool,
    pub dry_run: bool,
    pub yes: bool,
    pub allow_scripted: bool,
    pub expect_plan: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FlashRestoreRequest {
    pub bundle: PathBuf,
    pub entry: Entry,
    /// `--backup`: back the radio up first as well.
    pub backup_first: bool,
    pub dry_run: bool,
    pub yes: bool,
    pub allow_scripted: bool,
    pub expect_plan: Option<String>,
    /// With `--yes`: go on with a bundle that can't prove it came from this radio (stands for the typed
    /// `restore NAME`).
    pub accept_unproven: bool,
}

#[derive(Debug, Clone)]
pub struct FlashBackupRequest {
    pub entry: Entry,
    pub data_flash: bool,
}

/// What a flash function did: its exit code, the backup it made or used, the plan, the write and the radio's answer
/// after the restart.
#[derive(Debug, Default)]
pub struct Flashed {
    pub code: i32,
    pub bundle: Option<PathBuf>,
    pub plan: Option<PlanShown>,
    pub report: Option<WriteReport>,
    pub after: Option<After>,
}

/// The plan as shown: its hash and size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanShown {
    pub hash: String,
    pub sectors: usize,
}

impl Flashed {
    fn code(code: i32) -> Self {
        Self {
            code,
            ..Self::default()
        }
    }
}

// --- the gates' tokens: each built in one place, after its gate passed; all taken by `permit` / `permit_restore` ---

/// Gate 0: the transport is the simulated radio.
struct SimulatorOnly;
/// Gate 1: the image passed `check_image`.
struct ImageChecked;
/// Gate 1 of a restore: the bundle opened, its program memory whole, which radio settled (UID or typed).
struct RestoreChecked;
/// Gate 5: a complete backup made now, or a bundle named (override, journal, or the bundle restored).
struct BackedUp {
    path: PathBuf,
}
/// Gate 6: the radio's codec slot passed `parse_slot` (it is kept).
struct SlotKept;
/// Gate 7: the plan, and the radio's sums unchanged after the confirmation.
struct Planned;
/// Gate 8.
struct Confirmed;

/// The one `FlashGatesPassed`: private to this file, made only in [`permit`] and [`permit_restore`].
struct Passed {
    _sealed: (),
}

// SAFETY (the trait's contract, radio safety): a `Passed` is made only in `permit` and `permit_restore`, which take one
// token per gate; nothing outside this file can make a token, and inside it each is built after its gate passed.
#[allow(unsafe_code)]
unsafe impl FlashGatesPassed for Passed {}

/// Every write gate passed: the flash permit. With [`permit_restore`], the only calls of `FlashPermit::new` in the
/// workspace.
fn permit(
    _gate0_sim: &SimulatorOnly,
    _gate1_image: &ImageChecked,
    _gate5_backed_up: &BackedUp,
    _gate6_slot: &SlotKept,
    _gate7_planned: &Planned,
    _gate8_confirmed: Confirmed,
) -> FlashPermit {
    FlashPermit::new(Passed { _sealed: () })
}

/// Every restore gate passed (no slot gate: a restore writes the backup's slot back).
fn permit_restore(
    _gate0_sim: &SimulatorOnly,
    _gate1_bundle: &RestoreChecked,
    _gate5_backed_up: &BackedUp,
    _gate7_planned: &Planned,
    _gate8_confirmed: Confirmed,
) -> FlashPermit {
    FlashPermit::new(Passed { _sealed: () })
}

// --- helpers ---

fn simulator_only<T: Simulated>(err: &mut dyn Write) -> Option<SimulatorOnly> {
    if T::SIMULATED {
        Some(SimulatorOnly)
    } else {
        let _ = writeln!(err, "{REAL_PORT_REFUSED}");
        None
    }
}

fn refused(err: &mut dyn Write, what: &str) -> Flashed {
    let _ = writeln!(
        err,
        "refusing to flash: {what}; nothing was written to the radio's flash"
    );
    Flashed::code(EXIT_REFUSED)
}

fn sha_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn name_of(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn entry_name(e: Entry) -> &'static str {
    match e {
        Entry::DebugLink => "the debug link",
        Entry::BootRom => "the boot ROM",
        Entry::AlreadyRunning => "a loader left running",
    }
}

/// The loader, configured for the DM-32 (CONFIG, its echo, both chips' IDs).
fn connect<'t>(
    t: &'t mut dyn Transport,
    entry: Entry,
    env: &FlashEnv,
    err: &mut dyn Write,
) -> Result<StubLink<'t>, Box<Flashed>> {
    let mut link = match enter_with(t, entry, env.timing.clone()) {
        Ok(l) => l,
        Err(e) => return Err(Box::new(refused(err, &e.to_string()))),
    };
    if let Err(e) = link.config(&BoardProfile::DM32) {
        let f = Box::new(refused(err, &e.to_string()));
        leave(link, err);
        return Err(f);
    }
    Ok(link)
}

/// After a refusal or a dry run with the loader running: restart the radio (the loader parked its codec). Its answer is
/// not waited for (the restart consumes the link, and the transport stays the caller's): the radio takes a few
/// seconds to start, and a DM-32UV whose link stays silent after the loader's reset needs a power cycle.
fn leave(link: StubLink<'_>, err: &mut dyn Write) {
    match link.restart() {
        Ok(()) => {
            let _ = writeln!(
                err,
                "the radio was restarted (the loader had parked its DMR codec); give it a few seconds to start"
            );
        }
        Err(e) => {
            let _ = writeln!(
                err,
                "the radio could not be restarted ({e}): switch it off and on (the loader parked its DMR codec)"
            );
        }
    }
}

/// One typed line: `Ok` when it is exactly `word`. No answer is a dry run (exit 0); another answer is exit 5.
fn ask(
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
    word: &str,
    why: &str,
) -> Result<(), i32> {
    let _ = write!(
        err,
        "Type `{word}` ({why}) to go on, anything else to stop: "
    );
    let _ = err.flush();
    let mut answer = String::new();
    let got = confirm.read_line(&mut answer);
    let answer = answer.trim();
    match got {
        Ok(0) | Err(_) => {
            let _ = writeln!(err);
            let _ = writeln!(
                out,
                "no confirmation (not a terminal, or no answer): a dry run, nothing was written"
            );
            Err(0)
        }
        Ok(_) if answer.is_empty() => {
            let _ = writeln!(out, "no confirmation: a dry run, nothing was written");
            Err(0)
        }
        Ok(_) if answer != word => {
            let _ = writeln!(
                err,
                "the answer was not `{word}`: not confirmed, nothing was written"
            );
            Err(EXIT_NOT_CONFIRMED)
        }
        Ok(_) => Ok(()),
    }
}

/// Program flash offsets as `0x0300D000-0x0300F000, 0x0300C000`: runs of adjacent sectors, in plan order.
fn sector_runs(sectors: &[u32]) -> String {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &s in sectors {
        match runs.last_mut() {
            Some((_, last)) if *last + SECTOR as u32 == s => *last = s,
            _ => runs.push((s, s)),
        }
    }
    runs.iter()
        .map(|&(a, b)| {
            let (a, b) = (map::PROG_BASE + a, map::PROG_BASE + b);
            if a == b {
                format!("0x{a:08X}")
            } else {
                format!("0x{a:08X}-0x{b:08X}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn print_plan(p: &WritePlan, lines: &[String], out: &mut dyn Write) {
    for l in lines {
        let _ = writeln!(out, "{l}");
    }
    let _ = writeln!(
        out,
        "plan: {} of {} sectors differ: {} bytes to write, about {:.0} s; the first application sector last",
        p.sectors.len(),
        p.span(),
        p.bytes,
        p.est_secs.ceil()
    );
    if !p.sectors.is_empty() {
        let _ = writeln!(out, "  sectors: {}", sector_runs(&p.sectors));
    }
    match &p.git {
        Some(g) => {
            let _ = writeln!(out, "after the restart VERSION must say git={g}");
        }
        None => {
            let _ = writeln!(
                out,
                "no git string in what is written: the identity after the restart will not be checked"
            );
        }
    }
    let _ = writeln!(out, "plan hash {}", p.hash);
}

/// A named bundle (override or journal): it opens, holds a whole program memory whose bootloader names a DM-32UV,
/// and names no other board.
fn named_bundle(path: &Path) -> Result<Bundle, String> {
    let b = open_bundle(path).map_err(|e| format!("the backup {}: {e}", path.display()))?;
    plan::restore_target(&b).map_err(|e| format!("the backup {}: {e}", path.display()))?;
    if let Some((_, name)) = map::OTHER_BOARDS
        .iter()
        .find(|(id, _)| *id == b.meta.radio.board)
    {
        return Err(format!(
            "the backup {} is of a {name}, not a {}",
            path.display(),
            map::BOARD_NAME
        ));
    }
    let progmem = &b
        .part(&dm32_flash::bundle::What::Progmem)
        .expect("restore_target found it")
        .data;
    if plan::bootloader_model(progmem) != Some(map::BOARD_ID) {
        return Err(format!(
            "the backup {}: its bootloader does not carry the {} loader's ID ({}): not a {} program memory",
            path.display(),
            map::BOARD_NAME,
            String::from_utf8_lossy(plan::BOOTLOADER_ID),
            map::BOARD_NAME
        ));
    }
    Ok(b)
}

/// How the backup gate is met, decided before anything is sent.
enum Route {
    Fresh,
    Named {
        path: PathBuf,
        bundle: Box<Bundle>,
        /// The journal's bundle (recovery) rather than a typed override.
        from_journal: bool,
    },
}

fn route_write(
    journal: Option<&Journal>,
    store: &JournalStore,
    image_sha: &str,
    choice: &BackupChoice,
    entry: Entry,
) -> Result<Route, String> {
    let named = |p: &Path, from_journal: bool| -> Result<Route, String> {
        Ok(Route::Named {
            path: p.to_path_buf(),
            bundle: Box::new(named_bundle(p)?),
            from_journal,
        })
    };
    let where_ = store.path().display().to_string();
    match (journal, choice) {
        (Some(j), BackupChoice::Fresh) => Err(format!(
            "an unfinished {} is recorded in {where_} (from {}): the radio may hold a half-written image, and a backup \
             of it now is not a backup. {}",
            j.kind,
            j.created,
            if j.kind == "write" && j.image_sha256 == image_sha {
                format!(
                    "Run the same write again without --backup: the journal's backup ({}) stands",
                    j.bundle_path.display()
                )
            } else {
                "Name an existing backup with --use-backup BUNDLE".to_string()
            }
        )),
        (_, BackupChoice::Use(p)) => named(p, false),
        (Some(j), BackupChoice::Neither) if j.kind == "write" && j.image_sha256 == image_sha => {
            named(&j.bundle_path, true)
        }
        (Some(j), BackupChoice::Neither) => Err(format!(
            "an unfinished {} of another image is recorded in {where_} (from {}): finish it (run it again), or name \
             an existing backup with --use-backup BUNDLE",
            j.kind, j.created
        )),
        (None, BackupChoice::Fresh) if entry == Entry::BootRom => Err(
            "the radio is reached through its boot ROM (recovery), so it may hold a half-written image, and a backup \
             of it now is not a backup; with no journal of the interrupted write, name an existing backup with \
             --use-backup BUNDLE"
                .to_string(),
        ),
        (None, BackupChoice::Fresh) => Ok(Route::Fresh),
        (None, BackupChoice::Neither) => Err(
            "no backup: a flash write needs a complete backup of this radio made now (--backup) or a typed override \
             naming an existing backup bundle (--use-backup BUNDLE)"
                .to_string(),
        ),
    }
}

/// Back up now and save it; `Err` when the calibration is not found (the bundle saved all the same, and named).
fn fresh_backup(
    link: &mut StubLink<'_>,
    data_flash: bool,
    env: &FlashEnv,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(PathBuf, Vec<u8>, Calibration), Box<Flashed>> {
    let _ = writeln!(
        err,
        "backup: reading the program flash (1 MB) and the calibration area{}",
        if data_flash {
            " and the whole data flash"
        } else {
            ""
        }
    );
    let b = match ops::backup(link, &BackupOpts { data_flash }) {
        Ok(b) => b,
        Err(e) => return Err(Box::new(refused(err, &format!("the backup failed: {e}")))),
    };
    let path = match ops::save_bundle(&env.backups(), &b) {
        Ok(p) => p,
        Err(e) => {
            return Err(Box::new(refused(
                err,
                &format!("the backup could not be saved: {e}"),
            )));
        }
    };
    let _ = writeln!(out, "backup saved: {}", path.display());
    let cal = b.calibration();
    let pm = b
        .part(&dm32_flash::bundle::What::Progmem)
        .expect("a backup holds the program memory")
        .data
        .clone();
    Ok((path, pm, cal))
}

fn calibration_line(cal: &Calibration) -> String {
    match cal {
        Calibration::Found { addr, .. } => {
            format!("calibration: found (page id 2) at data flash 0x{addr:06X}")
        }
        Calibration::Fallback(_) => {
            "calibration: FALLBACK only (the decoded copy at 0x710000; the factory page with id \
             2 was not found)"
                .into()
        }
        Calibration::Missing => {
            "calibration: MISSING (neither the factory page nor the fallback copy was found)".into()
        }
    }
}

/// The stub's restart (it consumes the link, freeing the transport for [`finish`]).
fn restart(link: StubLink<'_>, err: &mut dyn Write) {
    let _ = writeln!(err, "restarting the radio, then asking it what it runs");
    if let Err(e) = link.restart() {
        let _ = writeln!(err, "the restart did not go through ({e})");
    }
}

/// After [`restart`]: the radio's answer, the result's exit code and what it said.
fn finish(
    t: &mut dyn Transport,
    git: Option<&str>,
    env: &FlashEnv,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> (i32, After) {
    let after = ops::verify_after_restart(t, git, &env.restart);
    (say_after(&after, out, err), after)
}

fn say_after(after: &After, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    match after {
        After::Silent => {
            let _ = writeln!(err, "{POWER_CYCLE}");
            EXIT_NOT_CONFIRMED_AFTER
        }
        After::Answered {
            identity,
            git,
            codec,
        } => {
            let _ = writeln!(
                out,
                "the radio answers: git={git}, codec={}",
                codec.as_deref().unwrap_or("(not reported)")
            );
            let _ = writeln!(out, "{identity}");
            if !ops::codec_present(codec.as_deref()) {
                let _ = writeln!(
                    err,
                    "the radio reports no codec (codec={}): DMR voice will not work",
                    codec.as_deref().unwrap_or("not reported")
                );
            }
            if after.is_success() {
                let _ = writeln!(
                    out,
                    "done: written, verified byte for byte, the radio runs the image with its codec"
                );
                0
            } else {
                let _ = writeln!(
                    err,
                    "written and verified byte for byte, but not confirmed after the restart (see above)"
                );
                EXIT_NOT_CONFIRMED_AFTER
            }
        }
    }
}

fn progress_line(err: &mut dyn Write, p: Progress) {
    let a = map::PROG_BASE + p.addr;
    let _ = if p.attempt == 0 {
        writeln!(
            err,
            "write: {}/{} sectors written; verifying",
            p.done, p.total
        )
    } else if p.attempt == 1 {
        writeln!(err, "write: sector 0x{a:08X} ({}/{})", p.done + 1, p.total)
    } else {
        writeln!(
            err,
            "write: sector 0x{a:08X} read back wrong, writing it again ({} of {})",
            p.attempt,
            ops::ATTEMPTS
        )
    };
}

/// An empty plan's sums matched the whole target: a journal of this same write or restore is done, and removed.
fn finished(
    journal: Option<&Journal>,
    kind: &str,
    sha: &str,
    store: &JournalStore,
    err: &mut dyn Write,
) -> Result<(), i32> {
    if journal.is_some_and(|j| j.kind == kind && j.image_sha256 == sha) {
        if let Err(e) = store.clear() {
            let _ = writeln!(err, "the flash journal could not be removed: {e}");
            return Err(EXIT_WRITE_FAILED);
        }
        let _ = writeln!(
            err,
            "the interrupted {kind} recorded in the journal is complete"
        );
    }
    Ok(())
}

fn write_failed(e: &ops::WriteError, store: &JournalStore, err: &mut dyn Write) -> Flashed {
    let _ = writeln!(err, "the write failed: {e}");
    let _ = writeln!(
        err,
        "the radio may hold a half-written image; {} records it. Run the same command again (it writes only what \
         differs). If the radio no longer answers: switch it off, keep the cable in, start the recovery through the \
         boot ROM, then switch it on",
        store.path().display()
    );
    Flashed::code(EXIT_WRITE_FAILED)
}

// --- the commands ---

/// `flash backup`: the program flash and calibration (and the data flash if asked), saved under `DATA/backups/`; then
/// the radio restarted. Reads only: no permit.
pub fn run_flash_backup<T: Transport + Simulated>(
    t: &mut T,
    req: &FlashBackupRequest,
    env: &FlashEnv,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Flashed {
    if simulator_only::<T>(err).is_none() {
        return Flashed::code(EXIT_USAGE);
    }
    match env.journal().load() {
        Ok(Some(j)) => {
            let _ = writeln!(
                err,
                "warning: an unfinished {} is recorded ({}): the radio may hold a half-written image, so this backup \
                 may be of one; it never satisfies the backup gate of that write's recovery",
                j.kind,
                env.journal().path().display()
            );
        }
        Ok(None) => {}
        Err(e) => return refused(err, &e.to_string()),
    }
    let mut link = match connect(t, req.entry, env, err) {
        Ok(l) => l,
        Err(f) => return *f,
    };
    let (path, _, cal) = match fresh_backup(&mut link, req.data_flash, env, out, err) {
        Ok(x) => x,
        Err(f) => {
            leave(link, err);
            return *f;
        }
    };
    let _ = writeln!(out, "{}", calibration_line(&cal));
    if !matches!(cal, Calibration::Found { .. }) {
        let _ = writeln!(
            err,
            "this backup does not satisfy the backup gate by itself: a write with it needs the typed override \
             (--use-backup {})",
            path.display()
        );
    }
    leave(link, err);
    Flashed {
        code: 0,
        bundle: Some(path),
        ..Flashed::default()
    }
}

/// `flash write` (and its recovery, `entry: BootRom` with the journal): the gates, the write, the verify, the restart
/// and the identity check. See the module docs.
pub fn run_flash_write<T: Transport + Simulated>(
    t: &mut T,
    req: &FlashWriteRequest,
    env: &FlashEnv,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Flashed {
    // --- before anything is sent ---
    let Some(sim) = simulator_only::<T>(err) else {
        return Flashed::code(EXIT_USAGE);
    };
    if let Err(c) = check_scripted::<T>(
        req.expect_plan.as_deref(),
        req.yes,
        req.dry_run,
        req.allow_scripted,
        err,
    ) {
        return Flashed::code(c);
    }
    let image: CheckedImage = match check_image(&req.image, req.manifest.as_ref()) {
        Ok(i) => i,
        Err(e) => return refused(err, &format!("the image: {e}")),
    };
    let image_ok = ImageChecked;
    let image_sha = sha_hex(&image.bytes);
    let store = env.journal();
    let journal = match store.load() {
        Ok(j) => j,
        Err(e) => return refused(err, &e.to_string()),
    };
    let route = match route_write(journal.as_ref(), &store, &image_sha, &req.backup, req.entry) {
        Ok(r) => r,
        Err(why) => return refused(err, &why),
    };

    // --- the loader ---
    let mut link = match connect(&mut *t, req.entry, env, err) {
        Ok(l) => l,
        Err(f) => return *f,
    };
    let uid = link.origin().chip_uid.as_ref().map(ops::uid_string);
    macro_rules! stop {
        ($f:expr) => {{
            let f = $f;
            leave(link, err);
            return f;
        }};
    }
    if let (Some(j), Some(u)) = (&journal, &uid)
        && let Some(ju) = &j.chip_uid
        && ju != u
    {
        stop!(refused(
            err,
            &format!(
                "the unfinished {} recorded in {} was to another radio (chip UID {ju}; this one is {u})",
                j.kind,
                store.path().display()
            )
        ));
    }
    let mut lines = vec![format!(
        "radio: {} through {}, chip UID {}",
        map::BOARD_NAME,
        entry_name(req.entry),
        uid.as_deref()
            .unwrap_or("unknown (the boot ROM path has none)")
    )];
    lines.push(format!(
        "image: {} bytes, SHA-256 {image_sha} ({}), board string checked",
        image.bytes.len(),
        image.manifest_source.label()
    ));

    // --- the backup gate ---
    let mut override_name = None;
    let (backed_up, fresh_pm) = match route {
        Route::Fresh => match fresh_backup(&mut link, req.data_flash, env, out, err) {
            Err(f) => stop!(*f),
            Ok((path, pm, cal)) => {
                let line = calibration_line(&cal);
                let _ = writeln!(out, "{line}");
                if !matches!(cal, Calibration::Found { .. }) {
                    stop!(Flashed {
                        bundle: Some(path.clone()),
                        ..refused(
                            err,
                            &format!(
                                "the backup is not complete ({line}). It is saved as {}; to go on with it anyway, run \
                                 again with the typed override --use-backup {}",
                                path.display(),
                                path.display()
                            )
                        )
                    });
                }
                lines.push(format!("backup: made now, {}", path.display()));
                (BackedUp { path }, Some(pm))
            }
        },
        Route::Named {
            path,
            bundle,
            from_journal,
        } => {
            if let (Some(bu), Some(u)) = (&bundle.meta.radio.chip, &uid)
                && bu != u
            {
                stop!(refused(
                    err,
                    &format!(
                        "the backup {} is of another radio (chip UID {bu}; this one is {u})",
                        path.display()
                    )
                ));
            }
            if from_journal {
                lines.push(format!(
                    "backup: {} (from the journal of the interrupted write)",
                    path.display()
                ));
            } else {
                lines.push(format!(
                    "backup: {} (typed override: no backup is made now; {})",
                    path.display(),
                    calibration_line(&bundle.calibration())
                ));
                override_name = Some(name_of(&path));
            }
            (BackedUp { path }, None)
        }
    };

    // --- the codec slot and the plan ---
    let slot = match fresh_pm {
        Some(pm) => pm[SLOT_OFF as usize..].to_vec(),
        None => match ops::read_slot(&mut link) {
            Ok(s) => s,
            Err(e) => stop!(refused(err, &format!("reading the codec slot: {e}"))),
        },
    };
    let span = plan::target_of_image(&image).len() / SECTOR;
    let have = match ops::sums_over(&mut link, APP_OFF, span) {
        Ok(h) => h,
        Err(e) => stop!(refused(err, &format!("the radio's sector sums: {e}"))),
    };
    let plan = match plan::plan_write(&have, &image, &slot) {
        Ok(p) => p,
        Err(e) => stop!(refused(err, &e.to_string())),
    };
    let slot_kept = SlotKept;
    lines.push("codec slot: valid, kept (not written)".into());
    print_plan(&plan, &lines, out);
    let shown = PlanShown {
        hash: plan.hash.clone(),
        sectors: plan.sectors.len(),
    };
    let with = |f: Flashed| Flashed {
        plan: Some(shown.clone()),
        bundle: Some(backed_up.path.clone()),
        ..f
    };
    if let Some(want) = &req.expect_plan
        && !want.eq_ignore_ascii_case(&plan.hash)
    {
        stop!(with(refused(
            err,
            &format!(
                "the plan's hash is {}, not the expected {want}: the radio or the image changed since the dry run",
                plan.hash
            )
        )));
    }
    if req.dry_run {
        let _ = writeln!(out, "dry run: nothing was written");
        stop!(with(Flashed::code(0)));
    }
    if plan.is_empty() {
        let _ = writeln!(out, "the radio already holds this image: nothing to write");
        // the sums just read cover the whole target: an interrupted write of this image is finished
        if let Err(c) = finished(journal.as_ref(), "write", &image_sha, &store, err) {
            stop!(with(Flashed::code(c)));
        }
        restart(link, err);
        let (code, after) = finish(t, plan.git.as_deref(), env, out, err);
        return with(Flashed {
            code,
            after: Some(after),
            ..Flashed::default()
        });
    }

    // --- confirmation ---
    let n = plan.sectors.len();
    if !req.yes {
        let _ = writeln!(
            err,
            "plan hash {}: {n} sectors on the {}",
            plan.hash,
            map::BOARD_NAME
        );
        if let Some(name) = &override_name
            && let Err(c) = ask(
                confirm,
                out,
                err,
                &format!("use {name}"),
                "the backup gate's override: that bundle stands for a backup made now",
            )
        {
            stop!(with(Flashed::code(c)));
        }
        if let Err(c) = ask(
            confirm,
            out,
            err,
            &format!("write {n}"),
            &format!("{n} = the number of sectors"),
        ) {
            stop!(with(Flashed::code(c)));
        }
    }
    match ops::sums_over(&mut link, APP_OFF, span) {
        Ok(again) if again == have => {}
        Ok(_) => stop!(with(refused(
            err,
            "the radio's flash changed since the plan was made; run the write again"
        ))),
        Err(e) => stop!(with(refused(err, &format!("the radio's sector sums: {e}")))),
    }
    let planned = Planned;
    let confirmed = Confirmed;

    // --- every gate passed ---
    let p = permit(&sim, &image_ok, &backed_up, &slot_kept, &planned, confirmed);
    let w = match StubWriter::new(&mut link, p) {
        Ok(w) => w,
        Err(e) => stop!(with(refused(err, &format!("the loader cannot write: {e}")))),
    };
    let entry = Journal::new_write(
        image_sha,
        plan.hash.clone(),
        backed_up.path.clone(),
        uid.clone(),
    );
    let r = ops::write(w, &plan, &store, &entry, &mut |p| progress_line(err, p));
    let report = match r {
        Ok(r) => r,
        Err(e) => return with(write_failed(&e, &store, err)),
    };
    let _ = writeln!(
        out,
        "written {} sectors ({} rewritten after a wrong read-back), {} already right; verified all {} byte for byte; \
         bootloader unchanged (SHA-256 {})",
        report.written.len(),
        report.rewrites,
        report.same,
        report.verified,
        report.bootloader_sha256
    );
    restart(link, err);
    let (code, after) = finish(t, plan.git.as_deref(), env, out, err);
    with(Flashed {
        code,
        report: Some(report),
        after: Some(after),
        ..Flashed::default()
    })
}

/// `flash restore`: a backup's application area and codec slot put back (never the bootloader), and its recovery.
/// See the module docs for which radio it may go to.
pub fn run_flash_restore<T: Transport + Simulated>(
    t: &mut T,
    req: &FlashRestoreRequest,
    env: &FlashEnv,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Flashed {
    let Some(sim) = simulator_only::<T>(err) else {
        return Flashed::code(EXIT_USAGE);
    };
    if let Err(c) = check_scripted::<T>(
        req.expect_plan.as_deref(),
        req.yes,
        req.dry_run,
        req.allow_scripted,
        err,
    ) {
        return Flashed::code(c);
    }
    let bundle = match open_bundle(&req.bundle) {
        Ok(b) => b,
        Err(e) => return refused(err, &format!("the backup {}: {e}", req.bundle.display())),
    };
    if let Err(e) = plan::restore_target(&bundle) {
        return refused(err, &format!("the backup {}: {e}", req.bundle.display()));
    }
    let pm = &bundle
        .part(&dm32_flash::bundle::What::Progmem)
        .expect("restore_target found it")
        .data;
    let pm_sha = sha_hex(pm);
    let model = plan::bootloader_model(pm);
    if let Some((_, name)) = map::OTHER_BOARDS
        .iter()
        .find(|(id, _)| *id == bundle.meta.radio.board)
    {
        return refused(
            err,
            &format!("the backup is of a {name}, not a {}", map::BOARD_NAME),
        );
    }
    let store = env.journal();
    let journal = match store.load() {
        Ok(j) => j,
        Err(e) => return refused(err, &e.to_string()),
    };
    if req.backup_first {
        if let Some(j) = &journal {
            return refused(
                err,
                &format!(
                    "an unfinished {} is recorded in {}: the radio may hold a half-written image, and a backup of it \
                     now is not a backup; run the restore without --backup (the bundle restored stands)",
                    j.kind,
                    store.path().display()
                ),
            );
        }
        if req.entry == Entry::BootRom {
            return refused(
                err,
                "the radio is reached through its boot ROM (recovery), so it may hold a half-written image, and a \
                 backup of it now is not a backup; run the restore without --backup",
            );
        }
    }
    if req.yes && !req.dry_run && bundle.meta.radio.chip.is_none() && !req.accept_unproven {
        // decided before the port is used when the bundle alone settles it; a UID-less connection is checked below
        let _ = writeln!(
            err,
            "this backup carries no chip UID, so it can't prove it came from this radio: --yes needs \
             --accept-unproven too (or run without --yes and type the confirmation). Nothing was sent"
        );
        return Flashed::code(EXIT_USAGE);
    }

    let mut link = match connect(&mut *t, req.entry, env, err) {
        Ok(l) => l,
        Err(f) => return *f,
    };
    macro_rules! stop {
        ($f:expr) => {{
            let f = $f;
            leave(link, err);
            return f;
        }};
    }
    let uid = link.origin().chip_uid.as_ref().map(ops::uid_string);
    let proven = match (&bundle.meta.radio.chip, &uid) {
        (Some(b), Some(u)) if b == u => true,
        (Some(b), Some(u)) => stop!(refused(
            err,
            &format!(
                "the backup {} is of another radio (chip UID {b}; this one is {u})",
                req.bundle.display()
            )
        )),
        _ => false,
    };
    if !proven && model != Some(map::BOARD_ID) {
        stop!(refused(
            err,
            &format!(
                "the backup can't prove it came from this radio (no chip UID to compare), and its bootloader does not \
                 carry the {} loader's ID ({})",
                map::BOARD_NAME,
                String::from_utf8_lossy(plan::BOOTLOADER_ID)
            )
        ));
    }
    if !proven && req.yes && !req.dry_run && !req.accept_unproven {
        stop!({
            let _ = writeln!(
                err,
                "the connection has no chip UID (the boot ROM path), so the backup can't prove it came from this \
                 radio: --yes needs --accept-unproven too. Nothing was written"
            );
            Flashed::code(EXIT_USAGE)
        });
    }
    let restore_ok = RestoreChecked;
    if let (Some(j), Some(u)) = (&journal, &uid)
        && let Some(ju) = &j.chip_uid
        && ju != u
    {
        stop!(refused(
            err,
            &format!(
                "the unfinished {} recorded in {} was to another radio (chip UID {ju}; this one is {u})",
                j.kind,
                store.path().display()
            )
        ));
    }
    let mut lines = vec![
        format!(
            "radio: {} through {}, chip UID {}",
            map::BOARD_NAME,
            entry_name(req.entry),
            uid.as_deref()
                .unwrap_or("unknown (the boot ROM path has none)")
        ),
        format!(
            "restore: {} (made {}, {}), program memory SHA-256 {pm_sha}: the application area and the codec slot, \
             never the bootloader",
            req.bundle.display(),
            bundle.meta.created,
            bundle.meta.tool.site
        ),
    ];
    if proven {
        lines.push("which radio: the backup's chip UID is this radio's".into());
    } else {
        lines.push(
            "which radio: NOT PROVEN. The backup or the connection has no chip UID, so the backup can't prove it came \
             from this radio; its bootloader names a DM-32UV. Calibration is never written: the worst case is another \
             DM-32's application on this radio"
                .into(),
        );
    }
    let backed_up = if req.backup_first {
        match fresh_backup(&mut link, false, env, out, err) {
            Err(f) => stop!(*f),
            Ok((path, _, cal)) => {
                let line = calibration_line(&cal);
                if !matches!(cal, Calibration::Found { .. }) {
                    stop!(Flashed {
                        bundle: Some(path.clone()),
                        ..refused(
                            err,
                            &format!(
                                "the backup made now is not complete ({line}); it is saved as {}; run the restore \
                                 without --backup to go on with the bundle restored standing for it",
                                path.display()
                            )
                        )
                    });
                }
                lines.push(format!("backup: made now, {}", path.display()));
                BackedUp { path }
            }
        }
    } else {
        lines.push(format!(
            "backup: the bundle restored ({}) stands for one",
            name_of(&req.bundle)
        ));
        BackedUp {
            path: req.bundle.clone(),
        }
    };
    let span = (plan::PROG_LEN - APP_OFF) as usize / SECTOR;
    let have = match ops::sums_over(&mut link, APP_OFF, span) {
        Ok(h) => h,
        Err(e) => stop!(refused(err, &format!("the radio's sector sums: {e}"))),
    };
    let plan = match plan::plan_restore(&bundle, &have) {
        Ok(p) => p,
        Err(e) => stop!(refused(err, &e.to_string())),
    };
    print_plan(&plan, &lines, out);
    let shown = PlanShown {
        hash: plan.hash.clone(),
        sectors: plan.sectors.len(),
    };
    let with = |f: Flashed| Flashed {
        plan: Some(shown.clone()),
        bundle: Some(backed_up.path.clone()),
        ..f
    };
    if let Some(want) = &req.expect_plan
        && !want.eq_ignore_ascii_case(&plan.hash)
    {
        stop!(with(refused(
            err,
            &format!(
                "the plan's hash is {}, not the expected {want}: the radio or the backup changed since the dry run",
                plan.hash
            )
        )));
    }
    if req.dry_run {
        let _ = writeln!(out, "dry run: nothing was written");
        stop!(with(Flashed::code(0)));
    }
    if plan.is_empty() {
        let _ = writeln!(
            out,
            "the radio already holds this backup's application and slot: nothing to write"
        );
        if let Err(c) = finished(journal.as_ref(), "restore", &pm_sha, &store, err) {
            stop!(with(Flashed::code(c)));
        }
        restart(link, err);
        let (code, after) = finish(t, plan.git.as_deref(), env, out, err);
        return with(Flashed {
            code,
            after: Some(after),
            ..Flashed::default()
        });
    }
    let n = plan.sectors.len();
    if !req.yes {
        let _ = writeln!(
            err,
            "plan hash {}: restore {n} sectors on the {}",
            plan.hash,
            map::BOARD_NAME
        );
        if !proven
            && let Err(c) = ask(
                confirm,
                out,
                err,
                &format!("restore {}", name_of(&req.bundle)),
                "this backup can't prove it came from this radio",
            )
        {
            stop!(with(Flashed::code(c)));
        }
        if let Err(c) = ask(
            confirm,
            out,
            err,
            &format!("write {n}"),
            &format!("{n} = the number of sectors"),
        ) {
            stop!(with(Flashed::code(c)));
        }
    }
    match ops::sums_over(&mut link, APP_OFF, span) {
        Ok(again) if again == have => {}
        Ok(_) => stop!(with(refused(
            err,
            "the radio's flash changed since the plan was made; run the restore again"
        ))),
        Err(e) => stop!(with(refused(err, &format!("the radio's sector sums: {e}")))),
    }
    let planned = Planned;
    let confirmed = Confirmed;

    let p = permit_restore(&sim, &restore_ok, &backed_up, &planned, confirmed);
    let w = match StubWriter::new(&mut link, p) {
        Ok(w) => w,
        Err(e) => stop!(with(refused(err, &format!("the loader cannot write: {e}")))),
    };
    let entry = Journal::new_restore(
        pm_sha,
        plan.hash.clone(),
        backed_up.path.clone(),
        uid.clone(),
    );
    let r = ops::write(w, &plan, &store, &entry, &mut |p| progress_line(err, p));
    let report = match r {
        Ok(r) => r,
        Err(e) => return with(write_failed(&e, &store, err)),
    };
    let _ = writeln!(
        out,
        "restored {} sectors ({} rewritten after a wrong read-back), {} already right; verified all {} byte for \
         byte; bootloader unchanged (SHA-256 {})",
        report.written.len(),
        report.rewrites,
        report.same,
        report.verified,
        report.bootloader_sha256
    );
    restart(link, err);
    let (code, after) = finish(t, plan.git.as_deref(), env, out, err);
    with(Flashed {
        code,
        report: Some(report),
        after: Some(after),
        ..Flashed::default()
    })
}

/// `flash verify`: after a power cycle, what the radio runs against `image` (its git string) and its codec. The flash
/// contents were verified before the restart; this checks the rest of the success rule.
pub fn run_flash_verify<T: Transport + Simulated>(
    t: &mut T,
    image: &[u8],
    manifest: Option<&Manifest>,
    env: &FlashEnv,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Flashed {
    if simulator_only::<T>(err).is_none() {
        return Flashed::code(EXIT_USAGE);
    }
    let image = match check_image(image, manifest) {
        Ok(i) => i,
        Err(e) => return refused(err, &format!("the image: {e}")),
    };
    let timing = RestartTiming {
        probe_for: env.restart.boot_wait + env.restart.probe_for,
        ..env.restart
    };
    let after = ops::probe(t, image.git.as_deref(), &timing);
    let code = say_after(&after, out, err);
    Flashed {
        code,
        after: Some(after),
        ..Flashed::default()
    }
}
