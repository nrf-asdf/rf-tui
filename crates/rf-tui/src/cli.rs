//! The plain-terminal commands: `ports`, `identify`, `info`, `dump`, `codeplug`, `live`, `test`, `iddb`, `flash`.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Subcommand};
use dm32_proto::cps::CpsTiming;
use dm32_proto::identify::{Firmware, IdentifyError, Link, Timing, identify};
use dm32_proto::ports::{PortInfo, list_ports};
use dm32_proto::serial::{OpenError, open_readonly};
use dm32_proto::session::DebugLink;
use dm32_proto::storage::{Region, Span};
use dm32_proto::transport::Transport;
use serde::Serialize;

use crate::codeplug_cmd::{self, CodeplugCmd};
use crate::compat::{Access, Area, List, access_by_area, access_for_area, describe, radio_family};
use crate::dump::{DumpRange, run_dump_with};
use crate::live_cmd::LiveCmd;
use crate::test_cmd::TestCmd;
use dm32_proto::version::RadioFamily;

#[derive(Subcommand)]
pub enum Command {
    /// List serial ports, likely programming cables first.
    Ports {
        #[arg(long)]
        json: bool,
    },
    /// Identify the radio's firmware and say whether this build may write to it.
    Identify(IdentifyArgs),
    /// Show the chip UID, storage layout and flash ID (open firmware only).
    Info(IdentifyArgs),
    /// Read a range of the radio's flash to a file; never overwrites.
    Dump(DumpArgs),
    /// Codeplug access: read from the radio, show, export CSV, validate, import CSV into a new image (offline), write to the radio.
    #[command(subcommand, after_help = CODEPLUG_EXIT_CODES)]
    Codeplug(CodeplugCmd),
    /// Live control over the debug link, never transmitting: the TX fence blocks every transmission while
    /// rf-tui controls the radio, and stays blocking after.
    #[command(subcommand, after_help = crate::live_cmd::LIVE_EXIT_CODES)]
    Live(LiveCmd),
    /// Named on-air tests (they transmit): each shows you the plan and runs only after you type `transmit` at a
    /// terminal. That guards against accidents, not against a determined caller. The one exception: `test key
    /// --transmit` takes the flag as the confirmation, with no terminal and no prompt, for bench scripts into a dummy
    /// load; it removes the operator-at-a-terminal guard, and the operator stays responsible for what it transmits.
    #[command(subcommand, after_help = crate::test_cmd::TEST_EXIT_CODES)]
    Test(TestCmd),
    /// The DMR ID database: build one from RadioID's user.csv (offline), show, look up, write it to the radio.
    #[command(subcommand)]
    Iddb(crate::iddb_cmd::IddbCmd),
    /// Firmware flasher: check an image (offline), back up, write, restore, recover. A real port is checked
    /// first (the DM-32's cable, a read-only identify); `--port sim` is the simulated radio.
    #[command(subcommand)]
    Flash(crate::flash_cmd::FlashCmd),
    /// The known-good list of upstream builds: download it now (rf-tui otherwise fetches it at most once a day).
    #[command(name = "known-good", subcommand)]
    KnownGood(KnownGoodCmd),
}

#[derive(Subcommand)]
pub enum KnownGoodCmd {
    /// Download the list now and keep it; says which list is in use. Exits 3 when the download fails (the cached or
    /// embedded list stays in use).
    Refresh,
}

