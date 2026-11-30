//! `rf-tui codeplug write` against the firmware-faithful sim, through the library entry (`gates::run_write_with`,
//! the code the binary runs, with the sim's radio as the port) and, for what needs no radio, through the binary.
//!
//! Every refusal is checked from the sim's own records: no `X` and no `C 5` reached it, and no backup exists where
//! the gate comes before the backup.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dm32_codeplug::image::{CODEPLUG_SPAN, EDITOR_REGIONS, Image};
use dm32_codeplug::model::decode;
use dm32_proto::cps::CpsTiming;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::Timing;
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimHandle, SimRadio, VfoSettings};
use rf_tui::gates::{
    DONT_TOUCH, EXIT_NOT_CONFIRMED, EXIT_REFUSED, EXIT_USAGE, NOTHING_TO_WRITE, Simulated,
    WriteEnv, WriteRequest, WriteWhat, run_write_with,
};
use rf_tui::safe_write::CommitOps;
use rf_tui::write::Pacing;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
/// Channel 1's frequencies (bank 0 at 0x3790): RX at 0x37A0, TX at 0x37A4, BCD little-endian.
const F438600: [u8; 3] = [0x00, 0x86, 0x43];
const F432775: [u8; 3] = [0x75, 0x27, 0x43];

fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-wr-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The corpus with channel 1 at `f` (RX and TX).
fn corpus_at(f: [u8; 3]) -> Vec<u8> {
    let mut b = CORPUS.to_vec();
    b[0x37A1..0x37A4].copy_from_slice(&f);
    b[0x37A5..0x37A8].copy_from_slice(&f);
    b
}

/// A radio set up like the real one: the corpus with channel 1 at 438.600, and a VFO set.
fn radio_cfg() -> SimConfig {
    SimConfig::firmware_dm32()
        .with_codeplug(&corpus_at(F438600))
        .with_vfo(VfoSettings {
            rx_hz: 145_500_000,
            tx_hz: 145_500_000,
            ..VfoSettings::default()
        })
}

fn file(dir: &Path, bytes: &[u8]) -> PathBuf {
    let p = dir.join("new.bin");
    std::fs::write(&p, bytes).unwrap();
    p
}

fn env() -> WriteEnv<'static> {
    WriteEnv {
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
        backup_dir: None,
    }
}

