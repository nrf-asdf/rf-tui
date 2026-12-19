//! Stage 5c end to end on the sim: the dress rehearsal for the fast protocol's real-radio rungs (plan Task 5, F1-F3),
//! and the failures those rungs could meet. The whole commands (`run_read_with`, `run_write_with`,
//! `run_iddb_write_with`: the code the binary runs) over the firmware-faithful sim (cps_fast.c's engine, the host
//! link's routing), one radio carrying its state from command to command as one cable would ([`Shared`]).
//!
//! The rungs are rehearsed as an operator runs them: the dry run first, then the write bound to its hash with `--yes
//! --expect-plan` and `RFTUI_ALLOW_SCRIPTED_WRITE=1`, on a port that does not claim to be the sim ([`NotSimPort`], so
//! the sim's `--yes` bypass is not what lets it through).
//!
//! Each scenario asserts what only its intended outcome could cause: the exact CODEPLUG ops and frames that reached the
//! radio (split out of each write, so a window of pipelined DATA is counted frame by frame), the engine's counters,
//! and the radio's raw flash before and after, compared byte for byte (the journal's two sectors aside, which every
//! rewrite changes). After each power cut, the radio's own state (its raw blocks, and for the database its own lookup)
//! is matched against what the command printed.
//!
//! tests/fast_cmd.rs has the per-feature tests this builds on (fallback notes, the settings block, a CRC-hazard block,
//! padding); this file does not repeat them. Synthetic data only: the corpus codeplug and made-up users, never RadioID
//! data. The sim only; no real port is opened here.

use dm32_codeplug::Family;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dm32_codeplug::iddb::{self, PAGE, Record};
use dm32_codeplug::image::{CODEPLUG_SPAN, EDITOR_REGIONS};
use dm32_proto::cps::CpsTiming;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::Timing;
use dm32_proto::lz4::{BLOCK, Lz4Stream, crc32};
use dm32_proto::transport::Transport;
use dm32_sim::{Faults, JournalStep, PowerCut, SimConfig, SimHandle, VfoSettings};
use rf_tui::codeplug_cmd::run_read_with;
use rf_tui::gates::iddb::{
    IddbEnv, IddbWriteRequest, NO_DATABASE_NOW, NONE_OR_NEW, OLD_OR_NONE, OLD_OR_NONE_FAST,
    run_iddb_write_with,
};
use rf_tui::gates::{
    AFTER_FAILURE, EXIT_CLOSE_FAILED, EXIT_REFUSED, EXIT_WRITE_FAILED, NOTHING_TO_WRITE, Simulated,
    WriteEnv, WriteRequest, WriteWhat, run_write_with,
};
use rf_tui::safe_write::CommitOps;
use rf_tui::write::Pacing;

#[path = "common/sim_ports.rs"]
mod sim_ports;
use sim_ports::{NotSimPort, Shared};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
/// The codeplug image's physical base (`openfw_eeprom`).
const BASE: usize = 0x70_0000;
/// The firmware's sector journal (two sectors, physical): the one place outside the planned blocks a write changes.
const JOURNAL: std::ops::Range<usize> = 0x71_9000..0x71_B000;
/// Channel 1's RX (0x37A1) and TX (0x37A5) frequencies, BCD little-endian.
const F438600: [u8; 3] = [0x00, 0x86, 0x43];
const F432775: [u8; 3] = [0x75, 0x27, 0x43];
/// VFO A's record window in block 0x7000 (the radio's own: the live VFO is overlaid on every read).
const VFO: std::ops::Range<usize> = 0x7590..0x7600;

// CODEPLUG ops (cps-fast.md 3)
const INFO: u8 = 0;
const SUMS: u8 = 1;
const READ: u8 = 2;
const BEGIN: u8 = 3;
const BLOCK_OP: u8 = 4;
const DATA: u8 = 5;
const END: u8 = 6;
const COMMIT: u8 = 7;
const STATUS: u8 = 8;
/// Every op that writes, opens or ends a write session (BEGIN .. ABORT, and PIN_READ).
const WRITE_OPS: [u8; 7] = [3, 4, 5, 6, 7, 9, 10];

fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-fast-e2e-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A fresh backup path in `d` (a backup is never overwritten).
fn backup(d: &Path) -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    d.join(format!(
        "backup-{}.bin",
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

/// The corpus with channel 1 at 438.600 (RX and TX), as a typical hotspot channel is.
fn hotspot_corpus() -> Vec<u8> {
    let mut b = CORPUS.to_vec();
    b[0x37A1..0x37A4].copy_from_slice(&F438600);
    b[0x37A5..0x37A8].copy_from_slice(&F438600);
    b
}

/// The firmware's answers with a VFO set (so every read overlays VFO A, as on the real radio).
fn base_cfg() -> SimConfig {
    SimConfig::firmware_dm32().with_vfo(VfoSettings {
        rx_hz: 145_500_000,
        tx_hz: 145_500_000,
        ..VfoSettings::default()
    })
}

fn radio_cfg() -> SimConfig {
    base_cfg().with_codeplug(&hotspot_corpus())
}

struct Done {
    code: i32,
    out: String,
    err: String,
}

impl Done {
    fn text(&self) -> String {
        format!(
            "exit {}\n--- out\n{}--- err\n{}",
            self.code, self.out, self.err
        )
    }
}

fn done(code: i32, o: Vec<u8>, e: Vec<u8>) -> Done {
    Done {
        code,
        out: String::from_utf8(o).unwrap(),
        err: String::from_utf8(e).unwrap(),
    }
}

fn quiet(_: &[u8], _: &SimHandle) {}

// --- what reached the radio ---

/// Every frame the host wrote, in order: a write of several debug-link frames (a window of pipelined DATA) split into
/// its frames; any other write (a CPS request) whole.
fn frames(h: &SimHandle) -> Vec<Vec<u8>> {
    let mut v = Vec::new();
    for w in h.written() {
        if !w.starts_with(&[0xA5, 0x5A]) {
            v.push(w);
            continue;
        }
        let mut i = 0;
        while i + 6 <= w.len() && w[i..i + 2] == [0xA5, 0x5A] {
            let end = i + 6 + usize::from(u16::from_le_bytes([w[i + 4], w[i + 5]])) + 2;
            v.push(w[i..end.min(w.len())].to_vec());
            i = end;
        }
        assert!(
            i >= w.len(),
            "a write with bytes after its frames: {w:02X?}"
        );
    }
    v
}

/// The CODEPLUG op of a frame, if it is one.
fn op_of(f: &[u8]) -> Option<u8> {
    (f.len() > 6 && f[..3] == [0xA5, 0x5A, 0x1C]).then(|| f[6])
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}

/// A BLOCK request's arguments: image offset, format, stream length, CRC-32.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BlockReq {
    addr: u32,
    format: u8,
    length: u16,
    crc: u32,
}

fn block_req(f: &[u8]) -> BlockReq {
    BlockReq {
        addr: le32(&f[7..]),
        format: f[11],
        length: u16::from_le_bytes([f[12], f[13]]),
        crc: le32(&f[14..]),
    }
}

/// The BLOCK requests in `fr`, in order.
fn blocks_in(fr: &[Vec<u8>]) -> Vec<BlockReq> {
    fr.iter()
        .filter(|f| op_of(f) == Some(BLOCK_OP))
        .map(|f| block_req(f))
        .collect()
}

/// The CODEPLUG ops in `fr`, in order.
fn ops_in(fr: &[Vec<u8>]) -> Vec<u8> {
    fr.iter().filter_map(|f| op_of(f)).collect()
}

/// `(addr, count)` of each SUMS request in `fr`.
fn sums_in(fr: &[Vec<u8>]) -> Vec<(u32, u8)> {
    fr.iter()
        .filter(|f| op_of(f) == Some(SUMS))
        .map(|f| (le32(&f[7..]), f[11]))
        .collect()
}

/// CPS requests that read the codeplug, write or end a session (`R 1`, `X` and `C` of any kind): none may reach the
/// radio on a fast path. (Identify's `R 9` probe of the radio's info is not one.)
fn cps_requests(fr: &[Vec<u8>]) -> usize {
    fr.iter()
        .filter(|f| matches!(f.first(), Some(b'X' | b'C')) || f.starts_with(b"R\x01"))
        .count()
}

/// The `X 1` sectors (physical) in `fr`, in order.
fn x1_sectors(fr: &[Vec<u8>]) -> Vec<u32> {
    fr.iter()
        .filter(|w| w.len() == 5 && w[0] == b'X' && w[1] == 1)
        .map(|w| u32::from_be_bytes([0, w[2], w[3], w[4]]) * 4096)
        .collect()
}

/// The stream of the one block BLOCKed in `fr` at `addr` (its last pass): every DATA piece after that BLOCK, put at its
/// offset; each piece must follow on from the last.
fn stream_of(fr: &[Vec<u8>], addr: u32) -> Vec<u8> {
    let at = fr
        .iter()
        .rposition(|f| op_of(f) == Some(BLOCK_OP) && block_req(f).addr == addr)
        .expect("a BLOCK");
    let mut s = Vec::new();
    for f in &fr[at + 1..] {
        match op_of(f) {
            Some(DATA) => {
                let off = usize::from(u16::from_le_bytes([f[7], f[8]]));
                assert_eq!(off, s.len(), "DATA pieces in order, no gap, no repeat");
                s.extend_from_slice(&f[9..f.len() - 2]);
            }
            Some(END) => break,
            o => panic!("op {o:?} inside a block"),
        }
    }
    s
}

/// The radio's flash with the journal's sectors blanked.
fn no_journal(flash: &[u8]) -> Vec<u8> {
    let mut f = flash.to_vec();
    f[JOURNAL].fill(0);
    f
}

/// The byte offsets (physical) where two flashes differ, the journal aside.
fn flash_diff(a: &[u8], b: &[u8]) -> Vec<usize> {
    a.iter()
        .zip(b)
        .enumerate()
        .filter(|&(i, (x, y))| x != y && !JOURNAL.contains(&i))
        .map(|(i, _)| i)
        .collect()
}

/// What a fresh read of the radio gives now, worked out from its raw image: the editor regions with the live VFO A
/// overlaid, 0xFF elsewhere.
fn fresh(h: &SimHandle) -> Vec<u8> {
    let mut img = h.image();
    if let Some(live) = h.live_vfo() {
        img[VFO.start..VFO.start + live.len()].copy_from_slice(&live);
    }
    let mut have = vec![0xFF; CODEPLUG_SPAN];
    for (a, b) in EDITOR_REGIONS {
        have[a..b].copy_from_slice(&img[a..b]);
    }
    have
}

// --- the commands ---

fn read_on<T: Transport + 'static>(t: T, path: &Path, cps: bool) -> Done {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_read_with(
        move |_| Ok(Box::new(t) as Box<dyn Transport>),
        "sim",
        path,
        CpsTiming::fast(),
        cps,
        &CommitOps::real(),
        &mut o,
        &mut e,
    );
    done(code, o, e)
}

