//! Stage 5c in the commands: `codeplug read`, `codeplug write` and `iddb write` over the fast codeplug protocol
//! (CODEPLUG 0x1C) against the firmware-faithful sim (cps_fast.c's engine), through the library entries the binary
//! runs, and the stage 4 X path they fall back to. Synthetic users only: never RadioID data.

use dm32_codeplug::Family;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dm32_codeplug::iddb::{self, PAGE, Record};
use dm32_proto::cps::CpsTiming;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::Timing;
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimHandle, SimRadio, VfoSettings};
use rf_tui::codeplug_cmd::run_read_with;
use rf_tui::gates::iddb::{IddbEnv, IddbWriteRequest, run_iddb_write_with};
use rf_tui::gates::{
    EXIT_WRITE_FAILED, Simulated, WriteEnv, WriteRequest, WriteWhat, run_write_with,
};
use rf_tui::safe_write::CommitOps;
use rf_tui::write::Pacing;

#[path = "common/sim_ports.rs"]
mod sim_ports;
use sim_ports::Shared;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const CORPUS_UPSTREAM: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");
const BASE: usize = 0x70_0000;
const F438600: [u8; 3] = [0x00, 0x86, 0x43];
const F432775: [u8; 3] = [0x75, 0x27, 0x43];

fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-fast-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The upstream corpus without the records only the fork's signs mark (channel 52, a kind upstream has no name for,
/// and the fork-format key), so the image shows one family only and a write of it is not refused as mixed. Decoded
/// and re-encoded as upstream; channel 46 (a genuine upstream NXDN channel) stays. The upstream model has no keyring to
/// take the fork-format key out of (it is a settings-area entry upstream passes through), so that one entry is dropped
/// from the settings area itself, before the decode.
fn upstream_only() -> Vec<u8> {
    use dm32_codeplug::image::Image;
    use dm32_codeplug::kv::{KV_ADDR, KV_SIZE, encode_area, parse_area};
    use dm32_codeplug::model::decode;
    let mut raw = CORPUS_UPSTREAM.to_vec();
    let stored: [u8; KV_SIZE] = raw[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap();
    let mut area = parse_area(&stored);
    let before = area.entries.len();
    // traffic key 0x1906 holds a keyring key (system 0xFF), the fork's own
    area.entries
        .retain(|(k, v)| !(*k == 0x1906 && v[0] == 0xFF));
    assert_eq!(
        area.entries.len(),
        before - 1,
        "the fork-format key was there"
    );
    raw[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&encode_area(&area, &stored).unwrap());
    let mut cp = decode(&Image::from_bytes(&raw), Family::Upstream);
    cp.remove_channel(52).unwrap();
    let b = cp.encode_in_place().unwrap().bytes().to_vec();
    assert!(
        matches!(
            dm32_codeplug::family::image_family(&Image::from_bytes(&b)),
            dm32_codeplug::family::ImageFamily::Upstream { .. }
        ),
        "{:?}",
        dm32_codeplug::family::image_markers(&Image::from_bytes(&b))
            .iter()
            .map(|m| (m.family, m.item.clone()))
            .collect::<Vec<_>>()
    );
    b
}

/// The corpus with channel 1 at `f` (RX and TX).
fn corpus_at(f: [u8; 3]) -> Vec<u8> {
    corpus_at_for(f, false)
}

/// [`corpus_at`] of the fork's corpus, or of the upstream RadioFoundry one.
fn corpus_at_for(f: [u8; 3], upstream: bool) -> Vec<u8> {
    let mut b = if upstream {
        upstream_only()
    } else {
        CORPUS.to_vec()
    };
    b[0x37A1..0x37A4].copy_from_slice(&f);
    b[0x37A5..0x37A8].copy_from_slice(&f);
    b
}

/// A radio like the real one: the corpus with channel 1 at 438.600, a VFO set (so reads overlay VFO A).
fn radio_cfg() -> SimConfig {
    radio_cfg_for(false)
}

/// [`radio_cfg`] as the fork's radio, or as the upstream RadioFoundry one (with its own corpus).
fn radio_cfg_for(upstream: bool) -> SimConfig {
    if upstream {
        SimConfig::upstream()
    } else {
        SimConfig::firmware_dm32()
    }
    .with_codeplug(&corpus_at_for(F438600, upstream))
    .with_vfo(VfoSettings {
        rx_hz: 145_500_000,
        tx_hz: 145_500_000,
        ..VfoSettings::default()
    })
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

// --- codeplug read ---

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
    Done {
        code,
        out: String::from_utf8(o).unwrap(),
        err: String::from_utf8(e).unwrap(),
    }
}

/// CODEPLUG requests with op `op` that reached the radio.
fn fast_ops(h: &SimHandle, op: u8) -> u32 {
    h.fast_requests(op)
}

#[test]
fn fast_read_gives_the_x_paths_bytes() {
    fast_read_gives_the_x_paths_bytes_on(false);
}

#[test]
fn fast_read_gives_the_x_paths_bytes_upstream() {
    fast_read_gives_the_x_paths_bytes_on(true);
}

fn fast_read_gives_the_x_paths_bytes_on(upstream: bool) {
    let d = scratch("read");
    let (fast, x) = (d.join("fast.bin"), d.join("x.bin"));
    let r = SimRadio::new(radio_cfg_for(upstream));
    let h = r.handle();
    let done = read_on(r, &fast, false);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.err.contains("path: the fast protocol"),
        "{}",
        done.text()
    );
    assert!(fast_ops(&h, 1) > 0 && fast_ops(&h, 2) > 0, "SUMS and READ");
    let r1: Vec<_> = h
        .log()
        .into_iter()
        .filter(|q| q.starts_with(b"R\x01"))
        .collect();
    assert!(r1.is_empty(), "no R 1 read on the fast path: {r1:02X?}");
    assert!(done.err.contains("read (fast):"), "{}", done.text());
    let r = SimRadio::new(radio_cfg_for(upstream));
    let hx = r.handle();
    let done = read_on(r, &x, true);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.err.contains("path: the X path (--cps)"));
    assert_eq!(fast_ops(&hx, 2), 0, "--cps: no READ");
    let (a, b) = (std::fs::read(&fast).unwrap(), std::fs::read(&x).unwrap());
    assert_eq!(a.len(), b.len());
    assert!(a == b, "the fast read and the X read differ");
    // the live VFO A is in both, as the radio shows it
    let live = h.live_vfo().unwrap();
    assert_eq!(&a[0x7590..0x7590 + live.len()], &live[..]);
}