fn req(what: WriteWhat, backup: &Path) -> WriteRequest {
    WriteRequest {
        what,
        keep_identity: false,
        backup: Some(backup.to_path_buf()),
        dry_run: false,
        yes: true,
        allow_scripted: false,
    }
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

/// Runs the command over `t` with `answer` typed at the prompt.
fn run_on<T: Transport + Simulated>(t: T, r: &WriteRequest, answer: &str) -> Done {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let mut confirm = Cursor::new(answer.as_bytes().to_vec());
    let code = run_write_with(
        move |_| Ok(ReadOnlyGuard::new(t)),
        "sim",
        r,
        &mut env(),
        &mut confirm,
        &mut o,
        &mut e,
    );
    Done {
        code,
        out: String::from_utf8(o).unwrap(),
        err: String::from_utf8(e).unwrap(),
    }
}

fn run(cfg: SimConfig, r: &WriteRequest) -> (Done, SimHandle) {
    let radio = SimRadio::new(cfg);
    let h = radio.handle();
    (run_on(radio, r, ""), h)
}

/// Write requests (`X` or `C 5`) that reached the radio, as written.
fn writes(h: &SimHandle) -> usize {
    h.written()
        .iter()
        .filter(|w| w.first() == Some(&b'X') || w.starts_with(&[0x43, 0x05]))
        .count()
}

fn assert_nothing_sent(d: &Done, h: &SimHandle) {
    assert_eq!(writes(h), 0, "{}", d.text());
    assert_eq!(h.x_requests(), 0, "{}", d.text());
}

/// What a fresh read of the radio gives now: the editor regions with the live VFO A overlaid, 0xFF elsewhere.
fn fresh(h: &SimHandle) -> Vec<u8> {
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

fn diff(a: &[u8], b: &[u8]) -> Vec<usize> {
    a.iter()
        .zip(b)
        .enumerate()
        .filter(|(_, (x, y))| x != y)
        .map(|(i, _)| i)
        .collect()
}

/// The radio's codeplug as stored, without the journal's two sectors (physical 0x719000..0x71B000), which every
/// rewrite changes.
fn no_journal(img: &[u8]) -> Vec<u8> {
    let mut f = img.to_vec();
    f[0x1_9000..0x1_B000].fill(0);
    f
}

/// A transport over the sim that calls `f(n, handle)` before the radio sees its nth INFO_CHIP (chip UID) request:
/// the cable's other end changes.
struct Swap<F: FnMut(u32, &SimHandle)> {
    inner: SimRadio,
    h: SimHandle,
    n: u32,
    f: F,
}

impl<F: FnMut(u32, &SimHandle)> Swap<F> {
    fn new(cfg: SimConfig, f: F) -> (Self, SimHandle) {
        let inner = SimRadio::new(cfg);
        let h = inner.handle();
        (
            Self {
                inner,
                h: h.clone(),
                n: 0,
                f,
            },
            h,
        )
    }
}

impl<F: FnMut(u32, &SimHandle)> Transport for Swap<F> {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        if b.len() > 3 && b[..3] == [0xA5, 0x5A, 0x0B] {
            self.n += 1;
            (self.f)(self.n, &self.h);
        }
        self.inner.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}

impl<F: FnMut(u32, &SimHandle)> Simulated for Swap<F> {
    const SIMULATED: bool = true;
}

/// The sim's radio, claiming to be a real port: what `--yes` must refuse.
struct NotSim(SimRadio);

impl Transport for NotSim {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.0.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.0.read(buf, timeout)
    }
}

impl Simulated for NotSim {
    const SIMULATED: bool = false;
}

fn hotspot_file(d: &Path) -> PathBuf {
    file(d, &corpus_at(F432775))
}

// --- the write, the dry run and the confirmation ---

#[test]
fn a_dry_run_runs_every_gate_saves_the_backup_and_sends_no_x() {
    let d = scratch("dry");
    let backup = d.join("backup.bin");
    let mut r = req(WriteWhat::File(hotspot_file(&d)), &backup);
    r.dry_run = true;
    let (done, h) = run(radio_cfg(), &r);
    assert_eq!(done.code, 0, "{}", done.text());
    assert_nothing_sent(&done, &h);
    // reads only: every request the radio handled is an R or a debug-link frame
    assert!(
        h.log()
            .iter()
            .all(|q| q.first() == Some(&b'R') || q.first() == Some(&0xA5) || q.is_empty())
    );
    assert_eq!(
        std::fs::read(&backup).unwrap(),
        fresh(&h),
        "the backup is the fresh read"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&backup).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    for want in [
        "plan: 1 sector, 6 bytes, 1 run",
        "  sector 0x03000: 0x037A1 +6",
        "estimated time: about 0.9 s",
        "key changes: none",
        DONT_TOUCH,
        "dry run: nothing was sent",
    ] {
        assert!(
            done.out.contains(want),
            "{want:?} missing:\n{}",
            done.text()
        );
    }
}

#[test]
fn no_typed_answer_is_a_dry_run() {
    let d = scratch("noanswer");
    let backup = d.join("backup.bin");
    let mut r = req(WriteWhat::File(hotspot_file(&d)), &backup);
    r.yes = false;
    for answer in ["", "\n"] {
        let backup = d.join(format!("b{}.bin", answer.len()));
        r.backup = Some(backup.clone());
        let radio = SimRadio::new(radio_cfg());
        let h = radio.handle();
        let done = run_on(radio, &r, answer);
        assert_eq!(done.code, 0, "{}", done.text());
        assert!(
            done.err.contains("Type 1 (the number of sectors)"),
            "{}",
            done.text()
        );
        assert!(done.out.contains("nothing was sent"), "{}", done.text());
        assert_nothing_sent(&done, &h);
        assert!(backup.exists());
    }
}

#[test]
fn a_wrong_typed_answer_refuses_with_5_and_sends_nothing() {
    let d = scratch("wrong");
    let mut r = req(WriteWhat::File(hotspot_file(&d)), &d.join("backup.bin"));
    r.yes = false;
    for answer in ["2\n", "yes\n", "01\n"] {
        r.backup = Some(d.join(format!("b-{}.bin", answer.trim())));
        let radio = SimRadio::new(radio_cfg());
        let h = radio.handle();
        let done = run_on(radio, &r, answer);
        assert_eq!(done.code, EXIT_NOT_CONFIRMED, "{answer:?}\n{}", done.text());
        assert_nothing_sent(&done, &h);
    }
}

#[test]
fn the_typed_sector_count_writes_and_verifies() {
    let d = scratch("typed");
    let mut r = req(WriteWhat::File(hotspot_file(&d)), &d.join("backup.bin"));
    r.yes = false;
    let radio = SimRadio::new(radio_cfg());
    let h = radio.handle();
    let done = run_on(radio, &r, "1\n");
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains("written and verified: 1 sector, 6 bytes"),
        "{}",
        done.text()
    );
    assert_eq!(
        &h.image()[0x37A1..0x37A7],
        &[0x75, 0x27, 0x43, 0x00, 0x75, 0x27]
    );
    assert_eq!(h.reloads(), 1, "C 5 sent once, after the verify");
}

