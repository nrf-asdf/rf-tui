//! `rf-tui codeplug write` against the firmware-faithful sim, through the library entry (`gates::run_write_with`,
//! the code the binary runs, with the sim's radio as the port) and, for what needs no radio, through the binary.
//!
//! Every refusal is checked from the sim's own records: no `X` and no `C 5` reached it, and no backup exists where
//! the gate comes before the backup.

#[path = "common/bin.rs"]
mod isolated;
use dm32_codeplug::Family;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dm32_codeplug::image::{CODEPLUG_SPAN, EDITOR_REGIONS, Image};
use dm32_codeplug::model::decode;
use dm32_proto::cps::CpsTiming;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::Timing;
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimHandle, SimRadio, VfoSettings};
use rf_tui::gates::{
    DONT_TOUCH, EXIT_NOT_CONFIRMED, EXIT_REFUSED, EXIT_USAGE, NOTHING_TO_WRITE, WriteEnv,
    WriteRequest, WriteWhat, run_write_with,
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
        data_dir: None,
        keep_awake: Box::new(|_| Box::new(())),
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
        expect_plan: None,
        replace_keys: false,
        // these are the stage 4 X path's tests: tests/fast_cmd.rs has the fast path's
        cps: true,
        family: None,
        accept_clear_transmit: false,
        clear_by_typing: false,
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
fn run_on<T: Transport + rf_tui::gates::Simulated>(
    t: T,
    r: &WriteRequest,
    answer: &str,
) -> Done {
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

#[path = "common/sim_ports.rs"]
mod sim_ports;
use sim_ports::{NotSim, Swap, on_uid};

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
        assert!(done.err.contains("Type `write 1`"), "{}", done.text());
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
    for answer in ["1\n", "write 2\n", "yes\n", "write\n"] {
        r.backup = Some(d.join(format!("b-{}.bin", answer.trim().replace(' ', "_"))));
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
    let done = run_on(radio, &r, "write 1\n");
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
        false,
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
        run_export_csv_with(Source::File(img.to_path_buf()), &csv, None, &mut o, &mut e),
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
        None,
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
    // the X 3's reply is lost, and so is the retry's: both commits may have been taken, so nothing is claimed about
    // what the radio holds
    cfg.faults.lose_reply_on_x = Some(3);
    cfg.faults.lose_replies_on_x = vec![6];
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
    assert!(
        !done
            .err
            .contains(rf_tui::gates::NOTHING_COMMITTED),
        "{}",
        done.text()
    );
    assert_eq!(h.reloads(), 0, "no C 5 after a failed write");
}

/// A lost X 1 reply: the radio still holds the sector, the retry's X 1 is refused, and sent again, taken: the write
/// converges with exact X sequence and notes.
#[test]
fn a_lost_x1_reply_converges_through_the_refused_x1_retry() {
    let d = scratch("x1lost");
    let mut cfg = radio_cfg();
    cfg.faults.lose_reply_on_x = Some(1);
    let (done, h) = run(
        cfg,
        &req(WriteWhat::File(hotspot_file(&d)), &d.join("backup.bin")),
    );
    assert_eq!(done.code, 0, "{}", done.text());
    assert_eq!(x_counts(&h), (3, 1, 1), "{}", done.text());
    assert!(
        done.err
            .contains("the radio refused X 1 for sector 0x03000; retrying (1/2)"),
        "{}",
        done.text()
    );
    assert_eq!(done.err.matches("retrying (").count(), 1);
    assert_eq!(h.commits(), 1);
    assert_eq!(h.reloads(), 1);
}

/// A lost X 1 reply, then the retry's X 1 refused on all three tries: the write stopped at X 1 on both attempts, so
/// nothing was committed, and the message says so.
#[test]
fn a_write_stopped_at_its_first_x1_says_nothing_was_committed() {
    let d = scratch("x1");
    let mut cfg = radio_cfg();
    cfg.faults.lose_reply_on_x = Some(1);
    cfg.faults.refuse_xs = vec![2, 3, 4];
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
        done.err
            .contains(rf_tui::gates::NOTHING_COMMITTED),
        "{}",
        done.text()
    );
    assert_eq!(x_counts(&h), (4, 0, 0), "{}", done.text());
    assert_eq!(h.commits(), 0);
}

/// `X 1` requests that reached the radio, and the `X 2` / `X 3` ones.
fn x_counts(h: &SimHandle) -> (usize, usize, usize) {
    let w = h.written();
    let n = |b: u8| {
        w.iter()
            .filter(|w| w.first() == Some(&b'X') && w.get(1) == Some(&b))
            .count()
    };
    (n(1), n(2), n(3))
}

/// A refused `X 1` (the radio's shared 4 KB buffer taken for a moment) is sent again after 250 ms, up to twice: one
/// or two refusals in a row, and the write converges, each retry noted.
#[test]
fn a_refused_x1_is_retried_and_the_write_converges() {
    for k in [1u32, 2] {
        let d = scratch("x1retry");
        let mut cfg = radio_cfg();
        cfg.faults.refuse_next_x1 = k;
        let (done, h) = run(
            cfg,
            &req(WriteWhat::File(hotspot_file(&d)), &d.join("backup.bin")),
        );
        assert_eq!(done.code, 0, "k={k}: {}", done.text());
        assert_eq!(x_counts(&h), (k as usize + 1, 1, 1), "k={k}");
        for i in 1..=k {
            assert!(
                done.err.contains(&format!(
                    "the radio refused X 1 for sector 0x03000; retrying ({i}/2)"
                )),
                "k={k}: {}",
                done.text()
            );
        }
        assert_eq!(done.err.matches("retrying (").count(), k as usize);
        assert_eq!(
            &h.image()[0x37A1..0x37A7],
            &[0x75, 0x27, 0x43, 0x00, 0x75, 0x27]
        );
        assert_eq!(h.reloads(), 1);
    }
}

/// Three refusals in a row: the existing refusal, nothing committed, no `X 2` ever sent, and no further `X 1`.
#[test]
fn three_refused_x1s_stop_with_nothing_written() {
    let d = scratch("x1three");
    let mut cfg = radio_cfg();
    cfg.faults.refuse_next_x1 = 3;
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
    assert!(done.err.contains("the radio refused"), "{}", done.text());
    assert!(
        done.err
            .contains(rf_tui::gates::NOTHING_COMMITTED),
        "{}",
        done.text()
    );
    assert_eq!(done.err.matches("retrying (").count(), 2);
    assert_eq!(x_counts(&h), (3, 0, 0), "{}", done.text());
    assert_eq!(h.commits(), 0);
    assert_eq!(h.reloads(), 0);
}

// --- gate 1: encode_checked ---

#[test]
fn gate_1_validation_errors_refuse_before_any_backup() {
    use dm32_codeplug::keyring::{Key, KeyAlg};
    let d = scratch("g1");
    // two keys of one algorithm and ID: an error-level key_duplicate
    let mut cp = decode(&Image::from_bytes(&corpus_at(F432775)), Family::Fork);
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

/// A copy of the TUI's draft (renamed, outside any drafts dir) is refused by `codeplug write` before the port is
/// opened, and by `codeplug show`: it holds no key bytes, and a write of it would zero the radio's (R27).
#[test]
fn a_copy_of_the_tuis_draft_is_refused() {
    use dm32_codeplug::csv::{CsvTable, columns};
    use rf_tui::tui::editor::{Draft, Editor, EditorSource};
    let d = scratch("draftcopy");
    let src = file(&d, CORPUS);
    let (img, _) = rf_tui::codeplug_cmd::classify_file(CORPUS).unwrap();
    let mut ed = Editor::open(img, EditorSource::File(src), Family::Fork);
    let name = columns(CsvTable::Channels, Family::Fork)
        .iter()
        .position(|h| *h == "Name")
        .unwrap();
    ed.set_cell(CsvTable::Channels, 0, name, "Laundered")
        .unwrap();
    let drafts = d.join("data").join("drafts");
    Draft {
        dir: drafts.clone(),
    }
    .save(&ed)
    .unwrap();
    let copy = d.join("my-codeplug.bin");
    std::fs::copy(drafts.join("current.bin"), &copy).unwrap();
    std::fs::remove_dir_all(d.join("data")).unwrap();

    let backup = d.join("backup.bin");
    for dry_run in [true, false] {
        let mut r = req(WriteWhat::File(copy.clone()), &backup);
        r.dry_run = dry_run;
        let (done, h) = run(radio_cfg(), &r);
        assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
        assert!(
            done.err.contains("autosaved draft") && done.err.contains("restore it in the TUI"),
            "{}",
            done.text()
        );
        assert!(h.written().is_empty(), "the port was not used");
        assert!(!backup.exists());
    }

    let (code, out, err) = bin(&["codeplug", "show", "--file", copy.to_str().unwrap()]);
    assert_ne!(code, 0, "{out}{err}");
    assert!(err.contains("autosaved draft"), "{err}");
    assert!(!out.contains("Laundered"), "{out}");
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
    let (t, h) = on_uid(radio_cfg(), |n, h| {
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
    let (t, h) = on_uid(radio_cfg(), |n, h| {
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
    let (t, h) = on_uid(radio_cfg(), |n, h| {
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

/// RVQ10: a Bad area holding a key, replaced by a plain write. `key_changes` cannot see into it, so the flag is
/// required on the Bad area itself.
#[test]
fn gate_5_a_bad_radio_area_is_replaced_only_with_replace_keys() {
    let mut radio = corpus_key(&corpus_at(F438600), 201, &"7aa7".repeat(16));
    radio[0xE000 + 8] ^= 0xFF; // the CRC: Bad
    assert_eq!(
        decode(&Image::from_bytes(&radio), Family::Fork).kv_state(),
        dm32_codeplug::kv::AreaState::Bad
    );
    let d = scratch("g5badkeys");
    let mut r = req(WriteWhat::File(hotspot_file(&d)), &d.join("b0.bin"));
    let (done, h) = run(SimConfig::firmware_dm32().with_codeplug(&radio), &r);
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err
            .contains(rf_tui::gates::BAD_AREA_NEEDS_FLAG),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);
    assert!(!d.join("b0.bin").exists());
    r.replace_keys = true;
    r.backup = Some(d.join("b1.bin"));
    let (done, h) = run(SimConfig::firmware_dm32().with_codeplug(&radio), &r);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains(rf_tui::gates::BAD_AREA_WARNING),
        "{}",
        done.text()
    );
    assert!(done.out.contains("written and verified"), "{}", done.text());
    assert_eq!(
        decode(&Image::from_bytes(&h.image()), Family::Fork).kv_state(),
        dm32_codeplug::kv::AreaState::Valid
    );
}

#[test]
fn gate_5_a_bad_radio_area_being_replaced_is_warned_about() {
    let mut radio = corpus_at(F438600);
    // the area's CRC no longer matches: Bad
    radio[0xE000 + 8] ^= 0xFF;
    assert_eq!(
        decode(&Image::from_bytes(&radio), Family::Fork).kv_state(),
        dm32_codeplug::kv::AreaState::Bad
    );
    let d = scratch("g5bad");
    let mut r = req(WriteWhat::File(hotspot_file(&d)), &d.join("backup.bin"));
    r.dry_run = true;
    r.replace_keys = true;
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
    let round = decode(&Image::from_bytes(&want), Family::Fork)
        .encode_in_place()
        .unwrap();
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
    // A path whose parent is a regular file can't be created by anyone, root included. (A read-only directory
    // was used here before; CI runs as root in its container, where that doesn't stop the write: pipelines
    // 1041-1050.)
    let not_a_dir = d.join("ro");
    std::fs::write(&not_a_dir, b"a file, not a directory").unwrap();
    let backup = not_a_dir.join("backup.bin");
    let (done, h) = run(
        radio_cfg(),
        &req(WriteWhat::File(hotspot_file(&d)), &backup),
    );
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
        done.err.contains("RFTUI_ALLOW_SCRIPTED_WRITE=1"),
        "{}",
        done.text()
    );
    assert!(h.written().is_empty(), "refused before the port was used");
    assert!(!backup.exists());
    // the variable alone is not enough: a scripted write on a real port is bound to a plan hash too
    let mut r = req(WriteWhat::File(hotspot_file(&d)), &backup);
    r.allow_scripted = true;
    let radio = SimRadio::new(radio_cfg());
    let h = radio.handle();
    let done = run_on(NotSim(radio), &r, "");
    assert_eq!(done.code, EXIT_USAGE, "{}", done.text());
    assert!(done.err.contains("--expect-plan"), "{}", done.text());
    assert!(h.written().is_empty());
}

/// The plan hash a dry run prints.
fn hash_of(d: &Done) -> String {
    d.out
        .lines()
        .find_map(|l| l.strip_prefix("plan hash: "))
        .unwrap_or_else(|| panic!("no plan hash:\n{}", d.text()))
        .to_string()
}

/// The controller workflow: a dry run shows the hash, the operator approves it, a scripted write with
/// `--expect-plan` of that hash writes; any other hash is refused with nothing sent.
#[test]
fn a_scripted_write_on_a_real_port_is_bound_to_the_dry_runs_plan_hash() {
    let d = scratch("hash");
    let f = hotspot_file(&d);
    let mut dry = req(WriteWhat::File(f.clone()), &d.join("b0.bin"));
    dry.dry_run = true;
    dry.yes = false;
    let (done, _) = run(radio_cfg(), &dry);
    assert_eq!(done.code, 0, "{}", done.text());
    let hash = hash_of(&done);
    assert_eq!(hash.len(), 64);

    // a different hash: refused, nothing sent
    let mut r = req(WriteWhat::File(f.clone()), &d.join("b1.bin"));
    r.allow_scripted = true;
    r.expect_plan = Some("0".repeat(64));
    let radio = SimRadio::new(radio_cfg());
    let h = radio.handle();
    let done = run_on(NotSim(radio), &r, "");
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err.contains(&format!("the plan's hash is {hash}")),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);

    // a different radio (another UID), same file and codeplug: another hash
    let mut other = radio_cfg();
    other.uid = [7, 7, 7];
    r.expect_plan = Some(hash.clone());
    r.backup = Some(d.join("b2.bin"));
    let radio = SimRadio::new(other);
    let h = radio.handle();
    let done = run_on(NotSim(radio), &r, "");
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert_nothing_sent(&done, &h);

    // the hash the dry run showed: written
    r.backup = Some(d.join("b3.bin"));
    let radio = SimRadio::new(radio_cfg());
    let h = radio.handle();
    let done = run_on(NotSim(radio), &r, "");
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.out.contains("written and verified"), "{}", done.text());
    assert_eq!(
        &h.image()[0x37A1..0x37A7],
        &[0x75, 0x27, 0x43, 0x00, 0x75, 0x27]
    );
}

fn bin(args: &[&str]) -> (i32, String, String) {
    let o = isolated::bin()
        .args(args)
        .env_remove("RFTUI_ALLOW_SCRIPTED_WRITE")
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
    assert!(err.contains("RFTUI_ALLOW_SCRIPTED_WRITE=1"), "{err}");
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
        "RFTUI_ALLOW_SCRIPTED_WRITE=1",
        "--expect-plan",
        "--replace-keys",
        "`write N`",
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

// --- the review's probes: the radio changes while the prompt waits ---

/// After the confirmation (the third UID request), something on the radio changes before anything is sent.
fn changed_at_prompt(cfg: SimConfig, r: &WriteRequest, change: impl Fn(&SimHandle) + 'static) {
    let (t, h) = on_uid(cfg, move |n, h| {
        if n == 3 {
            change(h);
        }
    });
    let done = run_on(t, r, "");
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err
            .contains(rf_tui::gates::CHANGED_AT_PROMPT),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);
}

/// P1: a byte of a planned sector outside every run changes (an edit on the keypad).
#[test]
fn p1_a_non_run_byte_of_a_planned_sector_changing_at_the_prompt_refuses() {
    let d = scratch("p1");
    let r = req(WriteWhat::File(hotspot_file(&d)), &d.join("b.bin"));
    changed_at_prompt(radio_cfg(), &r, |h| h.poke(0x70_3800, &[0x5A]));
}

fn corpus_key(base: &[u8], id: u16, hex: &str) -> Vec<u8> {
    use dm32_codeplug::keyring::{Key, KeyAlg};
    let mut cp = decode(&Image::from_bytes(base), Family::Fork);
    cp.add_key(Key::new(KeyAlg::Dmr, id, 0, hex)).unwrap();
    cp.encode_in_place().unwrap().bytes().to_vec()
}

/// P2: a key added on the keypad while the prompt waits. Without the re-read the write deleted it, exited 0 and said
/// "written and verified" (its verify compared against the stale read).
#[test]
fn p2_a_key_added_on_the_keypad_at_the_prompt_refuses() {
    let d = scratch("p2");
    let radio = corpus_key(&corpus_at(F438600), 201, &"7aa7".repeat(16));
    let keypad = corpus_key(&corpus_at(F438600), 202, &"1bb1".repeat(16));
    let mut r = req(
        WriteWhat::File(file(&d, &corpus_at(F438600))),
        &d.join("b.bin"),
    );
    r.replace_keys = true; // the file drops key 201: allowed, so the run reaches the prompt
    changed_at_prompt(
        SimConfig::firmware_dm32().with_codeplug(&radio),
        &r,
        move |h| {
            h.poke(0x70_E000, &keypad[0xE000..0xF000]);
        },
    );
}

/// P4: the VFO tuned while the prompt waits, with sector 0x7000 in the plan (its window would revert the tune).
#[test]
fn p4_a_vfo_tune_at_the_prompt_refuses() {
    let d = scratch("p4");
    let mut want = corpus_at(F438600);
    want[0x7540] = b'Q';
    let r = req(WriteWhat::File(file(&d, &want)), &d.join("b.bin"));
    changed_at_prompt(radio_cfg(), &r, |h| {
        h.tune_vfo(VfoSettings {
            rx_hz: 146_000_000,
            tx_hz: 146_000_000,
            ..VfoSettings::default()
        });
    });
}

// --- keys ---

#[test]
fn deleting_or_replacing_a_radio_key_needs_replace_keys() {
    let k = "7aa7".repeat(16);
    let radio = corpus_key(&corpus_at(F438600), 201, &k);
    let d = scratch("keys");
    // the file lacks the radio's key 201: deleted
    let mut r = req(
        WriteWhat::File(file(&d, &corpus_at(F432775))),
        &d.join("b0.bin"),
    );
    let (done, h) = run(SimConfig::firmware_dm32().with_codeplug(&radio), &r);
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err.contains("deleted: dmr key, ID 201"),
        "{}",
        done.text()
    );
    assert!(done.err.contains("--replace-keys"), "{}", done.text());
    assert_nothing_sent(&done, &h);
    assert!(!d.join("b0.bin").exists());
    // with the flag: written, and the confirmation names it
    r.replace_keys = true;
    r.backup = Some(d.join("b1.bin"));
    let (done, _) = run(SimConfig::firmware_dm32().with_codeplug(&radio), &r);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains("key changes (--replace-keys"),
        "{}",
        done.text()
    );
    assert!(
        done.out.contains("  deleted: dmr key, ID 201"),
        "{}",
        done.text()
    );
    // another key in its slot: replaced, refused the same way without the flag
    let d2 = scratch("keys2");
    let other = corpus_key(&corpus_at(F432775), 77, &"3cc3".repeat(16));
    let (done, h) = run(
        SimConfig::firmware_dm32().with_codeplug(&radio),
        &req(WriteWhat::File(file(&d2, &other)), &d2.join("b.bin")),
    );
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err.contains("replaced: dmr key, ID 201"),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);
}

#[test]
fn adding_a_key_needs_no_flag() {
    let d = scratch("addkey");
    let want = corpus_key(&corpus_at(F432775), 77, &"3cc3".repeat(16));
    let (done, _) = run(
        radio_cfg(),
        &req(WriteWhat::File(file(&d, &want)), &d.join("b.bin")),
    );
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains("  added: dmr key, ID 77"),
        "{}",
        done.text()
    );
    assert!(done.out.contains("written and verified"), "{}", done.text());
}

