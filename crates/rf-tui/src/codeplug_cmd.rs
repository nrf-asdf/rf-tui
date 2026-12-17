//! `rf-tui codeplug read|show|export-csv|validate|import-csv|migrate-check`: read-only access to the radio's
//! codeplug, or to a codeplug file, plus the offline CSV import and the fork-upstream migration check. Nothing here
//! writes to the radio (`write` is the gates' own).
//!
//! The family a codeplug is read with (spec §8.2-8.3): `--family` when given; else, over a port, the radio's (from
//! identify; an Unknown radio needs `--family`); else, for a file, the image's markers ([`image_family`]): a file
//! with none (a plain FM/DMR codeplug) is read as the fork's with a note (ruling R13; `migrate-check` refuses it), and
//! one with both families' needs `--family`.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand, ValueEnum};
use dm32_codeplug::Family;
use dm32_codeplug::csv::export_all;
use dm32_codeplug::csv::{ImportProblem, import_all};
use dm32_codeplug::family::{
    Hit, HitClass, ImageFamily, image_family, migration_check, migration_source,
};
use dm32_codeplug::fields::mhz;
use dm32_codeplug::image::{CODEPLUG_SPAN, DM32_PHYS_BASE, EDITOR_REGIONS, Image};
use dm32_codeplug::keyring::redacted;
use dm32_codeplug::kv::AreaState;
use dm32_codeplug::model::{Codeplug, decode};
use dm32_codeplug::records::CallType;
use dm32_codeplug::validate::{
    EncodeRefused, Level, Problem, ValidateOpts, encode_checked, table_label, validate,
};
use dm32_proto::cps::{CpsReader, CpsTiming};
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::{Firmware, Timing as IdentifyTiming, identify};
use dm32_proto::serial::OpenError;
use dm32_proto::transport::Transport;
use sha2::{Digest, Sha256};

use crate::compat::{codeplug_family, radio_family};
use crate::flash_cmd::SimSession;
use crate::safe_write::{CommitOps, create_partial, exists_message, finalize, hex, partial_path};

/// Exit code for every failure here (open, I/O, link, bad file, refusal to overwrite).
const EXIT_FAIL: i32 = 3;
/// `migrate-check`: a class (a) hit was found (a channel that may transmit in the clear on the other family).
pub const EXIT_CLASS_A: i32 = 4;
/// The firmware family cannot be told without `--family` (a file with no markers or both families', a radio of an
/// unknown family): a usage error, nothing read further.
pub const EXIT_NEEDS_FAMILY: i32 = crate::gates::EXIT_USAGE;
/// `import-csv` only: the model passed validation but the encoder refused it (settings area full, or fields of
/// another type). Nothing is written.
pub const EXIT_ENCODE_REFUSED: i32 = 4;
const CHUNK: u16 = 4096;
const FLASH_16MIB: usize = 0x100_0000;
const EEPROM_64KIB: usize = 0x1_0000;
const CSV_NAMES: [&str; 6] = [
    "contacts.csv",
    "rx-group-lists.csv",
    "dtmf-contacts.csv",
    "aprs.csv",
    "channels.csv",
    "zones.csv",
];

#[derive(Subcommand)]
pub enum CodeplugCmd {
    /// Read the codeplug off the radio into an image file; never overwrites.
    Read(ReadArgs),
    /// List channels, zones, contacts, RX lists, general settings, systems, the keyring (no key bytes), DTMF contacts or APRS.
    Show(ShowArgs),
    /// Write the six CSV files (contacts, RX lists, DTMF contacts, APRS, channels, zones).
    ExportCsv(ExportArgs),
    /// Validate the codeplug as the web app does; exit 0 without errors, 3 with.
    Validate(ValidateArgs),
    /// Import CSV files into a codeplug image and write a new image (offline; never touches the radio).
    ImportCsv(ImportArgs),
    /// What changes when a codeplug made for one firmware family goes to a radio of the other: every hit by safety
    /// class; exit 0 with no class (a) hit (transmits in the clear where the other family encrypts), 4 with one.
    MigrateCheck(MigrateArgs),
    /// Write a codeplug image to the radio: eight gates, a fresh backup, then a typed confirmation (a dry run without one).
    #[command(after_help = WRITE_HELP)]
    Write(WriteArgs),
}

/// `codeplug write --help`: what it does before anything is sent, and its exit codes.
pub const WRITE_HELP: &str = "\
Before anything is sent: identify (open firmware this build knows, a DM-32 board, programming not locked), validate
and encode the file with the radio's features, check the radio's storage (ours, with a flash map, codeplug at
0x700000), read the chip UID and the radio's codeplug afresh, merge the settings area, plan the sectors, and save
the fresh read as a backup (never overwrites; mode 0600; default
~/.local/share/rf-tui/radios/<UID>/backups/, the UID just read). Then the plan, the estimated time and any
key changes (algorithm and ID only) are shown and you type the number of sectors to write, as `write N`. Without
that answer (--dry-run, no answer, or stdin not a terminal) it is a dry run: nothing is sent. An interactive
confirmation needs stdout on the terminal too (the plan is printed there). After the answer the chip UID and every
planned sector are read again: if the radio changed while the prompt waited, nothing is sent. After the write every
written sector is read back and compared; only then is the session closed (C 5).

Every dry run and confirmation prints a plan hash (SHA-256 of the runs and the radio's chip UID). --expect-plan
HASH refuses, sending nothing, unless the fresh plan's hash is HASH.

A write that would delete or replace a traffic key the radio holds is refused unless --replace-keys is given.

When the radio offers the fast protocol (CPS_FAST in its VERSION features, a sane CODEPLUG INFO) the read, the
re-read and the write go over it unless --cps is given, with the same gates, plan, hash, backup and confirmation:
each planned sector is sent as one whole 4 KB block (the radio's own bytes outside the plan unchanged), verified by
CRC-32 before the COMMIT that ends the session. A block whose frame would hold hazard bytes goes over the X path
after it, in the same run. A radio without it falls back to the X path with a note.

A file made for the other firmware family than the radio's (the family its contents show, whatever --family says; a
file that shows neither is checked as if made for the other family, its class (a) hits only) runs the migration
check first, as migrate-check, and its
report is printed. A class (a) hit (a channel that may transmit in the clear on this radio) refuses the write, exit
3, unless --accept-clear-transmit is given; the accepted hits then go into the plan hash. The radio's family's
validation and settings-area merge apply. A file with signs of both families needs --family (exit 2).

An upstream build that is not on rf-tui's known-good list is not refused outright for the codeplug: rf-tui decodes the
codeplug it just read, encodes it back and compares. Only an identical result goes on, after a warning and the typed
word `unknown` (a scripted write adds --accept-unknown-build). A codeplug that does not come back identically stays
read-only (exit 3, naming the offset and length). iddb and live control keep refusing such a build.

--yes skips the typed answer. It is for the simulated radio; on a real port it is refused unless
RFTUI_ALLOW_SCRIPTED_WRITE=1 is set in the environment and --expect-plan is given: run with --dry-run, show the
operator the plan and its hash, then run again with --yes --expect-plan HASH.

Exit codes:
  0  written and verified; or nothing sent: a dry run, no confirmation, or the radio already holds this codeplug
  2  usage error (bad flags, --yes on a real port without RFTUI_ALLOW_SCRIPTED_WRITE=1 and --expect-plan, an
     interactive confirmation with stdout not a terminal, a file with signs of both families without --family, or
     --yes on a build not on the known-good list without --accept-unknown-build); nothing sent
  3  refused or failed before anything was sent: a gate (identify, validation errors, class (a) migration hits not
     accepted, storage, chip UID, settings area and keys, plan), the file, the port, the read, the backup, a plan
     hash other than --expect-plan, or the radio changed while the prompt waited; nothing sent
  4  the codeplug passed validation but a safety check or the encoder refused it (as import-csv); nothing sent
  5  the typed answer was not `write N` (or not `unknown`, for a build not on the known-good list); nothing sent
  6  the write or its read-back verify failed after sending: the radio will load what it now holds when its session
     ends; write it again (the backup holds what it held before)
  7  written and verified, but closing the session (C 5) failed: the radio loads the new codeplug when its session
     ends or it restarts";

#[derive(Args)]
pub struct WriteArgs {
    #[arg(long)]
    pub port: String,
    /// The codeplug image to write (from `codeplug read` or `import-csv`).
    #[arg(long, required_unless_present = "touch", conflicts_with = "touch")]
    pub file: Option<PathBuf>,
    /// Keep the radio's own name, DMR ID and boot text.
    #[arg(long, conflicts_with = "touch")]
    pub keep_identity: bool,
    /// Where to save the fresh read before anything is sent; it and PATH.partial must not exist.
    #[arg(long, value_name = "PATH")]
    pub backup: Option<PathBuf>,
    /// Run every gate and save the backup, show the plan, send nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Skip the typed confirmation (the simulated radio only; see below).
    #[arg(long)]
    pub yes: bool,
    /// Refuse, sending nothing, unless the plan's hash is this one (from a dry run).
    #[arg(long, value_name = "SHA256")]
    pub expect_plan: Option<String>,
    /// Allow the write to delete or replace traffic keys the radio holds.
    #[arg(long)]
    pub replace_keys: bool,
    /// Developer: rewrite one sector as it is (X 1, X 3, read-back, C 5), through the same gates and backup. It cannot
    /// prove which sector X 1 prepared (a stall cutting X 1 short makes the firmware prepare sector 0; that rewrite is
    /// identical and harmless, and the read-back of the touched sector still passes).
    #[arg(long, hide = true, value_name = "SECTOR", value_parser = parse_sector)]
    pub touch: Option<u32>,
    /// Write over the stage 4 X path (X 1 / X 2 / X 3) even when the radio offers the fast protocol.
    #[arg(long)]
    pub cps: bool,
    /// The firmware family a file whose contents show both families was made for (required then). A file showing one
    /// family's signs is checked as that family's whatever this says; one showing neither as the other family's than
    /// the radio's.
    #[arg(long, value_enum, conflicts_with = "touch")]
    pub family: Option<FamilyArg>,
    /// Write although the migration check (a file made for the other firmware family) found class (a) hits:
    /// channels that may transmit in the clear on this radio. The accepted hits are part of the plan's hash.
    #[arg(long, conflicts_with = "touch")]
    pub accept_clear_transmit: bool,
    /// Write although the radio runs an upstream build that is not on rf-tui's known-good list, once rf-tui read its codeplug
    /// and encoded it back identically. A scripted write (`--yes`) needs this; an interactive one types `unknown`.
    #[arg(long)]
    pub accept_unknown_build: bool,
}

fn parse_sector(s: &str) -> Result<u32, String> {
    let v = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16),
        None => s.parse(),
    };
    v.map_err(|_| format!("{s:?} is not an address (0x3000 or 12288)"))
}