/// `codeplug read` from a sim of `cfg` into `path`.
fn read_to(cfg: SimConfig, path: &Path) {
    use rf_tui::codeplug_cmd::run_read_with;
    let reader = SimRadio::new(cfg);
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_read_with(
        move |_| Ok(Box::new(reader) as Box<dyn Transport>),
        "sim",
        path,
        CpsTiming::fast(),
        &CommitOps::real(),
        &mut o,
        &mut e,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&e));
}

/// `export-csv` of `img` to `dir/csv`, `edit` of channels.csv, `import-csv` into `out`.
fn csv_round_trip(img: &Path, dir: &Path, out: &Path, edit: impl FnOnce(String) -> String) {
    use rf_tui::codeplug_cmd::{Source, run_export_csv_with, run_import_csv_with};
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let csv = dir.join("csv");
    assert_eq!(
        run_export_csv_with(Source::File(img.to_path_buf()), &csv, &mut o, &mut e),
        0
    );
    let text = std::fs::read_to_string(csv.join("channels.csv")).unwrap();
    std::fs::write(csv.join("channels.csv"), edit(text)).unwrap();
    let code = run_import_csv_with(
        img,
        &[csv],
        out,
        false,
        false,
        &CommitOps::real(),
        &mut o,
        &mut e,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&e));
}