// --- what the confirmation shows ---

#[test]
fn the_confirmation_names_the_radio_file_identity_and_what_each_run_touches() {
    let d = scratch("show");
    let f = hotspot_file(&d);
    let mut r = req(WriteWhat::File(f.clone()), &d.join("b.bin"));
    r.dry_run = true;
    let (done, _) = run(radio_cfg(), &r);
    assert_eq!(done.code, 0, "{}", done.text());
    for want in [
        "radio: DM-32UV, chip UID ...3333".to_string(),
        format!("file: {}", f.display()),
        "keep identity: off".to_string(),
        "    0x037A1 +6: channel 1 (RX frequency, TX frequency)".to_string(),
        "plan hash: ".to_string(),
    ] {
        assert!(
            done.out.contains(&want),
            "{want:?} missing:\n{}",
            done.text()
        );
    }
    // an interactive prompt repeats the summary on stderr, with the answer it wants
    let mut r = req(WriteWhat::File(f), &d.join("b2.bin"));
    r.yes = false;
    let done = run_on(SimRadio::new(radio_cfg()), &r, "");
    assert!(
        done.err.contains(&format!(
            "plan hash {}: 1 sector on DM-32UV (UID ...3333)",
            hash_of(&done)
        )),
        "{}",
        done.text()
    );
    assert!(done.err.contains("Type `write 1`"), "{}", done.text());
}