fn env() -> WriteEnv<'static> {
    WriteEnv {
        known_good: rf_tui::compat::embedded_list(),
        identify: Timing {
            reply: Duration::from_millis(300),
            stock_gap: Duration::from_millis(50),
        },
        link_timeout: Duration::from_millis(500),
        read: CpsTiming {
            reply: Duration::from_millis(500),
            retry_waits: [Duration::from_millis(5); 4],
        },
        reply_timeout: Duration::from_millis(300),
        pacing: Pacing {
            delay: Box::new(|_| {}),
        },
        commit_ops: CommitOps::real(),
        data_dir: None,
        keep_awake: Box::new(|_| Box::new(())),
    }
}

/// `codeplug write <file> --yes` on the sim (`cps`: `--cps`).
fn req(file: &Path, d: &Path, cps: bool) -> WriteRequest {
    WriteRequest {
        what: WriteWhat::File(file.to_path_buf()),
        keep_identity: false,
        backup: Some(backup(d)),
        dry_run: false,
        yes: true,
        allow_scripted: false,
        expect_plan: None,
        replace_keys: false,
        cps,
        family: None,
        accept_clear_transmit: false,
        clear_by_typing: false,
        accept_unknown_build: false,
    }
}

/// `codeplug write <file> --dry-run`.
fn dry(file: &Path, d: &Path) -> WriteRequest {
    let mut r = req(file, d, false);
    r.dry_run = true;
    r.yes = false;
    r
}

/// `RFTUI_ALLOW_SCRIPTED_WRITE=1 codeplug write <file> --yes --expect-plan <hash>`.
fn scripted(file: &Path, d: &Path, hash: &str) -> WriteRequest {
    let mut r = req(file, d, false);
    r.allow_scripted = true;
    r.expect_plan = Some(hash.to_string());
    r
}

fn write_on<T: Transport + Simulated>(t: T, r: &WriteRequest) -> Done {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_write_with(
        move |_| Ok(ReadOnlyGuard::new(t)),
        "sim",
        r,
        &mut env(),
        &mut Cursor::new(Vec::new()),
        &mut o,
        &mut e,
    );
    done(code, o, e)
}

fn hash_of(d: &Done) -> String {
    d.out
        .lines()
        .find_map(|l| l.strip_prefix("plan hash: "))
        .unwrap_or_else(|| panic!("no plan hash:\n{}", d.text()))
        .to_string()
}

/// The sectors a plan summary lists, in order.
fn plan_sectors(out: &str) -> Vec<u32> {
    out.lines()
        .filter_map(|l| l.strip_prefix("  sector 0x"))
        .map(|l| u32::from_str_radix(&l[..5], 16).unwrap())
        .collect()
}

/// The blocks a fast write's progress lines say were written, in order.
fn progress_blocks(err: &str) -> Vec<u32> {
    err.lines()
        .filter_map(|l| l.strip_prefix("write (fast): block 0x"))
        .filter(|l| l.as_bytes().get(5) == Some(&b' '))
        .map(|l| u32::from_str_radix(&l[..5], 16).unwrap())
        .collect()
}

// --- the codeplug fixtures ---

/// `codeplug read` of the radio into `path` (the fast path).
fn read_to(radio: &Shared, path: &Path) {
    let r = read_on(radio.port(quiet), path, false);
    assert_eq!(r.code, 0, "{}", r.text());
}

/// `export-csv` of `img` to `dir/csv`, `edit` of the files, `import-csv` into `out`.
fn csv_round_trip(img: &Path, dir: &Path, out: &Path, edit: impl FnOnce(&Path)) {
    use rf_tui::codeplug_cmd::{Source, run_export_csv_with, run_import_csv_with};
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let csv = dir.join("csv");
    assert_eq!(
        run_export_csv_with(Source::File(img.to_path_buf()), &csv, None, &mut o, &mut e),
        0
    );
    edit(&csv);
    let code = run_import_csv_with(
        img,
        &[csv],
        out,
        false,
        false,
        None,
        &CommitOps::real(),
        &mut o,
        &mut e,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&e));
}

fn edit_file(csv: &Path, name: &str, f: impl FnOnce(String) -> String) {
    let p = csv.join(name);
    let text = std::fs::read_to_string(&p).unwrap();
    let new = f(text.clone());
    assert_ne!(text, new, "{name}: the edit changed nothing");
    std::fs::write(p, new).unwrap();
}

/// What the three-block scenarios write: a radio holding a codeplug that is a fixed point of the CSV round trip, and
/// the file with a channel's frequencies (block 0x3000), a zone's name (0x8000) and a contact's name (0xA7000) edited
/// through the CSV files, as tests/write_e2e.rs makes them.
struct Fx {
    cp: Vec<u8>,
    file: Vec<u8>,
}

const THREE: [u32; 3] = [0x3000, 0x8000, 0xA7000];

fn three_fx() -> Fx {
    let d = scratch("fx");
    let raw = d.join("raw.bin");
    std::fs::write(&raw, hotspot_corpus()).unwrap();
    let settled = d.join("settled.bin");
    csv_round_trip(&raw, &d.join("settle"), &settled, |_| {});
    let cp = std::fs::read(&settled).unwrap();
    let radio = Shared::new(base_cfg().with_codeplug(&cp));
    let read = d.join("read.bin");
    read_to(&radio, &read);
    let new = d.join("new.bin");
    csv_round_trip(&read, &d.join("edit"), &new, |csv| {
        edit_file(csv, "channels.csv", |t| {
            t.replacen(
                "CTCSS Rpt,FM,147.000,147.600,",
                "CTCSS Rpt,FM,147.010,147.610,",
                1,
            )
        });
        edit_file(csv, "zones.csv", |t| {
            t.replacen("Local FM,", "Local FM2,", 1)
        });
        for f in ["contacts.csv", "rx-group-lists.csv"] {
            edit_file(csv, f, |t| t.replace("TG9 Local", "TG9 Locale"));
        }
    });
    Fx {
        cp,
        file: std::fs::read(new).unwrap(),
    }
}

/// The radio after a clean fast write of the fixture: the flash every other scenario must end at.
fn three_reference(fx: &Fx) -> Vec<u8> {
    let d = scratch("ref");
    let f = d.join("want.bin");
    std::fs::write(&f, &fx.file).unwrap();
    let radio = Shared::new(base_cfg().with_codeplug(&fx.cp));
    let done = write_on(radio.port(quiet), &req(&f, &d, false));
    assert_eq!(done.code, 0, "{}", done.text());
    assert_eq!(plan_sectors(&done.out), THREE, "{}", done.text());
    assert_eq!(
        blocks_in(&frames(&radio.h))
            .iter()
            .map(|b| b.addr)
            .collect::<Vec<_>>(),
        THREE,
        "one BLOCK each, in order"
    );
    radio.h.flash()
}

// --- the database fixtures ---

/// Synthetic users (never RadioID data): made-up callsigns and names.
fn users(n: u32, first: u32) -> Vec<Record> {
    let names = ["Alice", "Bob", "Carol", "Dave", "Erin"];
    let towns = ["Springfield", "Shelbyville", "Ogdenville"];
    (0..n)
        .map(|i| Record {
            id: first + i * 7,
            text: format!(
                "ZZ{}T{} {} {}",
                i % 10,
                i,
                names[(i % 5) as usize],
                towns[(i % 3) as usize]
            ),
        })
        .collect()
}

/// Image offset of database page `p`, written out independently of the crate's `page_addr`: area 1 is 64 pages from
/// image 0x50000, area 2 from 0xD8000.
fn page_addr(p: usize) -> u32 {
    if p < 64 {
        0x5_0000 + p as u32 * 0x1000
    } else {
        0xD_8000 + (p as u32 - 64) * 0x1000
    }
}

fn phys(p: usize) -> usize {
    BASE + page_addr(p) as usize
}

fn db_pages(recs: &[Record]) -> Vec<[u8; PAGE]> {
    iddb::encode_c(recs).unwrap().pages
}

fn db_file(d: &Path, name: &str, pages: &[[u8; PAGE]]) -> PathBuf {
    let p = d.join(name);
    std::fs::write(&p, pages.concat()).unwrap();
    p
}

/// A radio holding `pages` as its database, put there as an earlier write would have left them.
fn radio_with_db(pages: &[[u8; PAGE]]) -> Shared {
    let r = Shared::new(SimConfig::firmware_dm32().with_codeplug(CORPUS));
    for (p, b) in pages.iter().enumerate() {
        r.h.poke(phys(p) as u32, b);
    }
    r
}

fn ienv() -> IddbEnv<'static> {
    IddbEnv {
        write: env(),
        read_chunk: 32768,
        arm_stop: Box::new(|| Ok(())),
        stop: Box::new(|| false),
        events: Box::new(|_| {}),
    }
}