const CODEPLUG_EXIT_CODES: &str = "\
Exit codes:
  0  ok (validate: no errors; warnings do not count; migrate-check: no class (a) hit)
  2  usage error (bad flags), or no --family where the firmware family cannot be told: a file that shows signs of
     both families, or a radio of a family this build cannot tell (a file that shows neither is read as the
     fork's, with a note; migrate-check refuses it too)
  3  failure: port or file could not be opened or read (a radio that gives no answer, or show, export-csv or
     validate --port on stock firmware, included), I/O error, refusal to overwrite, or (validate and
     import-csv) the codeplug has error-level problems, or import-csv matched no table, or --strict met an
     import problem, or the base is not a full codeplug image or a CSV is not UTF-8; import-csv then writes nothing
  4  import-csv: the codeplug passed validation but a safety check or the encoder refused it (an integrity
     problem, a redacted model, settings area full, or fields of another type); nothing is written.
     migrate-check: a class (a) hit (a channel that may transmit in the clear on the other family)
write has its own codes, 0 and 2-7: see `rf-tui codeplug write --help`";

#[derive(Args)]
pub struct DumpArgs {
    #[arg(long)]
    pub port: String,
    /// Destination file; it and FILE.partial must not exist.
    #[arg(long)]
    pub out: PathBuf,
    /// eeprom, openfw, all, or ADDR:LEN (area-1 physical addresses).
    #[arg(long, default_value = "eeprom", value_parser = DumpRange::parse)]
    pub range: DumpRange,
}

#[derive(Args)]
pub struct IdentifyArgs {
    #[arg(long)]
    pub port: String,
    #[arg(long)]
    pub json: bool,
}

/// `known-good refresh`: fetch the list now (3 s limit), cache it, say which list is in use. Exit 0, or 3 when the
/// download failed (nothing is lost: the cached or embedded list is still the one in use, and the line says which).
fn run_known_good_refresh(out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    use crate::known_good_fetch::{Https, current_real, refresh, summary};
    let Some(dir) = crate::data_dir::data_dir() else {
        let _ = writeln!(
            err,
            "no data directory (no home directory): nothing to cache the list in"
        );
        return EXIT_OPEN_ERROR;
    };
    match refresh(
        &dir,
        &Https,
        crate::known_good_fetch::TIMEOUT,
        std::time::SystemTime::now(),
    ) {
        Ok(list) => {
            let _ = writeln!(out, "{}", summary(&list));
            0
        }
        Err(why) => {
            let _ = writeln!(
                err,
                "known-good list not refreshed ({why}); using the list of {}",
                current_real().updated.get(..10).unwrap_or("")
            );
            EXIT_OPEN_ERROR
        }
    }
}

pub const EXIT_NO_ANSWER: i32 = 2;
pub const EXIT_OPEN_ERROR: i32 = 3;

pub fn run(cmd: Command) -> i32 {
    let (stdout, stderr) = (std::io::stdout(), std::io::stderr());
    let (mut out, mut err) = (stdout.lock(), stderr.lock());
    match cmd {
        Command::Ports { json } => run_ports(&list_ports(), json, &mut out),
        Command::Identify(a) => {
            let list = crate::known_good_fetch::ensure_fresh_real(&mut err);
            run_identify_with(
                |p| Ok(Box::new(open_readonly(p)?) as Box<dyn Transport>),
                &a.port,
                a.json,
                &Timing::default(),
                &list,
                &mut out,
                &mut err,
            )
        }
        Command::KnownGood(KnownGoodCmd::Refresh) => run_known_good_refresh(&mut out, &mut err),
        Command::Info(a) => run_info_with(
            |p| Ok(Box::new(open_readonly(p)?) as Box<dyn Transport>),
            &a.port,
            a.json,
            &Timing::default(),
            Duration::from_millis(1500),
            &mut out,
            &mut err,
        ),
        Command::Dump(a) => run_dump_with(
            |p| Ok(Box::new(open_readonly(p)?) as Box<dyn Transport>),
            &a.port,
            &a.out,
            a.range,
            CpsTiming::default(),
            &mut out,
            &mut err,
        ),
        Command::Codeplug(c) => codeplug_cmd::run(c, &mut out, &mut err),
        Command::Live(c) => crate::live_cmd::run(c, &mut out, &mut err),
        Command::Test(c) => crate::test_cmd::run(c, &mut out, &mut err),
        Command::Iddb(c) => crate::iddb_cmd::run(c, &mut out, &mut err),
        Command::Flash(c) => crate::flash_cmd::run(c, &mut out, &mut err),
    }
}

#[derive(Serialize)]
struct PortJson<'a> {
    path: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    vid: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    product: Option<&'a str>,
    likely_cable: bool,
}

pub fn run_ports(ports: &[PortInfo], json: bool, out: &mut dyn Write) -> i32 {
    if json {
        let v: Vec<PortJson> = ports
            .iter()
            .map(|p| PortJson {
                path: &p.path,
                vid: p.vid,
                pid: p.pid,
                product: p.product.as_deref(),
                likely_cable: p.likely_cable,
            })
            .collect();
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string(&v).expect("serialize ports")
        );
    } else {
        for p in ports {
            let ids = match (p.vid, p.pid) {
                (Some(v), Some(d)) => format!("{v:04x}:{d:04x}"),
                _ => "----:----".to_string(),
            };
            let _ = writeln!(
                out,
                "{}  {}  {}{}",
                p.path,
                ids,
                p.product.as_deref().unwrap_or("-"),
                if p.likely_cable { "  [cable]" } else { "" }
            );
        }
    }
    0
}

