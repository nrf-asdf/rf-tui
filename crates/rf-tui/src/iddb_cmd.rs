//! `rf-tui iddb`: the DMR ID database (stage 5b). `build` makes a format C database from RadioID's `user.csv`
//! offline; `show` says what a file or the radio holds; `lookup` asks the radio for IDs; `write` puts a database file
//! on the radio through stage 4's gates ([`crate::gates::iddb`]).
//!
//! # The database file
//!
//! A database file (`.iddb`, what `build` writes and `write --file` takes) is the database space as the radio's reader
//! addresses it, and nothing else: database offset 0 (page 0, the header) to the end, in whole 4096-byte pages, no
//! header of the file's own. Database offset `o` goes to image address `AREA1 + o` below 0x40000 (area 1, physical
//! 0x750000) and `AREA2 + o - 0x40000` from there (area 2, physical 0x7D8000; iddb-compact.md 2). The backup `write`
//! saves before it sends anything has the same layout (area 1 whole, then area 2 up to the end of the database being
//! written), so `write --file BACKUP` puts the radio back as it was. Mode 0600, never overwritten: it names people.
//!
//! RadioID's list names real people: no command prints a user's text unless asked (`show --samples`, `lookup`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};
use dm32_codeplug::iddb::{
    self, AREA1, AREA1_SIZE, AREA2, DM32_OPENFW_END, Database, IddbError, PAGE, decode_in,
    records_from_radioid_csv_in, room,
};
use dm32_proto::guard::{IDDB_AREA2_PHYS_START, IDDB_OPENFW_END_MAX, ReadOnlyGuard};
use dm32_proto::iddb::{LookupError, codeplug_info, iddb_lookup};
use dm32_proto::identify::{Firmware, Link, Timing, identify};
use dm32_proto::serial::{OpenError, SerialTransport};
use dm32_proto::session::DebugLink;
use dm32_proto::transport::Transport;

use crate::safe_write::{CommitOps, create_partial, exists_message, finalize, partial_path};

/// Refused, or failed, before anything was written (to a file or the radio).
pub const EXIT_FAILED: i32 = 3;

/// The most pages the radio has room for: area 1 and area 2 up to the DM-32UV's `openfw_end` (0x768000 bytes).
pub fn max_pages() -> usize {
    room(DM32_OPENFW_END) / PAGE
}

/// Image address of database page `p` (iddb-compact.md 2).
pub fn page_addr(p: usize) -> u32 {
    let off = (p * PAGE) as u32;
    if off < AREA1_SIZE {
        AREA1 + off
    } else {
        AREA2 + (off - AREA1_SIZE)
    }
}

/// The pages of a database file: a whole number of pages, at least one, at most [`max_pages`].
pub fn load_db(path: &Path) -> Result<Vec<[u8; PAGE]>, String> {
    let b = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if b.is_empty() || !b.len().is_multiple_of(PAGE) || b.len() / PAGE > max_pages() {
        return Err(format!(
            "{} is {} bytes, not a database file (whole 4096-byte pages, 1 to {}; from `iddb build` or a backup)",
            path.display(),
            b.len(),
            max_pages()
        ));
    }
    Ok(b.chunks_exact(PAGE)
        .map(|c| c.try_into().expect("a whole page"))
        .collect())
}

/// `read(image address, n)` over a database file's bytes, as [`decode_in`] takes it: short past the file's end.
pub fn file_reader(bytes: &[u8]) -> impl Fn(u32, usize) -> Vec<u8> + '_ {
    move |addr, n| {
        let off = if (AREA1..AREA1 + AREA1_SIZE).contains(&addr) {
            (addr - AREA1) as usize
        } else if addr >= AREA2 {
            (addr - AREA2 + AREA1_SIZE) as usize
        } else {
            return Vec::new();
        };
        bytes
            .get(off..)
            .map_or(Vec::new(), |b| b[..n.min(b.len())].to_vec())
    }
}

/// What a database is, in words: `format C, 318916 records` or `no database`.
pub fn describe(format: u8, records: u32) -> String {
    match format {
        0 => "no database".into(),
        f if f.is_ascii_graphic() => format!("format {}, {records} records", f as char),
        f => format!("format 0x{f:02X}, {records} records"),
    }
}