/// `iddb write <file> --yes` on the sim.
fn ireq(file: &Path, d: &Path, cps: bool) -> IddbWriteRequest {
    IddbWriteRequest {
        file: file.to_path_buf(),
        backup: Some(backup(d)),
        dry_run: false,
        yes: true,
        allow_scripted: false,
        expect_plan: None,
        cps,
    }
}

fn iwrite<T: Transport + Simulated>(t: T, r: &IddbWriteRequest) -> Done {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_iddb_write_with(
        move |_| Ok(ReadOnlyGuard::new(t)),
        "sim",
        r,
        &mut ienv(),
        &mut Cursor::new(Vec::new()),
        &mut o,
        &mut e,
    );
    done(code, o, e)
}

/// A database the radio may hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Holds {
    None,
    Old,
    New,
}

/// IDs spread over a population: the first, the last and some between.
fn probes(users: &[Record]) -> Vec<&Record> {
    let n = users.len();
    [0, 1, n / 4, n / 2, 3 * n / 4, n - 2, n - 1]
        .into_iter()
        .map(|i| &users[i])
        .collect()
}

/// The radio's own lookup of a call heard now shows exactly `holds`: its format and count, every probe of that
/// database found with its exact text, every probe of the other one not found. A mix (one database's header over the
/// other's pages) fails one of these.
fn assert_holds(h: &SimHandle, holds: Holds, old: &[Record], new: &[Record], what: &str) {
    for (set, which) in [(old, Holds::Old), (new, Holds::New)] {
        for r in probes(set) {
            let (fmt, count, text) = h.heard(r.id);
            match holds {
                Holds::None => assert_eq!((fmt, count, &text), (0, 0, &None), "{what}: {}", r.id),
                _ => {
                    let n = if holds == Holds::Old {
                        old.len()
                    } else {
                        new.len()
                    };
                    assert_eq!((fmt, count), (b'C', n as u32), "{what}: {holds:?}");
                    let want = (holds == which).then(|| r.text.clone());
                    assert_eq!(text, want, "{what}: holds {holds:?}, ID {}", r.id);
                }
            }
        }
    }
}

/// What an `iddb write`'s words allow the radio to hold after a reboot.
fn printed(d: &Done) -> Vec<Holds> {
    if d.code == 0 {
        vec![Holds::New]
    } else if d.err.contains(NONE_OR_NEW) {
        vec![Holds::None, Holds::New]
    } else if d.err.contains(NO_DATABASE_NOW) {
        vec![Holds::None]
    } else if d.err.contains(OLD_OR_NONE) || d.err.contains(OLD_OR_NONE_FAST) {
        vec![Holds::Old, Holds::None]
    } else if d
        .err
        .contains("nothing was written: the radio's database is as it was")
    {
        vec![Holds::Old]
    } else {
        panic!(
            "the command did not say what the radio holds:\n{}",
            d.text()
        )
    }
}

/// Runs each job on its own thread (they spend their time in reply time-outs, not on the CPU).
fn par<'a>(jobs: Vec<(String, Box<dyn FnOnce() + Send + 'a>)>) {
    std::thread::scope(|s| {
        let hs: Vec<_> = jobs.into_iter().map(|(n, j)| (n, s.spawn(j))).collect();
        let bad: Vec<String> = hs
            .into_iter()
            .filter_map(|(n, h)| h.join().err().map(|_| n))
            .collect();
        assert!(bad.is_empty(), "failed: {bad:?}");
    });
}

/// SUMS requests a read of `addrs` (consecutive runs, 16 blocks at most each) sends, worked out here.
fn sums_for(addrs: &[u32]) -> Vec<(u32, u8)> {
    let mut v: Vec<(u32, u8)> = Vec::new();
    for &a in addrs {
        match v.last_mut() {
            Some((s, n)) if *n < 16 && *s + u32::from(*n) * 4096 == a => *n += 1,
            _ => v.push((a, 1)),
        }
    }
    v
}

/// The 4 KB blocks (image offsets) holding any byte of the editor regions, worked out here.
fn editor_blocks() -> Vec<u32> {
    let mut v: Vec<u32> = EDITOR_REGIONS
        .iter()
        .flat_map(|&(a, b)| (a / 4096..b.div_ceil(4096)).map(|k| (k * 4096) as u32))
        .collect();
    v.dedup();
    v
}

// ============================================================================================================
// F1: the read-only rung
// ============================================================================================================

/// F1 as an operator runs it: `codeplug read` (the fast path), then `codeplug read --cps`; the files equal byte for byte and
/// equal what the radio holds (its regions with the live VFO A). The fast read is SUMS of every editor block, 16 at a
/// time, and one READ per block that is not blank; nothing that writes or opens a session reaches the radio; the
/// timing line counts the blocks; the flash is untouched.
#[test]
fn f1_rehearsal_fast_read_equals_the_x_read_byte_for_byte() {
    let d = scratch("f1");
    let radio = Shared::new(radio_cfg());
    let before = radio.h.flash();
    let (fast, x) = (d.join("fast.bin"), d.join("x.bin"));
    let started = Instant::now();
    let r = read_on(radio.port(quiet), &fast, false);
    let fast_secs = started.elapsed().as_secs_f64();
    assert_eq!(r.code, 0, "{}", r.text());
    assert!(
        r.err.contains("path: the fast protocol (CODEPLUG)"),
        "{}",
        r.text()
    );
    let fr = frames(&radio.h);
    let blocks = editor_blocks();
    let blank: Vec<u32> = blocks
        .iter()
        .copied()
        .filter(|&a| {
            let p = BASE + a as usize;
            before[p..p + 4096].iter().all(|&b| b == 0xFF)
        })
        .collect();
    assert!(!blank.is_empty() && blank.len() < blocks.len());
    // exactly: INFO for the path, SUMS of every editor block in runs of up to 16, a READ per block not blank
    assert_eq!(sums_in(&fr), sums_for(&blocks), "the SUMS");
    let reads: Vec<u32> = fr
        .iter()
        .filter(|f| op_of(f) == Some(READ))
        .map(|f| le32(&f[7..]))
        .collect();
    let mut want_reads: Vec<u32> = blocks
        .iter()
        .copied()
        .filter(|a| !blank.contains(a))
        .collect();
    want_reads.sort_unstable();
    let mut got_blocks = reads.clone();
    got_blocks.dedup();
    assert_eq!(got_blocks, want_reads, "one block READ after another");
    for op in WRITE_OPS {
        assert_eq!(radio.h.fast_requests(op), 0, "op {op}");
    }
    assert_eq!(cps_requests(&fr), 0, "no CPS request on the fast read");
    assert_eq!(radio.h.fast_requests(INFO), 1);
    // the timing line, as the rung compares it
    let line = format!(
        "read (fast): {} blocks ({} blank, {} read), {} bytes, ",
        blocks.len(),
        blank.len(),
        want_reads.len(),
        blocks.len() * 4096
    );
    assert!(
        r.err
            .lines()
            .any(|l| l.starts_with(&line) && l.ends_with(" s")),
        "{line:?}\n{}",
        r.text()
    );
    assert!(r.out.starts_with(&format!(
        "wrote {} ({CODEPLUG_SPAN} bytes) sha256 ",
        fast.display()
    )));

    // the X path's read on the same radio: no CODEPLUG READ or SUMS
    let (s, rd) = (radio.h.fast_requests(SUMS), radio.h.fast_requests(READ));
    let started = Instant::now();
    let r = read_on(radio.port(quiet), &x, true);
    let x_secs = started.elapsed().as_secs_f64();
    assert_eq!(r.code, 0, "{}", r.text());
    assert!(r.err.contains("path: the X path (--cps)"), "{}", r.text());
    assert_eq!(
        (radio.h.fast_requests(SUMS), radio.h.fast_requests(READ)),
        (s, rd)
    );
    let (a, b) = (std::fs::read(&fast).unwrap(), std::fs::read(&x).unwrap());
    assert!(a == b, "the fast read and the X read differ");
    assert!(a == fresh(&radio.h), "the read is not what the radio holds");
    let live = radio.h.live_vfo().unwrap();
    assert_eq!(
        &a[VFO.start..VFO.start + live.len()],
        &live[..],
        "the live VFO A"
    );
    assert!(radio.h.flash() == before, "a read changed the flash");
    println!(
        "F1 on the sim: fast {fast_secs:.2} s, X {x_secs:.2} s (wall; the sim has no wire or flash time)"
    );
}

// ============================================================================================================
// F2: the same database again
// ============================================================================================================