#[derive(Serialize, Default)]
struct IdentifyJson {
    firmware: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    board: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    git: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    build: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    /// `fork`, `upstream` or `unknown`; absent on stock firmware.
    #[serde(skip_serializing_if = "Option::is_none")]
    family: Option<&'static str>,
    /// Codeplug access, as `areas.codeplug`.
    access: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// Each area's access; absent on stock firmware.
    #[serde(skip_serializing_if = "Option::is_none")]
    areas: Option<AreasJson>,
}

/// `read-write` or `read-only` per area.
#[derive(Serialize, Default)]
struct AreasJson {
    codeplug: &'static str,
    iddb: &'static str,
    live: &'static str,
}

fn rw(a: &Access) -> &'static str {
    match a {
        Access::ReadWrite => "read-write",
        Access::ReadOnly(_) => "read-only",
    }
}

fn nonempty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

/// Runs `identify` over whatever `open` returns. Returns the process exit
/// code: 0 identified, 2 no answer, 3 open error (or other io failure).
pub fn run_identify_with(
    open: impl FnOnce(&str) -> Result<Box<dyn Transport>, OpenError>,
    port: &str,
    json: bool,
    timing: &Timing,
    list: &List,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut t = match open(port) {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return EXIT_OPEN_ERROR;
        }
    };
    let fw = match identify(&mut *t, timing) {
        Ok(fw) => fw,
        Err(IdentifyError::NoAnswer) => {
            let _ = writeln!(err, "{}", IdentifyError::NoAnswer);
            return EXIT_NO_ANSWER;
        }
        Err(e @ IdentifyError::Io(_)) => {
            let _ = writeln!(err, "{e}");
            return EXIT_OPEN_ERROR;
        }
    };
    let access = access_for_area(&fw, Area::Codeplug, list);
    let desc = describe(&access);
    let fam = radio_family(&fw);
    // each area's, on open firmware (stock is read-only in all of them, and `access` says so)
    let areas = matches!(fw, Firmware::OpenFw { .. }).then(|| access_by_area(&fw, list));

    if json {
        let mut j = match &fw {
            Firmware::OpenFw { version, info, .. } => IdentifyJson {
                firmware: "openfw",
                board: nonempty(&version.board),
                git: nonempty(&version.git),
                build: info.as_ref().and_then(|i| nonempty(&i.build)),
                codec: version.codec.clone(),
                preset: version.preset.clone(),
                family: fam.map(RadioFamily::name),
                ..Default::default()
            },
            Firmware::Stock { model } => IdentifyJson {
                firmware: "stock",
                model: Some(model.clone()),
                ..Default::default()
            },
        };
        j.access = rw(&access);
        if access != Access::ReadWrite {
            j.reason = Some(desc);
        }
        j.areas = areas.as_ref().map(|a| {
            let of = |area| {
                a.iter()
                    .find(|(x, _)| *x == area)
                    .map_or("read-only", |(_, acc)| rw(acc))
            };
            AreasJson {
                codeplug: of(crate::compat::Area::Codeplug),
                iddb: of(crate::compat::Area::Iddb),
                live: of(crate::compat::Area::Live),
            }
        });
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string(&j).expect("serialize identify")
        );
    } else {
        match &fw {
            Firmware::OpenFw { version, info, .. } => {
                let _ = writeln!(out, "firmware: open");
                let _ = writeln!(out, "board:    {}", version.board);
                let _ = writeln!(out, "git:      {}", version.git);
                if let Some(f) = fam {
                    let _ = writeln!(out, "family:   {}", f.title());
                }
                if let Some(i) = info {
                    let _ = writeln!(out, "build:    {}", i.build);
                }
                if let Some(c) = &version.codec {
                    let _ = writeln!(out, "codec:    {c}");
                }
                if let Some(p) = &version.preset {
                    let _ = writeln!(out, "preset:   {p}");
                }
            }
            Firmware::Stock { model } => {
                let _ = writeln!(out, "firmware: stock");
                let _ = writeln!(out, "model:    {model}");
            }
        }
        let _ = writeln!(out, "access: {desc}");
        if let Some(a) = &areas {
            let _ = writeln!(out, "areas:  {}", crate::compat::describe_areas(a));
            // an area read-only for another reason than the codeplug's says why on its own line
            for (area, acc) in a {
                if *acc != Access::ReadWrite && *acc != access {
                    let _ = writeln!(out, "  {}: {}", area.name(), describe(acc));
                }
            }
        }
        if let Some(line) = crate::compat::known_good_line(&fw, list) {
            let _ = writeln!(out, "{line}");
        }
    }
    0
}

