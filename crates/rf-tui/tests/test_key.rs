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
use dm32_sim::{Fence, LiveVfo, SimConfig, SimHandle, SimRadio};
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
}

impl<'a> Line<'a> {
    fn new(r: &'a mut SimRadio) -> Self {
        let h = r.handle();
        Self { r, h, after: None }
    }
    fn with(r: &'a mut SimRadio, f: impl FnMut(&(u8, Vec<u8>), &SimHandle) + 'a) -> Self {
        let h = r.handle();
        Self {
            r,
            h,
            after: Some(Box::new(f)),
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
        self.r.write_all(b)?;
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
fn is_tx_class(f: &(u8, Vec<u8>)) -> bool {
    f.0 == PTT
        || is_fence_one(f)
        || (f.0 == RADIO && f.1 == [35, 0, 0])
        || (f.0 == RADIO && f.1.first() == Some(&33))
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
    // the VFO keeps its power: said so
    assert!(o.out.contains("the VFO keeps"), "{}", o.out);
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

/// On the VFO the power is stepped down before the question: the note says it stays even when the run is declined.
#[test]
fn the_vfo_note_says_the_power_stays_even_if_declined() {
    let (mut r, h) = fm_radio();
    h.set_live_vfo(Some(LiveVfo::default()));
    let o = key_with(Line::new(&mut r), &[], "no\n", (true, true));
    assert_eq!(o.code, 5, "{}", o.text());
    assert!(o.out.contains("even if you do not go on"), "{}", o.out);
    assert_eq!(core_key(&mut r, "power"), "0");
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

/// The frame itself: a plan with the DMR test tone in FM is refused before anything is lifted (parrot is always
/// DMR, so this only strengthens it).
#[cfg(feature = "test-util")]
mod frame {
    use super::*;
    use rf_tui::control::ControlSession;
    use rf_tui::onair::{Audio, OperatorOk, Place, PlanFence, TxPlan, key_up, run_onair};

    #[test]
    fn the_test_tone_needs_dmr() {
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
            cc: None,
            ts: None,
            target: None,
            hold_ms: 1000,
            max_ms: 1300,
            keyups: 1,
            audio: Audio::TestTone,
            fence: PlanFence::OneFrequency,
            place: Place::Channel,
        };
        let e = run_onair(
            &mut s,
            &plan,
            &|| false,
            |_| Ok(OperatorOk::for_test()),
            |tx, armed| key_up(tx, armed, &plan, T, &|| false),
        )
        .unwrap_err();
        assert_eq!(e.exit_code(), 3, "{e}");
        assert!(e.to_string().contains("DMR"), "{e}");
        drop(s);
        assert!(!frames(&h).iter().any(is_tx_class));
    }
}