/// The real rung C, on the sim: the radio's channel 1 at 438.600, read, exported to CSV, edited to 432.775,
/// imported, and written with `--yes`. The plan is one 6-byte run at record+0x11, the verify passes, and a read
/// afterwards differs from the backup at those six bytes only.
///
/// The radio holds a codeplug that is a fixed point of a CSV round trip, as a codeplug the CSV path made is: the raw
/// corpus is not (it has a channel of a mode the editor does not know, whose tag the import drops, as the web app's
/// does), and that would add a settings-area run that has nothing to do with the edit.
#[test]
fn the_hotspot_edit_from_csv_to_radio() {
    let d = scratch("hotspot");
    let raw = d.join("raw.bin");
    std::fs::write(&raw, corpus_at(F438600)).unwrap();
    let settled = d.join("settled.bin");
    csv_round_trip(&raw, &d.join("settle"), &settled, |t| t);
    let cfg = radio_cfg().with_codeplug(&std::fs::read(&settled).unwrap());

    let read = d.join("radio.bin");
    read_to(cfg.clone(), &read);
    let new = d.join("new.bin");
    csv_round_trip(&read, &d.join("edit"), &new, |text| {
        let edited = text.replacen(
            "1,Simplex 1,FM,438.600,438.600,",
            "1,Simplex 1,FM,432.775,432.775,",
            1,
        );
        assert_ne!(text, edited, "channel 1 is at 438.600");
        edited
    });
    let backup = d.join("backup.bin");
    let (done, h) = run(cfg, &req(WriteWhat::File(new), &backup));
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains("plan: 1 sector, 6 bytes, 1 run"),
        "{}",
        done.text()
    );
    assert!(
        done.out.contains("  sector 0x03000: 0x037A1 +6"),
        "{}",
        done.text()
    );
    assert!(done.out.contains("written and verified"), "{}", done.text());
    // record + 0x11: channel 1's record is at 0x3790
    let after = fresh(&h);
    let before = std::fs::read(&backup).unwrap();
    assert_eq!(
        before,
        std::fs::read(&read).unwrap(),
        "the backup is the radio as read"
    );
    // 438.600 -> 432.775: `00 86 43` -> `75 27 43`, so the run's bytes 2 and 3 (`43 00`) are written unchanged
    assert_eq!(diff(&before, &after), vec![0x37A1, 0x37A2, 0x37A5, 0x37A6]);
    assert_eq!(
        &after[0x37A1..0x37A7],
        &[0x75, 0x27, 0x43, 0x00, 0x75, 0x27]
    );
    assert_eq!(h.vfo_settings_writes(), 0);
}

#[test]
fn a_failed_write_says_the_radio_loads_what_it_holds() {
    let d = scratch("fails");
    let mut cfg = radio_cfg();
    // the first X 1's reply is lost: the retry's X 1 is refused (the sector was pending), the write stops
    cfg.faults.lose_reply_on_x = Some(1);
    let (done, h) = run(
        cfg,
        &req(WriteWhat::File(hotspot_file(&d)), &d.join("backup.bin")),
    );
    assert_eq!(
        done.code,
        rf_tui::gates::EXIT_WRITE_FAILED,
        "{}",
        done.text()
    );
    assert!(
        done.err.contains(rf_tui::gates::AFTER_FAILURE),
        "{}",
        done.text()
    );
    assert!(!done.err.contains("unchanged"), "{}", done.text());
    assert_eq!(h.reloads(), 0, "no C 5 after a failed write");
}

// --- gate 1: encode_checked ---

#[test]
fn gate_1_validation_errors_refuse_before_any_backup() {
    use dm32_codeplug::keyring::{Key, KeyAlg};
    let d = scratch("g1");
    // two keys of one algorithm and ID: an error-level key_duplicate
    let mut cp = decode(&Image::from_bytes(&corpus_at(F432775)));
    let hexkey = "11".repeat(32);
    cp.add_key(Key::new(KeyAlg::Dmr, 7, 0, &hexkey)).unwrap();
    cp.add_key(Key::new(KeyAlg::Dmr, 7, 0, &hexkey)).unwrap();
    let bytes = cp.encode_in_place().unwrap();
    let backup = d.join("backup.bin");
    let (done, h) = run(
        radio_cfg(),
        &req(WriteWhat::File(file(&d, bytes.bytes())), &backup),
    );
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(done.out.contains("key_duplicate"), "{}", done.text());
    assert!(done.err.contains("nothing was sent"), "{}", done.text());
    assert_nothing_sent(&done, &h);
    assert!(!backup.exists());
}

#[test]
fn gate_1_a_file_that_is_not_a_codeplug_image_never_opens_the_port() {
    let d = scratch("g1size");
    let backup = d.join("backup.bin");
    let (done, h) = run(
        radio_cfg(),
        &req(WriteWhat::File(file(&d, &CORPUS[..0x1_0000])), &backup),
    );
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err.contains("not a full codeplug image"),
        "{}",
        done.text()
    );
    assert!(h.written().is_empty(), "the port was not used");
    assert!(!backup.exists());
}

