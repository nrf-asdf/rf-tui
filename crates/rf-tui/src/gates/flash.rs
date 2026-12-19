//! The flash gates (stage 6, design 5.6-5.8 and 6): backup, write, restore and recovery of the DM-32UV's program flash,
//! and the one place a [`FlashPermit`] is minted. A child of the gate module, so it shares stage 4's flag rules
//! (`check_scripted`: `--expect-plan`'s shape, `--yes` on a real port only with `RFTUI_ALLOW_SCRIPTED_WRITE=1` and
//! `--expect-plan`), its exit codes and its typed `write N` confirmation.
//!
//! # Gate 0: the port (stage 7a)
//!
//! Every function here takes gate 0's answer ([`Gate0`], decided by [`super::real_port::real_port_decision`]):
//!
//! - [`Gate0::Simulator`]: the transport must be the simulated radio ([`Simulated`]); another is refused with exit 2
//!   and [`NOT_THE_SIMULATOR`] before anything is sent.
//! - [`Gate0::RealChecked`]: a real port whose cable (USB ID) and read-only identify passed. A real port is opened only
//!   by [`open_real_port`], which runs that decision and only then mints the [`StubPortPermit`] that takes the
//!   read-only guard off for the stub link (`dm32-flash`'s `handoff.rs`: the `DL_STUB` frames are not reads). With
//!   `recovery_only` (nothing answered identify, or `flash recover` whatever it heard) the loader is reached only by
//!   attaching to one left running (and, for `flash recover`, through the boot ROM); never through the debug link. No
//!   loader answering is refused with [`NOTHING_ANSWERED`], no loader sent. A radio identify could not place is never
//!   backed up as a backup: a backup taken then is marked `taken_during_recovery`, and `--backup` is refused.
//!
//! A real port uses the real timings ([`FlashEnv::new`]); the CLI's simulator its short ones.
//!
//! # The write gates, in order
//!
//! 0. **The port** (above), and the scripted-write flags.
//! 1. **The image** (`check_image`: manifest, size, board string, stock magic): before anything is sent, so a refused
//!    image sends no frame at all.
//!
//!    1b. **The migration check** (R3, spec G2, rulings 8.1 and 8.2), after the backup gate's route is decided and
//!    before the loader: when the image's family (`compat::firmware_family`; for a restore, the bundle's recorded firmware)
//!    and the radio's ([`FlashEnv::radio_family`]) are both known and differ, whatever the entry (the radio's family is
//!    known only when its firmware answered identify, and that firmware answers a codeplug read: on the boot ROM path,
//!    `flash recover` of a healthy radio, the read comes before the boot ROM's prompts; R3 final review, ruling R8), the
//!    radio's codeplug is read into memory (no file) and checked as R2's codeplug write checks a file:
//!    `cross_check(codeplug, Some(radio family), to = image family)` (a codeplug already made for the image's family
//!    gets no check). A read that fails refuses (exit 3, no loader sent). Class (a) hits (channels
//!    that may transmit in the clear once the radio runs the image's family) need `--accept-clear-transmit` or, in the
//!    TUI (`clear_by_typing`), the typed `clear N`; otherwise refused (exit 3, no loader sent, no backup). A dry run
//!    never refuses on them: it lists them and says what the write will need. The hits accepted (on a dry run, those
//!    listed) are bound into the plan hash ([`super::accepted_hash`] over the flash plan's), so `--expect-plan` from a
//!    dry run binds the set; with none the hash is the plain one. Unknown on either side: R23's warning only.
//!    The codeplug can't be read when the radio's family is unknown (identify heard no firmware: a loader left running,
//!    or a silent radio for `flash recover`) or a loader left running answers the probe before the read (ruling R4: an
//!    earlier run of the command checked it). Then a dry run's record ([`pending`], rulings R9 and R12: a dry run that
//!    listed class (a) hits records them for the radio's chip UID and the target family, not the image, in case its
//!    restart fails and leaves the loader running) of the same target family, this radio's or one of unknown radio,
//!    must be accepted as the hits themselves (refused otherwise, exit 3, nothing sent past the probe); with no record,
//!    as before; an unreadable record file refuses a write, naming it. Every matching record is shown, N is the sum of
//!    their hits. Completion never clears a record (ruling R14): a write drops exactly the records it showed and had
//!    accepted, by id (ruling R15), and one that read and checked this radio's codeplug the records with the connected
//!    UID (none when it has no UID).
//! 2. **The journal and the backup gate's route**, before anything is sent. A journal holding a recorded failure (a
//!    changed bootloader) refuses everything until a person removes it. With no journal: a backup made now
//!    (`--backup`, not through the boot ROM nor on a radio gate 0's identify could not place, either of which may be
//!    half-written) or a typed override naming an existing bundle (`--use-backup BUNDLE`), else refused. With a journal of this same image (an interrupted write): the
//!    journal's bundle (or a named one); a fresh backup is refused, because a backup of a half-written radio is never
//!    a backup. With a journal of anything else: only a named bundle. A named bundle must open, hold a whole program
//!    memory whose bootloader names a DM-32UV, not name another board, and not be marked `taken_during_recovery`
//!    (`flash backup` marks what it takes while a journal is recorded, through the boot ROM, or on a radio gate 0
//!    could not place).
//! 3. **The loader**: the hand-off, CONFIG and its echo, the chips' IDs. On the debug-link path a loader left running
//!    (a write that failed with the radio still powered) is met first, as `stub.js` attach does (a quiet line, one
//!    HELLO); the boot ROM path (`flash recover`, `flash backup --via-rom`) gives the operator's two prompts on stderr
//!    (`dm32_flash::handoff::SWITCH_OFF`, then `SWITCH_ON`). On a real port the operator presses Enter between them,
//!    read from the same reader as the typed confirmation, once the radio is off (a running radio's line is already
//!    quiet, so it can't show that); a reader with no line (piped stdin) is no terminal and refuses, exit 3, with
//!    no loader sent. The simulator goes on once the line is quiet. Then the greeting is waited for up to
//!    `Timing::rom_wait` (120 s), the time left every 10 s when `FlashEnv::rom_countdown`; slow cable mode when
//!    `Timing::rom_repeat` is set (`--slow-cable`), its answers only after the second prompt.
//!    The hand-off runs out of macOS's background state (`crate::timers::Foreground`); in slow cable mode the host's
//!    timers are measured first (`FlashEnv::timer_probe`) and a 2 ms wait over `crate::timers::COARSE` refuses, exit 3,
//!    before the prompts and before any loader byte: the answers could not meet the ROM's 48 ms window.
//!    From here every refusal restarts the radio (the loader parked its codec).
//! 4. **Which radio**: a journal's or a named bundle's chip UID against the connection's, when both have one; a typed
//!    override's bootloader (its recorded SHA-256, else that of its program memory's first 0xC000 bytes) against the
//!    radio's.
//! 5. **The backup**, when made now: program flash and calibration, saved (mode 0600, never overwritten) under
//!    `DATA/radios/<UID>/backups/` (the UID the loader hand-off reported; none: `DATA/unsorted/backups/`);
//!    calibration found, or refused (fallback only, or missing: the bundle is saved and the refusal names it, for
//!    `--use-backup`).
//! 6. **The codec slot** kept: the radio's slot must pass `parse_slot`, or the write is refused (no DMR voice after).
//! 7. **The plan**: the radio's sums over the image's sectors, only the differing ones, 0x0300C000 last; shown with its
//!    hash, which covers the chip UID (none on the boot ROM path, which therefore needs a dry run of its own).
//!    `--expect-plan` must match it; `--dry-run` stops here.
//! 8. **Confirmation**: `use NAME` for a named override, then `write N` (N the sector count); `--yes` stands for both
//!    (on the simulator, or with `RFTUI_ALLOW_SCRIPTED_WRITE=1` and `--expect-plan`). Then the radio's sums again: a
//!    change since the plan refuses.
//!
//! Only then is the permit minted and the [`StubWriter`] built. [`dm32_flash::ops::write`] keeps the journal, verifies
//! every sector and the bootloader; then the stub restarts the radio and VERSION is checked (design 5.7: success is
//! the full verify, `git=` the image's own git string, and a codec present).
//!
//! A restore ([`run_flash_restore`]) is the same with a backup's application area and slot as the target, and the
//! same backup gate: outside a recovery it needs a backup made now (`--backup`, its calibration checked as for a
//! write) or the typed override `--use-backup BUNDLE` (`use NAME`). Only on a recovery (a journal recorded, or the boot
//! ROM) does the bundle being restored stand for the backup. The chip UID decides which radio it is: the same UID
//! passes, another refuses, and a bundle or connection without one (the web flasher's bundles, the boot ROM path)
//! needs the bootloader-model check, the radio's bootloader equal to the bundle's, and a typed `restore NAME` saying
//! the bundle can't prove it came from this radio (`--accept-unproven` with `--yes`). A bundle marked
//! `taken_during_recovery` is never restored, nor one whose application area carries neither the RadioFoundry nor the
//! OpenDigitalRadio mark (`c7000.js` `analyze`): restore to stock is a later stage (design 2).
//!
//! # Recovery and the chip UID
//!
//! On the boot ROM path the connection has no chip UID, so a journal recorded for another radio can't be told from
//! this one's. That is accepted: the boot ROM path is reached only by switching a radio on with the cable in, after a
//! write on this machine left a journal; the recovery re-runs only the journal's own image (its SHA-256), writes only
//! what differs, never the bootloader or the calibration, and verifies byte for byte. The worst case is that radio
//! getting the DM-32 image the journal was installing, with the journal's backup standing for its own. On the debug
//! link the journal's UID is compared and another radio's refuses, naming the file to remove if it is stale.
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
//! 0 written, verified, identity matched and codec present; or nothing sent (a dry run, no confirmation); 2 flags that
//! cannot be met (or gate 0 naming the simulator for a port that is not one); 3 refused before anything was written
//! (a real port's gate 0 among the reasons; a failure before the first sector too: it says nothing was written and
//! restarts the radio); 5 the typed answer was wrong, nothing written; 6 the
//! write or its verify failed after sectors were sent (the journal stays: run it again, which attaches to the
//! loader still running, or recover through the boot ROM);
//! [`EXIT_NOT_CONFIRMED_AFTER`] written and verified (or nothing to write, or a verify), but the radio's answer
//! after the restart is not a success (silent until a power cycle, identity not checked or not matched, no codec).

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use dm32_codeplug::family::Hit;
use dm32_flash::bundle::{Bundle, Calibration, What, open_bundle};
use dm32_flash::handoff::{Entry, QuietPrompt, RadioOff, Refusal, RomPrompt, enter_with};
use dm32_flash::image::{CheckedImage, Manifest, check_image};
use dm32_flash::journal::{Journal, JournalStore};
use dm32_flash::map;
use dm32_flash::ops::{self, After, BackupOpts, Progress, RestartTiming, WriteReport};
use dm32_flash::permit::{FlashGatesPassed, FlashPermit};
use dm32_flash::plan::{self, APP_OFF, SLOT_OFF, WritePlan};
use dm32_flash::stub::{BoardProfile, OpRecord, SECTOR, SectorSum, StubLink, StubWriter, Timing};
use dm32_proto::guard::{MIN_WRITE_GAP, RealPortChecked, StubPort, StubPortPermit};
use dm32_proto::identify::{Firmware, IdentifyError, Link, Timing as IdTiming, identify};
use dm32_proto::ports::list_ports;
use dm32_proto::serial::{SerialTransport, open_readonly};
use dm32_proto::transport::Transport;
use dm32_proto::version::RadioFamily;
use sha2::{Digest, Sha256};