/// F2 as an operator runs it: the world database already on the radio, `iddb write --dry-run` and then `iddb write` (no
/// `--yes`: there is no plan hash to bind it to) of the same file, on a port that does not claim to be the sim. Each
/// reads the database space by SUMS alone (every page the file's by CRC-32, none READ), finds nothing to write, and
/// sends nothing that writes; no backup is made; the flash is byte for byte as it was; the wire carries a small
/// fraction of the database. A database into area 2, so both areas' SUMS are rehearsed. Full size: 318,916 synthetic
/// users, the world database's count (stage5b.md; on the radio, 1,153 pages); about 1,000 pages here, the synthetic
/// texts being shorter. Some 5 s in a debug build.
#[test]
fn f2_rehearsal_the_same_database_again_is_sums_only_and_sends_no_block() {
    let d = scratch("f2");
    let recs = users(318_916, 1_000_001);
    let pages = db_pages(&recs);
    let n = pages.len();
    assert!(n > 64 + 16, "{n} pages: into area 2");
    let file = db_file(&d, "world.iddb", &pages);
    let radio = radio_with_db(&pages);
    let before = radio.h.flash();
    let addrs: Vec<u32> = (0..n).map(page_addr).collect();
    for (k, mode) in ["--dry-run", "no --yes"].into_iter().enumerate() {
        let mut r = ireq(&file, &d, false);
        r.yes = false;
        r.dry_run = k == 0;
        let bk = r.backup.clone().unwrap();
        let mark = frames(&radio.h).len();
        let port = radio.port(quiet);
        let rx = port.rx.clone();
        let started = Instant::now();
        let done = iwrite(NotSimPort(port), &r);
        let secs = started.elapsed().as_secs_f64();
        assert_eq!(done.code, 0, "{mode}\n{}", done.text());
        assert!(
            done.out
                .contains("the radio already holds this database: nothing was sent"),
            "{mode}\n{}",
            done.text()
        );
        assert!(!done.out.contains("plan hash"), "{mode}\n{}", done.text());
        assert!(!bk.exists(), "{mode}: no backup");
        let fr = frames(&radio.h)[mark..].to_vec();
        // the only CODEPLUG requests: INFO (the room gate's and the path's), the SUMS of every page, nothing more
        assert_eq!(sums_in(&fr), sums_for(&addrs), "{mode}: the SUMS");
        let ops = ops_in(&fr);
        assert!(
            ops.iter().all(|&o| o == INFO || o == SUMS),
            "{mode}: only INFO and SUMS: {ops:?}"
        );
        assert_eq!(cps_requests(&fr), 0, "{mode}: no CPS request");
        assert!(
            done.err.contains(&format!(
                "read (fast): {n} pages (0 blank, {n} the file's by CRC-32, 0 read), "
            )),
            "{mode}\n{}",
            done.text()
        );
        assert!(radio.h.flash() == before, "{mode}: the flash changed");
        // quick: the wire carries the sums, not the database
        let tx: usize = fr.iter().map(Vec::len).sum();
        let wire = tx + rx.get();
        assert!(
            wire * 50 < n * PAGE,
            "{mode}: {wire} bytes on the wire for {n} pages"
        );
        println!(
            "F2 on the sim ({mode}): {n} pages, {} SUMS, {wire} bytes on the wire ({:.1} s at 115200 baud), \
             {secs:.2} s wall",
            sums_for(&addrs).len(),
            wire as f64 / 11_520.0
        );
    }
    assert_eq!(radio.h.fast_requests(BLOCK_OP), 0);
    assert_eq!(radio.h.fast_requests(READ), 0);
}

// ============================================================================================================
// F3: one small codeplug edit
// ============================================================================================================

/// F3 as an operator runs it. `codeplug read` gives the file; channel 1's frequencies edited in it (438.600 to 432.775); a
/// dry run shows the plan (one block, one 6-byte run, the fast path) and its hash, and sends nothing that writes; a
/// wrong hash is refused with nothing sent; the scripted write bound to the right hash sends exactly BEGIN, one BLOCK
/// for 0x3000 (LZ4, its CRC-32 the block's), its DATA, END, one SUMS of 0x3000 (the verify) and COMMIT, and no CPS
/// request; the stream decodes to the radio's block with those 6 bytes changed; the flash differs from before in
/// those four bytes only; a re-read (fast and X) equals the file; a dry run again finds nothing.
#[test]
fn f3_rehearsal_one_small_edit_dry_run_write_verify_reread() {
    let d = scratch("f3");
    let radio = Shared::new(radio_cfg());
    let live = radio.h.live_vfo();
    let before = radio.h.flash();
    let read = d.join("radio.bin");
    read_to(&radio, &read);
    let mut want = std::fs::read(&read).unwrap();
    want[0x37A1..0x37A4].copy_from_slice(&F432775);
    want[0x37A5..0x37A8].copy_from_slice(&F432775);
    let new = d.join("new.bin");
    std::fs::write(&new, &want).unwrap();

    // the dry run
    let mark = frames(&radio.h).len();
    let dr = write_on(NotSimPort(radio.port(quiet)), &dry(&new, &d));
    assert_eq!(dr.code, 0, "{}", dr.text());
    for w in [
        "plan: 1 sector, 6 bytes, 1 run",
        "  sector 0x03000: 0x037A1 +6",
        "    0x037A1 +6: channel 1 (RX frequency, TX frequency)",
        "path: the fast protocol, 1 block (whole 4 KB blocks, LZ4, verified by CRC-32)",
        "dry run: nothing was sent",
    ] {
        assert!(dr.out.contains(w), "{w:?} missing:\n{}", dr.text());
    }
    let hash = hash_of(&dr);
    assert_eq!(hash.len(), 64);
    let fr = frames(&radio.h)[mark..].to_vec();
    assert!(
        ops_in(&fr).iter().all(|o| !WRITE_OPS.contains(o)),
        "{:?}",
        ops_in(&fr)
    );
    assert_eq!(cps_requests(&fr), 0);

    // a wrong hash: refused, no session opened
    let bad = write_on(
        NotSimPort(radio.port(quiet)),
        &scripted(&new, &d, &"0".repeat(64)),
    );
    assert_eq!(bad.code, EXIT_REFUSED, "{}", bad.text());
    assert!(
        bad.err.contains(&format!("the plan's hash is {hash}")),
        "{}",
        bad.text()
    );
    for op in WRITE_OPS {
        assert_eq!(radio.h.fast_requests(op), 0, "op {op}");
    }

    // the scripted write
    let w = scripted(&new, &d, &hash);
    let bk = w.backup.clone().unwrap();
    let mark = frames(&radio.h).len();
    let done = write_on(NotSimPort(radio.port(quiet)), &w);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains(
            "written and verified over the fast protocol: 1 block; the radio loads the new codeplug now"
        ),
        "{}",
        done.text()
    );
    let fr = frames(&radio.h)[mark..].to_vec();
    assert_eq!(cps_requests(&fr), 0, "no CPS request");
    // the expected block: the radio's own block 0x3000, the six bytes changed
    let mut block = [0u8; BLOCK];
    block.copy_from_slice(&before[BASE + 0x3000..BASE + 0x4000]);
    block[0x7A1..0x7A7].copy_from_slice(&want[0x37A1..0x37A7]);
    let stream = stream_of(&fr, 0x3000);
    assert_eq!(
        blocks_in(&fr),
        vec![BlockReq {
            addr: 0x3000,
            format: 1,
            length: stream.len() as u16,
            crc: crc32(&block),
        }],
        "one BLOCK, LZ4, the block's CRC-32"
    );
    let mut dec = Lz4Stream::new(BLOCK);
    dec.feed(&stream).unwrap();
    assert!(
        dec.finish().unwrap() == block,
        "the stream is the planned block"
    );
    // the write's ops from BEGIN: the block, the verify, the COMMIT, nothing else
    let ops = ops_in(&fr);
    let begin = ops.iter().position(|&o| o == BEGIN).expect("a BEGIN");
    let n_data = ops.iter().filter(|&&o| o == DATA).count();
    let mut want_ops = vec![BEGIN, BLOCK_OP];
    want_ops.extend(std::iter::repeat_n(DATA, n_data));
    want_ops.extend([END, SUMS, COMMIT]);
    assert_eq!(ops[begin..], want_ops[..], "BEGIN .. COMMIT");
    // the SUMS before BEGIN: the editor blocks (gate 4), then 0x3000 alone (gate 8's re-read); after END, the verify
    let mut want_sums = sums_for(&editor_blocks());
    want_sums.extend([(0x3000, 1), (0x3000, 1)]);
    assert_eq!(sums_in(&fr), want_sums);
    assert_eq!(radio.h.reloads(), 1);
    assert_eq!(radio.h.fast_stats().blocks_written, 1);
    assert!(
        done.err.contains(&format!(
            "timing (fast): {} stream bytes, 1 blocks, ",
            stream.len()
        )),
        "{}",
        done.text()
    );
    // the flash: those four bytes and nothing else
    let after = radio.h.flash();
    assert_eq!(
        flash_diff(&before, &after),
        vec![BASE + 0x37A1, BASE + 0x37A2, BASE + 0x37A5, BASE + 0x37A6]
    );
    assert_eq!(radio.h.live_vfo(), live);
    assert_eq!(
        std::fs::read(&bk).unwrap(),
        std::fs::read(&read).unwrap(),
        "the backup is the radio as read"
    );
    // re-read, both paths: the file
    for (cps, name) in [(false, "after-fast.bin"), (true, "after-x.bin")] {
        let p = d.join(name);
        let r = read_on(radio.port(quiet), &p, cps);
        assert_eq!(r.code, 0, "{}", r.text());
        assert!(std::fs::read(&p).unwrap() == want, "{name} is not the file");
    }
    let again = write_on(NotSimPort(radio.port(quiet)), &dry(&new, &d));
    assert_eq!(again.code, 0, "{}", again.text());
    assert!(again.out.contains(NOTHING_TO_WRITE), "{}", again.text());
}

// ============================================================================================================
// the fast path and the X path leave the same flash
// ============================================================================================================