#[test]
fn read_falls_back_without_cps_fast() {
    let d = scratch("readfb");
    let mut cfg = radio_cfg();
    cfg.cps_fast = false;
    let r = SimRadio::new(cfg);
    let h = r.handle();
    let done = read_on(r, &d.join("a.bin"), false);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.err.contains("note: the fast protocol's INFO failed"),
        "{}",
        done.text()
    );
    assert_eq!(fast_ops(&h, 2), 0);
    let x = d.join("x.bin");
    assert_eq!(read_on(SimRadio::new(radio_cfg()), &x, true).code, 0);
    assert_eq!(
        std::fs::read(d.join("a.bin")).unwrap(),
        std::fs::read(&x).unwrap()
    );
}

/// A radio that answers no debug link: the note says what failed, not that the features lack CPS_FAST.
#[test]
fn read_without_the_debug_link_says_why_it_takes_the_x_path() {
    let d = scratch("readnodl");
    let mut cfg = radio_cfg();
    cfg.debug_link = false;
    let done = read_on(SimRadio::new(cfg), &d.join("a.bin"), false);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(!done.err.contains("no CPS_FAST"), "{}", done.text());
    assert!(done.err.contains("note: "), "{}", done.text());
}

// --- codeplug write ---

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

/// A fresh backup path in `d` (a backup is never overwritten).
fn backup(d: &Path) -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    d.join(format!(
        "backup-{}.bin",
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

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

fn write_on<T: Transport + Simulated>(t: T, r: &WriteRequest, e: &mut WriteEnv<'_>) -> Done {
    let (mut o, mut er) = (Vec::new(), Vec::new());
    let code = run_write_with(
        move |_| Ok(ReadOnlyGuard::new(t)),
        "sim",
        r,
        e,
        &mut Cursor::new(Vec::new()),
        &mut o,
        &mut er,
    );
    Done {
        code,
        out: String::from_utf8(o).unwrap(),
        err: String::from_utf8(er).unwrap(),
    }
}

fn quiet(_: &[u8], _: &SimHandle) {}

/// The CODEPLUG op of a debug-link request frame, if it is one.
fn fast_op(b: &[u8]) -> Option<u8> {
    (b.len() > 6 && b[..3] == [0xA5, 0x5A, 0x1C]).then(|| b[6])
}

/// The radio's flash with the journal's two sectors (physical 0x719000..0x71B000) blanked: every rewrite changes them.
fn no_journal(flash: &[u8]) -> Vec<u8> {
    let mut f = flash.to_vec();
    f[0x71_9000..0x71_B000].fill(0);
    f
}

/// The 4 KB blocks (physical) where two flashes differ.
fn blocks_changed(a: &[u8], b: &[u8]) -> Vec<usize> {
    let mut v: Vec<usize> = a
        .iter()
        .zip(b)
        .enumerate()
        .filter(|(_, (x, y))| x != y)
        .map(|(i, _)| i / 4096 * 4096)
        .collect();
    v.dedup();
    v
}

/// The sectors a plan summary lists.
fn plan_sectors(out: &str) -> Vec<u32> {
    out.lines()
        .filter_map(|l| l.strip_prefix("  sector 0x"))
        .map(|l| u32::from_str_radix(&l[..5], 16).unwrap())
        .collect()
}

/// A file that changes channel 1 (sector 0x3000), the boot text (0x7000, which holds the live VFO A: the plan carries
/// the radio's own window) and the settings area (0xE000: a key added, so the firmware's keep rule judges it).
fn three_block_file(d: &Path) -> PathBuf {
    three_block_file_for(d, false)
}

fn three_block_file_for(d: &Path, upstream: bool) -> PathBuf {
    use dm32_codeplug::image::Image;
    use dm32_codeplug::keyring::{Key, KeyAlg};
    use dm32_codeplug::model::decode;
    let fam = if upstream {
        Family::Upstream
    } else {
        Family::Fork
    };
    let mut m = decode(&Image::from_bytes(&corpus_at_for(F432775, upstream)), fam);
    m.general.boot_line1 = "FAST PATH".into();
    if upstream {
        // the settings area: upstream keeps no keyring (a key added is not stored), so a channel's kind, whose tag
        // lives in that area, is the edit
        m.set_kind(2, Some(dm32_codeplug::tags::Kind::P25)).unwrap();
    } else {
        m.add_key(Key::new(KeyAlg::Dmr, 33, 0, &"5ee5".repeat(16)))
            .unwrap();
    }
    let f = d.join("want.bin");
    std::fs::write(&f, m.encode_in_place().unwrap().bytes()).unwrap();
    f
}

/// The fast write sends whole blocks through cps_fast.c's engine, and the radio ends up exactly as the X path leaves
/// it for the same plan: the same flash (the journal aside), the same live VFO, the settings area judged by the same
/// keep rule. Nothing outside the planned blocks changes.
#[test]
fn settings_block_and_vfo_rules() {
    settings_block_and_vfo_rules_on(false);
}

#[test]
fn settings_block_and_vfo_rules_upstream() {
    settings_block_and_vfo_rules_on(true);
}

fn settings_block_and_vfo_rules_on(upstream: bool) {
    let d = scratch("rules");
    let file = three_block_file_for(&d, upstream);
    let fast = Shared::new(radio_cfg_for(upstream));
    let live = fast.h.live_vfo();
    assert!(live.is_some(), "a VFO is set, so reads overlay VFO A");
    let before = fast.h.flash();
    let done = write_on(fast.port(quiet), &req(&file, &d, false), &mut env());
    assert_eq!(done.code, 0, "{}", done.text());
    let planned = plan_sectors(&done.out);
    for s in [0x3000, 0x7000, 0xE000] {
        assert!(planned.contains(&s), "0x{s:05X} planned: {}", done.text());
    }
    assert!(
        done.out
            .contains("written and verified over the fast protocol"),
        "{}",
        done.text()
    );
    assert!(done.err.contains("timing (fast):"), "{}", done.text());
    assert_eq!(fast.h.x_requests(), 0, "no X on the fast path");
    assert_eq!(
        fast.h.fast_requests(4) as usize,
        planned.len(),
        "one BLOCK per planned block"
    );
    assert_eq!(fast.h.fast_requests(7), 1, "one COMMIT");
    assert_eq!(fast.h.reloads(), 1);
    // nothing outside the planned blocks changed
    let after = fast.h.flash();
    let want_blocks: Vec<usize> = planned.iter().map(|&s| BASE + s as usize).collect();
    for b in blocks_changed(&no_journal(&before), &no_journal(&after)) {
        assert!(want_blocks.contains(&b), "block 0x{b:06X} changed");
    }
    // the radio's own rules: the live VFO as it was (the window sent is the one read), the settings area written
    assert_eq!(fast.h.live_vfo(), live);
    assert_eq!(fast.h.kv_kept(), 0);
    if upstream {
        // upstream's merge: no forced keys, a write with no base sends the file's whole valid area, so the radio
        // ends holding the file's settings area
        use dm32_codeplug::kv::{KV_ADDR, KV_SIZE};
        let want = std::fs::read(&file).unwrap();
        assert!(
            after[BASE + KV_ADDR..BASE + KV_ADDR + KV_SIZE] == want[KV_ADDR..KV_ADDR + KV_SIZE],
            "the settings area is the file's"
        );
    }
    // the X path, same radio, same file
    let x = Shared::new(radio_cfg_for(upstream));
    let done = write_on(x.port(quiet), &req(&file, &d, true), &mut env());
    assert_eq!(done.code, 0, "{}", done.text());
    assert_eq!(x.h.fast_requests(4), 0);
    assert!(
        no_journal(&x.h.flash()) == no_journal(&after),
        "fast and X differ"
    );
    assert_eq!(x.h.live_vfo(), fast.h.live_vfo());
    assert_eq!(x.h.vfo_settings_writes(), fast.h.vfo_settings_writes());
    // a second run finds nothing to write
    let done = write_on(fast.port(quiet), &req(&file, &d, false), &mut env());
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains("the radio already holds this codeplug"),
        "{}",
        done.text()
    );
}

/// A radio without CPS_FAST (or whose INFO fails) is written on the X path, with a one-line note, to the same flash.
#[test]
fn falls_back_without_cps_fast() {
    falls_back_without_cps_fast_on(false);
}

#[test]
fn falls_back_without_cps_fast_upstream() {
    falls_back_without_cps_fast_on(true);
}

fn falls_back_without_cps_fast_on(upstream: bool) {
    let d = scratch("fallback");
    let file = three_block_file_for(&d, upstream);
    let mut cfg = radio_cfg_for(upstream);
    cfg.version_text = cfg.version_text.replace("CPS_FAST", "NO_FAST");
    assert!(!cfg.version_text.contains("CPS_FAST"));
    let a = Shared::new(cfg);
    let done = write_on(a.port(quiet), &req(&file, &d, false), &mut env());
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.err
            .contains("note: the radio does not offer the fast protocol"),
        "{}",
        done.text()
    );
    assert_eq!(a.h.fast_requests(0), 0, "not even INFO for the path");
    assert!(a.h.x_requests() > 0);
    // INFO failing (built without the engine): the same
    let mut cfg = radio_cfg_for(upstream);
    cfg.cps_fast = false;
    let b = Shared::new(cfg);
    let done = write_on(b.port(quiet), &req(&file, &d, false), &mut env());
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.err.contains("note: the fast protocol's INFO failed"),
        "{}",
        done.text()
    );
    assert_eq!(b.h.fast_requests(4), 0);
    let fast = Shared::new(radio_cfg_for(upstream));
    assert_eq!(
        write_on(fast.port(quiet), &req(&file, &d, false), &mut env()).code,
        0
    );
    assert!(no_journal(&a.h.flash()) == no_journal(&fast.h.flash()));
    assert!(no_journal(&b.h.flash()) == no_journal(&fast.h.flash()));
}