#[derive(Args)]
pub struct ValidateArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    #[arg(long)]
    pub json: bool,
    #[arg(long, value_enum, help = FAMILY_HELP)]
    pub family: Option<FamilyArg>,
}

/// `--family` on the commands that read a codeplug.
const FAMILY_HELP: &str = "Read the codeplug with this firmware family's meanings (default: the radio's, or for a \
     file the family its contents show, the fork's when they show neither; required when they show both, or the \
     radio's family cannot be told)";

#[derive(Args)]
pub struct MigrateArgs {
    /// The codeplug image to check.
    #[arg(long)]
    pub file: PathBuf,
    /// The family of the radio it would go to.
    #[arg(long, value_enum)]
    pub to: FamilyArg,
    /// The family the image was made for (default: the family its contents show; required when they show none, or
    /// both).
    #[arg(long, value_enum)]
    pub family: Option<FamilyArg>,
}

#[derive(Args)]
pub struct ImportArgs {
    /// The base codeplug image (the radio's own bytes, keys included).
    #[arg(long)]
    pub file: PathBuf,
    /// A directory (its `*.csv` files) or individual CSV files.
    #[arg(long, required = true, num_args = 1..)]
    pub csv: Vec<PathBuf>,
    /// The new image; it and OUT.partial must not exist.
    #[arg(long)]
    pub out: PathBuf,
    #[arg(long)]
    pub json: bool,
    /// Refuse (exit 3, write nothing) if any import problem was reported or any column was ignored. Without it, as in the web app, rows with
    /// problems are skipped or partly taken, the image is written and the exit code is 0.
    #[arg(long)]
    pub strict: bool,
    #[arg(long, value_enum, help = FAMILY_HELP)]
    pub family: Option<FamilyArg>,
}

#[derive(Args)]
pub struct ReadArgs {
    #[arg(long)]
    pub port: String,
    /// Destination file; it and FILE.partial must not exist.
    #[arg(long)]
    pub out: PathBuf,
    /// Read over the stage 4 X path (R 1) even when the radio offers the fast protocol.
    #[arg(long)]
    pub cps: bool,
}

#[derive(Args)]
pub struct SourceArgs {
    /// Read from the radio on this serial port.
    #[arg(long, conflicts_with = "file", required_unless_present = "file")]
    pub port: Option<String>,
    /// Read from a codeplug image, a 16 MiB flash dump or a 64 KiB EEPROM dump.
    #[arg(long)]
    pub file: Option<PathBuf>,
}

#[derive(Args)]
pub struct ShowArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    #[arg(long, value_enum, default_value = "channels")]
    pub what: What,
    /// Print the whole decoded model as JSON (ignores --what).
    #[arg(long)]
    pub json: bool,
    #[arg(long, value_enum, help = FAMILY_HELP)]
    pub family: Option<FamilyArg>,
}

/// `--family`: the firmware family whose meanings a codeplug is read with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum FamilyArg {
    Fork,
    Upstream,
}

impl From<Family> for FamilyArg {
    fn from(f: Family) -> FamilyArg {
        match f {
            Family::Fork => FamilyArg::Fork,
            Family::Upstream => FamilyArg::Upstream,
        }
    }
}

impl From<FamilyArg> for Family {
    fn from(f: FamilyArg) -> Family {
        match f {
            FamilyArg::Fork => Family::Fork,
            FamilyArg::Upstream => Family::Upstream,
        }
    }
}

#[derive(Args)]
pub struct ExportArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    /// Directory for the CSV files; created if missing, and none of the files may exist.
    #[arg(long)]
    pub out: PathBuf,
    #[arg(long, value_enum, help = FAMILY_HELP)]
    pub family: Option<FamilyArg>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum What {
    Channels,
    Zones,
    Contacts,
    RxLists,
    General,
    Systems,
    Keyring,
    Dtmf,
    Aprs,
}

type Opener = Box<dyn FnOnce(&str) -> Result<Box<dyn Transport>, OpenError>>;

/// Where `show` and `export-csv` take the codeplug from.
pub enum Source {
    File(PathBuf),
    Port {
        open: Opener,
        port: String,
        timing: CpsTiming,
    },
}

/// The USB network `codeplug.bin` (editor/files.js `TFTP_SIZE`).
const TFTP_SIZE: usize = 0xAEE60;

/// The first bytes of the TUI's autosaved draft (`<data_dir>/drafts/current.bin`): its model with every key byte
/// taken out. [`classify_file`] refuses a file that starts with them, wherever it is and whatever its name, so a copy
/// of a draft is never loaded as a codeplug (a stripped image is otherwise indistinguishable from a keyless radio's,
/// and a write of it would zero the radio's keys).
pub const DRAFT_MAGIC: &[u8] = b"DM32-TUI DRAFT, NO KEY BYTES\n";

/// [`classify_file`]'s refusal of a draft.
pub const DRAFT_REFUSED: &str =
    "this is rf-tui's autosaved draft, which holds no key bytes: restore it in the TUI instead";

/// Whether a file of `len` bytes has a length [`classify_file`] accepts: exactly 16 MiB, exactly 64 KiB, or at least
/// `TFTP_SIZE`. For listing files the editor can open, before reading any of them.
pub fn codeplug_size_ok(len: u64) -> bool {
    len == FLASH_16MIB as u64 || len == EEPROM_64KIB as u64 || len >= TFTP_SIZE as u64
}

/// Classifies a file by length, as editor/files.js `openFile` does, and returns the codeplug image plus a
/// warning (several are joined with `; `). Never refuses a file that has a recognised length: a file with no
/// codeplug records in it only draws the warning.
///
/// - exactly 16 MiB: a data-flash dump, so the window `0x700000..+CODEPLUG_SPAN`. The web app keeps the window
///   up to the end of its DMR ID database when that lies past the span; this is cut at the span, which holds
///   every table `codeplug` reads;
/// - exactly 64 KiB: an EEPROM-only dump, padded with 0xFF;
/// - `TFTP_SIZE` (0xAEE60, the USB network `codeplug.bin`) or larger: the image, padded with 0xFF up to
///   `CODEPLUG_SPAN` if shorter, as is otherwise;
/// - anything else: an error.
///
/// A file that starts with [`DRAFT_MAGIC`] is refused whatever its length.
pub fn classify_file(bytes: &[u8]) -> Result<(Image, Option<String>), String> {
    if bytes.starts_with(DRAFT_MAGIC) {
        return Err(DRAFT_REFUSED.into());
    }
    let base = DM32_PHYS_BASE as usize;
    let mut warns: Vec<String> = Vec::new();
    let img = match bytes.len() {
        FLASH_16MIB => {
            let img = Image::from_bytes(&bytes[base..base + CODEPLUG_SPAN]);
            if !has_codeplug_evidence(&img) {
                warns.push(
                    "the 0x700000 window holds no codeplug records (empty codeplug, blank flash, or a \
                     stock-firmware dump?)"
                        .to_string(),
                );
            }
            img
        }
        EEPROM_64KIB => {
            warns.push(
                "64 KiB EEPROM-only file: banks 1-7 (channels 129-1024), contacts and RX lists are \
                 not in it, so they show as empty"
                    .into(),
            );
            let img = Image::from_bytes(bytes);
            if !has_codeplug_evidence(&img) {
                warns.push(NO_RECORDS.to_string());
            }
            img
        }
        n if n >= TFTP_SIZE => {
            let img = Image::from_bytes(bytes);
            if !has_codeplug_evidence(&img) {
                warns.push(NO_RECORDS.to_string());
            }
            img
        }
        n => {
            return Err(format!(
                "unrecognised codeplug file: {n} bytes; expected at least {TFTP_SIZE} (0x{TFTP_SIZE:X}), \
                 exactly {FLASH_16MIB} (a 16 MiB flash dump) or exactly {EEPROM_64KIB} (an EEPROM dump)"
            ));
        }
    };
    Ok((img, (!warns.is_empty()).then(|| warns.join("; "))))
}

const NO_RECORDS: &str =
    "the file holds no codeplug records (empty codeplug, or not a codeplug image?)";
pub(crate) const NO_RECORDS_READ: &str = "the image read from the radio holds no codeplug records (an empty codeplug, or the radio is \
     running stock firmware?)";

/// Whether the window holds any open-firmware records (a light version of detect.js
/// `openfwEvidence`: any decoded channel, zone, contact or list, or a callsign with a DMR ID).
pub fn has_codeplug_evidence(img: &Image) -> bool {
    // channels, zones, contacts, lists and the callsign decode alike for both families: the fork's reading will do
    let cp = decode(img, Family::Fork);
    !(cp.channels().is_empty()
        && cp.zones().is_empty()
        && cp.contacts().is_empty()
        && cp.rx_lists().is_empty())
        || (!cp.general.callsign.is_empty() && cp.general.dmr_id.is_some())
}

