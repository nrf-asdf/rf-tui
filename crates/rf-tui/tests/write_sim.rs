//! The sector writer and verify (`rf_tui::write`) against the firmware-faithful sim, through the real `WriteGuard`
//! (built with `new_for_test`), and against the web app's own writer's trace (conformance/traces/write-fakecps.json).

use std::cell::RefCell;
use std::time::Duration;

use dm32_codeplug::image::{CODEPLUG_SPAN, EDITOR_REGIONS, Image};
use dm32_codeplug::plan::{PlanOpts, Run, plan, sectors, write_ranges};
use dm32_proto::cps::{CpsReader, CpsTiming, DM32_FLASH_BASE, expected_echo};
use dm32_proto::guard::{CPS_SESSION, ReadOnlyGuard, Step, WriteGuard};
use dm32_proto::testutil::TestGates;
use dm32_sim::journal::crc32;
use dm32_sim::{JournalStep, PowerCut, SimConfig, SimHandle, SimRadio, VfoSettings};
use rf_tui::write::{
    FailClass, Pacing, Progress, VerifyError, VerifyFailure, WriteFailure, WriteReport,
    verify_with, write_runs_with, write_verify_close,
};
use sha2::{Digest, Sha256};

const HOTSPOT: [u8; 6] = [0x75, 0x27, 0x43, 0x00, 0x75, 0x27];
const C5: [u8; 2] = [0x43, 0x05];

fn fw(c: SimConfig) -> (SimRadio, SimHandle) {
    let r = SimRadio::new(c);
    let h = r.handle();
    (r, h)
}

fn ranges(runs: &[Run]) -> Vec<(u32, u32)> {
    runs.iter()
        .map(|r| (r.addr, r.bytes.len() as u32))
        .collect()
}

/// A guard over the sim for these runs. 300 ms for an echo: the sim answers at once, and a lost reply should not
/// cost the test 3 s.
fn guard(r: SimRadio, runs: &[Run]) -> WriteGuard<SimRadio> {
    WriteGuard::new_for_test(ReadOnlyGuard::new(r), TestGates, &ranges(runs))
        .unwrap()
        .with_reply_timeout(Duration::from_millis(300))
}

/// A guard approving every write range, sector by sector (for a re-plan not known up front).
fn guard_all(r: SimRadio) -> WriteGuard<SimRadio> {
    let all: Vec<(u32, u32)> = write_ranges()
        .into_iter()
        .flat_map(|(a, b)| {
            (a / 4096 * 4096..b)
                .step_by(4096)
                .map(move |s| (s.max(a), (s + 4096).min(b)))
        })
        .map(|(s, e)| (s as u32, (e - s) as u32))
        .collect();
    WriteGuard::new_for_test(ReadOnlyGuard::new(r), TestGates, &all)
        .unwrap()
        .with_reply_timeout(Duration::from_millis(300))
}

fn read_timing() -> CpsTiming {
    CpsTiming {
        reply: Duration::from_millis(500),
        retry_waits: [Duration::from_millis(5); 4],
    }
}

/// The retry's wait moves the sim's clock instead of sleeping; every wait is recorded.
struct Waits {
    h: SimHandle,
    log: RefCell<Vec<Duration>>,
}

impl Waits {
    fn new(h: &SimHandle) -> Self {
        Self {
            h: h.clone(),
            log: RefCell::new(Vec::new()),
        }
    }
    fn pacing(&self) -> Pacing<'_> {
        Pacing {
            delay: Box::new(|d| {
                self.log.borrow_mut().push(d);
                self.h.advance(d.as_millis() as u32);
            }),
        }
    }
    fn waits(&self) -> Vec<Duration> {
        self.log.borrow().clone()
    }
}

fn run_all(
    g: &mut WriteGuard<SimRadio>,
    h: &SimHandle,
    runs: &[Run],
) -> Result<WriteReport, WriteFailure> {
    let w = Waits::new(h);
    write_verify_close(g, &fresh(h), runs, |_| {}, &mut w.pacing(), read_timing())
}

/// `have` as a fresh read gives it now: the editor regions (the write ranges' bytes are what verify compares), with
/// the live VFO A over 0x7590..0x75C8 as a read shows it, and 0xFF elsewhere, as `codeplug_cmd`'s read leaves the
/// rest.
fn fresh(h: &SimHandle) -> Image {
    let mut img = h.image();
    if let Some(live) = h.live_vfo() {
        img[0x7590..0x7590 + 56].copy_from_slice(&live);
    }
    let mut have = vec![0xFF; CODEPLUG_SPAN];
    for (a, b) in EDITOR_REGIONS {
        have[a..b].copy_from_slice(&img[a..b]);
    }
    Image::from_bytes(&have)
}

/// The image with every run applied.
fn applied(base: &[u8], runs: &[Run]) -> Vec<u8> {
    let mut img = base.to_vec();
    for r in runs {
        img[r.addr as usize..r.end() as usize].copy_from_slice(&r.bytes);
    }
    img
}

/// An image snapshot without the journal's two sectors (physical 0x719000..0x71B000), which every rewrite changes.
fn no_journal(img: &[u8]) -> Vec<u8> {
    let mut f = img.to_vec();
    f[0x1_9000..0x1_B000].fill(0);
    f
}

fn assert_image(h: &SimHandle, want: &[u8], what: &str) {
    let got = no_journal(&h.image());
    let want = no_journal(want);
    if got != want {
        let at = got.iter().zip(&want).position(|(a, b)| a != b).unwrap();
        panic!("{what}: the image differs first at 0x{at:05X}");
    }
}

fn c5_sent(h: &SimHandle) -> bool {
    h.log().iter().any(|r| r[..] == C5) || h.written().iter().any(|w| w[..] == C5)
}

/// Bytes 0x10..0x3F: no byte starts a request (R W X C D), and a step of one holds no hazard pair.
fn fill(len: usize, k: usize) -> Vec<u8> {
    (0..len).map(|i| 0x10 + ((i + k) % 0x30) as u8).collect()
}

fn hotspot() -> Vec<Run> {
    vec![Run {
        addr: 0x37A1,
        bytes: HOTSPOT.to_vec(),
    }]
}

/// Three sectors: two runs in 0x3000, a 300-byte run in 0x8000 (two frames), one at the end of 0x9000.
fn three_sectors() -> Vec<Run> {
    vec![
        Run {
            addr: 0x37A1,
            bytes: HOTSPOT.to_vec(),
        },
        Run {
            addr: 0x3900,
            bytes: fill(40, 1),
        },
        Run {
            addr: 0x8010,
            bytes: fill(300, 2),
        },
        Run {
            addr: 0x9F80,
            bytes: fill(128, 3),
        },
    ]
}

// --- success ---

