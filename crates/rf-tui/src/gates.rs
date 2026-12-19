//! `rf-tui codeplug write`: the eight write gates, run in order, and the one place a [`WritePermit`] is built.
//!
//! # The gates, as built
//!
//! Before the port is opened, the flags are checked (`--yes` on a real port needs `RFTUI_ALLOW_SCRIPTED_WRITE=1` and
//! `--expect-plan`; `--touch`'s sector) and the file is read, size-checked and decoded, and a `--backup` path is checked
//! to be free (the default one, in the radio's own folder, once the chip UID is read): a wrong file or flag never
//! touches the radio. Then, over one port:
//!
//! 2. **Identify.** Open firmware over the debug link, at a firmware this build knows (`compat`), programming lock
//!    not closed, and a board in the web app's DM-32 list (radios.json `codeplug.names`).
//! 1. **`encode_checked`** on the file's model with [`ValidateOpts::connected`] and the radio's features (gate 1 runs
//!    second because it needs the features identify reports; nothing has been sent but the identify probes). The
//!    image it returns is *want*; a redacted model cannot get here (`encode_checked` refuses one). `--touch` has no
//!    file: it runs this gate on the model of the fresh read, after gate 4. The file is decoded with the **radio's**
//!    family whatever it was made for: the radio's family's validation and (gate 5) merge policy apply (spec 8.3).
//!
//!    Then gate 1b, **the migration check** (spec 8.3, ruling R18), for a file: made for the other family than the
//!    radio's (the family its signs show, whatever `--family` says, ruling R21), of unknown provenance (no sign of either: checked as if
//!    made for the other family; only class (a) hits listed, ruling R19), or with signs of both (read as `--family`,
//!    refused before the port opens without it, and checked whatever it is read as). Its report is printed; a class (a) hit (a channel that may transmit in the clear on
//!    this radio) refuses unless `--accept-clear-transmit` (or, in the TUI, the typed `clear N`) accepts it. A file
//!    made for the radio's family runs no check, and its plan and hash are as before R2. The accepted hits go into
//!    the plan hash ([`plan_hash_accepted`]).
//! 3. **STORAGE INFO**: the region is ours (a foreign region or no flash map is refused with the web app's words),
//!    and GET_VIEW `cps.openfw_eeprom` is 0x700000, the base every address here assumes.
//! 4. **Chip UID, fresh read, chip UID.** The editor regions are read into *have*. If the UID read after differs
//!    from the one before (a radio swapped mid-read), the read is done again; a second change refuses.
//! 5. **Settings-area merge** (not for `--touch`, which never sends 0xE000): `area_for_write` with no base (a file
//!    sent as it is, the Task 4 note) and the file's channel-mode tags forced; any [`AreaConflict`] refuses, naming
//!    the key ID where it has one; `apply_area`; then `image_would_keep` refuses a settings sector the firmware would
//!    ACK and silently not write. `key_changes` go to the confirmation, and a key the write would delete or replace
//!    refuses unless `--replace-keys` is given; so does a Bad radio area being replaced (its keys cannot be named),
//!    which the confirmation also warns about.
//! 6. **Plan.** *have*'s VFO window 0x7590..0x7600 overlaid on *want* (migrate.js :79/:132), `plan`, *have*'s VFO
//!    window added as a run whenever sector 0x7000 is written (`X 1` loads the stored bytes, which would revert the
//!    live VFO), `make_framable`, `cps::preflight`. An empty plan says "the radio already holds this codeplug" and
//!    exits 0 having sent nothing.
//! 7. **Backup**: *have*, the full image, through the safe writer (never overwrites, 0600), by default in
//!    `DATA/radios/<UID>/backups/` (the UID read above). A failure sends nothing.
//! 8. **Typed confirmation**: the radio (board, the last four hex digits of its chip UID), the file, `--keep-identity`,
//!    the plan with what each run touches (channel 1's RX and TX frequency, the settings area, ...), its hash, the
//!    time, the key changes, the warnings; the user types `write N`, N the number of sectors. Without it
//!    (`--dry-run`, no answer, stdin not a terminal) the command is a dry run: exit 0, no `X`. `--yes` takes the
//!    place of the answer, and `--expect-plan HASH` refuses unless the plan's hash ([`plan_hash`]: the runs, the
//!    chip UID and any class (a) hits accepted at gate 1b) is HASH. Then the chip UID is read once more (a radio
//!    swapped while the prompt waited refuses), and every planned sector is read again whole: a byte that differs from *have* (an edit on the keypad, a VFO tune,
//!    while the prompt waited) refuses, without re-planning.
//!
//! Only then is the permit minted and the [`WriteGuard`] opened over the same port, with the plan's ranges.
//!
//! # The fast protocol (stage 5c)
//!
//! After gate 3 the path is chosen ([`crate::fast_path::choose`]: CPS_FAST in the features and a sane CODEPLUG INFO,
//! unless `--cps`; `--touch` is X only). On the fast path gate 4 reads whole blocks (the same *have*), gate 6 is the
//! same plan with each touched sector sent as one block, gate 8 re-reads the planned blocks by CRC-32, and the permit
//! opens a [`dm32_proto::fast::FastWriteGuard`] instead, with the same ranges; see [`fast`]. The tokens, the permit and
//! the plan hash are the ones above.
//!
//! # What makes the permit hard to mint
//!
//! The one `GatesPassed` is `Passed`, private to this file, and the two places it is built are `permit`, which takes
//! one token per gate (the gates' result types, also private here), and `permit_iddb`, which takes the DMR ID
//! database's (`iddb write`: stage 4's tokens where they apply, and its own from the child module [`iddb`], visible
//! only to it and this file). Outside this file and that child nothing can build a token, a `Passed` or a permit. Inside it, nothing enforces that a token is built only by its gate: that is this file's own
//! discipline, held by review and by `dm32-proto/tests/permit_callers.rs` (no other file mints a permit or
//! implements `GatesPassed`). Where each token is built:
//!
//! - `Identified`, `StorageOk`, `Fresh`, `BackedUp`, `Confirmed`: only in their own gate's function, for a file write
//!   and for `--touch` alike.
//! - `Checked` (gate 1): in `run_write_with`, in both branches: for a file, from `gate_encode`'s result on the
//!   file's model; for `--touch`, after gate 4, from `gate_encode`'s result on the model of the fresh read (the
//!   radio's own codeplug must pass what a write would). Either way it is built only on `Ok` from `gate_encode`.
//! - `Merged` (gate 5) and `Planned` (gate 6): for a file, in `gate_merge` and `gate_plan`. For `--touch`,
//!   `run_write_with` builds them itself, because gate 5 is skipped (a touch never sends 0xE000, and `touch_refusal`
//!   refuses that sector before the port opens) and gate 6 has no runs: `Merged` holds the fresh read as *want* with
//!   no key changes, `Planned` holds no runs and the one sector. That is safe because a touch sends no `X 2`: its
//!   permit's ranges are the one sector (`planned.touch`), and `run_touch` sends only `X 1`, `X 3`, the read-back
//!   and `C 5`, so there are no merged bytes for gate 5 or 6 to have vetted.
//!
//! `--touch` cannot prove which sector its `X 1` prepared: a stall that cuts the `X 1` after 4 bytes makes the firmware
//! prepare sector 0. The commit then rewrites sector 0 with the bytes it already holds (identical, so harmless), and
//! the read-back of the touched sector still passes.
//!
//! # Exit codes
//!
//! 0 written and verified, or nothing sent (a dry run, no confirmation, or the radio already holds the codeplug);
//! 2 usage (`--yes` refused, a file with both families' signs without `--family`); 3 refused before anything was sent
//! (any gate, class (a) hits not accepted, I/O, the backup, a plan hash that is not the expected one, the radio
//! changed while the prompt waited); 4 the encoder refused;
//! 5 the typed answer was not the sector count, nothing sent; 6 the write or its verify failed after sending (write it
//! again); 7 written and verified, but `C 5` failed.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use dm32_codeplug::Family;
use dm32_codeplug::family::{
    Hit, HitClass, ImageFamily, image_family, migration_check, migration_source,
};
use dm32_codeplug::image::{EDITOR_REGIONS, Image};
use dm32_codeplug::keyring::KeyAlg;
use dm32_codeplug::kv::{AreaState, KV_ADDR, KV_SIZE};
use dm32_codeplug::kvmerge::{
    AreaChoice, AreaConflict, KeyChange, KeyChangeKind, apply_area, area_for_write, forced_tags,
    image_would_keep, key_changes,
};
use dm32_codeplug::model::{Codeplug, decode};
use dm32_codeplug::plan::{
    PlanOpts, Run, SECTOR, VFOS, effective_want, plan, sectors, write_ranges,
};
use dm32_codeplug::validate::{ValidateOpts, encode_checked};
use dm32_proto::cps::{self, CpsReader, CpsTiming, DM32_FLASH_BASE};
use dm32_proto::guard::{GatesPassed, ReadOnlyGuard, WriteGuard, WritePermit};
use dm32_proto::identify::{Firmware, IdentifyError, Link, Timing, identify};
use dm32_proto::memory::ReadError;
use dm32_proto::serial::{OpenError, SerialTransport};
use dm32_proto::session::{DebugLink, LinkError};
use dm32_proto::storage::Region;
use dm32_proto::transport::Transport;
use dm32_proto::version::family;
use sha2::{Digest, Sha256};

use crate::codeplug_cmd::{
    EXIT_ENCODE_REFUSED, EXIT_NEEDS_FAMILY, classify_file, family_title, print_migration,
    read_regions, refusal_exit,
};
use crate::compat::{
    Access, Area, List, ReadOnlyReason, access_for_area, codeplug_family, describe, embedded_list,
};
use crate::safe_write::{CommitOps, create_partial, exists_message, finalize, hex, partial_path};
use crate::write::{
    Pacing, WriteFailure, close, verify_with, write_verify_close_noted, x_write_secs,
};

pub mod fast;
pub mod flash;
pub mod iddb;
pub mod real_port;

/// `--yes` refused (on a real port without `RFTUI_ALLOW_SCRIPTED_WRITE=1`), or another flag that cannot be met.
pub const EXIT_USAGE: i32 = 2;
/// Refused or failed before anything was sent: a gate, the file, the port, the read, the backup.
pub const EXIT_REFUSED: i32 = 3;
/// The typed answer was not the number of sectors: nothing was sent.
pub const EXIT_NOT_CONFIRMED: i32 = 5;
/// The write or its verify failed after something was sent: the radio may hold a mix of old and new sectors.
pub const EXIT_WRITE_FAILED: i32 = 6;
/// Written and verified; the closing `C 5` was not answered as expected.
pub const EXIT_CLOSE_FAILED: i32 = 7;

/// The environment variable that lets `--yes` drive a real port.
pub const ALLOW_SCRIPTED_WRITE: &str = "RFTUI_ALLOW_SCRIPTED_WRITE";

/// The variable's old name: refused where the switch is read, never honoured.
pub const OLD_ALLOW_SCRIPTED_WRITE: &str = "DM32_ALLOW_SCRIPTED_WRITE";

/// The board names the web app's codeplug editor knows as the DM-32UV (data/radios.json `codeplug.names`), compared
/// without case.
pub const DM32_BOARDS: [&str; 3] = ["DM-32", "DM-32UV", "dm32"];

/// Where the open-firmware "EEPROM" image sits in the radio's data flash: every address here is relative to it.
const OPENFW_EEPROM: u32 = DM32_FLASH_BASE;
/// GET_VIEW sections (debuglink.h): `storage` and `cps`.
const VIEW_STORAGE: u8 = 9;
const VIEW_CPS: u8 = 27;
const CMD_GET_VIEW: u8 = 0x09;
/// Full codeplug image sizes `write --file` takes (as `import-csv`'s base): at least the network `codeplug.bin`,
/// never a 16 MiB flash dump.
const TFTP_SIZE: usize = 0xAEE60;
const FLASH_16MIB: usize = 0x100_0000;