pub(crate) struct ReadFail {
    /// Physical address of the region that failed.
    pub(crate) at: u32,
    pub(crate) what: String,
}

/// Reads every `EDITOR_REGIONS` span, each with its own `read_range`.
pub(crate) fn read_regions(
    t: &mut dyn Transport,
    timing: CpsTiming,
    err: &mut dyn Write,
) -> Result<Vec<u8>, ReadFail> {
    let mut image = vec![0xFF; CODEPLUG_SPAN];
    let mut reader = CpsReader::new(t, timing);
    let total: usize = EDITOR_REGIONS.iter().map(|(a, b)| b - a).sum();
    let mut done = 0usize;
    for (a, b) in EDITOR_REGIONS {
        let phys = DM32_PHYS_BASE + a as u32;
        match reader.read_range(1, phys, (b - a) as u32, CHUNK, &mut |_, _| {}) {
            Ok(block) => {
                image[a..a + block.len()].copy_from_slice(&block);
                done += block.len();
                let _ = writeln!(
                    err,
                    "read: 0x{phys:X} +{} ({}%)",
                    block.len(),
                    done * 100 / total
                );
            }
            Err(e) => {
                return Err(ReadFail {
                    at: phys,
                    what: e.to_string(),
                });
            }
        }
    }
    Ok(image)
}

/// The editor regions over the path [`crate::fast_path::choose`] picks: identify first (the radio's VERSION features),
/// unless `cps` forces the X path.
fn read_by_route(
    t: &mut dyn Transport,
    timing: CpsTiming,
    cps: bool,
    err: &mut dyn Write,
) -> Result<Vec<u8>, ReadFail> {
    let features = if cps {
        String::new()
    } else {
        match identify(t, &IdentifyTiming::default()) {
            Ok(Firmware::OpenFw {
                version,
                via: dm32_proto::identify::Link::DebugLink,
                ..
            }) => version.features.join(","),
            Ok(_) => {
                let _ = writeln!(
                    err,
                    "note: the radio did not answer VERSION over the debug link (the fast protocol needs it): using the X \
                     path"
                );
                return read_regions(t, timing, err);
            }
            Err(e) => {
                let _ = writeln!(err, "note: identify failed ({e}): using the X path");
                return read_regions(t, timing, err);
            }
        }
    };
    match crate::fast_path::choose(t, &features, cps, false, err) {
        crate::fast_path::Route::Fast(_) => crate::fast_path::read_editor(t, err).map(|(i, _)| i),
        crate::fast_path::Route::X => read_regions(t, timing, err),
    }
}

/// The radio's codeplug, read into memory as `codeplug read` reads it ([`read_by_route`]: identify, then the fast
/// protocol when the radio offers it, else the X path), behind the read-only guard whatever port `t` is (the flash
/// gates hand their port in before the loader is sent: R3's pre-flash migration check). Writes no file. Progress on
/// `err`; `Err`: why the read failed.
pub(crate) fn read_radio_codeplug<T: Transport>(
    t: &mut T,
    err: &mut dyn Write,
) -> Result<Image, String> {
    /// The caller's port, borrowed for the guard.
    struct Lent<'a>(&'a mut dyn Transport);
    impl Transport for Lent<'_> {
        fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
            self.0.write_all(b)
        }
        fn read(&mut self, buf: &mut [u8], timeout: std::time::Duration) -> std::io::Result<usize> {
            self.0.read(buf, timeout)
        }
    }
    let mut guarded = ReadOnlyGuard::new(Lent(t));
    match read_by_route(&mut guarded, CpsTiming::default(), false, err) {
        Ok(b) => Ok(Image::from_bytes(&b)),
        Err(f) => Err(format!("the read failed at 0x{:06X}: {}", f.at, f.what)),
    }
}

/// `codeplug read`: exit 0 on success, 3 on any failure. The radio is read into memory first; on a read
/// failure nothing was ever written (neither `out` nor `<out>.partial` is created). Over the fast protocol when the
/// radio offers it, unless `cps` ([`crate::fast_path`]): the same bytes either way.
#[allow(clippy::too_many_arguments)]
pub fn run_read_with<'t>(
    open: impl FnOnce(&str) -> Result<Box<dyn Transport + 't>, OpenError>,
    port: &str,
    out_path: &Path,
    timing: CpsTiming,
    cps: bool,
    ops: &CommitOps,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let partial = partial_path(out_path);
    for p in [out_path, partial.as_path()] {
        if p.symlink_metadata().is_ok() {
            let _ = writeln!(err, "{}", exists_message(p, true));
            return EXIT_FAIL;
        }
    }
    let mut t = match open(port) {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return EXIT_FAIL;
        }
    };
    // The image is held in memory, so the partial is created only once the read has succeeded: a Ctrl-C (or a
    // crash) during the 13 s read leaves nothing behind to block the retry.
    let image = match read_by_route(&mut *t, timing, cps, err) {
        Ok(i) => i,
        Err(f) => {
            let _ = writeln!(
                err,
                "codeplug read failed at 0x{:06X}: {}; nothing was saved",
                f.at, f.what
            );
            return EXIT_FAIL;
        }
    };
    if !has_codeplug_evidence(&Image::from_bytes(&image)) {
        let _ = writeln!(err, "warning: {NO_RECORDS_READ}");
    }
    let mut file = match create_partial(&partial) {
        Ok(f) => f,
        Err(e) => {
            let _ = writeln!(err, "cannot create {}: {e}", partial.display());
            return EXIT_FAIL;
        }
    };
    if let Err(e) = file.write_all(&image) {
        // The file is incomplete: same as a read failure.
        let detail = format!(": cannot write {}: {e}", partial.display());
        return abandon(file, &partial, &detail, err);
    }
    if !finalize(
        "codeplug read",
        file,
        &partial,
        out_path,
        ops,
        0,
        image.len() as u32,
        err,
    ) {
        return EXIT_FAIL;
    }
    let _ = writeln!(
        out,
        "wrote {} ({} bytes) sha256 {}",
        out_path.display(),
        image.len(),
        hex(&Sha256::digest(&image))
    );
    0
}

/// The line for a failed read whose partial file was discarded (`removed` is the result of
/// removing it): "nothing was saved", or, when the removal failed, that the leftover is
/// incomplete and must be deleted.
pub fn abandon_message(detail: &str, partial: &Path, removed: &std::io::Result<()>) -> String {
    match removed {
        Ok(()) => format!("codeplug read failed{detail}; nothing was saved"),
        Err(e) => format!(
            "codeplug read failed{detail}; {} is incomplete and could not be removed: {e} \u{2014} delete it",
            partial.display()
        ),
    }
}

fn abandon(file: std::fs::File, partial: &Path, detail: &str, err: &mut dyn Write) -> i32 {
    drop(file);
    let removed = std::fs::remove_file(partial);
    let _ = writeln!(err, "{}", abandon_message(detail, partial, &removed));
    EXIT_FAIL
}

/// Loads the codeplug from `src`, writing warnings to `err`. `Err` is the exit code.
///
/// The model comes back **redacted** (`dm32_codeplug::keyring::redacted`: no traffic key, system secret or DMR Basic
/// Privacy key in it), and `show` and `export-csv` only ever see this one, so no key reaches their output. The
/// files `read` and `dump` write are the radio's own bytes and are not touched.
fn load(src: Source, family: Option<Family>, err: &mut dyn Write) -> Result<Codeplug, i32> {
    Ok(load_shown(src, family, err)?.0)
}

/// [`load`] plus, per system (in order), whether the **raw** model holds a secret: `redacted` clears every secret,
/// so the flag cannot be read off the shown model. Only the boolean leaves the raw model.
fn load_shown(
    src: Source,
    family: Option<Family>,
    err: &mut dyn Write,
) -> Result<(Codeplug, Vec<bool>), i32> {
    // a port is identified first: its family is the radio's (ruling R4)
    let (img, probe) = load_raw_probed(src, true, err)?;
    let raw = decode(
        &img,
        choose_family(&img, probe.as_ref(), family, Neutral::Fork, err)?,
    );
    let flags = raw.systems().iter().map(|s| s.has_secret()).collect();
    Ok((redacted(&raw), flags))
}

/// The image behind `src`, as stored (keys included): for `validate` and `import-csv`, which must see the live model.
/// Never print what comes out of this without `redacted`.
fn load_raw(src: Source, err: &mut dyn Write) -> Result<Image, i32> {
    Ok(load_raw_probed(src, false, err)?.0)
}

/// The radio's firmware features, as the web app's `features()` (app.js:127-129) gives them to `validate`: the
/// VERSION probe's `features` (a comma list), `""` when the radio answered without one (the CPS shim, or no
/// `features` key). Read-only: identify sends only VERSION, `R 9` and, on no answer, stock `PSEARCH`.
fn probe_features(t: &mut dyn Transport, err: &mut dyn Write) -> Result<Probe, i32> {
    match identify(t, &IdentifyTiming::default()) {
        Ok(fw) => {
            if let Err(why) = codeplug_readable(&fw) {
                let _ = writeln!(err, "{why}");
                return Err(EXIT_FAIL);
            }
            match &fw {
                Firmware::OpenFw { version, .. } => Ok(Probe {
                    features: version.features.join(","),
                    family: codeplug_family(radio_family(&fw)),
                    git: version.git.clone(),
                }),
                Firmware::Stock { .. } => unreachable!("codeplug_readable refused stock firmware"),
            }
        }
        Err(e) => {
            let _ = writeln!(err, "{e}");
            Err(EXIT_FAIL)
        }
    }
}

