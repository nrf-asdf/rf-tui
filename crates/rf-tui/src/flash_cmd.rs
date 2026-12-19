//! `rf-tui flash ...` (stage 6; real ports since stage 7a): the CLI over the flash gates in `gates/flash.rs`. Nothing
//! in this file checks anything the gates check: it parses flags, reads the files, picks the simulated radio or hands a
//! real port to gate 0 (`gates::flash::open_real_port`: the cable's USB ID, a read-only identify, the decision; the
//! real timings), and prints what the gates return.
//!
//! `--port sim[:options]` is one fresh simulated radio per process (so a write's result is not there for the next
//! command; the library entry [`run_on`] takes any simulated port, which is how the tests carry one radio from command
//! to command, and [`sim_session`] keeps one for a TUI `--sim` session, run through [`run_with_session`]). [`run_with`]
//! is the CLI with the caller's reader and writers, returning the gate's outcome. Options, comma-separated:
//! `dm32-144fc773` (the default radio, accepted for the TUI's port name), `cut=N` (the power fails during the N+1th sector WRITE: exit 6 and a journal, for trying `flash recover`) and
//! `latency=MS` (the cable carries what is written to the boot ROM MS ms late: past the ROM's 48 ms window the answer
//! to its greeting misses it, for trying `--slow-cable`). The
//! simulated radio's host link stays silent after the loader's reset, as a real DM-32UV's does every time
//! (`c7000ui.js:1309`): a good write exits 7 and asks for a power cycle and `flash verify`.

use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};
use dm32_flash::bundle::open_bundle;
use dm32_flash::handoff::Entry;
use dm32_flash::image::{self, CheckedImage, Manifest};
use dm32_flash::map;
use dm32_flash::ops::RestartTiming;
use dm32_flash::stub::{ROM_REPEAT, ROM_REPEAT_AFTER, Timing};
use dm32_proto::transport::Transport;
use dm32_proto::version::RadioFamily;
use dm32_sim::{Line, RomTiming, SimConfig, SimHandle, SimRadio};

use crate::gates::flash::{
    BackupChoice, FlashBackupRequest, FlashEnv, FlashRestoreRequest, FlashWriteRequest, Flashed,
    default_data_dir, open_real_port, run_flash_backup, run_flash_restore, run_flash_verify,
    run_flash_write,
};
use crate::gates::real_port::{FlashKind, Gate0};
use crate::gates::{ALLOW_SCRIPTED_WRITE, EXIT_REFUSED, EXIT_USAGE, EXIT_WRITE_FAILED, Simulated};
use crate::sim::{SessionPort, SimPort};

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum FlashCmd {
    /// What an image is and whether it would be accepted: size, sectors, git string, manifest. Offline.
    #[command(after_help = check_help())]
    Check(CheckArgs),
    /// Back the radio's program flash and calibration up to a bundle.
    #[command(after_help = backup_help())]
    Backup(BackupArgs),
    /// Write a firmware image: a plan and its hash (a dry run without a typed confirmation), a backup first.
    #[command(after_help = write_help())]
    Write(WriteArgs),
    /// Put a backup bundle's application and codec slot back (never the bootloader or calibration).
    #[command(after_help = restore_help())]
    Restore(RestoreArgs),
    /// Finish an interrupted write or restore through the boot ROM, using the journal it left (or, with no journal,
    /// a backup named with --use-backup).
    #[command(after_help = recover_help())]
    Recover(RecoverArgs),
    /// After a power cycle: does the radio run this image (its git string) with its codec?
    #[command(after_help = verify_help())]
    Verify(VerifyArgs),
    /// What the loader's operations took on real radios (the bench log), against the plan's estimates. No port.
    Bench,
}

const WHAT_IS_SENT: &str = "\
--port sim[:cut=N,latency=MS] is the simulated radio. A real port is checked before the loader is sent (exit 3 and
the loader not sent otherwise): its USB ID must be the DM-32's cable, 1a86:7523 (a CH340; another cable needs
--any-cable), and a read-only identify must find the open firmware on a DM-32UV (its git is printed; stock firmware
is refused). When nothing answers identify, only a loader left running (a write that failed with the radio still
powered) is attached to, or for `flash backup --via-rom` the boot ROM; if none answers:
\"nothing answered on the debug link\" (is the radio on, and is the Web Flasher holding the port?). `flash recover`
goes through the boot ROM whatever identify heard, except stock firmware (refused). A real port uses the real
timings.";