// --- gate 2: identify ---

fn refused(cfg: SimConfig, words: &str) {
    let d = scratch("refused");
    let backup = d.join("backup.bin");
    let (done, h) = run(cfg, &req(WriteWhat::File(hotspot_file(&d)), &backup));
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err.contains(words),
        "{words:?} missing:\n{}",
        done.text()
    );
    assert!(
        done.err.contains("nothing was sent to the radio"),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);
    assert!(!backup.exists(), "{}", done.text());
}

#[test]
fn gate_2_a_board_not_in_the_dm32_list_refuses() {
    let mut cfg = radio_cfg();
    cfg.version_text = cfg.version_text.replace("board=DM-32UV", "board=UV-K5");
    refused(cfg, "reports itself as UV-K5");
}

#[test]
fn gate_2_a_closed_programming_lock_refuses() {
    let mut cfg = radio_cfg();
    cfg.version_text.push_str("programming_locked=1\n");
    refused(cfg, "Programming is locked");
}

#[test]
fn gate_2_firmware_this_build_does_not_know_refuses() {
    let mut cfg = radio_cfg();
    cfg.version_text = cfg.version_text.replace("git=144fc773", "git=0badc0de");
    refused(cfg, "does not know");
}

#[test]
fn gate_2_a_radio_without_the_debug_link_refuses() {
    let mut cfg = radio_cfg();
    cfg.debug_link = false;
    refused(cfg, "CPS shim");
}

// --- gate 3: storage ---

#[test]
fn gate_3_a_foreign_storage_region_refuses_in_the_web_apps_words() {
    refused(
        radio_cfg().foreign_region(),
        "still holds data from its original firmware",
    );
}

#[test]
fn gate_3_no_flash_map_refuses_in_the_web_apps_words() {
    refused(
        radio_cfg().no_flash_map(),
        "memory chip is smaller than RadioFoundry needs",
    );
}

#[test]
fn gate_3_a_codeplug_base_other_than_0x700000_refuses() {
    let mut cfg = radio_cfg();
    if let Some(m) = &mut cfg.flash_map {
        m.openfw_eeprom = 0x80_0000;
    }
    refused(cfg, "keeps its codeplug at 0x800000");
}

// --- gate 4: chip UID and the fresh read ---

#[test]
fn gate_4_a_failed_read_refuses() {
    let mut cfg = radio_cfg();
    cfg.faults.refuse_area1_from = Some(0x70_9000);
    refused(cfg, "the read failed at");
}

#[test]
fn gate_4_a_uid_change_during_the_read_forces_a_re_read() {
    let d = scratch("uid");
    let backup = d.join("backup.bin");
    // between the first UID and the second, another radio is on the cable: one that already holds the new channel
    let (t, h) = Swap::new(radio_cfg(), |n, h| {
        if n == 2 {
            h.configure(|c| c.uid = [0xAAAA_AAAA, 0xBBBB_BBBB, 0xCCCC_CCCC]);
            h.poke(0x70_37A1, &[0x75, 0x27, 0x43, 0x00, 0x75, 0x27]);
        }
    });
    let reads_before = h.log().iter().filter(|q| q.first() == Some(&b'R')).count();
    assert_eq!(reads_before, 0);
    let done = run_on(t, &req(WriteWhat::File(hotspot_file(&d)), &backup), "");
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.err.contains("reading again"), "{}", done.text());
    // the plan was made against the second radio, which holds the file already
    assert!(done.out.contains(NOTHING_TO_WRITE), "{}", done.text());
    assert_nothing_sent(&done, &h);
    let r1 = h
        .log()
        .iter()
        .filter(|q| q.first() == Some(&b'R') && q.get(1) == Some(&1))
        .count();
    assert!(
        r1 >= 2 * 30,
        "two full reads of the editor regions: {r1} R 1 requests"
    );
}

