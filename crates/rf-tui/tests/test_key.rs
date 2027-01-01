//! `test key`: key up where the radio is now (a channel or the VFO, FM or DMR) through the on-air frame, against the
//! simulated radio only (never a serial port).
//!
//! The codeplug is the synthetic conformance corpus (never a real one): zone 0 "Local FM" (1 "Simplex 1" 146.520
//! simplex, 2 "CTCSS Rpt" RX 147.000 TX 147.600, 6 "RX Only"), zone 1 "Digital" (7 "DMR TS1" RX 438.100 TX 431.500,
//! talk target TG 91), own ID 9990001. The sim starts on zone 0, channel 1.

#[path = "common/bin.rs"]
mod isolated;
use std::io::{BufRead, Cursor};
use std::time::Duration;

use clap::Parser;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::Timing;
use dm32_proto::transport::Transport;
use dm32_proto::view;
use dm32_sim::{Fence, LiveVfo, SimConfig, SimHandle, SimRadio, TxTones};
use rf_tui::confirm::Tty;
use rf_tui::live_cmd::{LiveCmd, LiveEnv, run_live_with};
use rf_tui::test_cmd::{TestCmd, run_test_with};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const T: Duration = Duration::from_millis(400);

const PTT: u8 = 0x07;
const RADIO: u8 = 0x0A;
const RELEASE: [u8; 3] = [0x00, 0x10, 0x27];

type Rule<'a> = Box<dyn FnMut(&(u8, Vec<u8>), &SimHandle) + 'a>;

/// A borrowed sim radio, with an optional hook run after each frame reaches it.
struct Line<'a> {
    r: &'a mut SimRadio,
    h: SimHandle,
    after: Option<Rule<'a>>,
    fault: Option<FaultRule<'a>>,
}

/// What a faulty line does with a frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    Pass,
    /// The bytes never reach the radio; the write fails.
    Lose,
    /// The radio gets them, then the host panics.
    PanicAfter,
}

type FaultRule<'a> = Box<dyn FnMut(&(u8, Vec<u8>)) -> Fault + 'a>;

impl<'a> Line<'a> {
    fn new(r: &'a mut SimRadio) -> Self {
        let h = r.handle();
        Self {
            r,
            h,
            after: None,
            fault: None,
        }
    }
    fn with(r: &'a mut SimRadio, f: impl FnMut(&(u8, Vec<u8>), &SimHandle) + 'a) -> Self {
        let h = r.handle();
        Self {
            r,
            h,
            after: Some(Box::new(f)),
            fault: None,
        }
    }
    /// A line that loses a frame, or panics after one, as `f` says.
    fn faulty(r: &'a mut SimRadio, f: impl FnMut(&(u8, Vec<u8>)) -> Fault + 'a) -> Self {
        let h = r.handle();
        Self {
            r,
            h,
            after: None,
            fault: Some(Box::new(f)),
        }
    }
}

fn decode(w: &[u8]) -> Option<(u8, Vec<u8>)> {
    (w.len() >= 8 && w[..2] == [0xA5, 0x5A]).then(|| {
        let n = usize::from(u16::from_le_bytes([w[4], w[5]]));
        (w[2], w[6..6 + n].to_vec())
    })
}

impl Transport for Line<'_> {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        let fault = match (decode(b), &mut self.fault) {
            (Some(f), Some(rule)) => rule(&f),
            _ => Fault::Pass,
        };
        if fault == Fault::Lose {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "simulated line fault",
            ));
        }
        self.r.write_all(b)?;
        if fault == Fault::PanicAfter {
            panic!("injected panic after a frame was sent");
        }
        if let (Some(f), Some(after)) = (decode(b), &mut self.after) {
            after(&f, &self.h);
        }
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.r.read(buf, timeout)
    }
}

fn frames(h: &SimHandle) -> Vec<(u8, Vec<u8>)> {
    h.written().iter().filter_map(|w| decode(w)).collect()
}
fn is_ptt_down(f: &(u8, Vec<u8>)) -> bool {
    f.0 == PTT && f.1.first() == Some(&1)
}
fn is_release(f: &(u8, Vec<u8>)) -> bool {
    f.0 == PTT && f.1 == RELEASE
}
fn is_block(f: &(u8, Vec<u8>)) -> bool {
    f.0 == RADIO && f.1 == [35, 1, 0]
}
fn is_fence_one(f: &(u8, Vec<u8>)) -> bool {
    f.0 == RADIO && f.1.len() == 7 && f.1[..3] == [35, 0, 1]
}
fn is_tone(f: &(u8, Vec<u8>), on: u8) -> bool {
    f.0 == RADIO && f.1 == [33, on]
}
/// RADIO op 23 on, `[23, 1, max_ms lo, max_ms hi]`.
fn is_burst_on(f: &(u8, Vec<u8>)) -> bool {
    f.0 == RADIO && f.1.len() == 4 && f.1[..2] == [23, 1]
}
fn is_burst_off(f: &(u8, Vec<u8>)) -> bool {
    f.0 == RADIO && f.1 == [23, 0]
}
fn is_op_23(f: &(u8, Vec<u8>)) -> bool {
    f.0 == RADIO && f.1.first() == Some(&23)
}
fn is_tx_class(f: &(u8, Vec<u8>)) -> bool {
    f.0 == PTT
        || is_fence_one(f)
        || (f.0 == RADIO && f.1 == [35, 0, 0])
        || (f.0 == RADIO && f.1.first() == Some(&33))
        || is_op_23(f)
}
/// Any control request at all (KEY, PTT, RADIO): a refusal "with nothing sent" sends none.
fn is_control(f: &(u8, Vec<u8>)) -> bool {
    matches!(f.0, 0x06 | PTT | RADIO)
}

#[derive(Parser)]
struct TestCli {
    #[command(subcommand)]
    cmd: TestCmd,
}

#[derive(Parser)]
struct LiveCli {
    #[command(subcommand)]
    cmd: LiveCmd,
}

struct Run {
    code: i32,
    out: String,
    err: String,
}

impl Run {
    fn text(&self) -> String {
        format!(
            "exit {}\n--- out\n{}--- err\n{}",
            self.code, self.out, self.err
        )
    }
}

fn env<'a>(
    reader: &'a mut Cursor<Vec<u8>>,
    ttys: (bool, bool),
    stop: &'a dyn Fn() -> bool,
) -> LiveEnv<'a> {
    LiveEnv {
        known_good: rf_tui::compat::embedded_list(),
        timing: Timing::default(),
        timeout: T,
        input: Tty::new(reader as &mut dyn BufRead, ttys.0).answered_after(Duration::from_secs(2)),
        stdout_tty: ttys.1,
        poll: Duration::from_millis(250),
        stop,
        on_confirmed: &|| Ok(()),
    }
}