use super::real_port::{
    FlashKind, Gate0, Heard, NOTHING_ANSWERED, PortCheck, cable_check, real_port_decision,
};
use super::{
    Acceptance, EXIT_NOT_CONFIRMED, EXIT_REFUSED, EXIT_USAGE, EXIT_WRITE_FAILED, Simulated,
    accept_class_a, accepted_hash, check_scripted, cross_check_of, plural,
};
use crate::bench;
use crate::codeplug_cmd::{family_title, read_radio_codeplug};
use crate::compat::{FamilyCheck, codeplug_family, cross_family_warning, firmware_family};

mod pending;

/// Written and verified, but what the radio said after the restart is not a success (see the module docs).
pub const EXIT_NOT_CONFIRMED_AFTER: i32 = 7;

/// Said when gate 0 names the simulator and the transport is not the simulated radio.
pub const NOT_THE_SIMULATOR: &str = "gate 0 names the simulated radio, but this port is not the simulator: a real port \
     goes through its own gate (the cable's USB ID and identify). Nothing was sent";

/// Said when the radio did not answer after the restart.
pub const POWER_CYCLE: &str = "the radio does not answer after the restart. The DM-32UV's host link stays silent \
     after the loader's reset (every time, `c7000ui.js:1309`): switch the radio off and on, then check it with \
     `rf-tui flash verify --port PORT IMAGE` (the same port and image). This is not reported as a success";

/// The data dir ([`crate::data_dir::data_dir`]): backups under `radios/<UID>/backups/` and `unsorted/backups/`, the
/// journal at `flash-journal.json`.
pub fn default_data_dir() -> Option<PathBuf> {
    crate::data_dir::data_dir()
}

/// Timings and the data dir: the defaults are the real ones; tests shorten the waits and give a scratch dir.
#[derive(Debug, Clone)]
pub struct FlashEnv {
    pub timing: Timing,
    pub restart: RestartTiming,
    pub data_dir: PathBuf,
    /// On the boot ROM path, print the time left every 10 s (the CLI on a real port, when stderr is a terminal).
    pub rom_countdown: bool,
    /// The firmware git string gate 0's identify heard (a real port), for the bench log.
    pub git: Option<String>,
    /// The family the radio runs, as gate 0's identify (a real port) or the simulator's VERSION told it; `None`: not
    /// known (nothing answered, stock firmware). A write of a firmware for the other family warns (ruling R23).
    pub radio_family: Option<RadioFamily>,
    /// Measures how late this host's short waits run ([`crate::timers::sleep_p95`]), before slow cable mode's answers
    /// are relied on; tests give their own.
    pub timer_probe: fn() -> std::time::Duration,
}

impl FlashEnv {
    /// A real port's: the real timings, and the boot ROM's countdown when stderr is a terminal.
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            timing: Timing::default(),
            restart: RestartTiming::default(),
            data_dir,
            rom_countdown: std::io::IsTerminal::is_terminal(&std::io::stderr()),
            git: None,
            radio_family: None,
            timer_probe: crate::timers::sleep_p95,
        }
    }

    /// Where a bundle of the radio with chip UID `uid` is saved: `radios/<UID>/backups/`, or `unsorted/backups/`
    /// when the connection knew no UID (the boot ROM path; spec §8.1).
    pub fn backups_for(&self, uid: Option<&[u32; 3]>) -> PathBuf {
        match uid {
            Some(u) => crate::data_dir::radio_backups(&self.data_dir, &ops::uid_string(u)),
            None => crate::data_dir::unsorted_backups(&self.data_dir),
        }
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
    /// Neither: only an interrupted run's journal (or, for a restore on a recovery, the bundle restored) satisfies the
    /// gate.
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
    /// `--accept-clear-transmit`: an image of the other family goes on although the migration check found class (a)
    /// hits in the radio's codeplug (channels that may transmit in the clear once it runs the image); they are bound
    /// into the plan hash.
    pub accept_clear_transmit: bool,
    /// Those hits may be accepted by typing `clear N` (N the number of them) instead: the TUI, whose answers come from
    /// its input line. The CLI never sets it.
    pub clear_by_typing: bool,
}

#[derive(Debug, Clone)]
pub struct FlashRestoreRequest {
    pub bundle: PathBuf,
    pub entry: Entry,
    /// The backup gate, as for a write. `Neither` is accepted only on a recovery (a journal recorded, or the boot ROM),
    /// where the bundle restored stands for the backup.
    pub backup: BackupChoice,
    pub dry_run: bool,
    pub yes: bool,
    pub allow_scripted: bool,
    pub expect_plan: Option<String>,
    /// With `--yes`: go on with a bundle that can't prove it came from this radio (stands for the typed
    /// `restore NAME`).
    pub accept_unproven: bool,
    /// As [`FlashWriteRequest::accept_clear_transmit`], for a bundle of the other family.
    pub accept_clear_transmit: bool,
    /// As [`FlashWriteRequest::clear_by_typing`].
    pub clear_by_typing: bool,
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

/// The plan as shown: its hash and size, and the migration check's class (a) hits its hash binds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanShown {
    pub hash: String,
    pub sectors: usize,
    /// The class (a) hits the plan hash binds (module docs, gate 1b): accepted, or on a dry run the ones the write
    /// will need accepted. Empty when none (a same-family install, or no class (a) hit).
    pub accepted: Vec<Hit>,
}

impl Flashed {
    /// An outcome that is only an exit code (a refusal or usage error before any gate ran).
    pub fn code(code: i32) -> Self {
        Self {
            code,
            ..Self::default()
        }
    }
}

// --- the gates' tokens: each built in one place, after its gate passed; all taken by `permit` / `permit_restore` ---

/// Gate 0: the simulated radio, or a real port whose cable and identify passed (`recovery_only`: nothing answered).
struct PortChecked {
    recovery_only: bool,
    /// A real port: its operations are timed into the bench log (the simulator's never are).
    real: bool,
}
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
    _gate0_port: &PortChecked,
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
    _gate0_port: &PortChecked,
    _gate1_bundle: &RestoreChecked,
    _gate5_backed_up: &BackedUp,
    _gate7_planned: &Planned,
    _gate8_confirmed: Confirmed,
) -> FlashPermit {
    FlashPermit::new(Passed { _sealed: () })
}

// --- helpers ---

/// Refuse with `f` after the loader runs: restart the radio (its codec is parked), then return `f`.
macro_rules! stop {
    ($link:expr, $err:expr, $f:expr) => {{
        let f = $f;
        leave($link, $err);
        return f;
    }};
}

/// Gate 0's token from its answer: the simulator only on the simulated radio.
fn port_checked<T: Simulated>(gate0: Gate0, err: &mut dyn Write) -> Option<PortChecked> {
    match gate0 {
        Gate0::Simulator if T::SIMULATED => Some(PortChecked {
            recovery_only: false,
            real: false,
        }),
        Gate0::Simulator => {
            let _ = writeln!(err, "{NOT_THE_SIMULATOR}");
            None
        }
        Gate0::RealChecked { recovery_only } => Some(PortChecked {
            recovery_only,
            real: true,
        }),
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

/// The entry route as the bench log names it.
fn bench_entry(e: Entry) -> &'static str {
    match e {
        Entry::DebugLink => "debug-link",
        Entry::BootRom => "boot-rom",
        Entry::AlreadyRunning => "already-running",
    }
}

/// On a real port, hand the link a bench-log observer (its UID known from the hand-off) and note the time the entry
/// took when it waited on the boot ROM. The simulator's link gets none. Nothing here touches the wire.
fn observe(
    link: &mut StubLink<'_>,
    port: &PortChecked,
    env: &FlashEnv,
    command: &str,
    how: Entry,
    rom: Option<std::time::Duration>,
) {
    if !port.real {
        return;
    }
    link.set_observer(bench::observer(bench::Context {
        path: env.data_dir.join("bench.jsonl"),
        command: command.to_string(),
        entry: bench_entry(how).to_string(),
        uid: link.origin().chip_uid.as_ref().map(ops::uid_string),
        git: env.git.clone(),
    }));
    if let Some(d) = rom {
        link.note(OpRecord {
            op: "ROM-WAIT",
            sectors: 0,
            bytes: 0,
            ms: d.as_millis() as u64,
        });
    }
}

fn entry_name(e: Entry) -> &'static str {
    match e {
        Entry::DebugLink => "the debug link",
        Entry::BootRom => "the boot ROM",
        Entry::AlreadyRunning => "a loader left running",
    }
}