/// Whether the codeplug of the radio `fw` describes can be read: open firmware yes, stock no. The one decision
/// behind a codeplug read's probe and the editor's radio search; `Err` is the sentence for a person.
pub fn codeplug_readable(fw: &Firmware) -> Result<(), String> {
    match fw {
        Firmware::OpenFw { .. } => Ok(()),
        Firmware::Stock { .. } => {
            Err("the radio runs the stock firmware: the codeplug cannot be read here".to_string())
        }
    }
}

/// What identify tells a read: the features `validate` needs, and the radio's codeplug family (`None`: this build
/// cannot tell which family the radio's firmware `git` is).
struct Probe {
    features: String,
    family: Option<Family>,
    git: String,
}

/// For a person: the DM32-nxdn-p25 fork, upstream RadioFoundry.
pub(crate) fn family_title(f: Family) -> &'static str {
    match f {
        Family::Fork => "the DM32-nxdn-p25 fork",
        Family::Upstream => "upstream RadioFoundry",
    }
}

/// What [`choose_family`] does with a file that shows no sign of either family.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Neutral {
    /// Read it as the fork's, with [`NEUTRAL_NOTE`].
    Fork,
    /// Refuse without `--family`.
    Refuse,
}

/// The note when a file with no family's sign is read as the fork's.
pub const NEUTRAL_NOTE: &str = "note: the file shows no sign of either firmware family (a plain FM/DMR codeplug): \
     reading it as the DM32-nxdn-p25 fork's; --family upstream reads it as upstream RadioFoundry's";

/// The family the image is read with (spec §8.2-8.3): `flag` (`--family`) when given; over a port (`probe`), the
/// radio's, which an Unknown radio does not give; for a file, the family the image's markers show. A file with no
/// marker (Neutral) is read as the fork's with a note when `neutral` is [`Neutral::Fork`] (ruling R13: show, validate,
/// export-csv), else refused (import-csv writes a file, so it asks rather than guess). A file with both families' markers (Mixed), or a radio of an unknown family,
/// without `--family` is refused ([`EXIT_NEEDS_FAMILY`]).
fn choose_family(
    img: &Image,
    probe: Option<&Probe>,
    flag: Option<Family>,
    neutral: Neutral,
    err: &mut dyn Write,
) -> Result<Family, i32> {
    let refuse = |err: &mut dyn Write, why: String| {
        let _ = writeln!(
            err,
            "{why}: say which family to read it with, --family fork (the DM32-nxdn-p25 fork) or --family upstream \
             (upstream RadioFoundry); nothing was read further"
        );
        Err(EXIT_NEEDS_FAMILY)
    };
    match (flag, probe) {
        (Some(f), Some(Probe { family: Some(r), .. })) if f != *r => {
            let _ = writeln!(
                err,
                "warning: reading the codeplug as {}'s (--family {}), but the radio runs {}",
                family_title(f),
                f.name(),
                family_title(*r)
            );
            Ok(f)
        }
        (Some(f), _) => Ok(f),
        (None, Some(p)) => match p.family {
            Some(f) => Ok(f),
            None => refuse(
                err,
                format!(
                    "this build cannot tell whether the radio's firmware {} is the DM32-nxdn-p25 fork or upstream \
                     RadioFoundry",
                    p.git
                ),
            ),
        },
        (None, None) => match image_family(img) {
            ImageFamily::Fork { .. } => Ok(Family::Fork),
            ImageFamily::Upstream { .. } => Ok(Family::Upstream),
            ImageFamily::Neutral if neutral == Neutral::Fork => {
                let _ = writeln!(err, "{NEUTRAL_NOTE}");
                Ok(Family::Fork)
            }
            ImageFamily::Neutral => refuse(
                err,
                "the file shows no sign of either firmware family (a plain FM/DMR codeplug reads the same in both but \
                 for a few record bytes)"
                    .to_string(),
            ),
            ImageFamily::Mixed { fork, upstream } => refuse(
                err,
                format!(
                    "the file holds signs of both firmware families ({fork} of the fork's, {upstream} of upstream's); \
                     codeplug migrate-check lists what reads differently"
                ),
            ),
        },
    }
}

/// [`load_raw`], and with `probe` set and a port, the radio's features ([`probe_features`], before the read);
/// `None` for a file (no radio connected).
fn load_raw_probed(
    src: Source,
    probe: bool,
    err: &mut dyn Write,
) -> Result<(Image, Option<Probe>), i32> {
    let mut probed = None;
    let image = match src {
        Source::File(p) => {
            let bytes = std::fs::read(&p).map_err(|e| {
                let _ = writeln!(err, "cannot read {}: {e}", p.display());
                EXIT_FAIL
            })?;
            let (img, warn) = classify_file(&bytes).map_err(|e| {
                let _ = writeln!(err, "{}: {e}", p.display());
                EXIT_FAIL
            })?;
            if let Some(w) = warn {
                let _ = writeln!(err, "warning: {w}");
            }
            img
        }
        Source::Port { open, port, timing } => {
            let mut t = open(&port).map_err(|e| {
                let _ = writeln!(err, "{e}");
                EXIT_FAIL
            })?;
            if probe {
                probed = Some(probe_features(&mut *t, err)?);
            }
            match read_regions(&mut *t, timing, err) {
                Ok(b) => {
                    let img = Image::from_bytes(&b);
                    if !has_codeplug_evidence(&img) {
                        let _ = writeln!(err, "warning: {NO_RECORDS_READ}");
                    }
                    img
                }
                Err(f) => {
                    let _ = writeln!(
                        err,
                        "read failed at 0x{:06X}: {}; nothing was saved",
                        f.at, f.what
                    );
                    return Err(EXIT_FAIL);
                }
            }
        }
    };
    Ok((image, probed))
}

fn kv_condition(s: AreaState) -> &'static str {
    match s {
        AreaState::Valid => "valid",
        AreaState::Empty => "empty",
        AreaState::Bad => "bad (not a valid RFKV area; not decoded)",
        AreaState::Newer => "newer (not decoded)",
    }
}

fn table(out: &mut dyn Write, header: &[&str], rows: &[Vec<String>]) {
    let mut w: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            w[i] = w[i].max(c.chars().count());
        }
    }
    let line = |cells: Vec<&str>| {
        let s: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{c:<w$}", w = w[i]))
            .collect();
        s.join("  ").trim_end().to_string()
    };
    let _ = writeln!(out, "{}", line(header.to_vec()));
    for r in rows {
        let _ = writeln!(out, "{}", line(r.iter().map(String::as_str).collect()));
    }
}

fn system_type_name(id: u8, f: Family) -> String {
    match (id, f) {
        (1, _) => "T3".to_string(),
        (3, _) => "P25 trunked".to_string(),
        (4, Family::Upstream) => "NXDN".to_string(),
        (5, Family::Upstream) => "DMR AES".to_string(),
        (n, _) => format!("type {n}"),
    }
}

fn contact_name(cp: &Codeplug, n: u16) -> String {
    if n == 0 {
        return String::new();
    }
    cp.contacts()
        .iter()
        .find(|c| c.number() == n)
        .map(|c| c.name.clone())
        .unwrap_or_else(|| format!("#{n}"))
}

fn channel_rows(cp: &Codeplug) -> Vec<Vec<String>> {
    cp.channels()
        .iter()
        .map(|e| {
            let c = &e.channel;
            // the fork's Mode names the kind (as its CSV); upstream's is the base record's (as its CSV), and the Kind
            // column names the kind for both
            let mode = match e.kind() {
                Some(k) if cp.family() == Family::Fork => k.display_name(e.params()),
                _ if c.dmr => "DMR".to_string(),
                _ => "FM".to_string(),
            };
            let tones = if c.dmr {
                format!("CC{}", c.color_code)
            } else {
                let t = |t: &dm32_codeplug::fields::Tone| {
                    let s = t.to_string();
                    if s.is_empty() { "-".to_string() } else { s }
                };
                format!("{}/{}", t(&c.rx_tone), t(&c.tx_tone))
            };
            let ts = if c.dmr {
                if c.ts2 { "2" } else { "1" }.to_string()
            } else {
                "-".to_string()
            };
            vec![
                c.number().to_string(),
                c.name.clone(),
                mode,
                e.kind_label(),
                mhz(c.rx_hz),
                mhz(c.tx_hz),
                dm32_codeplug::csv::power_text(c.power),
                tones,
                ts,
                contact_name(cp, c.tx_contact()),
            ]
        })
        .collect()
}