#[test]
fn hotspot_writes_verifies_and_closes() {
    hotspot_writes_verifies_and_closes_on(SimConfig::firmware_dm32);
}

#[test]
fn hotspot_writes_verifies_and_closes_upstream() {
    hotspot_writes_verifies_and_closes_on(SimConfig::upstream);
}

fn hotspot_writes_verifies_and_closes_on(mk: fn() -> SimConfig) {
    let (r, h) = fw(mk());
    let before = h.image();
    let runs = hotspot();
    let mut g = guard(r, &runs);
    let mut seen = Vec::new();
    let w = Waits::new(&h);
    let report = write_verify_close(
        &mut g,
        &fresh(&h),
        &runs,
        |p| seen.push(p),
        &mut w.pacing(),
        read_timing(),
    )
    .unwrap();
    assert_eq!(
        report,
        WriteReport {
            sectors: vec![0x3000],
            frames: 1,
            bytes: 6,
            retries: 0
        }
    );
    assert_eq!(
        seen,
        [Progress {
            sector: 0x3000,
            sectors_done: 1,
            sectors_total: 1,
            bytes_done: 6,
            bytes_total: 6
        }]
    );
    assert_eq!(h.commits(), 1);
    assert_eq!(h.reloads(), 1, "C 5 sent and taken");
    assert!(c5_sent(&h));
    assert!(w.waits().is_empty());
    // the flash changed at 0x37A1..0x37A7 only
    let after = no_journal(&h.image());
    let before = no_journal(&before);
    let diff: Vec<usize> = (0..CODEPLUG_SPAN)
        .filter(|&i| after[i] != before[i])
        .collect();
    assert!(
        diff.iter().all(|&i| (0x37A1..0x37A7).contains(&i)),
        "{diff:X?}"
    );
    assert_eq!(&after[0x37A1..0x37A7], &HOTSPOT);
    // the order on the wire: X 1, X 2, X 3, the read-back (one whole sector), C 5
    let log = h.log();
    let kinds: Vec<&[u8]> = log.iter().map(|r| &r[..2]).collect();
    assert_eq!(
        kinds,
        [&[0x58, 1][..], &[0x58, 2], &[0x58, 3], &[0x52, 1], &C5]
    );
    assert_eq!(log[3], [0x52, 0x01, 0x00, 0x70, 0x30, 0x00, 0x10, 0x00]);
    assert_eq!(g.pending(), None);
    assert_eq!(h.pending(), None);
}

#[test]
fn three_sectors_in_ascending_order() {
    three_sectors_in_ascending_order_on(SimConfig::firmware_dm32);
}

#[test]
fn three_sectors_in_ascending_order_upstream() {
    three_sectors_in_ascending_order_on(SimConfig::upstream);
}

fn three_sectors_in_ascending_order_on(mk: fn() -> SimConfig) {
    let (r, h) = fw(mk());
    let before = h.image();
    let runs = three_sectors();
    let mut g = guard(r, &runs);
    let mut seen = Vec::new();
    let w = Waits::new(&h);
    let report = write_verify_close(
        &mut g,
        &fresh(&h),
        &runs,
        |p| seen.push(p),
        &mut w.pacing(),
        read_timing(),
    )
    .unwrap();
    assert_eq!(report.sectors, [0x3000, 0x8000, 0x9000]);
    assert_eq!(
        report.frames,
        1 + 1 + 2 + 1,
        "the 300-byte run is two frames"
    );
    assert_eq!(report.bytes, 6 + 40 + 300 + 128);
    assert_eq!(report.retries, 0);
    assert_eq!(
        seen.iter()
            .map(|p| (p.sector, p.sectors_done, p.bytes_done))
            .collect::<Vec<_>>(),
        [(0x3000, 1, 46), (0x8000, 2, 346), (0x9000, 3, 474)]
    );
    assert!(
        seen.iter()
            .all(|p| p.sectors_total == 3 && p.bytes_total == 474)
    );
    assert_eq!(h.commits(), 3);
    assert_eq!(h.reloads(), 1);
    assert_image(&h, &applied(&before, &runs), "three sectors");
    // every X 2 carries at most 255 bytes
    for f in h.log().iter().filter(|r| r[..2] == [0x58, 2]) {
        assert_eq!(f[6], 0);
        assert!(f.len() - 8 <= 255);
    }
    // X 1 ... X 3 per sector, sectors ascending, reads after the last X 3, C 5 last
    let log = h.log();
    let x1: Vec<&Vec<u8>> = log.iter().filter(|r| r[..2] == [0x58, 1]).collect();
    assert_eq!(
        x1,
        [
            &vec![0x58, 1, 0, 0x07, 0x03],
            &vec![0x58, 1, 0, 0x07, 0x08],
            &vec![0x58, 1, 0, 0x07, 0x09]
        ]
    );
    let last_x3 = log.iter().rposition(|r| r[..] == [0x58, 3]).unwrap();
    let reads: Vec<usize> = (0..log.len()).filter(|&i| log[i][0] == 0x52).collect();
    assert_eq!(reads.len(), 3, "one whole-sector read a sector");
    assert!(reads.iter().all(|&i| i > last_x3));
    assert_eq!(log.last().unwrap()[..], C5);
}

#[test]
fn a_badly_ordered_or_unframeable_plan_sends_nothing() {
    a_badly_ordered_or_unframeable_plan_sends_nothing_on(SimConfig::firmware_dm32);
}

#[test]
fn a_badly_ordered_or_unframeable_plan_sends_nothing_upstream() {
    a_badly_ordered_or_unframeable_plan_sends_nothing_on(SimConfig::upstream);
}

fn a_badly_ordered_or_unframeable_plan_sends_nothing_on(mk: fn() -> SimConfig) {
    let (r, h) = fw(mk());
    let mut runs = three_sectors();
    runs.swap(0, 2);
    let mut g = guard(r, &runs);
    let w = Waits::new(&h);
    let e = write_runs_with(&mut g, &runs, |_| {}, &mut w.pacing()).unwrap_err();
    assert_eq!(e.class, FailClass::Guard);
    // a run starting where no X 2 can start (low 16 bits 0x5801)
    let bad = vec![Run {
        addr: 0x5801,
        bytes: vec![0; 4],
    }];
    let e = write_runs_with(&mut g, &bad, |_| {}, &mut w.pacing()).unwrap_err();
    assert_eq!(
        (e.class, e.sector, e.last_committed),
        (FailClass::Hazard, 0x5000, None)
    );
    assert_eq!(h.x_requests(), 0);
    assert!(h.written().is_empty());
}

// --- faults ---

/// A power cut at every step of the journalled rewrite, in the only sector: the write fails with no answer, naming
/// the sector and no committed one; after a boot the sector is old or new, and a re-run converges.
#[test]
fn power_cut_at_every_journal_step_then_rerun_converges() {
    power_cut_at_every_journal_step_then_rerun_converges_on(SimConfig::firmware_dm32);
}