/// The host stalls past the radio's 10 s session time-out between two blocks (a sleep): the next BLOCK is refused,
/// the message says what happened, and a re-run converges.
#[test]
fn session_timeout_mid_write() {
    session_timeout_mid_write_on(false);
}

#[test]
fn session_timeout_mid_write_upstream() {
    session_timeout_mid_write_on(true);
}

fn session_timeout_mid_write_on(upstream: bool) {
    let d = scratch("timeout");
    let file = three_block_file_for(&d, upstream);
    let radio = Shared::new(radio_cfg_for(upstream));
    let mut blocks = 0;
    let done = write_on(
        radio.port(move |b, h| {
            if fast_op(b) == Some(4) {
                blocks += 1;
                if blocks == 2 {
                    h.advance(11_000);
                }
            }
        }),
        &req(&file, &d, false),
        &mut env(),
    );
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(
        done.err.contains(rf_tui::fast_path::SESSION_ENDED),
        "{}",
        done.text()
    );
    assert!(done.err.contains("write it again"), "{}", done.text());
    let done = write_on(radio.port(quiet), &req(&file, &d, false), &mut env());
    assert_eq!(done.code, 0, "{}", done.text());
    let x = Shared::new(radio_cfg_for(upstream));
    assert_eq!(
        write_on(x.port(quiet), &req(&file, &d, true), &mut env()).code,
        0
    );
    assert!(no_journal(&radio.h.flash()) == no_journal(&x.h.flash()));
}