fn live<X: Transport>(t: X, args: &[&str]) -> Run {
    let mut v = vec!["live"];
    v.extend_from_slice(args);
    v.extend_from_slice(&["--port", "sim"]);
    let cmd = LiveCli::try_parse_from(v).expect("parses").cmd;
    let mut reader = Cursor::new(Vec::new());
    let mut e = env(&mut reader, (false, false), &|| false);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_live_with(
        |_| Ok(ReadOnlyGuard::new(t)),
        &cmd,
        &mut e,
        &mut out,
        &mut err,
    );
    Run {
        code,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

/// `test key <args> --port sim` over `t`, `input` typed, stdin and stdout terminals as `ttys`.
fn key_with<X: Transport>(t: X, args: &[&str], input: &str, ttys: (bool, bool)) -> Run {
    let mut v = vec!["test", "key"];
    v.extend_from_slice(args);
    v.extend_from_slice(&["--port", "sim"]);
    let cmd = TestCli::try_parse_from(v).expect("parses").cmd;
    let mut reader = Cursor::new(input.as_bytes().to_vec());
    let mut e = env(&mut reader, ttys, &|| false);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_test_with(
        |_| Ok(ReadOnlyGuard::new(t)),
        &cmd,
        &mut e,
        &mut out,
        &mut err,
    );
    Run {
        code,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

fn key<X: Transport>(t: X, args: &[&str]) -> Run {
    key_with(t, args, "transmit\n", (true, true))
}

/// The radio on zone 0, channel 1 "Simplex 1" (FM, 146.520).
fn fm_radio() -> (SimRadio, SimHandle) {
    let r = SimRadio::new(SimConfig::firmware_dm32().with_codeplug(CORPUS));
    let h = r.handle();
    (r, h)
}

/// The radio moved by hand-like `live` commands (they leave the fence blocking).
fn radio_at(args: &[&str]) -> (SimRadio, SimHandle) {
    let (mut r, h) = fm_radio();
    let o = live(Line::new(&mut r), args);
    assert_eq!(o.code, 0, "{}", o.text());
    (r, h)
}

fn core_key(r: &mut SimRadio, k: &str) -> String {
    view::read_section(r, T, view::SECTION_CORE, "core")
        .unwrap()
        .get(k)
        .unwrap_or_else(|| panic!("core has {k}"))
        .to_string()
}

/// After a run that keyed: PTT up, then the fence blocked, then confirmed in the view; the fence blocking now.
fn assert_released_then_reblocked(h: &SimHandle) {
    assert!(!h.ptt_down(), "PTT is up");
    assert!(h.fence().block, "the fence is blocking: {:?}", h.fence());
    let f = frames(h);
    let down = f.iter().rposition(is_ptt_down).expect("PTT went down");
    let rel = down + f[down..].iter().position(is_release).expect("then PTT up");
    let blk = rel
        + f[rel..]
            .iter()
            .position(is_block)
            .expect("then the fence blocked");
    assert!(
        f[blk..]
            .iter()
            .any(|x| x.0 == 0x09 && x.1 == [view::SECTION_CORE])
    );
}

/// The one frequency the fence was opened to, from the frame sent.
fn fenced_hz(h: &SimHandle) -> Vec<u32> {
    frames(h)
        .into_iter()
        .filter(is_fence_one)
        .map(|f| u32::from_le_bytes([f.1[3], f.1[4], f.1[5], f.1[6]]))
        .collect()
}

// ---- passes ----

#[test]
fn fm_simplex_channel_keys_and_passes() {
    let (mut r, h) = fm_radio();
    let o = key(Line::new(&mut r), &["--seconds", "1"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(o.out.contains("key: PASS"), "{}", o.out);
    // the plan: both frequencies, the mode, the lowest power, the microphone
    assert!(o.out.contains("146.520000 MHz"), "{}", o.out);
    assert!(o.out.contains("receive:"), "{}", o.out);
    assert!(o.out.contains("mode:        fm"), "{}", o.out);
    assert!(o.out.contains("L- (level 1 of 5"), "{}", o.out);
    assert!(o.out.contains("the microphone"), "{}", o.out);
    // the evidence: TX seen, for how long, the fence's refusals, the fence at the end
    assert!(o.out.contains("transmitting seen: yes"), "{}", o.out);
    assert!(o.out.contains("ms by the host's polls"), "{}", o.out);
    assert!(o.out.contains("txlim.refused: 0 -> 0"), "{}", o.out);
    assert!(o.err.contains("TX fence left blocking"), "{}", o.err);
    assert_eq!(fenced_hz(&h), [146_520_000]);
    let log = h.tx_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0].hz, 146_520_000);
    assert_eq!(h.refused_tx(), 0);
    // FM, no --tone: the tone never touched
    assert!(
        !frames(&h)
            .iter()
            .any(|f| f.0 == RADIO && f.1.first() == Some(&33))
    );
    assert_released_then_reblocked(&h);
    // not moved
    assert_eq!((h.zone(), h.channel()), (0, 1));
}

#[test]
fn a_repeater_channel_fences_its_tx_frequency_and_shows_both() {
    let (mut r, h) = radio_at(&["channel", "2"]);
    let o = key(Line::new(&mut r), &["--seconds", "1"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(o.out.contains("147.600000 MHz"), "{}", o.out);
    assert!(o.out.contains("147.000000 MHz"), "the RX shown: {}", o.out);
    assert_eq!(
        fenced_hz(&h),
        [147_600_000],
        "the TX frequency, never the RX"
    );
    let log = h.tx_log();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].hz, 147_600_000);
    assert_eq!(h.channel(), 2);
}

#[test]
fn dmr_channel_keys_on_the_microphone_by_default() {
    let (mut r, h) = radio_at(&["zone", "2"]);
    let o = key(Line::new(&mut r), &["--seconds", "2"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(o.out.contains("mode:        dmr"), "{}", o.out);
    assert!(o.out.contains("talk target: 91 (group)"), "{}", o.out);
    assert!(o.out.contains("431.500000 MHz"), "{}", o.out);
    assert_eq!(fenced_hz(&h), [431_500_000]);
    assert!(
        !frames(&h)
            .iter()
            .any(|f| f.0 == RADIO && f.1.first() == Some(&33))
    );
    assert_released_then_reblocked(&h);
}

#[test]
fn dmr_with_tone_uses_the_test_tone_around_the_key_up() {
    let (mut r, h) = radio_at(&["zone", "2"]);
    let o = key(Line::new(&mut r), &["--seconds", "1", "--tone"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(o.out.contains("the DMR test tone"), "{}", o.out);
    let f = frames(&h);
    let on = f.iter().position(|x| is_tone(x, 1)).expect("tone on");
    let down = f.iter().position(is_ptt_down).unwrap();
    let blk = f.iter().rposition(is_block).unwrap();
    let off = f.iter().rposition(|x| is_tone(x, 0)).expect("tone off");
    assert!(on < down && blk < off, "{f:?}");
}

#[test]
fn the_vfo_keys_on_its_tx_frequency_and_stays_on_the_vfo() {
    let (mut r, h) = fm_radio();
    h.set_live_vfo(Some(LiveVfo {
        rx_hz: 145_500_000,
        tx_hz: 144_900_000,
        ..LiveVfo::default()
    }));
    let o = key(Line::new(&mut r), &["--seconds", "1"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(o.out.contains("the VFO"), "{}", o.out);
    assert!(o.out.contains("144.900000 MHz"), "{}", o.out);
    assert!(o.out.contains("145.500000 MHz"), "{}", o.out);
    // the VFO's own power is lowered and put back: said so, and done
    assert!(o.out.contains("puts it back after the test"), "{}", o.out);
    assert!(o.out.contains("power: put back to"), "{}", o.out);
    assert_eq!(fenced_hz(&h), [144_900_000]);
    assert_eq!(h.tx_log()[0].hz, 144_900_000);
    assert_eq!(core_key(&mut r, "vfo"), "1", "still on the VFO");
}

#[test]
fn dmr_on_the_vfo_keys_and_passes() {
    let (mut r, h) = fm_radio();
    h.set_live_vfo(Some(LiveVfo {
        rx_hz: 439_000_000,
        tx_hz: 439_000_000,
        dmr: true,
        target: Some((91, false)),
        ..LiveVfo::default()
    }));
    let o = key(Line::new(&mut r), &["--seconds", "1"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert_eq!(fenced_hz(&h), [439_000_000]);
    assert_eq!(h.tx_log()[0].hz, 439_000_000);
}

// ---- the PTT time ----

#[test]
fn seconds_are_1_to_9_default_3_and_max_ms_is_the_hold_plus_300() {
    for bad in ["0", "10"] {
        assert!(
            TestCli::try_parse_from(["test", "key", "--port", "sim", "--seconds", bad]).is_err(),
            "{bad}"
        );
    }
    for good in ["1", "9"] {
        assert!(
            TestCli::try_parse_from(["test", "key", "--port", "sim", "--seconds", good]).is_ok()
        );
    }
    let cmd = TestCli::try_parse_from(["test", "key", "--port", "sim"])
        .unwrap()
        .cmd;
    let TestCmd::Key(a) = cmd else { panic!("key") };
    assert_eq!((a.seconds, a.tone), (3, false));
    // the frame a 1 s run sends: PTT down with 1300 = 0x0514
    let (mut r, h) = fm_radio();
    let o = key(Line::new(&mut r), &["--seconds", "1"]);
    assert_eq!(o.code, 0, "{}", o.text());
    let downs: Vec<_> = frames(&h).into_iter().filter(is_ptt_down).collect();
    assert_eq!(downs, [(PTT, vec![1, 0x14, 0x05])]);
}

// ---- refusals: nothing sent ----

#[test]
fn tone_in_fm_is_refused_with_nothing_sent() {
    let (mut r, h) = fm_radio();
    let o = key(Line::new(&mut r), &["--tone"]);
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains("DMR only"), "{}", o.err);
    assert!(!frames(&h).iter().any(is_control), "{:?}", frames(&h));
    assert!(h.tx_log().is_empty());
}

#[test]
fn tone_without_the_build_feature_is_refused_with_nothing_sent() {
    let (mut r, h) = radio_at(&["zone", "2"]);
    h.set_features(false, false);
    let before = frames(&h).len();
    let o = key(Line::new(&mut r), &["--tone"]);
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains("test tone"), "{}", o.err);
    assert!(!frames(&h)[before..].iter().any(is_control));
    assert!(h.tx_log().is_empty());
}

#[test]
fn not_a_terminal_is_refused_before_the_port_opens() {
    for ttys in [(false, true), (true, false)] {
        let (mut r, h) = fm_radio();
        let o = key_with(Line::new(&mut r), &[], "transmit\n", ttys);
        assert_eq!(o.code, 3, "{}", o.text());
        assert!(frames(&h).is_empty(), "nothing sent at all");
    }
}

#[test]
fn the_wrong_word_exits_5_with_nothing_transmitted() {
    let (mut r, h) = fm_radio();
    let o = key_with(Line::new(&mut r), &[], "yes\n", (true, true));
    assert_eq!(o.code, 5, "{}", o.text());
    assert!(!frames(&h).iter().any(is_tx_class));
    assert!(h.tx_log().is_empty());
    assert!(h.fence().block);
}

#[test]
fn a_receive_only_channel_is_refused() {
    let (mut r, h) = radio_at(&["channel", "6"]);
    let o = key(Line::new(&mut r), &[]);
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains("receive-only"), "{}", o.err);
    assert!(!frames(&h).iter().any(is_tx_class));
}

/// The radio moved between the plan and the key-up (the VFO retuned by hand while the plan was read): refused.
#[test]
fn the_vfo_retuned_after_the_plan_is_refused() {
    let (mut r, h) = fm_radio();
    h.set_live_vfo(Some(LiveVfo {
        rx_hz: 145_500_000,
        tx_hz: 145_500_000,
        ..LiveVfo::default()
    }));
    // the last power step (the radio's default L to L-) is the moment the plan is about to be shown
    let o = key(
        Line::with(&mut r, |f, h| {
            if f.0 == RADIO && f.1 == [7, 0xFF] {
                h.set_live_vfo(Some(LiveVfo {
                    rx_hz: 145_550_000,
                    tx_hz: 145_550_000,
                    ..LiveVfo::default()
                }));
                h.set_power(0);
            }
        }),
        &[],
    );
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains("the plan says 145.500000 MHz"), "{}", o.err);
    assert!(!frames(&h).iter().any(is_tx_class), "{:?}", frames(&h));
    assert!(h.tx_log().is_empty());
}

/// The radio left the VFO for a channel after the plan: refused.
#[test]
fn leaving_the_vfo_after_the_plan_is_refused() {
    let (mut r, h) = fm_radio();
    h.set_live_vfo(Some(LiveVfo {
        rx_hz: 146_520_000,
        tx_hz: 146_520_000,
        ..LiveVfo::default()
    }));
    // back to channel 1, the same frequency: still not where the plan said
    let o = key(
        Line::with(&mut r, |f, h| {
            if f.0 == RADIO && f.1 == [7, 0xFF] {
                // the channel at the lowest power too: only the place differs from the plan
                h.set_live_vfo(None);
                h.set_power(0);
            }
        }),
        &[],
    );
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains("left the VFO"), "{}", o.err);
    assert!(h.tx_log().is_empty());
}

// ---- fail ----

/// The fence refused the keying (another program changed it after the lift): transmitted nothing, fail 9 with
/// what was and was not seen.
#[test]
fn a_refused_keying_fails_9() {
    let (mut r, h) = fm_radio();
    let o = key(
        Line::with(&mut r, |f, h| {
            if is_fence_one(f) {
                h.set_fence(Fence {
                    block: false,
                    hz: vec![146_000_000],
                });
            }
        }),
        &["--seconds", "1"],
    );
    assert_eq!(o.code, 9, "{}", o.text());
    assert!(o.out.contains("key: FAIL"), "{}", o.out);
    assert!(o.out.contains("txlim.refused: 0 -> 1"), "{}", o.out);
    assert!(o.out.contains("transmitting seen: no"), "{}", o.out);
    assert!(h.tx_log().is_empty());
    assert_released_then_reblocked(&h);
}

/// The place check the frame applies with talkaround or reverse on (upstream's `split`): refused, never keyed.
#[test]
fn talkaround_or_reverse_is_refused() {
    use rf_tui::onair::split_refusal;
    let core =
        |extra: &str| view::parse_section(&format!("section=core\nstate=idle\n{extra}")).unwrap();
    assert_eq!(split_refusal(&core("")), None);
    assert_eq!(split_refusal(&core("split=0\n")), None);
    assert!(
        split_refusal(&core("split=1\n"))
            .unwrap()
            .contains("talkaround")
    );
    assert!(
        split_refusal(&core("split=2\n"))
            .unwrap()
            .contains("reverse")
    );
    assert!(
        split_refusal(&core("split=x\n")).is_some(),
        "unknown is refused"
    );
}

// ---- the radio moved after the last check before the lift ----

/// The VFO retuned by hand while the fence was being lifted: the read right before PTT down sees it, and PTT is
/// never sent (no keying refused by the fence, nothing on air); the frame's cleanup runs (exit 10).
#[test]
fn the_vfo_retuned_at_the_fence_lift_sends_no_ptt() {
    let (mut r, h) = fm_radio();
    h.set_live_vfo(Some(LiveVfo {
        rx_hz: 145_500_000,
        tx_hz: 145_500_000,
        ..LiveVfo::default()
    }));
    let o = key(
        Line::with(&mut r, |f, h| {
            if is_fence_one(f) {
                h.set_live_vfo(Some(LiveVfo {
                    rx_hz: 145_550_000,
                    tx_hz: 145_550_000,
                    ..LiveVfo::default()
                }));
                h.set_power(0);
            }
        }),
        &["--seconds", "1"],
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.err.contains("PTT not sent"), "{}", o.err);
    assert!(!frames(&h).iter().any(is_ptt_down), "{:?}", frames(&h));
    assert_eq!(h.refused_tx(), 0);
    assert!(h.tx_log().is_empty());
    assert!(h.fence().block);
}

/// The radio left the VFO for a channel on the same frequency at the fence lift: not where the plan said, no PTT.
#[test]
fn leaving_the_vfo_at_the_fence_lift_sends_no_ptt() {
    let (mut r, h) = fm_radio();
    h.set_live_vfo(Some(LiveVfo {
        rx_hz: 146_520_000,
        tx_hz: 146_520_000,
        ..LiveVfo::default()
    }));
    let o = key(
        Line::with(&mut r, |f, h| {
            if is_fence_one(f) {
                h.set_live_vfo(None);
                h.set_power(0);
            }
        }),
        &["--seconds", "1"],
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.err.contains("PTT not sent"), "{}", o.err);
    assert!(!frames(&h).iter().any(is_ptt_down));
    assert!(h.tx_log().is_empty());
}

/// DMR when the command looked, FM by the time the session read the radio (switched by hand at the first fence
/// block): `--tone` is refused on the read the plan is built from, and the tone op (which only feeds the DMR
/// encoder) is never sent.
#[test]
fn a_switch_to_fm_before_the_plan_refuses_tone() {
    let (mut r, h) = fm_radio();
    h.set_live_vfo(Some(LiveVfo {
        rx_hz: 439_000_000,
        tx_hz: 439_000_000,
        dmr: true,
        target: Some((91, false)),
        ..LiveVfo::default()
    }));
    let mut done = false;
    let o = key(
        Line::with(&mut r, move |f, h| {
            if !done && is_block(f) {
                done = true;
                h.set_live_vfo(Some(LiveVfo {
                    rx_hz: 439_000_000,
                    tx_hz: 439_000_000,
                    ..LiveVfo::default()
                }));
            }
        }),
        &["--seconds", "1", "--tone"],
    );
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains("DMR only"), "{}", o.err);
    assert!(!frames(&h).iter().any(is_tx_class), "{:?}", frames(&h));
    assert!(h.tx_log().is_empty());
}

/// On the VFO the power is stepped down before the question: the note says it is put back after the test, even when
/// the run is declined, and it is.
#[test]
fn the_vfo_note_says_the_power_is_put_back_even_if_declined() {
    let (mut r, h) = fm_radio();
    h.set_live_vfo(Some(LiveVfo::default()));
    let before = core_key(&mut r, "power");
    assert_ne!(before, "0");
    let o = key_with(Line::new(&mut r), &[], "no\n", (true, true));
    assert_eq!(o.code, 5, "{}", o.text());
    assert!(o.out.contains("puts it back after the test"), "{}", o.out);
    assert!(o.out.contains("even if you do not go on"), "{}", o.out);
    assert_eq!(core_key(&mut r, "power"), before);
}

/// A talk target that is the radio's own ID: refused in words that fit the key test (no echo is involved).
#[test]
fn own_id_target_is_refused_in_key_words() {
    let (mut r, h) = fm_radio();
    h.set_live_vfo(Some(LiveVfo {
        dmr: true,
        target: Some((9_990_001, true)),
        ..LiveVfo::default()
    }));
    let o = key(Line::new(&mut r), &[]);
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains("own DMR ID"), "{}", o.err);
    assert!(!o.err.contains("echo"), "{}", o.err);
}

// ---- `--burst`: the 1750 Hz tone (RADIO op 23) in place of the microphone ----

/// A line that tapes every frame written and every byte read, in order.
enum Tape {
    Frame((u8, Vec<u8>)),
    Read(Vec<u8>),
}

struct Tap<'a> {
    line: Line<'a>,
    tape: std::rc::Rc<std::cell::RefCell<Vec<Tape>>>,
}

impl Transport for Tap<'_> {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        if let Some(f) = decode(b) {
            self.tape.borrow_mut().push(Tape::Frame(f));
        }
        self.line.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        let n = self.line.read(buf, timeout)?;
        self.tape.borrow_mut().push(Tape::Read(buf[..n].to_vec()));
        Ok(n)
    }
}

/// The bytes read after the first frame `from` matches and before the first later frame `to` matches.
fn tape_between(
    tape: &[Tape],
    from: fn(&(u8, Vec<u8>)) -> bool,
    to: fn(&(u8, Vec<u8>)) -> bool,
) -> Vec<u8> {
    let a = tape
        .iter()
        .position(|t| matches!(t, Tape::Frame(f) if from(f)))
        .expect("the first frame");
    let mut bytes = Vec::new();
    for t in &tape[a..] {
        match t {
            Tape::Frame(f) if to(f) => return bytes,
            Tape::Read(b) => bytes.extend_from_slice(b),
            Tape::Frame(_) => {}
        }
    }
    panic!("the second frame never came");
}

/// After the hold: PTT up, then the fence blocked, then op 23 off, each once, in that order, after the burst on.
fn assert_burst_cleanup_order(h: &SimHandle) {
    let f = frames(h);
    let on = f.iter().position(is_burst_on).expect("the burst went on");
    let rel = on + f[on..].iter().position(is_release).expect("then PTT up");
    let blk = rel
        + f[rel..]
            .iter()
            .position(is_block)
            .expect("then the fence blocked");
    let off = blk
        + f[blk..]
            .iter()
            .position(is_burst_off)
            .expect("then the burst off");
    assert!(
        !f[on + 1..off].iter().any(is_burst_off),
        "the burst off only after the release and the re-block: {f:?}"
    );
    assert!(!h.ptt_down(), "PTT is up");
    assert!(h.fence().block, "the fence is blocking: {:?}", h.fence());
}

#[test]
fn burst_cleanup_order() {
    let (mut r, h) = fm_radio();
    let o = key(Line::new(&mut r), &["--seconds", "2", "--burst"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert_burst_cleanup_order(&h);
    assert!(o.out.contains("1750 Hz tone burst off: done"), "{}", o.out);
    assert_released_then_reblocked(&h);
}

#[test]
fn burst_refused_in_dmr() {
    let (mut r, h) = radio_at(&["zone", "2"]);
    let before = frames(&h).len();
    let o = key(Line::new(&mut r), &["--burst"]);
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(
        o.err.contains(
            "--burst (the 1750 Hz tone, RADIO op 23) is FM only, and the radio is in DMR: run without --burst"
        ),
        "{}",
        o.err
    );
    assert!(
        !frames(&h)[before..].iter().any(is_control),
        "{:?}",
        frames(&h)
    );
    assert!(h.tx_log().is_empty());
}

#[test]
fn burst_refused_unbuilt() {
    let (mut r, h) = fm_radio();
    h.set_tone_burst_built(false);
    let o = key(Line::new(&mut r), &["--burst"]);
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(
        o.err.contains(
            "--burst: this build has no tone burst (no tone_burst_max_ms in its version): run without --burst"
        ),
        "{}",
        o.err
    );
    assert!(!frames(&h).iter().any(is_control), "{:?}", frames(&h));
    assert!(h.tx_log().is_empty());
}

#[test]
fn burst_and_tone_conflict() {
    let e = TestCli::try_parse_from(["test", "key", "--port", "sim", "--burst", "--tone"])
        .err()
        .expect("--burst with --tone is a usage error");
    assert_eq!(e.kind(), clap::error::ErrorKind::ArgumentConflict, "{e}");
    // each alone parses
    for one in ["--burst", "--tone"] {
        assert!(TestCli::try_parse_from(["test", "key", "--port", "sim", one]).is_ok());
    }
}

/// A 1 s hold still sees the burst: the poll that sends op 23 also reads the features view.
#[test]
fn burst_seen_on_a_one_second_hold() {
    let (mut r, h) = fm_radio();
    let o = key(Line::new(&mut r), &["--seconds", "1", "--burst"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert_burst_cleanup_order(&h);
    assert_released_then_reblocked(&h);
}

/// The fence refuses the keying (changed after the lift): the radio never shows `state=tx`, so op 23 (which keys the
/// radio itself when it is not transmitting) is never sent; fail 9, saying the burst was not seen.
#[test]
fn burst_never_sent_when_tx_never_seen() {
    let (mut r, h) = fm_radio();
    let o = key(
        Line::with(&mut r, |f, h| {
            if is_fence_one(f) {
                h.set_fence(Fence {
                    block: false,
                    hz: vec![146_000_000],
                });
            }
        }),
        &["--seconds", "2", "--burst"],
    );
    assert_eq!(o.code, 9, "{}", o.text());
    assert!(!frames(&h).iter().any(is_op_23), "{:?}", frames(&h));
    assert!(
        o.out
            .contains("the radio's features view never showed the tone burst on during the hold"),
        "{}",
        o.out
    );
    assert!(h.tx_log().is_empty());
    assert_released_then_reblocked(&h);
}

/// Op 23 on refused by the radio after PTT down: the run stops (exit 10), PTT up, the fence blocked, op 23 off tried.
#[test]
fn burst_on_refused_aborts() {
    let (mut r, h) = fm_radio();
    h.set_tone_burst_refuse(true, false);
    let o = key(Line::new(&mut r), &["--seconds", "2", "--burst"]);
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.err.contains("the 1750 Hz tone burst on"), "{}", o.err);
    assert_burst_cleanup_order(&h);
    assert_released_then_reblocked(&h);
}

/// Op 23 off refused: printed, never exit 10 (that is the DMR test tone's: PTT up already ended the burst).
#[test]
fn burst_off_failure_is_not_exit_10() {
    let (mut r, h) = fm_radio();
    h.set_tone_burst_refuse(false, true);
    let o = key(Line::new(&mut r), &["--seconds", "2", "--burst"]);
    assert_ne!(o.code, 10, "{}", o.text());
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(
        o.out.contains("1750 Hz tone burst off: FAILED"),
        "{}",
        o.out
    );
    assert!(o.err.contains("tone burst off failed"), "{}", o.err);
    assert!(
        !o.err.contains("DMR test tone could not be turned off"),
        "{}",
        o.err
    );
    assert_burst_cleanup_order(&h);
}

#[test]
fn tone_never_sends_op_23() {
    let (mut r, h) = radio_at(&["zone", "2"]);
    let o = key(Line::new(&mut r), &["--seconds", "1", "--tone"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(!frames(&h).iter().any(is_op_23), "{:?}", frames(&h));
    // and the microphone run neither
    let (mut r, h) = fm_radio();
    let o = key(Line::new(&mut r), &["--seconds", "1"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(!frames(&h).iter().any(is_op_23), "{:?}", frames(&h));
}

// ---- the power level put back after the test ----

/// RADIO op 7 one step up.
fn is_power_up(f: &(u8, Vec<u8>)) -> bool {
    f.0 == RADIO && f.1 == [7, 1]
}

/// The index of the fence block after the last PTT up (the frame's re-block).
fn reblock_at(h: &SimHandle) -> usize {
    let f = frames(h);
    let rel = f.iter().rposition(is_release).expect("PTT up");
    rel + f[rel..]
        .iter()
        .position(is_block)
        .expect("then the fence blocked")
}

/// Every op 7 step up comes after `at`; how many there were.
fn power_ups_after(h: &SimHandle, at: usize) -> usize {
    let f = frames(h);
    let ups: Vec<usize> = (0..f.len()).filter(|&i| is_power_up(&f[i])).collect();
    assert!(
        ups.iter().all(|&i| i > at),
        "op 7 up at {ups:?}, before {at}"
    );
    ups.len()
}

#[test]
fn power_put_back_after_a_declined_confirmation() {
    let (mut r, h) = fm_radio();
    h.set_power(2);
    let o = key_with(Line::new(&mut r), &[], "yes\n", (true, true));
    assert_eq!(o.code, 5, "{}", o.text());
    assert!(!frames(&h).iter().any(is_tx_class), "nothing keyed");
    assert!(h.tx_log().is_empty());
    assert_eq!(core_key(&mut r, "power"), "2");
    // L- (0) to M (2): two steps up, each after the two steps down
    let f = frames(&h);
    let last_down = f
        .iter()
        .rposition(|x| x.0 == RADIO && x.1 == [7, 0xFF])
        .unwrap();
    assert_eq!(power_ups_after(&h, last_down), 2);
    assert!(
        o.out
            .contains("power: put back to M (level 3 of 5), as found"),
        "{}",
        o.out
    );
}

/// An exit-10 path with the fence confirmed blocked (op 23 on refused after PTT down): the power put back after
/// the re-block.
#[test]
fn power_put_back_after_an_abort() {
    let (mut r, h) = fm_radio();
    h.set_power(2);
    h.set_tone_burst_refuse(true, false);
    let o = key(Line::new(&mut r), &["--seconds", "2", "--burst"]);
    assert_eq!(o.code, 10, "{}", o.text());
    assert_released_then_reblocked(&h);
    assert_eq!(power_ups_after(&h, reblock_at(&h)), 2);
    assert_eq!(core_key(&mut r, "power"), "2");
    assert!(o.out.contains("power: put back to M"), "{}", o.out);
}

/// The level found was the lowest: nothing to put back, no op 7 up at all.
#[test]
fn power_not_touched_when_already_lowest() {
    let (mut r, h) = fm_radio();
    h.set_power(0);
    let o = key(Line::new(&mut r), &["--seconds", "1"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert_eq!(power_ups_after(&h, reblock_at(&h)), 0);
    assert!(
        !frames(&h)
            .iter()
            .any(|f| f.0 == RADIO && f.1.first() == Some(&7)),
        "no op 7 at all: {:?}",
        frames(&h)
    );
    assert!(!o.out.contains("put back"), "{}", o.out);
    assert_eq!(core_key(&mut r, "power"), "0");
}

/// The radio refuses the step up: the exit code is the one the test earned, the output says it was not put back
/// and names the command that sets it.
#[test]
fn power_restore_failure_keeps_the_exit_code() {
    let (mut r, h) = fm_radio();
    h.set_power(2);
    h.set_power_step_refused(true);
    let o = key(Line::new(&mut r), &["--seconds", "1"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(o.out.contains("key: PASS"), "{}", o.out);
    assert!(o.out.contains("power: NOT put back ("), "{}", o.out);
    assert!(o.out.contains("it is L-;"), "{}", o.out);
    assert!(o.out.contains("rf-tui live power next"), "{}", o.out);
    assert!(
        o.err.contains("warning: the power level was not put back"),
        "{}",
        o.err
    );
    assert_eq!(core_key(&mut r, "power"), "0");
}

/// The fence could not be confirmed blocking at the end (two writes lost right after the re-block; the line then
/// works again): exit 8, and the radio is left alone, no op 7 after it, the output saying so.
#[test]
fn power_not_restored_after_fence_unknown() {
    let (mut r, h) = fm_radio();
    h.set_power(2);
    let (mut released, mut blocked, mut lost) = (false, false, 0);
    let o = key(
        Line::faulty(&mut r, |f| {
            if blocked && lost < 2 {
                lost += 1;
                return Fault::Lose;
            }
            if is_release(f) {
                released = true;
            } else if released && is_block(f) {
                blocked = true;
            }
            Fault::Pass
        }),
        &["--seconds", "1"],
    );
    assert_eq!(o.code, 8, "{}", o.text());
    assert!(o.err.contains("TX fence state unknown"), "{}", o.err);
    assert!(
        !frames(&h).iter().any(is_power_up),
        "no op 7 up: {:?}",
        frames(&h)
    );
    assert_eq!(core_key(&mut r, "power"), "0");
    assert!(
        o.out.contains("power: NOT put back (the TX fence"),
        "{}",
        o.out
    );
    // the power may never have been lowered: no claim that it is, only how to look
    assert!(
        o.out
            .contains("the power level is unknown; check it with rf-tui live status"),
        "{}",
        o.out
    );
    assert!(!o.out.contains("perhaps still the lowest"), "{}", o.out);
}

/// A panic in the test body (at PTT down): the frame releases and re-blocks (exit 10), and the radio is left alone.
#[test]
fn power_not_restored_after_a_panic_in_the_test() {
    let (mut r, h) = fm_radio();
    h.set_power(2);
    let o = key(
        Line::faulty(&mut r, |f| {
            if is_ptt_down(f) {
                Fault::PanicAfter
            } else {
                Fault::Pass
            }
        }),
        &["--seconds", "1"],
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.err.contains("panicked"), "{}", o.err);
    assert_released_then_reblocked(&h);
    assert!(!frames(&h).iter().any(is_power_up), "{:?}", frames(&h));
    assert_eq!(core_key(&mut r, "power"), "0");
    assert!(
        o.out.contains("power: NOT put back (the test panicked"),
        "{}",
        o.out
    );
    assert!(
        o.out
            .contains("the power level is unknown; check it with rf-tui live status"),
        "{}",
        o.out
    );
}

/// A panic after the burst went on (op 23 on reached the radio): PTT up, the fence blocked, then op 23 off, as
/// for the tone; the radio's power is left alone.
#[test]
fn a_panic_after_the_burst_started_still_sends_op_23_off() {
    let (mut r, h) = fm_radio();
    let o = key(
        Line::faulty(&mut r, |f| {
            if is_burst_on(f) {
                Fault::PanicAfter
            } else {
                Fault::Pass
            }
        }),
        &["--seconds", "1", "--burst"],
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.err.contains("panicked"), "{}", o.err);
    assert_burst_cleanup_order(&h);
    assert_released_then_reblocked(&h);
    assert!(!frames(&h).iter().any(is_power_up), "{:?}", frames(&h));
}

/// A raised level is stepped down the short way: found M (level 3 of 5), something raises the radio to H after the
/// re-block, and the restore sends two op 7 steps down, never four up through the wrap.
#[test]
fn power_above_the_found_level_is_stepped_down() {
    let (mut r, h) = fm_radio();
    h.set_power(2);
    let (mut released, mut raised) = (false, false);
    let o = key(
        Line::with(&mut r, |f, h| {
            if is_release(f) {
                released = true;
            } else if released && !raised && is_block(f) {
                raised = true;
                h.set_power(4);
            }
        }),
        &["--seconds", "1"],
    );
    assert_eq!(o.code, 0, "{}", o.text());
    let f = frames(&h);
    let at = reblock_at(&h);
    let downs = (at..f.len())
        .filter(|&i| f[i].0 == RADIO && f[i].1 == [7, 0xFF])
        .count();
    assert_eq!(downs, 2, "{f:?}");
    assert_eq!(power_ups_after(&h, at), 0, "{f:?}");
    assert_eq!(core_key(&mut r, "power"), "2");
    assert!(
        o.out
            .contains("power: put back to M (level 3 of 5), as found"),
        "{}",
        o.out
    );
}

/// A DMR over stays on air after PTT up while its end tone plays (up to three superframe holds): the power is put
/// back only once the radio's view shows it idle, never during the tail.
#[test]
fn power_put_back_only_after_the_dmr_tail() {
    let (mut r, h) = radio_at(&["zone", "2"]);
    h.set_power(2);
    h.set_tx_tones(TxTones {
        dmr_end_tone_ms: Some(1500),
        ..TxTones::default()
    });
    // the transmission's time on air when each op 7 reached the radio: still growing means still on air
    let at_op7 = std::cell::RefCell::new(Vec::new());
    let o = key(
        Line::with(&mut r, |f, h| {
            if f.0 == RADIO && f.1.first() == Some(&7) && !h.tx_log().is_empty() {
                at_op7.borrow_mut().push(h.tx_log().last().unwrap().ms);
            }
        }),
        &["--seconds", "1"],
    );
    assert_eq!(o.code, 0, "{}", o.text());
    let end = h.tx_log().last().unwrap().ms;
    let seen = at_op7.borrow().clone();
    assert_eq!(seen.len(), 2, "two steps up after the over: {seen:?}");
    assert!(
        seen.iter().all(|&ms| ms == end),
        "op 7 sent while on air: at {seen:?}, the over ended at {end} ms"
    );
    assert_eq!(core_key(&mut r, "power"), "2");
    assert!(o.out.contains("power: put back to M"), "{}", o.out);
}

/// Both PTT-up attempts lost on the line: PTT may still be held, so the radio is left alone, no op 7 after PTT down.
#[test]
fn power_left_alone_when_ptt_up_failed() {
    let (mut r, h) = fm_radio();
    h.set_power(2);
    let o = key(
        Line::faulty(&mut r, |f| {
            if is_release(f) {
                Fault::Lose
            } else {
                Fault::Pass
            }
        }),
        &["--seconds", "1"],
    );
    let f = frames(&h);
    let down = f.iter().position(is_ptt_down).expect("PTT went down");
    assert!(
        !f[down..]
            .iter()
            .any(|x| x.0 == RADIO && x.1.first() == Some(&7)),
        "no op 7 after PTT down: {f:?}\n{}",
        o.text()
    );
    assert!(o.out.contains("power: NOT put back (PTT up"), "{}", o.out);
    assert!(
        o.err.contains("warning: the power level was not put back"),
        "{}",
        o.err
    );
    // the radio's own time-out lets PTT go; the power stays as the test left it
    h.advance(2000);
    assert_eq!(core_key(&mut r, "power"), "0");
}

/// An FM end tone longer than the wait: the radio never shows idle in time, so the power is not put back, the exit
/// code is the test's own, and the output says so with the command that sets it.
#[test]
fn power_not_put_back_when_the_radio_stays_on_air() {
    let (mut r, h) = fm_radio();
    h.set_power(2);
    h.set_tx_tones(TxTones {
        fm_end_tone_ms: Some(8000),
        ..TxTones::default()
    });
    let o = key(Line::new(&mut r), &["--seconds", "1"]);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(
        o.out
            .contains("power: NOT put back (the radio was still on air after 4 s): it is L-;"),
        "{}",
        o.out
    );
    assert!(o.out.contains("rf-tui live power next"), "{}", o.out);
    assert!(
        o.err.contains("warning: the power level was not put back"),
        "{}",
        o.err
    );
    assert!(!frames(&h).iter().any(is_power_up), "{:?}", frames(&h));
}

/// Refused after the power was lowered (the VFO retuned at the last step down, so the recheck fails): exit 3 and
/// the power put back.
#[test]
fn power_put_back_after_a_refusal_after_lowering() {
    let (mut r, h) = fm_radio();
    h.set_live_vfo(Some(LiveVfo {
        rx_hz: 145_500_000,
        tx_hz: 145_500_000,
        ..LiveVfo::default()
    }));
    h.set_power(2);
    // the second step down (M to L to L-) is the last before the plan is shown
    let mut downs = 0;
    let o = key(
        Line::with(&mut r, move |f, h| {
            if f.0 == RADIO && f.1 == [7, 0xFF] {
                downs += 1;
            }
            if f.0 == RADIO && f.1 == [7, 0xFF] && downs == 2 {
                h.set_live_vfo(Some(LiveVfo {
                    rx_hz: 145_550_000,
                    tx_hz: 145_550_000,
                    ..LiveVfo::default()
                }));
                h.set_power(0);
            }
        }),
        &[],
    );
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains("the plan says 145.500000 MHz"), "{}", o.err);
    assert!(!frames(&h).iter().any(is_tx_class));
    assert!(o.out.contains("power: put back to M"), "{}", o.out);
    assert_eq!(core_key(&mut r, "power"), "2");
}

/// The frame itself: a plan with the DMR test tone in FM is refused before anything is lifted (parrot is always
/// DMR, so this only strengthens it).
#[cfg(feature = "test-util")]
mod frame {
    use super::*;
    use rf_tui::control::ControlSession;
    use rf_tui::onair::{Audio, OperatorOk, Place, PlanFence, TxPlan, key_up, run_onair};

    /// `run_onair` on `r` with a one-second plan using `audio`, the error it refuses with; nothing was lifted or keyed.
    fn refused_plan(r: &mut SimRadio, h: &SimHandle, audio: Audio) -> rf_tui::onair::OnAirError {
        let mut s = ControlSession::open(
            ReadOnlyGuard::new(Line::new(r)),
            &Timing::default(),
            &rf_tui::compat::embedded_list(),
            T,
        )
        .unwrap();
        let st = s.status().unwrap();
        let plan = TxPlan {
            test: "frame".into(),
            hz: st.tx_hz,
            power: "the lowest level".into(),
            mode: st.mode.clone(),
            cc: st.cc,
            ts: st.ts,
            target: None,
            hold_ms: 1000,
            max_ms: 1300,
            keyups: 1,
            audio,
            fence: PlanFence::OneFrequency,
            place: Place::Channel,
            not_after: None,
        };
        let e = run_onair(
            &mut s,
            &plan,
            &|| false,
            |_| Ok(OperatorOk::for_test()),
            |tx, armed| key_up(tx, armed, &plan, T, &|| false),
        )
        .unwrap_err();
        drop(s);
        assert!(
            !frames(h).iter().any(is_tx_class),
            "nothing keyed or lifted"
        );
        e
    }

    /// The `--not-after` time passed between the fence lift and PTT down: `key_up` sends no PTT, exit 10, and the
    /// frame blocks the fence again.
    #[test]
    fn key_up_sends_no_ptt_past_the_not_after_time() {
        let (mut r, h) = fm_radio();
        let mut s = ControlSession::open(
            ReadOnlyGuard::new(Line::new(&mut r)),
            &Timing::default(),
            &rf_tui::compat::embedded_list(),
            T,
        )
        .unwrap();
        let st = s.status().unwrap();
        let plan = TxPlan {
            test: "frame".into(),
            hz: st.tx_hz,
            power: "the lowest level".into(),
            mode: st.mode.clone(),
            cc: st.cc,
            ts: st.ts,
            target: None,
            hold_ms: 1000,
            max_ms: 1300,
            keyups: 1,
            audio: Audio::MicChosen,
            fence: PlanFence::OneFrequency,
            place: Place::Channel,
            not_after: None,
        };
        let late = TxPlan {
            not_after: Some(jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1)),
            ..plan.clone()
        };
        let e = run_onair(
            &mut s,
            &plan,
            &|| false,
            |_| Ok(OperatorOk::for_test()),
            |tx, armed| key_up(tx, armed, &late, T, &|| false),
        )
        .unwrap_err();
        drop(s);
        assert_eq!(e.exit_code(), 10, "{e}");
        assert!(e.to_string().contains("--not-after"), "{e}");
        assert!(!frames(&h).iter().any(is_ptt_down), "no PTT");
        assert!(frames(&h).iter().any(is_fence_one), "the fence was lifted");
        assert!(h.fence().block, "and blocked again: {:?}", h.fence());
    }

    /// The `--not-after` time passes while the operator answers: refused after the confirmation, before the fence is
    /// lifted (exit 3), nothing lifted or keyed.
    #[test]
    fn a_not_after_passed_at_the_confirmation_lifts_nothing() {
        let (mut r, h) = fm_radio();
        let mut s = ControlSession::open(
            ReadOnlyGuard::new(Line::new(&mut r)),
            &Timing::default(),
            &rf_tui::compat::embedded_list(),
            T,
        )
        .unwrap();
        let st = s.status().unwrap();
        let plan = TxPlan {
            test: "frame".into(),
            hz: st.tx_hz,
            power: "the lowest level".into(),
            mode: st.mode.clone(),
            cc: st.cc,
            ts: st.ts,
            target: None,
            hold_ms: 1000,
            max_ms: 1300,
            keyups: 1,
            audio: Audio::MicChosen,
            fence: PlanFence::OneFrequency,
            place: Place::Channel,
            not_after: Some(jiff::Timestamp::now() + jiff::SignedDuration::from_secs(2)),
        };
        let e = run_onair(
            &mut s,
            &plan,
            &|| false,
            |p| {
                // the operator answers once the time has passed
                while rf_tui::onair::past_not_after(p.not_after).is_none() {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Ok(OperatorOk::for_test())
            },
            |tx, armed| key_up(tx, armed, &plan, T, &|| false),
        )
        .unwrap_err();
        drop(s);
        assert_eq!(e.exit_code(), 3, "{e}");
        assert!(e.to_string().contains("--not-after"), "{e}");
        assert!(
            !frames(&h).iter().any(is_tx_class),
            "nothing keyed or lifted"
        );
    }

    #[test]
    fn the_test_tone_needs_dmr() {
        let (mut r, h) = fm_radio();
        let e = refused_plan(&mut r, &h, Audio::TestTone);
        assert_eq!(e.exit_code(), 3, "{e}");
        assert!(e.to_string().contains("DMR"), "{e}");
    }

    #[test]
    fn the_burst_needs_fm() {
        let (mut r, h) = radio_at(&["zone", "2"]);
        let e = refused_plan(&mut r, &h, Audio::Burst);
        assert_eq!(e.exit_code(), 3, "{e}");
        assert!(e.to_string().contains("FM only"), "{e}");
    }

    #[test]
    fn the_burst_needs_a_build_with_it() {
        let (mut r, h) = fm_radio();
        h.set_tone_burst_built(false);
        let e = refused_plan(&mut r, &h, Audio::Burst);
        assert_eq!(e.exit_code(), 3, "{e}");
        assert!(e.to_string().contains("does not have"), "{e}");
    }
}

// ---- `--transmit`: the confirmation on the command line, and the transmit log ----

mod transmit_flag {
    use super::*;
    use rf_tui::test_cmd::{TransmitLog, run_test_logged};
    use std::cell::Cell;
    use std::path::Path;

    struct Logged {
        run: Run,
        handler_installs: u32,
    }

    /// `test key <args> --port sim` with the transmit log at `log`, `stop` as the interrupt flag.
    fn key_logged<X: Transport>(
        t: X,
        args: &[&str],
        input: &str,
        ttys: (bool, bool),
        log: TransmitLog,
        stop: &dyn Fn() -> bool,
    ) -> Logged {
        key_logged_handler(t, args, input, ttys, log, stop, true)
    }

    /// As [`key_logged`]; `handler_ok` false: installing the interrupt handler fails.
    fn key_logged_handler<X: Transport>(
        t: X,
        args: &[&str],
        input: &str,
        ttys: (bool, bool),
        log: TransmitLog,
        stop: &dyn Fn() -> bool,
        handler_ok: bool,
    ) -> Logged {
        let mut v = vec!["test", "key"];
        v.extend_from_slice(args);
        v.extend_from_slice(&["--port", "sim"]);
        let cmd = TestCli::try_parse_from(v).expect("parses").cmd;
        let mut reader = Cursor::new(input.as_bytes().to_vec());
        let installs = Cell::new(0u32);
        let on_confirmed = || {
            installs.set(installs.get() + 1);
            if handler_ok {
                Ok(())
            } else {
                Err("installing the Ctrl-C handler: test".to_string())
            }
        };
        let mut e = env(&mut reader, ttys, stop);
        e.on_confirmed = &on_confirmed;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_test_logged(
            |_| Ok(ReadOnlyGuard::new(t)),
            &cmd,
            &mut e,
            log,
            &mut out,
            &mut err,
        );
        Logged {
            run: Run {
                code,
                out: String::from_utf8(out).unwrap(),
                err: String::from_utf8(err).unwrap(),
            },
            handler_installs: installs.get(),
        }
    }

    fn lines(dir: &Path) -> Vec<serde_json::Value> {
        match std::fs::read_to_string(dir.join("transmit-log.jsonl")) {
            Ok(t) => t
                .lines()
                .map(|l| serde_json::from_str(l).expect("one JSON object per line"))
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn tmp() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("rftui-txlog")
            .tempdir()
            .unwrap()
    }

    #[test]
    fn transmit_without_a_terminal_keys_and_passes() {
        let d = tmp();
        let (mut r, h) = fm_radio();
        let o = key_logged(
            Line::new(&mut r),
            &["--seconds", "1", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 0, "{}", o.run.text());
        // the plan printed in full, then said to be confirmed by the flag; no prompt
        assert!(o.run.out.contains("On-air test: key on"), "{}", o.run.out);
        assert!(o.run.out.contains("power:       L-"), "{}", o.run.out);
        assert!(
            o.run.out.contains("confirmed by --transmit"),
            "{}",
            o.run.out
        );
        assert!(!o.run.out.contains("Type `transmit`"), "{}", o.run.out);
        assert!(o.run.out.contains("key: PASS"), "{}", o.run.out);
        // the interrupt handler installed at the confirmation, as for the typed word
        assert_eq!(o.handler_installs, 1);
        assert_eq!(h.tx_log().len(), 1);
        assert_released_then_reblocked(&h);
        let l = lines(d.path());
        assert_eq!(l.len(), 1, "{l:?}");
        let v = &l[0];
        assert_eq!(v["confirmed_by"], "flag");
        assert_eq!(v["exit_code"], 0);
        assert_eq!(v["port"], "sim");
        assert_eq!(v["tx_hz"], 146_520_000);
        assert_eq!(v["rx_hz"], 146_520_000);
        assert_eq!(v["mode"], "fm");
        assert_eq!(v["seconds"], 1);
        assert!(v["power"].as_str().unwrap().starts_with("L-"), "{v}");
        assert!(v["tx_seen_ms"].is_u64(), "{v}");
        assert_eq!(v["audio"], "mic", "{v}");
        assert_eq!(v["ptt_sent"], true, "{v}");
        let t = v["time_utc"].as_str().unwrap();
        assert!(t.ends_with('Z') && t.len() == 24, "{t}");
    }

    #[test]
    fn parrot_has_no_transmit_flag() {
        assert!(
            TestCli::try_parse_from([
                "test",
                "parrot",
                "--port",
                "sim",
                "--channel",
                "1",
                "--transmit"
            ])
            .is_err()
        );
        assert!(
            LiveCli::try_parse_from(["live", "probe-refused-ptt", "--port", "sim", "--transmit"])
                .is_err()
        );
    }

    #[test]
    fn a_typed_pass_is_logged_as_typed() {
        let d = tmp();
        let (mut r, _h) = fm_radio();
        let o = key_logged(
            Line::new(&mut r),
            &["--seconds", "1"],
            "transmit\n",
            (true, true),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 0, "{}", o.run.text());
        let l = lines(d.path());
        assert_eq!(l.len(), 1);
        assert_eq!(l[0]["confirmed_by"], "typed");
        assert_eq!(l[0]["exit_code"], 0);
    }

    /// A pass from level 3 of 5: the power stepped back up after the re-block, one op 7 up per level, and the log
    /// says the level read back.
    #[test]
    fn power_put_back_after_a_pass() {
        let d = tmp();
        let (mut r, h) = fm_radio();
        h.set_power(2);
        let o = key_logged(
            Line::new(&mut r),
            &["--seconds", "1"],
            "transmit\n",
            (true, true),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 0, "{}", o.run.text());
        assert_released_then_reblocked(&h);
        assert_eq!(power_ups_after(&h, reblock_at(&h)), 2);
        assert_eq!(core_key(&mut r, "power"), "2");
        assert!(
            o.run
                .out
                .contains("power: put back to M (level 3 of 5), as found"),
            "{}",
            o.run.out
        );
        // the evidence still says the level it keyed at
        assert!(o.run.out.contains(", power L-,"), "{}", o.run.out);
        let l = lines(d.path());
        assert_eq!(l.len(), 1);
        assert_eq!(l[0]["power_after"], "M");
    }

    #[test]
    fn a_declined_run_is_logged() {
        let d = tmp();
        let (mut r, h) = fm_radio();
        let o = key_logged(
            Line::new(&mut r),
            &[],
            "no\n",
            (true, true),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 5, "{}", o.run.text());
        assert!(h.tx_log().is_empty());
        let l = lines(d.path());
        assert_eq!(l.len(), 1);
        assert_eq!(l[0]["confirmed_by"], "declined");
        assert_eq!(l[0]["exit_code"], 5);
        assert_eq!(l[0]["ptt_sent"], false, "{}", l[0]);
        assert!(l[0]["tx_seen_ms"].is_null());
        assert_eq!(l[0]["seconds"], 3);
        // nothing keyed: no key times, no radio clock
        for k in [
            "ptt_down_utc",
            "tx_first_seen_utc",
            "tx_last_seen_utc",
            "ptt_up_utc",
            "radio_uptime_ms",
            "radio_uptime_at_utc",
        ] {
            assert!(l[0].get(k).is_some_and(|x| x.is_null()), "{k}: {}", l[0]);
        }
        assert_eq!(l[0]["poll_ms"], 250);
    }

    fn utc(v: &serde_json::Value, k: &str) -> jiff::Timestamp {
        v[k].as_str()
            .unwrap_or_else(|| panic!("{k} not a string: {v}"))
            .parse()
            .unwrap_or_else(|e| panic!("{k} not a UTC time ({e}): {v}"))
    }

    /// PTT down and up are logged when the radio had them, not when rf-tui began sending them (the guard's write gap
    /// comes first): neither logged time is before the radio received the frame.
    #[test]
    fn the_logged_ptt_times_are_not_before_the_radio_had_them() {
        let d = tmp();
        let (mut r, _h) = fm_radio();
        let got = std::rc::Rc::new(std::cell::RefCell::new((None, None)));
        let g = got.clone();
        let o = key_logged(
            Line::with(&mut r, move |f, _| {
                if is_ptt_down(f) {
                    g.borrow_mut().0.get_or_insert(jiff::Timestamp::now());
                } else if f.0 == PTT && f.1 == RELEASE {
                    g.borrow_mut().1.get_or_insert(jiff::Timestamp::now());
                }
            }),
            &["--seconds", "1", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 0, "{}", o.run.text());
        let v = &lines(d.path())[0];
        let (rx_down, rx_up) = *got.borrow();
        let ms = jiff::SignedDuration::from_millis(1);
        // the log truncates to the millisecond
        assert!(utc(v, "ptt_down_utc") + ms >= rx_down.unwrap(), "{v}");
        assert!(utc(v, "ptt_up_utc") + ms >= rx_up.unwrap(), "{v}");
    }

    /// The key times in the log: PTT down answered, first and last poll that saw `state=tx`, PTT up answered, in that
    /// order, all before the line was written; the seen window agrees with `tx_seen_ms`.
    #[test]
    fn the_log_records_the_key_times_in_order() {
        let d = tmp();
        let start = jiff::Timestamp::now();
        let (mut r, _h) = fm_radio();
        let o = key_logged(
            Line::new(&mut r),
            &["--seconds", "2", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 0, "{}", o.run.text());
        let l = lines(d.path());
        let v = &l[0];
        let down = utc(v, "ptt_down_utc");
        let first = utc(v, "tx_first_seen_utc");
        let last = utc(v, "tx_last_seen_utc");
        let up = utc(v, "ptt_up_utc");
        let written = utc(v, "time_utc");
        assert!(start <= down, "{v}");
        assert!(
            down <= first && first <= last && last <= up && up <= written,
            "{v}"
        );
        // the hold is 2 s from PTT down sent; both times are answers, PTT down's up to a write gap and a round-trip
        // after it was sent
        assert!(up.duration_since(down).as_millis() >= 1500, "{v}");
        let seen = i128::from(v["tx_seen_ms"].as_u64().unwrap());
        let span = last.duration_since(first).as_millis();
        assert!(
            (span - seen).abs() <= 1,
            "span {span} vs tx_seen_ms {seen}: {v}"
        );
        assert!(v["radio_uptime_ms"].is_u64(), "{v}");
        let at = utc(v, "radio_uptime_at_utc");
        assert!(down <= at && at <= up, "{v}");
        assert_eq!(v["poll_ms"], 250);
    }

    /// Refused after the plan was shown (the VFO retuned while it was read): logged with exit 3.
    #[test]
    fn a_run_refused_after_the_plan_is_logged() {
        let d = tmp();
        let (mut r, h) = fm_radio();
        h.set_live_vfo(Some(LiveVfo {
            rx_hz: 145_500_000,
            tx_hz: 145_500_000,
            ..LiveVfo::default()
        }));
        let o = key_logged(
            Line::with(&mut r, |f, h| {
                if f.0 == RADIO && f.1 == [7, 0xFF] {
                    h.set_live_vfo(Some(LiveVfo {
                        rx_hz: 145_550_000,
                        tx_hz: 145_550_000,
                        ..LiveVfo::default()
                    }));
                    h.set_power(0);
                }
            }),
            &["--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 3, "{}", o.run.text());
        assert!(h.tx_log().is_empty());
        let l = lines(d.path());
        assert_eq!(l.len(), 1);
        assert_eq!(l[0]["confirmed_by"], "flag");
        assert_eq!(l[0]["exit_code"], 3);
        assert_eq!(l[0]["tx_hz"], 145_500_000, "the plan's frequency");
        assert_eq!(l[0]["ptt_sent"], false, "{}", l[0]);
        assert!(
            l[0]["ptt_down_utc"].is_null() && l[0]["ptt_up_utc"].is_null(),
            "{}",
            l[0]
        );
    }

    /// Refused before any plan (`--tone` in FM): nothing to log.
    #[test]
    fn a_run_refused_before_the_plan_is_not_logged() {
        let d = tmp();
        let (mut r, _h) = fm_radio();
        let o = key_logged(
            Line::new(&mut r),
            &["--tone", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 3, "{}", o.run.text());
        assert!(lines(d.path()).is_empty());
    }

    #[test]
    fn an_unwritable_log_warns_and_the_run_still_passes() {
        let d = tmp();
        // the data dir is a file: nothing can be created in it
        let blocked = d.path().join("not-a-dir");
        std::fs::write(&blocked, b"x").unwrap();
        let (mut r, h) = fm_radio();
        let o = key_logged(
            Line::new(&mut r),
            &["--seconds", "1", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(blocked.clone()),
            &|| false,
        );
        assert_eq!(o.run.code, 0, "{}", o.run.text());
        assert!(
            o.run.err.contains("warning: the transmit log"),
            "{}",
            o.run.err
        );
        assert_eq!(h.tx_log().len(), 1);
        // and a run with no data dir at all says so the same way
        let (mut r2, _h2) = fm_radio();
        let o2 = key_logged(
            Line::new(&mut r2),
            &["--seconds", "1", "--transmit"],
            "",
            (false, false),
            TransmitLog::Unavailable("no HOME".into()),
            &|| false,
        );
        assert_eq!(o2.run.code, 0, "{}", o2.run.text());
        assert!(
            o2.run.err.contains("warning: the transmit log"),
            "{}",
            o2.run.err
        );
    }

    #[test]
    fn without_transmit_and_without_a_terminal_it_is_still_refused() {
        let d = tmp();
        for ttys in [(false, true), (true, false), (false, false)] {
            let (mut r, h) = fm_radio();
            let o = key_logged(
                Line::new(&mut r),
                &[],
                "transmit\n",
                ttys,
                TransmitLog::At(d.path().to_path_buf()),
                &|| false,
            );
            assert_eq!(o.run.code, 3, "{}", o.run.text());
            assert!(frames(&h).is_empty(), "the port never opened");
        }
        assert!(lines(d.path()).is_empty());
    }

    /// Ctrl-C (or a script's SIGTERM) after the start but before the lift: refused, nothing lifted or keyed.
    #[test]
    fn an_interrupt_before_the_lift_lifts_nothing_with_transmit() {
        let d = tmp();
        let (mut r, h) = fm_radio();
        let o = key_logged(
            Line::new(&mut r),
            &["--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| true,
        );
        assert_eq!(o.run.code, 3, "{}", o.run.text());
        assert!(o.run.err.contains("nothing was lifted"), "{}", o.run.err);
        assert!(!frames(&h).iter().any(is_tx_class));
        assert!(h.fence().block);
    }

    /// SIGTERM during the hold (the flag the frame polls): PTT released, then the fence re-blocked and confirmed.
    #[test]
    fn an_interrupt_during_the_hold_releases_and_reblocks_with_transmit() {
        let d = tmp();
        let (mut r, h) = fm_radio();
        let h2 = h.clone();
        let stop = move || h2.ptt_down();
        let o = key_logged(
            Line::new(&mut r),
            &["--seconds", "3", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &stop,
        );
        assert_eq!(o.run.code, 10, "{}", o.run.text());
        assert_released_then_reblocked(&h);
        let v = &lines(d.path())[0];
        assert_eq!(v["exit_code"], 10);
        assert_eq!(v["ptt_sent"], true, "{v}");
        // keyed and released: both answered times logged, in order
        let (down, up) = (utc(v, "ptt_down_utc"), utc(v, "ptt_up_utc"));
        assert!(down <= up && up <= utc(v, "time_utc"), "{v}");
    }

    /// `--transmit` when the interrupt handler cannot be installed: refused (nothing lifted), logged as confirmed by
    /// the flag (it was; the handler failed after), with the run's real exit code.
    #[test]
    fn a_handler_failure_under_transmit_is_logged_as_flag() {
        let d = tmp();
        let (mut r, h) = fm_radio();
        let o = key_logged_handler(
            Line::new(&mut r),
            &["--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
            false,
        );
        assert_eq!(o.run.code, 3, "{}", o.run.text());
        assert!(!frames(&h).iter().any(is_tx_class));
        let l = lines(d.path());
        assert_eq!(l.len(), 1);
        assert_eq!(l[0]["confirmed_by"], "flag");
        assert_eq!(l[0]["exit_code"], 3);
    }

    /// A FIFO (or anything not a regular file) where the log goes: never opened for a blocking write; a warning, the
    /// run unchanged.
    #[cfg(unix)]
    #[test]
    fn a_fifo_in_place_of_the_log_is_skipped_with_a_warning() {
        use std::os::unix::ffi::OsStrExt;
        let d = tmp();
        let fifo = d.path().join("transmit-log.jsonl");
        let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let dir = d.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut r, _h) = fm_radio();
            let o = key_logged(
                Line::new(&mut r),
                &["--seconds", "1", "--transmit"],
                "",
                (false, false),
                TransmitLog::At(dir),
                &|| false,
            );
            let _ = tx.send((o.run.code, o.run.err));
        });
        let (code, err) = rx
            .recv_timeout(Duration::from_secs(60))
            .expect("the run must not block on the FIFO");
        assert_eq!(code, 0, "{err}");
        assert!(err.contains("warning: the transmit log"), "{err}");
        assert!(err.contains("not a regular file"), "{err}");
    }

    /// A panic after the plan (in the frame's own step: the fence lift): the frame releases and re-blocks, the panic
    /// goes on, and the run is still logged, its exit code `"panic"`.
    #[test]
    fn a_panic_after_the_plan_is_logged() {
        let d = tmp();
        let dir = d.path().to_path_buf();
        let (mut r, h) = fm_radio();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            key_logged(
                Line::with(&mut r, |f, _| {
                    if is_fence_one(f) {
                        panic!("injected panic at the fence lift");
                    }
                }),
                &["--seconds", "1", "--transmit"],
                "",
                (false, false),
                TransmitLog::At(dir),
                &|| false,
            )
        }));
        assert!(caught.is_err(), "the panic goes on");
        assert!(!h.ptt_down());
        assert!(h.fence().block);
        let l = lines(d.path());
        assert_eq!(l.len(), 1, "{l:?}");
        assert_eq!(l[0]["exit_code"], "panic");
        assert_eq!(l[0]["confirmed_by"], "flag");
        assert!(l[0]["ptt_sent"].is_null(), "not known: {}", l[0]);
    }

    /// A panic in the power restore, after the test: the line (exit `"panic"`) still has what the test saw: PTT down
    /// sent, its time, and how long transmitting was seen.
    #[test]
    fn a_panic_in_the_power_restore_keeps_the_test_evidence() {
        let d = tmp();
        let dir = d.path().to_path_buf();
        let (mut r, h) = fm_radio();
        h.set_power(2);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            key_logged(
                Line::with(&mut r, |f, _| {
                    if is_power_up(f) {
                        panic!("injected panic in the power restore");
                    }
                }),
                &["--seconds", "1", "--transmit"],
                "",
                (false, false),
                TransmitLog::At(dir),
                &|| false,
            )
        }));
        assert!(caught.is_err(), "the panic goes on");
        let l = lines(d.path());
        assert_eq!(l.len(), 1, "{l:?}");
        let v = &l[0];
        assert_eq!(v["exit_code"], "panic", "{v}");
        assert_eq!(v["ptt_sent"], true, "{v}");
        assert!(v["ptt_down_utc"].is_string(), "{v}");
        assert!(v["ptt_up_utc"].is_string(), "{v}");
        assert!(v["tx_seen_ms"].is_u64(), "{v}");
    }

    /// Stopped after the fence lift and before PTT down (Ctrl-C seen by the key-up): exit 10, and the log says PTT
    /// down was not sent.
    #[test]
    fn a_stop_before_ptt_down_logs_ptt_not_sent() {
        let d = tmp();
        let (mut r, h) = fm_radio();
        let lifted = std::rc::Rc::new(std::cell::Cell::new(false));
        let l2 = lifted.clone();
        let stop = move || lifted.get();
        let o = key_logged(
            Line::with(&mut r, move |f, _| {
                if is_fence_one(f) {
                    l2.set(true);
                }
            }),
            &["--seconds", "1", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &stop,
        );
        assert_eq!(o.run.code, 10, "{}", o.run.text());
        assert!(!frames(&h).iter().any(is_ptt_down), "no PTT down");
        assert!(h.fence().block);
        let v = &lines(d.path())[0];
        assert_eq!(v["exit_code"], 10);
        assert_eq!(v["ptt_sent"], false, "{v}");
        assert!(v["ptt_down_utc"].is_null(), "{v}");
    }

    /// PTT down attempted and its write failed (the sim drops it; on a real link the bytes may still have got
    /// there): exit 10, no PTT down time, and the log says it was sent, since `ptt_sent` is set before the send.
    #[test]
    fn a_failed_ptt_down_logs_ptt_sent() {
        let d = tmp();
        let (mut r, _h) = fm_radio();
        let o = key_logged(
            Line::faulty(&mut r, |f| {
                if is_ptt_down(f) {
                    Fault::Lose
                } else {
                    Fault::Pass
                }
            }),
            &["--seconds", "1", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 10, "{}", o.run.text());
        let v = &lines(d.path())[0];
        assert_eq!(v["ptt_sent"], true, "{v}");
        assert!(v["ptt_down_utc"].is_null(), "{v}");
    }

    /// A panic in the test after PTT down: how far it got is not known, so `ptt_sent` is null.
    #[test]
    fn a_panic_in_the_test_logs_ptt_sent_unknown() {
        let d = tmp();
        let (mut r, _h) = fm_radio();
        let o = key_logged(
            Line::faulty(&mut r, |f| {
                if is_ptt_down(f) {
                    Fault::PanicAfter
                } else {
                    Fault::Pass
                }
            }),
            &["--seconds", "1", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 10, "{}", o.run.text());
        let v = &lines(d.path())[0];
        assert!(v["ptt_sent"].is_null(), "{v}");
    }

    /// `--burst`: PTT down, the core view showing `state=tx`, and only then op 23 on with max_ms = the hold; a pass,
    /// the plan saying the audio, the log saying `"burst 1750 Hz"`.
    #[test]
    fn burst_keys_then_tones() {
        let d = tmp();
        let (mut r, h) = fm_radio();
        let tape = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let o = key_logged(
            Tap {
                line: Line::new(&mut r),
                tape: tape.clone(),
            },
            &["--seconds", "2", "--burst", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 0, "{}", o.run.text());
        assert!(
            o.run
                .out
                .contains("audio:       a steady 1750 Hz tone (RADIO op 23), not the microphone"),
            "{}",
            o.run.out
        );
        assert!(o.run.out.contains("key: PASS"), "{}", o.run.out);
        assert!(o.run.out.contains("tone burst seen: yes"), "{}", o.run.out);
        let f = frames(&h);
        let down = f.iter().position(is_ptt_down).expect("PTT down");
        let on = f.iter().position(is_burst_on).expect("the burst on");
        assert!(down < on, "PTT down before op 23: {f:?}");
        assert!(
            f[down..on]
                .iter()
                .any(|x| x.0 == 0x09 && x.1 == [view::SECTION_CORE]),
            "a core read between PTT down and op 23: {f:?}"
        );
        assert!(
            tape_between(&tape.borrow(), is_ptt_down, is_burst_on)
                .windows(8)
                .any(|w| w == b"state=tx"),
            "a core reply showing state=tx between PTT down and op 23"
        );
        // max_ms = 2 s x 1000 = 0x07D0
        assert_eq!(f[on].1, [23, 1, 0xD0, 0x07]);
        assert_eq!(f.iter().filter(|x| is_burst_on(x)).count(), 1, "{f:?}");
        let l = lines(d.path());
        assert_eq!(l.len(), 1, "{l:?}");
        assert_eq!(l[0]["audio"], "burst 1750 Hz");
        assert_eq!(l[0]["exit_code"], 0);
    }

    /// Ctrl-C (or SIGTERM) after the burst went on: PTT up, the fence blocked, then op 23 off.
    #[test]
    fn burst_interrupt_cleans_up() {
        let d = tmp();
        let (mut r, h) = fm_radio();
        let h2 = h.clone();
        let stop = move || frames(&h2).iter().any(is_burst_on);
        let o = key_logged(
            Line::new(&mut r),
            &["--seconds", "3", "--burst", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &stop,
        );
        assert_eq!(o.run.code, 10, "{}", o.run.text());
        assert!(o.run.err.contains("interrupted"), "{}", o.run.err);
        assert_burst_cleanup_order(&h);
        assert_released_then_reblocked(&h);
        assert_eq!(lines(d.path())[0]["audio"], "burst 1750 Hz");
    }

    /// `--tone`: logged as `"test tone"`.
    #[test]
    fn a_tone_run_is_logged_as_test_tone() {
        let d = tmp();
        let (mut r, _h) = radio_at(&["zone", "2"]);
        let o = key_logged(
            Line::new(&mut r),
            &["--seconds", "1", "--tone", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 0, "{}", o.run.text());
        assert_eq!(lines(d.path())[0]["audio"], "test tone");
    }

    // ---- --tag, --expect-hz, --expect-mode, --not-after; fixed-width times ----

    /// `t` as the log writes a time: `YYYY-MM-DDTHH:MM:SS.mmmZ`, always 24 characters.
    fn fixed_width(t: &str) -> bool {
        let b = t.as_bytes();
        b.len() == 24
            && b.iter().enumerate().all(|(i, c)| match i {
                4 | 7 => *c == b'-',
                10 => *c == b'T',
                13 | 16 => *c == b':',
                19 => *c == b'.',
                23 => *c == b'Z',
                _ => c.is_ascii_digit(),
            })
    }

    /// An hour from now, to the second, as `--not-after` takes it.
    fn in_an_hour() -> String {
        let t = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1);
        jiff::Timestamp::from_second(t.as_second())
            .unwrap()
            .to_string()
    }

    #[test]
    fn the_tag_and_the_checks_are_logged() {
        let d = tmp();
        let (mut r, h) = fm_radio();
        let not_after = in_an_hour();
        let o = key_logged(
            Line::new(&mut r),
            &[
                "--seconds",
                "1",
                "--transmit",
                "--tag",
                "bench-2027.01-01:a_7",
                "--expect-hz",
                "146520000",
                "--expect-mode",
                "fm",
                "--not-after",
                &not_after,
            ],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 0, "{}", o.run.text());
        assert_eq!(h.tx_log().len(), 1);
        let v = &lines(d.path())[0];
        assert_eq!(v["tag"], "bench-2027.01-01:a_7", "{v}");
        assert_eq!(v["expect_hz"], 146_520_000, "{v}");
        assert_eq!(v["expect_mode"], "fm", "{v}");
        let na = v["not_after_utc"].as_str().unwrap();
        assert!(fixed_width(na), "{na}");
        let want: jiff::Timestamp = not_after.parse().unwrap();
        assert_eq!(na.parse::<jiff::Timestamp>().unwrap(), want, "{v}");
        // the plan says what it was checked against
        assert!(o.run.out.contains("bench-2027.01-01:a_7"), "{}", o.run.out);
        assert!(o.run.out.contains("not after"), "{}", o.run.out);
    }

    #[test]
    fn without_the_flags_they_are_logged_null() {
        let d = tmp();
        let (mut r, _h) = fm_radio();
        let o = key_logged(
            Line::new(&mut r),
            &["--seconds", "1", "--transmit"],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 0, "{}", o.run.text());
        let v = &lines(d.path())[0];
        for k in ["tag", "expect_hz", "expect_mode", "not_after_utc"] {
            assert!(v[k].is_null(), "{k}: {v}");
        }
    }

    #[test]
    fn every_logged_time_is_fixed_width_to_the_millisecond() {
        let d = tmp();
        let (mut r, _h) = fm_radio();
        let o = key_logged(
            Line::new(&mut r),
            &["--seconds", "1", "--transmit", "--not-after", &in_an_hour()],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 0, "{}", o.run.text());
        let v = &lines(d.path())[0];
        for k in [
            "time_utc",
            "ptt_down_utc",
            "tx_first_seen_utc",
            "tx_last_seen_utc",
            "ptt_up_utc",
            "radio_uptime_at_utc",
            "not_after_utc",
        ] {
            let t = v[k].as_str().unwrap_or_else(|| panic!("{k}: {v}"));
            assert!(fixed_width(t), "{k} = {t}");
        }
    }

    /// `args` refused before the plan: exit 3, nothing lifted or keyed, nothing logged, `err` names `flag`.
    fn refused_before_the_plan(r: &mut SimRadio, h: &SimHandle, args: &[&str], flag: &str) {
        let d = tmp();
        let mut v = vec!["--seconds", "1", "--transmit"];
        v.extend_from_slice(args);
        let o = key_logged(
            Line::new(r),
            &v,
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 3, "{}", o.run.text());
        assert!(o.run.err.contains(flag), "{}", o.run.text());
        assert!(o.run.err.contains("nothing was"), "{}", o.run.text());
        assert!(
            !frames(h).iter().any(is_tx_class),
            "nothing keyed or lifted"
        );
        assert!(lines(d.path()).is_empty(), "not logged");
    }

    #[test]
    fn another_tx_frequency_than_expected_is_refused_with_nothing_sent() {
        let (mut r, h) = fm_radio();
        refused_before_the_plan(&mut r, &h, &["--expect-hz", "146521000"], "--expect-hz");
    }

    #[test]
    fn another_mode_than_expected_is_refused_with_nothing_sent() {
        let (mut r, h) = fm_radio();
        refused_before_the_plan(&mut r, &h, &["--expect-mode", "dmr"], "--expect-mode");
        let (mut r, h) = radio_at(&["zone", "2"]);
        refused_before_the_plan(&mut r, &h, &["--expect-mode", "fm"], "--expect-mode");
    }

    #[test]
    fn the_expected_mode_dmr_keys_in_dmr() {
        let d = tmp();
        let (mut r, h) = radio_at(&["zone", "2"]);
        let hz = core_key(&mut r, "tx_hz");
        let o = key_logged(
            Line::new(&mut r),
            &[
                "--seconds",
                "1",
                "--transmit",
                "--expect-mode",
                "dmr",
                "--expect-hz",
                &hz,
            ],
            "",
            (false, false),
            TransmitLog::At(d.path().to_path_buf()),
            &|| false,
        );
        assert_eq!(o.run.code, 0, "{}", o.run.text());
        assert_eq!(h.tx_log().len(), 1);
        assert_eq!(lines(d.path())[0]["expect_mode"], "dmr");
    }

    #[test]
    fn a_not_after_already_past_is_refused_with_nothing_sent() {
        let (mut r, h) = fm_radio();
        let past = (jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1)).to_string();
        refused_before_the_plan(&mut r, &h, &["--not-after", &past], "--not-after");
    }

    #[test]
    fn a_bad_tag_or_not_after_is_a_usage_error() {
        let long = "x".repeat(65);
        for bad in [
            vec!["--tag", ""],
            vec!["--tag", "a b"],
            vec!["--tag", "a\"b"],
            vec!["--tag", &long],
            vec!["--expect-hz", "432.450"],
            vec!["--expect-mode", "am"],
            vec!["--not-after", "2027-01-01"],
            vec!["--not-after", "2027-01-01T10:00:00"],
        ] {
            let mut v = vec!["test", "key", "--port", "sim"];
            v.extend_from_slice(&bad);
            assert!(TestCli::try_parse_from(&v).is_err(), "{bad:?} parses");
        }
        let ok = "x".repeat(64);
        assert!(TestCli::try_parse_from(["test", "key", "--port", "sim", "--tag", &ok]).is_ok());
    }
}

/// `rf-tui --help` lists `test` with its one-line story: it names the `test key --transmit` exception, not only the
/// typed word.
#[test]
fn top_level_help_names_the_transmit_flag_exception() {
    use clap::CommandFactory;
    #[derive(Parser)]
    struct Top {
        #[command(subcommand)]
        _c: rf_tui::cli::Command,
    }
    let help = Top::command().render_help().to_string();
    let line: String = help
        .split("\n  ")
        .find(|l| l.trim_start().starts_with("test "))
        .expect("test is listed")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(line.contains("type `transmit` at a terminal"), "{line}");
    assert!(
        line.contains(
            "The one exception: `test key --transmit` takes the flag as the confirmation"
        ),
        "{line}"
    );
    assert!(
        line.contains("the operator stays responsible for what it transmits"),
        "{line}"
    );
}