#[test]
fn power_cut_at_every_journal_step_then_rerun_converges_upstream() {
    power_cut_at_every_journal_step_then_rerun_converges_on(SimConfig::upstream);
}

fn power_cut_at_every_journal_step_then_rerun_converges_on(mk: fn() -> SimConfig) {
    for step in JournalStep::ALL {
        let (r, h) = fw(mk());
        let before = h.image();
        let runs = hotspot();
        let want = applied(&before, &runs);
        h.power_cut_at(Some(PowerCut {
            step,
            nth_sector: 1,
        }));
        let mut g = guard(r, &runs);
        let e = match run_all(&mut g, &h, &runs) {
            Err(WriteFailure::Write(e)) => e,
            other => panic!("{step:?}: {other:?}"),
        };
        assert_eq!(e.class, FailClass::NoAnswer, "{step:?}: {e}");
        assert_eq!((e.sector, e.last_committed), (0x3000, None), "{step:?}");
        assert_eq!(
            e.step,
            Some(Step::Prepare { sector: 0x3000 }),
            "{step:?}: the retry's X 1"
        );
        assert!(!c5_sent(&h), "{step:?}");
        h.power_cut_at(None);
        h.boot();
        let s = &h.image()[0x3000..0x4000];
        assert!(
            s == &before[0x3000..0x4000] || s == &want[0x3000..0x4000],
            "{step:?}: torn sector"
        );
        run_all(&mut g, &h, &runs).unwrap_or_else(|e| panic!("{step:?}: re-run: {e}"));
        assert_image(&h, &want, &format!("{step:?}"));
        assert_eq!(h.reloads(), 1, "{step:?}");
    }
}

/// The sub-command byte of every `X` request that reached the radio, in order.
fn xseq(h: &SimHandle) -> Vec<u8> {
    h.written()
        .iter()
        .filter(|w| w.first() == Some(&b'X'))
        .map(|w| w[1])
        .collect()
}

/// A lost `X 1` or `X 2` reply: the radio still holds the sector pending. The retry's `X 1` is refused, which drops
/// it (cps_openfw.c :413-417); that refused `X 1` is sent again 250 ms later and taken, so the write converges in the
/// same run: exactly one commit, and no `X 2` until an `X 1` was acknowledged.
#[test]
fn lost_x1_or_x2_reply_converges_through_the_refused_x1_retry() {
    for (nth, want) in [
        // X 1 (reply lost), X 1 refused (pending), X 1, X 2, X 3
        (1u32, vec![1u8, 1, 1, 2, 3]),
        // X 1, X 2 (reply lost), X 1 refused (pending), X 1, X 2, X 3
        (2, vec![1, 2, 1, 1, 2, 3]),
    ] {
        let mut c = SimConfig::firmware_dm32();
        c.faults.lose_reply_on_x = Some(nth);
        let (r, h) = fw(c);
        let before = h.image();
        let runs = hotspot();
        let mut g = guard(r, &runs);
        let w = Waits::new(&h);
        let report = write_verify_close(
            &mut g,
            &fresh(&h),
            &runs,
            |_| {},
            &mut w.pacing(),
            read_timing(),
        )
        .unwrap();
        assert_eq!(xseq(&h), want, "X {nth}");
        assert_eq!(
            report.retries, 2,
            "X {nth}: the sector's retry and the refused X 1 sent again"
        );
        assert_eq!(
            w.waits(),
            [Duration::from_millis(1500), Duration::from_millis(250)],
            "X {nth}: no answer waits 1500 ms, the refused X 1 250 ms"
        );
        assert_eq!(h.commits(), 1, "X {nth}");
        assert_eq!((h.pending(), g.pending()), (None, None), "X {nth}");
        assert_eq!(h.reloads(), 1, "X {nth}");
        assert_image(&h, &applied(&before, &runs), &format!("X {nth}"));
    }
}

/// The lost reply, then the retry's `X 1` refused three times in a row (the buffer taken meanwhile): the existing
/// refusal, nothing committed, nothing pending, no `X 2` after the first attempt; a re-run converges.
#[test]
fn lost_x1_reply_then_three_refused_x1s_fails_refused_then_rerun_converges() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.lose_reply_on_x = Some(1);
    let (r, h) = fw(c);
    let before = h.image();
    let runs = hotspot();
    let mut g = guard(r, &runs);
    let w = Waits::new(&h);
    let e = {
        // the lost-reply X 1 executed; arm the three refusals once the 1500 ms wait begins
        let log = std::cell::Cell::new(false);
        let mut p = Pacing {
            delay: Box::new(|d| {
                w.log.borrow_mut().push(d);
                h.advance(d.as_millis() as u32);
                if !log.replace(true) {
                    h.configure(|c| c.faults.refuse_next_x1 = 3);
                }
            }),
        };
        write_runs_with(&mut g, &runs, |_| {}, &mut p).unwrap_err()
    };
    assert_eq!(e.class, FailClass::Refused, "{e}");
    assert_eq!(e.step, Some(Step::Prepare { sector: 0x3000 }));
    assert_eq!(
        xseq(&h),
        [1, 1, 1, 1],
        "no X 2 after the lost-reply attempt"
    );
    assert_eq!(
        w.waits(),
        [
            Duration::from_millis(1500),
            Duration::from_millis(250),
            Duration::from_millis(250)
        ]
    );
    assert_eq!((h.pending(), g.pending()), (None, None));
    assert_eq!(h.commits(), 0);
    assert_image(&h, &before, "nothing committed");
    run_all(&mut g, &h, &runs).unwrap();
    assert_image(&h, &applied(&before, &runs), "re-run");
}

/// The retry count the user is shown is every resend: a refused `X 1` sent again counts, as does a sector's own retry.
#[test]
fn retry_count_includes_x1_resends() {
    // (refused X 1s, lost reply on the nth X, retries reported): two refusals are two resends; a lost X 1 reply is
    // one sector retry plus the retry's refused X 1 sent again
    for (refused, lost, want) in [(2u32, None, 2usize), (0, Some(1u32), 2)] {
        let mut c = SimConfig::firmware_dm32();
        c.faults.refuse_next_x1 = refused;
        c.faults.lose_reply_on_x = lost;
        let (r, h) = fw(c);
        let runs = hotspot();
        let mut g = guard(r, &runs);
        let w = Waits::new(&h);
        let report = write_verify_close(
            &mut g,
            &fresh(&h),
            &runs,
            |_| {},
            &mut w.pacing(),
            read_timing(),
        )
        .unwrap();
        assert_eq!(report.retries, want, "refused {refused}, lost {lost:?}");
    }
}