#[test]
fn run_targets_name_records_and_fields() {
    use rf_tui::gates::run_targets;
    let t = |a, n| run_targets(a, n, 0x04);
    assert_eq!(t(0x37A1, 6), "channel 1 (RX frequency, TX frequency)");
    assert_eq!(t(0x3790, 16), "channel 1 (name)");
    assert_eq!(
        t(0x37C6, 0x16),
        "channel 1 (other fields), channel 2 (name, RX frequency)"
    );
    assert_eq!(t(0xE008, 4), "settings area");
    assert_eq!(t(0x7590, 0x70), "the VFO window (the live VFO as read)");
    assert_eq!(t(0x7540, 1), "boot text");
    assert_eq!(t(0x5800, 2), "other bytes");
    // zones: 0xB0 bytes each with 80 channels a zone, 0x30 with 16
    assert_eq!(t(0x8030 + 0xB0, 1), "zone 2");
    assert_eq!(run_targets(0x8030 + 0xB0, 1, 0x05), "zone 4");
}

// --- a lock at the first X 1 ---

/// Programming locked between the confirmation and the write (the identify said unlocked): the first X 1 is refused,
/// and the message says that nothing was committed.
#[test]
fn a_lock_at_the_first_x1_says_nothing_was_committed() {
    for touch in [false, true] {
        let d = scratch("lock");
        let backup = d.join("b.bin");
        let (t, h) = Swap::new(radio_cfg(), |b, h| {
            if b.first() == Some(&b'X') {
                h.configure(|c| c.programming_locked = true);
            }
        });
        let what = if touch {
            WriteWhat::Touch(0x3000)
        } else {
            WriteWhat::File(hotspot_file(&d))
        };
        let done = run_on(t, &req(what, &backup), "");
        assert_eq!(
            done.code,
            rf_tui::gates::EXIT_WRITE_FAILED,
            "touch={touch}\n{}",
            done.text()
        );
        assert!(
            done.err
                .contains(rf_tui::gates::NOTHING_COMMITTED),
            "touch={touch}\n{}",
            done.text()
        );
        assert!(
            !done.err.contains(rf_tui::gates::AFTER_FAILURE),
            "touch={touch}\n{}",
            done.text()
        );
        assert!(
            done.err.contains(&format!(
                "the backup of what it held before is {}",
                backup.display()
            )),
            "{}",
            done.text()
        );
        assert_eq!(h.commits(), 0);
        assert_eq!(h.reloads(), 0);
    }
}