/// The radio's words, from the web app (en/codeplug, `editor.storage.text`, `editor.radio_err.no_storage`,
/// `editor.radio_err.programming_locked`, `editor.radio_err.unknown_radio`, `editor.write_nothing`).
const FOREIGN_TEXT: &str = "The radio still holds data from its original firmware in the area where RadioFoundry \
     stores its settings. Until that area is prepared, the radio cannot store a codeplug, and it does not keep its \
     settings when turned off. Prepare it with the web app's Codeplug Editor (Write to Radio offers it); rf-tui does \
     not.";
const NO_STORAGE_TEXT: &str = "This radio's memory chip is smaller than RadioFoundry needs to store a codeplug, so \
     the Codeplug Editor cannot read or write it. The radio does not keep its settings when turned off.";
const LOCKED_TEXT: &str = "Programming is locked. On the radio, open Settings \u{2192} My radio \u{2192} Unlock or \
     relock programming, enter your PIN, and try again.";
/// `editor.write_nothing`, without the radio's name.
pub const NOTHING_TO_WRITE: &str = "the radio already holds this codeplug";
/// The line before the typed confirmation (Task 6: a VFO tune between the read and the commit of sector 0x7000 is
/// reverted, and one after the commit fails the verify).
///
/// The race the re-read after the confirmation cannot close: every planned sector is read again before the first is
/// written, so a change to a planned byte between its sector's re-read and that sector's write is overwritten with the
/// approved bytes, unseen. The window is milliseconds for a one-sector plan, and roughly (N-1) x 0.4-0.85 s for the
/// last of N sectors.
pub const DONT_TOUCH: &str = "Don't touch the radio until the write finishes (a VFO change in that window is \
     reverted). Keep it connected and on.";
/// What a failed write or verify leaves (Task 6: the radio's session end loads what it holds, `C 5` or not).
pub const AFTER_FAILURE: &str =
    "the radio will load what it now holds when its session ends; write it again";
/// A write that stopped at its first `X 1` (programming locked, the storage busy, ...): no sector of it was committed.
pub const NOTHING_COMMITTED: &str = "the radio refused the write at its first X 1 (programming locked, or a lost reply \
     to that X 1 followed by a refused retry): nothing was committed; if programming is not locked, run the write again, \
     which converges";
/// Gate 8's re-read found the radio changed after the read (an edit on the keypad, a VFO tune).
pub const CHANGED_AT_PROMPT: &str =
    "the radio changed while the prompt waited; nothing was sent; run the write again";
/// Gate 5's refusal of a Bad area being replaced without `--replace-keys`: `key_changes` cannot name keys in an area it
/// cannot read, so the flag is required on the warning itself.
pub const BAD_AREA_NEEDS_FLAG: &str = "the radio's settings area is unreadable; replacing it loses any keys in it; pass \
     --replace-keys";
/// The Task 4 carry: a Bad radio area that the write replaces.
pub const BAD_AREA_WARNING: &str = "the radio's settings area is unreadable and will be replaced; any keys in it are \
     lost";

/// Whether a port's transport is the simulated radio: the only kind `--yes` may drive without
/// `RFTUI_ALLOW_SCRIPTED_WRITE=1` and `--expect-plan`. A property of the type, so a port path can never claim it.
/// `SimRadio`'s (true) is in `sim.rs`; `dm32-proto/tests/permit_callers.rs` allows `impl Simulated for` only there,
/// here (`SerialTransport`, false) and in the tests' shared sim ports.
pub trait Simulated {
    const SIMULATED: bool;
    /// The simulated operator switches the radio on at the boot ROM path's first read; `held` puts that off while the
    /// tool still talks to the running firmware (the migration check's codeplug read before `flash recover`'s boot ROM
    /// prompts), and `false` gives it back. A real port: nothing (the operator is real).
    fn hold_switch_on(&mut self, _held: bool) {}
}

impl Simulated for SerialTransport {
    const SIMULATED: bool = false;
}

/// A real port with the read-only guard off, for the flasher's stub link (`gates/flash.rs`, gate 0).
impl<T: Transport> Simulated for dm32_proto::guard::StubPort<T> {
    const SIMULATED: bool = false;
}

/// What to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteWhat {
    /// A full codeplug image file.
    File(PathBuf),
    /// `--touch SECTOR`: an idempotent `X 1` / `X 3` of one sector (image address), for the first real rung.
    Touch(u32),
}

/// The command's flags.
#[derive(Debug, Clone)]
pub struct WriteRequest {
    pub what: WriteWhat,
    pub keep_identity: bool,
    /// The backup's path; `None`: [`default_backup_path`] in the radio's folder under [`WriteEnv::data_dir`].
    pub backup: Option<PathBuf>,
    pub dry_run: bool,
    /// Confirmed without the typed answer.
    pub yes: bool,
    /// `RFTUI_ALLOW_SCRIPTED_WRITE=1` was set: `--yes` may drive a real port (with `expect_plan`).
    pub allow_scripted: bool,
    /// `--expect-plan`: the [`plan_hash`] a dry run showed; the write refuses unless the fresh plan's is the same.
    pub expect_plan: Option<String>,
    /// `--replace-keys`: a write may delete or replace keys the radio holds.
    pub replace_keys: bool,
    /// `--cps`: the stage 4 X path even when the radio offers the fast protocol ([`crate::fast_path`]).
    pub cps: bool,
    /// `--family`: the firmware family a file with signs of both families (Mixed) was made for; without it such a file
    /// is refused. A file with one family's signs is checked as made for that family whatever this says (ruling R21,
    /// with a notice when it contradicts them); a file with neither (Neutral) as if made for the other family (R18).
    pub family: Option<Family>,
    /// `--accept-clear-transmit`: the migration check's class (a) hits (channels that would transmit in the clear) are
    /// accepted; without it, or `clear_by_typing`, a write with any refuses.
    pub accept_clear_transmit: bool,
    /// The class (a) hits may be accepted by typing `clear N` (N the number of them) at a prompt instead: the TUI,
    /// whose answers come from its input line. The CLI takes only `accept_clear_transmit`.
    pub clear_by_typing: bool,
    /// `--accept-unknown-build`: an upstream build not on the known-good list may be written after the round-trip check
    /// passed, without the typed `unknown` (a scripted write needs it; see [`gate_unknown_build`]).
    pub accept_unknown_build: bool,
}

/// What [`WriteEnv::keep_awake`] returns: held until the command returns, then dropped (which ends the assertion).
pub type KeptAwake = Box<dyn std::any::Any>;
/// [`WriteEnv::keep_awake`]'s type: told where to say what it did.
pub type KeepAwake<'a> = Box<dyn FnMut(&mut dyn Write) -> KeptAwake + 'a>;

/// Timings and waits: the defaults are the real ones; tests shorten them and move the sim's clock.
pub struct WriteEnv<'a> {
    pub identify: Timing,
    pub link_timeout: Duration,
    pub read: CpsTiming,
    /// How long each write step waits for its echo (`WriteGuard::with_reply_timeout`).
    pub reply_timeout: Duration,
    pub pacing: Pacing<'a>,
    pub commit_ops: CommitOps,
    /// The data dir a default backup goes under: `radios/<UID>/backups/`, the UID the gates read from the radio
    /// (spec §8.1). `None`: refuse without `--backup`.
    pub data_dir: Option<PathBuf>,
    /// Called once, right after the confirmation, by a write that runs a radio session the host must keep alive (the
    /// fast protocol's ends 10 s after the last request; `iddb write` on either path): keeps the computer awake,
    /// saying so on the writer given. What it returns is held until the command returns. The default is
    /// [`crate::awake::keep_awake`].
    pub keep_awake: KeepAwake<'a>,
    /// The known-good list the write's access is decided by. The default is the embedded copy; the commands set the
    /// list [`crate::known_good_fetch::ensure_fresh`] gave, the TUI the one it holds.
    pub known_good: List,
}

impl Default for WriteEnv<'_> {
    fn default() -> Self {
        Self {
            identify: Timing::default(),
            link_timeout: Duration::from_millis(1500),
            read: CpsTiming::default(),
            reply_timeout: dm32_proto::guard::REPLY_TIMEOUT,
            pacing: Pacing::default(),
            commit_ops: CommitOps::real(),
            data_dir: crate::data_dir::data_dir(),
            keep_awake: Box::new(|err| Box::new(crate::awake::keep_awake(err))),
            known_good: embedded_list(),
        }
    }
}

/// `DIR/codeplug-before-write-YYYYMMDDTHHMMSSZ.bin`, UTC.
pub fn default_backup_path(dir: &Path, now: std::time::SystemTime) -> PathBuf {
    stamped_path(dir, "codeplug-before-write", now)
}

/// `DIR/STEM-YYYYMMDDTHHMMSSZ.bin`, UTC, or `DIR/STEM-YYYYMMDDTHHMMSSZ-2.bin` (and on) when that or its `.partial` is
/// taken (ruling R9): two backups in one second each get a file. Never an existing name; [`backup_free`] still checks
/// the one returned.
fn stamped_path(dir: &Path, stem: &str, now: std::time::SystemTime) -> PathBuf {
    let secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil_from_days(days as i64);
    let base = format!(
        "{stem}-{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    );
    (1u32..)
        .map(|n| match n {
            1 => dir.join(format!("{base}.bin")),
            n => dir.join(format!("{base}-{n}.bin")),
        })
        .find(|p| p.symlink_metadata().is_err() && partial_path(p).symlink_metadata().is_err())
        .expect("an unused name")
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian (H. Hinnant's `civil_from_days`).
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

// --- the gates' tokens: each constructed in one place, its gate's function (see the module docs); all taken by
// `permit` ---

/// Gate 1: *want*, from `encode_checked`.
struct Checked {
    want: Image,
    model: Option<Codeplug>,
}
/// Gate 2: the radio's features and board.
pub(crate) struct Identified {
    /// The radio's firmware git (8 hex digits), for the messages of the round-trip fallback.
    pub(crate) git: String,
    features: String,
    board: String,
    /// The radio's codeplug family (an Unknown radio never gets here: its writes are blocked by `access_for_area`).
    pub(crate) family: Family,
    /// The radio's build is known-good for the area asked (always, on the fork). When not (an upstream build not on
    /// the list), `access` says why: the caller decides, refusing until the round-trip fallback.
    pub(crate) known_good: bool,
    pub(crate) access: Access,
}
/// Gate 3.
struct StorageOk;
/// Gate 4: the chip UID and *have*; on the fast path also every editor block whole, as read (the radio's own bytes
/// outside the editor regions included: a whole-block write sends them back unchanged).
struct Fresh {
    uid: [u32; 3],
    have: Image,
    blocks: Option<std::collections::BTreeMap<u32, [u8; dm32_proto::lz4::BLOCK]>>,
}
/// Gate 5: the image to plan from, and what the confirmation must say.
struct Merged {
    want: Image,
    keys: Vec<KeyChange>,
    bad_area: bool,
}
/// Gate 6: the runs, framable and preflighted (never empty), or a touch's one sector; on the fast path, which blocks
/// go over it and which (unframable there) over the X path.
struct Planned {
    runs: Vec<Run>,
    touch: Option<u32>,
    fast: Option<fast::FastPlan>,
}
/// Gate 7.
struct BackedUp;
/// Gate 8 (and the chip UID and every planned sector unchanged since gate 4).
struct Confirmed;

/// The one `GatesPassed`: private to this file, made only in [`permit`].
struct Passed {
    _sealed: (),
}

// SAFETY (the trait's contract): a `Passed` is made only in `permit`, which takes one token per gate. Nothing outside
// this file can make a token. Inside it, the tokens are built by their gate's function after that gate passed, except
// in `run_write_with`: `Checked` (both branches, on `Ok` from `gate_encode`) and, for `--touch` only, `Merged` and
// `Planned` (gate 5 is skipped and gate 6 has no runs; a touch sends no `X 2`, so there is nothing for them to vet).
// This is this file's discipline, not something the compiler checks (see the module docs).
#[allow(unsafe_code)]
unsafe impl GatesPassed for Passed {}

/// Every gate passed: the write permit. With [`permit_iddb`], the only calls of `WritePermit::new` in the workspace.
#[allow(clippy::too_many_arguments)] // one token per gate, which is the point
fn permit(
    _gate1_encoded: &Checked,
    _gate2_identified: Identified,
    _gate3_storage: StorageOk,
    _gate4_fresh: &Fresh,
    _gate5_merged: Merged,
    _gate6_planned: &Planned,
    _gate7_backed_up: BackedUp,
    _gate8_confirmed: Confirmed,
) -> WritePermit {
    WritePermit::new(Passed { _sealed: () })
}

/// The DMR ID database's permit (`iddb write`, [`iddb`]): stage 4's gates with the database's own tokens where the
/// codeplug's do not apply. Gate 1 (`encode_checked`) and gate 5 (the settings-area merge) have no database
/// counterpart (the file is checked, placed and planned in gates 3b and 6; a database write never sends a codeplug
/// sector, which the guard enforces); gate 3b is the radio's `openfw_end` from CODEPLUG INFO. The other call of
/// `WritePermit::new` in the workspace, in this file as `permit_callers.rs` requires.
fn permit_iddb(
    _gate2_identified: Identified,
    _gate3_storage: StorageOk,
    _gate3b_room: &iddb::Room,
    _gate4_fresh: &iddb::Fresh,
    _gate6_planned: &iddb::Planned,
    _gate7_backed_up: BackedUp,
    _gate8_confirmed: Confirmed,
) -> WritePermit {
    WritePermit::new(Passed { _sealed: () })
}

// --- helpers ---

fn refuse(err: &mut dyn Write, what: &str) -> i32 {
    let _ = writeln!(
        err,
        "refusing to write: {what}; nothing was sent to the radio"
    );
    EXIT_REFUSED
}

fn uid_of(t: &mut dyn Transport, timeout: Duration) -> Result<[u32; 3], ReadError> {
    DebugLink::new(t, timeout).info_chip().map(|c| c.uid)
}

/// GET_VIEW `section`: the text after the status, clock and next-section bytes.
fn view(t: &mut dyn Transport, timeout: Duration, section: u8) -> Result<String, LinkError> {
    let r = DebugLink::new(t, timeout).request(CMD_GET_VIEW, &[section])?;
    Ok(String::from_utf8_lossy(r.get(5..).unwrap_or_default()).into_owned())
}

fn view_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.trim())
}

fn parse_num(v: &str) -> Option<u32> {
    match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => v.parse().ok(),
    }
}