/// [`describe`] of a database file's header, as the radio would read it with `openfw_end_phys`.
pub fn describe_file(bytes: &[u8], openfw_end_phys: u32) -> (Option<char>, u32, String) {
    match decode_in(file_reader(bytes), openfw_end_phys) {
        Ok(d) => {
            let f = d.format().map_or(0, |c| c as u8);
            (d.format(), d.count(), describe(f, d.count()))
        }
        Err(_) => (None, 0, describe(0, 0)),
    }
}

/// How many users (the lowest IDs) of the database in `bytes` would fit a radio with `openfw_end_phys`: the records
/// are read back and encoded again (iddb-compact.md 4.1 rule 5), so a file `build` made gives `build`'s count. `None`
/// when the file's records can't be read back (not format C).
pub fn fit_of(bytes: &[u8], openfw_end_phys: u32) -> Option<usize> {
    let recs = decode_in(file_reader(bytes), DM32_OPENFW_END)
        .ok()?
        .records()
        .ok()?;
    match iddb::place(&iddb::encode_c(&recs).ok()?, openfw_end_phys) {
        Ok(_) => Some(recs.len()),
        Err(IddbError::TooBig { fit, .. }) => Some(fit),
        Err(_) => None,
    }
}

/// An `openfw_end` this build takes: a page boundary above area 2's start, at most 0xF00000 (the guard's rule,
/// `IddbArea`): anything else is not a radio whose map we know. `Err`: the words.
pub fn check_openfw_end(end: u32) -> Result<(), String> {
    if !end.is_multiple_of(PAGE as u32) || end <= IDDB_AREA2_PHYS_START || end > IDDB_OPENFW_END_MAX
    {
        return Err(format!(
            "the radio's openfw_end is 0x{end:06X}: not a page boundary above the database's area 2 \
             (0x{IDDB_AREA2_PHYS_START:06X}) and at most 0x{IDDB_OPENFW_END_MAX:06X}, so its flash map is not one \
             this build knows"
        ));
    }
    Ok(())
}

// --- the link ---

/// Timings for the read-only commands.
pub struct LinkEnv {
    pub identify: Timing,
    pub link_timeout: Duration,
}

impl Default for LinkEnv {
    fn default() -> Self {
        Self {
            identify: Timing::default(),
            link_timeout: Duration::from_millis(1500),
        }
    }
}

/// The port, identified as open firmware answering over the debug link (the IDDB and CODEPLUG commands are its).
fn open_link<T: Transport>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    port: &str,
    env: &LinkEnv,
    err: &mut dyn Write,
) -> Result<ReadOnlyGuard<T>, i32> {
    let mut t = open(port).map_err(|e| {
        let _ = writeln!(err, "{e}");
        EXIT_FAILED
    })?;
    match identify(&mut t, &env.identify) {
        Ok(Firmware::OpenFw {
            via: Link::DebugLink,
            version,
            ..
        }) => {
            if version.programming_locked {
                let _ = writeln!(
                    err,
                    "programming is locked: the radio answers no database commands until it is unlocked"
                );
                return Err(EXIT_FAILED);
            }
            Ok(t)
        }
        Ok(_) => {
            let _ = writeln!(
                err,
                "the radio did not answer over the debug link (open firmware only): it has no database commands"
            );
            Err(EXIT_FAILED)
        }
        Err(e) => {
            let _ = writeln!(err, "identify: {e}");
            Err(EXIT_FAILED)
        }
    }
}

// --- build ---

/// `iddb build`'s inputs.
pub struct BuildOpts {
    pub csv: PathBuf,
    /// `--countries`: only the users of these countries (RadioID's COUNTRY, without case).
    pub countries: Option<Vec<String>>,
    pub out: PathBuf,
    /// `--openfw-end`: the fit for a radio with this `openfw_end` (physical), without a radio.
    pub openfw_end: Option<u32>,
}

/// A database built from RadioID's list: its pages (format C) and how many users they hold.
pub struct Built {
    pub pages: Vec<[u8; PAGE]>,
    pub users: usize,
}

/// Where [`build_database`] stopped.
enum BuildError {
    /// The list could not be read (a bad header, a bad row).
    Csv(iddb::CsvError),
    /// The users could not be encoded.
    Encode(iddb::IddbError),
}

fn build_database(
    csv: impl std::io::Read,
    countries: Option<&[String]>,
) -> Result<Database, BuildError> {
    let recs = records_from_radioid_csv_in(csv, countries).map_err(BuildError::Csv)?;
    iddb::encode_c(&recs).map_err(BuildError::Encode)
}