/// Lost answers and dropped frames inside the fast write converge in the same run (the guard's recovery), each to the
/// flash the X path gives.
#[test]
fn lost_answers_and_overruns_converge() {
    let d = scratch("lost");
    let file = three_block_file(&d);
    let x = Shared::new(radio_cfg());
    assert_eq!(
        write_on(x.port(quiet), &req(&file, &d, true), &mut env()).code,
        0
    );
    // (lost answers, dropped frames): a DATA answer in a window, a BLOCK answer, an END answer, a DATA frame
    type Ops = Vec<(u8, u32)>;
    let cases: [(Ops, Ops); 4] = [
        (vec![(5, 3)], vec![]),
        (vec![(4, 2)], vec![]),
        (vec![(6, 1)], vec![]),
        (vec![], vec![(5, 20)]),
    ];
    for (lose, drop) in cases {
        let mut cfg = radio_cfg();
        cfg.faults.lose_fast_answer = lose.clone();
        cfg.faults.drop_fast_frame = drop.clone();
        let radio = Shared::new(cfg);
        let done = write_on(radio.port(quiet), &req(&file, &d, false), &mut env());
        assert_eq!(done.code, 0, "{lose:?} {drop:?}\n{}", done.text());
        assert!(
            no_journal(&radio.h.flash()) == no_journal(&x.h.flash()),
            "{lose:?} {drop:?}"
        );
    }
}

/// A boot text (found by search) that makes block 0x7000, as the plan writes it on this radio, unframable for the fast
/// protocol: its BLOCK frame holds a hazard pair whatever the encoding (its CRC-32).
const HAZARD_BOOT_TEXT: &str = "Z019710";

/// A codeplug block the fast protocol can't frame goes over the X path in the same gated run, after the fast session's
/// COMMIT, as its own CPS session; the radio ends up as the X path alone leaves it.
#[test]
fn crc_hazard_block_goes_over_the_x_path_after_the_commit() {
    use dm32_codeplug::image::Image;
    use dm32_codeplug::model::decode;
    let d = scratch("hazard");
    let mut m = decode(&Image::from_bytes(&corpus_at(F432775)), Family::Fork);
    m.general.boot_line2 = HAZARD_BOOT_TEXT.into();
    let file = d.join("want.bin");
    std::fs::write(&file, m.encode_in_place().unwrap().bytes()).unwrap();
    let radio = Shared::new(radio_cfg());
    let before = radio.h.flash();
    let done = write_on(radio.port(quiet), &req(&file, &d, false), &mut env());
    assert_eq!(done.code, 0, "{}", done.text());
    assert_eq!(
        plan_sectors(&done.out),
        vec![0x3000, 0x7000],
        "{}",
        done.text()
    );
    assert!(
        done.out
            .contains("then over the X path, after the fast session's COMMIT: 1 sector the fast protocol can't frame (0x07000)"),
        "{}",
        done.text()
    );
    assert!(
        done.out.contains("1 block, and 1 sector over the X path"),
        "{}",
        done.text()
    );
    // one fast block (0x3000), committed; then X 1 of 0x7000 only, after the COMMIT
    assert_eq!(radio.h.fast_requests(4), 1);
    assert_eq!(radio.h.fast_requests(7), 1);
    let w = radio.h.written();
    let commit = w
        .iter()
        .position(|b| fast_op(b) == Some(7))
        .expect("a COMMIT");
    let first_x = w
        .iter()
        .position(|b| b.first() == Some(&b'X'))
        .expect("an X");
    assert!(commit < first_x, "the X session after the COMMIT");
    let x1: Vec<&Vec<u8>> = w
        .iter()
        .filter(|b| b.len() == 5 && b[0] == b'X' && b[1] == 1)
        .collect();
    assert!(!x1.is_empty());
    assert!(
        x1.iter().all(|b| b[2..5] == [0x00, 0x07, 0x07]),
        "{x1:02X?}"
    );
    assert!(
        w.iter().any(|b| b == &[0x43, 0x05]),
        "the X session closed with C 5"
    );
    // nothing but the two blocks changed, and as the X path alone would
    for b in blocks_changed(&no_journal(&before), &no_journal(&radio.h.flash())) {
        assert!([BASE + 0x3000, BASE + 0x7000].contains(&b), "0x{b:06X}");
    }
    let x = Shared::new(radio_cfg());
    assert_eq!(
        write_on(x.port(quiet), &req(&file, &d, true), &mut env()).code,
        0
    );
    assert!(no_journal(&radio.h.flash()) == no_journal(&x.h.flash()));
    assert_eq!(radio.h.live_vfo(), x.h.live_vfo());
}

// --- iddb write ---

/// Synthetic users (never RadioID data), as tests/iddb_cmd.rs makes them.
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

/// Image address of database page `p`.
fn page_addr(p: usize) -> u32 {
    let off = (p * PAGE) as u32;
    if off < iddb::AREA1_SIZE {
        iddb::AREA1 + off
    } else {
        iddb::AREA2 + off - iddb::AREA1_SIZE
    }
}

fn db_pages(recs: &[Record]) -> Vec<[u8; PAGE]> {
    iddb::encode_c(recs).unwrap().pages
}

fn db_file(d: &Path, name: &str, pages: &[[u8; PAGE]]) -> PathBuf {
    let p = d.join(name);
    std::fs::write(&p, pages.concat()).unwrap();
    p
}

/// A radio holding `pages` as its database.
fn radio_with_db(pages: &[[u8; PAGE]]) -> Shared {
    radio_with_db_for(false, pages)
}