/// `storage.sector_skips` and `cps.commits`, for `--touch`.
fn counters(t: &mut dyn Transport, timeout: Duration) -> Result<(u32, u32), String> {
    let st = view(t, timeout, VIEW_STORAGE).map_err(|e| e.to_string())?;
    let c = view(t, timeout, VIEW_CPS).map_err(|e| e.to_string())?;
    let skips = view_value(&st, "storage.sector_skips").and_then(parse_num);
    let commits = view_value(&c, "cps.commits").and_then(parse_num);
    match (skips, commits) {
        (Some(s), Some(c)) => Ok((s, c)),
        _ => Err("GET_VIEW did not give storage.sector_skips and cps.commits".into()),
    }
}

fn key_line(k: &KeyChange) -> String {
    let alg = KeyAlg::from_byte(k.alg)
        .map_or_else(|| format!("alg 0x{:02X}", k.alg), |a| a.token().to_string());
    let what = match k.kind {
        KeyChangeKind::Deleted => "deleted",
        KeyChangeKind::Replaced => "replaced",
        KeyChangeKind::Added => "added",
    };
    format!("{what}: {alg} key, ID {}", k.id)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `runs` with *have*'s VFO window carried whenever sector 0x7000 is written: a run over the window is added, and runs
/// of sector 0x7000 that overlap or touch it are merged with it, their bytes taken from `want` (which holds *have*'s
/// window). Only that sector's runs: a run reaching its end would otherwise touch the next sector's first run, and the
/// merged run would cross a sector (Task 3b). Every run `plan` makes lies in one sector, so the merged one does too.
fn with_vfo_window(runs: Vec<Run>, want: &Image) -> Vec<Run> {
    let (va, vb) = (VFOS.0 as u32, VFOS.1 as u32);
    let vsector = va - va % SECTOR;
    if !runs.iter().any(|r| r.addr - r.addr % SECTOR == vsector) {
        return runs;
    }
    let (mut lo, mut hi) = (va, vb);
    let mut out: Vec<Run> = Vec::with_capacity(runs.len() + 1);
    let mut rest = Vec::new();
    for r in runs {
        if r.addr - r.addr % SECTOR == vsector && r.addr <= hi && r.end() >= lo {
            lo = lo.min(r.addr);
            hi = hi.max(r.end());
        } else {
            rest.push(r);
        }
    }
    out.extend(rest);
    out.push(Run {
        addr: lo,
        bytes: want.bytes()[lo as usize..hi as usize].to_vec(),
    });
    out.sort_by_key(|r| r.addr);
    out
}

/// `--touch`: the sector must be wholly inside one editor region, and not one the firmware treats specially.
pub fn touch_refusal(sector: u32) -> Option<String> {
    if !sector.is_multiple_of(SECTOR) {
        return Some(format!("0x{sector:05X} is not the start of a 4 KB sector"));
    }
    match sector {
        0x6000 => {
            return Some("sector 0x06000 holds KEEP_OUT, the radio's own settings block".into());
        }
        0x7000 => {
            return Some("sector 0x07000 holds the live VFO record, which a commit decodes into the settings".into());
        }
        0xE000 => {
            return Some(
                "sector 0x0E000 is the settings area, which the firmware's keep rule judges".into(),
            );
        }
        _ => {}
    }
    let (a, b) = (sector as usize, (sector + SECTOR) as usize);
    if !EDITOR_REGIONS.iter().any(|&(s, e)| a >= s && b <= e) {
        return Some(format!(
            "sector 0x{sector:05X} is not wholly inside the editor regions"
        ));
    }
    None
}

/// The flags a scripted write needs, before the port is opened: `--expect-plan` is 64 hex digits, and `--yes` on a
/// real port needs `RFTUI_ALLOW_SCRIPTED_WRITE=1` and `--expect-plan`. `Err`: the exit code, the reason written.
fn check_scripted<T: Simulated>(
    expect_plan: Option<&str>,
    yes: bool,
    dry_run: bool,
    allow_scripted: bool,
    err: &mut dyn Write,
) -> Result<(), i32> {
    if let Some(h) = expect_plan
        && !(h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        let _ = writeln!(
            err,
            "--expect-plan takes the 64 hex digits of a plan hash, as a dry run prints it"
        );
        return Err(EXIT_USAGE);
    }
    if yes && !dry_run && !T::SIMULATED && std::env::var_os(OLD_ALLOW_SCRIPTED_WRITE).is_some() {
        let _ = writeln!(
            err,
            "{OLD_ALLOW_SCRIPTED_WRITE} was renamed {ALLOW_SCRIPTED_WRITE}; nothing was sent"
        );
        return Err(EXIT_USAGE);
    }
    if yes && !dry_run && !T::SIMULATED && !(allow_scripted && expect_plan.is_some()) {
        let _ = writeln!(
            err,
            "--yes skips the typed confirmation and is for the simulated radio only; on a real port it needs \
             {ALLOW_SCRIPTED_WRITE}=1 in the environment and --expect-plan with the hash a dry run showed. Nothing \
             was sent"
        );
        return Err(EXIT_USAGE);
    }
    Ok(())
}

/// Where a write's backup goes: `--backup`'s path, or a stamped name in the radio's own folder under the data dir,
/// which needs the chip UID the gates read later (spec §8.1). Public as [`iddb::BackupTarget`], which
/// [`iddb::iddb_check`] takes already resolved.
pub enum BackupAt {
    Given(PathBuf),
    /// The data dir: the backup goes in `radios/<UID>/backups/`.
    Radio(PathBuf),
}

/// Before the port is opened: `--backup`'s path, checked free; else the data dir, or refused without one.
fn backup_target(
    given: Option<&Path>,
    data_dir: Option<&Path>,
    err: &mut dyn Write,
) -> Result<BackupAt, i32> {
    match (given, data_dir) {
        (Some(p), _) => {
            backup_free(p, err)?;
            Ok(BackupAt::Given(p.to_path_buf()))
        }
        (None, Some(d)) => Ok(BackupAt::Radio(d.to_path_buf())),
        (None, None) => Err(refuse(
            err,
            "no place for the backup (no home directory): give --backup PATH",
        )),
    }
}

/// The backup's path for the radio with chip UID `uid`: `--backup`'s, or `DATA/radios/<UID>/backups/STEM-<UTC
/// stamp>.bin`, checked free. Nothing has been written to the radio yet.
fn backup_path(
    at: &BackupAt,
    stem: &str,
    uid: &[u32; 3],
    err: &mut dyn Write,
) -> Result<PathBuf, i32> {
    match at {
        BackupAt::Given(p) => Ok(p.clone()),
        BackupAt::Radio(data) => {
            let dir = crate::data_dir::radio_backups(data, &dm32_flash::ops::uid_string(uid));
            let p = stamped_path(&dir, stem, std::time::SystemTime::now());
            backup_free(&p, err)?;
            Ok(p)
        }
    }
}

/// `path` and its `.partial` are free: a backup is never overwritten.
fn backup_free(path: &Path, err: &mut dyn Write) -> Result<(), i32> {
    for p in [path.to_path_buf(), partial_path(path)] {
        if p.symlink_metadata().is_ok() {
            let _ = writeln!(err, "{}", exists_message(&p, true));
            return Err(refuse(err, "the backup path is taken"));
        }
    }
    Ok(())
}

/// What a `codeplug write` came to, beside its exit code: exit 0 alone does not tell a write from a dry run or from a
/// radio that already held the codeplug.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    /// Written and verified (exit 0): this many sectors.
    Written { sectors: usize },
    /// Nothing sent (exit 0): `--dry-run`, no answer at the typed word, or an empty answer.
    DryRun,
    /// Nothing sent (exit 0): [`NOTHING_TO_WRITE`].
    AlreadyHeld,
    /// Any other non-zero exit but [`EXIT_CLOSE_FAILED`]: a gate refused, the answer was wrong, or the write or its
    /// verify failed. The exit code says which. (Exit 7, written and verified but the session's close failed, is
    /// `Written`: the radio holds the verified codeplug and loads it when its session ends.)
    Refused,
}

/// `codeplug write`: the gates in order over the port `open` gives, then the write. Returns the exit code (see the
/// module docs). `confirm` is where the typed answer is read from (the terminal; an empty reader is no answer).
#[allow(clippy::too_many_arguments)]
pub fn run_write_with<T: Transport + Simulated>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    port: &str,
    req: &WriteRequest,
    env: &mut WriteEnv<'_>,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    run_write_outcome(open, port, req, env, confirm, out, err).0
}

/// [`run_write_with`], and what it came to ([`WriteOutcome`]): the same gates, the same output, the same exit code.
/// Any non-zero exit is [`WriteOutcome::Refused`], but [`EXIT_CLOSE_FAILED`], which keeps the `Written` it reached.
#[allow(clippy::too_many_arguments)]
pub fn run_write_outcome<T: Transport + Simulated>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    port: &str,
    req: &WriteRequest,
    env: &mut WriteEnv<'_>,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> (i32, WriteOutcome) {
    let mut outcome = WriteOutcome::Refused;
    let code = run_write_gates(open, port, req, env, confirm, out, err, &mut outcome);
    if code != 0 && code != EXIT_CLOSE_FAILED {
        outcome = WriteOutcome::Refused;
    }
    (code, outcome)
}