/// The CSV workflow's three-block edit (a channel, a zone, a contact: blocks 0x3000, 0x8000 and 0xA7000, the last in
/// the flash part of the image) written over the fast protocol and, on a second radio, over the X path: the two
/// flashes are byte for byte the same (the journal aside), each differs from before only in those three blocks, the
/// live VFO is as it was, and a fast read and an X read of each give the file.
#[test]
fn fast_and_x_leave_the_same_flash_for_a_codeplug_edit() {
    let fx = three_fx();
    let d = scratch("same-cp");
    let file = d.join("want.bin");
    std::fs::write(&file, &fx.file).unwrap();
    let fast = Shared::new(base_cfg().with_codeplug(&fx.cp));
    let x = Shared::new(base_cfg().with_codeplug(&fx.cp));
    let live = fast.h.live_vfo();
    let before = fast.h.flash();
    let df = write_on(fast.port(quiet), &req(&file, &d, false));
    assert_eq!(df.code, 0, "{}", df.text());
    let dx = write_on(x.port(quiet), &req(&file, &d, true));
    assert_eq!(dx.code, 0, "{}", dx.text());
    assert_eq!(plan_sectors(&df.out), THREE, "{}", df.text());
    assert_eq!(plan_sectors(&dx.out), THREE, "{}", dx.text());
    // the fast radio: three BLOCKs, one COMMIT, no X; the X radio: three X 1, no CODEPLUG write op
    let ff = frames(&fast.h);
    assert_eq!(
        blocks_in(&ff).iter().map(|b| b.addr).collect::<Vec<_>>(),
        THREE
    );
    assert!(blocks_in(&ff).iter().all(|b| b.format == 1));
    assert_eq!(fast.h.fast_requests(COMMIT), 1);
    assert_eq!(cps_requests(&ff), 0);
    let xf = frames(&x.h);
    assert_eq!(
        x1_sectors(&xf),
        THREE.map(|s| (BASE as u32) + s).to_vec(),
        "one X 1 per sector"
    );
    for op in WRITE_OPS {
        assert_eq!(x.h.fast_requests(op), 0, "op {op}");
    }
    let (a, b) = (fast.h.flash(), x.h.flash());
    assert!(no_journal(&a) == no_journal(&b), "fast and X differ");
    let mut changed: Vec<usize> = flash_diff(&before, &a)
        .into_iter()
        .map(|i| i / 4096 * 4096)
        .collect();
    changed.dedup();
    assert_eq!(changed, THREE.map(|s| BASE + s as usize).to_vec());
    assert_eq!(fast.h.live_vfo(), live);
    assert_eq!(x.h.live_vfo(), live);
    for (radio, name) in [(&fast, "fast"), (&x, "x")] {
        for cps in [false, true] {
            let p = d.join(format!("{name}-{cps}.bin"));
            assert_eq!(read_on(radio.port(quiet), &p, cps).code, 0);
            assert!(
                std::fs::read(&p).unwrap() == fx.file,
                "{name} radio, read with --cps {cps}"
            );
        }
    }
}

/// A database refresh into area 2 (the radio holds last month's database; this month's has a few users' callsigns
/// changed, same length, around the end of area 1 and in area 2) written over the fast protocol and over the X path:
/// both write page 0's erase, exactly the changed pages and page 0, and leave the same flash, which is the old flash
/// with the file's pages in place and nothing else changed.
#[test]
fn fast_and_x_leave_the_same_flash_for_a_database_refresh() {
    let d = scratch("same-db");
    let old = users(30_000, 1_000_001);
    let old_pages = db_pages(&old);
    let mut new = old.clone();
    let per_page = old.len() / old_pages.len();
    for i in [62 * per_page, 64 * per_page + 10, 80 * per_page] {
        new[i].text = new[i].text.replacen("ZZ", "YY", 1);
    }
    let pages = db_pages(&new);
    assert_eq!(pages.len(), old_pages.len());
    let changed: Vec<usize> = (1..pages.len())
        .filter(|&p| pages[p] != old_pages[p])
        .collect();
    assert!(
        changed.len() >= 3 && changed.len() <= 6 && changed.iter().any(|&p| p >= 64),
        "{changed:?}"
    );
    let file = db_file(&d, "refresh.iddb", &pages);
    let mut order = vec![page_addr(0)];
    order.extend(changed.iter().map(|&p| page_addr(p)));
    order.push(page_addr(0));
    // the oracle: the old flash with the file's pages in place
    let fast = radio_with_db(&old_pages);
    let before = fast.h.flash();
    let mut want = before.clone();
    for (p, b) in pages.iter().enumerate() {
        want[phys(p)..phys(p) + PAGE].copy_from_slice(b);
    }
    let df = iwrite(fast.port(quiet), &ireq(&file, &d, false));
    assert_eq!(df.code, 0, "{}", df.text());
    let ff = frames(&fast.h);
    let bl = blocks_in(&ff);
    assert_eq!(bl.iter().map(|b| b.addr).collect::<Vec<_>>(), order);
    assert_eq!(bl[0].format, 2, "page 0 erased: a blank block");
    assert!(bl[1..].iter().all(|b| b.format == 1));
    assert_eq!(fast.h.fast_requests(COMMIT), 3, "three sessions");
    assert_eq!(cps_requests(&ff), 0);
    assert!(
        no_journal(&fast.h.flash()) == no_journal(&want),
        "the fast radio is not the old flash with the file's pages"
    );
    let x = radio_with_db(&old_pages);
    let dx = iwrite(x.port(quiet), &ireq(&file, &d, true));
    assert_eq!(dx.code, 0, "{}", dx.text());
    let xf = frames(&x.h);
    assert_eq!(
        x1_sectors(&xf),
        order.iter().map(|&a| BASE as u32 + a).collect::<Vec<_>>()
    );
    for op in WRITE_OPS {
        assert_eq!(x.h.fast_requests(op), 0, "op {op}");
    }
    assert!(no_journal(&x.h.flash()) == no_journal(&fast.h.flash()));
    for r in probes(&new) {
        assert_eq!(
            fast.h.heard(r.id),
            (b'C', new.len() as u32, Some(r.text.clone()))
        );
    }
}

// ============================================================================================================
// power cuts
// ============================================================================================================

/// Whether the boot's replay finishes a rewrite cut at `step`: from the target's erase on the journal header is whole
/// (journal.rs), so the sector comes up new; before it, old.
fn replayed(step: JournalStep) -> bool {
    JournalStep::ALL.iter().position(|&s| s == step).unwrap() >= 5
}

/// A power cut at every journal step of each of the three blocks' END in a fast codeplug write (27 cases). The command
/// fails and says what it confirmed: its progress lines name exactly the blocks before the cut one, its failure line
/// the cut one, no COMMIT is sent. After a reboot the radio's flash is exactly the old flash with those blocks new and
/// the cut block old or new as a whole (new once its journal header was whole), never a mix; the live VFO is as it
/// was; a re-run plans exactly the blocks still old and converges to the clean write's flash; a third finds nothing.
#[test]
fn power_cut_at_every_journal_step_of_each_codeplug_end_then_a_rerun_converges() {
    let fx = three_fx();
    let reference = three_reference(&fx);
    let mut jobs: Vec<(String, Box<dyn FnOnce() + Send + '_>)> = Vec::new();
    for nth in 1..=3usize {
        for step in JournalStep::ALL {
            let (fx, reference) = (&fx, &reference);
            let what = format!("{step:?} in block {nth}");
            jobs.push((
                what.clone(),
                Box::new(move || {
                    let d = scratch("cpcut");
                    let file = d.join("want.bin");
                    std::fs::write(&file, &fx.file).unwrap();
                    let radio = Shared::new(base_cfg().with_codeplug(&fx.cp));
                    let live = radio.h.live_vfo();
                    let before = radio.h.flash();
                    radio.h.power_cut_at(Some(PowerCut {
                        step,
                        nth_sector: nth as u32,
                    }));
                    let cut = write_on(radio.port(quiet), &req(&file, &d, false));
                    assert_eq!(cut.code, EXIT_WRITE_FAILED, "{what}\n{}", cut.text());
                    assert!(!radio.h.powered(), "{what}: the cut happened");
                    let at = THREE[nth - 1];
                    assert_eq!(
                        progress_blocks(&cut.err),
                        THREE[..nth - 1],
                        "{what}: the blocks it confirmed\n{}",
                        cut.text()
                    );
                    assert!(
                        cut.err
                            .contains(&format!("write (fast): block 0x{at:05X}: ")),
                        "{what}\n{}",
                        cut.text()
                    );
                    assert!(cut.err.contains(AFTER_FAILURE), "{what}\n{}", cut.text());
                    assert!(!cut.out.contains("written and verified"), "{what}");
                    let fr = frames(&radio.h);
                    let mut sent: Vec<u32> = blocks_in(&fr).iter().map(|b| b.addr).collect();
                    sent.dedup();
                    assert_eq!(sent, THREE[..nth], "{what}: BLOCKs up to the cut one");
                    assert_eq!(radio.h.fast_requests(COMMIT), 0, "{what}: no COMMIT");
                    assert_eq!(cps_requests(&fr), 0, "{what}");
                    radio.h.power_cut_at(None);
                    radio.h.boot();
                    // exactly: the confirmed blocks new, the cut one whole, the rest old
                    let cut_new = replayed(step);
                    let mut want = before.clone();
                    for (i, &s) in THREE.iter().enumerate() {
                        if i + 1 < nth || (i + 1 == nth && cut_new) {
                            let p = BASE + s as usize;
                            want[p..p + 4096].copy_from_slice(&reference[p..p + 4096]);
                        }
                    }
                    assert!(
                        no_journal(&radio.h.flash()) == no_journal(&want),
                        "{what}: the flash is not the blocks as printed (cut block new: {cut_new})"
                    );
                    assert_eq!(radio.h.live_vfo(), live, "{what}: the VFO");
                    // the re-run
                    let left: Vec<u32> = THREE
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| i + 1 > nth || (i + 1 == nth && !cut_new))
                        .map(|(_, &s)| s)
                        .collect();
                    let mark = frames(&radio.h).len();
                    let re = write_on(radio.port(quiet), &req(&file, &d, false));
                    assert_eq!(re.code, 0, "{what}: re-run\n{}", re.text());
                    assert_eq!(plan_sectors(&re.out), left, "{what}\n{}", re.text());
                    assert_eq!(
                        blocks_in(&frames(&radio.h)[mark..])
                            .iter()
                            .map(|b| b.addr)
                            .collect::<Vec<_>>(),
                        left,
                        "{what}: the re-run's BLOCKs"
                    );
                    assert!(
                        no_journal(&radio.h.flash()) == no_journal(reference),
                        "{what}: not converged"
                    );
                    assert_eq!(radio.h.live_vfo(), live, "{what}: the VFO");
                    let third = write_on(radio.port(quiet), &req(&file, &d, false));
                    assert!(
                        third.out.contains(NOTHING_TO_WRITE),
                        "{what}\n{}",
                        third.text()
                    );
                }),
            ));
        }
    }
    par(jobs);
}