fn radio_with_db_for(upstream: bool, pages: &[[u8; PAGE]]) -> Shared {
    let r = Shared::new(if upstream {
        SimConfig::upstream()
    } else {
        SimConfig::firmware_dm32()
    });
    for (p, b) in pages.iter().enumerate() {
        r.h.poke(BASE as u32 + page_addr(p), b);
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
    let (mut o, mut er) = (Vec::new(), Vec::new());
    let code = run_iddb_write_with(
        move |_| Ok(ReadOnlyGuard::new(t)),
        "sim",
        r,
        &mut ienv(),
        &mut Cursor::new(Vec::new()),
        &mut o,
        &mut er,
    );
    Done {
        code,
        out: String::from_utf8(o).unwrap(),
        err: String::from_utf8(er).unwrap(),
    }
}

/// The database pages the radio holds, `n` of them.
fn radio_pages(h: &SimHandle, n: usize) -> Vec<[u8; PAGE]> {
    let f = h.flash();
    (0..n)
        .map(|p| {
            let a = BASE + page_addr(p) as usize;
            f[a..a + PAGE].try_into().unwrap()
        })
        .collect()
}

/// The sectors (physical) of the `X 1` requests that reached the radio, in order.
fn x1_sectors(h: &SimHandle) -> Vec<u32> {
    h.written()
        .iter()
        .filter(|w| w.len() == 5 && w[0] == b'X' && w[1] == 1)
        .map(|w| u32::from_be_bytes([0, w[2], w[3], w[4]]) * 4096)
        .collect()
}

/// iddb-compact.md 4.3 over the fast protocol (cps-fast.md 7.1): page 0 erased in a session of its own and committed
/// (the radio re-reads: no database from then on), the changed pages in a second session, page 0 last in a third,
/// each verified by SUMS before its COMMIT; the same flash as the X path; and the same file again sends no BLOCK.
#[test]
fn iddb_fast_write_in_three_sessions_and_a_rewrite_sends_no_block() {
    iddb_fast_write_in_three_sessions_and_a_rewrite_sends_no_block_on(false);
}

#[test]
fn iddb_fast_write_in_three_sessions_and_a_rewrite_sends_no_block_upstream() {
    iddb_fast_write_in_three_sessions_and_a_rewrite_sends_no_block_on(true);
}

fn iddb_fast_write_in_three_sessions_and_a_rewrite_sends_no_block_on(upstream: bool) {
    let d = scratch("iddb");
    let old = db_pages(&users(300, 3_100_001));
    let recs = users(400, 3_200_001);
    let new = db_pages(&recs);
    let file = db_file(&d, "new.iddb", &new);
    let radio = radio_with_db_for(upstream, &old);
    assert_eq!(radio.h.heard(3_100_001).0, b'C');
    let before = radio.h.flash();
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let hs = seen.clone();
    let done = iwrite(
        radio.port(move |b, h| {
            if fast_op(b) == Some(3) {
                // at each BEGIN: the database format a call heard now finds
                hs.borrow_mut().push(h.heard(3_100_001).0);
            }
        }),
        &ireq(&file, &d, false),
    );
    let seen = seen.borrow().clone();
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.out.contains("written and verified"), "{}", done.text());
    assert!(
        done.out.contains("looked up on the radio as written"),
        "{}",
        done.text()
    );
    assert!(done.err.contains("timing (fast):"), "{}", done.text());
    // three sessions; the old database until the first COMMIT, none from then until the last
    assert_eq!(seen, vec![b'C', 0, 0], "{}", done.text());
    assert_eq!(radio.h.fast_requests(7), 3);
    assert_eq!(radio.h.x_requests(), 0);
    // the first BLOCK: page 0, blank
    let w = radio.h.written();
    let first = w.iter().find(|b| fast_op(b) == Some(4)).unwrap();
    assert_eq!(&first[7..11], &page_addr(0).to_le_bytes());
    assert_eq!(first[11], 2, "format 2: blank");
    // the radio holds the file; nothing outside the database pages changed
    assert_eq!(radio_pages(&radio.h, new.len()), new);
    let after = radio.h.flash();
    let db: Vec<usize> = (0..new.len().max(old.len()))
        .map(|p| BASE + page_addr(p) as usize)
        .collect();
    for b in blocks_changed(&no_journal(&before), &no_journal(&after)) {
        assert!(db.contains(&b), "block 0x{b:06X} changed");
    }
    // the X path from the same start: the same flash
    let x = radio_with_db_for(upstream, &old);
    let done = iwrite(x.port(quiet), &ireq(&file, &d, true));
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(no_journal(&x.h.flash()) == no_journal(&after));
    // the same file again: SUMS show every page equal, no BLOCK, no READ of a page the file holds
    let (blocks, reads) = (radio.h.fast_requests(4), radio.h.fast_requests(2));
    let done = iwrite(radio.port(quiet), &ireq(&file, &d, false));
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out
            .contains("the radio already holds this database: nothing was sent"),
        "{}",
        done.text()
    );
    assert_eq!(radio.h.fast_requests(4), blocks, "no BLOCK");
    // every page read is the file's (known by its CRC) or blank (the old database was smaller)
    assert!(old.len() <= new.len());
    assert_eq!(
        radio.h.fast_requests(2),
        reads,
        "no READ of a page equal to the file's"
    );
}

/// Users whose database's record page 5 can't be framed for the fast protocol as built (its BLOCK frame holds a
/// hazard pair whatever the encoding: found by search).
const PAD_FIRST: u32 = 3_109_850;
/// Users whose database's index page (page 1) can't be framed for the fast protocol (found by search); the X path
/// can frame it.
const INDEX_FIRST: u32 = 3_103_101;

/// A record page the fast protocol can't frame is sent with its last byte (past its records, never read by the radio:
/// dmr_iddb.c `compact_lookup` reads `count` records and stops) set so it can be: the radio's lookups are the file's,
/// the page differs from the file in that byte only, and the same file again finds nothing to write.
#[test]
fn iddb_record_page_hazard_is_padded() {
    let d = scratch("pad");
    let recs = users(400, PAD_FIRST);
    let pages = db_pages(&recs);
    assert!(
        dm32_proto::fast::preflight(&[(page_addr(5), &pages[5])]).is_err(),
        "the search's page 5 is unframable"
    );
    let file = db_file(&d, "pad.iddb", &pages);
    let radio = Shared::new(SimConfig::firmware_dm32());
    let done = iwrite(radio.port(quiet), &ireq(&file, &d, false));
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.out.contains("1 page padded"), "{}", done.text());
    assert_eq!(radio.h.x_requests(), 0, "no X path");
    let held = radio_pages(&radio.h, pages.len());
    for (p, (h, f)) in held.iter().zip(&pages).enumerate() {
        let diff: Vec<usize> = (0..PAGE).filter(|&i| h[i] != f[i]).collect();
        if p == 5 {
            assert_eq!(diff, vec![PAGE - 1], "page 5: the last byte only");
            assert_eq!(f[PAGE - 1], 0xFF);
        } else {
            assert!(diff.is_empty(), "page {p}");
        }
    }
    // the radio's reader finds every user as the file has them
    let fb = pages.concat();
    let fdb = iddb::decode_in(rf_tui::iddb_cmd::file_reader(&fb), iddb::DM32_OPENFW_END).unwrap();
    for r in &recs {
        let (fmt, count, text) = radio.h.heard(r.id);
        assert_eq!((fmt, count), (b'C', recs.len() as u32));
        assert_eq!(text, fdb.lookup(r.id), "ID {}", r.id);
        assert!(text.is_some());
    }
    // the same file again: nothing to write
    let blocks = radio.h.fast_requests(4);
    let done = iwrite(radio.port(quiet), &ireq(&file, &d, false));
    assert!(
        done.out
            .contains("the radio already holds this database: nothing was sent"),
        "{}",
        done.text()
    );
    assert_eq!(radio.h.fast_requests(4), blocks);
}