/// The gates and the write; `outcome` is set where an exit 0 is decided (read only when the exit is 0).
#[allow(clippy::too_many_arguments)]
fn run_write_gates<T: Transport + Simulated>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    port: &str,
    req: &WriteRequest,
    env: &mut WriteEnv<'_>,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
    outcome: &mut WriteOutcome,
) -> i32 {
    // --- before the port is opened ---
    if let Err(c) = check_scripted::<T>(
        req.expect_plan.as_deref(),
        req.yes,
        req.dry_run,
        req.allow_scripted,
        err,
    ) {
        return c;
    }
    if let WriteWhat::Touch(s) = req.what {
        if req.keep_identity {
            let _ = writeln!(err, "--keep-identity does not apply to --touch");
            return EXIT_USAGE;
        }
        if let Some(why) = touch_refusal(s) {
            return refuse(err, &format!("--touch: {why}"));
        }
    }
    let backup_at = match backup_target(req.backup.as_deref(), env.data_dir.as_deref(), err) {
        Ok(at) => at,
        Err(c) => return c,
    };
    // the file is read and classified now (a bad file refuses before the port is opened) and decoded once the
    // radio's family is known
    let file_image = match &req.what {
        WriteWhat::File(p) => match load_file(p, err) {
            Ok(img) => Some(img),
            Err(c) => return c,
        },
        WriteWhat::Touch(_) => None,
    };
    // a file with both families' signs says nothing of what it was made for: --family must (spec 8.3)
    if let (Some(img), None) = (&file_image, req.family)
        && let ImageFamily::Mixed { fork, upstream } = image_family(img)
    {
        let _ = writeln!(
            err,
            "the file holds signs of both firmware families ({fork} of the fork's, {upstream} of upstream's): say \
             which it was made for, --family fork (the DM32-nxdn-p25 fork) or --family upstream (upstream \
             RadioFoundry); codeplug migrate-check lists what reads differently. Nothing was sent"
        );
        return EXIT_NEEDS_FAMILY;
    }

    let mut ro = match open(port) {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return EXIT_REFUSED;
        }
    };
    let t: &mut dyn Transport = &mut ro;

    // --- gate 2: identify ---
    let identified = match gate_identify(t, &env.identify, Area::Codeplug, &env.known_good, err) {
        Ok(i) => i,
        Err(c) => return c,
    };
    // --- gate 1: encode_checked, with the radio's features (the radio's family's validation, whatever the file was
    // made for) ---
    if let Some(n) = file_image
        .as_ref()
        .and_then(|img| family_notice(img, req.family, identified.family))
    {
        let _ = writeln!(err, "{n}");
    }
    let cross = file_image
        .as_ref()
        .and_then(|img| cross_check(img, req.family, identified.family));
    let mut checked = match file_image.map(|img| decode(&img, identified.family)) {
        Some(mut m) => match gate_encode(&mut m, &identified, out, err) {
            Ok(want) => Some(Checked {
                want,
                model: Some(m),
            }),
            Err(c) => return c,
        },
        None => None,
    };
    // --- gate 1b: a file made for the other family: the migration check, class (a) accepted or refused ---
    let accepted = match &cross {
        Some(c) => match gate_cross(c, req, confirm, out, err) {
            Ok(a) => a,
            Err(code) => return code,
        },
        None => Accepted::default(),
    };
    // --- gate 3: storage ---
    let storage = match gate_storage(t, env.link_timeout, err) {
        Ok(s) => s,
        Err(c) => return c,
    };
    // the path: the fast protocol when the radio offers it (`--touch` is X 1 / X 3 only)
    let route = match req.what {
        WriteWhat::Touch(_) => crate::fast_path::Route::X,
        WriteWhat::File(_) => crate::fast_path::choose(t, &identified.features, req.cps, true, err),
    };
    // --- gate 4: chip UID and the fresh read ---
    let fresh = match gate_fresh(t, env, route.is_fast(), err) {
        Ok(f) => f,
        Err(c) => return c,
    };
    // an upstream build not on the known-good list: the round-trip fallback, on the codeplug just read
    if !identified.known_good
        && let Err(c) = gate_unknown_build(
            req,
            &identified,
            &fresh.have,
            &env.known_good.updated,
            confirm,
            err,
        )
    {
        return c;
    }
    // --touch: gate 1 on the model of the fresh read (the radio's own codeplug must pass what a write would)
    let checked = match checked.take() {
        Some(c) => c,
        None => {
            let mut m = decode(&fresh.have, identified.family);
            match gate_encode(&mut m, &identified, out, err) {
                Ok(_) => Checked {
                    want: fresh.have.clone(),
                    model: None,
                },
                Err(c) => return c,
            }
        }
    };
    // --- gate 5: the settings area ---
    let merged = match &req.what {
        WriteWhat::File(_) => match gate_merge(&checked, &fresh, req.replace_keys, err) {
            Ok(m) => m,
            Err(c) => return c,
        },
        WriteWhat::Touch(_) => Merged {
            want: fresh.have.clone(),
            keys: Vec::new(),
            bad_area: false,
        },
    };
    // --- gate 6: the plan ---
    let planned = match req.what {
        WriteWhat::Touch(s) => Planned {
            runs: Vec::new(),
            touch: Some(s),
            fast: None,
        },
        WriteWhat::File(_) => {
            let opts = PlanOpts {
                keep_identity: req.keep_identity,
            };
            match gate_plan(&fresh, &merged, &opts, err) {
                Ok(Some(p)) => p,
                Ok(None) => {
                    let _ = writeln!(out, "{NOTHING_TO_WRITE}: nothing was sent");
                    *outcome = WriteOutcome::AlreadyHeld;
                    return 0;
                }
                Err(c) => return c,
            }
        }
    };
    // --- gate 7: the backup (by default in the radio's own folder: the UID just read) ---
    let backup = match backup_path(&backup_at, "codeplug-before-write", &fresh.uid, err) {
        Ok(p) => p,
        Err(c) => return c,
    };
    let backed_up = match gate_backup(&fresh, &backup, &env.commit_ops, out, err) {
        Ok(b) => b,
        Err(c) => return c,
    };
    // --- gate 8: the typed confirmation ---
    let n_sectors = sectors_of(&planned);
    let hash = plan_hash(&fresh.uid, &planned, &accepted.hits);
    let shown = Shown {
        board: &identified.board,
        uid: &fresh.uid,
        what: &req.what,
        keep_identity: req.keep_identity,
        replace_keys: req.replace_keys,
        hash: &hash,
        cross: cross.as_ref().map(|c| (c, &accepted)),
    };
    print_plan(&planned, &merged, &shown, out);
    if !req.yes && !req.dry_run {
        // the plan goes to stdout; the prompt to stderr, with the plan's summary again, so a confirmation never
        // happens blind
        let _ = writeln!(
            err,
            "plan hash {hash}: {} on {} (UID ...{:04X})",
            plural(sectors_of(&planned), "sector", "sectors"),
            identified.board,
            fresh.uid[2] & 0xFFFF
        );
    }
    if let Some(want) = &req.expect_plan
        && !want.eq_ignore_ascii_case(&hash)
    {
        return refuse(
            err,
            &format!(
                "the plan's hash is {hash}, not the expected {want}: the radio or the file changed since the dry run"
            ),
        );
    }
    if req.dry_run {
        let _ = writeln!(out, "dry run: nothing was sent");
        *outcome = WriteOutcome::DryRun;
        return 0;
    }
    if !req.yes {
        let _ = write!(
            err,
            "Type `write {n_sectors}` ({n_sectors} = the number of sectors) to write them, anything else to stop: "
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
                    "no confirmation (not a terminal, or no answer): a dry run, nothing was sent"
                );
                *outcome = WriteOutcome::DryRun;
                return 0;
            }
            Ok(_) if answer.is_empty() => {
                let _ = writeln!(out, "no confirmation: a dry run, nothing was sent");
                *outcome = WriteOutcome::DryRun;
                return 0;
            }
            Ok(_) if answer != format!("write {n_sectors}") => {
                let _ = writeln!(
                    err,
                    "the answer was not `write {n_sectors}`: not confirmed, nothing was sent"
                );
                return EXIT_NOT_CONFIRMED;
            }
            Ok(_) => {}
        }
    }
    // the prompt may have waited minutes: the radio on the cable must still be the one read
    match uid_of(t, env.link_timeout) {
        Ok(u) if u == fresh.uid => {}
        Ok(_) => {
            return refuse(
                err,
                "a different radio is on the cable (its chip UID changed since the read); run the write again",
            );
        }
        Err(e) => return refuse(err, &format!("cannot read the chip UID again: {e}")),
    }
    // a fast session ends 10 s after its last request: the computer must not sleep from here to the end
    let _awake = route.is_fast().then(|| (env.keep_awake)(err));
    // ... and must still hold what was read: every planned sector again, whole, through the same read path
    let rechecked = match &fresh.blocks {
        Some(blocks) => fast::recheck(t, blocks, &planned, err),
        None => recheck(t, &fresh.have, &planned, env.read, err),
    };
    if let Err(c) = rechecked {
        return c;
    }
    let confirmed = Confirmed;
    // from here an exit 0 (or EXIT_CLOSE_FAILED, every one of which comes after the verify) is the write done and
    // verified
    *outcome = WriteOutcome::Written { sectors: n_sectors };

    // --- every gate passed ---
    let ranges: Vec<(u32, u32)> = match planned.touch {
        Some(s) => vec![(s, SECTOR)],
        None => planned
            .runs
            .iter()
            .map(|r| (r.addr, r.bytes.len() as u32))
            .collect(),
    };
    let have = fresh.have.clone();
    let touch = planned.touch;
    let runs = planned.runs.clone();
    let fast_plan = planned.fast.clone();
    let blocks = fresh.blocks.clone();
    let p = permit(
        &checked, identified, storage, &fresh, merged, &planned, backed_up, confirmed,
    );
    if let (Some(fp), Some(blocks)) = (fast_plan, blocks) {
        return fast::write_codeplug(ro, p, &ranges, &blocks, &have, &fp, env, &backup, out, err);
    }
    let mut guard = match WriteGuard::new(ro, p, &ranges) {
        Ok(g) => g.with_reply_timeout(env.reply_timeout),
        Err(e) => return refuse(err, &format!("the write guard refused the plan: {e}")),
    };
    match touch {
        Some(s) => run_touch(&mut guard, &have, s, env, &backup, out, err),
        None => {
            let r = {
                let cell = std::cell::RefCell::new(&mut *err);
                write_verify_close_noted(
                    &mut guard,
                    &have,
                    &runs,
                    |p| {
                        let _ = writeln!(
                            cell.borrow_mut(),
                            "write: sector 0x{:05X} committed ({}/{})",
                            p.sector,
                            p.sectors_done,
                            p.sectors_total
                        );
                    },
                    &mut env.pacing,
                    env.read,
                    &mut |m| {
                        let _ = writeln!(cell.borrow_mut(), "write: {m}");
                    },
                )
            };
            report(r, &backup, out, err)
        }
    }
}

fn report(
    r: Result<crate::write::WriteReport, WriteFailure>,
    backup: &Path,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    match r {
        Ok(rep) => {
            let _ = writeln!(
                out,
                "written and verified: {}, {} ({} X 2 frames, {}); the radio loads the new codeplug now",
                plural(rep.sectors.len(), "sector", "sectors"),
                plural(rep.bytes, "byte", "bytes"),
                rep.frames,
                plural(rep.retries, "retry", "retries"),
            );
            0
        }
        Err(WriteFailure::Write(e)) if e.nothing_committed => {
            let _ = writeln!(err, "{e}");
            let _ = writeln!(err, "{NOTHING_COMMITTED}");
            let _ = writeln!(
                err,
                "the backup of what it held before is {}",
                backup.display()
            );
            EXIT_WRITE_FAILED
        }
        Err(WriteFailure::Write(e)) => {
            let _ = writeln!(err, "{e}");
            let _ = writeln!(err, "{AFTER_FAILURE}");
            let _ = writeln!(
                err,
                "the backup of what it held before is {}",
                backup.display()
            );
            EXIT_WRITE_FAILED
        }
        Err(WriteFailure::Verify(e)) => {
            // the verify error's own words end with AFTER_FAILURE
            let _ = writeln!(err, "{e}");
            let _ = writeln!(
                err,
                "the backup of what it held before is {}",
                backup.display()
            );
            EXIT_WRITE_FAILED
        }
        Err(e @ WriteFailure::Close(_)) => {
            let _ = writeln!(err, "{e}");
            EXIT_CLOSE_FAILED
        }
    }
}