fn show_text(cp: &Codeplug, secrets: &[bool], what: What, out: &mut dyn Write) {
    match what {
        What::Channels => table(
            out,
            &[
                "Number", "Name", "Mode", "Kind", "RX MHz", "TX MHz", "Power", "Tones/CC", "TS",
                "Contact",
            ],
            &channel_rows(cp),
        ),
        What::Zones => {
            let rows: Vec<Vec<String>> = cp
                .zones()
                .iter()
                .map(|z| {
                    vec![
                        z.slot().map(|s| s.to_string()).unwrap_or_default(),
                        z.name.clone(),
                        z.channels().len().to_string(),
                        z.channels()
                            .iter()
                            .map(|n| n.to_string())
                            .collect::<Vec<_>>()
                            .join(","),
                    ]
                })
                .collect();
            table(out, &["Slot", "Name", "Count", "Channels"], &rows);
        }
        What::Contacts => {
            let rows: Vec<Vec<String>> = cp
                .contacts()
                .iter()
                .map(|c| {
                    vec![
                        c.number().to_string(),
                        c.name.clone(),
                        c.id.to_string(),
                        match c.call {
                            CallType::Group => "Group",
                            CallType::Private => "Private",
                            CallType::All => "All",
                        }
                        .to_string(),
                        c.ts.filter(|&t| t != 0)
                            .map(|t| t.to_string())
                            .unwrap_or_default(),
                    ]
                })
                .collect();
            table(out, &["Number", "Name", "ID", "Call", "TS"], &rows);
        }
        What::RxLists => {
            let rows: Vec<Vec<String>> = cp
                .rx_lists()
                .iter()
                .map(|l| {
                    vec![
                        l.number().to_string(),
                        l.name.clone(),
                        l.members()
                            .iter()
                            .map(|&m| contact_name(cp, m))
                            .collect::<Vec<_>>()
                            .join("|"),
                    ]
                })
                .collect();
            table(out, &["Number", "Name", "Contacts"], &rows);
        }
        What::Systems => {
            let rows: Vec<Vec<String>> = cp
                .systems()
                .iter()
                .zip(secrets)
                .map(|(s, &secret)| {
                    vec![
                        s.number().to_string(),
                        system_type_name(s.type_id, cp.family()),
                        s.name.clone(),
                        s.own_id.to_string(),
                        s.entries.len().to_string(),
                        if secret { "yes" } else { "no" }.to_string(),
                    ]
                })
                .collect();
            table(
                out,
                &["Number", "Type", "Name", "Own ID", "Entries", "Secret"],
                &rows,
            );
        }
        What::Keyring => {
            let rows: Vec<Vec<String>> = cp
                .keyring()
                .keys()
                .iter()
                .map(|k| {
                    vec![
                        k.slot().map(|s| s.to_string()).unwrap_or_default(),
                        k.alg().token().to_string(),
                        k.id().to_string(),
                    ]
                })
                .collect();
            table(out, &["Slot", "Algorithm", "ID"], &rows);
        }
        What::Dtmf => {
            let rows: Vec<Vec<String>> = cp
                .dtmf_contacts()
                .iter()
                .map(|d| vec![d.number().to_string(), d.name.clone(), d.code.clone()])
                .collect();
            table(out, &["Number", "Name", "Code"], &rows);
        }
        What::Aprs => {
            let rows: Vec<Vec<String>> = cp
                .aprs()
                .iter()
                .map(|a| {
                    vec![
                        a.number().to_string(),
                        a.name.clone(),
                        a.ssid.to_string(),
                        if a.tx_hz == 0 {
                            String::new()
                        } else {
                            mhz(a.tx_hz)
                        },
                        a.comment.clone(),
                    ]
                })
                .collect();
            table(out, &["Number", "Name", "SSID", "TX MHz", "Comment"], &rows);
        }
        What::General => {
            let g = &cp.general;
            let _ = writeln!(out, "callsign: {}", g.callsign);
            let _ = writeln!(
                out,
                "dmr id: {}",
                g.dmr_id.map(|v| v.to_string()).unwrap_or_default()
            );
            let _ = writeln!(out, "group hang: {}", g.group_hang);
            let _ = writeln!(out, "private hang: {}", g.private_hang);
            let _ = writeln!(out, "boot line 1: {}", g.boot_line1);
            let _ = writeln!(out, "boot line 2: {}", g.boot_line2);
            let _ = writeln!(out, "channels: {}", cp.channels().len());
            let _ = writeln!(out, "zones: {}", cp.zones().len());
            let _ = writeln!(out, "contacts: {}", cp.contacts().len());
            let _ = writeln!(out, "rx lists: {}", cp.rx_lists().len());
        }
    }
}

/// `codeplug show`. The settings area's condition goes to stdout in text mode and to stderr in
/// JSON mode (so the JSON stays clean).
pub fn run_show_with(
    src: Source,
    what: What,
    json: bool,
    family: Option<Family>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let (cp, secrets) = match load_shown(src, family, err) {
        Ok(x) => x,
        Err(c) => return c,
    };
    let kv = format!("settings area: {}", kv_condition(cp.kv_state()));
    if json {
        let mut v = serde_json::to_value(&cp).expect("serialize codeplug");
        if let Some(systems) = v["systems"].as_array_mut() {
            for (s, &secret) in systems.iter_mut().zip(&secrets) {
                s["has_secret"] = secret.into();
            }
        }
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&v).expect("serialize codeplug")
        );
        let _ = writeln!(err, "{kv}");
    } else {
        let _ = writeln!(out, "{kv}");
        show_text(&cp, &secrets, what, out);
    }
    0
}

/// `codeplug export-csv`: creates `dir`, refuses if any of the six files (or its `.partial`) exists there, then
/// writes each through the safe writer (`FILE.partial`, 0600, fsync, no-replace commit).
pub fn run_export_csv_with(
    src: Source,
    dir: &Path,
    family: Option<Family>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    for n in CSV_NAMES {
        let p = dir.join(n);
        for q in [p.clone(), partial_path(&p)] {
            if q.symlink_metadata().is_ok() {
                let _ = writeln!(err, "{}", exists_message(&q, false));
                return EXIT_FAIL;
            }
        }
    }
    let cp = match load(src, family, err) {
        Ok(cp) => cp,
        Err(c) => return c,
    };
    if let Err(e) = std::fs::create_dir_all(dir) {
        let _ = writeln!(err, "cannot create {}: {e}", dir.display());
        return EXIT_FAIL;
    }
    for f in export_all(&cp) {
        let p = dir.join(f.name);
        if !write_new("export-csv", &p, &f.bytes, &CommitOps::real(), err) {
            return EXIT_FAIL;
        }
        let _ = writeln!(out, "wrote {}", p.display());
    }
    0
}

/// Writes `bytes` to `out_path` through the safe writer; on any failure says why on `err` and returns false.
fn write_new(
    noun: &str,
    out_path: &Path,
    bytes: &[u8],
    ops: &CommitOps,
    err: &mut dyn Write,
) -> bool {
    let partial = partial_path(out_path);
    let mut file = match create_partial(&partial) {
        Ok(f) => f,
        Err(e) => {
            let _ = writeln!(err, "cannot create {}: {e}", partial.display());
            return false;
        }
    };
    if let Err(e) = file.write_all(bytes) {
        drop(file);
        let removed = std::fs::remove_file(&partial);
        let _ = writeln!(err, "cannot write {}: {e}", partial.display());
        if let Err(r) = removed {
            let _ = writeln!(
                err,
                "{} is incomplete and could not be removed: {r}",
                partial.display()
            );
        }
        return false;
    }
    finalize(
        noun,
        file,
        &partial,
        out_path,
        ops,
        0,
        bytes.len() as u32,
        err,
    )
}

// --- validate and import-csv ---

/// JS `editor.csv.err.<code>` (and `row_skipped`) with `{placeholders}` filled from the problem's params.
pub fn import_problem_message(p: &ImportProblem) -> String {
    let mut s = dm32_codeplug::csv::problem_text(&p.code, &p.params);
    if p.skipped == Some(true) {
        s.push_str(" The row was skipped.");
    }
    s
}

fn problem_json(p: &Problem) -> serde_json::Value {
    let mut v = serde_json::to_value(p).expect("serialize problem");
    v["message"] = p.message().into();
    v
}

fn problem_line(p: &Problem) -> String {
    let level = if p.level == Level::Error {
        "error"
    } else {
        "warning"
    };
    let item = p.item.map(|n| format!(" #{n}")).unwrap_or_default();
    let field = p
        .field
        .as_deref()
        .map(|f| format!(" {f}"))
        .unwrap_or_default();
    format!(
        "{level}: {}{item}{field}: {}: {}",
        table_label(p.table),
        p.code,
        p.message()
    )
}

fn count(ps: &[Problem], l: Level) -> usize {
    ps.iter().filter(|p| p.level == l).count()
}

/// `codeplug validate`: the **live, unredacted** model is validated (a redacted one raises `key_bad` by
/// construction); only codes, locations and messages are printed, none of which carries key bytes.
///
/// As the web app's editor: a file is validated with no radio connected ([`ValidateOpts::dm32_default`]); a port is
/// a connected radio, so its VERSION features come first and say which channel modes it runs
/// ([`ValidateOpts::connected`], `mode_not_in_radio`).
pub fn run_validate_with(
    src: Source,
    json: bool,
    family: Option<Family>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let (image, probe) = match load_raw_probed(src, true, err) {
        Ok(i) => i,
        Err(c) => return c,
    };
    let family = match choose_family(&image, probe.as_ref(), family, Neutral::Fork, err) {
        Ok(f) => f,
        Err(c) => return c,
    };
    let cp = decode(&image, family);
    let opts = match &probe {
        Some(p) => ValidateOpts::connected(&p.features),
        None => ValidateOpts::dm32_default(),
    };
    let ps = validate(&cp, &opts);
    let (errors, warnings) = (count(&ps, Level::Error), count(&ps, Level::Warning));
    if json {
        let v = serde_json::json!({
            "errors": errors,
            "warnings": warnings,
            "problems": ps.iter().map(problem_json).collect::<Vec<_>>(),
        });
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&v).expect("serialize")
        );
    } else {
        for p in &ps {
            let _ = writeln!(out, "{}", problem_line(p));
        }
        let _ = writeln!(out, "{errors} errors, {warnings} warnings");
    }
    if errors > 0 { EXIT_FAIL } else { 0 }
}