/// A lost `X 3` reply: the commit happened, nothing is pending, so the retry's `X 1` is taken and the sector is sent
/// again whole. The write converges in the same run.
#[test]
fn lost_x3_reply_retries_and_converges() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.lose_reply_on_x = Some(3);
    let (r, h) = fw(c);
    let before = h.image();
    let runs = hotspot();
    let mut g = guard(r, &runs);
    let w = Waits::new(&h);
    let report = write_verify_close(
        &mut g,
        &fresh(&h),
        &runs,
        |_| {},
        &mut w.pacing(),
        read_timing(),
    )
    .unwrap();
    assert_eq!(report.retries, 1);
    assert_eq!(report.frames, 2);
    assert_eq!(w.waits(), [Duration::from_millis(1500)]);
    assert_eq!(h.commits(), 2);
    assert_eq!(h.reloads(), 1);
    assert_image(&h, &applied(&before, &runs), "lost X 3 reply");
}

/// The nth `X` refused (the sector dropped): a refused `X 1` is sent again after 250 ms; a refused `X 2` or `X 3` is
/// the sector's retry, after 200 ms and a drain, from `X 1`. Either way it is one retry.
#[test]
fn refusal_on_the_nth_x_is_resent_or_retried() {
    for nth in 1..=3u32 {
        let mut c = SimConfig::firmware_dm32();
        c.faults.refuse_x = Some(nth);
        let (r, h) = fw(c);
        let before = h.image();
        let runs = hotspot();
        let mut g = guard(r, &runs);
        let w = Waits::new(&h);
        let report = write_verify_close(
            &mut g,
            &fresh(&h),
            &runs,
            |_| {},
            &mut w.pacing(),
            read_timing(),
        )
        .unwrap();
        let wait = if nth == 1 { 250 } else { 200 };
        assert_eq!(report.retries, 1, "X {nth}");
        assert_eq!(w.waits(), [Duration::from_millis(wait)], "X {nth}");
        assert_image(&h, &applied(&before, &runs), &format!("refused X {nth}"));
        assert_eq!(h.reloads(), 1);
    }
    // refused in the second sector of three: the first stays committed, the second is retried
    let mut c = SimConfig::firmware_dm32();
    c.faults.refuse_x = Some(6);
    let (r, h) = fw(c);
    let before = h.image();
    let runs = three_sectors();
    let mut g = guard(r, &runs);
    let report = run_all(&mut g, &h, &runs).unwrap();
    assert_eq!(report.retries, 1);
    assert_image(&h, &applied(&before, &runs), "refused in sector 2");
}

/// A refused `X 1` on all three tries: the error names the failing sector and the last committed one.
#[test]
fn refused_twice_names_the_last_committed_sector() {
    let mut c = SimConfig::firmware_dm32();
    c.buffer_held = false;
    let (r, h) = fw(c);
    let runs = three_sectors();
    let mut g = guard(r, &runs);
    // the first sector goes through; then the radio's buffer is taken (every X 1 refused)
    let w = Waits::new(&h);
    let hh = h.clone();
    let e = write_runs_with(
        &mut g,
        &runs,
        |p| {
            if p.sectors_done == 1 {
                hh.configure(|c| c.buffer_held = true);
            }
        },
        &mut w.pacing(),
    )
    .unwrap_err();
    assert_eq!(e.class, FailClass::Refused);
    assert_eq!((e.sector, e.last_committed), (0x8000, Some(0x3000)));
    let m = e.to_string();
    assert!(
        m.contains("sector 0x08000") && m.contains("last sector confirmed committed is 0x03000"),
        "{m}"
    );
    assert!(m.contains("wholly old or wholly new"), "{m}");
    // the refused X 1 is sent again twice, 250 ms apart, and then the refusal is final
    assert_eq!(
        w.waits(),
        [Duration::from_millis(250), Duration::from_millis(250)]
    );
    assert_eq!(h.commits(), 1);
    assert!(!c5_sent(&h));
}

/// `2D` noise before an `X 1` or `X 2` reply: the step executed but reads as a refusal and the guard drops its pending
/// sector, so the radio, which still holds its own, refuses the next `X 1`; that refusal drops it and the `X 1` sent
/// again after it is taken: the write converges in the same run, with exact `X` sequences. Noise before an `X 3`
/// reply (which committed) is an echo mismatch: the retry rewrites the sector and converges.
#[test]
fn noise_before_a_reply() {
    for (nth, want, waits) in [
        // X 1 (noise: the sector retry, 200 ms), X 1 refused (pending), X 1 taken after 250 ms, X 2, X 3
        (1u32, vec![1u8, 1, 1, 2, 3], vec![200u64, 250]),
        // X 1, X 2 (noise), then the sector retry: X 1 refused (pending), X 1 taken, X 2, X 3
        (2, vec![1, 2, 1, 1, 2, 3], vec![200, 250]),
    ] {
        let mut c = SimConfig::firmware_dm32();
        c.faults.noise_before_x = Some((nth, vec![0x2D]));
        let (r, h) = fw(c);
        let before = h.image();
        let runs = hotspot();
        let mut g = guard(r, &runs);
        let w = Waits::new(&h);
        write_runs_with(&mut g, &runs, |_| {}, &mut w.pacing()).unwrap();
        assert_eq!(xseq(&h), want, "X {nth}");
        assert_eq!(
            w.waits(),
            waits
                .iter()
                .map(|&m| Duration::from_millis(m))
                .collect::<Vec<_>>(),
            "X {nth}"
        );
        assert_eq!((h.pending(), g.pending()), (None, None), "X {nth}");
        assert_eq!(h.commits(), 1, "X {nth}");
        run_all(&mut g, &h, &runs).unwrap();
        assert_image(&h, &applied(&before, &runs), &format!("noise X {nth}"));
    }
    let mut c = SimConfig::firmware_dm32();
    c.faults.noise_before_x = Some((3, vec![0xFC]));
    let (r, h) = fw(c);
    let before = h.image();
    let runs = hotspot();
    let mut g = guard(r, &runs);
    let w = Waits::new(&h);
    let report = write_verify_close(
        &mut g,
        &fresh(&h),
        &runs,
        |_| {},
        &mut w.pacing(),
        read_timing(),
    )
    .unwrap();
    assert_eq!(report.retries, 1);
    assert_eq!(
        w.waits(),
        [Duration::from_millis(200)],
        "an echo mismatch waits as a refusal"
    );
    assert_image(&h, &applied(&before, &runs), "noise before X 3");
}

/// A late byte after a reply is drained before the next step (and before the verify's read), never read as a reply.
#[test]
fn late_byte_after_a_reply_is_drained() {
    for nth in 1..=3u32 {
        let mut c = SimConfig::firmware_dm32();
        c.faults.late_byte_after_x = Some((nth, 0xFC));
        let (r, h) = fw(c);
        let before = h.image();
        let runs = hotspot();
        let mut g = guard(r, &runs);
        let report = run_all(&mut g, &h, &runs).unwrap();
        assert_eq!(report.retries, 0, "X {nth}");
        assert_image(&h, &applied(&before, &runs), &format!("late byte X {nth}"));
        assert_eq!(h.reloads(), 1);
    }
}