/// The database cut scenarios: the radio holds `old`, the write is `new` (disjoint IDs, more pages).
fn cut_dbs() -> (Vec<Record>, Vec<Record>) {
    (users(2_000, 3_100_001), users(3_000, 3_300_001))
}

/// A power cut at every journal step of three of an `iddb write`'s fast ENDs (27 cases): page 0's erase (journaled
/// sector 1), a middle page (page m, sector 1 + m) and page 0's final write (sector n + 1). The command fails saying
/// what the radio may hold ([`printed`]); after a reboot the radio's own lookup shows one whole state the command
/// allowed, the raw pages are exactly that state (the pages before the cut new, the cut page whole, the rest as they
/// were), nothing outside the database pages changed; a re-run BLOCKs exactly page 0's erase, the pages still
/// missing and page 0 (nothing when the radio already holds the file) and converges; a third finds nothing.
#[test]
fn power_cut_at_every_journal_step_of_the_database_steps_then_a_rerun_converges() {
    let (old, new) = cut_dbs();
    let old_pages = db_pages(&old);
    let pages = db_pages(&new);
    let n = pages.len();
    assert!(
        old_pages.len() < n && n >= 5,
        "{} -> {n} pages",
        old_pages.len()
    );
    assert!((1..n).all(|p| p >= old_pages.len() || pages[p] != old_pages[p]));
    let m = n / 2;
    let mut jobs: Vec<(String, Box<dyn FnOnce() + Send + '_>)> = Vec::new();
    for (nth, name) in [
        (1, "page 0's erase"),
        (1 + m, "a middle page"),
        (n + 1, "page 0's final write"),
    ] {
        for step in JournalStep::ALL {
            let (old, new, old_pages, pages) = (&old, &new, &old_pages, &pages);
            let what = format!("{step:?} in {name}");
            jobs.push((
                what.clone(),
                Box::new(move || {
                    let d = scratch("dbcut");
                    let file = db_file(&d, "new.iddb", pages);
                    let radio = radio_with_db(old_pages);
                    let before = radio.h.flash();
                    radio.h.power_cut_at(Some(PowerCut {
                        step,
                        nth_sector: nth as u32,
                    }));
                    let cut = iwrite(radio.port(quiet), &ireq(&file, &d, false));
                    assert_eq!(cut.code, EXIT_WRITE_FAILED, "{what}\n{}", cut.text());
                    assert!(!radio.h.powered(), "{what}: the cut happened");
                    assert!(
                        !cut.err.contains("nothing was written"),
                        "{what}\n{}",
                        cut.text()
                    );
                    // where the cut landed: the BLOCKs sent (each perhaps more than once), up to the cut one
                    let fr = frames(&radio.h);
                    let mut sent: Vec<u32> = blocks_in(&fr).iter().map(|b| b.addr).collect();
                    sent.dedup();
                    let mut order: Vec<u32> = (0..n).map(page_addr).collect();
                    order.push(page_addr(0));
                    assert_eq!(sent, order[..nth], "{what}: BLOCKs to the cut");
                    assert_eq!(
                        radio.h.fast_requests(COMMIT) as usize,
                        match nth {
                            1 => 0,
                            x if x <= n => 1,
                            _ => 2,
                        },
                        "{what}: the sessions committed"
                    );
                    let said = printed(&cut);
                    radio.h.power_cut_at(None);
                    radio.h.boot();
                    let cut_new = replayed(step);
                    // what the radio holds now, and its pages exactly
                    let (holds, pages_new) = match nth {
                        1 => (if cut_new { Holds::None } else { Holds::Old }, 0),
                        x if x <= n => (Holds::None, x - 2 + usize::from(cut_new)),
                        _ => (if cut_new { Holds::New } else { Holds::None }, n - 1),
                    };
                    assert!(
                        said.contains(&holds),
                        "{what}: the radio holds {holds:?}, the command said {said:?}\n{}",
                        cut.text()
                    );
                    let mut want = before.clone();
                    for p in 1..=pages_new {
                        want[phys(p)..phys(p) + PAGE].copy_from_slice(&pages[p]);
                    }
                    match holds {
                        Holds::Old => {}
                        Holds::None => want[phys(0)..phys(0) + PAGE].fill(0xFF),
                        Holds::New => want[phys(0)..phys(0) + PAGE].copy_from_slice(&pages[0]),
                    }
                    assert!(
                        no_journal(&radio.h.flash()) == no_journal(&want),
                        "{what}: the raw pages are not {holds:?} with {pages_new} pages written"
                    );
                    assert_holds(&radio.h, holds, old, new, &what);
                    // the re-run
                    let mut left: Vec<u32> = Vec::new();
                    if holds != Holds::New {
                        left.push(page_addr(0));
                        left.extend((pages_new + 1..n).map(page_addr));
                        left.push(page_addr(0));
                    }
                    let mark = frames(&radio.h).len();
                    let re = iwrite(radio.port(quiet), &ireq(&file, &d, false));
                    assert_eq!(re.code, 0, "{what}: re-run\n{}", re.text());
                    assert_eq!(
                        blocks_in(&frames(&radio.h)[mark..])
                            .iter()
                            .map(|b| b.addr)
                            .collect::<Vec<_>>(),
                        left,
                        "{what}: the re-run's BLOCKs"
                    );
                    let mut done = before.clone();
                    for (p, b) in pages.iter().enumerate() {
                        done[phys(p)..phys(p) + PAGE].copy_from_slice(b);
                    }
                    assert!(
                        no_journal(&radio.h.flash()) == no_journal(&done),
                        "{what}: not converged"
                    );
                    assert_holds(&radio.h, Holds::New, old, new, &what);
                    let third = iwrite(radio.port(quiet), &ireq(&file, &d, false));
                    assert!(
                        third
                            .out
                            .contains("the radio already holds this database: nothing was sent"),
                        "{what}\n{}",
                        third.text()
                    );
                }),
            ));
        }
    }
    par(jobs);
}

// ============================================================================================================
// lost answers, an overrun gap, the session time-out
// ============================================================================================================

/// Counts of the CODEPLUG ops that show a recovery: BLOCK, END, COMMIT, STATUS.
fn recovery_counts(h: &SimHandle) -> [u32; 4] {
    [BLOCK_OP, END, COMMIT, STATUS].map(|o| h.fast_requests(o))
}

/// One lost answer or dropped frame, and how many more BLOCK, END, COMMIT and STATUS requests than a clean run its
/// recovery takes (dm32-proto fast.rs `write_block`, `commit`).
struct Fault {
    what: &'static str,
    faults: Faults,
    more: [u32; 4],
}

fn lose(op: u8, nth: u32) -> Faults {
    Faults {
        lose_fast_answer: vec![(op, nth)],
        ..Faults::default()
    }
}

fn drop_frame(op: u8, nth: u32) -> Faults {
    Faults {
        drop_fast_frame: vec![(op, nth)],
        ..Faults::default()
    }
}

/// The faults both writes meet. DATA 3 is mid-way through the first window of eight (of the first page or block with
/// a stream); END 2 and BLOCK 2 are those of the second block written.
fn faults() -> Vec<Fault> {
    vec![
        Fault {
            what: "a DATA answer lost mid-window",
            faults: lose(DATA, 3),
            more: [1, 0, 0, 0],
        },
        Fault {
            what: "a DATA frame dropped mid-window (an overrun: a gap)",
            faults: drop_frame(DATA, 3),
            more: [1, 0, 0, 0],
        },
        Fault {
            what: "an END answer lost (the block written)",
            faults: lose(END, 2),
            more: [1, 2, 0, 0],
        },
        Fault {
            what: "a BLOCK answer lost",
            faults: lose(BLOCK_OP, 2),
            more: [1, 0, 0, 0],
        },
        Fault {
            what: "a BLOCK frame dropped",
            faults: drop_frame(BLOCK_OP, 2),
            more: [1, 0, 0, 0],
        },
        Fault {
            what: "a COMMIT answer lost",
            faults: lose(COMMIT, 1),
            more: [0, 0, 1, 1],
        },
    ]
}

/// Each lost answer and overrun gap inside an `iddb write`'s fast sessions converges in the same run: exit 0, the
/// radio's flash exactly the clean run's, and the recovery's requests exactly as the guard's rules say (so the fault
/// is known to have fired and been mended where it struck).
#[test]
fn iddb_lost_answers_and_an_overrun_gap_converge_in_the_same_run() {
    let d = scratch("dblost");
    let pages = db_pages(&users(3_000, 3_300_001));
    let file = db_file(&d, "new.iddb", &pages);
    let clean = radio_with_db(&[]);
    let done = iwrite(clean.port(quiet), &ireq(&file, &d, false));
    assert_eq!(done.code, 0, "{}", done.text());
    let base = recovery_counts(&clean.h);
    assert_eq!(base, [pages.len() as u32 + 1, pages.len() as u32 + 1, 3, 0]);
    assert!(clean.h.fast_requests(DATA) > 8, "a window of eight");
    let mut jobs: Vec<(String, Box<dyn FnOnce() + Send + '_>)> = Vec::new();
    for f in faults() {
        let (file, d, want) = (&file, &d, clean.h.flash());
        jobs.push((
            f.what.into(),
            Box::new(move || {
                let mut cfg = SimConfig::firmware_dm32().with_codeplug(CORPUS);
                cfg.faults = f.faults.clone();
                let radio = Shared::new(cfg);
                let done = iwrite(radio.port(quiet), &ireq(file, d, false));
                assert_eq!(done.code, 0, "{}\n{}", f.what, done.text());
                assert!(done.out.contains("written and verified"), "{}", f.what);
                let got = recovery_counts(&radio.h);
                let wanted: Vec<u32> = base.iter().zip(f.more).map(|(b, m)| b + m).collect();
                assert_eq!(
                    got.to_vec(),
                    wanted,
                    "{}: BLOCK, END, COMMIT, STATUS",
                    f.what
                );
                assert!(
                    no_journal(&radio.h.flash()) == no_journal(&want),
                    "{}: the flash",
                    f.what
                );
            }),
        ));
    }
    par(jobs);
}

/// The F3 edit's file on a typical operator's radio: (scratch dir, file, the file's bytes).
fn f3_file() -> (PathBuf, PathBuf, Vec<u8>) {
    let d = scratch("f3f");
    let radio = Shared::new(radio_cfg());
    let read = d.join("radio.bin");
    read_to(&radio, &read);
    let mut want = std::fs::read(&read).unwrap();
    want[0x37A1..0x37A4].copy_from_slice(&F432775);
    want[0x37A5..0x37A8].copy_from_slice(&F432775);
    let new = d.join("new.bin");
    std::fs::write(&new, &want).unwrap();
    (d, new, want)
}

/// The same faults inside a codeplug write's one session (the three-block edit: END 2 and BLOCK 2 are block 0x8000's)
/// converge in the same run to the clean write's flash, with exactly the recovery's requests.
#[test]
fn codeplug_lost_answers_and_an_overrun_gap_converge_in_the_same_run() {
    let fx = three_fx();
    let reference = three_reference(&fx);
    let base = [3, 3, 1, 0];
    let mut jobs: Vec<(String, Box<dyn FnOnce() + Send + '_>)> = Vec::new();
    for f in faults() {
        let (fx, reference) = (&fx, &reference);
        jobs.push((
            f.what.into(),
            Box::new(move || {
                let d = scratch("cplost");
                let file = d.join("want.bin");
                std::fs::write(&file, &fx.file).unwrap();
                let mut cfg = base_cfg().with_codeplug(&fx.cp);
                cfg.faults = f.faults.clone();
                let radio = Shared::new(cfg);
                let done = write_on(radio.port(quiet), &req(&file, &d, false));
                assert_eq!(done.code, 0, "{}\n{}", f.what, done.text());
                let got = recovery_counts(&radio.h);
                let wanted: Vec<u32> = base.iter().zip(f.more).map(|(b, m)| b + m).collect();
                assert_eq!(
                    got.to_vec(),
                    wanted,
                    "{}: BLOCK, END, COMMIT, STATUS",
                    f.what
                );
                assert!(
                    no_journal(&radio.h.flash()) == no_journal(reference),
                    "{}: the flash",
                    f.what
                );
            }),
        ));
    }
    par(jobs);
}

/// The host pauses past the radio's 10 s session time-out (a sleep) before page 2's BLOCK in an `iddb write`: the
/// BLOCK is refused, the failure names the page and says the session ended and that the radio has no database; the
/// radio then holds page 0 erased and page 1 new, everything else as it was; a re-run BLOCKs page 0's erase, pages 2
/// on and page 0, and converges.
#[test]
fn iddb_session_timeout_mid_write_then_a_rerun_converges() {
    let d = scratch("dbtimeout");
    let (old, new) = cut_dbs();
    let old_pages = db_pages(&old);
    let pages = db_pages(&new);
    let n = pages.len();
    let file = db_file(&d, "new.iddb", &pages);
    let radio = radio_with_db(&old_pages);
    let before = radio.h.flash();
    let mut blocks = 0;
    let done = iwrite(
        radio.port(move |b, h| {
            if op_of(b) == Some(BLOCK_OP) {
                blocks += 1;
                if blocks == 3 {
                    h.advance(11_000);
                }
            }
        }),
        &ireq(&file, &d, false),
    );
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    for w in [
        "the changed pages: page 2: ",
        rf_tui::fast_path::SESSION_ENDED,
        NO_DATABASE_NOW,
    ] {
        assert!(done.err.contains(w), "{w:?}\n{}", done.text());
    }
    assert_eq!(
        recovery_counts(&radio.h)[..3],
        [3, 2, 1],
        "BLOCK, END, COMMIT"
    );
    let mut want = before.clone();
    want[phys(0)..phys(0) + PAGE].fill(0xFF);
    want[phys(1)..phys(1) + PAGE].copy_from_slice(&pages[1]);
    assert!(no_journal(&radio.h.flash()) == no_journal(&want));
    assert_holds(&radio.h, Holds::None, &old, &new, "after the time-out");
    let mark = frames(&radio.h).len();
    let re = iwrite(radio.port(quiet), &ireq(&file, &d, false));
    assert_eq!(re.code, 0, "{}", re.text());
    let mut left = vec![page_addr(0)];
    left.extend((2..n).map(page_addr));
    left.push(page_addr(0));
    assert_eq!(
        blocks_in(&frames(&radio.h)[mark..])
            .iter()
            .map(|b| b.addr)
            .collect::<Vec<_>>(),
        left
    );
    assert_holds(&radio.h, Holds::New, &old, &new, "the re-run");
}

/// The host pauses past the 10 s session time-out after the verify, before the COMMIT, in the F3 write: the radio
/// ended the session itself (a direct session that wrote a block re-reads the codeplug), the COMMIT is refused, and
/// the command says the block was written and verified but the COMMIT failed (exit 4, not a write failure). The radio
/// holds exactly the clean write's flash; a re-run finds nothing to write.
#[test]
fn codeplug_session_timeout_before_the_commit_is_written_and_verified() {
    let (d, file, _) = f3_file();
    let clean = Shared::new(radio_cfg());
    assert_eq!(write_on(clean.port(quiet), &req(&file, &d, false)).code, 0);
    let radio = Shared::new(radio_cfg());
    let done = write_on(
        radio.port(|b, h| {
            if op_of(b) == Some(COMMIT) {
                h.advance(11_000);
            }
        }),
        &req(&file, &d, false),
    );
    assert_eq!(done.code, EXIT_CLOSE_FAILED, "{}", done.text());
    assert!(
        done.err.contains("written and verified, but COMMIT failed"),
        "{}",
        done.text()
    );
    assert_eq!(radio.h.reloads(), 1, "the session end re-read the codeplug");
    assert_eq!(recovery_counts(&radio.h)[..3], [1, 1, 1]);
    assert!(no_journal(&radio.h.flash()) == no_journal(&clean.h.flash()));
    let re = write_on(radio.port(quiet), &req(&file, &d, false));
    assert!(re.out.contains(NOTHING_TO_WRITE), "{}", re.text());
}

// ============================================================================================================
// a radio without the fast protocol; a block it can't frame
// ============================================================================================================

/// F1 and F3 on a radio whose VERSION features lack CPS_FAST: each command says so in one line and takes the X path,
/// with no CODEPLUG request at all; the read gives the fast radio's bytes; the dry run's plan hash is the fast radio's
/// (the same runs, the same radio UID: the hash does not depend on the path); the scripted write sends the six bytes
/// in exactly one `X 2` and leaves exactly the flash the fast path leaves.
#[test]
fn a_radio_without_cps_fast_runs_f1_and_f3_on_the_x_path() {
    let (d, file, want) = f3_file();
    let mut cfg = radio_cfg();
    cfg.version_text = cfg.version_text.replace("CPS_FAST", "NO_FAST");
    assert!(!cfg.version_text.contains("CPS_FAST"));
    let radio = Shared::new(cfg);
    let fast = Shared::new(radio_cfg());
    let note = "note: the radio does not offer the fast protocol (no CPS_FAST in its VERSION features): using the \
                X path";
    // F1
    let (a, b) = (d.join("x.bin"), d.join("fast.bin"));
    let r = read_on(radio.port(quiet), &a, false);
    assert_eq!(r.code, 0, "{}", r.text());
    assert!(r.err.contains(note), "{}", r.text());
    read_to(&fast, &b);
    assert!(std::fs::read(&a).unwrap() == std::fs::read(&b).unwrap());
    // F3: the dry runs' hashes
    let dr = write_on(NotSimPort(radio.port(quiet)), &dry(&file, &d));
    assert_eq!(dr.code, 0, "{}", dr.text());
    assert!(dr.err.contains(note), "{}", dr.text());
    assert!(!dr.out.contains("path: the fast protocol"), "{}", dr.text());
    let df = write_on(NotSimPort(fast.port(quiet)), &dry(&file, &d));
    assert_eq!(hash_of(&dr), hash_of(&df));
    let before = radio.h.flash();
    let w = write_on(
        NotSimPort(radio.port(quiet)),
        &scripted(&file, &d, &hash_of(&dr)),
    );
    assert_eq!(w.code, 0, "{}", w.text());
    assert!(
        w.out.contains("written and verified: 1 sector, 6 bytes"),
        "{}",
        w.text()
    );
    let x2: Vec<Vec<u8>> = frames(&radio.h)
        .into_iter()
        .filter(|q| q.starts_with(&[b'X', 2]))
        .collect();
    let mut frame = vec![0x58, 0x02, 0x00, 0x70, 0x37, 0xA1, 0x00, 0x06];
    frame.extend_from_slice(&want[0x37A1..0x37A7]);
    assert_eq!(x2, vec![frame], "the one X 2");
    for op in 0..=10 {
        assert_eq!(radio.h.fast_requests(op), 0, "CODEPLUG op {op}");
    }
    assert_eq!(
        flash_diff(&before, &radio.h.flash()),
        vec![BASE + 0x37A1, BASE + 0x37A2, BASE + 0x37A5, BASE + 0x37A6]
    );
    let wf = write_on(fast.port(quiet), &req(&file, &d, false));
    assert_eq!(wf.code, 0, "{}", wf.text());
    assert!(no_journal(&radio.h.flash()) == no_journal(&fast.h.flash()));
}

/// A boot text (from tests/fast_cmd.rs's search) that makes block 0x7000 unframable for the fast protocol.
const HAZARD_BOOT_TEXT: &str = "Z019710";

/// A mixed run: a channel (0x3000), the boot text that makes block 0x7000 unframable, and a key (the settings area,
/// 0xE000). The fast session BLOCKs 0x3000 and 0xE000 and COMMITs; then one CPS session writes 0x7000 alone (every
/// `X 1` that sector) and closes with `C 5`; the radio ends exactly as the X path alone leaves it, the live VFO as it
/// was; a fast read equals an X read; a re-run finds nothing to write.
#[test]
fn a_mixed_run_fast_for_the_rest_and_x_for_the_unframable_block() {
    use dm32_codeplug::image::Image;
    use dm32_codeplug::keyring::{Key, KeyAlg};
    use dm32_codeplug::model::decode;
    let d = scratch("mixed");
    let mut cp = hotspot_corpus();
    cp[0x37A1..0x37A4].copy_from_slice(&F432775);
    cp[0x37A5..0x37A8].copy_from_slice(&F432775);
    let mut m = decode(&Image::from_bytes(&cp), Family::Fork);
    m.general.boot_line2 = HAZARD_BOOT_TEXT.into();
    m.add_key(Key::new(KeyAlg::Dmr, 33, 0, &"5ee5".repeat(16)))
        .unwrap();
    let file = d.join("want.bin");
    std::fs::write(&file, m.encode_in_place().unwrap().bytes()).unwrap();
    let radio = Shared::new(radio_cfg());
    let live = radio.h.live_vfo();
    let done = write_on(radio.port(quiet), &req(&file, &d, false));
    assert_eq!(done.code, 0, "{}", done.text());
    assert_eq!(
        plan_sectors(&done.out),
        [0x3000, 0x7000, 0xE000],
        "{}",
        done.text()
    );
    for w in [
        "path: the fast protocol, 2 blocks",
        "then over the X path, after the fast session's COMMIT: 1 sector the fast protocol can't frame (0x07000)",
        "written and verified over the fast protocol: 2 blocks, and 1 sector over the X path",
    ] {
        assert!(done.out.contains(w), "{w:?}\n{}", done.text());
    }
    let fr = frames(&radio.h);
    assert_eq!(
        blocks_in(&fr).iter().map(|b| b.addr).collect::<Vec<_>>(),
        [0x3000, 0xE000]
    );
    let x1 = x1_sectors(&fr);
    assert!(
        !x1.is_empty() && x1.iter().all(|&s| s == 0x70_7000),
        "{x1:x?}"
    );
    let commit = fr.iter().position(|f| op_of(f) == Some(COMMIT)).unwrap();
    let first_x = fr.iter().position(|f| f.first() == Some(&b'X')).unwrap();
    let c5 = fr.iter().rposition(|f| f[..] == [0x43, 0x05]).unwrap();
    assert!(commit < first_x && first_x < c5);
    assert_eq!(radio.h.fast_requests(COMMIT), 1);
    assert!(
        fr[first_x..]
            .iter()
            .all(|f| op_of(f).is_none_or(|o| !WRITE_OPS.contains(&o))),
        "no fast write op after the X session began"
    );
    let x = Shared::new(radio_cfg());
    assert_eq!(write_on(x.port(quiet), &req(&file, &d, true)).code, 0);
    assert!(no_journal(&radio.h.flash()) == no_journal(&x.h.flash()));
    assert_eq!(radio.h.live_vfo(), live);
    assert_eq!(radio.h.kv_kept(), 0);
    let (a, b) = (d.join("a.bin"), d.join("b.bin"));
    assert_eq!(read_on(radio.port(quiet), &a, false).code, 0);
    assert_eq!(read_on(radio.port(quiet), &b, true).code, 0);
    assert!(std::fs::read(&a).unwrap() == std::fs::read(&b).unwrap());
    let re = write_on(radio.port(quiet), &req(&file, &d, false));
    assert!(re.out.contains(NOTHING_TO_WRITE), "{}", re.text());
}

// ============================================================================================================
// timing
// ============================================================================================================

/// Stage 5c F1 (the stage5c real-radio run): a fast codeplug read of 34 blocks, 19 blank by SUMS and 15 READ, took
/// 0.8 s on the radio.
#[test]
fn eta_matches_measured_fast_read() {
    let s = rf_tui::fast_path::read_secs(34, 15);
    assert!((0.5..=1.5).contains(&s), "{s:.2} s (the radio: 0.8 s)");
    // F2: SUMS of 1,153 pages, none read, took 12.7 s
    let s = rf_tui::fast_path::read_secs(1_153, 0);
    assert!(
        (12.7 * 0.85..=12.7 * 1.15).contains(&s),
        "{s:.1} s (the radio: 12.7 s)"
    );
}

/// Stage 5c F3: one block, 440 stream bytes, 0.4 s from BEGIN to COMMIT (the verify's SUMS included). The time a
/// block takes follows its compressed size (the stage 5c review: a flat rate was about twice too quick for real
/// names, which compress less than synthetic text).
#[test]
fn eta_matches_measured_fast_one_block() {
    let s = rf_tui::fast_path::write_secs(1, &[440]);
    assert!((0.2..=1.0).contains(&s), "{s:.2} s (the radio: 0.4 s)");
    // a page of names that compresses to 3 KB: 50 DATA frames, about 0.36 s of 115200-baud wire on its own
    let dense = rf_tui::fast_path::write_secs(1, &[3_000]) - rf_tui::fast_path::write_secs(1, &[]);
    let sparse = rf_tui::fast_path::write_secs(1, &[440]) - rf_tui::fast_path::write_secs(1, &[]);
    assert!(
        dense >= 0.6,
        "{dense:.2} s a dense block (the old flat rate: 0.35 s)"
    );
    assert!(dense - sparse >= 0.25, "{dense:.2} s vs {sparse:.2} s");
    // a blank block (page 0's erase) sends no stream
    let blank = rf_tui::fast_path::write_secs(1, &[0]) - rf_tui::fast_path::write_secs(1, &[]);
    assert!(blank < sparse);
}

/// Stage 5b R3 attempt 3 (the stage5b real-radio run): 433 page writes over the X path, each read back, and the
/// re-read before them, in 1,611 s (about 3.5 s a 4 KB page).
#[test]
fn eta_matches_measured_x_iddb() {
    let s = rf_tui::write::x_iddb_secs(433, 433 * PAGE);
    assert!(
        (1_611.0 * 0.8..=1_611.0 * 1.2).contains(&s),
        "{s:.0} s (the radio: 1,611 s)"
    );
    let per_page = s / 433.0;
    assert!((3.0..=4.0).contains(&per_page), "{per_page:.2} s a page");
}

/// One `iddb write` of `pages` onto an empty radio, measured: (wall seconds, bytes out, bytes in, write calls, the
/// command's `timing` line if any).
fn measured(pages: &[[u8; PAGE]], cps: bool) -> (f64, usize, usize, usize, String) {
    let d = scratch("timing");
    let file = db_file(&d, "db.iddb", pages);
    let radio = radio_with_db(&[]);
    let port = radio.port(quiet);
    let rx = port.rx.clone();
    let started = Instant::now();
    let done = iwrite(port, &ireq(&file, &d, cps));
    let wall = started.elapsed().as_secs_f64();
    assert_eq!(done.code, 0, "{}", done.text());
    let w = radio.h.written();
    let tx: usize = w.iter().map(Vec::len).sum();
    let line = done
        .err
        .lines()
        .find(|l| l.starts_with("timing (fast): "))
        .unwrap_or("")
        .to_string();
    (wall, tx, rx.get(), w.len(), line)
}

/// The sim's measure of a world-sized database (330,000 synthetic users, about a thousand pages) over the fast
/// protocol, and of the X path on a sample of the same records (about 16 pages) scaled to the world's pages (a whole
/// world over the X path on the sim takes as long as on the radio: its 120 ms frame gaps are real time). The sim
/// models neither the wire nor the flash: the wire time is worked out from the bytes at 115200 baud (11.52 bytes a
/// millisecond); flash erase and program time (three journaled sector writes a block on the radio) is in neither
/// figure.
/// Not run by default: `cargo test --release -p rf-tui --test fast_e2e -- --ignored --nocapture`.
#[test]
#[ignore = "slow: about a minute in release; prints the timing summary"]
fn timing_world_iddb_fast_vs_x_on_the_sim() {
    let recs = users(330_000, 1_000_001);
    let pages = db_pages(&recs);
    let n = pages.len();
    let (wall, tx, rx, writes, line) = measured(&pages, false);
    let wire = (tx + rx) as f64 / 11_520.0;
    println!(
        "fast, world ({n} pages, {} records): {wall:.1} s on the sim, {tx} bytes out, {rx} bytes in, {writes} writes; \
         {wire:.0} s on a 115200-baud wire; {line}",
        recs.len()
    );
    // the sample: the first 15 pages' worth of records (about 16 pages with the header and index), both paths
    let per_page = recs.len() / n;
    let sample = db_pages(&recs[..per_page * 15]);
    let k = sample.len();
    let (fw, ftx, frx, fwr, fl) = measured(&sample, false);
    let (xw, xtx, xrx, xwr, _) = measured(&sample, true);
    let (fwire, xwire) = ((ftx + frx) as f64 / 11_520.0, (xtx + xrx) as f64 / 11_520.0);
    println!(
        "sample ({k} pages): fast {fw:.1} s on the sim, {} bytes, {fwr} writes, {fwire:.1} s wire; {fl}",
        ftx + frx
    );
    println!(
        "sample ({k} pages): X {xw:.1} s on the sim (its 120 ms gaps real), {} bytes, {xwr} writes, {xwire:.1} s wire",
        xtx + xrx
    );
    let scale = n as f64 / k as f64;
    println!(
        "world estimate: fast {:.0} s (sim + wire, measured), X {:.0} s (sample scaled x{scale:.1}); flash time not \
         modelled",
        wall + wire,
        (xw + xwire) * scale
    );
}