#[test]
fn gate_4_a_uid_that_keeps_changing_refuses() {
    let d = scratch("uid2");
    let backup = d.join("backup.bin");
    let (t, h) = Swap::new(radio_cfg(), |n, h| {
        h.configure(|c| c.uid = [n, n, n]);
    });
    let done = run_on(t, &req(WriteWhat::File(hotspot_file(&d)), &backup), "");
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(done.err.contains("changed again"), "{}", done.text());
    assert_nothing_sent(&done, &h);
    assert!(!backup.exists());
}

#[test]
fn gate_8_a_radio_swapped_at_the_prompt_refuses() {
    let d = scratch("uid3");
    let backup = d.join("backup.bin");
    // UIDs 1 and 2 bracket the read; the third is read after the confirmation
    let (t, h) = Swap::new(radio_cfg(), |n, h| {
        if n == 3 {
            h.configure(|c| c.uid = [9, 9, 9]);
        }
    });
    let done = run_on(t, &req(WriteWhat::File(hotspot_file(&d)), &backup), "");
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err.contains("a different radio is on the cable"),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);
    assert!(backup.exists(), "the backup came before the confirmation");
}

// --- gate 5: the settings area ---

const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

#[test]
fn gate_5_a_newer_radio_area_with_channel_modes_to_write_refuses() {
    let mut radio = MODES.to_vec();
    radio[0xE000 + 4] = 2; // the area's version: newer than this build's
    let d = scratch("g5");
    let backup = d.join("backup.bin");
    let cfg = SimConfig::firmware_dm32().with_codeplug(&radio);
    let (done, h) = run(cfg, &req(WriteWhat::File(file(&d, MODES)), &backup));
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err.contains("cannot write channel modes safely"),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);
    assert!(!backup.exists());
}

#[test]
fn gate_5_a_bad_radio_area_being_replaced_is_warned_about() {
    let mut radio = corpus_at(F438600);
    // the area's CRC no longer matches: Bad
    radio[0xE000 + 8] ^= 0xFF;
    assert_eq!(
        decode(&Image::from_bytes(&radio)).kv_state(),
        dm32_codeplug::kv::AreaState::Bad
    );
    let d = scratch("g5bad");
    let mut r = req(WriteWhat::File(hotspot_file(&d)), &d.join("backup.bin"));
    r.dry_run = true;
    let (done, h) = run(SimConfig::firmware_dm32().with_codeplug(&radio), &r);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains(rf_tui::gates::BAD_AREA_WARNING),
        "{}",
        done.text()
    );
    assert!(done.out.contains("sector 0x0E000"), "{}", done.text());
    assert_nothing_sent(&done, &h);
}

// --- gate 6: the plan ---

#[test]
fn gate_6_an_empty_plan_sends_nothing_not_even_c5() {
    let d = scratch("empty");
    let backup = d.join("backup.bin");
    let (done, h) = run(
        radio_cfg(),
        &req(WriteWhat::File(file(&d, &corpus_at(F438600))), &backup),
    );
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains("the radio already holds this codeplug"),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);
    assert_eq!(h.reloads(), 0);
    assert!(!backup.exists(), "nothing to write: no backup needed");
}

#[test]
fn gate_6_a_plan_that_cannot_be_framed_refuses_before_the_backup() {
    // X 1's pair `58 01` in the data at 0x5800 forces a frame to start at 0x5801, whose address bytes are `58 01`
    let mut want = corpus_at(F438600);
    want[0x5800] = 0x58;
    want[0x5801] = 0x01;
    let round = decode(&Image::from_bytes(&want)).encode_in_place().unwrap();
    assert_eq!(
        &round.bytes()[0x5800..0x5802],
        &[0x58, 0x01],
        "the bytes survive the encoder"
    );
    let d = scratch("g6");
    let backup = d.join("backup.bin");
    let (done, h) = run(radio_cfg(), &req(WriteWhat::File(file(&d, &want)), &backup));
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(done.err.contains("can't be sent safely"), "{}", done.text());
    assert_nothing_sent(&done, &h);
    assert!(!backup.exists());
}