/// A stall inside an `X 2`: the radio echoes `58 02` having merged only the part before the stall (here, inside the
/// header: nothing). Only verify sees it; `C 5` is not sent; a re-run converges.
#[test]
fn stall_mid_x2_fails_verify_then_rerun_converges() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.stall_in_x = Some((2, 4));
    let (r, h) = fw(c);
    let before = h.image();
    let runs = hotspot();
    let mut g = guard(r, &runs);
    match run_all(&mut g, &h, &runs) {
        Err(WriteFailure::Verify(e)) => {
            assert_eq!(
                e,
                VerifyError {
                    addr: 0x37A1,
                    failure: VerifyFailure::Mismatch
                }
            );
            assert_eq!(
                e.to_string(),
                "the radio does not match what was written at 0x037A1; the radio will load what it now holds when \
                 its session ends; write it again"
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(h.commits(), 1, "the echo was clean: committed unchanged");
    assert!(!c5_sent(&h), "no C 5 after a failed verify");
    assert_eq!(h.reloads(), 0);
    run_all(&mut g, &h, &runs).unwrap();
    assert_image(&h, &applied(&before, &runs), "re-run after the stall");
    assert_eq!(h.reloads(), 1);
}

/// The silent tail loss: a stall 100 bytes into a 255-byte `X 2` (past its header) merges the first 92 data bytes and
/// echoes `58 02`; the rest of the frame is junk to the shim. Verify names the first byte lost.
#[test]
fn stall_drops_an_x2_tail_and_verify_names_the_first_lost_byte() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.stall_in_x = Some((2, 100));
    let (r, h) = fw(c);
    let before = h.image();
    let runs = vec![Run {
        addr: 0x8010,
        bytes: fill(255, 7),
    }];
    let mut g = guard(r, &runs);
    match run_all(&mut g, &h, &runs) {
        Err(WriteFailure::Verify(e)) => assert_eq!(
            e,
            VerifyError {
                addr: 0x8010 + 92,
                failure: VerifyFailure::Mismatch
            }
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(&h.image()[0x8010..0x8010 + 92], &runs[0].bytes[..92]);
    assert!(!c5_sent(&h));
    run_all(&mut g, &h, &runs).unwrap();
    assert_image(&h, &applied(&before, &runs), "re-run after the tail loss");
}

/// The rewrite's compare fails (the target programmed short, its last byte left erased): `X 3` is refused, and the
/// retry's `X 1` loads the sector from the flash as it is (cps_openfw.c :418-419 `board.flash->read`), short byte and
/// all; the run merges over bytes that already match, so the retry's `X 3` takes the identical-sector skip. The run's
/// bytes are right and the web app's verify (runs only) would pass; the whole-sector verify names the short byte,
/// `C 5` is not sent, and a re-run's fresh plan writes it: the whole sector is then right.
#[test]
fn compare_failure_retry_fails_whole_sector_verify_then_replan_converges() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.fail_compare = Some(1);
    let (r, h) = fw(c);
    let before = h.image();
    let runs = hotspot();
    let want = applied(&before, &runs);
    assert_ne!(
        want[0x3FFF], 0xFF,
        "the synthetic byte is not already erased"
    );
    let mut g = guard_all(r);
    let w = Waits::new(&h);
    match write_verify_close(
        &mut g,
        &fresh(&h),
        &runs,
        |_| {},
        &mut w.pacing(),
        read_timing(),
    ) {
        Err(WriteFailure::Verify(e)) => assert_eq!(
            e,
            VerifyError {
                addr: 0x3FFF,
                failure: VerifyFailure::Mismatch
            }
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        w.waits(),
        [Duration::from_millis(200)],
        "one retry, after the refused X 3"
    );
    assert_eq!(
        h.sector_skips(),
        1,
        "the retry's commit was the identical-sector skip"
    );
    assert_eq!(
        &h.image()[0x37A1..0x37A7],
        &HOTSPOT,
        "the run itself is right"
    );
    assert_eq!(h.image()[0x3FFF], 0xFF);
    assert!(!c5_sent(&h));
    // the re-run: a fresh read, a fresh plan (only the short byte differs), the write, the whole-sector verify
    let have = fresh(&h);
    let replan = plan(&have, &Image::from_bytes(&want), &PlanOpts::default());
    assert_eq!(replan.len(), 1);
    assert_eq!((replan[0].addr, replan[0].bytes.len()), (0x3FFF, 1));
    run_all(&mut g, &h, &replan).unwrap();
    assert_image(&h, &want, "after the re-plan");
    assert_eq!(h.reloads(), 1);
    h.boot();
    assert_image(&h, &want, "after a boot");
}

/// The false failure verify accepts: a byte of a written sector outside the runs that differs from the `have` the
/// plan was made from (the radio changed it after the read) fails the verify, safely: nothing more is sent.
#[test]
fn a_non_run_byte_changed_since_the_read_fails_verify_safely() {
    let (r, h) = fw(SimConfig::firmware_dm32());
    let runs = hotspot();
    let mut g = guard(r, &runs);
    let have = fresh(&h);
    h.poke(0x70_3010, &[!h.image()[0x3010]]);
    let w = Waits::new(&h);
    match write_verify_close(&mut g, &have, &runs, |_| {}, &mut w.pacing(), read_timing()) {
        Err(WriteFailure::Verify(e)) => assert_eq!(e.addr, 0x3010),
        other => panic!("{other:?}"),
    }
    assert!(!c5_sent(&h));
}

/// A double lost reply: the first `X 2` is refused (the sector dropped), the retry's `X 1` is taken and its `X 2`'s
/// reply is lost. The write fails clearly (no answer, nothing committed) while the radio still holds the sector the
/// guard dropped. The re-run's first `X 1` is refused, which drops it; the re-run's retry then writes the sector.
#[test]
fn the_retrys_own_reply_lost_then_rerun_converges_on_its_retry() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.refuse_x = Some(2);
    c.faults.lose_replies_on_x = vec![4];
    let (r, h) = fw(c);
    let before = h.image();
    let runs = hotspot();
    let mut g = guard(r, &runs);
    let w = Waits::new(&h);
    let e = write_runs_with(&mut g, &runs, |_| {}, &mut w.pacing()).unwrap_err();
    assert_eq!(e.class, FailClass::NoAnswer, "{e}");
    assert_eq!((e.sector, e.last_committed), (0x3000, None));
    assert_eq!(
        e.step,
        Some(Step::Merge {
            addr: 0x37A1,
            len: 6
        })
    );
    assert_eq!(h.commits(), 0);
    assert!(!c5_sent(&h));
    assert_eq!(g.pending(), None, "the guard dropped it");
    assert_eq!(h.pending(), Some(0x70_3000), "the radio still holds it");
    let w = Waits::new(&h);
    let report = write_verify_close(
        &mut g,
        &fresh(&h),
        &runs,
        |_| {},
        &mut w.pacing(),
        read_timing(),
    )
    .unwrap();
    assert_eq!(
        report.retries, 1,
        "the re-run's first X 1 was refused, then sent again: one retry"
    );
    assert_eq!(w.waits(), [Duration::from_millis(250)]);
    assert_eq!((h.pending(), g.pending()), (None, None));
    assert_image(&h, &applied(&before, &runs), "re-run");
    assert_eq!(h.reloads(), 1);
}

/// A lost `X 3` reply and the retry's lost `X 3` reply: the sector was committed (twice) but the write cannot know,
/// so it fails as no answer and reports nothing written; nothing is pending, and a re-run converges.
#[test]
fn both_x3_replies_lost_fail_clearly_then_rerun_converges() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.lose_replies_on_x = vec![3, 6];
    let (r, h) = fw(c);
    let before = h.image();
    let runs = hotspot();
    let mut g = guard(r, &runs);
    let w = Waits::new(&h);
    let e = write_runs_with(&mut g, &runs, |_| {}, &mut w.pacing()).unwrap_err();
    assert_eq!(e.class, FailClass::NoAnswer);
    assert_eq!(e.step, Some(Step::Commit { sector: 0x3000 }));
    assert_eq!(e.last_committed, None, "nothing reported as written");
    assert_eq!(w.waits(), [Duration::from_millis(1500)]);
    assert_eq!((h.pending(), g.pending()), (None, None));
    assert!(!c5_sent(&h));
    run_all(&mut g, &h, &runs).unwrap();
    assert_image(&h, &applied(&before, &runs), "re-run");
}

/// Without the retry (the compare fails, then the radio is restarted before anything else is sent), the boot's
/// replay copies the journal's good copy over the target: the sector is exactly new.
#[test]
fn compare_failure_then_boot_replays_the_good_copy() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.fail_compare = Some(1);
    let (r, h) = fw(c);
    let before = h.image();
    let runs = hotspot();
    let mut g = guard(r, &runs);
    g.prepare(0x3000).unwrap();
    g.merge(0x37A1, &HOTSPOT).unwrap();
    assert!(g.commit().is_err());
    h.boot();
    assert_eq!(h.storage_stats().replays, 1);
    assert_image(&h, &applied(&before, &runs), "replayed");
}