/// Reports a refusal of [`encode_checked`] and returns the exit code: 3 for error-level problems, 4
/// ([`EXIT_ENCODE_REFUSED`]) when the encoder itself refused.
pub fn refusal_exit(
    r: &EncodeRefused,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    match r {
        EncodeRefused::Problems(ps) => {
            let n = count(ps, Level::Error);
            if json {
                let v = serde_json::json!({
                    "status": "refused",
                    "reason": "problems",
                    "problems": ps.iter().map(problem_json).collect::<Vec<_>>(),
                });
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&v).expect("serialize")
                );
            } else {
                for p in ps {
                    let _ = writeln!(out, "{}", problem_line(p));
                }
            }
            let _ = writeln!(
                err,
                "refusing to write: {n} errors to fix first; nothing was written"
            );
            EXIT_FAIL
        }
        EncodeRefused::Integrity(ps) => {
            if json {
                let v = serde_json::json!({
                    "status": "refused",
                    "reason": "integrity",
                    "problems": ps.iter().map(|p| serde_json::json!({
                        "table": p.table, "number": p.number, "field": p.field, "detail": p.detail,
                    })).collect::<Vec<_>>(),
                });
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&v).expect("serialize")
                );
            } else {
                for p in ps {
                    let _ = writeln!(out, "integrity: {p}");
                }
            }
            let _ = writeln!(
                err,
                "refusing to write: {} integrity problems (a record refers to one that is not there, or two share a \
                 number, or a key slot is wrong: edit through renumber/remove/set, not the fields); nothing was written",
                ps.len()
            );
            EXIT_ENCODE_REFUSED
        }
        EncodeRefused::Encode(e) => {
            if json {
                let v = serde_json::json!({
                    "status": "refused",
                    "reason": "encode",
                    "message": e.to_string(),
                });
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&v).expect("serialize")
                );
            }
            let _ = writeln!(
                err,
                "refusing to write: the encoder refused the codeplug: {e}; nothing was written"
            );
            EXIT_ENCODE_REFUSED
        }
    }
}

/// The CSV files named by `--csv`: a directory contributes its `*.csv` (sorted, not recursive), anything else is
/// taken as a file. Names are basenames, as the web app's file picker gives them.
fn collect_csv(paths: &[PathBuf]) -> Result<Vec<(String, String)>, String> {
    let mut files: Vec<PathBuf> = Vec::new();
    for p in paths {
        if p.is_dir() {
            let mut found: Vec<PathBuf> = std::fs::read_dir(p)
                .map_err(|e| format!("cannot read {}: {e}", p.display()))?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|q| {
                    // a dotfile is never an import: macOS leaves AppleDouble `._name.csv` forks (binary) beside copies
                    let hidden = q
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('.'));
                    !hidden
                        && q.is_file()
                        && q.extension().is_some_and(|x| x.eq_ignore_ascii_case("csv"))
                })
                .collect();
            found.sort();
            files.extend(found);
        } else {
            files.push(p.clone());
        }
    }
    if files.is_empty() {
        return Err("no .csv files found".to_string());
    }
    files
        .into_iter()
        .map(|f| {
            let bytes =
                std::fs::read(&f).map_err(|e| format!("cannot read {}: {e}", f.display()))?;
            let text = String::from_utf8(bytes).map_err(|_| {
                format!(
                    "{} is not UTF-8 text (an Excel export? save it as CSV UTF-8)",
                    f.display()
                )
            })?;
            let name = f
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok((name, text))
        })
        .collect()
}

/// `codeplug import-csv`: imports the CSVs into the base image's **live** model, validates that same model, and
/// only if it has no error-level problem writes the full image (keys included) through the safe writer. Display
/// output carries no key bytes.
#[allow(clippy::too_many_arguments)]
pub fn run_import_csv_with(
    base: &Path,
    csv: &[PathBuf],
    out_path: &Path,
    json: bool,
    strict: bool,
    family: Option<Family>,
    ops: &CommitOps,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let partial = partial_path(out_path);
    for p in [out_path, partial.as_path()] {
        if p.symlink_metadata().is_ok() {
            let _ = writeln!(err, "{}", exists_message(p, false));
            return EXIT_FAIL;
        }
    }
    // Only a full codeplug image (what `codeplug read` writes) is a base: a dump or an EEPROM file would come out
    // as a full-size image with 0xFF where it holds nothing, which the write path must never be handed.
    match std::fs::metadata(base).map(|m| m.len() as usize) {
        Ok(n) if n >= TFTP_SIZE && n != FLASH_16MIB => {}
        Ok(n) => {
            let kind = match n {
                FLASH_16MIB => "16 MiB flash dump".to_string(),
                EEPROM_64KIB => "64 KiB EEPROM dump".to_string(),
                n => format!("{n}-byte file, not a codeplug image"),
            };
            let _ = writeln!(
                err,
                "import-csv needs a full codeplug image (from `codeplug read`); {} is a {kind}; nothing was \
                 written",
                base.display()
            );
            return EXIT_FAIL;
        }
        Err(e) => {
            let _ = writeln!(err, "cannot read {}: {e}", base.display());
            return EXIT_FAIL;
        }
    }
    let files = match collect_csv(csv) {
        Ok(f) => f,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return EXIT_FAIL;
        }
    };
    let image = match load_raw(Source::File(base.to_path_buf()), err) {
        Ok(i) => i,
        Err(c) => return c,
    };
    let family = match choose_family(&image, None, family, Neutral::Refuse, err) {
        Ok(f) => f,
        Err(c) => return c,
    };
    let mut cp = decode(&image, family);
    let all = import_all(&mut cp, &files);
    if all.results.is_empty() {
        let names = all.skipped.join(", ");
        if json {
            let v = serde_json::json!({"status": "refused", "reason": "not_a_table", "skipped": all.skipped});
            let _ = writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&v).expect("serialize")
            );
        } else {
            let _ = writeln!(out, "files that match no table, ignored: {names}");
        }
        let _ = writeln!(
            err,
            "not_a_table: no file matches a codeplug table (the first row must name the columns, as in a file \
             export-csv writes); nothing was written"
        );
        return EXIT_FAIL;
    }
    let n_problems: usize = all.results.iter().map(|r| r.result.problems.len()).sum();
    let n_skipped: usize = all
        .results
        .iter()
        .map(|r| {
            let mut rows: Vec<usize> = r
                .result
                .problems
                .iter()
                .filter(|p| p.skipped == Some(true))
                .map(|p| p.row)
                .collect();
            rows.sort_unstable();
            rows.dedup();
            rows.len()
        })
        .sum();

    let mut report = serde_json::json!({"files": [], "skipped": all.skipped});
    for r in &all.results {
        let x = &r.result;
        let probs: Vec<serde_json::Value> = x
            .problems
            .iter()
            .map(|p| {
                serde_json::json!({
                    "row": p.row, "column": p.column, "code": p.code,
                    "message": import_problem_message(p), "skipped": p.skipped,
                })
            })
            .collect();
        report["files"]
            .as_array_mut()
            .expect("array")
            .push(serde_json::json!({
                "name": r.name, "table": x.table.js_name(),
                "added": x.added, "updated": x.updated, "removed": x.removed,
                "unknown_columns": x.unknown, "problems": probs,
            }));
        if !json {
            let _ = writeln!(
                out,
                "{}: {}: {} added, {} updated, {} removed",
                r.name,
                x.table.js_name(),
                x.added,
                x.updated,
                x.removed
            );
            for p in &x.problems {
                let _ = writeln!(
                    out,
                    "  row {}, column \"{}\": {}: {}",
                    p.row,
                    p.column,
                    p.code,
                    import_problem_message(p)
                );
            }
            if !x.unknown.is_empty() {
                let _ = writeln!(out, "  columns not used, ignored: {}", x.unknown.join(", "));
            }
        }
    }
    if !json && !all.skipped.is_empty() {
        let _ = writeln!(
            out,
            "files that match no table, ignored: {}",
            all.skipped.join(", ")
        );
    }

    let n_unknown: usize = all.results.iter().map(|r| r.result.unknown.len()).sum();
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let _ = writeln!(
        err,
        "{} ({}), {} \u{2014} see above",
        plural(n_problems, "import problem", "import problems"),
        plural(n_skipped, "row skipped", "rows skipped"),
        plural(n_unknown, "unknown column", "unknown columns"),
    );
    // A channel of a mode the editor does not know has no word in the CSV: its row made it plain, as in the web app
    // (which says nothing). One line, by number only (a channel's name is the user's, and stays out of the notes).
    let dropped: Vec<String> = all
        .results
        .iter()
        .flat_map(|r| &r.result.unknown_mode_plain)
        .map(u16::to_string)
        .collect();
    if !dropped.is_empty() {
        let _ = writeln!(
            err,
            "note: {} of a mode the editor does not know became plain (the mode tag is dropped): {}",
            plural(dropped.len(), "channel", "channels"),
            dropped.join(", ")
        );
    }
    if strict && (n_problems > 0 || n_unknown > 0) {
        if json {
            report["status"] = "refused".into();
            report["reason"] = "strict_import_problems".into();
            let _ = writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&report).expect("serialize")
            );
        }
        let _ = writeln!(
            err,
            "refusing to write (--strict): {} and {}; nothing was written",
            plural(n_problems, "import problem", "import problems"),
            plural(n_unknown, "unknown column", "unknown columns"),
        );
        return EXIT_FAIL;
    }

    // The same live model: a redacted copy would raise key_bad by construction.
    let opts = ValidateOpts::dm32_default();
    let warnings: Vec<Problem> = validate(&cp, &opts)
        .into_iter()
        .filter(|p| p.level == Level::Warning)
        .collect();
    let encoded = encode_checked(&mut cp, &opts);
    let new_image = match &encoded {
        Ok(i) => i,
        Err(r) => {
            if json {
                // the refusal's JSON replaces the report's tail; keep the import part in the same object
                let mut buf = Vec::new();
                let c = refusal_exit(r, true, &mut buf, err);
                let mut v: serde_json::Value =
                    serde_json::from_slice(&buf).unwrap_or_else(|_| serde_json::json!({}));
                v["status"] = "refused".into();
                v["files"] = report["files"].take();
                v["skipped"] = report["skipped"].take();
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&v).expect("serialize")
                );
                return c;
            }
            return refusal_exit(r, false, out, err);
        }
    };
    if !json {
        for p in &warnings {
            let _ = writeln!(out, "{}", problem_line(p));
        }
        let _ = writeln!(out, "validation: 0 errors, {} warnings", warnings.len());
    }
    let bytes = new_image.bytes();
    if !write_new("import-csv", out_path, bytes, ops, err) {
        return EXIT_FAIL;
    }
    let sha = hex(&Sha256::digest(bytes));
    if json {
        report["status"] = "written".into();
        report["warnings"] = warnings.iter().map(problem_json).collect::<Vec<_>>().into();
        report["out"] = out_path.display().to_string().into();
        report["bytes"] = bytes.len().into();
        report["sha256"] = sha.into();
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&report).expect("serialize")
        );
    } else {
        let _ = writeln!(
            out,
            "wrote {} ({} bytes) sha256 {sha}",
            out_path.display(),
            bytes.len()
        );
    }
    0
}