/// `--touch`: `X 1`, `X 3` (no `X 2`: the sector is rewritten as it is), a whole-sector read-back that must equal
/// *have*, `C 5`. It cannot prove which sector `X 1` prepared (a stall cutting the `X 1` after 4 bytes makes the
/// firmware prepare sector 0; that rewrite is identical and harmless, and the read-back still passes); GET_VIEW `storage.sector_skips` and `cps.commits` before and after.
fn run_touch<T: Transport>(
    guard: &mut WriteGuard<T>,
    have: &Image,
    sector: u32,
    env: &WriteEnv<'_>,
    backup: &Path,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let bk = |err: &mut dyn Write| {
        let _ = writeln!(
            err,
            "the backup of what it held before is {}",
            backup.display()
        );
    };
    let before = match counters(guard, env.link_timeout) {
        Ok(c) => c,
        Err(e) => return refuse(err, &format!("--touch: {e}")),
    };
    if let Err(e) = guard.prepare(sector) {
        let _ = writeln!(err, "--touch: sector 0x{sector:05X}: {e}");
        let _ = writeln!(err, "{NOTHING_COMMITTED}");
        bk(err);
        return EXIT_WRITE_FAILED;
    }
    if let Err(e) = guard.commit() {
        let _ = writeln!(err, "--touch: sector 0x{sector:05X}: {e}");
        let _ = writeln!(err, "{AFTER_FAILURE}");
        bk(err);
        return EXIT_WRITE_FAILED;
    }
    // a run of the sector's own bytes: verify reads the whole sector back and compares it with `have`
    let probe = [Run {
        addr: sector,
        bytes: have.bytes()[sector as usize..(sector + SECTOR) as usize].to_vec(),
    }];
    let ok = match verify_with(guard, have, &probe, env.read) {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(err, "--touch: {e}");
            bk(err);
            return EXIT_WRITE_FAILED;
        }
    };
    if let Err(e) = close(guard, ok) {
        let _ = writeln!(err, "--touch: rewritten and verified, but C 5 failed: {e}");
        bk(err);
        return EXIT_CLOSE_FAILED;
    }
    let after = match counters(guard, env.link_timeout) {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(out, "touched sector 0x{sector:05X}: rewritten and verified");
            let _ = writeln!(err, "--touch: counters after: {e}");
            return 0;
        }
    };
    let _ = writeln!(
        out,
        "touched sector 0x{sector:05X}: rewritten and verified; storage.sector_skips {} -> {} ({:+}), cps.commits {} \
         -> {} ({:+})",
        before.0,
        after.0,
        i64::from(after.0) - i64::from(before.0),
        before.1,
        after.1,
        i64::from(after.1) - i64::from(before.1),
    );
    if (after.0, after.1) != (before.0 + 1, before.1 + 1) {
        let _ = writeln!(
            out,
            "note: an identical-sector rewrite is expected to give +1 and +1"
        );
    }
    0
}

/// The file: a full codeplug image (as `import-csv`'s base).
fn load_file(p: &Path, err: &mut dyn Write) -> Result<Image, i32> {
    let bytes = std::fs::read(p).map_err(|e| {
        let _ = writeln!(err, "cannot read {}: {e}", p.display());
        EXIT_REFUSED
    })?;
    if bytes.len() < TFTP_SIZE || bytes.len() == FLASH_16MIB {
        return Err(refuse(
            err,
            &format!(
                "{} is a {}-byte file, not a full codeplug image (from `codeplug read` or `import-csv`)",
                p.display(),
                bytes.len()
            ),
        ));
    }
    let (img, warn) =
        classify_file(&bytes).map_err(|e| refuse(err, &format!("{}: {e}", p.display())))?;
    if let Some(w) = warn {
        let _ = writeln!(err, "warning: {w}");
    }
    Ok(img)
}

/// A file on its way to a radio of the other family (or of unknown provenance, or with both families' signs): what
/// the migration check made of it. The flash gates ([`flash`]) make one of the radio's own codeplug on its way to the
/// image's family (R3 ruling 8.1).
pub(crate) struct CrossCheck {
    /// The family the hits are read from (`migration_source`).
    pub(crate) source: Family,
    /// The radio's family (for a firmware install: the image's, the family the radio will run).
    pub(crate) to: Family,
    /// The line under the heading: why the file is checked as made for `source`.
    note: Option<String>,
    /// A file of unknown provenance (no sign of either family, ruling R18): only its class (a) hits are listed
    /// (ruling R19); the rest would be guesses about a family it may never have been made for.
    pub(crate) neutral: bool,
    pub(crate) hits: Vec<Hit>,
}

impl CrossCheck {
    /// The migration check's report (stdout), as `codeplug migrate-check` prints it.
    pub(crate) fn print(&self, out: &mut dyn Write) {
        print_migration(
            self.source,
            self.to,
            self.note.as_deref(),
            &self.hits,
            self.neutral,
            out,
        );
    }

    /// Its class (b) and (c) hits, counted (`class (b) and (c) not listed` for a file of unknown provenance).
    pub(crate) fn rest(&self) -> String {
        if self.neutral {
            return "class (b) and (c) not listed".to_string();
        }
        let n = |k: HitClass| self.hits.iter().filter(|h| h.class == k).count();
        format!("{} class (b), {} class (c)", n(HitClass::B), n(HitClass::C))
    }
}

/// The class (a) hits a write goes ahead with, and how they were accepted (none: there were none).
#[derive(Default)]
pub(crate) struct Accepted {
    pub(crate) hits: Vec<Hit>,
    pub(crate) how: &'static str,
    /// A dry run that binds its class (a) hits without accepting them (the flash gates, R3 ruling 8.2): the write
    /// will need the acceptance.
    pub(crate) pending: bool,
}

/// How class (a) hits may be accepted ([`accept_class_a`]).
pub(crate) struct Acceptance {
    /// `--accept-clear-transmit`.
    pub(crate) flag: bool,
    /// The typed `clear N` (the TUI only).
    pub(crate) by_typing: bool,
    pub(crate) yes: bool,
    pub(crate) dry_run: bool,
    /// A dry run lists and binds the class (a) hits instead of refusing (the flash gates, R3 ruling 8.2); R2's
    /// codeplug write refuses them on a dry run too.
    pub(crate) dry_run_binds: bool,
    /// A firmware install: the hits are about the radio once it runs the image's family, not as it is now.
    pub(crate) install: bool,
}

/// The migration check of writing `img` to a radio of family `to` (spec 8.3, rulings R18, R21). The family the hits
/// are read from:
///
/// - a file with one family's signs (Fork or Upstream): that family, whatever `--family` says (ruling R21: the
///   markers are evidence, the flag an assertion; a fork-marked image said to be upstream's must still be checked on
///   an upstream radio);
/// - a file with neither family's signs (Neutral): no known provenance, so checked as if made for the other family
///   (ruling R18; a plain FM/DMR image has no class (a) hit then, and writes as before R2);
/// - a file with both (Mixed): read as `--family` (required before the port opens), and checked whatever that is
///   (`migration_source`).
///
/// `None`: made for `to` and not mixed, so nothing reads differently and nothing is checked (the plan and its hash
/// are as before R2).
pub(crate) fn cross_check(img: &Image, flag: Option<Family>, to: Family) -> Option<CrossCheck> {
    cross_check_of(img, flag, to, "the file")
}

/// [`cross_check`], its notes naming the image `what` (`the file`; the flash gates: `the radio's codeplug`).
pub(crate) fn cross_check_of(
    img: &Image,
    flag: Option<Family>,
    to: Family,
    what: &str,
) -> Option<CrossCheck> {
    let (from, neutral) = match image_family(img) {
        ImageFamily::Fork { .. } => (Family::Fork, false),
        ImageFamily::Upstream { .. } => (Family::Upstream, false),
        ImageFamily::Neutral => (to.other(), true),
        ImageFamily::Mixed { .. } => (flag.unwrap_or_else(|| to.other()), false),
    };
    let cp = decode(img, from);
    let source = migration_source(&cp, to)?;
    let note = if neutral {
        Some(format!(
            "{what} shows no sign of either firmware family (a plain FM/DMR codeplug, or one that does not say): \
             it is checked as if made for {}; only class (a) hits are listed here, `codeplug migrate-check --file \
             FILE --family {} --to {}` lists the rest",
            family_title(from),
            from.name(),
            to.name()
        ))
    } else if from != source {
        Some(format!(
            "{what} holds signs of both firmware families: read as {}'s, its records made for {} are checked",
            family_title(from),
            family_title(source)
        ))
    } else {
        None
    };
    Some(CrossCheck {
        source,
        to,
        note,
        neutral,
        hits: migration_check(&cp, to),
    })
}

/// A `--family` the write does not follow, in one line: one that contradicts the file's signs (ruling R21: the signs
/// decide what the migration check reads), or any given with a file that shows neither family's signs (it is read as
/// the radio's family `to` and checked as if made for the other, ruling R18, whatever `--family` says).
fn family_notice(img: &Image, flag: Option<Family>, to: Family) -> Option<String> {
    let f = flag?;
    let shown = match image_family(img) {
        ImageFamily::Fork { .. } => Family::Fork,
        ImageFamily::Upstream { .. } => Family::Upstream,
        ImageFamily::Neutral => {
            return Some(format!(
                "note: the file shows neither firmware family's signs, so --family {} is not used: it is read as the \
                 radio's ({}) and the migration check reads it as if made for {}",
                f.name(),
                family_title(to),
                family_title(to.other())
            ));
        }
        ImageFamily::Mixed { .. } => return None,
    };
    (f != shown).then(|| {
        format!(
            "note: the file shows {}'s signs: the migration check reads it as made for that family, not --family {}",
            family_title(shown),
            f.name()
        )
    })
}