/// The database `iddb build` makes from `csv` (RadioID's `user.csv` text), for the users of `countries` when given
/// (without case), encoded as format C. `Err` is why not, in words.
pub fn build_pages(csv: &[u8], countries: Option<&[String]>) -> Result<Built, String> {
    match build_database(csv, countries) {
        Ok(db) => Ok(Built {
            users: db.count(),
            pages: db.pages,
        }),
        Err(BuildError::Csv(e)) => Err(e.to_string()),
        Err(BuildError::Encode(e)) => Err(e.to_string()),
    }
}

/// `iddb build`: the CSV read, encoded (format C, fresh), checked against the radio's room when `--openfw-end` or a
/// port gives it (a database that doesn't fit is refused, nothing written, with the number of users that would), and
/// saved (never overwrites; 0600). Exit 0, or 3.
pub fn run_build_with<T: Transport>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    port: Option<&str>,
    o: &BuildOpts,
    env: &LinkEnv,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    for p in [o.out.clone(), partial_path(&o.out)] {
        if p.symlink_metadata().is_ok() {
            let _ = writeln!(err, "{}", exists_message(&p, true));
            return EXIT_FAILED;
        }
    }
    let file = match std::fs::File::open(&o.csv) {
        Ok(f) => std::io::BufReader::new(f),
        Err(e) => {
            let _ = writeln!(err, "cannot read {}: {e}", o.csv.display());
            return EXIT_FAILED;
        }
    };
    let db = match build_database(file, o.countries.as_deref()) {
        Ok(db) => db,
        Err(BuildError::Csv(e)) => {
            let _ = writeln!(err, "{}: {e}", o.csv.display());
            return EXIT_FAILED;
        }
        Err(BuildError::Encode(e)) => {
            let _ = writeln!(err, "{e}");
            return EXIT_FAILED;
        }
    };
    let _ = writeln!(
        out,
        "{} users{}; format C: {} pages, {} bytes",
        db.count(),
        o.countries
            .as_ref()
            .map_or(String::new(), |c| format!(" ({})", c.join(", "))),
        db.pages.len(),
        db.size()
    );
    let end = match (o.openfw_end, port) {
        (Some(e), _) => Some(e),
        (None, Some(p)) => {
            let mut t = match open_link(open, p, env, err) {
                Ok(t) => t,
                Err(c) => return c,
            };
            match codeplug_info(&mut DebugLink::new(&mut t, env.link_timeout)) {
                Ok(i) => Some(i.openfw_end_phys()),
                Err(e) => {
                    let _ = writeln!(err, "{e}; the radio's room is unknown");
                    return EXIT_FAILED;
                }
            }
        }
        (None, None) => None,
    };
    if let Some(end) = end {
        if let Err(e) = check_openfw_end(end) {
            let _ = writeln!(err, "{e}");
            return EXIT_FAILED;
        }
        if let Err(c) = fits(&db, end, out, err) {
            return c;
        }
    }
    save(&db, &o.out, out, err)
}

fn fits(db: &Database, end: u32, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), i32> {
    match iddb::place(db, end) {
        Ok(_) => {
            let _ = writeln!(
                out,
                "fits a radio with openfw_end 0x{end:06X}: {} of {} pages",
                db.pages.len(),
                room(end) / PAGE
            );
            Ok(())
        }
        Err(e @ IddbError::TooBig { .. }) => {
            let _ = writeln!(
                err,
                "{e}; nothing written (--countries makes a smaller database)"
            );
            Err(EXIT_FAILED)
        }
        Err(e) => {
            let _ = writeln!(err, "{e}");
            Err(EXIT_FAILED)
        }
    }
}

fn save(db: &Database, path: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let partial = partial_path(path);
    let mut f = match create_partial(&partial) {
        Ok(f) => f,
        Err(e) => {
            let _ = writeln!(err, "cannot create {}: {e}", partial.display());
            return EXIT_FAILED;
        }
    };
    let bytes = db.pages.concat();
    if let Err(e) = f.write_all(&bytes) {
        drop(f);
        let _ = std::fs::remove_file(&partial);
        let _ = writeln!(err, "cannot write {}: {e}", partial.display());
        return EXIT_FAILED;
    }
    if !finalize(
        "database",
        f,
        &partial,
        path,
        &CommitOps::real(),
        0,
        bytes.len() as u32,
        err,
    ) {
        return EXIT_FAILED;
    }
    let _ = writeln!(out, "saved {}", path.display());
    0
}