#[test]
fn touch_failures_name_the_backup() {
    let d = scratch("touchfail");
    let backup = d.join("b.bin");
    let mut cfg = radio_cfg();
    cfg.faults.refuse_x = Some(2); // the X 3 is refused
    let (done, _) = run(cfg, &req(WriteWhat::Touch(0x3000), &backup));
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
    assert!(
        done.err.contains(&format!(
            "the backup of what it held before is {}",
            backup.display()
        )),
        "{}",
        done.text()
    );
}

#[test]
fn the_binary_wants_a_plan_hash_with_yes_on_a_real_port() {
    let d = scratch("bin3");
    let f = hotspot_file(&d);
    let backup = d.join("b.bin");
    let o = isolated::bin()
        .args([
            "codeplug",
            "write",
            "--port",
            "/nonexistent/port",
            "--file",
            f.to_str().unwrap(),
            "--backup",
            backup.to_str().unwrap(),
            "--yes",
        ])
        .env("RFTUI_ALLOW_SCRIPTED_WRITE", "1")
        .output()
        .unwrap();
    let err = String::from_utf8(o.stderr).unwrap();
    assert_eq!(o.status.code(), Some(2), "{err}");
    assert!(err.contains("--expect-plan"), "{err}");
    assert!(
        !err.contains("no such port"),
        "refused before the port: {err}"
    );
}