/// Gate 1b: the migration check's report (stdout), then its class (a) hits (channels that may transmit in the clear
/// on this radio) accepted by `--accept-clear-transmit` or, where the request allows it (the TUI), by the typed
/// `clear N`, N the number of them; otherwise refused (exit 3, nothing sent). No class (a) hit: nothing to accept.
fn gate_cross(
    c: &CrossCheck,
    req: &WriteRequest,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<Accepted, i32> {
    c.print(out);
    let how = Acceptance {
        flag: req.accept_clear_transmit,
        by_typing: req.clear_by_typing,
        yes: req.yes,
        dry_run: req.dry_run,
        dry_run_binds: false,
        install: false,
    };
    accept_class_a(c, &how, confirm, err, &refuse)
}

/// The class (a) hits of `c` (channels that may transmit in the clear) accepted by `--accept-clear-transmit` or,
/// where `how` allows it (the TUI, not `--yes`, not a dry run), by the typed `clear N`, N the number of them; on a dry
/// run that binds them (`dry_run_binds`), listed as pending; otherwise refused with `refuse` (its exit code). No class
/// (a) hit: nothing to accept. The report itself is the caller's ([`CrossCheck::print`]).
pub(crate) fn accept_class_a(
    c: &CrossCheck,
    how: &Acceptance,
    confirm: &mut dyn BufRead,
    err: &mut dyn Write,
    refuse: &dyn Fn(&mut dyn Write, &str) -> i32,
) -> Result<Accepted, i32> {
    let class_a: Vec<Hit> = c
        .hits
        .iter()
        .filter(|h| h.class == HitClass::A)
        .cloned()
        .collect();
    let n = class_a.len();
    if n == 0 {
        return Ok(Accepted::default());
    }
    let risk = if how.install {
        format!(
            "the migration check found {} in the radio's codeplug: once the radio runs {} those channels may \
             transmit in the clear",
            plural(n, "class (a) hit", "class (a) hits"),
            family_title(c.to)
        )
    } else {
        format!(
            "the migration check found {}: on this radio ({}) those channels may transmit in the clear",
            plural(n, "class (a) hit", "class (a) hits"),
            family_title(c.to)
        )
    };
    if how.flag {
        return Ok(Accepted {
            hits: class_a,
            how: "--accept-clear-transmit",
            pending: false,
        });
    }
    if how.dry_run && how.dry_run_binds {
        return Ok(Accepted {
            hits: class_a,
            how: "",
            pending: true,
        });
    }
    if !how.by_typing || how.yes || how.dry_run {
        return Err(refuse(
            err,
            &format!("{risk}; give --accept-clear-transmit to write anyway"),
        ));
    }
    let _ = write!(
        err,
        "{risk}. Type `clear {n}` ({n} = the number of class (a) hits) to write anyway, anything else to stop: "
    );
    let _ = err.flush();
    let mut answer = String::new();
    if !matches!(confirm.read_line(&mut answer), Ok(g) if g > 0) {
        let _ = writeln!(err);
    }
    if answer.trim() != format!("clear {n}") {
        return Err(refuse(err, "the class (a) hits were not accepted"));
    }
    Ok(Accepted {
        hits: class_a,
        how: "typed `clear N`",
        pending: false,
    })
}

/// Gate 2 for a write to `area`, its access decided against `list`. An upstream build not known-good for `area` is not
/// refused here: it comes back with `known_good: false` for the caller to gate.
pub(crate) fn gate_identify(
    t: &mut dyn Transport,
    timing: &Timing,
    area: Area,
    list: &List,
    err: &mut dyn Write,
) -> Result<Identified, i32> {
    let fw = match identify(t, timing) {
        Ok(fw) => fw,
        Err(e @ (IdentifyError::NoAnswer | IdentifyError::Io(_))) => {
            return Err(refuse(err, &format!("identify: {e}")));
        }
    };
    if let Firmware::OpenFw { version, .. } = &fw
        && version.programming_locked
    {
        return Err(refuse(err, LOCKED_TEXT));
    }
    let access = access_for_area(&fw, area, list);
    let known_good = match &access {
        Access::ReadWrite => true,
        Access::ReadOnly(ReadOnlyReason::NotKnownGood { .. }) => false,
        Access::ReadOnly(_) => return Err(refuse(err, &describe(&access))),
    };
    let Firmware::OpenFw {
        version,
        via: Link::DebugLink,
        ..
    } = fw
    else {
        return Err(refuse(err, "the radio did not answer over the debug link"));
    };
    if !DM32_BOARDS
        .iter()
        .any(|b| b.eq_ignore_ascii_case(&version.board))
    {
        return Err(refuse(
            err,
            &format!(
                "the radio reports itself as {}, which the codeplug editor does not know (it knows {})",
                if version.board.is_empty() {
                    "?"
                } else {
                    &version.board
                },
                DM32_BOARDS.join(", ")
            ),
        ));
    }
    // `access_for_area` passed, so the family is known; an Unknown one is refused here too, should that ever change
    let Some(cp_family) = codeplug_family(Some(family(&version))) else {
        return Err(refuse(
            err,
            &describe(&Access::ReadOnly(ReadOnlyReason::UnknownFamily {
                radio_git: version.git.clone(),
            })),
        ));
    };
    let _ = writeln!(err, "radio: {}, firmware {}", version.board, version.git);
    Ok(Identified {
        git: version.git.clone(),
        features: version.features.join(","),
        board: version.board.clone(),
        family: cp_family,
        known_good,
        access,
    })
}

fn gate_encode(
    m: &mut Codeplug,
    id: &Identified,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<Image, i32> {
    match encode_checked(m, &ValidateOpts::connected(&id.features)) {
        Ok(img) => Ok(img),
        Err(r) => {
            let c = refusal_exit(&r, false, out, err);
            let _ = writeln!(err, "nothing was sent to the radio");
            Err(if c == EXIT_ENCODE_REFUSED {
                EXIT_ENCODE_REFUSED
            } else {
                EXIT_REFUSED
            })
        }
    }
}

fn gate_storage(
    t: &mut dyn Transport,
    timeout: Duration,
    err: &mut dyn Write,
) -> Result<StorageOk, i32> {
    match DebugLink::new(t, timeout).storage_info() {
        Ok(st) => match st.region {
            Region::Ours => {}
            Region::Foreign => return Err(refuse(err, FOREIGN_TEXT)),
            Region::None => return Err(refuse(err, NO_STORAGE_TEXT)),
            Region::Other(n) => {
                return Err(refuse(
                    err,
                    &format!("the radio's storage region is of an unknown kind ({n})"),
                ));
            }
        },
        Err(ReadError::Link(LinkError::Status { .. } | LinkError::ErrorFrame { .. })) => {
            // STORAGE answers "unavailable" with no flash map (the web app's `nomap`)
            return Err(refuse(err, NO_STORAGE_TEXT));
        }
        Err(e) => return Err(refuse(err, &format!("STORAGE INFO: {e}"))),
    }
    let text =
        view(t, timeout, VIEW_CPS).map_err(|e| refuse(err, &format!("GET_VIEW cps: {e}")))?;
    match view_value(&text, "cps.openfw_eeprom").and_then(parse_num) {
        Some(OPENFW_EEPROM) => Ok(StorageOk),
        Some(b) => Err(refuse(
            err,
            &format!(
                "the radio keeps its codeplug at 0x{b:X}, not 0x{OPENFW_EEPROM:X}: every address here assumes \
                 0x{OPENFW_EEPROM:X}"
            ),
        )),
        None => Err(refuse(
            err,
            "the radio did not report where it keeps its codeplug (GET_VIEW cps.openfw_eeprom)",
        )),
    }
}

fn read_have(t: &mut dyn Transport, env: &WriteEnv<'_>, err: &mut dyn Write) -> Result<Image, i32> {
    match read_regions(t, env.read, err) {
        Ok(b) => Ok(Image::from_bytes(&b)),
        Err(f) => Err(refuse(
            err,
            &format!("the read failed at 0x{:06X}: {}", f.at, f.what),
        )),
    }
}

fn gate_fresh(
    t: &mut dyn Transport,
    env: &WriteEnv<'_>,
    fast: bool,
    err: &mut dyn Write,
) -> Result<Fresh, i32> {
    let uid = |t: &mut dyn Transport, err: &mut dyn Write| {
        uid_of(t, env.link_timeout)
            .map_err(|e| refuse(err, &format!("cannot read the chip UID: {e}")))
    };
    let read = |t: &mut dyn Transport, err: &mut dyn Write| {
        if fast {
            fast::read_have(t, err).map(|(h, b)| (h, Some(b)))
        } else {
            read_have(t, env, err).map(|h| (h, None))
        }
    };
    let before = uid(t, err)?;
    let (mut have, mut blocks) = read(t, err)?;
    let mut now = uid(t, err)?;
    if now != before {
        let _ = writeln!(
            err,
            "the chip UID changed during the read (another radio on the cable?): reading again"
        );
        (have, blocks) = read(t, err)?;
        let again = uid(t, err)?;
        if again != now {
            return Err(refuse(
                err,
                "the chip UID changed again during the second read; check the cable and the radio",
            ));
        }
        now = again;
    }
    Ok(Fresh {
        uid: now,
        have,
        blocks,
    })
}

fn gate_merge(
    c: &Checked,
    f: &Fresh,
    replace_keys: bool,
    err: &mut dyn Write,
) -> Result<Merged, i32> {
    let model = c.model.as_ref().expect("a file's gate 1 keeps its model");
    let mut want = c.want.clone();
    // a file sent as it is: no base (Task 4), and its channel-mode tags travel with it (app.js :1155)
    let choice = match area_for_write(&want, &f.have, None, &forced_tags(model), model.family()) {
        Ok(ch) => ch,
        Err(e) => {
            let what = match e {
                AreaConflict::RadioConflict { id } => format!("radio_conflict (key ID {id}): {e}"),
                AreaConflict::RadioArea => format!("radio_area: {e}"),
                _ => format!("the settings area: {e}"),
            };
            return Err(refuse(err, &what));
        }
    };
    apply_area(&mut want, &choice, &f.have);
    if image_would_keep(&f.have, &want) {
        return Err(refuse(
            err,
            "the radio would acknowledge the settings area (0xE000) and silently not write it (its area is newer, or \
             valid while the new one is not)",
        ));
    }
    let sector = &want.bytes()[KV_ADDR..KV_ADDR + KV_SIZE];
    let replaced = sector != &f.have.bytes()[KV_ADDR..KV_ADDR + KV_SIZE];
    let bad_area = replaced && decode(&f.have, model.family()).kv_state() == AreaState::Bad;
    let keys = if matches!(choice, AreaChoice::Radio) {
        Vec::new()
    } else {
        key_changes(&f.have, sector, model.family())
    };
    let lost: Vec<String> = keys
        .iter()
        .filter(|k| k.kind != KeyChangeKind::Added)
        .map(key_line)
        .collect();
    if bad_area && !replace_keys {
        return Err(refuse(err, BAD_AREA_NEEDS_FLAG));
    }
    if !lost.is_empty() && !replace_keys {
        return Err(refuse(
            err,
            &format!(
                "the write would delete or replace keys the radio holds ({}); give --replace-keys to allow it",
                lost.join("; ")
            ),
        ));
    }
    Ok(Merged {
        want,
        keys,
        bad_area,
    })
}

/// `Ok(None)`: nothing differs.
fn gate_plan(
    f: &Fresh,
    m: &Merged,
    opts: &PlanOpts,
    err: &mut dyn Write,
) -> Result<Option<Planned>, i32> {
    let mut want = effective_want(&f.have, &m.want, opts);
    // the live VFO, as read, never anything the file holds (migrate.js :79/:132)
    want.bytes_mut()[VFOS.0..VFOS.1].copy_from_slice(&f.have.bytes()[VFOS.0..VFOS.1]);
    let runs = plan(&f.have, &want, opts);
    if runs.is_empty() {
        return Ok(None);
    }
    let runs = with_vfo_window(runs, &want);
    let runs = cps::make_framable(&runs, &f.have);
    // on the fast path the X path frames only the blocks the fast protocol can't
    let fast = match f.blocks.as_ref().map(|b| fast::plan(b, &runs)).transpose() {
        Ok(fast) => fast,
        Err(e) => return Err(refuse(err, &e.to_string())),
    };
    let x_runs: Vec<&Run> = match &fast {
        Some(fp) => runs.iter().filter(|r| fp.is_x(r.addr)).collect(),
        None => runs.iter().collect(),
    };
    let pairs: Vec<(u32, &[u8])> = x_runs.iter().map(|r| (r.addr, &r.bytes[..])).collect();
    if let Err(e) = cps::preflight(&pairs) {
        return Err(refuse(err, &e.to_string()));
    }
    Ok(Some(Planned {
        runs,
        touch: None,
        fast,
    }))
}

/// Where a codeplug's re-encode first differs from it: the offset of the first differing byte and how many bytes the
/// differing run holds. Never the bytes (they are the radio's codeplug).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundTripDiff {
    pub first: usize,
    pub len: usize,
}

/// Whether `have`, a codeplug as read from a radio, comes back byte for byte when decoded for `family` and encoded as a
/// write would encode it (the save path's encoder). The record kinds this build does not know (a channel tag of an
/// unknown kind, a settings entry it has no name for) are kept raw by the codec and so compare like any other bytes:
/// they pass only by coming back identical, never by being dropped from both sides. Only what a write may change is
/// compared: the editor regions less the keep-out range and the live VFO window, which a write never sends.
pub fn round_trip(have: &Image, family: Family) -> Result<(), RoundTripDiff> {
    use dm32_codeplug::image::KEEP_OUT;
    let mut model = decode(have, family);
    let again = match model.encode_in_place() {
        Ok(img) => img,
        // the settings area cannot be written back (newer, full, unreadable): the whole sector is what differs
        Err(_) => {
            return Err(RoundTripDiff {
                first: KV_ADDR,
                len: KV_SIZE,
            });
        }
    };
    let (a, b) = (have.bytes(), again.bytes());
    let masked = |i: usize| {
        KEEP_OUT.iter().any(|&(s, e)| (s..e).contains(&i)) || (VFOS.0..VFOS.1).contains(&i)
    };
    let mut first: Option<usize> = None;
    let mut len = 0usize;
    for &(from, to) in &EDITOR_REGIONS {
        for i in from..to.min(a.len()).min(b.len()) {
            let differs = !masked(i) && a[i] != b[i];
            match (first, differs) {
                (None, true) => {
                    first = Some(i);
                    len = 1;
                }
                (Some(f), true) if f + len == i => len += 1,
                // a gap ends the run that was counted: the first difference and the run it starts is what is said
                _ => {}
            }
        }
        if first.is_some() {
            break;
        }
    }
    match first {
        Some(first) => Err(RoundTripDiff { first, len }),
        None => Ok(()),
    }
}

/// The warning shown before the typed word (and on a dry run and a scripted write, without the last line's prompt).
fn unknown_build_warning(git: &str, list_updated: &str) -> String {
    format!(
        "warning: this upstream build ({git}) is not on rf-tui's known-good list (list {}). rf-tui read this radio's\n\
codeplug and wrote it back identically, so it understands what is there now; it cannot know what newer firmware does\n\
with new fields. Writing is at your own risk.",
        list_updated.get(..10).unwrap_or(list_updated)
    )
}

/// The round-trip fallback, for an upstream build not on the known-good list (only [`Area::Codeplug`] has one): runs
/// only when `!identified.known_good`. The codeplug read (`have`) must decode and encode back identically
/// ([`round_trip`]), else the radio stays read-only (exit 3, naming the offset and length, no bytes). Then the
/// warning, and the typed word `unknown` (anything else, exit 5); `--accept-unknown-build` takes its place for a
/// scripted write (`--yes` without it: exit 2). A dry run shows the warning and asks nothing. Nothing has been sent.
fn gate_unknown_build(
    req: &WriteRequest,
    identified: &Identified,
    have: &Image,
    list_updated: &str,
    confirm: &mut dyn BufRead,
    err: &mut dyn Write,
) -> Result<(), i32> {
    debug_assert!(!identified.known_good);
    if let Err(d) = round_trip(have, identified.family) {
        return Err(refuse(
            err,
            &format!(
                "upstream build {} is not on rf-tui's known-good list (list {}) and rf-tui could not write this \
                 radio's codeplug back identically (it differs at offset 0x{:X}, {}): it stays read-only for codeplug",
                identified.git,
                list_updated.get(..10).unwrap_or(list_updated),
                d.first,
                plural(d.len, "byte", "bytes"),
            ),
        ));
    }
    let warning = unknown_build_warning(&identified.git, list_updated);
    if req.dry_run {
        let _ = writeln!(err, "{warning}");
        return Ok(());
    }
    if req.yes {
        if !req.accept_unknown_build {
            let _ = writeln!(
                err,
                "{warning}\nthis write is scripted (--yes): it needs --accept-unknown-build to go on with a build that is not \
                 on the list. Nothing was sent"
            );
            return Err(EXIT_USAGE);
        }
        let _ = writeln!(err, "{warning}\n--accept-unknown-build: going on");
        return Ok(());
    }
    let _ = write!(err, "{warning}\nType {UNKNOWN_WORD} to go on: ");
    let _ = err.flush();
    let mut answer = String::new();
    let got = confirm.read_line(&mut answer);
    if !matches!(got, Ok(n) if n > 0) {
        let _ = writeln!(err);
    }
    if answer.trim() != UNKNOWN_WORD {
        let _ = writeln!(
            err,
            "the answer was not `{UNKNOWN_WORD}`: not confirmed, nothing was sent"
        );
        return Err(EXIT_NOT_CONFIRMED);
    }
    Ok(())
}

/// The word that goes on with a build not on the known-good list.
const UNKNOWN_WORD: &str = "unknown";

fn gate_backup(
    f: &Fresh,
    path: &Path,
    ops: &CommitOps,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<BackedUp, i32> {
    save_backup(f.have.bytes(), path, ops, out, err)?;
    Ok(BackedUp)
}

/// `bytes` saved at `path` through the safe writer (its directory made 0700 if missing; the file 0600; never
/// overwritten), its size and SHA-256 said. A failure refuses (exit 3): nothing has been sent.
fn save_backup(
    bytes: &[u8],
    path: &Path,
    ops: &CommitOps,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), i32> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty())
        && !dir.exists()
    {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        if let Err(e) = b.create(dir) {
            return Err(refuse(
                err,
                &format!("cannot create {} for the backup: {e}", dir.display()),
            ));
        }
    }
    let partial = partial_path(path);
    let mut file = match create_partial(&partial) {
        Ok(file) => file,
        Err(e) => {
            return Err(refuse(
                err,
                &format!("cannot create the backup {}: {e}", partial.display()),
            ));
        }
    };
    if let Err(e) = file.write_all(bytes) {
        drop(file);
        let removed = std::fs::remove_file(&partial);
        let _ = writeln!(err, "cannot write the backup {}: {e}", partial.display());
        if let Err(r) = removed {
            let _ = writeln!(
                err,
                "{} is incomplete and could not be removed: {r}",
                partial.display()
            );
        }
        return Err(refuse(err, "the backup could not be saved"));
    }
    if !finalize(
        "backup",
        file,
        &partial,
        path,
        ops,
        0,
        bytes.len() as u32,
        err,
    ) {
        return Err(refuse(err, "the backup could not be saved"));
    }
    let _ = writeln!(
        out,
        "backup: {} ({} bytes) sha256 {}",
        path.display(),
        bytes.len(),
        hex(&Sha256::digest(bytes))
    );
    Ok(())
}