/// The operator on the boot ROM path: the two prompts on stderr, and the time left every 10 s when `countdown`. On a
/// real port (`enter`: the confirmation reader) the operator's Enter after the first prompt says the radio is off; a
/// reader with no line (piped stdin is an empty reader) is no terminal, and refuses.
struct ErrPrompt<'a> {
    err: &'a mut dyn Write,
    countdown: bool,
    enter: Option<&'a mut dyn BufRead>,
}

impl RomPrompt for ErrPrompt<'_> {
    fn radio_off(&mut self) -> RadioOff {
        let Some(confirm) = self.enter.as_deref_mut() else {
            return RadioOff::NotAsked;
        };
        let _ = write!(self.err, "  press Enter once the radio is off: ");
        let _ = self.err.flush();
        let mut line = String::new();
        match confirm.read_line(&mut line) {
            Ok(0) | Err(_) => {
                let _ = writeln!(self.err);
                RadioOff::NoTerminal
            }
            Ok(_) => RadioOff::Confirmed,
        }
    }
    fn say(&mut self, line: &str) {
        let _ = writeln!(self.err, "{line}");
        let _ = self.err.flush();
    }
    fn countdown(&mut self, left: std::time::Duration) {
        if self.countdown {
            let _ = writeln!(
                self.err,
                "  waiting for the radio's boot ROM: {} s left",
                left.as_secs()
            );
            let _ = self.err.flush();
        }
    }
}

/// The loader, configured for the DM-32 (CONFIG, its echo, both chips' IDs).
fn connect<'t>(
    t: &'t mut dyn Transport,
    entry: Entry,
    port: &PortChecked,
    env: &FlashEnv,
    command: &str,
    confirm: &mut dyn BufRead,
    err: &mut dyn Write,
) -> Result<StubLink<'t>, Box<Flashed>> {
    if port.recovery_only && entry == Entry::DebugLink {
        // gate 0 heard nothing on the debug link: only a loader left running may be met (ruling 3), never DL_STUB
        let mut link = match enter_with(
            t,
            Entry::AlreadyRunning,
            env.timing.clone(),
            &mut QuietPrompt,
        ) {
            Ok(l) => l,
            // identify's queries and one HELLO went out: not "nothing was sent"
            Err(e) => {
                let why = match &e.refusal {
                    Refusal::NoAnswer { .. } => NOTHING_ANSWERED.to_string(),
                    Refusal::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => {
                        NOTHING_ANSWERED.to_string()
                    }
                    other => format!("attaching to a loader left running: {other}"),
                };
                return Err(Box::new(refused(
                    err,
                    &format!("{why} (no loader was sent)"),
                )));
            }
        };
        observe(&mut link, port, env, command, Entry::AlreadyRunning, None);
        if let Err(e) = link.config(&BoardProfile::DM32) {
            let f = Box::new(refused(err, &e.to_string()));
            leave(link, err);
            return Err(f);
        }
        return Ok(link);
    }
    // A loader left running (a write that failed with the radio still powered) is met first, as `stub.js` attach does
    // (a quiet line, one HELLO): the debug link spoken to a running stub gets no answer. Asked once to decide, then
    // entered for real (a link found here can't be handed out of this branch and the transport borrowed again below).
    let how = if entry == Entry::DebugLink
        && enter_with(
            &mut *t,
            Entry::AlreadyRunning,
            env.timing.clone(),
            &mut QuietPrompt,
        )
        .is_ok()
    {
        Entry::AlreadyRunning
    } else {
        entry
    };
    // out of macOS's background state for the hand-off (crate::timers); then slow cable mode's answers, which go out on
    // a timer, are relied on only if this host's waits are on time
    let _foreground = (how == Entry::BootRom).then(crate::timers::Foreground::take);
    if how == Entry::BootRom && env.timing.rom_repeat.is_some() {
        let p95 = (env.timer_probe)();
        if p95 > crate::timers::COARSE {
            return Err(Box::new(refused(
                err,
                &format!(
                    "this computer runs rf-tui's timers too late for slow cable mode (a 2 ms wait takes {:.1} ms), so \
                     its answers cannot reach the boot ROM in time. Run rf-tui in a terminal in front on a computer \
                     that is not busy (on macOS not as a background job or under taskpolicy), and try again; the \
                     radio was not asked to switch on",
                    p95.as_secs_f64() * 1000.0
                ),
            )));
        }
    }
    if how == Entry::BootRom {
        let _ = writeln!(
            err,
            "the loader goes through the radio's boot ROM: follow the prompts below; once the radio is to be switched \
             on, its greeting is waited for up to {} s{}",
            env.timing.rom_wait.as_secs(),
            if env.timing.rom_repeat.is_some() {
                "; slow cable mode: the answer goes out ahead of the greeting"
            } else {
                ""
            }
        );
    }
    let started = std::time::Instant::now();
    let entered = {
        let mut prompt = ErrPrompt {
            err: &mut *err,
            countdown: env.rom_countdown,
            // a real port: the operator's Enter says the radio is off (a running radio's line is already quiet)
            enter: port.real.then_some(confirm),
        };
        enter_with(t, how, env.timing.clone(), &mut prompt)
    };
    let mut link = match entered {
        Ok(l) => l,
        Err(e) => return Err(Box::new(refused(err, &e.to_string()))),
    };
    let rom = (how == Entry::BootRom).then(|| started.elapsed());
    observe(&mut link, port, env, command, how, rom);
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
                "the radio is restarting (the loader had parked its DMR codec); wait about 10 s before the next command"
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

fn progmem_of(b: &Bundle) -> &[u8] {
    &b.part(&What::Progmem)
        .expect("checked by restore_target")
        .data
}

/// The bootloader a bundle says it saw: the SHA-256 it recorded, else that of its program memory's first 0xC000
/// bytes (the web flasher records none).
fn bundle_bootloader(b: &Bundle) -> String {
    b.meta
        .radio
        .bootloader_sha256
        .clone()
        .unwrap_or_else(|| sha_hex(&progmem_of(b)[..APP_OFF as usize]))
}

/// A named bundle (override, journal, or the one restored on a recovery): it opens, holds a whole program memory
/// whose bootloader names a DM-32UV, names no other board, and was not taken during a recovery.
fn named_bundle(path: &Path) -> Result<Bundle, String> {
    let b = open_bundle(path).map_err(|e| format!("the backup {}: {e}", path.display()))?;
    check_bundle(&b, path)?;
    Ok(b)
}

fn check_bundle(b: &Bundle, path: &Path) -> Result<(), String> {
    plan::restore_target(b).map_err(|e| format!("the backup {}: {e}", path.display()))?;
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
    if plan::bootloader_model(progmem_of(b)) != Some(map::BOARD_ID) {
        return Err(format!(
            "the backup {}: its bootloader does not carry the {} loader's ID ({}): not a {} program memory",
            path.display(),
            map::BOARD_NAME,
            String::from_utf8_lossy(plan::BOOTLOADER_ID),
            map::BOARD_NAME
        ));
    }
    if b.meta.taken_during_recovery {
        return Err(format!(
            "the backup {} was taken during a recovery (a flash journal was recorded, or the radio was reached through \
             its boot ROM), so it may be of a half-written image: it never satisfies the backup gate and is not \
             restored. Name a backup taken before",
            path.display()
        ));
    }
    Ok(())
}

/// How the backup gate is met.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    /// The typed override naming an existing bundle.
    Override,
    /// The journal of the interrupted write or restore (recovery).
    Journal,
    /// The bundle being restored, on a recovery.
    Restored,
}

/// How the backup gate is met, decided before anything is sent.
enum Route {
    Fresh,
    Named {
        path: PathBuf,
        bundle: Box<Bundle>,
        how: How,
    },
}

/// The backup gate's route (module docs). `kind` and `sha` name what is being put on the radio; `restored` is the
/// bundle a restore writes back (`None` for a write); `unplaced`: gate 0's identify could not place the radio
/// (`recovery_only`), so a backup of it now is not a backup either.
#[allow(clippy::too_many_arguments)]
fn route(
    journal: Option<&Journal>,
    store: &JournalStore,
    kind: &str,
    sha: &str,
    choice: &BackupChoice,
    entry: Entry,
    unplaced: bool,
    restored: Option<&Path>,
) -> Result<Route, String> {
    let named = |p: &Path, how: How| -> Result<Route, String> {
        Ok(Route::Named {
            path: p.to_path_buf(),
            bundle: Box::new(named_bundle(p)?),
            how,
        })
    };
    let where_ = store.path().display().to_string();
    if let Some(f) = journal.and_then(|j| j.failure.as_deref()) {
        return Err(format!(
            "a previous flash recorded a failure in {where_}: {f}. Nothing is flashed until a person has looked at \
             the radio and that run's output, then removed {where_} by hand"
        ));
    }
    let same = journal.filter(|j| j.kind == kind && j.image_sha256 == sha);
    let recovery = journal.is_some() || entry == Entry::BootRom;
    let not_a_backup = |why: String| -> String {
        let remedy = if let Some(j) = same {
            format!(
                "Run it again without --backup: the journal's backup ({}) stands",
                j.bundle_path.display()
            )
        } else if restored.is_some() {
            "Run the restore without --backup: on a recovery the bundle restored stands".to_string()
        } else {
            "Name an existing backup with --use-backup BUNDLE".to_string()
        };
        format!("{why}, and a backup of it now is not a backup. {remedy}")
    };
    match (choice, journal) {
        (BackupChoice::Fresh, Some(j)) => Err(not_a_backup(format!(
            "an unfinished {} is recorded in {where_} (from {}): the radio may hold a half-written image",
            j.kind, j.created
        ))),
        (BackupChoice::Fresh, None) if entry == Entry::BootRom => Err(not_a_backup(
            "the radio is reached through its boot ROM (recovery), so it may hold a half-written image".to_string(),
        )),
        (BackupChoice::Fresh, None) if unplaced => Err(not_a_backup(
            "identify could not place the radio (nothing answered on the debug link, so only a loader left running is \
             attached to): it may hold a half-written image"
                .to_string(),
        )),
        (BackupChoice::Fresh, None) => Ok(Route::Fresh),
        (BackupChoice::Use(p), _) => named(p, How::Override),
        (BackupChoice::Neither, _) if same.is_some() => {
            named(&same.expect("checked").bundle_path, How::Journal)
        }
        (BackupChoice::Neither, _) if recovery && restored.is_some() => {
            named(restored.expect("checked"), How::Restored)
        }
        (BackupChoice::Neither, Some(j)) => Err(format!(
            "an unfinished {} of another image is recorded in {where_} (from {}): finish it (run it again), or name \
             an existing backup with --use-backup BUNDLE",
            j.kind, j.created
        )),
        (BackupChoice::Neither, None) => Err(format!(
            "no backup: a flash {kind} needs a complete backup of this radio made now (--backup) or a typed override \
             naming an existing backup bundle (--use-backup BUNDLE){}",
            if restored.is_some() {
                "; the bundle restored stands for one only on a recovery (a journal recorded, or the boot ROM)"
            } else {
                ""
            }
        )),
    }
}