// --- R2 (spec 8.3, rulings R18): a file made for the other firmware family runs the migration check ---

const UPSTREAM: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");
/// The sim radios' chip UID (`SimConfig::firmware_dm32`, which `SimConfig::upstream` builds on).
const UID: [u32; 3] = [0x1111_1111, 0x2222_2222, 0x3333_3333];
/// The plan hash of [`neutral`] dry-run on either radio, taken before R2f (the same radio, the same runs): a Neutral
/// image's write must keep it (review focus 3).
const NEUTRAL_HASH: &str = "83753d76a2dbe910bb164ae3b6db90ad4b2e35f6f04c0a816b3d9242dcb2ad85";

/// `b` read as `f`, without the channels `gone`, encoded.
fn without(b: &[u8], f: Family, gone: &[u16]) -> Vec<u8> {
    let mut cp = decode(&Image::from_bytes(b), f);
    for n in gone {
        cp.remove_channel(*n).unwrap();
    }
    dm32_codeplug::model::encode(&cp).unwrap().bytes().to_vec()
}

/// The fork's modes corpus without its AM channel (upstream reads that one as DMR AES with no system, which its
/// validation refuses): per-channel DMR AES (A1, channel 14) and Basic privacy (A2, channel 13) on an upstream radio.
fn fork_class_a() -> Vec<u8> {
    without(MODES, Family::Fork, &[8])
}

/// The fork's corpus without its AM channel: on an upstream radio only class (b) hits (B4 channels 23-26, ...).
fn fork_b_only() -> Vec<u8> {
    without(CORPUS, Family::Fork, &[22])
}