// --- migrate-check ---

/// A safety class's heading.
fn class_heading(c: HitClass) -> &'static str {
    match c {
        HitClass::A => "class (a), transmits in the clear where the other family encrypts",
        HitClass::B => {
            "class (b), changes RF behaviour (power, squelch, mode, ID, transmit allowed, frequency)"
        }
        HitClass::C => "class (c), cosmetic or parsing",
    }
}

/// The migration check's report: the heading (`made for` `source`, `to` the radio's family), `note` if any, each class
/// that has hits under its heading (`  ID item: message`), then the counts. `codeplug migrate-check` prints it, and so
/// does `codeplug write` before a write across the families. With `neutral` (a file that shows neither family's signs,
/// rulings R18/R19) the heading says the family is unknown and `source` only assumed, and class (a) alone is listed.
pub(crate) fn print_migration(
    source: Family,
    to: Family,
    note: Option<&str>,
    hits: &[Hit],
    neutral: bool,
    out: &mut dyn Write,
) {
    if neutral {
        let _ = writeln!(
            out,
            "migration check: family unknown, checked as if made for {}, read by {}",
            family_title(source),
            family_title(to)
        );
    } else {
        let _ = writeln!(
            out,
            "migration check: a codeplug made for {}, read by {}",
            family_title(source),
            family_title(to)
        );
    }
    if let Some(note) = note {
        let _ = writeln!(out, "{note}");
    }
    let n = |c: HitClass| hits.iter().filter(|h| h.class == c).count();
    for c in [HitClass::A, HitClass::B, HitClass::C] {
        if n(c) == 0 || (neutral && c != HitClass::A) {
            continue;
        }
        let _ = writeln!(out, "{}: {}", class_heading(c), n(c));
        for h in hits.iter().filter(|h| h.class == c) {
            let _ = writeln!(out, "  {} {}: {}", h.id, h.item, h.message);
        }
    }
    if neutral {
        let _ = writeln!(
            out,
            "{} class (a); class (b) and (c) not listed",
            n(HitClass::A)
        );
        return;
    }
    let _ = writeln!(
        out,
        "{} class (a), {} class (b), {} class (c)",
        n(HitClass::A),
        n(HitClass::B),
        n(HitClass::C)
    );
}

/// `codeplug migrate-check`: the file is read with `family` (or the family its markers show; none or both without
/// `--family` is refused, [`EXIT_NEEDS_FAMILY`]) and every hit of moving it to a radio of family `to` is printed by
/// class, each with its record. Exit 0 with no class (a) hit, 4 ([`EXIT_CLASS_A`]) with one, 3 when the file cannot
/// be read. Only record numbers, names
/// and key IDs are printed, never key bytes.
pub fn run_migrate_check_with(
    file: &Path,
    to: Family,
    family: Option<Family>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let image = match load_raw(Source::File(file.to_path_buf()), err) {
        Ok(i) => i,
        Err(c) => return c,
    };
    let from = match choose_family(&image, None, family, Neutral::Refuse, err) {
        Ok(f) => f,
        Err(c) => return c,
    };
    let cp = decode(&image, from);
    // a mixed image read as its target family still holds the other family's records: they are checked
    let Some(source) = migration_source(&cp, to) else {
        let _ = writeln!(
            out,
            "the codeplug is read as {}'s, the family of the radio it would go to: nothing reads differently",
            family_title(from)
        );
        return 0;
    };
    let hits = migration_check(&cp, to);
    let note = (source != from).then(|| {
        format!(
            "the file holds signs of both firmware families: read as {}'s, its records made for {} are checked",
            family_title(from),
            family_title(source)
        )
    });
    print_migration(source, to, note.as_deref(), &hits, false, out);
    let n = |c: HitClass| hits.iter().filter(|h| h.class == c).count();
    if n(HitClass::A) > 0 {
        let _ = writeln!(
            err,
            "{} class (a) hits: on a radio running {} these channels may transmit in the clear",
            n(HitClass::A),
            family_title(to)
        );
        return EXIT_CLASS_A;
    }
    0
}

fn real_source(s: SourceArgs) -> Source {
    match (s.file, s.port) {
        (Some(f), _) => Source::File(f),
        (None, Some(port)) => Source::Port {
            open: Box::new(|p| {
                Ok(Box::new(dm32_proto::serial::open_readonly(p)?) as Box<dyn Transport>)
            }),
            port,
            timing: CpsTiming::default(),
        },
        (None, None) => unreachable!("clap requires --port or --file"),
    }
}

pub fn run(cmd: CodeplugCmd, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    match cmd {
        CodeplugCmd::Read(a) => run_read_with(
            |p| Ok(Box::new(dm32_proto::serial::open_readonly(p)?) as Box<dyn Transport>),
            &a.port,
            &a.out,
            CpsTiming::default(),
            a.cps,
            &CommitOps::real(),
            out,
            err,
        ),
        CodeplugCmd::Show(a) => run_show_with(
            real_source(a.source),
            a.what,
            a.json,
            a.family.map(Family::from),
            out,
            err,
        ),
        CodeplugCmd::ExportCsv(a) => run_export_csv_with(
            real_source(a.source),
            &a.out,
            a.family.map(Family::from),
            out,
            err,
        ),
        CodeplugCmd::Validate(a) => run_validate_with(
            real_source(a.source),
            a.json,
            a.family.map(Family::from),
            out,
            err,
        ),
        CodeplugCmd::ImportCsv(a) => run_import_csv_with(
            &a.file,
            &a.csv,
            &a.out,
            a.json,
            a.strict,
            a.family.map(Family::from),
            &CommitOps::real(),
            out,
            err,
        ),
        CodeplugCmd::MigrateCheck(a) => {
            run_migrate_check_with(&a.file, a.to.into(), a.family.map(Family::from), out, err)
        }
        CodeplugCmd::Write(a) => run_write(a, out, err),
    }
}

/// The [`crate::gates::WriteRequest`] of a `codeplug write`'s flags, with `--yes`, the scripted-write permission and
/// whether class (a) hits may be accepted by typing `clear N` (the TUI) given by the caller, and its port.
fn write_request(
    a: WriteArgs,
    yes: bool,
    allow_scripted: bool,
    clear_by_typing: bool,
) -> (String, crate::gates::WriteRequest) {
    let req = crate::gates::WriteRequest {
        what: match (a.touch, a.file) {
            (Some(s), _) => crate::gates::WriteWhat::Touch(s),
            (None, Some(f)) => crate::gates::WriteWhat::File(f),
            (None, None) => unreachable!("clap requires --file or --touch"),
        },
        keep_identity: a.keep_identity,
        backup: a.backup,
        dry_run: a.dry_run,
        yes,
        allow_scripted,
        expect_plan: a.expect_plan,
        replace_keys: a.replace_keys,
        cps: a.cps,
        family: a.family.map(Family::from),
        accept_clear_transmit: a.accept_clear_transmit,
        clear_by_typing,
        accept_unknown_build: a.accept_unknown_build,
    };
    (a.port, req)
}

/// `codeplug write` on a real serial port. The typed answer comes from the terminal only: piped input is no answer.
fn run_write(a: WriteArgs, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    use std::io::IsTerminal;
    let yes = a.yes;
    let allow_scripted = std::env::var(crate::gates::ALLOW_SCRIPTED_WRITE).is_ok_and(|v| v == "1");
    let (port, req) = write_request(a, yes, allow_scripted, false);
    let interactive = std::io::stdin().is_terminal() && !req.yes && !req.dry_run;
    if interactive && !std::io::stdout().is_terminal() {
        let _ = writeln!(
            err,
            "the plan is printed on stdout, which is not a terminal: a confirmation would be blind. Run with stdout \
             on the terminal, or use --dry-run. Nothing was sent"
        );
        return crate::gates::EXIT_USAGE;
    }
    let stdin = std::io::stdin();
    let mut none = std::io::empty();
    let mut tty;
    let confirm: &mut dyn std::io::BufRead = if stdin.is_terminal() {
        tty = stdin.lock();
        &mut tty
    } else {
        &mut none
    };
    let mut env = crate::gates::WriteEnv {
        known_good: crate::known_good_fetch::ensure_fresh_real(err),
        ..crate::gates::WriteEnv::default()
    };
    crate::gates::run_write_with(
        dm32_proto::serial::open_readonly,
        &port,
        &req,
        &mut env,
        confirm,
        out,
        err,
    )
}

pub use crate::gates::WriteOutcome;

/// What a `codeplug` command run by [`run_with`] reads its typed answer from and writes to. The TUI fills it from its
/// own input line and log pane.
pub struct CodeplugIo<'a> {
    /// The typed answer (`write N`). End of input is no answer: a dry run, nothing sent.
    pub confirm: &'a mut dyn BufRead,
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
}

/// A `codeplug` command's exit code and, for `write`, what it came to (exit 0 alone does not tell a write from a dry
/// run or from a radio that already held the codeplug).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeplugDone {
    pub code: i32,
    /// `Some` for `write` only.
    pub outcome: Option<WriteOutcome>,
}