/// Back up now and save it; `Err` when the calibration is not found (the bundle saved all the same, and named).
fn fresh_backup(
    link: &mut StubLink<'_>,
    data_flash: bool,
    env: &FlashEnv,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(PathBuf, Vec<u8>), Box<Flashed>> {
    let _ = writeln!(
        err,
        "backup: reading the program flash (1 MB) and the calibration area{}",
        if data_flash {
            " and the whole data flash"
        } else {
            ""
        }
    );
    let opts = BackupOpts {
        data_flash,
        during_recovery: false,
    };
    let b = match ops::backup(link, &opts) {
        Ok(b) => b,
        Err(e) => {
            return Err(Box::new(refused(err, &format!("the backup failed: {e}"))));
        }
    };
    let path = match ops::save_bundle(&env.backups_for(link.origin().chip_uid.as_ref()), &b) {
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
    let line = calibration_line(&cal);
    let _ = writeln!(out, "{line}");
    if !matches!(cal, Calibration::Found { .. }) {
        let f = refused(
            err,
            &format!(
                "the backup is not complete ({line}). It is saved as {}; to go on with it anyway, run again with the \
                 typed override --use-backup {}",
                path.display(),
                path.display()
            ),
        );
        return Err(Box::new(Flashed {
            bundle: Some(path),
            ..f
        }));
    }
    let pm = progmem_of(&b).to_vec();
    Ok((path, pm))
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
    done: Done,
    git: Option<&str>,
    env: &FlashEnv,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> (i32, After) {
    let after = ops::verify_after_restart(t, git, &env.restart);
    (say_after(&after, done, out, err), after)
}

/// What the run that ends in [`say_after`] did, so its last line says only what happened.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Done {
    /// A write or restore that wrote sectors, and verified them.
    Wrote,
    /// A write or restore whose plan was 0 sectors: the radio already held it.
    NothingWritten,
    /// `flash verify`: nothing was sent to the flash.
    Verified,
}

fn say_after(after: &After, done: Done, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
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
                let line = match done {
                    Done::Wrote => {
                        "done: written, verified byte for byte, the radio runs the image with its codec"
                    }
                    Done::NothingWritten => {
                        "done: nothing written (the radio already held the image); it runs the image with its codec"
                    }
                    Done::Verified => {
                        "done: verified byte for byte, the radio runs the image with its codec"
                    }
                };
                let _ = writeln!(out, "{line}");
                0
            } else {
                let said = match done {
                    Done::Wrote => {
                        "written and verified byte for byte, but not confirmed after the restart"
                    }
                    Done::NothingWritten => {
                        "nothing written (the radio already held the image), but not confirmed after the restart"
                    }
                    Done::Verified => "verified byte for byte, but not confirmed after the restart",
                };
                let _ = writeln!(err, "{said} (see above)");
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

/// The UID checks every flash makes once the loader runs: a journal recorded for another radio refuses (with its
/// remedy). On the boot ROM path the connection has no UID and nothing can be compared (module docs, "Recovery").
fn journal_radio(
    journal: Option<&Journal>,
    uid: Option<&str>,
    store: &JournalStore,
) -> Result<(), String> {
    if let (Some(j), Some(u)) = (journal, uid)
        && let Some(ju) = &j.chip_uid
        && ju != u
    {
        let p = store.path();
        return Err(format!(
            "the unfinished {} recorded in {} (from {}) was to another radio (chip UID {ju}; this one is {u}). Finish \
             it on that radio; if it is stale, look at it and remove {} by hand before flashing this radio",
            j.kind,
            p.display(),
            j.created,
            p.display()
        ));
    }
    Ok(())
}

/// The radio's bootloader against a named bundle's (M9): a different bootloader is another radio's backup.
fn same_bootloader(link: &mut StubLink<'_>, b: &Bundle, path: &Path) -> Result<String, String> {
    let radio = ops::bootloader_sha256(link).map_err(|e| format!("reading the bootloader: {e}"))?;
    let theirs = bundle_bootloader(b);
    if radio != theirs {
        return Err(format!(
            "the backup {}'s bootloader (SHA-256 {theirs}) is not this radio's ({radio}): it is another radio's backup",
            path.display()
        ));
    }
    Ok(radio)
}

/// The flags every plan is confirmed under.
struct Flags<'a> {
    dry_run: bool,
    yes: bool,
    expect_plan: Option<&'a str>,
}

/// What [`confirm_plan`] decided.
enum Next {
    /// Refused, a dry run or no confirmation: leave with this.
    Stop(Box<Flashed>),
    /// Nothing to write.
    Empty,
    /// Every confirmation given and the radio unchanged since the plan.
    Go(Planned, Confirmed),
}

/// Gates 7 and 8, shared by the write and the restore: show the plan, `--expect-plan`, `--dry-run`, the typed words
/// (`words` first, then `write N`; `--yes` stands for all), then the radio's sums again.
#[allow(clippy::too_many_arguments)]
fn confirm_plan(
    link: &mut StubLink<'_>,
    plan: &WritePlan,
    have: &[SectorSum],
    lines: &[String],
    flags: &Flags<'_>,
    words: &[(String, &str)],
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Next {
    print_plan(plan, lines, out);
    if let Some(want) = flags.expect_plan
        && !want.eq_ignore_ascii_case(&plan.hash)
    {
        return Next::Stop(Box::new(refused(
            err,
            &format!(
                "the plan's hash is {}, not the expected {want}: the radio, its chip UID or what is written changed \
                 since the dry run",
                plan.hash
            ),
        )));
    }
    if flags.dry_run {
        let _ = writeln!(out, "dry run: nothing was written");
        return Next::Stop(Box::new(Flashed::code(0)));
    }
    if plan.is_empty() {
        return Next::Empty;
    }
    let n = plan.sectors.len();
    if !flags.yes {
        let _ = writeln!(
            err,
            "plan hash {}: {} {n} sectors on the {}",
            plan.hash,
            plan.kind.as_str(),
            map::BOARD_NAME
        );
        let count = format!("{n} = the number of sectors");
        let last = (format!("write {n}"), count.as_str());
        for (word, why) in words
            .iter()
            .map(|(w, y)| (w.as_str(), *y))
            .chain([(last.0.as_str(), last.1)])
        {
            if let Err(c) = ask(confirm, out, err, word, why) {
                return Next::Stop(Box::new(Flashed::code(c)));
            }
        }
    }
    match ops::sums_over(link, APP_OFF, plan.span()) {
        Ok(again) if again == have => Next::Go(Planned, Confirmed),
        Ok(_) => Next::Stop(Box::new(refused(
            err,
            &format!(
                "the radio's flash changed since the plan was made; run the {} again",
                plan.kind.as_str()
            ),
        ))),
        Err(e) => Next::Stop(Box::new(refused(
            err,
            &format!("the radio's sector sums: {e}"),
        ))),
    }
}

/// The write itself, for a write and a restore alike: the writer from the permit, the journal, every sector, the
/// verify; then the restart. `Err` is the result to return (a refusal before anything was written restarts the radio;
/// a failure after leaves the loader running for a re-run).
fn write_tail(
    mut link: StubLink<'_>,
    permit: FlashPermit,
    plan: &WritePlan,
    store: &JournalStore,
    entry: &Journal,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<WriteReport, Box<Flashed>> {
    let w = match StubWriter::new(&mut link, permit) {
        Ok(w) => w,
        Err(e) => {
            let f = refused(err, &format!("the loader cannot write: {e}"));
            leave(link, err);
            return Err(Box::new(f));
        }
    };
    let r = ops::write(w, plan, store, entry, &mut |p| progress_line(err, p));
    let report = match r {
        Ok(r) => r,
        Err(f) if f.sent == 0 => {
            // nothing reached the flash: a refusal before anything was written (exit 3), the radio restarted
            let _ = writeln!(
                err,
                "the {} failed before its first sector: {f}. Nothing was written to the radio's flash{}",
                plan.kind.as_str(),
                if store.path().exists() {
                    format!(
                        " (the journal {} is from an earlier interrupted run)",
                        store.path().display()
                    )
                } else {
                    String::new()
                }
            );
            leave(link, err);
            return Err(Box::new(Flashed::code(EXIT_REFUSED)));
        }
        Err(f) => {
            let _ = writeln!(err, "the {} failed: {f}", plan.kind.as_str());
            if let ops::WriteError::BootloaderChanged { unrecorded, .. } = &f.error {
                if unrecorded.is_none() {
                    let _ = writeln!(
                        err,
                        "the failure is recorded in {}: nothing is flashed again until it has been looked at and \
                         that file removed by hand",
                        store.path().display()
                    );
                }
            } else {
                let _ = writeln!(
                    err,
                    "the radio may hold a half-written image; {} records it. If the radio still answers, run the same \
                     command again: it attaches to the loader still running and writes only what differs. If it does \
                     not (a power cut, a pulled cable): `rf-tui flash recover --port PORT FILE` (the same port and \
                     file), then switch the radio off and on when it says",
                    store.path().display()
                );
            }
            return Err(Box::new(Flashed::code(EXIT_WRITE_FAILED)));
        }
    };
    let _ = writeln!(
        out,
        "{} {} sectors ({} rewritten after a wrong read-back), {} already right; verified all {} byte for byte; \
         bootloader unchanged (SHA-256 {})",
        match plan.kind {
            plan::PlanKind::Write => "written",
            plan::PlanKind::Restore => "restored",
        },
        report.written.len(),
        report.rewrites,
        report.same,
        report.verified,
        report.bootloader_sha256
    );
    restart(link, err);
    Ok(report)
}

/// What the migration check before the loader (module docs, gate 1b) adds to the plan: its lines, and the class (a)
/// hits the plan hash binds.
#[derive(Default)]
struct Migration {
    lines: Vec<String>,
    accepted: Vec<Hit>,
    /// The radio's codeplug was read and checked (R23's warning then points at the check, not at `migrate-check`).
    checked: bool,
    /// The family the radio's codeplug would be read as (the image's), when known: the pending records ([`pending`])
    /// this install may add, accept or finish are that family's.
    to: Option<dm32_codeplug::Family>,
    /// A dry run recorded its class (a) hits ([`pending`]): that record's id, which gets the chip UID once the loader
    /// tells it.
    recorded: Option<String>,
    /// The records a write showed and had accepted ([`pending_gate`], ruling R15): exactly these go, by id, once the
    /// loader answered.
    forget_ids: Vec<String>,
}

/// Gate 1b (module docs): when `image` (the family of what is put on the radio) and the radio's family are both known
/// and differ, the radio's codeplug read into memory and checked, whatever the entry (the radio's family is known only
/// when its firmware answered, which then answers a codeplug read: `flash recover` of a healthy radio too); its report
/// on `out`, its class (a) hits accepted, bound on a dry run (and recorded as pending for the image's family), or
/// refused. When the codeplug can't be read (the radio's family not known, or a loader left running answers), a
/// pending record for the image's family must be accepted ([`pending_gate`]). Before the loader: a refusal sends no loader and makes no backup.
/// Nothing checked: no lines, no hits (the plan as before).
#[allow(clippy::too_many_arguments)]
fn migration_gate<T: Transport>(
    t: &mut T,
    image: Option<RadioFamily>,
    entry: Entry,
    port: &PortChecked,
    env: &FlashEnv,
    how: &Acceptance,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<Migration, Box<Flashed>> {
    let Some(to) = codeplug_family(image) else {
        return Ok(Migration::default());
    };
    let base = Migration {
        to: Some(to),
        ..Migration::default()
    };
    let store = pending::PendingStore::new(&env.data_dir);
    let Some(radio) = codeplug_family(env.radio_family) else {
        // identify heard no firmware (a silent radio: a loader left running, or one switched off for the boot ROM),
        // or one of no known family: R23's warning only, unless a dry run recorded class (a) hits for this family
        return pending_gate(
            &store,
            to,
            "the radio's firmware did not answer identify, so its codeplug can't be read",
            None,
            how,
            confirm,
            out,
            err,
        );
    };
    if to == radio {
        return Ok(base);
    }
    if port.recovery_only && entry == Entry::DebugLink {
        // gate 0 heard nothing on the debug link (a real port then has no family; kept for the shape): only a loader
        // left running may be met, which can't answer a codeplug read
        return pending_gate(
            &store,
            to,
            "nothing answered identify on the debug link, so the radio's codeplug can't be read",
            None,
            how,
            confirm,
            out,
            err,
        );
    }
    // a loader left running (an earlier run of this command failed, or a dry run's restart did, with the radio still
    // powered) can't answer a codeplug read: asked as `connect` asks it (a quiet line, one HELLO). An earlier write
    // checked the codeplug and the run attaches to it (ruling R4: "run the same command again"); a dry run that bound
    // class (a) hits recorded them, and then they must be accepted (ruling R9)
    if enter_with(
        &mut *t,
        Entry::AlreadyRunning,
        env.timing.clone(),
        &mut QuietPrompt,
    )
    .is_ok()
    {
        return pending_gate(
            &store,
            to,
            "a loader left running answers, and the radio's firmware can't answer a codeplug read now",
            Some(
                "migration check: skipped: a loader left running answers (an earlier run of this command checked the \
                 radio's codeplug; its firmware can't answer a codeplug read now)",
            ),
            how,
            confirm,
            out,
            err,
        );
    }
    let _ = writeln!(
        err,
        "migration check: this firmware is for {}, the radio runs {}: reading the radio's codeplug first (into \
         memory; nothing is written){}",
        family_title(to),
        family_title(radio),
        if entry == Entry::BootRom {
            ", before the boot ROM's prompts"
        } else {
            ""
        }
    );
    let codeplug = match read_radio_codeplug(t, err) {
        Ok(img) => img,
        Err(e) => {
            return Err(Box::new(refused(
                err,
                &format!(
                    "the radio's codeplug could not be read for the migration check ({e}), so whether its channels \
                     would transmit in the clear on {} is not known. No loader was sent",
                    family_title(to)
                ),
            )));
        }
    };
    if !crate::codeplug_cmd::has_codeplug_evidence(&codeplug) {
        let _ = writeln!(err, "warning: {}", crate::codeplug_cmd::NO_RECORDS_READ);
    }
    // the read went through the read-only guard, which kept the gap between its frames; the stub link's first frame
    // keeps it too
    std::thread::sleep(MIN_WRITE_GAP);
    // ruling 8.1: R2's `cross_check` with the radio's family as the flag and the image's as the target
    let Some(check) = cross_check_of(&codeplug, Some(radio), to, "the radio's codeplug") else {
        return Ok(Migration {
            lines: vec![format!(
                "codeplug: made for {} already (its records carry that family's signs): nothing reads differently",
                family_title(to)
            )],
            checked: true,
            ..base
        });
    };
    check.print(out);
    let accepted = accept_class_a(&check, how, confirm, err, &|err, why| {
        refused(err, &format!("{why}. No loader was sent")).code
    })
    .map_err(|c| Box::new(Flashed::code(c)))?;
    let n = accepted.hits.len();
    let mut recorded = None;
    if n > 0 && how.dry_run {
        // rulings R9, R12: the dry run sends the loader; if the radio's restart after it fails, the next install to
        // this family can't read the codeplug, so the hits are recorded for it (before the loader, so a failure here
        // sends nothing)
        let ids: Vec<&'static str> = accepted.hits.iter().map(|h| h.id).collect();
        match store.record(to, &ids) {
            Ok(id) => recorded = Some(id),
            Err(e) => {
                return Err(Box::new(refused(
                    err,
                    &format!(
                        "the class (a) hits could not be recorded in {} ({e}), so an install after a failed restart \
                         would not know of them; delete it after checking the radio's codeplug. No loader was sent",
                        store.path().display()
                    ),
                )));
            }
        }
    }
    let class_a = if n == 0 {
        "0 class (a)".to_string()
    } else if accepted.pending {
        format!(
            "{n} class (a), not accepted: these channels may transmit in the clear, and the write will need {}",
            if how.by_typing {
                format!("the typed `clear {n}`")
            } else {
                "--accept-clear-transmit".to_string()
            }
        )
    } else {
        format!(
            "{n} class (a) accepted ({}): these channels may transmit in the clear",
            accepted.how
        )
    };
    Ok(Migration {
        lines: vec![format!(
            "migration check (above), the radio's codeplug read as made for {}: {class_a}, {}",
            family_title(check.source),
            check.rest()
        )],
        accepted: accepted.hits,
        checked: true,
        recorded,
        ..base
    })
}

/// A pending-record update that failed: a warning only (the records stay, and ask for the acceptance again: fail
/// closed).
fn pending_not_updated(store: &pending::PendingStore, e: &std::io::Error, err: &mut dyn Write) {
    let _ = writeln!(
        err,
        "warning: the migration check's pending records in {} could not be updated ({e}): a later install that can't \
         read the codeplug will ask for the acceptance again",
        store.path().display()
    );
}

/// Gate 1b when the radio's codeplug can't be read (`why`): a dry run's record of class (a) hits for target family
/// `to` ([`pending`]: this radio's, or one whose radio is not known, as the UID is not known before the loader) makes
/// them need accepting as if the check had found them (`--accept-clear-transmit`, or the typed `clear N`); refused
/// otherwise (exit 3, nothing sent past the probe). No record: as before, with `quiet` on stderr when given (a loader
/// left running), or R23's warning only. A record file that can't be read refuses a write whatever is accepted,
/// naming the file to delete after checking the radio's codeplug (a dry run only warns).
#[allow(clippy::too_many_arguments)]
fn pending_gate(
    store: &pending::PendingStore,
    to: dm32_codeplug::Family,
    why: &str,
    quiet: Option<&str>,
    how: &Acceptance,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<Migration, Box<Flashed>> {
    let base = Migration {
        to: Some(to),
        ..Migration::default()
    };
    let refuse = |err: &mut dyn Write, more: &str| -> Box<Flashed> {
        Box::new(refused(
            err,
            &format!("{more}. Nothing was sent past the probe (no loader was sent)"),
        ))
    };
    let found = match store.find(to, None) {
        Ok(v) if v.is_empty() => {
            if let Some(line) = quiet {
                let _ = writeln!(err, "{line}");
            }
            return Ok(base);
        }
        Ok(v) => v,
        Err(e) => {
            let what = format!(
                "the migration check can't run ({why}), and the record of class (a) hits dry runs found, {}, can't \
                 be read ({e}): delete it after checking the radio's codeplug (`codeplug read`, then `codeplug \
                 migrate-check`)",
                store.path().display()
            );
            if how.dry_run {
                let _ = writeln!(err, "warning: {what}");
                return Ok(base);
            }
            return Err(refuse(err, &what));
        }
    };
    // ruling R15: every record that may be about this install, each with its hits; N is their sum, and an acceptance
    // is of exactly these (by id)
    let n: usize = found.iter().map(|p| p.class_a.len()).sum();
    let _ = writeln!(
        out,
        "migration check: not run: {why}; {} in {} of class (a) hits dry runs found, which may be this radio's: once \
         the radio runs {} those channels may transmit in the clear",
        plural(found.len(), "record", "records"),
        store.path().display(),
        family_title(to)
    );
    for p in &found {
        let _ = writeln!(
            out,
            "  a dry run ({}) found {} ({}) in {} codeplug",
            p.created,
            plural(p.class_a.len(), "class (a) hit", "class (a) hits"),
            p.class_a.join(", "),
            match &p.radio_uid {
                Some(u) => format!("the radio with chip UID {u}'s"),
                None => "a radio's (its chip UID not known)".to_string(),
            },
        );
    }
    let shown: Vec<String> = found.into_iter().map(|p| p.id).collect();
    let records = if shown.len() == 1 {
        "the dry run's".to_string()
    } else {
        format!("{} dry runs'", shown.len())
    };
    let line = |state: String, accepted: bool| Migration {
        lines: vec![format!(
            "migration check (above): not run (the codeplug can't be read now); {records} {state}"
        )],
        forget_ids: if accepted { shown.clone() } else { Vec::new() },
        ..base
    };
    if how.flag {
        return Ok(line(
            format!(
                "{n} class (a) accepted (--accept-clear-transmit): these channels may transmit in the clear"
            ),
            !how.dry_run,
        ));
    }
    if how.dry_run {
        let need = if how.by_typing {
            format!("the typed `clear {n}`")
        } else {
            "--accept-clear-transmit".to_string()
        };
        return Ok(line(
            format!(
                "{n} class (a), not accepted: these channels may transmit in the clear, and the write will need {need}"
            ),
            false,
        ));
    }
    if !how.by_typing || how.yes {
        return Err(refuse(
            err,
            "the class (a) hits dry runs found were not accepted; give --accept-clear-transmit to write anyway",
        ));
    }
    let _ = write!(
        err,
        "Type `clear {n}` ({n} = the number of class (a) hits listed) to write anyway, anything else to stop: "
    );
    let _ = err.flush();
    let mut answer = String::new();
    if !matches!(confirm.read_line(&mut answer), Ok(g) if g > 0) {
        let _ = writeln!(err);
    }
    if answer.trim() != format!("clear {n}") {
        return Err(refuse(err, "the class (a) hits were not accepted"));
    }
    Ok(line(
        format!(
            "{n} class (a) accepted (typed `clear N`): these channels may transmit in the clear"
        ),
        true,
    ))
}

/// After the loader answered (`uid`: the connection's chip UID, `None`: it has none): a dry run's record
/// ([`Migration::recorded`]) gets the UID. Ruling R14: completing a run never clears a record. Ruling R15: a write
/// clears exactly the records it showed and had accepted ([`Migration::forget_ids`]), and, when it read and checked
/// this radio's codeplug itself ([`Migration::checked`]) and the UID is known, the records with that UID; with no UID,
/// nothing else.
fn after_connect(
    m: &Migration,
    env: &FlashEnv,
    uid: Option<&str>,
    dry_run: bool,
    err: &mut dyn Write,
) {
    let store = pending::PendingStore::new(&env.data_dir);
    if let (Some(id), Some(uid)) = (&m.recorded, uid)
        && let Err(e) = store.set_uid(id, uid)
    {
        let _ = writeln!(
            err,
            "warning: the chip UID could not be added to the migration check's pending record in {} ({e}); the \
             record stands for any radio",
            store.path().display()
        );
    }
    if dry_run {
        return;
    }
    if let Err(e) = store.clear_ids(&m.forget_ids) {
        pending_not_updated(&store, &e, err);
    }
    if let (Some(to), Some(uid), true) = (m.to, uid, m.checked)
        && let Err(e) = store.clear(to, uid)
    {
        pending_not_updated(&store, &e, err);
    }
}

/// [`Acceptance`] for a flash request's flags: a dry run binds the class (a) hits (ruling 8.2).
fn acceptance(flag: bool, by_typing: bool, yes: bool, dry_run: bool) -> Acceptance {
    Acceptance {
        flag,
        by_typing,
        yes,
        dry_run,
        dry_run_binds: true,
        install: true,
    }
}

// --- the commands ---

/// `flash backup`: the program flash and calibration (and the data flash if asked), saved in the radio's folder
/// ([`FlashEnv::backups_for`]); then the radio restarted. Reads only: no permit. Taken while a journal is recorded or
/// through the boot ROM, the bundle is marked `taken_during_recovery` and never satisfies the backup gate.
pub fn run_flash_backup<T: Transport + Simulated>(
    t: &mut T,
    gate0: Gate0,
    req: &FlashBackupRequest,
    env: &FlashEnv,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Flashed {
    let Some(port) = port_checked::<T>(gate0, err) else {
        return Flashed::code(EXIT_USAGE);
    };
    let journal = match env.journal().load() {
        Ok(j) => j,
        Err(e) => return refused(err, &e.to_string()),
    };
    // identify could not place the radio (gate 0's `recovery_only`): a loader left running is attached to, and what it
    // holds may be half-written
    let during_recovery = journal.is_some() || req.entry == Entry::BootRom || port.recovery_only;
    if during_recovery {
        let _ = writeln!(
            err,
            "warning: {}: the radio may hold a half-written image. This backup is marked as taken during a recovery \
             and never satisfies the backup gate",
            match &journal {
                Some(j) => format!(
                    "an unfinished {} is recorded ({})",
                    j.kind,
                    env.journal().path().display()
                ),
                None if req.entry == Entry::BootRom => {
                    "the radio is reached through its boot ROM".to_string()
                }
                None => "identify could not place the radio (nothing answered on the debug link)"
                    .to_string(),
            }
        );
    }
    let mut link = match connect(t, req.entry, &port, env, "backup", confirm, err) {
        Ok(l) => l,
        Err(f) => return *f,
    };
    let opts = BackupOpts {
        data_flash: req.data_flash,
        during_recovery,
    };
    let b = match ops::backup(&mut link, &opts) {
        Ok(b) => b,
        Err(e) => stop!(link, err, refused(err, &format!("the backup failed: {e}"))),
    };
    let path = match ops::save_bundle(&env.backups_for(link.origin().chip_uid.as_ref()), &b) {
        Ok(p) => p,
        Err(e) => stop!(
            link,
            err,
            refused(err, &format!("the backup could not be saved: {e}"))
        ),
    };
    let _ = writeln!(out, "backup saved: {}", path.display());
    let cal = b.calibration();
    let _ = writeln!(out, "{}", calibration_line(&cal));
    if !during_recovery && !matches!(cal, Calibration::Found { .. }) {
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
    gate0: Gate0,
    req: &FlashWriteRequest,
    env: &FlashEnv,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Flashed {
    // --- before anything is sent ---
    let Some(port) = port_checked::<T>(gate0, err) else {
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
    let route = match route(
        journal.as_ref(),
        &store,
        "write",
        &image_sha,
        &req.backup,
        req.entry,
        port.recovery_only,
        None,
    ) {
        Ok(r) => r,
        Err(why) => return refused(err, &why),
    };
    let image_family = firmware_family(image.git.as_deref(), image.manifest.features.as_deref());
    // the migration check talks to the running firmware: the simulated operator's switch-on waits for the loader
    t.hold_switch_on(true);
    let checked = migration_gate(
        &mut *t,
        image_family,
        req.entry,
        &port,
        env,
        &acceptance(
            req.accept_clear_transmit,
            req.clear_by_typing,
            req.yes,
            req.dry_run,
        ),
        &mut *confirm,
        out,
        err,
    );
    t.hold_switch_on(false);
    let migration = match checked {
        Ok(m) => m,
        Err(f) => return *f,
    };

    // --- the loader, and which radio ---
    let mut link = match connect(&mut *t, req.entry, &port, env, "write", &mut *confirm, err) {
        Ok(l) => l,
        Err(f) => return *f,
    };
    let uid_words = link.origin().chip_uid;
    let uid = uid_words.as_ref().map(ops::uid_string);
    after_connect(&migration, env, uid.as_deref(), req.dry_run, err);
    if let Err(why) = journal_radio(journal.as_ref(), uid.as_deref(), &store) {
        stop!(link, err, refused(err, &why));
    }
    let mut lines = vec![
        format!(
            "radio: {} through {}, chip UID {}",
            map::BOARD_NAME,
            entry_name(link.origin().how),
            uid.as_deref()
                .unwrap_or("unknown (the boot ROM path has none)")
        ),
        format!(
            "image: {} bytes, SHA-256 {image_sha} ({}), board string checked",
            image.bytes.len(),
            image.manifest_source.label()
        ),
    ];
    // ruling R23: a firmware for the other family warns; the migration check's line after it
    lines.extend(cross_family_warning(
        image_family,
        env.radio_family,
        if migration.checked {
            FamilyCheck::Below
        } else {
            FamilyCheck::NotRun
        },
    ));
    lines.extend(migration.lines);

    // --- the backup gate ---
    let mut words: Vec<(String, &str)> = Vec::new();
    let (backed_up, fresh_pm) = match route {
        Route::Fresh => match fresh_backup(&mut link, req.data_flash, env, out, err) {
            Err(f) => stop!(link, err, *f),
            Ok((path, pm)) => {
                lines.push(format!("backup: made now, {}", path.display()));
                (BackedUp { path }, Some(pm))
            }
        },
        Route::Named { path, bundle, how } => {
            if let (Some(bu), Some(u)) = (&bundle.meta.radio.chip, &uid)
                && bu != u
            {
                stop!(
                    link,
                    err,
                    refused(
                        err,
                        &format!(
                            "the backup {} is of another radio (chip UID {bu}; this one is {u})",
                            path.display()
                        )
                    )
                );
            }
            if how == How::Override {
                if let Err(why) = same_bootloader(&mut link, &bundle, &path) {
                    stop!(link, err, refused(err, &why));
                }
                lines.push(format!(
                    "backup: {} (typed override: no backup is made now; its bootloader is this radio's; {})",
                    path.display(),
                    calibration_line(&bundle.calibration())
                ));
                words.push((
                    format!("use {}", name_of(&path)),
                    "the backup gate's override: that bundle stands for a backup made now",
                ));
            } else {
                lines.push(format!(
                    "backup: {} (from the journal of the interrupted write)",
                    path.display()
                ));
            }
            (BackedUp { path }, None)
        }
    };

    // --- the codec slot and the plan ---
    let slot = match fresh_pm {
        Some(pm) => pm[SLOT_OFF as usize..].to_vec(),
        None => match ops::read_slot(&mut link) {
            Ok(s) => s,
            Err(e) => stop!(
                link,
                err,
                refused(err, &format!("reading the codec slot: {e}"))
            ),
        },
    };
    let span = plan::target_of_image(&image).len() / SECTOR;
    let have = match ops::sums_over(&mut link, APP_OFF, span) {
        Ok(h) => h,
        Err(e) => stop!(
            link,
            err,
            refused(err, &format!("the radio's sector sums: {e}"))
        ),
    };
    let mut plan = match plan::plan_write(uid_words, &have, &image, &slot) {
        Ok(p) => p,
        Err(e) => stop!(link, err, refused(err, &e.to_string())),
    };
    // the class (a) hits accepted (or, on a dry run, listed) are bound into the hash; none: the plain hash
    plan.hash = accepted_hash(&plan.hash, &migration.accepted);
    let slot_kept = SlotKept;
    lines.push("codec slot: valid, kept (not written)".into());
    let with = |f: Flashed| Flashed {
        plan: Some(PlanShown {
            hash: plan.hash.clone(),
            sectors: plan.sectors.len(),
            accepted: migration.accepted.clone(),
        }),
        bundle: Some(backed_up.path.clone()),
        ..f
    };
    let flags = Flags {
        dry_run: req.dry_run,
        yes: req.yes,
        expect_plan: req.expect_plan.as_deref(),
    };
    let (planned, confirmed) = match confirm_plan(
        &mut link, &plan, &have, &lines, &flags, &words, confirm, out, err,
    ) {
        Next::Stop(f) => stop!(link, err, with(*f)),
        Next::Empty => {
            let _ = writeln!(out, "the radio already holds this image: nothing to write");
            // the sums just read cover the whole target: an interrupted write of this image is finished
            if let Err(c) = finished(journal.as_ref(), "write", &image_sha, &store, err) {
                stop!(link, err, with(Flashed::code(c)));
            }
            restart(link, err);
            let (code, after) = finish(t, Done::NothingWritten, plan.git.as_deref(), env, out, err);
            return with(Flashed {
                code,
                after: Some(after),
                ..Flashed::default()
            });
        }
        Next::Go(p, c) => (p, c),
    };

    // --- every gate passed ---
    let p = permit(
        &port, &image_ok, &backed_up, &slot_kept, &planned, confirmed,
    );
    let entry = Journal::new_write(image_sha, plan.hash.clone(), backed_up.path.clone(), uid);
    let report = match write_tail(link, p, &plan, &store, &entry, out, err) {
        Ok(r) => r,
        Err(f) => return with(*f),
    };
    let (code, after) = finish(t, Done::Wrote, plan.git.as_deref(), env, out, err);
    with(Flashed {
        code,
        report: Some(report),
        after: Some(after),
        ..Flashed::default()
    })
}

/// `flash restore`: a backup's application area and codec slot put back (never the bootloader), and its recovery.
/// See the module docs for the backup gate and which radio it may go to.
pub fn run_flash_restore<T: Transport + Simulated>(
    t: &mut T,
    gate0: Gate0,
    req: &FlashRestoreRequest,
    env: &FlashEnv,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Flashed {
    let Some(port) = port_checked::<T>(gate0, err) else {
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
        Err(e) => {
            return refused(err, &format!("the backup {}: {e}", req.bundle.display()));
        }
    };
    if let Err(e) = plan::restore_target(&bundle) {
        return refused(err, &format!("the backup {}: {e}", req.bundle.display()));
    }
    if let Some((_, name)) = map::OTHER_BOARDS
        .iter()
        .find(|(id, _)| *id == bundle.meta.radio.board)
    {
        return refused(
            err,
            &format!("the backup is of a {name}, not a {}", map::BOARD_NAME),
        );
    }
    if bundle.meta.taken_during_recovery {
        return refused(
            err,
            &format!(
                "the backup {} was taken during a recovery, so it may be of a half-written image: it is not restored",
                req.bundle.display()
            ),
        );
    }
    if !plan::runs_open_firmware(progmem_of(&bundle)) {
        // design 2: the stock-only paths (restore to stock among them) are a later stage
        return refused(
            err,
            &format!(
                "the backup {} holds no RadioFoundry application (neither the RadioFoundry nor the OpenDigitalRadio \
                 mark in its application area): restore to stock comes in a later stage",
                req.bundle.display()
            ),
        );
    }
    let pm_sha = sha_hex(progmem_of(&bundle));
    let model = plan::bootloader_model(progmem_of(&bundle));
    let store = env.journal();
    let journal = match store.load() {
        Ok(j) => j,
        Err(e) => return refused(err, &e.to_string()),
    };
    let route = match route(
        journal.as_ref(),
        &store,
        "restore",
        &pm_sha,
        &req.backup,
        req.entry,
        port.recovery_only,
        Some(&req.bundle),
    ) {
        Ok(r) => r,
        Err(why) => return refused(err, &why),
    };
    if req.yes && !req.dry_run && bundle.meta.radio.chip.is_none() && !req.accept_unproven {
        // decided before the port is used when the bundle alone settles it; a UID-less connection is checked below
        let _ = writeln!(
            err,
            "this backup carries no chip UID, so it can't prove it came from this radio: --yes needs \
             --accept-unproven too (or run without --yes and type the confirmation). \
             Nothing was written (the loader was not sent)"
        );
        return Flashed::code(EXIT_USAGE);
    }
    // the family of the application put back: the firmware the bundle recorded as running when it was taken
    let fw = &bundle.meta.firmware_now;
    let image_family = firmware_family(
        fw.get("git").and_then(serde_json::Value::as_str),
        fw.get("features").and_then(serde_json::Value::as_str),
    );
    // the migration check talks to the running firmware: the simulated operator's switch-on waits for the loader
    t.hold_switch_on(true);
    let checked = migration_gate(
        &mut *t,
        image_family,
        req.entry,
        &port,
        env,
        &acceptance(
            req.accept_clear_transmit,
            req.clear_by_typing,
            req.yes,
            req.dry_run,
        ),
        &mut *confirm,
        out,
        err,
    );
    t.hold_switch_on(false);
    let migration = match checked {
        Ok(m) => m,
        Err(f) => return *f,
    };

    // --- the loader, and which radio ---
    let mut link = match connect(
        &mut *t,
        req.entry,
        &port,
        env,
        "restore",
        &mut *confirm,
        err,
    ) {
        Ok(l) => l,
        Err(f) => return *f,
    };
    let uid_words = link.origin().chip_uid;
    let uid = uid_words.as_ref().map(ops::uid_string);
    after_connect(&migration, env, uid.as_deref(), req.dry_run, err);
    let proven = match (&bundle.meta.radio.chip, &uid) {
        (Some(b), Some(u)) if b == u => true,
        (Some(b), Some(u)) => stop!(
            link,
            err,
            refused(
                err,
                &format!(
                    "the backup {} is of another radio (chip UID {b}; this one is {u})",
                    req.bundle.display()
                )
            )
        ),
        _ => false,
    };
    if !proven && model != Some(map::BOARD_ID) {
        stop!(
            link,
            err,
            refused(
                err,
                &format!(
                    "the backup can't prove it came from this radio (no chip UID to compare), and its bootloader does \
                     not carry the {} loader's ID ({})",
                    map::BOARD_NAME,
                    String::from_utf8_lossy(plan::BOOTLOADER_ID)
                )
            )
        );
    }
    if !proven && req.yes && !req.dry_run && !req.accept_unproven {
        let _ = writeln!(
            err,
            "the connection has no chip UID (the boot ROM path), so the backup can't prove it came from this radio: \
             --yes needs --accept-unproven too. Nothing was written"
        );
        stop!(link, err, Flashed::code(EXIT_USAGE));
    }
    if !proven && let Err(why) = same_bootloader(&mut link, &bundle, &req.bundle) {
        stop!(link, err, refused(err, &why));
    }
    let restore_ok = RestoreChecked;
    if let Err(why) = journal_radio(journal.as_ref(), uid.as_deref(), &store) {
        stop!(link, err, refused(err, &why));
    }
    let mut lines = vec![
        format!(
            "radio: {} through {}, chip UID {}",
            map::BOARD_NAME,
            entry_name(link.origin().how),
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
    lines.extend(cross_family_warning(
        image_family,
        env.radio_family,
        if migration.checked {
            FamilyCheck::Below
        } else {
            FamilyCheck::NotRun
        },
    ));
    lines.extend(migration.lines);
    let mut words: Vec<(String, &str)> = Vec::new();
    if proven {
        lines.push("which radio: the backup's chip UID is this radio's".into());
    } else {
        lines.push(
            "which radio: NOT PROVEN. The backup or the connection has no chip UID, so the backup can't prove it came \
             from this radio; its bootloader names a DM-32UV and is this radio's. Calibration is never written: the \
             worst case is another DM-32's application on this radio"
                .into(),
        );
        words.push((
            format!("restore {}", name_of(&req.bundle)),
            "this backup can't prove it came from this radio",
        ));
    }

    // --- the backup gate ---
    let backed_up = match route {
        Route::Fresh => match fresh_backup(&mut link, false, env, out, err) {
            Err(f) => stop!(link, err, *f),
            Ok((path, _)) => {
                lines.push(format!("backup: made now, {}", path.display()));
                BackedUp { path }
            }
        },
        Route::Named {
            path,
            bundle: b,
            how,
        } => {
            if let (Some(bu), Some(u)) = (&b.meta.radio.chip, &uid)
                && bu != u
            {
                stop!(
                    link,
                    err,
                    refused(
                        err,
                        &format!(
                            "the backup {} is of another radio (chip UID {bu}; this one is {u})",
                            path.display()
                        )
                    )
                );
            }
            match how {
                How::Override => {
                    if let Err(why) = same_bootloader(&mut link, &b, &path) {
                        stop!(link, err, refused(err, &why));
                    }
                    lines.push(format!(
                        "backup: {} (typed override: no backup is made now; its bootloader is this radio's; {})",
                        path.display(),
                        calibration_line(&b.calibration())
                    ));
                    words.insert(
                        0,
                        (
                            format!("use {}", name_of(&path)),
                            "the backup gate's override: that bundle stands for a backup made now",
                        ),
                    );
                }
                How::Journal => lines.push(format!(
                    "backup: {} (from the journal of the interrupted restore)",
                    path.display()
                )),
                How::Restored => lines.push(format!(
                    "backup: the bundle restored ({}) stands for one on this recovery",
                    name_of(&path)
                )),
            }
            BackedUp { path }
        }
    };

    // --- the plan ---
    let span = (plan::PROG_LEN - APP_OFF) as usize / SECTOR;
    let have = match ops::sums_over(&mut link, APP_OFF, span) {
        Ok(h) => h,
        Err(e) => stop!(
            link,
            err,
            refused(err, &format!("the radio's sector sums: {e}"))
        ),
    };
    let mut plan = match plan::plan_restore(uid_words, &bundle, &have) {
        Ok(p) => p,
        Err(e) => stop!(link, err, refused(err, &e.to_string())),
    };
    plan.hash = accepted_hash(&plan.hash, &migration.accepted);
    let with = |f: Flashed| Flashed {
        plan: Some(PlanShown {
            hash: plan.hash.clone(),
            sectors: plan.sectors.len(),
            accepted: migration.accepted.clone(),
        }),
        bundle: Some(backed_up.path.clone()),
        ..f
    };
    let flags = Flags {
        dry_run: req.dry_run,
        yes: req.yes,
        expect_plan: req.expect_plan.as_deref(),
    };
    let (planned, confirmed) = match confirm_plan(
        &mut link, &plan, &have, &lines, &flags, &words, confirm, out, err,
    ) {
        Next::Stop(f) => stop!(link, err, with(*f)),
        Next::Empty => {
            let _ = writeln!(
                out,
                "the radio already holds this backup's application and slot: nothing to write"
            );
            if let Err(c) = finished(journal.as_ref(), "restore", &pm_sha, &store, err) {
                stop!(link, err, with(Flashed::code(c)));
            }
            restart(link, err);
            let (code, after) = finish(t, Done::NothingWritten, plan.git.as_deref(), env, out, err);
            return with(Flashed {
                code,
                after: Some(after),
                ..Flashed::default()
            });
        }
        Next::Go(p, c) => (p, c),
    };

    let p = permit_restore(&port, &restore_ok, &backed_up, &planned, confirmed);
    let entry = Journal::new_restore(pm_sha, plan.hash.clone(), backed_up.path.clone(), uid);
    let report = match write_tail(link, p, &plan, &store, &entry, out, err) {
        Ok(r) => r,
        Err(f) => return with(*f),
    };
    let (code, after) = finish(t, Done::Wrote, plan.git.as_deref(), env, out, err);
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
    gate0: Gate0,
    image: &[u8],
    manifest: Option<&Manifest>,
    env: &FlashEnv,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Flashed {
    // attach-only (nothing answered identify) does not stop a verify: it loads no loader, and a silent radio is
    // reported as silent below
    if port_checked::<T>(gate0, err).is_none() {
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
    let code = say_after(&after, Done::Verified, out, err);
    Flashed {
        code,
        after: Some(after),
        ..Flashed::default()
    }
}

// --- gate 0 on a real port ---

/// Gate 0 passed on a real port: the one `RealPortChecked`, private to this file, built only in [`open_real_port`]
/// after [`real_port_decision`] returned `Ok`.
struct RealPortOk {
    _sealed: (),
}

// SAFETY (the trait's contract, radio safety): a `RealPortOk` is built only in `open_real_port`, after the cable's USB
// ID and a read-only identify passed `real_port_decision`.
#[allow(unsafe_code)]
unsafe impl RealPortChecked for RealPortOk {}

/// What a read-only identify heard, as gate 0 takes it ([`real_port_decision`] decides what each means for a command).
fn heard(fw: Result<Firmware, IdentifyError>) -> Heard {
    match fw {
        Ok(Firmware::OpenFw {
            version,
            via: Link::DebugLink,
            ..
        }) => Heard::OpenFw {
            board: version.board,
            git: version.git,
        },
        Ok(Firmware::OpenFw {
            via: Link::CpsShim, ..
        }) => Heard::CpsShimOnly,
        Ok(Firmware::Stock { model }) => Heard::Stock { model },
        Err(IdentifyError::NoAnswer) => Heard::Nothing,
        Err(IdentifyError::Io(e)) => Heard::IdentifyIo(e.to_string()),
    }
}

/// A real port's refusal line. `probed`: the port opened and identify's read-only queries went out, so "nothing was
/// sent" would be false.
fn port_refusal(path: &str, why: &str, probed: bool) -> String {
    format!(
        "{path}: refusing to flash: {why}. {}",
        if probed {
            "Only identify's read-only queries were sent; no loader was sent"
        } else {
            "Nothing was sent"
        }
    )
}

/// A real port past gate 0 ([`open_real_port`]): the stub port, gate 0's answer, and what identify heard of the
/// firmware (its git, for the bench log; its family, for ruling R23's warning).
pub struct RealPort {
    pub port: StubPort<SerialTransport>,
    pub gate0: Gate0,
    pub git: Option<String>,
    pub family: Option<RadioFamily>,
}

/// Gate 0 on a real port (spec 3.1): the cable's USB ID (before the port is opened), the port opened behind the
/// read-only guard, a read-only identify, [`real_port_decision`]; only then the stub port's permit, and the guard
/// taken off for the stub link. `Err`: the exit code, the reason written; nothing but identify's probes was sent.
/// `flash recover` is not blocked by what identify heard (only by the cable, a port that will not open, or stock
/// firmware heard).
pub fn open_real_port(
    path: &str,
    any_cable: bool,
    kind: FlashKind,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<RealPort, i32> {
    let refuse = |err: &mut dyn Write, why: &str, probed: bool| {
        let _ = writeln!(err, "{}", port_refusal(path, why, probed));
        EXIT_REFUSED
    };
    let listed = list_ports().into_iter().find(|p| {
        if cfg!(windows) {
            p.path.eq_ignore_ascii_case(path)
        } else {
            p.path == path
        }
    });
    let port = PortCheck::Real {
        vid: listed.as_ref().and_then(|p| p.vid),
        pid: listed.as_ref().and_then(|p| p.pid),
        any_cable,
    };
    if let Err(why) = cable_check(&port) {
        return Err(refuse(err, &why, false));
    }
    let mut guarded = match open_readonly(path) {
        Ok(g) => g,
        Err(e) => return Err(refuse(err, &e.to_string(), false)),
    };
    let fw = identify(&mut guarded, &IdTiming::default());
    let family = fw.as_ref().ok().and_then(crate::compat::radio_family);
    let heard = heard(fw);
    match &heard {
        Heard::OpenFw { board, git } => {
            let _ = writeln!(out, "identify: the open firmware on a {board}, git={git}");
        }
        Heard::Stock { model } => {
            let _ = writeln!(out, "identify: stock firmware ({model})");
        }
        Heard::Nothing if kind == FlashKind::Recover => {
            let _ = writeln!(out, "identify: nothing answered");
        }
        Heard::Nothing => {
            let _ = writeln!(
                out,
                "identify: nothing answered: only a loader left running may be attached to{}",
                if kind == FlashKind::BackupViaRom {
                    ", or the boot ROM"
                } else {
                    ""
                }
            );
        }
        Heard::CpsShimOnly => {
            let _ = writeln!(
                out,
                "identify: the open firmware, answering only through the CPS shim"
            );
        }
        Heard::IdentifyIo(e) => {
            let _ = writeln!(out, "identify: failed part way: {e}");
        }
    }
    if kind == FlashKind::Recover && !matches!(heard, Heard::Stock { .. }) {
        let _ = writeln!(
            out,
            "flash recover goes through the boot ROM: identify does not decide it"
        );
    }
    match real_port_decision(&port, &heard, kind) {
        Ok(g @ Gate0::RealChecked { .. }) => Ok(RealPort {
            port: guarded.into_stub_port(StubPortPermit::new(RealPortOk { _sealed: () })),
            gate0: g,
            git: match heard {
                Heard::OpenFw { git, .. } if !git.is_empty() => Some(git),
                _ => None,
            },
            family,
        }),
        Ok(Gate0::Simulator) => Err(refuse(err, "a real port can't pass as the simulator", true)),
        Err(why) => Err(refuse(err, &why, true)),
    }
}

#[cfg(test)]
mod tests {
    use super::port_refusal;

    /// Minor 4: once the port opened, identify's read-only queries went out: the refusal must not say nothing was.
    #[test]
    fn a_refusal_after_identify_does_not_say_nothing_was_sent() {
        let before = port_refusal("/dev/x", "the cable", false);
        assert!(before.ends_with("Nothing was sent"), "{before}");
        let after = port_refusal("/dev/x", "stock firmware", true);
        assert!(
            !after.to_lowercase().contains("nothing was sent"),
            "{after}"
        );
        assert!(
            after.contains("Only identify's read-only queries were sent"),
            "{after}"
        );
        assert!(after.contains("no loader was sent"), "{after}");
    }
}