/// Upstream's corpus without its two fork-marked records (channel 52, keyring key 3) and its NXDN scrambler channel
/// 46 (U2): upstream's signs only, and on a fork radio only class (b) and (c) hits (U1 channels 48-50, ...).
fn upstream_b_only() -> Vec<u8> {
    let mut cp = decode(&Image::from_bytes(UPSTREAM), Family::Fork);
    for n in [46, 52] {
        cp.remove_channel(n).unwrap();
    }
    while !cp.keyring().keys().is_empty() {
        cp.remove_key(0).unwrap();
    }
    let img = dm32_codeplug::model::encode(&cp).unwrap();
    assert!(matches!(
        dm32_codeplug::family::image_family(&img),
        dm32_codeplug::family::ImageFamily::Upstream { .. }
    ));
    img.bytes().to_vec()
}

/// The fork's corpus without its AM and parked-kind channels: no marker of either family (Neutral), plain FM/DMR.
fn neutral() -> Vec<u8> {
    let img = without(CORPUS, Family::Fork, &[22, 23, 24, 25, 26]);
    assert_eq!(
        dm32_codeplug::family::image_family(&Image::from_bytes(&img)),
        dm32_codeplug::family::ImageFamily::Neutral
    );
    img
}

fn fork_radio() -> SimConfig {
    SimConfig::firmware_dm32().with_codeplug(CORPUS)
}

fn upstream_radio() -> SimConfig {
    SimConfig::upstream().with_codeplug(CORPUS)
}