/// What the confirmation shows besides the plan.
struct Shown<'a> {
    board: &'a str,
    uid: &'a [u32; 3],
    what: &'a WriteWhat,
    keep_identity: bool,
    replace_keys: bool,
    hash: &'a str,
    /// The migration check, when the file was checked, and the class (a) hits accepted.
    cross: Option<(&'a CrossCheck, &'a Accepted)>,
}

fn sectors_of(p: &Planned) -> usize {
    match p.touch {
        Some(_) => 1,
        None => sectors(&p.runs).len(),
    }
}

/// The plan's hash: SHA-256 over `dm32-tui plan v1\n`, the chip UID (three u32, little-endian), then for a write each
/// run as `R`, its address and length (u32 LE each) and its bytes, in order; for `--touch`, `T` and the sector (u32
/// LE). The same radio, holding the same codeplug, with the same file and flags, gives the same hash.
pub fn plan_hash_of(uid: &[u32; 3], runs: &[Run], touch: Option<u32>) -> String {
    hash_runs(b"dm32-tui plan v1\n", uid, runs, touch)
}

/// [`plan_hash_of`] under another first line (`domain`), so a database plan's hash can never equal a codeplug plan's.
fn hash_runs(domain: &[u8], uid: &[u32; 3], runs: &[Run], touch: Option<u32>) -> String {
    let mut h = Sha256::new();
    h.update(domain);
    for w in uid {
        h.update(w.to_le_bytes());
    }
    match touch {
        Some(s) => {
            h.update(b"T");
            h.update(s.to_le_bytes());
        }
        None => {
            for r in runs {
                h.update(b"R");
                h.update(r.addr.to_le_bytes());
                h.update((r.bytes.len() as u32).to_le_bytes());
                h.update(&r.bytes);
            }
        }
    }
    hex(&h.finalize())
}

/// The plan's hash with the class (a) hits a write across the families goes ahead with: with none, exactly
/// [`plan_hash_of`] (every plan without an accepted hit keeps its hash); with some, SHA-256 over `dm32-tui plan v1
/// accepted\n`, [`plan_hash_of`]'s hex, then for each hit in order `A`, its id, a NUL, its item and a newline. So
/// `--expect-plan` binds the accepted set: another set of hits, or none, gives another hash.
pub fn plan_hash_accepted(
    uid: &[u32; 3],
    runs: &[Run],
    touch: Option<u32>,
    accepted: &[Hit],
) -> String {
    accepted_hash(&plan_hash_of(uid, runs, touch), accepted)
}

/// [`plan_hash_accepted`]'s rule over any plan's hash `plain` (a codeplug plan's, or a flash plan's: R3): with no
/// accepted hit, `plain` itself; with some, SHA-256 over `dm32-tui plan v1 accepted\n`, `plain`, then for each hit in
/// order `A`, its id, a NUL, its item and a newline.
pub fn accepted_hash(plain: &str, accepted: &[Hit]) -> String {
    if accepted.is_empty() {
        return plain.to_string();
    }
    let mut h = Sha256::new();
    h.update(b"dm32-tui plan v1 accepted\n");
    h.update(plain.as_bytes());
    for a in accepted {
        h.update(b"A");
        h.update(a.id.as_bytes());
        h.update([0]);
        h.update(a.item.as_bytes());
        h.update(b"\n");
    }
    hex(&h.finalize())
}

fn plan_hash(uid: &[u32; 3], p: &Planned, accepted: &[Hit]) -> String {
    plan_hash_accepted(uid, &p.runs, p.touch, accepted)
}

/// Gate 8's second half: every planned sector read again whole (`R 1`, as verify reads it: the radio overlays the live
/// VFO as on the first read) and compared with *have* over the write ranges. Nothing is re-planned.
fn recheck(
    t: &mut dyn Transport,
    have: &Image,
    p: &Planned,
    timing: CpsTiming,
    err: &mut dyn Write,
) -> Result<(), i32> {
    let secs = match p.touch {
        Some(s) => vec![s],
        None => sectors(&p.runs),
    };
    let ranges = write_ranges();
    let mut reader = CpsReader::new(t, timing);
    for s in secs {
        let got = reader
            .read_range(
                1,
                DM32_FLASH_BASE + s,
                SECTOR,
                SECTOR as u16,
                &mut |_, _| {},
            )
            .map_err(|e| refuse(err, &format!("cannot read sector 0x{s:05X} again: {e}")))?;
        if got.len() != SECTOR as usize {
            return Err(refuse(
                err,
                &format!("sector 0x{s:05X} read again came short"),
            ));
        }
        let lo = s as usize;
        let differs = (lo..lo + SECTOR as usize).find(|&a| {
            ranges.iter().any(|&(x, y)| (x..y).contains(&a)) && got[a - lo] != have.bytes()[a]
        });
        if let Some(a) = differs {
            let _ = writeln!(err, "{CHANGED_AT_PROMPT} (first at 0x{a:05X})");
            return Err(EXIT_REFUSED);
        }
    }
    Ok(())
}