/// The file's VFO bytes are never written: *have*'s live VFO window goes with every write of sector 0x7000, so the
/// commit leaves the live VFO as it was.
#[test]
fn gate_6_the_live_vfo_window_rides_with_sector_0x7000() {
    let d = scratch("vfo");
    let cfg = radio_cfg();
    let radio = SimRadio::new(cfg);
    let h = radio.handle();
    let live = h.live_vfo().expect("the radio has a VFO set");
    let have = fresh(&h);
    // the file: the stored bytes (not the live VFO) in the window, and boot text line 1 changed in sector 0x7000
    let mut want = corpus_at(F438600);
    assert_ne!(
        &want[0x7590..0x7590 + 56],
        &live[..],
        "the file's window differs from the live VFO"
    );
    assert_eq!(want[0x7540], b'Z');
    want[0x7540] = b'Q';
    let done = run_on(
        radio,
        &req(WriteWhat::File(file(&d, &want)), &d.join("backup.bin")),
        "",
    );
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains("0x07590 +112"),
        "the window is a run: {}",
        done.text()
    );
    assert!(done.out.contains("written and verified"), "{}", done.text());
    assert_eq!(h.vfo_settings_writes(), 0, "the live VFO was not changed");
    assert_eq!(h.live_vfo().unwrap(), live);
    let after = fresh(&h);
    assert_eq!(&after[0x7590..0x7600], &have[0x7590..0x7600]);
    assert_eq!(after[0x7540], b'Q');
}

// --- gate 7: the backup ---

#[test]
fn gate_7_a_backup_that_cannot_be_saved_sends_nothing() {
    let d = scratch("g7");
    let ro = d.join("ro");
    std::fs::create_dir(&ro).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o500)).unwrap();
    }
    let backup = ro.join("backup.bin");
    let (done, h) = run(
        radio_cfg(),
        &req(WriteWhat::File(hotspot_file(&d)), &backup),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err.contains("cannot create the backup"),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);
    assert!(!backup.exists());
}

#[test]
fn gate_7_an_existing_backup_is_never_overwritten_and_nothing_is_read() {
    let d = scratch("g7x");
    let backup = d.join("backup.bin");
    std::fs::write(&backup, b"keep me").unwrap();
    let (done, h) = run(
        radio_cfg(),
        &req(WriteWhat::File(hotspot_file(&d)), &backup),
    );
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err.contains("refusing to overwrite"),
        "{}",
        done.text()
    );
    assert!(h.written().is_empty(), "checked before the port was used");
    assert_eq!(std::fs::read(&backup).unwrap(), b"keep me");
}

// --- --yes ---

#[test]
fn yes_is_refused_on_a_port_that_is_not_the_sim() {
    let d = scratch("yes");
    let backup = d.join("backup.bin");
    let radio = SimRadio::new(radio_cfg());
    let h = radio.handle();
    let done = run_on(
        NotSim(radio),
        &req(WriteWhat::File(hotspot_file(&d)), &backup),
        "",
    );
    assert_eq!(done.code, EXIT_USAGE, "{}", done.text());
    assert!(
        done.err.contains("DM32_ALLOW_SCRIPTED_WRITE=1"),
        "{}",
        done.text()
    );
    assert!(h.written().is_empty(), "refused before the port was used");
    assert!(!backup.exists());
    // with the variable set, it goes on (here to an empty plan)
    let mut r = req(WriteWhat::File(file(&d, &corpus_at(F438600))), &backup);
    r.allow_scripted = true;
    let done = run_on(NotSim(SimRadio::new(radio_cfg())), &r, "");
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.out.contains(NOTHING_TO_WRITE));
}

fn bin(args: &[&str]) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_rf-tui"))
        .args(args)
        .env_remove("DM32_ALLOW_SCRIPTED_WRITE")
        .output()
        .unwrap();
    (
        o.status.code().unwrap(),
        String::from_utf8(o.stdout).unwrap(),
        String::from_utf8(o.stderr).unwrap(),
    )
}