/// The radio's shared buffer is held: every `X 1` refused, three tries; nothing written, no `C 5`. Freed, a re-run
/// converges.
#[test]
fn buffer_held_refuses_then_rerun_converges() {
    let mut c = SimConfig::firmware_dm32();
    c.buffer_held = true;
    let (r, h) = fw(c);
    let before = h.image();
    let runs = hotspot();
    let mut g = guard(r, &runs);
    let e = match run_all(&mut g, &h, &runs) {
        Err(WriteFailure::Write(e)) => e,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        (e.class, e.sector, e.last_committed),
        (FailClass::Refused, 0x3000, None)
    );
    assert_eq!(h.commits(), 0);
    assert!(!c5_sent(&h));
    assert_image(&h, &before, "nothing written");
    h.configure(|c| c.buffer_held = false);
    run_all(&mut g, &h, &runs).unwrap();
    assert_image(&h, &applied(&before, &runs), "re-run");
}

/// codeplug_kv.c's keep rule: the radio's settings area is newer than the one sent, so `X 3` is acknowledged and the
/// sector left as stored. Only verify sees it.
#[test]
fn keep_rule_commit_is_caught_by_verify() {
    fn kv_sector(version: u8, value: u8) -> Vec<u8> {
        let data = [0x01, 0x00, 0x01, 0x00, value];
        let mut s = vec![0xFF; 4096];
        s[0..4].copy_from_slice(b"RFKV");
        s[4] = version;
        s[5] = 16;
        s[6..8].copy_from_slice(&(data.len() as u16).to_le_bytes());
        s[8..12].copy_from_slice(&crc32(0, &data).to_le_bytes());
        s[16..16 + data.len()].copy_from_slice(&data);
        s
    }
    let (r, h) = fw(SimConfig::firmware_dm32());
    h.poke(0x70_E000, &kv_sector(2, 7));
    let older = kv_sector(1, 9);
    let runs = vec![Run {
        addr: 0xE000,
        bytes: older[..32].to_vec(),
    }];
    let mut g = guard(r, &runs);
    match run_all(&mut g, &h, &runs) {
        Err(WriteFailure::Verify(e)) => {
            assert_eq!(e.failure, VerifyFailure::Mismatch);
            assert_eq!(e.addr, 0xE004, "the version byte is the first that differs");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(h.kv_kept(), 1);
    assert_eq!(h.commits(), 1, "acknowledged as a commit");
    assert!(!c5_sent(&h));
}

fn vfo(rx_hz: u32) -> VfoSettings {
    VfoSettings {
        rx_hz,
        tx_hz: 0,
        mode: 0,
        bw_25k: false,
        rx_tone: Default::default(),
        tx_tone: Default::default(),
        power: 0xFF,
        color_code: 1,
        timeslot: 1,
    }
}

/// A run over the VFO window that carries `have`'s live-read window (as Task 7 sends it whenever it writes sector
/// 0x7000), with one changed byte before it.
fn vfo_window_run(have: &Image) -> Vec<Run> {
    let mut bytes = have.bytes()[0x7580..0x7610].to_vec();
    bytes[0] ^= 0x01;
    vec![Run {
        addr: 0x7580,
        bytes,
    }]
}

/// The VFO window is verified: with `have`'s live-read window sent back, the read-back (VFO A overlaid live,
/// 0x75C8..0x7600 raw) equals the expected bytes exactly. 0x7000..0x7500, outside the editor regions and 0xFF in
/// `have`, is not compared.
#[test]
fn a_write_of_sector_7000_with_haves_window_verifies_clean() {
    let (r, h) = fw(SimConfig::firmware_dm32().with_vfo(vfo(446_006_250)));
    let live = h.live_vfo().expect("a VFO is set");
    let have = fresh(&h);
    assert_eq!(&have.bytes()[0x7590..0x75C8], &live[..]);
    assert_eq!(have.bytes()[0x7000], 0xFF, "outside the editor regions");
    let runs = vfo_window_run(&have);
    let mut g = guard(r, &runs);
    let w = Waits::new(&h);
    write_verify_close(&mut g, &have, &runs, |_| {}, &mut w.pacing(), read_timing()).unwrap();
    assert_eq!(h.reloads(), 1);
    assert_eq!(h.live_vfo().unwrap(), live, "the VFO is left as it was");
}

/// An `X 2` tail cut inside 0x75C8..0x7600 (read raw) fails verify at the first byte lost; the web app's verify,
/// skipping the window, would have passed it.
#[test]
fn a_tail_cut_inside_the_vfo_window_fails_verify() {
    let mut c = SimConfig::firmware_dm32().with_vfo(vfo(446_006_250));
    c.faults.stall_in_x = Some((2, 8 + 20));
    let (r, h) = fw(c);
    let have = fresh(&h);
    let runs = vec![Run {
        addr: 0x75C8,
        bytes: fill(56, 9),
    }];
    assert!(runs[0].bytes[20..] != have.bytes()[0x75C8 + 20..0x7600]);
    let mut g = guard(r, &runs);
    let w = Waits::new(&h);
    match write_verify_close(&mut g, &have, &runs, |_| {}, &mut w.pacing(), read_timing()) {
        Err(WriteFailure::Verify(e)) => {
            assert_eq!(e.failure, VerifyFailure::Mismatch);
            let first_lost = (20..56)
                .find(|&i| runs[0].bytes[i] != have.bytes()[0x75C8 + i])
                .unwrap() as u32;
            assert_eq!(e.addr, 0x75C8 + first_lost);
        }
        other => panic!("{other:?}"),
    }
    assert!(!c5_sent(&h));
}

/// The user tunes the VFO on the keypad mid-write: VFO A reads back as the new VFO, not as `have`. Verify fails, safe
/// (no `C 5`; the user writes again).
#[test]
fn a_keypad_vfo_change_mid_write_fails_verify_safely() {
    let (r, h) = fw(SimConfig::firmware_dm32().with_vfo(vfo(446_006_250)));
    let have = fresh(&h);
    let runs = vfo_window_run(&have);
    let mut g = guard(r, &runs);
    let w = Waits::new(&h);
    let hh = h.clone();
    match write_verify_close(
        &mut g,
        &have,
        &runs,
        |_| hh.tune_vfo(vfo(145_500_000)),
        &mut w.pacing(),
        read_timing(),
    ) {
        Err(WriteFailure::Verify(e)) => {
            assert_eq!(e.failure, VerifyFailure::Mismatch);
            assert!((0x7590..0x75C8).contains(&e.addr), "0x{:X}", e.addr);
        }
        other => panic!("{other:?}"),
    }
    assert!(!c5_sent(&h));
}

/// An empty plan sends nothing, `C 5` included.
#[test]
fn an_empty_plan_sends_nothing() {
    let (r, h) = fw(SimConfig::firmware_dm32());
    let mut g = guard(r, &hotspot());
    let w = Waits::new(&h);
    let report = write_verify_close(
        &mut g,
        &fresh(&h),
        &[],
        |_| {},
        &mut w.pacing(),
        read_timing(),
    )
    .unwrap();
    assert_eq!(report, WriteReport::default());
    assert!(h.written().is_empty());
    assert_eq!(h.reloads(), 0);
}

/// The host stalls mid-sector past the session (here a guard whose session is zero, and the radio's 10 s passed by
/// hand): the guard has dropped the sector, so the next frame is refused locally. Class SessionExpired, no retry, a
/// clear message; a re-run converges.
#[test]
fn a_host_stall_mid_sector_is_session_expired_without_retry() {
    let (r, h) = fw(SimConfig::firmware_dm32());
    let before = h.image();
    let runs = hotspot();
    let g = guard(r, &runs).with_session_timeout(Duration::ZERO);
    let mut g = g;
    let w = Waits::new(&h);
    let e = write_runs_with(&mut g, &runs, |_| {}, &mut w.pacing()).unwrap_err();
    assert_eq!(e.class, FailClass::SessionExpired, "{e}");
    assert_eq!(e.last_committed, None);
    assert!(w.waits().is_empty(), "not retried");
    assert!(
        e.to_string().contains(
            "the radio's session expired mid-sector (the host was stalled); write it again"
        ),
        "{e}"
    );
    h.advance(10_001); // the radio's own session ends too
    assert_eq!(h.pending(), None);
    let mut g = g.with_session_timeout(CPS_SESSION);
    run_all(&mut g, &h, &runs).unwrap();
    assert_image(&h, &applied(&before, &runs), "re-run");
}

/// verify is public: a run that crosses a sector is an error naming it, not a panic, and nothing is read.
#[test]
fn verify_refuses_a_run_crossing_a_sector() {
    let (r, h) = fw(SimConfig::firmware_dm32());
    let runs = hotspot();
    let mut g = guard(r, &runs);
    let bad = vec![Run {
        addr: 0x3FF0,
        bytes: vec![0; 0x20],
    }];
    let e = verify_with(&mut g, &fresh(&h), &bad, read_timing()).unwrap_err();
    assert_eq!(
        e,
        VerifyError {
            addr: 0x3FF0,
            failure: VerifyFailure::BadRun
        }
    );
    assert!(h.written().is_empty());
    assert!(
        verify_with(&mut g, &fresh(&h), &[], read_timing()).is_ok(),
        "no runs: vacuously verified"
    );
    assert!(h.written().is_empty());
}

/// A power cut in sector k of n: the error names the last committed sector; after a boot, a fresh read and a fresh
/// plan write only what still differs, and the radio converges. Cut before the journal header is written, sector 2 is
/// old after the boot and is planned again; cut after it, the boot's replay finished sector 2 and only sector 3 is
/// left.
#[test]
fn power_cut_in_sector_two_of_three_then_replan_converges() {
    for (step, left) in [
        (JournalStep::EraseJ1, vec![0x8000u32, 0x9000]),
        (JournalStep::ProgramJ1, vec![0x8000, 0x9000]),
        (JournalStep::EraseTarget, vec![0x9000]),
        (JournalStep::ProgramDone, vec![0x9000]),
    ] {
        let (r, h) = fw(SimConfig::firmware_dm32());
        let before = h.image();
        let runs = three_sectors();
        let want = applied(&before, &runs);
        h.power_cut_at(Some(PowerCut {
            step,
            nth_sector: 2,
        }));
        // the guard approves every write range, sector by sector: the second plan is not known yet
        let all: Vec<(u32, u32)> = write_ranges()
            .into_iter()
            .flat_map(|(a, b)| {
                (a / 4096 * 4096..b)
                    .step_by(4096)
                    .map(move |s| (s.max(a), (s + 4096).min(b)))
            })
            .map(|(s, e)| (s as u32, (e - s) as u32))
            .collect();
        let mut g = WriteGuard::new_for_test(ReadOnlyGuard::new(r), TestGates, &all)
            .unwrap()
            .with_reply_timeout(Duration::from_millis(300));
        let e = match run_all(&mut g, &h, &runs) {
            Err(WriteFailure::Write(e)) => e,
            other => panic!("{step:?}: {other:?}"),
        };
        assert_eq!(
            (e.sector, e.last_committed),
            (0x8000, Some(0x3000)),
            "{step:?}"
        );
        assert_eq!(e.class, FailClass::NoAnswer, "{step:?}");
        assert!(!c5_sent(&h));
        h.power_cut_at(None);
        h.boot();
        // the fresh read, through the guard, of every editor region
        let mut have = vec![0xFF; CODEPLUG_SPAN];
        {
            let mut rd = CpsReader::new(&mut g, read_timing());
            for (a, b) in EDITOR_REGIONS {
                let got = rd
                    .read_range(
                        1,
                        DM32_FLASH_BASE + a as u32,
                        (b - a) as u32,
                        0x8000,
                        &mut |_, _| {},
                    )
                    .unwrap();
                have[a..b].copy_from_slice(&got);
            }
        }
        let replan = plan(
            &Image::from_bytes(&have),
            &Image::from_bytes(&want),
            &PlanOpts::default(),
        );
        assert_eq!(
            sectors(&replan),
            left,
            "{step:?}: the committed sectors are not written again"
        );
        let report = run_all(&mut g, &h, &replan).unwrap();
        assert_eq!(report.sectors, left, "{step:?}");
        assert_image(&h, &want, &format!("{step:?}: after the re-plan"));
        assert_eq!(h.reloads(), 1, "{step:?}");
    }
}

/// `C 5` is never sent when verify fails: from the sim's own log of every request it handled and every write.
#[test]
fn c5_never_sent_when_verify_fails() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.stall_in_x = Some((2, 4));
    let (r, h) = fw(c);
    let runs = hotspot();
    let mut g = guard(r, &runs);
    assert!(matches!(
        run_all(&mut g, &h, &runs),
        Err(WriteFailure::Verify(_))
    ));
    assert!(
        !h.log()
            .iter()
            .any(|r| r.first() == Some(&0x43) && r.get(1) == Some(&0x05))
    );
    assert!(!h.written().iter().any(|w| w.windows(2).any(|p| p == C5)));
    assert_eq!(h.reloads(), 0);
    // not sending C 5 protects nothing: the radio's session ends 10 s after the last byte, and end_session() loads
    // the codeplug as C 5 would, since a sector was committed (cps_openfw.c :98-104, :698-700)
    h.advance(10_001);
    assert_eq!(
        h.reloads(),
        1,
        "the radio loaded what it holds when its session ended"
    );
    assert!(!c5_sent(&h));
    // and C 5 is the last thing sent when verify passes
    let (r, h) = fw(SimConfig::firmware_dm32());
    let mut g = guard(r, &runs);
    run_all(&mut g, &h, &runs).unwrap();
    assert_eq!(h.written().last().unwrap()[..], C5);
    assert_eq!(h.written().iter().filter(|w| w[..] == C5).count(), 1);
}

// --- the web app's writer: conformance/traces/write-fakecps.json ---

const TRACE: &str = include_str!("../../../conformance/traces/write-fakecps.json");

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// For each case of the web app's writer against its own fake: the Rust writer, against the sim holding the same
/// image, sends exactly its `X` and `C` frames (where every run is at most 255 bytes and hazard-free), puts its reads
/// in the same place (after the last `X 3`, before `C 5`), and leaves every touched sector with the same bytes.
#[test]
fn the_web_apps_writer_trace() {
    let t: serde_json::Value = serde_json::from_str(TRACE).unwrap();
    let img = dm32_sim::synthetic_image(0x20000, 0x1234_5678);
    assert_eq!(
        t["image"]["sha256"].as_str().unwrap(),
        hex(&Sha256::digest(&img))
    );
    let cases = t["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 3);
    let mut equal = 0;
    for c in cases {
        let name = c["name"].as_str().unwrap();
        let runs: Vec<Run> = c["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| Run {
                addr: r[0].as_u64().unwrap() as u32,
                bytes: unhex(r[1].as_str().unwrap()),
            })
            .collect();
        let js: Vec<(Vec<u8>, Vec<u8>)> = c["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    unhex(e["tx"].as_str().unwrap()),
                    unhex(e["rx"].as_str().unwrap()),
                )
            })
            .collect();
        let (r, h) = fw(SimConfig::firmware_dm32());
        assert!(
            h.image()[..0x20000] == img[..],
            "the sim starts from the fake's image"
        );
        let mut g = guard(r, &runs);
        run_all(&mut g, &h, &runs).unwrap_or_else(|e| panic!("{name}: {e}"));
        let ours = h.written();
        let writes = |v: &[Vec<u8>]| -> Vec<Vec<u8>> {
            v.iter().filter(|f| f[0] != 0x52).cloned().collect()
        };
        let js_tx: Vec<Vec<u8>> = js.iter().map(|(tx, _)| tx.clone()).collect();
        // the fake gave each X and C its exact echo, as the sim does
        for (tx, rx) in js.iter().filter(|(tx, _)| tx[0] != 0x52) {
            assert_eq!(&rx[..], expected_echo(tx).unwrap(), "{name}: {}", hex(tx));
        }
        if c["frames_equal"].as_bool().unwrap() {
            assert_eq!(
                writes(&ours).iter().map(|f| hex(f)).collect::<Vec<_>>(),
                writes(&js_tx).iter().map(|f| hex(f)).collect::<Vec<_>>(),
                "{name}: X and C frames"
            );
            equal += 1;
        } else {
            assert_ne!(
                writes(&ours),
                writes(&js_tx),
                "{name}: frames should differ"
            );
        }
        // reads only between the last X 3 and the C 5, in both
        for (who, v) in [("ours", &ours), ("js", &js_tx)] {
            let last_x3 = v.iter().rposition(|f| f[..] == [0x58, 3]).unwrap();
            let c5 = v.iter().position(|f| f[..] == C5).unwrap();
            assert_eq!(c5, v.len() - 1, "{name} {who}: C 5 last");
            for (i, f) in v.iter().enumerate() {
                if f[0] == 0x52 {
                    assert!(i > last_x3 && i < c5, "{name} {who}: read at {i}");
                }
            }
        }
        // the flash effect
        for s in c["sectors"].as_array().unwrap() {
            let sector = s[0].as_u64().unwrap() as usize;
            let got = Sha256::digest(&h.image()[sector..sector + 4096]);
            assert_eq!(
                hex(&got),
                s[1].as_str().unwrap(),
                "{name}: sector 0x{sector:05X}"
            );
        }
        assert_eq!(h.commits(), c["commits"].as_u64().unwrap() as u32, "{name}");
        assert_eq!(h.reloads(), c["reloads"].as_u64().unwrap() as u32, "{name}");
    }
    assert_eq!(equal, 2);
}