// --- show, lookup ---

/// Where `show` looks.
pub enum Source {
    Port(String),
    File(PathBuf),
}

/// `iddb show`: the radio's database as its reader sees it (IDDB, ID 0: format and record count), or a file's
/// (format, records, pages, and `samples` records spread over it when asked). Exit 0, or 3.
pub fn run_show_with<T: Transport>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    src: &Source,
    samples: usize,
    env: &LinkEnv,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    match src {
        Source::File(p) => {
            let pages = match load_db(p) {
                Ok(pg) => pg,
                Err(e) => {
                    let _ = writeln!(err, "{e}");
                    return EXIT_FAILED;
                }
            };
            let bytes = pages.concat();
            let (format, _, what) = describe_file(&bytes, DM32_OPENFW_END);
            let _ = writeln!(
                out,
                "{}: {what}, {} pages, {} bytes",
                p.display(),
                pages.len(),
                bytes.len()
            );
            if samples > 0 && format.is_some() {
                let recs = decode_in(file_reader(&bytes), DM32_OPENFW_END)
                    .ok()
                    .and_then(|d| d.records().ok());
                match recs {
                    Some(r) if !r.is_empty() => {
                        let n = samples.min(r.len());
                        for k in 0..n {
                            let i = if n == 1 {
                                0
                            } else {
                                k * (r.len() - 1) / (n - 1)
                            };
                            let _ = writeln!(out, "  {} {}", r[i].id, r[i].text);
                        }
                    }
                    _ => {
                        let _ = writeln!(err, "the file's records can't be read back");
                        return EXIT_FAILED;
                    }
                }
            }
            0
        }
        Source::Port(p) => {
            let mut t = match open_link(open, p, env, err) {
                Ok(t) => t,
                Err(c) => return c,
            };
            let mut link = DebugLink::new(&mut t, env.link_timeout);
            match iddb_lookup(&mut link, 0) {
                Ok(l) => {
                    let _ = writeln!(out, "the radio holds: {}", describe(l.format, l.records));
                }
                Err(e) => {
                    let _ = writeln!(err, "IDDB: {e}");
                    return EXIT_FAILED;
                }
            }
            match codeplug_info(&mut link) {
                Ok(i) => {
                    let end = i.openfw_end_phys();
                    let _ = writeln!(
                        out,
                        "openfw_end 0x{end:06X}: room for {} pages",
                        room(end) / PAGE
                    );
                }
                Err(e) => {
                    let _ = writeln!(out, "room unknown ({e})");
                }
            }
            0
        }
    }
}

/// `iddb lookup`: each ID as the radio shows it, or `not found`; an ID whose own bytes can't be sent safely is said so
/// and skipped. Exit 0, or 3 when the radio can't be asked at all.
pub fn run_lookup_with<T: Transport>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    port: &str,
    ids: &[u32],
    env: &LinkEnv,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut t = match open_link(open, port, env, err) {
        Ok(t) => t,
        Err(c) => return c,
    };
    let mut link = DebugLink::new(&mut t, env.link_timeout);
    let mut said_db = false;
    for &id in ids {
        match iddb_lookup(&mut link, id) {
            Ok(l) => {
                if !said_db {
                    let _ = writeln!(out, "database: {}", describe(l.format, l.records));
                    said_db = true;
                }
                if l.found {
                    let _ = writeln!(out, "{id}: {}", l.text);
                } else {
                    let _ = writeln!(out, "{id}: not found");
                }
            }
            Err(e @ LookupError::StreamHazard { .. }) => {
                let _ = writeln!(out, "{id}: can't be asked over the link ({e})");
            }
            Err(e) => {
                let _ = writeln!(err, "IDDB: {e}");
                return EXIT_FAILED;
            }
        }
    }
    0
}

// --- the command line ---