#[test]
fn the_binary_refuses_yes_on_a_real_port_before_opening_it() {
    let d = scratch("bin");
    let f = hotspot_file(&d);
    let backup = d.join("b.bin");
    let (code, _, err) = bin(&[
        "codeplug",
        "write",
        "--port",
        "/nonexistent/port",
        "--file",
        f.to_str().unwrap(),
        "--backup",
        backup.to_str().unwrap(),
        "--yes",
    ]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("DM32_ALLOW_SCRIPTED_WRITE=1"), "{err}");
    assert!(
        !err.contains("no such port"),
        "refused before the port: {err}"
    );
}

#[test]
fn the_binary_without_a_terminal_is_a_dry_run_that_fails_only_at_the_port() {
    // no terminal, no --yes: the port is the first thing that fails (exit 3), never a write
    let d = scratch("bin2");
    let f = hotspot_file(&d);
    let backup = d.join("b.bin");
    let (code, _, err) = bin(&[
        "codeplug",
        "write",
        "--port",
        "/nonexistent/port",
        "--file",
        f.to_str().unwrap(),
        "--backup",
        backup.to_str().unwrap(),
    ]);
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("no such port"), "{err}");
}

#[test]
fn write_help_documents_the_exit_codes_and_hides_touch() {
    let (code, out, _) = bin(&["codeplug", "write", "--help"]);
    assert_eq!(code, 0);
    for want in [
        "Exit codes:",
        "  5  the typed answer",
        "  6  the write or its read-back verify failed",
        "--dry-run",
        "--yes",
        "DM32_ALLOW_SCRIPTED_WRITE=1",
    ] {
        assert!(out.contains(want), "{want:?} missing:\n{out}");
    }
    assert!(!out.contains("--touch"), "--touch is hidden:\n{out}");
    let (_, out, _) = bin(&["codeplug", "--help"]);
    assert!(out.contains("write has its own codes"), "{out}");
}

// --- --touch ---

/// Rung B on the sim: an identical rewrite of sector 0x3000 is one more identical-sector skip and one more commit, and
/// leaves the image as it was.
#[test]
fn touch_rewrites_one_sector_as_it_is() {
    let d = scratch("touch");
    let radio = SimRadio::new(radio_cfg());
    let h = radio.handle();
    let before = no_journal(&h.image());
    let backup = d.join("backup.bin");
    let done = run_on(radio, &req(WriteWhat::Touch(0x3000), &backup), "");
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out
            .contains("storage.sector_skips 0 -> 1 (+1), cps.commits 0 -> 1 (+1)"),
        "{}",
        done.text()
    );
    assert!(!done.out.contains("note:"), "{}", done.text());
    assert_eq!(h.sector_skips(), 1);
    assert_eq!(h.commits(), 1);
    assert_eq!(no_journal(&h.image()), before, "the image is unchanged");
    // X 1 and X 3 of the one sector, no X 2, then C 5
    let xs: Vec<Vec<u8>> = h
        .log()
        .into_iter()
        .filter(|q| q.first() == Some(&b'X') || q.starts_with(&[0x43, 0x05]))
        .collect();
    assert_eq!(
        xs,
        vec![
            vec![0x58, 0x01, 0x00, 0x07, 0x03],
            vec![0x58, 0x03],
            vec![0x43, 0x05]
        ]
    );
    assert!(backup.exists());
}

#[test]
fn touch_refuses_the_special_sectors_before_the_port() {
    for s in [0x6000, 0x7000, 0xE000, 0x21000, 0x3001] {
        let d = scratch("touchno");
        let (done, h) = run(
            radio_cfg(),
            &req(WriteWhat::Touch(s), &d.join("backup.bin")),
        );
        assert_eq!(done.code, EXIT_REFUSED, "0x{s:X}: {}", done.text());
        assert!(h.written().is_empty(), "0x{s:X}");
    }
}