/// A non-record page (the index) the fast protocol can't frame goes over the X path after the middle session's
/// COMMIT, and page 0's final write follows it there (the X guard does not turn back into a fast one), closed with
/// `C 5`: the radio holds the file, as the X path alone leaves it.
#[test]
fn iddb_unframable_index_page_goes_over_the_x_path() {
    let d = scratch("xpage");
    let pages = db_pages(&users(400, INDEX_FIRST));
    assert!(dm32_proto::fast::preflight(&[(page_addr(1), &pages[1])]).is_err());
    let file = db_file(&d, "x.iddb", &pages);
    let radio = Shared::new(SimConfig::firmware_dm32());
    let done = iwrite(radio.port(quiet), &ireq(&file, &d, false));
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.out.contains("over the X path"), "{}", done.text());
    assert!(
        done.out.contains("looked up on the radio as written"),
        "{}",
        done.text()
    );
    assert_eq!(
        radio.h.fast_requests(7),
        2,
        "page 0's erase, the middle pages"
    );
    assert_eq!(
        x1_sectors(&radio.h),
        vec![BASE as u32 + page_addr(1), BASE as u32 + page_addr(0)]
    );
    let w = radio.h.written();
    let last_commit = w.iter().rposition(|b| fast_op(b) == Some(7)).unwrap();
    let first_x = w.iter().position(|b| b.first() == Some(&b'X')).unwrap();
    assert!(last_commit < first_x);
    assert_eq!(radio_pages(&radio.h, pages.len()), pages);
    let x = Shared::new(SimConfig::firmware_dm32());
    assert_eq!(iwrite(x.port(quiet), &ireq(&file, &d, true)).code, 0);
    assert!(no_journal(&x.h.flash()) == no_journal(&radio.h.flash()));
}

#[test]
fn iddb_falls_back_without_cps_fast() {
    let d = scratch("ifb");
    let pages = db_pages(&users(200, 3_100_001));
    let file = db_file(&d, "a.iddb", &pages);
    let mut cfg = SimConfig::firmware_dm32();
    cfg.version_text = cfg.version_text.replace("CPS_FAST", "NO_FAST");
    let radio = Shared::new(cfg);
    let done = iwrite(radio.port(quiet), &ireq(&file, &d, false));
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.err
            .contains("note: the radio does not offer the fast protocol"),
        "{}",
        done.text()
    );
    assert_eq!(radio.h.fast_requests(4), 0);
    assert_eq!(radio_pages(&radio.h, pages.len()), pages);
}

/// The sim's measure of a world-sized database write over the fast protocol (synthetic users, about the world file's
/// 1,150 pages), against the X path's on a model of the real link: 115200 baud (11.52 bytes a millisecond) and the X
/// path's 120 ms before every frame (its read-back's frames included). Not run by default (`--ignored`, in release).
#[test]
#[ignore]
fn world_iddb_timing_fast_vs_x() {
    let d = scratch("world");
    let recs = users(330_000, 1_000_001);
    let pages = db_pages(&recs);
    let file = db_file(&d, "world.iddb", &pages);
    let radio = Shared::new(SimConfig::firmware_dm32());
    let port = radio.port(quiet);
    let rx = port.rx.clone();
    let started = std::time::Instant::now();
    let done = iwrite(port, &ireq(&file, &d, false));
    let wall = started.elapsed().as_secs_f64();
    assert_eq!(done.code, 0, "{}", done.text());
    let tx: usize = radio.h.written().iter().map(Vec::len).sum();
    let frames = radio.h.written().len();
    let fast_wire = (tx + rx.get()) as f64 / 11_520.0;
    // the X path: per page X 1, its X 2 frames, X 3, an R 1 read-back of 4096 bytes (in 4096-byte reads), plus the
    // re-read before writing and the backup read (each 4096 bytes a page), each frame after 120 ms
    let mut x_frames = 0usize;
    let mut x_bytes = 0usize;
    let n = pages.len() + 1; // page 0 twice
    for (p, b) in pages.iter().enumerate() {
        let fr = dm32_proto::cps::merge_frames(page_addr(p), b).unwrap();
        x_frames += fr.len() + 2 + 1;
        x_bytes += fr.iter().map(Vec::len).sum::<usize>() * 2 + 16 + 4096 + 8;
    }
    x_frames += 1; // page 0's erase, roughly a page's frames
    x_bytes += 2 * n * (4096 + 8);
    let x_model = x_frames as f64 * 0.12 + x_bytes as f64 / 11_520.0 + 2.0 * n as f64 * 0.12;
    println!(
        "world iddb: {} pages, {} records; fast on the sim: {wall:.1} s wall, {tx} bytes out, {} bytes in, {frames} \
         writes, {fast_wire:.0} s on a 115200-baud wire; X path model: {x_frames} write frames, {x_bytes} bytes, \
         {x_model:.0} s",
        pages.len(),
        recs.len(),
        rx.get()
    );
    for l in done.err.lines().filter(|l| {
        l.starts_with("timing") || l.starts_with("read (fast): ") && l.contains("pages (")
    }) {
        println!("{l}");
    }
}

/// The hazard file's plan: block 0x3000 fast, sector 0x7000 over the X path.
fn hazard_file(d: &Path) -> PathBuf {
    use dm32_codeplug::image::Image;
    use dm32_codeplug::model::decode;
    let mut m = decode(&Image::from_bytes(&corpus_at(F432775)), Family::Fork);
    m.general.boot_line2 = HAZARD_BOOT_TEXT.into();
    let file = d.join("hazard.bin");
    std::fs::write(&file, m.encode_in_place().unwrap().bytes()).unwrap();
    file
}