/// `iddb write --help`.
pub const WRITE_HELP: &str = "\
Before anything is sent: identify (open firmware this build knows, a DM-32 board, programming not locked), the
radio's storage (ours, codeplug at 0x700000), its openfw_end from CODEPLUG INFO (the database's area 2 ends there; a
radio that does not report it, reports one past 0xF00000 or off a page boundary, or puts openfw_flash elsewhere than
0x720000, is refused), the file placed in the radio's room (a database that doesn't fit is refused with the number
of users that would), the chip UID and the radio's database pages read afresh, a plan of the pages that differ, and
a backup of area 1 and area 2 up to the end of the new database (never overwrites; mode 0600; default
~/.local/share/rf-tui/radios/<UID>/backups/, the UID just read). A page that can't be framed safely is
named and the write refused. Then the plan, its hash and the estimated time are shown and you type `write N`, N the
number of page writes. Without that answer (--dry-run, no answer, stdin not a terminal) nothing is sent. After the
answer the chip UID and every planned page are read again.

The write (iddb-compact.md 4.3): page 0 (the header) is erased first and read back (if the erase did not take, the
write stops there, before any other page), then the session is ended (C 5) so the radio reads its erased header
again: from then on the radio has no database and calls it hears show no names (without it, its cached header would
be used against pages being rewritten). Then every other changed page, each read back and compared; then page 0 last, read back; then the session is closed
(C 5), and only then does the radio read the new header: rf-tui asks it (IDDB) for the record count and a few IDs
of the file. Progress (page writes, and every 256 KB of every read, with elapsed and time left) goes to stderr.
Ctrl-C between pages (written or read back) stops the write, and says what the radio then holds; mostly the radio
then has no database (never a wrong one) until `iddb write` runs again, which reads the radio afresh and converges.

A worldwide database takes about 70 minutes. Run it with the radio on a powered USB port (not a bus-powered hub),
charged, and the computer awake: the radio ends its session after 10 s of quiet. A stop costs more than the pages
left: the re-run reads the radio's pages again before writing (about 21 minutes for a worldwide database). On macOS
the write keeps the Mac awake from the confirmation on (caffeinate -dimsu -w <pid>, ended with the write; a warning
if caffeinate can't be started); elsewhere it reminds you to keep the machine awake.

When the radio offers the fast protocol (CPS_FAST in its VERSION features, a sane CODEPLUG INFO) the read, the
re-read and the write go over it unless --cps is given, with the same gates, plan hash, backup and confirmation: the
read is CRC-32 sums, and whole pages only where the radio's page is not the file's; page 0 erased in a session of
its own and committed (the radio reads the erased header: no database from then on), the changed pages in a second,
page 0 in a third, each verified by CRC-32 before its COMMIT. The same file already on the radio is then a few seconds
and nothing written. A record page whose frame would hold hazard bytes is sent with its last byte (past its records,
never read by the radio) set so it can be; any other such page goes over the X path in the same run. A radio without
it falls back to the X path with a note.

--yes skips the typed answer: the simulated radio only, unless RFTUI_ALLOW_SCRIPTED_WRITE=1 is set and --expect-plan
gives the hash a dry run printed.

Exit codes:
  0  written, verified and looked up; or nothing sent (a dry run, no confirmation, the radio already holds it)
  2  usage (--yes on a real port without RFTUI_ALLOW_SCRIPTED_WRITE=1 and --expect-plan); nothing sent
  3  refused or failed before anything was sent (a gate, the file, the fit, an unframable page, the backup, a plan
     hash other than --expect-plan, the radio changed while the prompt waited)
  5  the typed answer was not `write N`; nothing sent
  6  the write failed after sending: see the message for the radio's state
  7  written and verified, but closing the session (C 5) failed: restart the radio
  8  written, verified and closed, but the radio's lookup does not show the database as written";

#[derive(Subcommand)]
pub enum IddbCmd {
    /// Make a format C database file from RadioID's user.csv (offline; with --port or --openfw-end, check the fit).
    Build(BuildArgs),
    /// What a database file, or the radio, holds: format and record count.
    Show(ShowArgs),
    /// Look DMR IDs up on the radio, as it shows them.
    Lookup(LookupArgs),
    /// Write a database file to the radio: stage 4's gates, a backup, a typed confirmation (a dry run without one).
    #[command(after_help = WRITE_HELP)]
    Write(WriteArgs),
}

fn parse_u32(s: &str) -> Result<u32, String> {
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16),
        None => s.parse(),
    }
    .map_err(|e| e.to_string())
}