const BOOT_ROM: &str = "\
Through the boot ROM (`flash recover`, `flash backup --via-rom`) the command says \"Switch the radio off now. Keep
the cable in.\" On a real port, press Enter once the radio is off (stdin must be a terminal: without one the command
refuses, exit 3, with no loader sent); the simulator goes on once its line is quiet. Then \"Switch it on.\", and it
waits up to 120 s for the chip's boot ROM (the time left every 10 s on a terminal). `flash recover` goes through the
boot ROM whatever identify heard on the port, except stock firmware (refused: a later stage). The ROM takes the answer to its greeting only within about 48 ms; a
slow cable or USB hub can miss that (\"try again with --slow-cable\"). --slow-cable sends the answer every 30 ms
from the second prompt on (never before the Enter), so one is already on its way (the web flasher's slow cable mode).";

const CODEC_PARKED: &str = "\
Once the loader has run, the radio's DMR voice is off until the radio restarts (the loader parks the codec). Every
command that got that far restarts the radio itself; wait about 10 s before the next command, and power-cycle it
if it stays silent.";

const TYPED_WORDS: &str = "\
Typed confirmations (from a terminal): `write N` (N the number of sectors in the plan; for a restore, `restore
NAME` when the bundle can't prove it came from this radio), `use NAME` first when --use-backup names a bundle.
No terminal and no typed answer is a dry run: the plan is shown and nothing is written.
Scripted: --yes --expect-plan HASH (the hash a dry run printed); on a real port also RFTUI_ALLOW_SCRIPTED_WRITE=1
in the environment. --yes alone is refused there. A restore of a bundle that can't prove it came from this radio
(no chip UID in the bundle or on the connection) also needs --accept-unproven with --yes (it stands for
`restore NAME`).";

const MIGRATION_CHECK: &str = "\
An image (or, for a restore, a bundle) of the other firmware family than the radio runs (the DM32-nxdn-p25 fork,
upstream RadioFoundry; both must be known) first has the radio's codeplug read, into memory, and checked as
`codeplug migrate-check` does (no file is written). A channel that may transmit in the clear once the radio runs the
other family (class (a)) refuses the write, exit 3, before the loader is sent and before the backup, unless
--accept-clear-transmit is given (in the TUI: the typed `clear N`, N the number of them). A dry run is not refused:
it lists them, shows the plan, and says what the write will need; its plan hash binds them, so --yes --expect-plan
HASH needs --accept-clear-transmit too. A codeplug read that fails refuses, exit 3.
A dry run that found class (a) channels records them (migration-pending.json in the data dir, for the radio's chip
UID and the family its codeplug would be read as; not for the image). If the radio's restart after it fails, the
loader stays running and the next run can't read the codeplug (nor can one whose radio answers nothing): any write,
restore or recover to that family then refuses, exit 3, nothing sent past the probe, unless --accept-clear-transmit
(the typed `clear N`, N the hits of every record listed) accepts them. Completing an install does not clear records:
a write clears only the records it listed and had accepted, and, when it reads and checks the radio's codeplug
itself, that radio's records (by chip UID). A record file that can't be read refuses such a run: delete it after
checking the radio's codeplug.";

const BACKUP_MANDATORY: &str = "\
The backup is mandatory: --backup backs the radio up now (program flash and calibration, every sector checked,
saved under ~/.local/share/rf-tui/radios/<UID>/backups/, never overwritten; through the boot ROM, which
reports no UID, under unsorted/backups/), or --use-backup BUNDLE names an existing one.
A write with neither is refused before anything is sent, unless a journal of this same write names its bundle.";

const CHECK_HELP: &str = "\
Exit codes:
  0  the image passed every check
  3  refused (every reason is printed), or a file could not be read
Opens no port and sends nothing.";

const BACKUP_HELP: &str = "\
--via-rom reaches the loader through the boot ROM (the radio switched off and on, see below) instead of the debug
link: for a radio that does not answer, or to try the boot ROM path. A backup taken that way is marked as taken
during a recovery and never satisfies the backup gate.
Exit codes:
  0  the backup is saved and its calibration found
  2  usage error (bad flags)
  3  refused (the port: cable, identify, stock firmware; see below), failed, or could not be saved; with a
     calibration that is missing or only a fallback copy, the bundle is saved and the message names it (a write
     with it needs --use-backup and the typed `use NAME`)
Reads only: no flash is written.";

const WRITE_HELP: &str = "\
Exit codes:
  0  written, verified, identity matched (VERSION git= is the image's) and codec present; or nothing sent (a dry run,
     or no typed confirmation)
  2  usage error: --yes on a real port without RFTUI_ALLOW_SCRIPTED_WRITE=1 and --expect-plan, a malformed
     --expect-plan, or --backup with --use-backup
  3  refused before anything was written (the port, image, journal, backup gate, the migration check, which radio,
     codec slot, plan hash), or a failure before the first sector (the radio is restarted)
  5  the typed answer was wrong; nothing written
  6  the write or its verify failed after sectors were sent; the journal stays. If the radio still answers, run the
     same command again (it attaches to the loader still running); if not, `flash recover --port P FILE`
  7  written and verified (or nothing to write: the radio already held the image), but the radio's answer after
     the restart is not a success: silent (the DM-32UV's link stays silent after the loader's reset: power-cycle
     it, then `flash verify --port P IMAGE`), identity not checked or not matched, or no codec";

const RESTORE_HELP: &str = "\
Exit codes: as `flash write`:
  0  restored and verified, or nothing sent (a dry run, or no typed confirmation)
  2  usage error (--yes without its flags; bad flags)
  3  refused before anything was written (a bundle with no RadioFoundry application among the reasons: restore to
     stock comes in a later stage), or a failure before the first sector
  5  the typed answer was wrong; nothing written
  6  the restore or its verify failed after sectors were sent; the journal stays
  7  restored and verified (or nothing to restore: the radio already held the bundle), but the radio's answer
     after the restart is not a success (power-cycle it, then `flash verify`)";

const RECOVER_HELP: &str = "\
FILE is what the journal says was being written: the image for an interrupted write (with --manifest if it had
one), the bundle for an interrupted restore. It tells you to switch the radio off (with the cable in; press Enter
once it is off), then on, so the chip's boot ROM answers (it waits up to 120 s); the same stub is loaded
and only what still differs is written. The boot ROM path has no chip UID, so the plan hash covers none: run a
--dry-run first, then --yes --expect-plan HASH for a script. A recovery dry run restarts the radio, so the real
run needs another power cycle.
With no journal (lost, or the write ran on another machine), the backup gate needs the typed override:
--use-backup BUNDLE and `use NAME` (FILE is then taken as a bundle to restore if it is one, else as an image).
--accept-unproven goes with --yes when FILE is a bundle (the boot ROM path has no chip UID to prove it).
On a radio whose firmware still answers identify, FILE of the other firmware family has the migration check first:
the radio's codeplug is read over the debug link before the boot ROM's prompts, and channels that may transmit in the
clear (class (a)) refuse, exit 3, before anything else is sent, unless --accept-clear-transmit (in the TUI the typed
`clear N`). A radio that answers nothing gets the family warning only, unless a dry run to FILE's family recorded
class (a) channels (then they need the acceptance).
Exit codes: as `flash write`, and
  3  also: no journal is recorded and no --use-backup, or FILE is not what the journal recorded";

const VERIFY_HELP: &str = "\
After a write or restore that exited 7 because the radio was silent: switch the radio off and on, then run this
with the same port and image. It asks the radio's VERSION and compares its git= with the git string in the image,
and checks that a codec is present. It writes nothing and loads no loader. The radio's firmware need not be one
this build knows. (With --port sim the simulated radio is
a fresh one per process and runs its own image, so this is useful through the library entry and the tests.)
Exit codes:
  0  the radio runs the image (git matches) and reports a codec
  2  usage error (bad flags)
  3  the port is refused (cable, identify, stock firmware), or the image is refused or can't be read
  7  silent, identity not checked or not matched, or no codec";

fn verify_help() -> String {
    [VERIFY_HELP, WHAT_IS_SENT].join("\n\n")
}

fn check_help() -> String {
    CHECK_HELP.to_string()
}

fn backup_help() -> String {
    [BACKUP_HELP, WHAT_IS_SENT, BOOT_ROM, CODEC_PARKED].join("\n\n")
}

fn write_help() -> String {
    [
        WRITE_HELP,
        TYPED_WORDS,
        MIGRATION_CHECK,
        BACKUP_MANDATORY,
        WHAT_IS_SENT,
        CODEC_PARKED,
    ]
    .join("\n\n")
}

fn restore_help() -> String {
    [
        RESTORE_HELP,
        TYPED_WORDS,
        MIGRATION_CHECK,
        BACKUP_MANDATORY,
        WHAT_IS_SENT,
        CODEC_PARKED,
    ]
    .join("\n\n")
}

fn recover_help() -> String {
    [
        RECOVER_HELP,
        TYPED_WORDS,
        "The journal's backup stands for the backup gate (or the bundle named with --use-backup): a fresh backup of a \
         half-written radio is refused.",
        WHAT_IS_SENT,
        BOOT_ROM,
        CODEC_PARKED,
    ]
    .join("\n\n")
}

#[derive(Args, Clone, Debug, PartialEq, Eq)]
pub struct CheckArgs {
    /// The firmware image (.bin).
    pub image: PathBuf,
    /// Its release manifest (rfoundry-release/1 JSON). Without one a manifest is built from the image.
    #[arg(long)]
    pub manifest: Option<PathBuf>,
}

#[derive(Args, Clone, Debug, PartialEq, Eq)]
pub struct BackupArgs {
    /// The radio's serial port, or `sim[:options]` for the simulated radio.
    #[arg(long)]
    pub port: String,
    /// Accept a real port whose USB ID is not the DM-32's cable (1a86:7523).
    #[arg(long)]
    pub any_cable: bool,
    /// Also read the whole 16 MB data flash into the bundle.
    #[arg(long)]
    pub data_flash: bool,
    /// Reach the loader through the boot ROM (switch the radio off, then on) instead of the debug link. The bundle is
    /// marked as taken during a recovery.
    #[arg(long)]
    pub via_rom: bool,
    /// Slow cable mode on the boot ROM path: the answer to its greeting goes out every 30 ms, ahead of it.
    #[arg(long)]
    pub slow_cable: bool,
    /// Also copy the saved bundle to this file (it and FILE.partial must not exist).
    #[arg(long)]
    pub out: Option<PathBuf>,
}

#[derive(Args, Clone, Debug, PartialEq, Eq)]
pub struct WriteArgs {
    /// The radio's serial port, or `sim[:options]` for the simulated radio.
    #[arg(long)]
    pub port: String,
    /// Accept a real port whose USB ID is not the DM-32's cable (1a86:7523).
    #[arg(long)]
    pub any_cable: bool,
    /// The firmware image (.bin).
    pub image: PathBuf,
    /// Slow cable mode on the boot ROM path: the answer to its greeting goes out every 30 ms, ahead of it.
    #[arg(long)]
    pub slow_cable: bool,
    /// Its release manifest. Without one a manifest is built from the image and labelled "no manifest".
    #[arg(long)]
    pub manifest: Option<PathBuf>,
    /// Back the radio up now (the backup gate). A fresh backup of a half-written radio is refused.
    #[arg(long, conflicts_with = "use_backup")]
    pub backup: bool,
    /// The typed override: an existing bundle stands for the backup (you type `use NAME`).
    #[arg(long, value_name = "BUNDLE")]
    pub use_backup: Option<PathBuf>,
    /// With --backup: also read the whole data flash.
    #[arg(long)]
    pub data_flash: bool,
    /// Show the plan and its hash and stop.
    #[arg(long)]
    pub dry_run: bool,
    /// Skip the typed confirmation (needs --expect-plan; on a real port also RFTUI_ALLOW_SCRIPTED_WRITE=1).
    #[arg(long)]
    pub yes: bool,
    /// Refuse unless the plan's hash is this one (from a dry run).
    #[arg(long, value_name = "SHA256")]
    pub expect_plan: Option<String>,
    /// An image of the other firmware family: go on although the migration check found channels in the radio's
    /// codeplug that may transmit in the clear once it runs the image (class (a)). They become part of the plan hash.
    #[arg(long)]
    pub accept_clear_transmit: bool,
}

#[derive(Args, Clone, Debug, PartialEq, Eq)]
pub struct RestoreArgs {
    /// The radio's serial port, or `sim[:options]` for the simulated radio.
    #[arg(long)]
    pub port: String,
    /// Accept a real port whose USB ID is not the DM-32's cable (1a86:7523).
    #[arg(long)]
    pub any_cable: bool,
    /// The backup bundle (rfoundry-backup/1; the web flasher's too).
    pub bundle: PathBuf,
    /// Slow cable mode on the boot ROM path: the answer to its greeting goes out every 30 ms, ahead of it.
    #[arg(long)]
    pub slow_cable: bool,
    /// Back the radio up now (the backup gate; outside a recovery a restore needs it or --use-backup).
    #[arg(long, conflicts_with = "use_backup")]
    pub backup: bool,
    /// The typed override: an existing bundle stands for the backup (you type `use NAME`).
    #[arg(long, value_name = "BUNDLE")]
    pub use_backup: Option<PathBuf>,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub yes: bool,
    #[arg(long, value_name = "SHA256")]
    pub expect_plan: Option<String>,
    /// With --yes: go on with a bundle that can't prove it came from this radio (stands for `restore NAME`).
    #[arg(long)]
    pub accept_unproven: bool,
    /// A bundle of the other firmware family: go on although the migration check found channels in the radio's
    /// codeplug that may transmit in the clear once it runs the bundle's firmware (class (a)).
    #[arg(long)]
    pub accept_clear_transmit: bool,
}

#[derive(Args, Clone, Debug, PartialEq, Eq)]
pub struct RecoverArgs {
    /// The radio's serial port, or `sim[:options]` for the simulated radio.
    #[arg(long)]
    pub port: String,
    /// Accept a real port whose USB ID is not the DM-32's cable (1a86:7523).
    #[arg(long)]
    pub any_cable: bool,
    /// The image (an interrupted write) or the bundle (an interrupted restore) the journal records.
    pub file: PathBuf,
    /// Slow cable mode on the boot ROM path: the answer to its greeting goes out every 30 ms, ahead of it.
    #[arg(long)]
    pub slow_cable: bool,
    /// The image's release manifest, if it had one.
    #[arg(long)]
    pub manifest: Option<PathBuf>,
    /// The typed override: an existing bundle stands for the backup (you type `use NAME`); needed when no journal
    /// is recorded.
    #[arg(long, value_name = "BUNDLE")]
    pub use_backup: Option<PathBuf>,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub yes: bool,
    #[arg(long, value_name = "SHA256")]
    pub expect_plan: Option<String>,
    /// With --yes, when FILE is a bundle: go on although it can't prove it came from this radio.
    #[arg(long)]
    pub accept_unproven: bool,
    /// FILE of the other firmware family: go on although the migration check found channels in the radio's codeplug
    /// that may transmit in the clear once it runs FILE's firmware (class (a)), or a dry run of FILE recorded some.
    #[arg(long)]
    pub accept_clear_transmit: bool,
}

#[derive(Args, Clone, Debug, PartialEq, Eq)]
pub struct VerifyArgs {
    /// The radio's serial port, or `sim[:options]` for the simulated radio.
    #[arg(long)]
    pub port: String,
    /// Accept a real port whose USB ID is not the DM-32's cable (1a86:7523).
    #[arg(long)]
    pub any_cable: bool,
    /// The image that was written.
    pub image: PathBuf,
    /// Its release manifest, if it had one.
    #[arg(long)]
    pub manifest: Option<PathBuf>,
}

impl FlashCmd {
    /// The port, `--any-cable` and what gate 0 calls the command; `None` for `check`.
    fn port(&self) -> Option<(&str, bool, FlashKind)> {
        match self {
            FlashCmd::Check(_) | FlashCmd::Bench => None,
            FlashCmd::Backup(a) => Some((
                &a.port,
                a.any_cable,
                if a.via_rom {
                    FlashKind::BackupViaRom
                } else {
                    FlashKind::Backup
                },
            )),
            FlashCmd::Write(a) => Some((&a.port, a.any_cable, FlashKind::Write)),
            FlashCmd::Restore(a) => Some((&a.port, a.any_cable, FlashKind::Restore)),
            FlashCmd::Recover(a) => Some((&a.port, a.any_cable, FlashKind::Recover)),
            FlashCmd::Verify(a) => Some((&a.port, a.any_cable, FlashKind::Verify)),
        }
    }

    /// The port and file of a write, restore or recover: what the next command after a failure names.
    fn port_and_file(&self) -> Option<(&str, &Path)> {
        match self {
            FlashCmd::Write(a) => Some((&a.port, &a.image)),
            FlashCmd::Restore(a) => Some((&a.port, &a.bundle)),
            FlashCmd::Recover(a) => Some((&a.port, &a.file)),
            _ => None,
        }
    }

    /// `--slow-cable`: slow cable mode on the boot ROM path.
    fn slow_cable(&self) -> bool {
        match self {
            FlashCmd::Backup(a) => a.slow_cable,
            FlashCmd::Write(a) => a.slow_cable,
            FlashCmd::Restore(a) => a.slow_cable,
            FlashCmd::Recover(a) => a.slow_cable,
            FlashCmd::Check(_) | FlashCmd::Verify(_) | FlashCmd::Bench => false,
        }
    }

    /// The command's `--slow-cable`, when it has one.
    fn slow_cable_mut(&mut self) -> Option<&mut bool> {
        match self {
            FlashCmd::Backup(a) => Some(&mut a.slow_cable),
            FlashCmd::Write(a) => Some(&mut a.slow_cable),
            FlashCmd::Restore(a) => Some(&mut a.slow_cable),
            FlashCmd::Recover(a) => Some(&mut a.slow_cable),
            FlashCmd::Check(_) | FlashCmd::Verify(_) | FlashCmd::Bench => None,
        }
    }

    /// Does the command reach the loader through the boot ROM (the sim's radio is switched on as it waits)?
    fn boot_rom(&self) -> bool {
        match self {
            FlashCmd::Backup(a) => a.via_rom,
            FlashCmd::Recover(_) => true,
            _ => false,
        }
    }

    /// Will the gates ask for a typed answer (so stdin matters)?
    fn may_ask(&self) -> bool {
        match self {
            FlashCmd::Write(a) => !a.yes && !a.dry_run,
            FlashCmd::Restore(a) => !a.yes && !a.dry_run,
            FlashCmd::Recover(a) => !a.yes && !a.dry_run,
            _ => false,
        }
    }
}

impl FlashCmd {
    /// The equivalent `rf-tui flash ...` line, shell-quoted where a word needs it: what each TUI step screen shows,
    /// and what the CLI parses back to this same value. The options in the order clap prints them (as declared), the
    /// positional last (after `--` when it starts with `-`). A path that is not UTF-8 is shown lossily.
    pub fn command_line(&self) -> String {
        self.command_words()
            .iter()
            .map(|w| shell_word(w))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// [`FlashCmd::command_line`]'s words, unquoted.
    pub fn command_words(&self) -> Vec<String> {
        let mut l = CmdLine::default();
        let path = |p: &Path| p.to_string_lossy().into_owned();
        let sub = match self {
            FlashCmd::Check(a) => {
                l.arg(path(&a.image));
                l.value("manifest", a.manifest.as_deref().map(path));
                "check"
            }
            FlashCmd::Backup(a) => {
                l.value("port", Some(a.port.clone()));
                l.flag("any-cable", a.any_cable);
                l.flag("data-flash", a.data_flash);
                l.flag("via-rom", a.via_rom);
                l.flag("slow-cable", a.slow_cable);
                l.value("out", a.out.as_deref().map(path));
                "backup"
            }
            FlashCmd::Write(a) => {
                l.value("port", Some(a.port.clone()));
                l.flag("any-cable", a.any_cable);
                l.arg(path(&a.image));
                l.flag("slow-cable", a.slow_cable);
                l.value("manifest", a.manifest.as_deref().map(path));
                l.flag("backup", a.backup);
                l.value("use-backup", a.use_backup.as_deref().map(path));
                l.flag("data-flash", a.data_flash);
                l.flag("dry-run", a.dry_run);
                l.flag("yes", a.yes);
                l.value("expect-plan", a.expect_plan.clone());
                l.flag("accept-clear-transmit", a.accept_clear_transmit);
                "write"
            }
            FlashCmd::Restore(a) => {
                l.value("port", Some(a.port.clone()));
                l.flag("any-cable", a.any_cable);
                l.arg(path(&a.bundle));
                l.flag("slow-cable", a.slow_cable);
                l.flag("backup", a.backup);
                l.value("use-backup", a.use_backup.as_deref().map(path));
                l.flag("dry-run", a.dry_run);
                l.flag("yes", a.yes);
                l.value("expect-plan", a.expect_plan.clone());
                l.flag("accept-unproven", a.accept_unproven);
                l.flag("accept-clear-transmit", a.accept_clear_transmit);
                "restore"
            }
            FlashCmd::Recover(a) => {
                l.value("port", Some(a.port.clone()));
                l.flag("any-cable", a.any_cable);
                l.arg(path(&a.file));
                l.flag("slow-cable", a.slow_cable);
                l.value("manifest", a.manifest.as_deref().map(path));
                l.value("use-backup", a.use_backup.as_deref().map(path));
                l.flag("dry-run", a.dry_run);
                l.flag("yes", a.yes);
                l.value("expect-plan", a.expect_plan.clone());
                l.flag("accept-unproven", a.accept_unproven);
                l.flag("accept-clear-transmit", a.accept_clear_transmit);
                "recover"
            }
            FlashCmd::Verify(a) => {
                l.value("port", Some(a.port.clone()));
                l.flag("any-cable", a.any_cable);
                l.arg(path(&a.image));
                l.value("manifest", a.manifest.as_deref().map(path));
                "verify"
            }
            FlashCmd::Bench => "bench",
        };
        l.words(sub)
    }
}

/// A command line being built: its options in order, then its positionals.
#[derive(Default)]
struct CmdLine {
    opts: Vec<String>,
    args: Vec<String>,
}

impl CmdLine {
    fn flag(&mut self, name: &str, on: bool) {
        if on {
            self.opts.push(format!("--{name}"));
        }
    }

    /// `--name VALUE`, or `--name=VALUE` when the value starts with `-` (clap would take it for a flag).
    fn value(&mut self, name: &str, v: Option<String>) {
        match v {
            Some(v) if v.starts_with('-') => self.opts.push(format!("--{name}={v}")),
            Some(v) => self.opts.extend([format!("--{name}"), v]),
            None => {}
        }
    }

    fn arg(&mut self, v: String) {
        self.args.push(v);
    }

    fn words(self, sub: &str) -> Vec<String> {
        let mut w: Vec<String> = ["rf-tui", "flash", sub].map(String::from).into();
        w.extend(self.opts);
        if self.args.iter().any(|a| a.starts_with('-')) {
            w.push("--".into());
        }
        w.extend(self.args);
        w
    }
}

/// `w` as one POSIX shell word: as it is when it needs no quoting, else in single quotes.
pub(crate) fn shell_word(w: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:=,@%+".contains(c);
    if !w.is_empty() && w.chars().all(plain) {
        w.to_string()
    } else {
        format!("'{}'", w.replace('\'', "'\\''"))
    }
}

/// The sim's host-side waits (it has no wire): the real flash's are seconds long, and the sim's own clock follows real
/// time, so they are short but still outlast the radio's own delays (as `tests/flash_e2e.rs` has them).
pub fn sim_env(data_dir: PathBuf) -> FlashEnv {
    FlashEnv {
        timing: Timing {
            header: Duration::from_millis(1000),
            body_base: Duration::from_millis(1000),
            tries: 2,
            retry_pause: Duration::from_millis(1),
            read_first: Duration::from_millis(1000),
            read_next: Duration::from_millis(1000),
            drain_quiet: Duration::from_millis(5),
            drain_limit: Duration::from_millis(200),
            timer_span: Duration::from_millis(60),
            sums_base: Duration::from_millis(1000),
            sums_per: Duration::from_millis(5),
            write_base: Duration::from_millis(100),
            dl_reply: Duration::from_millis(1000),
            dl_tries: 4,
            after_enter: Duration::from_millis(150),
            enter_drain: Duration::from_millis(5),
            hello_within: Duration::from_millis(3000),
            attach_drain: Duration::from_millis(5),
            rom_wait: Duration::from_millis(5000),
            rom_ack: Duration::from_millis(1000),
            rom_repeat: None,
            rom_repeat_after: ROM_REPEAT_AFTER,
        },
        restart: RestartTiming {
            boot_wait: Duration::from_millis(20),
            probe_for: Duration::from_millis(3000),
            reply: Duration::from_millis(300),
        },
        data_dir,
        rom_countdown: false,
        git: None,
        radio_family: None,
        timer_probe: crate::timers::sleep_p95,
    }
}

/// The family a simulated radio runs, from its VERSION text (what identify would tell; `None` for a text that does
/// not parse).
fn sim_family(cfg: &SimConfig) -> Option<RadioFamily> {
    dm32_proto::version::parse(&cfg.version_text)
        .ok()
        .map(|v| dm32_proto::version::family(&v))
}

/// `--port sim[:options]`'s options.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SimOpts {
    /// `upstream`: an upstream RadioFoundry radio (dd35ee19) instead of the fork's.
    pub(crate) upstream: bool,
    /// `cut=N`: the power fails during the N+1th sector WRITE.
    cut: Option<usize>,
    /// `latency=MS`: the cable carries what is written to the boot ROM that late.
    latency_ms: u32,
    /// `uid=N`: the radio's chip UID ends in N (1..=65535), so several simulated radios tell apart.
    pub(crate) uid: Option<u16>,
}

/// `sim` or `sim:OPTION,...`: the radio's options. `Err`: what is wrong (empty: not a simulator port). Options that
/// name both the fork's build and upstream's are an error, not the last one winning.
pub(crate) fn parse_sim(port: &str) -> Result<SimOpts, String> {
    let rest = if port == "sim" {
        ""
    } else if let Some(r) = port.strip_prefix("sim:") {
        r
    } else {
        return Err(String::new());
    };
    let mut o = SimOpts::default();
    let mut fork = false;
    for opt in rest.split(',').filter(|o| !o.is_empty()) {
        if opt == "dm32-144fc773" {
            fork = true;
            continue;
        }
        if opt == "upstream" || opt == "dm32-dd35ee19" {
            o.upstream = true;
            continue;
        }
        if let Some(Ok(n)) = opt.strip_prefix("cut=").map(str::parse::<usize>) {
            o.cut = Some(n);
        } else if let Some(Ok(ms)) = opt.strip_prefix("latency=").map(str::parse::<u32>) {
            o.latency_ms = ms;
        } else if let Some(v) = opt.strip_prefix("uid=") {
            match v.parse::<u16>() {
                Ok(n) if n >= 1 => o.uid = Some(n),
                _ => {
                    return Err(format!(
                        "bad simulator option {opt:?} in --port {port}: uid=N takes a decimal number from 1 to 65535"
                    ));
                }
            }
        } else {
            return Err(format!(
                "unknown simulator option {opt:?} in --port {port} (known: dm32-144fc773, upstream, dm32-dd35ee19, cut=N, latency=MS, uid=N)"
            ));
        }
    }
    if fork && o.upstream {
        return Err(format!(
            "--port {port} names two builds, the fork's (dm32-144fc773) and upstream's (upstream, dm32-dd35ee19): give one"
        ));
    }
    Ok(o)
}

/// What a flash command reads its answers from and writes to, and whether the boot ROM's wait prints the time left.
/// [`run`] fills it from the terminal; the TUI from its own input line and log pane.
pub struct FlashIo<'a> {
    /// The typed confirmations and the boot ROM's Enter. End of input is no answer: at a typed word a dry run
    /// (nothing written), at the boot ROM's Enter on a real port a refusal.
    pub confirm: &'a mut dyn BufRead,
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    /// On the boot ROM path, print the time left every 10 s (overrides what [`FlashEnv::new`] decides).
    pub rom_countdown: bool,
}

/// The environment a command runs with: a real port's ([`FlashEnv::new`], the real timings) or the simulator's
/// ([`sim_env`]), with the caller's countdown choice.
pub(crate) fn env_for(dir: PathBuf, real: bool, rom_countdown: bool) -> FlashEnv {
    let mut env = if real {
        FlashEnv::new(dir)
    } else {
        sim_env(dir)
    };
    env.rom_countdown = rom_countdown;
    env
}

/// A command past its usage checks: where it runs (a real port, or the simulator with its options) and the data dir.
struct Prepared {
    sim: Option<SimOpts>,
    dir: PathBuf,
}

/// The checks every command with a port makes before anything else: the simulator's options, the data dir (`dir`, or
/// the default one under `HOME` when `None`).
fn prepare(cmd: &FlashCmd, err: &mut dyn Write, dir: Option<PathBuf>) -> Result<Prepared, i32> {
    let (port, _, _) = cmd.port().expect("every other subcommand has a port");
    let sim = match parse_sim(port) {
        Ok(c) => Some(c),
        // not a simulator: a real port, for gate 0
        Err(msg) if msg.is_empty() => None,
        Err(msg) => {
            let _ = writeln!(err, "{msg}");
            return Err(EXIT_USAGE);
        }
    };
    let Some(dir) = dir.or_else(default_data_dir) else {
        let _ = writeln!(
            err,
            "no data directory (no home directory): the backups and the journal have nowhere to live"
        );
        return Err(EXIT_USAGE);
    };
    Ok(Prepared { sim, dir })
}

/// The command line's use of the settings file (`crate::settings`): its warnings, and slow cable mode when the command
/// has `--slow-cable` and it was not given. The TUI runs commands through [`run_with_in`] and takes the setting through
/// its forms instead, so a box the operator unticked stays unticked.
fn apply_settings(mut cmd: FlashCmd, err: &mut dyn Write) -> FlashCmd {
    if matches!(
        cmd,
        FlashCmd::Check(_) | FlashCmd::Verify(_) | FlashCmd::Bench
    ) {
        return cmd;
    }
    let Some(dir) = default_data_dir() else {
        return cmd;
    };
    let s = crate::settings::load(&dir);
    for w in &s.warnings {
        let _ = writeln!(err, "settings: {w}");
    }
    if s.slow_cable
        && let Some(flag) = cmd.slow_cable_mut()
        && !*flag
    {
        *flag = true;
        let _ = writeln!(err, "{}", crate::settings::note("slow cable mode", "on"));
    }
    cmd
}

/// The command on a real run: files, the port, the terminal. Returns the exit code.
pub fn run(cmd: FlashCmd, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let cmd = apply_settings(cmd, err);
    if matches!(cmd, FlashCmd::Check(_) | FlashCmd::Bench) {
        let mut none = std::io::empty();
        return run_with(
            cmd,
            FlashIo {
                confirm: &mut none,
                out,
                err,
                rom_countdown: false,
            },
        )
        .code;
    }
    let p = match prepare(&cmd, err, None) {
        Ok(p) => p,
        Err(code) => return code,
    };
    if cmd.may_ask() && !std::io::stdout().is_terminal() && std::io::stdin().is_terminal() {
        let _ = writeln!(
            err,
            "the plan is printed on stdout, which is not a terminal: a confirmation would be blind. Run with stdout \
             on the terminal, or use --dry-run. Nothing was sent"
        );
        return EXIT_USAGE;
    }
    let stdin = std::io::stdin();
    let mut none = std::io::empty();
    let mut tty;
    let confirm: &mut dyn BufRead = if stdin.is_terminal() {
        tty = stdin.lock();
        &mut tty
    } else {
        // piped input is never a typed answer: an empty reader is a dry run, and on a real port's boot ROM path no
        // Enter (the radio is off), which refuses
        &mut none
    };
    // the time left on a terminal, as before: a real port's (`FlashEnv::new`); never the simulator's
    let rom_countdown = p.sim.is_none() && std::io::stderr().is_terminal();
    let io = FlashIo {
        confirm,
        out,
        err,
        rom_countdown,
    };
    run_prepared(&cmd, p, io, false).code
}

/// [`run`] with the caller's reader, writers and countdown choice, and none of its terminal checks: what the TUI runs.
/// The same steps otherwise (`check` and `bench`, the simulator's options, the data dir, gate 0 on a real port, a
/// fresh simulated radio for `--port sim`), and the gate's outcome instead of only the exit code. The migration
/// check's class (a) hits may be accepted by typing `clear N` on the reader (the TUI's input line), as for a
/// `codeplug write` the TUI runs.
pub fn run_with(cmd: FlashCmd, io: FlashIo<'_>) -> Flashed {
    run_with_in(cmd, io, None)
}

/// [`run_with`] with the data dir given (`None`: the default one under `HOME`, as [`run_with`]): for the TUI's worker
/// tests, which must not change `HOME` in a test binary other tests share.
pub(crate) fn run_with_in(cmd: FlashCmd, io: FlashIo<'_>, dir: Option<PathBuf>) -> Flashed {
    match &cmd {
        FlashCmd::Check(a) => return Flashed::code(run_check(a, io.out, io.err)),
        FlashCmd::Bench => return Flashed::code(run_bench(io.out, io.err)),
        _ => {}
    }
    match prepare(&cmd, io.err, dir) {
        Ok(p) => run_prepared(&cmd, p, io, true),
        Err(code) => Flashed::code(code),
    }
}

/// The simulated radio's own base configuration for `opts`: the fork's or upstream's firmware profile, with the chip
/// UID `uid=N` asks for (its last word's low 16 bits are N).
pub(crate) fn sim_base_config(opts: SimOpts) -> SimConfig {
    let mut cfg = if opts.upstream {
        SimConfig::upstream()
    } else {
        SimConfig::firmware_dm32()
    };
    if let Some(n) = opts.uid {
        cfg.uid = [0x1111_1111, 0x2222_2222, 0x3333_0000 | u32::from(n)];
    }
    cfg
}

/// The simulated radio `--port sim[:options]` gives a command: the DM-32's firmware profile, its link silent after the
/// loader's reset, short boot ROM timings, and the options' cable latency and power cut.
fn sim_radio_config(opts: SimOpts) -> SimConfig {
    let mut cfg = sim_base_config(opts);
    // the DM-32UV's link is silent after the loader's reset every time (c7000ui.js:1309): the sim the CLI drives is too
    cfg.faults.silent_after_reset = true;
    cfg.rom = RomTiming {
        greet_ms: 30,
        window_ms: 48,
        boot_ms: 60,
    };
    cfg.cable_latency_ms = opts.latency_ms;
    cfg
}

/// `clear_by_typing`: the migration check's class (a) hits may be accepted by typing `clear N` (the TUI's entries).
fn run_prepared(cmd: &FlashCmd, p: Prepared, io: FlashIo<'_>, clear_by_typing: bool) -> Flashed {
    let (port, any_cable, kind) = cmd.port().expect("every other subcommand has a port");
    let FlashIo {
        confirm,
        out,
        err,
        rom_countdown,
    } = io;
    let Some(opts) = p.sim else {
        // gate 0 on a real port: the cable, a read-only identify, the decision; then the real timings
        let mut real = match open_real_port(port, any_cable, kind, out, err) {
            Ok(x) => x,
            Err(code) => return Flashed::code(code),
        };
        let mut env = env_for(p.dir, true, rom_countdown);
        env.git = real.git;
        env.radio_family = real.family;
        return run_gated_logged(
            cmd,
            &mut real.port,
            real.gate0,
            &env,
            clear_by_typing,
            confirm,
            out,
            err,
        );
    };
    let cfg = sim_radio_config(opts);
    let mut env = env_for(p.dir, false, rom_countdown);
    env.radio_family = sim_family(&cfg);
    let mut t = SimPort::new(cfg, cmd.boot_rom());
    if let Some(k) = opts.cut {
        t.handle().arm_power_cut_after_writes(k);
    }
    run_gated_logged(
        cmd,
        &mut t,
        Gate0::Simulator,
        &env,
        clear_by_typing,
        confirm,
        out,
        err,
    )
}

/// One simulated radio kept across several commands, as one radio on one cable is: what a TUI `--sim` session drives
/// through [`run_with_session`], so an install's result is there for the verify after it (plain [`run_with`] gives
/// every `--port sim` command a fresh radio). Built by [`sim_session`] with the radio `--port sim[:options]` gives;
/// cheap to clone (the clones are the same radio), and one command runs on it at a time.
///
/// Between commands it stands in for the operator: a radio whose link went silent after the loader's reset (as a real
/// DM-32UV's does every time, so after every command that ran the loader) is switched off and on before the next
/// command, and one still restarting is given the time to finish ("wait about 10 s").
///
/// Its backups and journal live under `<data_dir>/sim` ([`SIM_DIR`]; `sim-upstream` for `sim:upstream`), never the real data dir: a simulated interrupted
/// write must never leave a journal that a later real `flash recover` acts on.
#[derive(Clone)]
pub struct SimSession {
    radio: std::sync::Arc<std::sync::Mutex<SimRadio>>,
    handle: SimHandle,
    /// The options it was opened with: a command asking for others is refused.
    opts: SimOpts,
    /// The port it was opened as, for that refusal's message.
    port: String,
}

/// The subdirectory of the data dir a [`SimSession`] keeps its backups and journal in.
pub const SIM_DIR: &str = "sim";

/// The upstream simulated radio's: kept apart so the fork sim's backups and drafts stay where they were.
pub const SIM_DIR_UPSTREAM: &str = "sim-upstream";

/// A [`SimSession`] for `port`, which must be `sim` or `sim:OPTIONS` (the options as for `--port`; a `cut=N` is armed
/// once, for the session's first writes). `Err`: what is wrong with `port`.
pub fn sim_session(port: &str) -> Result<SimSession, String> {
    sim_session_cfg(port, |c| c)
}

/// [`sim_session`] with the radio's codeplug (physical 0x700000) set to `image` instead of the simulator's synthetic
/// bytes (which no codeplug command can read as a codeplug): a radio already programmed, for the codeplug commands'
/// tests.
pub fn sim_session_with_codeplug(port: &str, image: &[u8]) -> Result<SimSession, String> {
    sim_session_cfg(port, |c| c.with_codeplug(image))
}

/// [`sim_session`] with the simulated radio's configuration changed by `cfg` (another VERSION reply, say: a radio
/// whose firmware family cannot be told), for the TUI's tests.
pub fn sim_session_cfg(
    port: &str,
    cfg: impl FnOnce(SimConfig) -> SimConfig,
) -> Result<SimSession, String> {
    let opts = match parse_sim(port) {
        Ok(o) => o,
        Err(msg) if msg.is_empty() => {
            return Err(format!(
                "{port} is not the simulator: a simulated session takes `sim` or `sim:OPTIONS`"
            ));
        }
        Err(msg) => return Err(msg),
    };
    let radio = SimRadio::new(cfg(sim_radio_config(opts)));
    let handle = radio.handle();
    if let Some(k) = opts.cut {
        handle.arm_power_cut_after_writes(k);
    }
    Ok(SimSession {
        radio: std::sync::Arc::new(std::sync::Mutex::new(radio)),
        handle,
        opts,
        port: port.to_string(),
    })
}

impl SimSession {
    /// The subdirectory of the data dir this session keeps its files in ([`SIM_DIR`], or [`SIM_DIR_UPSTREAM`]).
    pub fn dir_name(&self) -> &'static str {
        if self.opts.upstream {
            SIM_DIR_UPSTREAM
        } else {
            SIM_DIR
        }
    }

    /// The radio's state (the test API): its flash, its line.
    pub fn handle(&self) -> SimHandle {
        self.handle.clone()
    }

    /// Identify the session's radio behind the read-only guard: what the TUI's status bar and Radio tab read after an
    /// operation. The operator's step between commands comes first (a radio silent after the loader's reset is
    /// switched off and on, as before the next command), so the answer is the firmware the radio now runs.
    pub fn identify(&self) -> Result<dm32_proto::identify::Firmware, String> {
        self.with_port(false, |p| {
            let mut t = dm32_proto::guard::ReadOnlyGuard::new(p);
            dm32_proto::identify::identify(&mut t, &dm32_proto::identify::Timing::default())
                .map_err(|e| e.to_string())
        })
    }
}

/// [`run_with`] on the session's radio instead of a fresh one, with the backups and journal under
/// `<data_dir>/sim`. The command's `--port` must be a simulator port with the session's own options (`sim` and
/// `sim:dm32-144fc773` are the same radio); a real port, or other options, is a usage error, exit 2, nothing sent.
pub fn run_with_session(cmd: FlashCmd, io: FlashIo<'_>, session: &SimSession) -> Flashed {
    run_with_session_in(cmd, io, session, None)
}

/// [`run_with_session`] with the data dir given (`None`: the default one; the session's is `sim` under it).
pub(crate) fn run_with_session_in(
    cmd: FlashCmd,
    io: FlashIo<'_>,
    session: &SimSession,
    dir: Option<PathBuf>,
) -> Flashed {
    match &cmd {
        FlashCmd::Check(a) => return Flashed::code(run_check(a, io.out, io.err)),
        FlashCmd::Bench => return Flashed::code(run_bench(io.out, io.err)),
        _ => {}
    }
    let mut p = match prepare(&cmd, io.err, dir) {
        Ok(p) => p,
        Err(code) => return Flashed::code(code),
    };
    let (port, _, _) = cmd.port().expect("every other subcommand has a port");
    if let Err(code) = session.check_port(port, p.sim, io.err) {
        return Flashed::code(code);
    }
    // the session's own backups and journal, never the real ones
    p.dir = p.dir.join(session.dir_name());
    let FlashIo {
        confirm,
        out,
        err,
        rom_countdown,
    } = io;
    let mut env = env_for(p.dir, false, rom_countdown);
    let mut family = None;
    session.handle.configure(|c| family = sim_family(c));
    env.radio_family = family;
    session.with_port(cmd.boot_rom(), |mut t| {
        run_gated_logged(
            &cmd,
            &mut t,
            Gate0::Simulator,
            &env,
            true,
            confirm,
            out,
            err,
        )
    })
}

impl SimSession {
    /// A command's `--port` on this session: the simulator (`sim`), with the session's own options. `Err`: the exit
    /// code (a usage error), the reason written. Its options' own errors are [`prepare`]'s, already checked when
    /// `sim` is given.
    fn check_port(&self, port: &str, sim: Option<SimOpts>, err: &mut dyn Write) -> Result<(), i32> {
        match sim {
            None => {
                let _ = writeln!(
                    err,
                    "--port {port} is not the simulator: a simulated session runs only `--port sim` commands. \
                     Nothing was sent"
                );
                Err(EXIT_USAGE)
            }
            Some(o) if o != self.opts => {
                let _ = writeln!(
                    err,
                    "--port {port} asks for other simulator options than this session's ({}): the session's radio \
                     is the one it was opened with. Nothing was sent",
                    self.port
                );
                Err(EXIT_USAGE)
            }
            Some(_) => Ok(()),
        }
    }

    /// [`check_port`](Self::check_port) for a port not yet parsed: its simulator options' errors too.
    pub(crate) fn check_port_str(&self, port: &str, err: &mut dyn Write) -> Result<(), i32> {
        let sim = match parse_sim(port) {
            Ok(o) => Some(o),
            Err(msg) if msg.is_empty() => None,
            Err(msg) => {
                let _ = writeln!(err, "{msg}");
                return Err(EXIT_USAGE);
            }
        };
        self.check_port(port, sim, err)
    }

    /// Run `f` on one command's port over the session's radio, holding it for the command: the operator's step
    /// between commands first (on the boot ROM path too; its radio is switched on again at the port's first read).
    pub(crate) fn with_port<R>(&self, boot_rom: bool, f: impl FnOnce(SessionPort<'_>) -> R) -> R {
        let mut radio = self
            .radio
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // the boot ROM path too: `flash recover` of a radio whose firmware answers reads its codeplug first (the
        // migration check), so a silent one is switched off and on as before any command; the boot ROM's own
        // switch-on comes at the port's first read after that
        session_operator(&mut radio, &self.handle);
        f(SessionPort::new(&mut radio, &self.handle, boot_rom))
    }
}

/// What the operator does between commands on a session's radio: waits for a radio still restarting (in real time,
/// which the sim's clock follows; at most 3 s: the CLI's "wait about 10 s"), and switches off and on one whose link
/// stayed silent after the loader's reset (the CLI's "power-cycle it"), then waits for it to start. A radio that is
/// off, dark or running the loader is left as it is.
fn session_operator(radio: &mut SimRadio, h: &SimHandle) {
    let settle = |radio: &mut SimRadio| {
        let until = std::time::Instant::now() + Duration::from_secs(3);
        let mut buf = [0u8; 256];
        while matches!(h.line(), Line::Rom | Line::EnterPending | Line::Booting)
            && std::time::Instant::now() < until
        {
            let _ = radio.read(&mut buf, Duration::from_millis(5));
        }
    };
    settle(radio);
    if h.line() == Line::SilentFirmware {
        h.power_cycle();
        settle(radio);
    }
}

/// `flash bench`: the summary of `<data_dir>/bench.jsonl`.
fn run_bench(out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let Some(dir) = default_data_dir() else {
        let _ = writeln!(err, "no data directory (no home directory)");
        return EXIT_USAGE;
    };
    let path = dir.join("bench.jsonl");
    match crate::bench::read(&path) {
        Ok(Some(lines)) if !lines.is_empty() => {
            let _ = write!(out, "{}", crate::bench::summary(&lines));
            0
        }
        Ok(_) => {
            let _ = writeln!(out, "no bench log yet ({})", path.display());
            0
        }
        Err(e) => {
            let _ = writeln!(err, "{}: {e}", path.display());
            EXIT_REFUSED
        }
    }
}

/// A subcommand other than `check` over a simulated port the caller opened ([`Gate0::Simulator`]): what [`run`] runs
/// for `--port sim`, and what the tests drive with one radio carried from command to command.
pub fn run_on<T: Transport + Simulated>(
    cmd: &FlashCmd,
    t: &mut T,
    env: &FlashEnv,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    run_on_flashed(cmd, t, env, confirm, out, err).code
}

/// [`run_on`], returning the gate's outcome (code, bundle, plan, report) rather than only the exit code.
pub fn run_on_flashed<T: Transport + Simulated>(
    cmd: &FlashCmd,
    t: &mut T,
    env: &FlashEnv,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Flashed {
    run_on_gated_flashed(cmd, t, Gate0::Simulator, env, confirm, out, err)
}

/// [`run_on`] with gate 0's answer given: a real port's comes from `gates::flash::open_real_port`.
pub fn run_on_gated<T: Transport + Simulated>(
    cmd: &FlashCmd,
    t: &mut T,
    gate0: Gate0,
    env: &FlashEnv,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    run_on_gated_flashed(cmd, t, gate0, env, confirm, out, err).code
}

fn run_on_gated_flashed<T: Transport + Simulated>(
    cmd: &FlashCmd,
    t: &mut T,
    gate0: Gate0,
    env: &FlashEnv,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Flashed {
    run_gated_logged(cmd, t, gate0, env, false, confirm, out, err)
}

/// [`run_on_gated_flashed`] with whether the migration check's class (a) hits may be accepted by typing `clear N`.
#[allow(clippy::too_many_arguments)]
fn run_gated_logged<T: Transport + Simulated>(
    cmd: &FlashCmd,
    t: &mut T,
    gate0: Gate0,
    env: &FlashEnv,
    clear_by_typing: bool,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Flashed {
    let _ = crate::bench::take_warnings();
    let f = run_gated(cmd, t, gate0, env, clear_by_typing, confirm, out, err);
    // the bench log could not be written: said once, after the command, and the exit code stands
    for w in crate::bench::take_warnings() {
        let _ = writeln!(err, "{w}");
    }
    f
}

#[allow(clippy::too_many_arguments)]
fn run_gated<T: Transport + Simulated>(
    cmd: &FlashCmd,
    t: &mut T,
    gate0: Gate0,
    env: &FlashEnv,
    clear_by_typing: bool,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Flashed {
    let allow_scripted = std::env::var(ALLOW_SCRIPTED_WRITE).is_ok_and(|v| v == "1");
    // slow cable mode on whatever timings are in use (the real ones, or the sim's)
    let slow;
    let env = if cmd.slow_cable() {
        let mut e = env.clone();
        e.timing.rom_repeat = Some(ROM_REPEAT);
        slow = e;
        &slow
    } else {
        env
    };
    let f: Flashed = match cmd {
        FlashCmd::Check(a) => return Flashed::code(run_check(a, out, err)),
        FlashCmd::Bench => return Flashed::code(run_bench(out, err)),
        FlashCmd::Backup(a) => {
            if let Some(p) = &a.out
                && let Err(c) = free_path(p, err)
            {
                return Flashed::code(c);
            }
            let mut f = run_flash_backup(
                t,
                gate0,
                &FlashBackupRequest {
                    entry: if a.via_rom {
                        Entry::BootRom
                    } else {
                        Entry::DebugLink
                    },
                    data_flash: a.data_flash,
                },
                env,
                confirm,
                out,
                err,
            );
            // copied whenever a bundle was saved, whatever the exit code
            if let (Some(saved), Some(to)) = (&f.bundle, &a.out) {
                match copy_new(saved, to) {
                    Ok(()) => {
                        let _ = writeln!(out, "copied to {}", to.display());
                    }
                    Err(e) => {
                        let _ = writeln!(err, "{}: {e}", to.display());
                        f.code = EXIT_REFUSED;
                        return f;
                    }
                }
            }
            f
        }
        FlashCmd::Write(a) => {
            let (image, manifest) = match load_image(&a.image, a.manifest.as_deref(), err) {
                Ok(x) => x,
                Err(c) => return Flashed::code(c),
            };
            run_flash_write(
                t,
                gate0,
                &FlashWriteRequest {
                    image,
                    manifest,
                    entry: Entry::DebugLink,
                    backup: backup_choice(a.backup, a.use_backup.as_deref()),
                    data_flash: a.data_flash,
                    dry_run: a.dry_run,
                    yes: a.yes,
                    allow_scripted,
                    expect_plan: a.expect_plan.clone(),
                    accept_clear_transmit: a.accept_clear_transmit,
                    clear_by_typing,
                },
                env,
                confirm,
                out,
                err,
            )
        }
        FlashCmd::Restore(a) => run_flash_restore(
            t,
            gate0,
            &FlashRestoreRequest {
                bundle: a.bundle.clone(),
                entry: Entry::DebugLink,
                backup: backup_choice(a.backup, a.use_backup.as_deref()),
                dry_run: a.dry_run,
                yes: a.yes,
                allow_scripted,
                expect_plan: a.expect_plan.clone(),
                accept_unproven: a.accept_unproven,
                accept_clear_transmit: a.accept_clear_transmit,
                clear_by_typing,
            },
            env,
            confirm,
            out,
            err,
        ),
        FlashCmd::Recover(a) => {
            let journal = match env.journal().load() {
                Ok(j) => j,
                Err(e) => {
                    let _ = writeln!(err, "{e}. Nothing was written (the loader was not sent)");
                    return Flashed::code(EXIT_REFUSED);
                }
            };
            let restore = match &journal {
                Some(j) => {
                    let _ = writeln!(
                        out,
                        "recovering the interrupted {} recorded in {} (created {})",
                        j.kind,
                        env.journal().path().display(),
                        j.created
                    );
                    j.kind == "restore"
                }
                None if a.use_backup.is_none() => {
                    let _ = writeln!(
                        err,
                        "no unfinished write or restore is recorded ({}): nothing to recover from a journal. If the \
                         radio is half-written all the same (the journal was lost, or the write ran on another \
                         machine), name a backup of it: --use-backup BUNDLE (you type `use NAME`). \
                         Nothing was written (the loader was not sent)",
                        env.journal().path().display()
                    );
                    return Flashed::code(EXIT_REFUSED);
                }
                None => {
                    let _ = writeln!(
                        out,
                        "no journal is recorded: recovering with the backup named by --use-backup"
                    );
                    open_bundle(&a.file).is_ok()
                }
            };
            // the backup gate: the journal's bundle or the typed override, never a fresh backup of a half-written one
            let backup = backup_choice(false, a.use_backup.as_deref());
            if restore {
                run_flash_restore(
                    t,
                    gate0,
                    &FlashRestoreRequest {
                        bundle: a.file.clone(),
                        entry: Entry::BootRom,
                        backup,
                        dry_run: a.dry_run,
                        yes: a.yes,
                        allow_scripted,
                        expect_plan: a.expect_plan.clone(),
                        accept_unproven: a.accept_unproven,
                        // gate 1b runs on the boot ROM path too when identify heard the firmware (its family known)
                        accept_clear_transmit: a.accept_clear_transmit,
                        clear_by_typing,
                    },
                    env,
                    confirm,
                    out,
                    err,
                )
            } else {
                let (image, manifest) = match load_image(&a.file, a.manifest.as_deref(), err) {
                    Ok(x) => x,
                    Err(c) => return Flashed::code(c),
                };
                run_flash_write(
                    t,
                    gate0,
                    &FlashWriteRequest {
                        image,
                        manifest,
                        entry: Entry::BootRom,
                        backup,
                        data_flash: false,
                        dry_run: a.dry_run,
                        yes: a.yes,
                        allow_scripted,
                        expect_plan: a.expect_plan.clone(),
                        // as for the restore above: gate 1b when the radio's family is known
                        accept_clear_transmit: a.accept_clear_transmit,
                        clear_by_typing,
                    },
                    env,
                    confirm,
                    out,
                    err,
                )
            }
        }
        FlashCmd::Verify(a) => {
            let (image, manifest) = match load_image(&a.image, a.manifest.as_deref(), err) {
                Ok(x) => x,
                Err(c) => return Flashed::code(c),
            };
            run_flash_verify(t, gate0, &image, manifest.as_ref(), env, out, err)
        }
    };
    if f.code == EXIT_WRITE_FAILED
        && env.journal().path().exists()
        && let Some((port, file)) = cmd.port_and_file()
    {
        let _ = writeln!(
            err,
            "next: if the radio still answers, the same command again; if it does not, `rf-tui flash recover --port \
             {port} {}`",
            file.display()
        );
    }
    f
}

fn backup_choice(fresh: bool, named: Option<&Path>) -> BackupChoice {
    match (fresh, named) {
        (_, Some(p)) => BackupChoice::Use(p.to_path_buf()),
        (true, None) => BackupChoice::Fresh,
        (false, None) => BackupChoice::Neither,
    }
}

fn read_manifest(path: &Path) -> Result<Manifest, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| format!("{}: not a release manifest ({e})", path.display()))
}

fn load_image(
    image: &Path,
    manifest: Option<&Path>,
    err: &mut dyn Write,
) -> Result<(Vec<u8>, Option<Manifest>), i32> {
    let bytes = fs::read(image).map_err(|e| {
        let _ = writeln!(
            err,
            "{}: {e}. Nothing was written (the loader was not sent)",
            image.display()
        );
        EXIT_REFUSED
    })?;
    let manifest = match manifest.map(read_manifest) {
        None => None,
        Some(Ok(m)) => Some(m),
        Some(Err(e)) => {
            let _ = writeln!(err, "{e}. Nothing was written (the loader was not sent)");
            return Err(EXIT_REFUSED);
        }
    };
    Ok((bytes, manifest))
}

/// `PATH` and `PATH.partial` are both free (a copy never overwrites).
fn free_path(p: &Path, err: &mut dyn Write) -> Result<(), i32> {
    let partial = PathBuf::from(format!("{}.partial", p.display()));
    for q in [p.to_path_buf(), partial] {
        if q.symlink_metadata().is_ok() {
            let _ = writeln!(
                err,
                "{} exists: not overwriting it. Nothing was written (the loader was not sent)",
                q.display()
            );
            return Err(EXIT_REFUSED);
        }
    }
    Ok(())
}

/// Copy `from` to `to`, which must not exist (mode 0600 on unix), through `to.partial`.
fn copy_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let bytes = fs::read(from)?;
    let partial = PathBuf::from(format!("{}.partial", to.display()));
    let mut o = fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(&partial)?;
    let r = f.write_all(&bytes).and_then(|()| f.sync_all());
    drop(f);
    if let Err(e) = r {
        let _ = fs::remove_file(&partial);
        return Err(e);
    }
    if to.symlink_metadata().is_ok() {
        let _ = fs::remove_file(&partial);
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "exists: not overwriting it",
        ));
    }
    fs::rename(&partial, to)
}

/// `flash check`: what the image is and every reason it would be refused. Offline: no port is opened.
pub fn run_check(a: &CheckArgs, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let bytes = match fs::read(&a.image) {
        Ok(b) => b,
        Err(e) => {
            let _ = writeln!(err, "{}: {e}", a.image.display());
            return EXIT_REFUSED;
        }
    };
    let manifest = match a.manifest.as_deref().map(read_manifest) {
        None => None,
        Some(Ok(m)) => Some(m),
        Some(Err(e)) => {
            let _ = writeln!(err, "{e}");
            return EXIT_REFUSED;
        }
    };
    let sectors = bytes.len().div_ceil(map::SECTOR as usize);
    let _ = writeln!(out, "image: {}", a.image.display());
    let _ = writeln!(
        out,
        "size: {} bytes, {sectors} sectors of {} bytes at 0x{:08X} (at most {} bytes)",
        bytes.len(),
        map::SECTOR,
        map::APP_BASE,
        map::MAX_IMAGE
    );
    let checked = image::check_image(&bytes, manifest.as_ref());
    // the git string and the manifest's source are facts about the file even when it is refused
    let git = image::git_of_image(&bytes);
    match &git {
        Some(g) => {
            let _ = writeln!(out, "git: {g}");
        }
        None => {
            let _ = writeln!(out, "git: none: identity can't be checked after a write");
        }
    }
    let source = if manifest.is_some() {
        image::ManifestSource::Supplied
    } else {
        image::ManifestSource::Built
    };
    let _ = writeln!(
        out,
        "manifest: {} ({})",
        source.label(),
        match source {
            image::ManifestSource::Supplied => "supplied, checked against the image",
            image::ManifestSource::Built => "built from the image",
        }
    );
    match checked {
        Ok(CheckedImage { .. }) => {
            let _ = writeln!(out, "result: accepted (every check passed)");
            0
        }
        Err(first) => {
            let mut reasons = vec![first.to_string()];
            // the other checks too, so one run shows everything wrong (the gates stop at the first)
            if bytes.len() >= 4 && !matches!(first, image::ImageError::Degenerate) {
                let mut more: Vec<String> = Vec::new();
                if let Err(e) = image::board_check(&bytes) {
                    more.push(e.to_string());
                }
                let m = manifest
                    .clone()
                    .unwrap_or_else(|| image::dev_build_manifest(&bytes));
                if let Err(e) = image::verify_manifest(&m, &bytes) {
                    more.push(e.to_string());
                }
                for r in more {
                    if !reasons.contains(&r) {
                        reasons.push(r);
                    }
                }
            }
            let _ = writeln!(out, "result: refused");
            for r in reasons {
                let _ = writeln!(err, "refused: {r}");
            }
            EXIT_REFUSED
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The caller's countdown choice reaches the environment, a real port's and the simulator's; the timings stay
    /// each one's own.
    #[test]
    fn env_for_takes_the_countdown_choice() {
        let d = PathBuf::from("/nonexistent/data");
        for countdown in [false, true] {
            let real = env_for(d.clone(), true, countdown);
            assert_eq!(real.rom_countdown, countdown);
            assert_eq!(real.timing.rom_wait, Timing::default().rom_wait);
            assert_eq!(real.data_dir, d);
            let sim = env_for(d.clone(), false, countdown);
            assert_eq!(sim.rom_countdown, countdown);
            assert_eq!(sim.timing.rom_wait, sim_env(d.clone()).timing.rom_wait);
            assert_eq!(sim.data_dir, d);
        }
    }
}