/// The fast COMMIT fails (both COMMIT frames lost) with sectors still due over the X path: the write fails naming
/// them, never "written and verified", and sends no X.
#[test]
fn a_failed_commit_with_x_sectors_due_fails_naming_them() {
    let d = scratch("commitfail");
    let file = hazard_file(&d);
    let mut cfg = radio_cfg();
    cfg.faults.drop_fast_frame = vec![(7, 1), (7, 2)];
    let radio = Shared::new(cfg);
    let done = write_on(radio.port(quiet), &req(&file, &d, false), &mut env());
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(
        !done.err.contains("written and verified"),
        "{}",
        done.text()
    );
    assert!(
        !done.out.contains("written and verified"),
        "{}",
        done.text()
    );
    assert!(done.err.contains("not sent: 0x07000"), "{}", done.text());
    assert!(
        done.err.contains("the backup of what it held before"),
        "{}",
        done.text()
    );
    assert_eq!(radio.h.x_requests(), 0, "no X after a failed COMMIT");
    // a re-run converges to what the X path alone gives
    let done = write_on(radio.port(quiet), &req(&file, &d, false), &mut env());
    assert_eq!(done.code, 0, "{}", done.text());
    let x = Shared::new(radio_cfg());
    assert_eq!(
        write_on(x.port(quiet), &req(&file, &d, true), &mut env()).code,
        0
    );
    assert!(no_journal(&radio.h.flash()) == no_journal(&x.h.flash()));
}

/// A step's first block failing after BEGIN may have reached the flash (a FLASH refusal at END comes after the sector
/// was erased; an END whose answer was lost may have written it): never "nothing was written". In step 1 that is
/// OLD_OR_NONE_FAST (the fast path's own words for 5b's OLD_OR_NONE), in step 3 NONE_OR_NEW.
#[test]
fn iddb_a_failed_first_block_is_never_nothing_written() {
    use rf_tui::gates::iddb::{NONE_OR_NEW, OLD_OR_NONE, OLD_OR_NONE_FAST};
    let d = scratch("first");
    let old = db_pages(&users(300, 3_100_001));
    let new = db_pages(&users(400, 3_200_001));
    let file = db_file(&d, "new.iddb", &new);
    let page0 = page_addr(0);
    // step 1: page 0's erase refused once its session is open
    let radio = radio_with_db(&old);
    let done = iwrite(
        radio.port(move |b, h| {
            if fast_op(b) == Some(3) {
                h.set_faults(dm32_sim::Faults {
                    fast_refuse_blocks: vec![page0],
                    ..Default::default()
                });
            }
        }),
        &ireq(&file, &d, false),
    );
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(done.err.contains(OLD_OR_NONE_FAST), "{}", done.text());
    assert!(!done.err.contains(OLD_OR_NONE), "{}", done.text());
    assert!(!done.err.contains("nothing was written"), "{}", done.text());
    // step 3: page 0's final write refused at its BLOCK
    let radio = radio_with_db(&old);
    let mut begins = 0;
    let done = iwrite(
        radio.port(move |b, h| {
            if fast_op(b) == Some(3) {
                begins += 1;
                if begins == 3 {
                    h.set_faults(dm32_sim::Faults {
                        fast_refuse_blocks: vec![page0],
                        ..Default::default()
                    });
                }
            }
        }),
        &ireq(&file, &d, false),
    );
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(done.err.contains(NONE_OR_NEW), "{}", done.text());
    assert!(
        !done.err.contains(rf_tui::gates::iddb::NO_DATABASE_NOW),
        "{}",
        done.text()
    );
}

/// Step 1 cut on the fast path, at each point that can cut it: page 0's BLOCK refused (nothing reached the flash), END
/// refused FLASH (the radio's flash failed; the sim writes nothing for it, where the radio may leave the page partly
/// erased until a restart), every END answer lost (the erase went through, unacknowledged), and a power cut halfway
/// through END's erase of the page (the radio off with the page half erased; its journal finishes the erase at the
/// next boot). Each says OLD_OR_NONE_FAST, never the X path's "partly erased" OLD_OR_NONE. What the sim holds is
/// checked while it runs and after a restart: page 0 is the old page, or erased where the erase went through, and no
/// other page is touched. The test does not stage a half-erased page, so it does not pin the "partly erased until a
/// restart" wording beyond OLD_OR_NONE_FAST's own text.
#[test]
fn fast_cut_message_is_accurate() {
    use dm32_sim::{Faults, JournalStep, PowerCut};
    use rf_tui::gates::iddb::{OLD_OR_NONE, OLD_OR_NONE_FAST};
    assert!(OLD_OR_NONE_FAST.contains("Restart the radio"));
    let d = scratch("cutmsg");
    let old = db_pages(&users(300, 3_100_001));
    let new = db_pages(&users(400, 3_200_001));
    let file = db_file(&d, "new.iddb", &new);
    let page0 = page_addr(0);
    let cut = PowerCut {
        step: JournalStep::EraseTarget,
        nth_sector: 1,
    };
    // (what, the faults from BEGIN on, page 0 erased)
    let cases: [(&str, Faults, bool); 4] = [
        (
            // the sim writes nothing for it; on the radio the page may be partly erased until a restart, which the
            // message must tell the user to do first
            "END refused FLASH",
            Faults {
                fail_fast_end_flash: vec![1],
                ..Faults::default()
            },
            false,
        ),
        (
            "BLOCK refused",
            Faults {
                fast_refuse_blocks: vec![page0],
                ..Faults::default()
            },
            false,
        ),
        (
            "every END answer lost",
            Faults {
                lose_fast_answer: (1..=9).map(|k| (6, k)).collect(),
                ..Faults::default()
            },
            true,
        ),
        (
            "a power cut in the erase",
            Faults {
                power_cut: Some(cut),
                ..Faults::default()
            },
            true,
        ),
    ];
    for (what, faults, erased) in cases {
        let radio = radio_with_db(&old);
        let cut = faults.power_cut.is_some();
        let mut faults = Some(faults);
        let done = iwrite(
            radio.port(move |b, h| {
                // after the room gate's and the read's requests: from BEGIN on
                if fast_op(b) == Some(3)
                    && let Some(f) = faults.take()
                {
                    h.set_faults(f);
                }
            }),
            &ireq(&file, &d, false),
        );
        assert_eq!(done.code, EXIT_WRITE_FAILED, "{what}\n{}", done.text());
        assert!(
            done.err.contains(OLD_OR_NONE_FAST),
            "{what}\n{}",
            done.text()
        );
        assert!(!done.err.contains(OLD_OR_NONE), "{what}\n{}", done.text());
        if what == "END refused FLASH" {
            assert!(
                done.err.contains("refused: FLASH"),
                "{what}\n{}",
                done.text()
            );
        }
        assert_eq!(radio.h.fast_requests(7), 0, "{what}: no COMMIT");
        assert_eq!(radio.h.powered(), !cut, "{what}: the cut happened");
        for when in ["while it runs", "after a restart"] {
            if radio.h.powered() {
                let p0 = radio_pages(&radio.h, 1)[0];
                if erased {
                    assert!(p0 == [0xFF; PAGE], "{what}, {when}: page 0 erased");
                } else {
                    assert!(p0 == old[0], "{what}, {when}: page 0 as it was");
                }
                assert!(
                    radio_pages(&radio.h, old.len())[1..] == old[1..],
                    "{what}, {when}: no other page touched"
                );
            }
            radio.h.set_faults(Faults::default());
            radio.h.boot();
        }
    }
}