#[derive(Args)]
pub struct BuildArgs {
    /// RadioID's user.csv (RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY).
    #[arg(long)]
    pub csv: PathBuf,
    /// Only these countries, comma-separated, as RadioID's COUNTRY column has them (any case).
    #[arg(long, value_delimiter = ',')]
    pub countries: Option<Vec<String>>,
    /// The database file to write; it and FILE.partial must not exist.
    #[arg(long)]
    pub out: PathBuf,
    /// Check the fit against this radio (reads its openfw_end; nothing is written to it).
    #[arg(long, conflicts_with = "openfw_end")]
    pub port: Option<String>,
    /// Check the fit for a radio with this openfw_end (physical, e.g. 0xF00000).
    #[arg(long, value_parser = parse_u32)]
    pub openfw_end: Option<u32>,
}

#[derive(Args)]
pub struct ShowArgs {
    #[arg(long, required_unless_present = "file", conflicts_with = "file")]
    pub port: Option<String>,
    #[arg(long)]
    pub file: Option<PathBuf>,
    /// With --file: print this many records spread over the database (they name people).
    #[arg(long, default_value_t = 0)]
    pub samples: usize,
}

#[derive(Args)]
pub struct LookupArgs {
    #[arg(long)]
    pub port: String,
    #[arg(required = true, value_parser = parse_u32)]
    pub ids: Vec<u32>,
}

#[derive(Args)]
pub struct WriteArgs {
    #[arg(long)]
    pub port: String,
    /// The database file (from `iddb build`, or a backup).
    #[arg(long)]
    pub file: PathBuf,
    /// Where to save the radio's database pages before anything is sent; it and PATH.partial must not exist.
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
    /// Write over the stage 4 X path (X 1 / X 2 / X 3) even when the radio offers the fast protocol.
    #[arg(long)]
    pub cps: bool,
}

/// `iddb build` without `--countries`: the settings file's countries (`crate::settings`), said on stderr, with the
/// file's warnings; `None` when it names none.
fn countries_from_settings(err: &mut dyn Write) -> Option<Vec<String>> {
    let s = crate::settings::load(&crate::gates::flash::default_data_dir()?);
    for w in &s.warnings {
        let _ = writeln!(err, "settings: {w}");
    }
    (!s.countries.is_empty()).then(|| {
        let _ = writeln!(
            err,
            "{}",
            crate::settings::note("countries", &s.countries.join(", "))
        );
        s.countries
    })
}

/// `rf-tui iddb ...` on real serial ports.
pub fn run(cmd: IddbCmd, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let open = dm32_proto::serial::open_readonly;
    let env = LinkEnv::default();
    match cmd {
        IddbCmd::Build(a) => run_build_with::<SerialTransport>(
            open,
            a.port.as_deref(),
            &BuildOpts {
                csv: a.csv,
                countries: a.countries.or_else(|| countries_from_settings(err)),
                out: a.out,
                openfw_end: a.openfw_end,
            },
            &env,
            out,
            err,
        ),
        IddbCmd::Show(a) => {
            let src = match (a.port, a.file) {
                (_, Some(f)) => Source::File(f),
                (Some(p), None) => Source::Port(p),
                (None, None) => unreachable!("clap requires --port or --file"),
            };
            run_show_with::<SerialTransport>(open, &src, a.samples, &env, out, err)
        }
        IddbCmd::Lookup(a) => run_lookup_with(open, &a.port, &a.ids, &env, out, err),
        IddbCmd::Write(a) => run_write(a, out, err),
    }
}

/// `iddb write` on a real port: the typed answer from the terminal only, as `codeplug write`.
fn run_write(a: WriteArgs, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    use crate::gates::iddb::{IddbEnv, IddbWriteRequest, run_iddb_write_with};
    use std::io::IsTerminal;
    let req = IddbWriteRequest {
        file: a.file,
        backup: a.backup,
        dry_run: a.dry_run,
        yes: a.yes,
        allow_scripted: std::env::var(crate::gates::ALLOW_SCRIPTED_WRITE).is_ok_and(|v| v == "1"),
        expect_plan: a.expect_plan,
        cps: a.cps,
    };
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
    let mut env = IddbEnv::default();
    env.write.known_good = crate::known_good_fetch::ensure_fresh_real(err);
    run_iddb_write_with(
        dm32_proto::serial::open_readonly,
        &a.port,
        &req,
        &mut env,
        confirm,
        out,
        err,
    )
}