/// What the byte at image address `a` is, in the codeplug's terms: (record, field), or `None` where this does not
/// know (the address alone is shown then). Numbers only, never a name: a name is the user's.
fn what_at(a: usize, zone_layout: u8) -> Option<(String, Option<&'static str>)> {
    use dm32_codeplug::records::{
        APRS_BASE, APRS_SIZE, CH_PER_BANK, CH_SIZE, CONTACT_SIZE, CONTACTS, DTMF_CONTACTS,
        DTMF_SIZE, LIST_COUNTS, LIST_SIZE, LISTS, MAX_APRS, MAX_CONTACTS, MAX_DTMF, MAX_RX_LISTS,
        MAX_ZONES, ZONE_BITMAP, ZONE_DATA, ZONE_LAYOUT, channel_offset, zone_is_80,
    };
    // plan.rs IDENTITY: the radio's name and DMR ID (model.rs GENERAL, 0xE0..0xEC) and the boot text (BOOT_TEXT,
    // 0x7540..0x7560); the constants are crate-private there
    const IDENTITY: (usize, usize) = (0xE0, 0xEC);
    const BOOT_TEXT: (usize, usize) = (0x7540, 0x7560);
    let within = |lo: usize, n: usize, size: usize| {
        (a >= lo && a < lo + n * size).then(|| ((a - lo) / size, (a - lo) % size))
    };
    for bank in 0..8usize {
        let (bitmap, _, first) = channel_offset((bank * CH_PER_BANK + 1) as u16);
        if (bitmap..bitmap + 16).contains(&a) {
            return Some((format!("channel bank {bank} in-use bits"), None));
        }
        if let Some((k, off)) = within(first, CH_PER_BANK, CH_SIZE) {
            let field = match off {
                0x00..0x10 => "name",
                0x10..0x14 => "RX frequency",
                0x14..0x18 => "TX frequency",
                0x18 => "mode",
                0x19 => "power",
                _ => "other fields",
            };
            return Some((
                format!("channel {}", bank * CH_PER_BANK + k + 1),
                Some(field),
            ));
        }
    }
    if (ZONE_BITMAP..ZONE_DATA).contains(&a) {
        return Some(("zone in-use bits".into(), None));
    }
    if a == ZONE_LAYOUT {
        return Some(("zone layout byte".into(), None));
    }
    // the record size follows the layout byte of the image written (80 or 16 channels a zone)
    let stride = 16 + 2 * if zone_is_80(zone_layout) { 80 } else { 16 };
    if let Some((k, _)) = within(ZONE_DATA, MAX_ZONES, stride) {
        return Some((format!("zone {}", k + 1), None));
    }
    if let Some((k, _)) = within(CONTACTS, MAX_CONTACTS as usize, CONTACT_SIZE) {
        return Some((format!("contact {}", k + 1), None));
    }
    if (LIST_COUNTS..LIST_COUNTS + MAX_RX_LISTS as usize).contains(&a) {
        return Some(("RX list sizes".into(), None));
    }
    if let Some((k, _)) = within(LISTS, MAX_RX_LISTS as usize, LIST_SIZE) {
        return Some((format!("RX list {}", k + 1), None));
    }
    if let Some((k, _)) = within(DTMF_CONTACTS, MAX_DTMF as usize, DTMF_SIZE) {
        return Some((format!("DTMF contact {}", k + 1), None));
    }
    if let Some((k, _)) = within(APRS_BASE, MAX_APRS as usize, APRS_SIZE) {
        return Some((format!("APRS configuration {}", k + 1), None));
    }
    if (IDENTITY.0..IDENTITY.1).contains(&a) {
        return Some(("radio name and DMR ID".into(), None));
    }
    if (BOOT_TEXT.0..BOOT_TEXT.1).contains(&a) {
        return Some(("boot text".into(), None));
    }
    if (VFOS.0..VFOS.1).contains(&a) {
        return Some(("the VFO window (the live VFO as read)".into(), None));
    }
    if (KV_ADDR..KV_ADDR + KV_SIZE).contains(&a) {
        return Some(("settings area".into(), None));
    }
    None
}

/// What a run touches: `channel 1 (RX frequency, TX frequency)`, `settings area`, ... in address order; bytes this
/// cannot name are shown as `other bytes`. `zone_layout` is the written image's byte at `ZONE_LAYOUT`.
pub fn run_targets(addr: u32, len: usize, zone_layout: u8) -> String {
    let mut out: Vec<(String, Vec<&'static str>)> = Vec::new();
    let mut unknown = false;
    for a in addr as usize..addr as usize + len {
        match what_at(a, zone_layout) {
            Some((rec, field)) => {
                if out.last().is_none_or(|(r, _)| *r != rec) {
                    out.push((rec, Vec::new()));
                }
                let fields = &mut out.last_mut().expect("pushed").1;
                if let Some(f) = field
                    && !fields.contains(&f)
                {
                    fields.push(f);
                }
            }
            None => unknown = true,
        }
    }
    let mut parts: Vec<String> = out
        .into_iter()
        .map(|(r, f)| {
            if f.is_empty() {
                r
            } else {
                format!("{r} ({})", f.join(", "))
            }
        })
        .collect();
    if unknown {
        parts.push("other bytes".into());
    }
    parts.join(", ")
}

fn print_plan(p: &Planned, m: &Merged, sh: &Shown<'_>, out: &mut dyn Write) {
    let _ = writeln!(
        out,
        "radio: {}, chip UID ...{:04X}",
        sh.board,
        sh.uid[2] & 0xFFFF
    );
    match sh.what {
        WriteWhat::File(f) => {
            let _ = writeln!(out, "file: {}", f.display());
        }
        WriteWhat::Touch(_) => {
            let _ = writeln!(out, "file: none (--touch rewrites the radio's own bytes)");
        }
    }
    let _ = writeln!(
        out,
        "keep identity: {}",
        if sh.keep_identity {
            "on (the radio's name, DMR ID and boot text are kept)"
        } else {
            "off"
        }
    );
    match p.touch {
        Some(s) => {
            let _ = writeln!(
                out,
                "plan: 1 sector, 0 bytes: X 1 and X 3 of sector 0x{s:05X} (rewritten as it is, no X 2), a read-back, \
                 C 5"
            );
            let _ = writeln!(out, "estimated time: about {:.1} s", x_write_secs(1, 0));
        }
        None => {
            let secs = sectors(&p.runs);
            let bytes: usize = p.runs.iter().map(|r| r.bytes.len()).sum();
            let _ = writeln!(
                out,
                "plan: {}, {}, {}",
                plural(secs.len(), "sector", "sectors"),
                plural(bytes, "byte", "bytes"),
                plural(p.runs.len(), "run", "runs")
            );
            for s in &secs {
                let runs: Vec<&Run> = p
                    .runs
                    .iter()
                    .filter(|r| r.addr - r.addr % SECTOR == *s)
                    .collect();
                let list: Vec<String> = runs
                    .iter()
                    .map(|r| format!("0x{:05X} +{}", r.addr, r.bytes.len()))
                    .collect();
                let _ = writeln!(out, "  sector 0x{s:05X}: {}", list.join(", "));
                for r in runs {
                    let _ = writeln!(
                        out,
                        "    0x{:05X} +{}: {}",
                        r.addr,
                        r.bytes.len(),
                        run_targets(
                            r.addr,
                            r.bytes.len(),
                            m.want.bytes()[dm32_codeplug::records::ZONE_LAYOUT]
                        )
                    );
                }
            }
            match &p.fast {
                None => {
                    let _ = writeln!(
                        out,
                        "estimated time: about {:.1} s (about 0.85 s for a one-sector edit, about 1.8 KB/s for a large \
                         write)",
                        x_write_secs(secs.len(), bytes)
                    );
                }
                Some(fp) => fp.print(out),
            }
        }
    }
    let _ = writeln!(out, "plan hash: {}", sh.hash);
    if let Some((c, a)) = sh.cross {
        let class_a = if a.hits.is_empty() {
            "0 class (a)".to_string()
        } else {
            format!(
                "{} class (a) accepted ({}): these channels may transmit in the clear",
                a.hits.len(),
                a.how
            )
        };
        let _ = writeln!(
            out,
            "migration check (above), the file read as made for {}: {class_a}, {}",
            family_title(c.source),
            c.rest()
        );
    }
    if m.keys.is_empty() {
        let _ = writeln!(out, "key changes: none");
    } else {
        let _ = writeln!(
            out,
            "key changes{}:",
            if sh.replace_keys && m.keys.iter().any(|k| k.kind != KeyChangeKind::Added) {
                " (--replace-keys: keys the radio holds are deleted or replaced)"
            } else {
                ""
            }
        );
        for k in &m.keys {
            let _ = writeln!(out, "  {}", key_line(k));
        }
    }
    if m.bad_area {
        let _ = writeln!(out, "warning: {BAD_AREA_WARNING}");
    }
    let _ = writeln!(out, "{DONT_TOUCH}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use dm32_codeplug::image::CODEPLUG_SPAN;

    #[test]
    fn backup_names_are_utc_stamps() {
        let t = std::time::UNIX_EPOCH + Duration::from_secs(1_796_083_200 + 3 * 3600 + 4 * 60 + 5);
        let p = default_backup_path(Path::new("/b"), t);
        assert_eq!(
            p,
            Path::new("/b/codeplug-before-write-20261201T030405Z.bin")
        );
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }

    /// Ruling R9: two backups in the same second get two names (`-2`, then `-3`), a `.partial` counts as taken, and
    /// nothing is overwritten.
    #[test]
    fn same_second_backups_get_a_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let t = std::time::UNIX_EPOCH + Duration::from_secs(1_796_083_200 + 3 * 3600 + 4 * 60 + 5);
        let first = default_backup_path(dir.path(), t);
        assert_eq!(
            first,
            dir.path()
                .join("codeplug-before-write-20261201T030405Z.bin")
        );
        std::fs::write(&first, b"one").unwrap();
        let second = default_backup_path(dir.path(), t);
        assert_eq!(
            second,
            dir.path()
                .join("codeplug-before-write-20261201T030405Z-2.bin")
        );
        std::fs::write(partial_path(&second), b"in flight").unwrap();
        let third = default_backup_path(dir.path(), t);
        assert_eq!(
            third,
            dir.path()
                .join("codeplug-before-write-20261201T030405Z-3.bin")
        );
        let mut sink = Vec::new();
        assert!(backup_free(&third, &mut sink).is_ok());
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
    }

    #[test]
    fn the_vfo_window_rides_with_sector_0x7000_only() {
        let mut img = vec![0u8; CODEPLUG_SPAN];
        img[VFOS.0..VFOS.1].fill(0xAB);
        let want = Image::from_bytes(&img);
        let r = |addr: u32, n: usize| Run {
            addr,
            bytes: vec![0; n],
        };
        // no run in 0x7000: unchanged
        assert_eq!(
            with_vfo_window(vec![r(0x3000, 4)], &want),
            vec![r(0x3000, 4)]
        );
        // a run elsewhere in 0x7000: the window is added as its own run
        let got = with_vfo_window(vec![r(0x7540, 4)], &want);
        assert_eq!(got.len(), 2);
        assert_eq!((got[1].addr, got[1].bytes.len()), (0x7590, 0x70));
        assert!(got[1].bytes.iter().all(|&b| b == 0xAB));
        // a run overlapping it: merged into one, bytes from want
        let got = with_vfo_window(vec![r(0x7580, 0x20), r(0x8000, 1)], &want);
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].addr, got[0].end()), (0x7580, 0x7600));
    }

    /// Task 3b: a run that carries the window to the end of sector 0x7000 must not pull the next sectors' runs in
    /// after it (they touch at 0x8000), which made one run crossing four sectors.
    #[test]
    fn the_vfo_window_never_carries_a_run_past_its_sector() {
        let want = Image::from_bytes(&vec![0u8; CODEPLUG_SPAN]);
        let r = |addr: u32, n: usize| Run {
            addr,
            bytes: vec![0; n],
        };
        let runs = vec![
            r(0x6F00, 0x100),
            r(0x7500, 0xB00),
            r(0x8000, 0x1000),
            r(0x9000, 0x1000),
            r(0xA000, 0x10),
        ];
        let got = with_vfo_window(runs, &want);
        let spans: Vec<(u32, u32)> = got.iter().map(|r| (r.addr, r.end())).collect();
        assert_eq!(
            spans,
            vec![
                (0x6F00, 0x7000),
                (0x7500, 0x8000),
                (0x8000, 0x9000),
                (0x9000, 0xA000),
                (0xA000, 0xA010),
            ]
        );
    }

    #[test]
    fn touch_takes_only_whole_editor_sectors_away_from_the_special_ones() {
        assert!(touch_refusal(0x3000).is_none());
        assert!(touch_refusal(0x9000).is_none());
        for s in [
            0x0000, 0x6000, 0x7000, 0xE000, 0x21000, 0xAE000, 0x3001, 0xF000,
        ] {
            assert!(touch_refusal(s).is_some(), "0x{s:X}");
        }
    }

    #[test]
    fn get_view_values_parse() {
        let t = "section=cps\ncps.built=1\ncps.openfw_eeprom=0x700000\ncps.commits=12\n";
        assert_eq!(
            view_value(t, "cps.openfw_eeprom").and_then(parse_num),
            Some(0x70_0000)
        );
        assert_eq!(view_value(t, "cps.commits").and_then(parse_num), Some(12));
        assert_eq!(view_value(t, "cps.missing"), None);
    }
}