fn hex_addr(v: u32) -> String {
    format!("0x{v:X}")
}

fn region_name(r: Region) -> String {
    match r {
        Region::None => "none".into(),
        Region::Ours => "ours".into(),
        Region::Foreign => "foreign".into(),
        Region::Other(n) => format!("other({n})"),
    }
}

#[derive(Serialize)]
struct SpanJson {
    addr: String,
    size: String,
}

fn span_json(s: Span) -> SpanJson {
    SpanJson {
        addr: hex_addr(s.addr),
        size: hex_addr(s.size),
    }
}

#[derive(Serialize)]
struct StorageJson {
    region: String,
    claim_pending: bool,
    settings: SpanJson,
    journal: SpanJson,
    calibration: SpanJson,
}

#[derive(Serialize)]
struct InfoJson {
    board: String,
    git: String,
    uid: String,
    storage: StorageJson,
    #[serde(skip_serializing_if = "Option::is_none")]
    flash_id: Option<String>,
}

/// `info`: identifies first. Stock firmware is reported and exits 0. Open
/// firmware reached over the debug link adds UID, storage layout and flash ID.
/// Exit codes: 0 ok, 2 no answer, 3 open or debug link error.
pub fn run_info_with(
    open: impl FnOnce(&str) -> Result<Box<dyn Transport>, OpenError>,
    port: &str,
    json: bool,
    timing: &Timing,
    link_timeout: Duration,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut t = match open(port) {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return EXIT_OPEN_ERROR;
        }
    };
    let fw = match identify(&mut *t, timing) {
        Ok(fw) => fw,
        Err(IdentifyError::NoAnswer) => {
            let _ = writeln!(err, "{}", IdentifyError::NoAnswer);
            return EXIT_NO_ANSWER;
        }
        Err(e @ IdentifyError::Io(_)) => {
            let _ = writeln!(err, "{e}");
            return EXIT_OPEN_ERROR;
        }
    };
    let (version, flash_id) = match fw {
        Firmware::Stock { model } => {
            if json {
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::json!({"firmware": "stock", "model": model})
                );
            } else {
                let _ = writeln!(out, "firmware: stock");
                let _ = writeln!(out, "model:    {model}");
            }
            let _ = writeln!(
                err,
                "info needs the open firmware: no UID or storage layout on stock"
            );
            return 0;
        }
        Firmware::OpenFw {
            via: Link::CpsShim, ..
        } => {
            let _ = writeln!(
                err,
                "the radio answered only through the CPS shim, which has no debug link: no UID or storage layout"
            );
            return EXIT_OPEN_ERROR;
        }
        Firmware::OpenFw { version, info, .. } => (version, info.map(|i| i.flash_id)),
    };
    let mut link = DebugLink::new(&mut *t, link_timeout);
    let chip = match link.info_chip() {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return EXIT_OPEN_ERROR;
        }
    };
    let st = match link.storage_info() {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return EXIT_OPEN_ERROR;
        }
    };
    let uid = format!(
        "{:08X}-{:08X}-{:08X}",
        chip.uid[0], chip.uid[1], chip.uid[2]
    );
    let flash = flash_id.map(|f| format!("0x{f:04x}"));

    if json {
        let j = InfoJson {
            board: version.board.clone(),
            git: version.git.clone(),
            uid,
            storage: StorageJson {
                region: region_name(st.region),
                claim_pending: st.claim_pending,
                settings: span_json(st.settings),
                journal: span_json(st.journal),
                calibration: span_json(st.calibration),
            },
            flash_id: flash,
        };
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string(&j).expect("serialize info")
        );
    } else {
        let _ = writeln!(out, "board: {}", version.board);
        let _ = writeln!(out, "git: {}", version.git);
        let _ = writeln!(out, "uid: {uid}");
        let _ = writeln!(
            out,
            "storage: {}{}",
            region_name(st.region),
            if st.claim_pending {
                " (claim pending)"
            } else {
                ""
            }
        );
        for (name, s) in [
            ("settings", st.settings),
            ("journal", st.journal),
            ("calibration", st.calibration),
        ] {
            let _ = writeln!(out, "  {name} {}+{}", hex_addr(s.addr), hex_addr(s.size));
        }
        match flash {
            Some(f) => {
                let _ = writeln!(out, "flash id: {f}");
            }
            None => {
                let _ = writeln!(out, "flash id: unavailable (no R 9 reply)");
            }
        }
    }
    0
}