/// A byte lost on the line inside a pipelined DATA window (an overrun): the frame it was in fails the radio's CRC-16
/// and is not taken, so its answer never comes (and the frames after it are refused STREAM for the gap), the window
/// fails, and the block is sent again from BLOCK. Wherever the byte is lost (a header, a payload, a CRC; the first
/// frame, a middle one), the write ends verified with exactly the flash the X path gives: it never reports success
/// with other bytes in the flash.
#[test]
fn dropped_byte_mid_window_is_caught() {
    let d = scratch("dropbyte");
    let file = three_block_file(&d);
    let x = Shared::new(radio_cfg());
    assert_eq!(
        write_on(x.port(quiet), &req(&file, &d, true), &mut env()).code,
        0
    );
    for (n, i) in [(1, 3), (1, 7), (1, 40), (1, 140), (2, 68), (2, 200)] {
        let mut cfg = radio_cfg();
        cfg.faults.drop_fast_window_byte = Some((n, i));
        let radio = Shared::new(cfg);
        let done = write_on(radio.port(quiet), &req(&file, &d, false), &mut env());
        assert_eq!(done.code, 0, "write {n}, byte {i}\n{}", done.text());
        assert!(
            done.out.contains("written and verified"),
            "write {n}, byte {i}\n{}",
            done.text()
        );
        assert!(
            no_journal(&radio.h.flash()) == no_journal(&x.h.flash()),
            "write {n}, byte {i}: the flash differs from the X path's"
        );
        // the loss was felt: one block sent again from BLOCK
        let planned = plan_sectors(&done.out).len() as u32;
        assert_eq!(
            fast_ops(&radio.h, 4),
            planned + 1,
            "write {n}, byte {i}: one BLOCK again\n{}",
            done.text()
        );
    }
}

/// A BLOCK whose address is corrupted on the line in a way the debug link's CRC-16 does not catch (1 in 65,536
/// corruptions) writes the block's bytes to another block. The SUMS verify of the planned block catches it: the
/// write fails, names the block, and does not COMMIT. (The other block it landed on is outside the plan and is not
/// looked at by the verify. The radio bounds the address only by `block_ok`, not by the plan, so the run's backup
/// holds that block's old bytes only if it lands inside the span the backup covers.)
#[test]
fn wrong_address_caught_by_verify() {
    let d = scratch("misaddr");
    let file = d.join("want.bin");
    std::fs::write(&file, corpus_at(F432775)).unwrap();
    let mut cfg = radio_cfg();
    cfg.faults.misaddress_fast_block = Some((1, 0x4000));
    let radio = Shared::new(cfg);
    let before = radio.h.flash();
    let done = write_on(radio.port(quiet), &req(&file, &d, false), &mut env());
    assert_eq!(plan_sectors(&done.out), vec![0x3000], "{}", done.text());
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(
        !done.out.contains("written and verified"),
        "{}",
        done.text()
    );
    assert!(
        done.err
            .contains("the radio does not match what was written at 0x03"),
        "{}",
        done.text()
    );
    assert_eq!(fast_ops(&radio.h, 7), 0, "no COMMIT after a failed verify");
    let after = radio.h.flash();
    let blk = |f: &[u8], a: usize| f[BASE + a..BASE + a + 4096].to_vec();
    assert_eq!(
        blk(&after, 0x3000),
        blk(&before, 0x3000),
        "the planned block untouched"
    );
    assert_ne!(
        blk(&after, 0x4000),
        blk(&before, 0x4000),
        "the stray write landed"
    );
}

/// The refusal twins on an upstream radio: an image that is not one family's is refused before anything is sent. The
/// upstream corpus as it is holds a fork sign (channel 52 and a fork-format key); the fork's own corpus is the other
/// family's image.
#[test]
fn mixed_or_fork_image_to_the_upstream_radio_is_refused_upstream() {
    let d = scratch("mixed-upstream");
    for (name, base) in [("mixed", CORPUS_UPSTREAM), ("fork", CORPUS)] {
        let file = d.join(format!("{name}.bin"));
        let mut b = base.to_vec();
        b[0x37A1..0x37A4].copy_from_slice(&F432775);
        b[0x37A5..0x37A8].copy_from_slice(&F432775);
        std::fs::write(&file, b).unwrap();
        let radio = Shared::new(radio_cfg_for(true));
        let before = radio.h.flash();
        let done = write_on(radio.port(quiet), &req(&file, &d, false), &mut env());
        assert_ne!(done.code, 0, "{name}: {}", done.text());
        assert!(!done.out.contains("written"), "{name}: {}", done.text());
        assert!(
            done.err.to_lowercase().contains("nothing was sent"),
            "{name}: {}",
            done.text()
        );
        assert_eq!(radio.h.x_requests(), 0, "{name}");
        assert_eq!(radio.h.fast_requests(4), 0, "{name}: no BLOCK");
        assert!(before == radio.h.flash(), "{name}: the radio is as it was");
    }
}