impl CodeplugDone {
    fn code(code: i32) -> Self {
        Self {
            code,
            outcome: None,
        }
    }
}

/// The command line of a `read` or `write` the TUI runs (for its log), as the CLI takes it; `None` for the other
/// subcommands.
pub fn command_line(cmd: &CodeplugCmd) -> Option<String> {
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let mut w: Vec<String> = vec!["rf-tui".into(), "codeplug".into()];
    match cmd {
        CodeplugCmd::Read(a) => {
            w.extend(["read".into(), "--port".into(), a.port.clone()]);
            w.extend(["--out".into(), path(&a.out)]);
            if a.cps {
                w.push("--cps".into());
            }
        }
        CodeplugCmd::Write(a) => {
            w.extend(["write".into(), "--port".into(), a.port.clone()]);
            if let Some(f) = &a.file {
                w.extend(["--file".into(), path(f)]);
            }
            for (on, flag) in [
                (a.keep_identity, "--keep-identity"),
                (a.dry_run, "--dry-run"),
                (a.yes, "--yes"),
                (a.replace_keys, "--replace-keys"),
                (a.cps, "--cps"),
                (a.accept_clear_transmit, "--accept-clear-transmit"),
                (a.accept_unknown_build, "--accept-unknown-build"),
            ] {
                if on {
                    w.push(flag.into());
                }
            }
            if let Some(b) = &a.backup {
                w.extend(["--backup".into(), path(b)]);
            }
            if let Some(h) = &a.expect_plan {
                w.extend(["--expect-plan".into(), h.clone()]);
            }
            if let Some(t) = a.touch {
                w.extend(["--touch".into(), format!("0x{t:X}")]);
            }
            if let Some(f) = a.family {
                w.extend(["--family".into(), Family::from(f).name().into()]);
            }
        }
        _ => return None,
    }
    Some(
        w.iter()
            .map(|s| crate::flash_cmd::shell_word(s))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// What [`run_with`] says of a subcommand it does not run.
pub const NOT_AVAILABLE_HERE: &str =
    "is not available here: only `codeplug read` and `codeplug write` run from the TUI";

/// The subcommand's name, for [`NOT_AVAILABLE_HERE`].
fn subcommand_name(cmd: &CodeplugCmd) -> &'static str {
    match cmd {
        CodeplugCmd::Read(_) => "read",
        CodeplugCmd::Show(_) => "show",
        CodeplugCmd::ExportCsv(_) => "export-csv",
        CodeplugCmd::Validate(_) => "validate",
        CodeplugCmd::ImportCsv(_) => "import-csv",
        CodeplugCmd::MigrateCheck(_) => "migrate-check",
        CodeplugCmd::Write(_) => "write",
    }
}

/// `read` and `write` only: anything else is a usage error, exit 2, the reason written. For `write`, `--yes` is refused
/// too: the TUI's typed answer comes from its input line, never skipped.
fn tui_only(cmd: &CodeplugCmd, err: &mut dyn Write) -> Result<(), i32> {
    match cmd {
        CodeplugCmd::Read(_) => Ok(()),
        CodeplugCmd::Write(a) if a.yes => {
            let _ = writeln!(
                err,
                "codeplug write --yes {NOT_AVAILABLE_HERE}: the typed answer is read from the input line. Nothing \
                 was sent"
            );
            Err(crate::gates::EXIT_USAGE)
        }
        CodeplugCmd::Write(_) => Ok(()),
        other => {
            let _ = writeln!(
                err,
                "codeplug {} {NOT_AVAILABLE_HERE}",
                subcommand_name(other)
            );
            Err(crate::gates::EXIT_USAGE)
        }
    }
}

/// `codeplug read` or `codeplug write` with the caller's reader and writers, and none of [`run`]'s terminal checks:
/// what the TUI runs. The same steps otherwise, on the real port `--port` names; `write`'s typed answer is read from
/// `io.confirm` (end of input: no answer, a dry run), never with `--yes` and never as a scripted write, and its
/// [`WriteOutcome`] is returned beside the exit code. Any other subcommand (and `write --yes`) is a usage error, exit 2.
pub fn run_with(cmd: CodeplugCmd, io: CodeplugIo<'_>) -> CodeplugDone {
    run_with_in(cmd, io, None, crate::compat::embedded_list())
}

/// [`run_with`] with the data dir given (`None`: the default one, as the CLI's write uses): for the
/// TUI's worker tests, which must not change `HOME` in a test binary other tests share.
pub(crate) fn run_with_in(
    cmd: CodeplugCmd,
    io: CodeplugIo<'_>,
    dir: Option<PathBuf>,
    list: crate::compat::List,
) -> CodeplugDone {
    if let Err(code) = tui_only(&cmd, io.err) {
        return CodeplugDone::code(code);
    }
    match cmd {
        CodeplugCmd::Read(a) => CodeplugDone::code(run_read_with(
            |p| Ok(Box::new(dm32_proto::serial::open_readonly(p)?) as Box<dyn Transport>),
            &a.port,
            &a.out,
            CpsTiming::default(),
            a.cps,
            &CommitOps::real(),
            io.out,
            io.err,
        )),
        CodeplugCmd::Write(a) => {
            let (port, req) = write_request(a, false, false, true);
            let mut env = crate::gates::WriteEnv {
                known_good: list,
                ..crate::gates::WriteEnv::default()
            };
            if let Some(d) = dir {
                env.data_dir = Some(d);
            }
            let (code, outcome) = crate::gates::run_write_outcome(
                dm32_proto::serial::open_readonly,
                &port,
                &req,
                &mut env,
                io.confirm,
                io.out,
                io.err,
            );
            CodeplugDone {
                code,
                outcome: Some(outcome),
            }
        }
        _ => unreachable!("tui_only passes read and write only"),
    }
}

/// [`run_with`] on a [`SimSession`]'s radio (the TUI's `--sim`): the radio a flash command on the same session drives,
/// so a write here is what a later backup or identify sees. `--port` must be the session's simulator port (as for
/// [`crate::flash_cmd::run_with_session`]); a real port, or other options, is a usage error, exit 2, nothing sent.
/// The write's default backup goes under `<data_dir>/sim/radios/<UID>/backups`, never the real data dir.
pub fn run_with_session(cmd: CodeplugCmd, io: CodeplugIo<'_>, s: &SimSession) -> CodeplugDone {
    run_with_session_in(cmd, io, s, None, crate::compat::embedded_list())
}

/// [`run_with_session`] with the data dir given (`None`: the default one; the session's is `sim` under it).
pub(crate) fn run_with_session_in(
    cmd: CodeplugCmd,
    io: CodeplugIo<'_>,
    s: &SimSession,
    dir: Option<PathBuf>,
    list: crate::compat::List,
) -> CodeplugDone {
    if let Err(code) = tui_only(&cmd, io.err) {
        return CodeplugDone::code(code);
    }
    let port = match &cmd {
        CodeplugCmd::Read(a) => &a.port,
        CodeplugCmd::Write(a) => &a.port,
        _ => unreachable!("tui_only passes read and write only"),
    };
    if let Err(code) = s.check_port_str(port, io.err) {
        return CodeplugDone::code(code);
    }
    match cmd {
        CodeplugCmd::Read(a) => CodeplugDone::code(s.with_port(false, |p| {
            run_read_with(
                move |_| Ok(Box::new(ReadOnlyGuard::new(p)) as Box<dyn Transport + '_>),
                &a.port,
                &a.out,
                CpsTiming::default(),
                a.cps,
                &CommitOps::real(),
                io.out,
                io.err,
            )
        })),
        CodeplugCmd::Write(a) => {
            let Some(base) = dir.or_else(crate::gates::flash::default_data_dir) else {
                let _ = writeln!(
                    io.err,
                    "no data directory (no home directory): the backup has nowhere to live. Nothing was sent"
                );
                return CodeplugDone::code(crate::gates::EXIT_USAGE);
            };
            let (port, req) = write_request(a, false, false, true);
            let mut env = crate::gates::WriteEnv {
                data_dir: Some(base.join(s.dir_name())),
                // a simulated radio: nothing to keep awake for
                keep_awake: Box::new(|_| Box::new(())),
                known_good: list,
                ..crate::gates::WriteEnv::default()
            };
            let (code, outcome) = s.with_port(false, |p| {
                crate::gates::run_write_outcome(
                    move |_| Ok(ReadOnlyGuard::new(p)),
                    &port,
                    &req,
                    &mut env,
                    io.confirm,
                    io.out,
                    io.err,
                )
            });
            CodeplugDone {
                code,
                outcome: Some(outcome),
            }
        }
        _ => unreachable!("tui_only passes read and write only"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `show` and `export-csv` only ever see the redacted model (the serde and `Debug` output hide keys on their own, so
    /// this is the one place that notices `load` handing out the model as decoded).
    #[test]
    fn load_hands_out_the_redacted_model() {
        const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");
        let dir = std::env::temp_dir().join(format!("dm32-load-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("modes.bin");
        std::fs::write(&p, MODES).unwrap();
        let mut err = Vec::new();
        let cp =
            load(Source::File(p), None, &mut err).unwrap_or_else(|c| panic!("load failed ({c})"));
        assert!(!cp.keyring().keys().is_empty());
        assert!(cp.keyring().keys().iter().all(|k| !k.is_valid()));
        assert!(cp.systems().iter().all(|s| !s.has_secret()));
        assert!(
            cp.channels()
                .iter()
                .filter_map(|e| e.channel.privacy)
                .filter(|p| p.kind == dm32_codeplug::records::PrivacyKind::Basic)
                .all(|p| p.key == 0)
        );
        assert!(
            cp.base()
                == &dm32_codeplug::keyring::without_secrets(
                    &Image::from_bytes(MODES),
                    Family::Fork
                )
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