/// A class (a) case: a file on a radio of the other family.
struct ClassA {
    radio: SimConfig,
    file: Vec<u8>,
    /// `--family`.
    family: Option<Family>,
    /// The class (a) hit ids.
    ids: Vec<&'static str>,
    /// The radio's family.
    to: Family,
    /// A channel of the file, by number and name.
    channel: (u16, &'static str),
}

/// The two class (a) cases, both directions.
fn class_a_cases() -> Vec<ClassA> {
    vec![
        ClassA {
            radio: upstream_radio(),
            file: fork_class_a(),
            family: None,
            ids: vec!["A1", "A2"],
            to: Family::Upstream,
            channel: (14, "DMR AES"),
        },
        // upstream's corpus shows both families' signs: --family names what it was made for
        ClassA {
            radio: fork_radio(),
            file: UPSTREAM.to_vec(),
            family: Some(Family::Upstream),
            ids: vec!["U2"],
            to: Family::Fork,
            channel: (46, "NXDN Keyed"),
        },
    ]
}

/// The plan hash a run printed.
fn hash_in(d: &Done) -> String {
    d.out
        .lines()
        .find_map(|l| l.strip_prefix("plan hash: "))
        .unwrap_or_else(|| panic!("no plan hash:\n{}", d.text()))
        .to_string()
}

/// The radio's channel `n` name, its codeplug read as `f`.
fn channel_name(h: &SimHandle, f: Family, n: u16) -> Option<String> {
    decode(&Image::from_bytes(&fresh(h)), f)
        .channels()
        .iter()
        .find(|e| e.channel.number() == n)
        .map(|e| e.channel.name.clone())
}

#[test]
fn cross_family_class_a_refused() {
    for ClassA {
        radio: cfg,
        file: bytes,
        family,
        ids,
        ..
    } in class_a_cases()
    {
        let d = scratch("class-a");
        let backup = d.join("backup.bin");
        let f = file(&d, &bytes);
        let mut r = req(WriteWhat::File(f), &backup);
        r.family = family;
        r.replace_keys = true;
        // --yes, a dry run, and a typed answer (the CLI never takes `clear N`): each refused, nothing sent
        for (dry, yes, answer) in [
            (false, true, ""),
            (true, false, ""),
            (false, false, "clear 1\n"),
        ] {
            r.dry_run = dry;
            r.yes = yes;
            let radio = SimRadio::new(cfg.clone());
            let h = radio.handle();
            let done = run_on(radio, &r, answer);
            assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
            assert_nothing_sent(&done, &h);
            assert!(
                !backup.exists(),
                "refused before the backup: {}",
                done.text()
            );
            for id in &ids {
                assert!(
                    done.out.contains(&format!("  {id} channel ")),
                    "{id} listed:\n{}",
                    done.text()
                );
            }
            assert!(done.out.contains("class (a)"), "{}", done.text());
            assert!(
                done.err.contains("--accept-clear-transmit")
                    && done.err.contains("nothing was sent to the radio"),
                "{}",
                done.text()
            );
            assert!(!done.err.contains("Type `"), "{}", done.text());
        }
    }
}

#[test]
fn cross_family_class_a_accepted_writes() {
    for ClassA {
        radio: cfg,
        file: bytes,
        family,
        ids,
        to,
        channel: (n, name),
    } in class_a_cases()
    {
        let d = scratch("class-a-ok");
        let mut r = req(WriteWhat::File(file(&d, &bytes)), &d.join("backup.bin"));
        r.family = family;
        r.replace_keys = true;
        r.accept_clear_transmit = true;
        let radio = SimRadio::new(cfg);
        let h = radio.handle();
        assert_ne!(channel_name(&h, to, n).as_deref(), Some(name));
        let done = run_on(radio, &r, "");
        assert_eq!(done.code, 0, "{}", done.text());
        assert!(done.out.contains("written and verified"), "{}", done.text());
        for id in &ids {
            assert!(
                done.out.contains(&format!("  {id} channel ")),
                "{}",
                done.text()
            );
        }
        assert!(
            done.out.contains(&format!(
                "{} class (a) accepted (--accept-clear-transmit)",
                ids.len()
            )),
            "{}",
            done.text()
        );
        assert_eq!(
            channel_name(&h, to, n).as_deref(),
            Some(name),
            "the radio holds the file's channel"
        );
    }
}

#[test]
fn cross_family_b_only_listed_writes() {
    for (cfg, family, hit, made_for) in [
        (
            upstream_radio(),
            None,
            "  B4 channel 23 ",
            "the DM32-nxdn-p25 fork",
        ),
        // upstream's signs only, on a fork radio: the mirror rows
        (
            fork_radio(),
            None,
            "  U1 channel 48 ",
            "upstream RadioFoundry",
        ),
    ] {
        let d = scratch("class-b");
        let bytes = if made_for.starts_with("upstream") {
            upstream_b_only()
        } else {
            fork_b_only()
        };
        let mut r = req(WriteWhat::File(file(&d, &bytes)), &d.join("backup.bin"));
        r.family = family;
        r.replace_keys = true;
        let radio = SimRadio::new(cfg);
        let done = run_on(radio, &r, "");
        assert_eq!(done.code, 0, "{}", done.text());
        assert!(done.out.contains("written and verified"), "{}", done.text());
        assert!(
            done.out.contains(&format!(
                "migration check: a codeplug made for {made_for} on a radio running"
            )),
            "{}",
            done.text()
        );
        assert!(done.out.contains(hit), "{hit:?}:\n{}", done.text());
        assert!(done.out.contains("0 class (a), "), "{}", done.text());
        assert!(!done.out.contains("accepted"), "{}", done.text());
    }
}

#[test]
fn neutral_image_same_family_unchanged() {
    for (cfg, hidden) in [
        // R18: no sign of either family, so checked as if made for the other one; plain FM/DMR has no class (a). R19:
        // only class (a) is listed for such a file (the fork corpus' power and squelch would be U6/U5, B7/B8)
        (fork_radio(), ["U5 ", "U6 "]),
        (upstream_radio(), ["B7 ", "B8 "]),
    ] {
        let d = scratch("neutral");
        let f = file(&d, &neutral());
        let mut r = req(WriteWhat::File(f), &d.join("backup.bin"));
        r.yes = false;
        r.dry_run = true;
        let done = run_on(SimRadio::new(cfg.clone()), &r, "");
        assert_eq!(done.code, 0, "{}", done.text());
        assert_eq!(hash_in(&done), NEUTRAL_HASH, "{}", done.text());
        let sectors = done
            .out
            .lines()
            .find_map(|l| {
                l.strip_prefix("plan: ")?
                    .split(' ')
                    .next()?
                    .parse::<usize>()
                    .ok()
            })
            .expect("a plan line");
        for id in hidden {
            assert!(
                !done.out.contains(&format!("  {id}")),
                "{id}:\n{}",
                done.text()
            );
        }
        assert!(!done.out.contains("class (b),"), "{}", done.text());
        assert!(!done.out.contains("a codeplug made for"), "{}", done.text());
        for want in [
            "migration check: family unknown, checked as if made for ",
            "shows no sign of either firmware family",
            "only class (a) hits are listed here, `codeplug migrate-check",
            "0 class (a); class (b) and (c) not listed",
        ] {
            assert!(done.out.contains(want), "{want:?}:\n{}", done.text());
        }
        // and the write itself: no question but `write N`, the same hash, written
        r.dry_run = false;
        r.backup = Some(d.join("backup2.bin"));
        let radio = SimRadio::new(cfg);
        let done = run_on(radio, &r, &format!("write {sectors}\n"));
        assert!(!done.err.contains("Type `clear"), "{}", done.text());
        assert_eq!(hash_in(&done), NEUTRAL_HASH, "{}", done.text());
        assert_eq!(done.code, 0, "{}", done.text());
        assert!(done.out.contains("written and verified"), "{}", done.text());
    }
}

/// Ruling R21: a file's family signs decide what the check reads, whatever `--family` says. The fork's class (a) image
/// said to be upstream's, on an upstream radio, is still checked and refused.
#[test]
fn family_flag_cannot_hide_class_a() {
    let d = scratch("flag-hides");
    let backup = d.join("backup.bin");
    let mut r = req(WriteWhat::File(file(&d, &fork_class_a())), &backup);
    r.family = Some(Family::Upstream);
    r.replace_keys = true;
    let radio = SimRadio::new(upstream_radio());
    let h = radio.handle();
    let done = run_on(radio, &r, "");
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert_nothing_sent(&done, &h);
    assert!(!backup.exists());
    for id in ["A1", "A2"] {
        assert!(
            done.out.contains(&format!("  {id} channel ")),
            "{}",
            done.text()
        );
    }
    assert!(
        done.err.contains(
            "note: the file shows the DM32-nxdn-p25 fork's signs: the migration check reads it as made for that \
             family, not --family upstream"
        ),
        "{}",
        done.text()
    );
    assert!(
        done.err.contains("--accept-clear-transmit"),
        "{}",
        done.text()
    );
}

/// Spec 8.3: a file with both families' signs and no `--family` is refused (exit 2) before the port is opened:
/// nothing opened, no backup.
#[test]
fn mixed_file_without_family_opens_nothing() {
    let d = scratch("mixed-nofamily");
    let backup = d.join("backup.bin");
    let r = req(WriteWhat::File(file(&d, UPSTREAM)), &backup);
    let opened = std::cell::Cell::new(false);
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_write_with(
        |_| {
            opened.set(true);
            Ok(ReadOnlyGuard::new(SimRadio::new(upstream_radio())))
        },
        "sim",
        &r,
        &mut env(),
        &mut Cursor::new(Vec::new()),
        &mut o,
        &mut e,
    );
    let err = String::from_utf8(e).unwrap();
    assert_eq!(code, EXIT_USAGE, "{err}");
    assert!(!opened.get(), "the port was opened");
    assert!(!backup.exists());
    assert!(err.contains("signs of both firmware families"), "{err}");
    assert!(err.contains("Nothing was sent"), "{err}");
}

/// A `--family` given with a file that shows neither family's signs is not used (ruling R18 reads it as the radio's
/// and checks it as if made for the other family): the write says so in one line on stderr, and goes on as without it.
#[test]
fn family_flag_on_neutral_file_noticed() {
    for (cfg, flag, line) in [
        (
            fork_radio(),
            Family::Fork,
            "note: the file shows neither firmware family's signs, so --family fork is not used: it is read as the \
             radio's (the DM32-nxdn-p25 fork) and the migration check reads it as if made for upstream RadioFoundry",
        ),
        (
            upstream_radio(),
            Family::Fork,
            "note: the file shows neither firmware family's signs, so --family fork is not used: it is read as the \
             radio's (upstream RadioFoundry) and the migration check reads it as if made for the DM32-nxdn-p25 fork",
        ),
    ] {
        let d = scratch("neutral-flag");
        let mut r = req(WriteWhat::File(file(&d, &neutral())), &d.join("backup.bin"));
        r.family = Some(flag);
        r.yes = false;
        r.dry_run = true;
        let done = run_on(SimRadio::new(cfg), &r, "");
        assert_eq!(done.code, 0, "{}", done.text());
        assert_eq!(hash_in(&done), NEUTRAL_HASH, "{}", done.text());
        assert_eq!(done.err.matches(line).count(), 1, "{}", done.text());
    }
    // without --family: no such line
    let d = scratch("neutral-noflag");
    let mut r = req(WriteWhat::File(file(&d, &neutral())), &d.join("backup.bin"));
    r.yes = false;
    r.dry_run = true;
    let done = run_on(SimRadio::new(fork_radio()), &r, "");
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(!done.err.contains("is not used"), "{}", done.text());
}

/// The runs a plan printed (`    0xADDR +LEN: ...`), their bytes from `img` (the radio's codeplug after the write).
fn printed_runs(out: &str, img: &[u8]) -> Vec<dm32_codeplug::plan::Run> {
    out.lines()
        .filter_map(|l| {
            let l = l.strip_prefix("    0x")?;
            let (addr, rest) = l.split_once(" +")?;
            let len: usize = rest.split(':').next()?.parse().ok()?;
            let addr = u32::from_str_radix(addr, 16).ok()?;
            Some(dm32_codeplug::plan::Run {
                addr,
                bytes: img[addr as usize..addr as usize + len].to_vec(),
            })
        })
        .collect()
}

#[test]
fn accepted_hits_in_plan_hash() {
    use rf_tui::gates::{plan_hash_accepted, plan_hash_of};
    let d = scratch("accepted-hash");
    let bytes = fork_class_a();
    let f = file(&d, &bytes);
    let mut r = req(WriteWhat::File(f.clone()), &d.join("b0.bin"));
    r.replace_keys = true;
    r.accept_clear_transmit = true;
    r.yes = false;
    r.dry_run = true;
    let dry = run_on(SimRadio::new(upstream_radio()), &r, "");
    assert_eq!(dry.code, 0, "{}", dry.text());
    let h1 = hash_in(&dry);
    // --expect-plan binds the accepted hits: the write with that hash goes through
    r.dry_run = false;
    r.yes = true;
    r.expect_plan = Some(h1.clone());
    r.backup = Some(d.join("b1.bin"));
    let radio = SimRadio::new(upstream_radio());
    let h = radio.handle();
    let done = run_on(radio, &r, "");
    assert_eq!(done.code, 0, "{}", done.text());
    // the hash is the runs' and the accepted hits' (ids and items), not the runs' alone
    let runs = printed_runs(&done.out, &h.image());
    assert!(!runs.is_empty(), "{}", done.text());
    let hits: Vec<_> = dm32_codeplug::family::migration_check(
        &decode(&Image::from_bytes(&bytes), Family::Fork),
        Family::Upstream,
    )
    .into_iter()
    .filter(|h| h.class == dm32_codeplug::family::HitClass::A)
    .collect();
    assert_eq!(hits.len(), 2);
    assert_eq!(plan_hash_accepted(&UID, &runs, None, &hits), h1);
    assert_ne!(plan_hash_of(&UID, &runs, None), h1);
    // no hits: today's hash
    assert_eq!(
        plan_hash_accepted(&UID, &runs, None, &[]),
        plan_hash_of(&UID, &runs, None)
    );
    // another hit set gives another hash: one hit fewer, another item, another id
    assert_ne!(plan_hash_accepted(&UID, &runs, None, &hits[..1]), h1);
    let mut other = hits.clone();
    other[0].item = "channel 99 \"Other\"".into();
    assert_ne!(plan_hash_accepted(&UID, &runs, None, &other), h1);
    let mut other = hits.clone();
    other[1].id = "A3";
    assert_ne!(plan_hash_accepted(&UID, &runs, None, &other), h1);
    // a hash of the runs alone does not pass the accepted write
    let mut r2 = req(WriteWhat::File(f), &d.join("b2.bin"));
    r2.replace_keys = true;
    r2.accept_clear_transmit = true;
    r2.expect_plan = Some(plan_hash_of(&UID, &runs, None));
    let radio = SimRadio::new(upstream_radio());
    let h = radio.handle();
    let done = run_on(radio, &r2, "");
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert_nothing_sent(&done, &h);
}
