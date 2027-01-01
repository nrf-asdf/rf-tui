//! The on-air frame and `test parrot`, against the simulated radio only (never a serial port).
//!
//! The codeplug is the synthetic conformance corpus (never a real one): zone 2 "Digital" holds channel 1 "DMR TS1"
//! (DMR, talk target TG 91, group) and channel 2 "DMR TS2"; the radio's own ID is 9990001. The sim's parrot answers
//! a group call to its ID with a private call from that ID to the radio's own, as long as the call it heard.
//!
//! Each run goes through the real command (`run_test_with`, the typed word given on a terminal the test vouches
//! for), or, for the exit paths a command cannot reach on demand (a panic, Ctrl-C at a chosen moment), through
//! `run_onair` with the test-only operator token. Those (`mod frame`) need the `test-util` feature, as the guard tests
//! in dm32-proto do: `cargo test --workspace --all-features` (what CI runs) includes them; a plain `cargo test` skips
//! them.

#[path = "common/bin.rs"]
mod isolated;
use std::cell::Cell;
use std::io::{BufRead, Cursor};
use std::time::Duration;

use clap::Parser;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::Timing;
use dm32_proto::transport::Transport;
use dm32_proto::view;
use dm32_sim::{Parrot, Pending, SimConfig, SimHandle, SimRadio};
use rf_tui::confirm::Tty;
use rf_tui::live_cmd::{LiveCmd, LiveEnv, run_live_with};
use rf_tui::onair::{self, TxPlan, parrot_max_ms};
use rf_tui::test_cmd::{TestCmd, run_test_with};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const T: Duration = Duration::from_millis(400);

const PTT: u8 = 0x07;
const RADIO: u8 = 0x0A;
const RELEASE: [u8; 3] = [0x00, 0x10, 0x27];
const OWN_ID: u32 = 9_990_001;
const TG: u32 = 91;

/// A borrowed sim radio, with an optional hook on every write: `Act` says what the line does with it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    Pass,
    /// The bytes never reach the radio; the write fails.
    Lose,
    /// The radio gets them; the host's write still reports a failure (its answer is lost to the host).
    FailAfter,
    /// The radio gets them, then the host panics (a bug in the frame's own steps).
    PanicAfter,
    /// The host panics before they are sent.
    PanicBefore,
}

type Rule<'a> = Box<dyn FnMut(&(u8, Vec<u8>), &SimHandle) -> Act + 'a>;

struct Line<'a> {
    r: &'a mut SimRadio,
    h: SimHandle,
    rule: Option<Rule<'a>>,
}

impl<'a> Line<'a> {
    fn new(r: &'a mut SimRadio) -> Self {
        let h = r.handle();
        Self { r, h, rule: None }
    }
    fn with(r: &'a mut SimRadio, rule: impl FnMut(&(u8, Vec<u8>), &SimHandle) -> Act + 'a) -> Self {
        let h = r.handle();
        Self {
            r,
            h,
            rule: Some(Box::new(rule)),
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
        let act = match (decode(b), &mut self.rule) {
            (Some(f), Some(rule)) => rule(&f, &self.h),
            _ => Act::Pass,
        };
        let lost = || std::io::Error::new(std::io::ErrorKind::BrokenPipe, "simulated line fault");
        match act {
            Act::Pass => self.r.write_all(b),
            Act::Lose => Err(lost()),
            Act::FailAfter => {
                self.r.write_all(b)?;
                Err(lost())
            }
            Act::PanicAfter => {
                self.r.write_all(b)?;
                panic!("injected panic after a frame was sent");
            }
            Act::PanicBefore => panic!("injected panic before a frame was sent"),
        }
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.r.read(buf, timeout)
    }
}

/// The debug frames written to the sim: (cmd, payload).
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
/// Anything that could key the transmitter or open the fence.
fn is_tx_class(f: &(u8, Vec<u8>)) -> bool {
    f.0 == PTT
        || is_fence_one(f)
        || (f.0 == RADIO && f.1 == [35, 0, 0])
        || (f.0 == RADIO && f.1.first() == Some(&33))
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

/// The DMR zone: the radio on zone 2 "Digital", channel 1 (TG 91), through `live zone 2` (which leaves the fence
/// blocking, as every control command does).
fn dmr_radio() -> (SimRadio, SimHandle) {
    let mut r = SimRadio::new(SimConfig::firmware_dm32().with_codeplug(CORPUS));
    let h = r.handle();
    let o = live(Line::new(&mut r), &["zone", "2"], "", (false, false));
    assert_eq!(o.code, 0, "{}", o.text());
    (r, h)
}

thread_local! {
    /// How long after the prompt the typed answer is taken to arrive: a person by default (`None`: the real clock,
    /// so the test's ready-made line arrives at once, as a pasted one would).
    static ANSWER_AFTER: Cell<Option<Duration>> = const { Cell::new(Some(Duration::from_secs(2))) };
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
        input: match ANSWER_AFTER.with(Cell::get) {
            Some(d) => Tty::new(reader as &mut dyn BufRead, ttys.0).answered_after(d),
            None => Tty::new(reader as &mut dyn BufRead, ttys.0),
        },
        stdout_tty: ttys.1,
        poll: Duration::from_millis(250),
        stop,
        on_confirmed: &|| Ok(()),
    }
}

fn live<X: Transport>(t: X, args: &[&str], input: &str, ttys: (bool, bool)) -> Run {
    let mut v = vec!["live"];
    v.extend_from_slice(args);
    v.extend_from_slice(&["--port", "sim"]);
    let cmd = LiveCli::try_parse_from(v).expect("parses").cmd;
    let mut reader = Cursor::new(input.as_bytes().to_vec());
    let mut e = env(&mut reader, ttys, &|| false);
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

/// `test <args> --port sim` over `t`, `input` typed, stdin and stdout terminals as `ttys`.
fn test_cmd<X: Transport>(
    t: X,
    args: &[&str],
    input: &str,
    ttys: (bool, bool),
    stop: &dyn Fn() -> bool,
) -> Run {
    let mut v = vec!["test"];
    v.extend_from_slice(args);
    v.extend_from_slice(&["--port", "sim"]);
    let cmd = TestCli::try_parse_from(v).expect("parses").cmd;
    let mut reader = Cursor::new(input.as_bytes().to_vec());
    let mut e = env(&mut reader, ttys, stop);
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

fn parrot<X: Transport>(t: X, extra: &[&str], input: &str) -> Run {
    let mut a = vec!["parrot", "--channel", "1", "--seconds", "2"];
    a.extend_from_slice(extra);
    test_cmd(t, &a, input, (true, true), &|| false)
}

fn echoing(h: &SimHandle) {
    h.set_parrot(Parrot {
        id: TG,
        delay_ms: 400,
        answer: true,
        late_ms: None,
    });
}

fn silent_parrot(h: &SimHandle) {
    h.set_parrot(Parrot {
        id: TG,
        delay_ms: 400,
        answer: false,
        late_ms: None,
    });
}

/// The channel's TX frequency, read from the radio.
fn tx_hz(r: &mut SimRadio) -> u32 {
    let s = view::read_section(r, T, view::SECTION_CORE, "core").unwrap();
    s.get("tx_hz").unwrap().parse().unwrap()
}

fn core_key(r: &mut SimRadio, k: &str) -> String {
    view::read_section(r, T, view::SECTION_CORE, "core")
        .unwrap()
        .get(k)
        .unwrap_or_else(|| panic!("core has {k}"))
        .to_string()
}

/// After any run that keyed: PTT up, the fence blocking, and every transmit-class frame after the last PTT down in
/// the right order: PTT up, then the block, never the reverse.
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
    assert!(down < rel && rel < blk);
    // and the view was read after the block (the confirmation)
    assert!(
        f[blk..]
            .iter()
            .any(|x| x.0 == 0x09 && x.1 == [view::SECTION_CORE])
    );
}

// ---- the parrot ----

#[test]
fn parrot_passes_on_echo() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let o = parrot(Line::new(&mut r), &[], "transmit\n");
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(o.out.contains("parrot: PASS"), "{}", o.out);
    assert!(
        o.out.contains(&format!("src={TG} dst={OWN_ID} private")),
        "{}",
        o.out
    );
    assert!(o.out.contains("rx_calls_played 0 -> 1"), "{}", o.out);
    // the measured length: at least half the 2 s less the 1 s publishing lag, and printed
    assert!(o.out.contains("ms in the radio's call view"), "{}", o.out);
    assert!(o.err.contains("TX fence left blocking"), "{}", o.err);
    assert_released_then_reblocked(&h);
    // the 2 s hold is ~2 s on air (from the 160 ms talk permit) plus the DMR tail, on the radio's clock
    let ms = h.tx_log()[0].ms;
    assert!((1700..=4100).contains(&ms), "on air {ms} ms");
    // the test tone around the key-up: on before PTT down, off after the re-block
    let f = frames(&h);
    let on = f.iter().position(|x| is_tone(x, 1)).expect("tone on");
    let down = f.iter().position(is_ptt_down).unwrap();
    let blk = f.iter().rposition(is_block).unwrap();
    let off = f.iter().rposition(|x| is_tone(x, 0)).expect("tone off");
    assert!(on < down && blk < off, "{f:?}");
}

#[test]
fn tx_only_on_test_frequency() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let hz = tx_hz(&mut r);
    let o = parrot(Line::new(&mut r), &[], "transmit\n");
    assert_eq!(o.code, 0, "{}", o.text());
    let log = h.tx_log();
    assert_eq!(log.len(), 1, "one keying: {log:?}");
    assert_eq!(log[0].hz, hz);
    // the fence was opened to that frequency only
    let one: Vec<_> = frames(&h).into_iter().filter(is_fence_one).collect();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].1[3..], hz.to_le_bytes());
    assert_eq!(h.refused_tx(), 0);
}

#[test]
fn ptt_max_ms_is_seconds_plus_300_capped() {
    assert_eq!(parrot_max_ms(2).unwrap(), 2300);
    assert_eq!(parrot_max_ms(3).unwrap(), 3300);
    assert_eq!(parrot_max_ms(8).unwrap(), 8300);
    assert_eq!(parrot_max_ms(9).unwrap(), 9300);
    assert!(parrot_max_ms(10).is_err(), "10 300 ms is over the cap");
    // --seconds is 2-8 (default 3)
    for bad in ["1", "9", "0"] {
        assert!(
            TestCli::try_parse_from([
                "test",
                "parrot",
                "--port",
                "sim",
                "--channel",
                "1",
                "--seconds",
                bad
            ])
            .is_err(),
            "{bad}"
        );
    }
    let TestCmd::Parrot(a) =
        TestCli::try_parse_from(["test", "parrot", "--port", "sim", "--channel", "1"])
            .unwrap()
            .cmd
    else {
        unreachable!("parsed as parrot")
    };
    assert_eq!(a.seconds, 3);
    // and the frame a run sends: PTT down with 2300 = 0x08FC
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let o = parrot(Line::new(&mut r), &[], "transmit\n");
    assert_eq!(o.code, 0, "{}", o.text());
    let downs: Vec<_> = frames(&h).into_iter().filter(is_ptt_down).collect();
    assert_eq!(downs, [(PTT, vec![1, 0xFC, 0x08])]);
}

#[test]
fn no_echo_fails_9() {
    let (mut r, h) = dmr_radio();
    silent_parrot(&h);
    let o = parrot(Line::new(&mut r), &[], "transmit\n");
    assert_eq!(o.code, 9, "{}", o.text());
    assert!(o.out.contains("parrot: FAIL"), "{}", o.out);
    assert!(
        o.out
            .contains("no played private call from the talk target 91 to this radio"),
        "{}",
        o.out
    );
    assert_eq!(h.tx_log().len(), 1, "it did transmit");
    assert_released_then_reblocked(&h);
}

#[test]
fn late_echo_after_10s_fails() {
    let (mut r, h) = dmr_radio();
    h.set_parrot(Parrot {
        id: TG,
        delay_ms: 400,
        answer: true,
        // the 2 s over's echo starts 7.8 s after our tail ends and lasts as long: it ends ~10.5-11.3 s after PTT
        // up, played and heard (listening runs 2 s past the window) but past the 10 s rule
        late_ms: Some(7800),
    });
    let o = parrot(Line::new(&mut r), &[], "transmit\n");
    assert_eq!(o.code, 9, "{}", o.text());
    assert!(o.out.contains("parrot: FAIL"), "{}", o.out);
    assert!(
        o.out.contains("rx_calls_played 0 -> 1"),
        "played: {}",
        o.out
    );
    assert!(
        o.out.contains("outside the 10 s after PTT up"),
        "the window rule, not 'no call': {}",
        o.out
    );
    assert_released_then_reblocked(&h);
}

/// An echo from the talk target that is too short (here 1.8 s against a 4 s key-up: seen for at most 0.8 s, short
/// of half the PTT time less the 1 s publishing lag) is not a pass, though it was played.
#[test]
fn short_echo_fails_9() {
    let (mut r, h) = dmr_radio();
    silent_parrot(&h);
    let released = Cell::new(false);
    let o = test_cmd(
        Line::with(&mut r, |f, h| {
            if is_release(f) && !released.replace(true) {
                // 1 s after PTT up, clear of our own tail: on air 1.8 s, shown from its second 1 s on
                let h2 = h.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(1000));
                    h2.inject_call(TG, OWN_ID, 1800);
                });
            }
            Act::Pass
        }),
        &["parrot", "--channel", "1", "--seconds", "4"],
        "transmit\n",
        (true, true),
        &|| false,
    );
    assert_eq!(o.code, 9, "{}", o.text());
    assert!(o.out.contains("rx_calls_played 0 -> 1"), "{}", o.out);
    assert!(o.out.contains("short of 1000 ms"), "{}", o.out);
}

/// Review focus 2: another station heard in the window (here, calling the radio privately right after our key-up)
/// is reported and does not pass the test.
#[test]
fn other_station_in_window_is_not_a_pass() {
    let (mut r, h) = dmr_radio();
    silent_parrot(&h);
    let released = Cell::new(false);
    let o = parrot(
        Line::with(&mut r, |f, h| {
            if is_release(f) && !released.replace(true) {
                // on air from now for 2.5 s; heard once our own tail ends
                h.inject_call(1_234_567, OWN_ID, 2500);
            }
            Act::Pass
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 9, "{}", o.text());
    assert!(o.out.contains("src=1234567"), "{}", o.out);
    assert!(
        o.out.contains("another station: reported, not counted"),
        "{}",
        o.out
    );
    assert!(o.out.contains("parrot: FAIL"), "{}", o.out);
}

/// Another station's parrot echo (a private call from the talk target to ANOTHER ID) arrives in the window, and
/// the radio plays it because `hear_all` is set (dmr_call.c:597): from the right source, played, long enough, in
/// time, but not addressed to us. Not a pass.
#[test]
fn another_stations_echo_to_another_id_is_not_a_pass() {
    let (mut r, h) = dmr_radio();
    silent_parrot(&h);
    h.set_hear_all(true);
    let released = Cell::new(false);
    let o = parrot(
        Line::with(&mut r, |f, h| {
            if is_release(f) && !released.replace(true) {
                h.inject_private_call(TG, 1_234_567, 2500);
            }
            Act::Pass
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 9, "{}", o.text());
    assert!(o.out.contains("parrot: FAIL"), "{}", o.out);
    assert!(o.out.contains("dst=1234567 private"), "{}", o.out);
    assert!(o.out.contains("not addressed to this radio"), "{}", o.out);
}

/// The fence refused our PTT (something else set it to another frequency after the frame lifted it): the radio
/// counts the refusal and never transmits. An echo to us then (a stale one, or another station's test) must not
/// pass a test that did not transmit: exit 9, saying why.
#[test]
fn fence_refusing_our_ptt_is_not_a_pass() {
    let (mut r, h) = dmr_radio();
    silent_parrot(&h);
    let refused0 = h.refused_tx();
    let (down, released) = (Cell::new(false), Cell::new(false));
    let o = parrot(
        Line::with(&mut r, |f, h| {
            if is_ptt_down(f) && !down.replace(true) {
                h.set_fence(dm32_sim::Fence {
                    block: false,
                    hz: vec![146_520_000],
                });
            }
            if is_release(f) && !released.replace(true) {
                h.inject_private_call(TG, OWN_ID, 2500);
            }
            Act::Pass
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(h.refused_tx(), refused0 + 1, "the radio refused the keying");
    assert!(h.tx_log().is_empty(), "nothing went on air");
    assert_eq!(o.code, 9, "{}", o.text());
    assert!(o.out.contains("parrot: FAIL"), "{}", o.out);
    assert!(o.out.contains("refused"), "{}", o.out);
    assert!(
        o.out.contains("never showed the radio transmitting"),
        "{}",
        o.out
    );
    assert!(h.fence().block, "blocking again");
}

/// Review focus 3: a transport error after PTT down (one write lost on the line) ends the hold; the frame releases
/// PTT, then re-blocks, then confirms, and exits 10 saying so.
#[test]
fn error_after_keyup_releases_and_reblocks() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let armed = Cell::new(false);
    let o = parrot(
        Line::with(&mut r, |f, _| {
            if is_ptt_down(f) {
                armed.set(true);
                return Act::Pass;
            }
            if armed.replace(false) {
                return Act::Lose;
            }
            Act::Pass
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.err.contains("after PTT down"), "{}", o.err);
    assert!(o.err.contains("PTT released: done"), "{}", o.err);
    assert!(o.err.contains("TX fence re-blocked: done"), "{}", o.err);
    assert!(
        o.err
            .contains("TX fence confirmed blocking in the radio's view: done"),
        "{}",
        o.err
    );
    assert_released_then_reblocked(&h);
}

#[test]
fn ptt_down_answer_lost_releases_and_reblocks() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let o = parrot(
        Line::with(&mut r, |f, _| {
            if is_ptt_down(f) {
                Act::FailAfter
            } else {
                Act::Pass
            }
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.err.contains("PTT down"), "{}", o.err);
    assert_released_then_reblocked(&h);
}

#[test]
fn release_lost_once_is_sent_again() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let lost = Cell::new(false);
    let o = parrot(
        Line::with(&mut r, |f, _| {
            if is_release(f) && !lost.replace(true) {
                Act::Lose
            } else {
                Act::Pass
            }
        }),
        &[],
        "transmit\n",
    );
    // the retry went through: the test runs to its verdict
    assert_eq!(o.code, 0, "{}", o.text());
    assert_eq!(
        frames(&h).iter().filter(|f| is_release(f)).count(),
        1,
        "the lost one never reached the radio"
    );
    assert_released_then_reblocked(&h);
}

/// A cable pulled after PTT down: nothing more reaches the radio. Its own PTT time-out ends the keying; the fence
/// cannot be confirmed, so the exit is 8 and the output says the fence may still be open.
#[test]
fn cable_pull_after_keyup_exits_8_fence_unknown() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let pulled = Cell::new(false);
    let o = parrot(
        Line::with(&mut r, |f, _| {
            if pulled.get() {
                return Act::Lose;
            }
            if is_ptt_down(f) {
                pulled.set(true);
            }
            Act::Pass
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 8, "{}", o.text());
    assert!(o.err.contains("PTT released: FAILED"), "{}", o.err);
    assert!(o.err.contains("PTT time-out ends the keying"), "{}", o.err);
    assert!(o.err.contains("TX fence state unknown"), "{}", o.err);
    // the radio's own time-out (2300 ms from PTT down) lets PTT go
    h.advance(2500);
    assert!(!h.ptt_down(), "the radio's PTT time-out released it");
}

/// The fence check at the end of the frame fails (two reads lost on the line), so the frame exits 8: the command
/// checks once more before it ends, and says the fence is now confirmed blocking.
#[test]
fn a_failed_final_fence_check_is_tried_once_more() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let (off, lost) = (Cell::new(false), Cell::new(0));
    let o = parrot(
        Line::with(&mut r, |f, _| {
            if off.get() && lost.get() < 2 {
                lost.set(lost.get() + 1);
                return Act::Lose;
            }
            if is_tone(f, 0) {
                off.set(true);
            }
            Act::Pass
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 8, "{}", o.text());
    assert!(o.err.contains("TX fence state unknown"), "{}", o.err);
    assert!(
        o.err.contains("confirmed blocking on a second check"),
        "{}",
        o.err
    );
    assert!(o.err.contains("TX fence left blocking"), "{}", o.err);
    assert!(h.fence().block);
}

/// A radio restart during the hold clears the fence (and drops PTT): the hold sees the fence change, the frame
/// releases, re-blocks and confirms, exit 10.
#[test]
fn restart_during_keyup_releases_and_reblocks() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let downs = Cell::new(0u32);
    let o = parrot(
        Line::with(&mut r, |f, h| {
            if is_ptt_down(f) {
                downs.set(1);
            } else if downs.get() >= 1 && f.0 == 0x09 && f.1 == [view::SECTION_CORE] {
                downs.set(downs.get() + 1);
                if downs.get() == 3 {
                    h.restart();
                }
            }
            Act::Pass
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.err.contains("the radio may have restarted"), "{}", o.err);
    assert_released_then_reblocked(&h);
}

#[test]
fn pending_traffic_refuses_3_nothing_sent() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    h.set_pending(Pending {
        data_busy: true,
        ..Pending::default()
    });
    let o = parrot(Line::new(&mut r), &[], "transmit\n");
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains("its own traffic waiting"), "{}", o.err);
    assert!(
        frames(&h).iter().all(|f| !is_tx_class(f)),
        "{:?}",
        frames(&h)
    );
    assert!(h.tx_log().is_empty());
    assert!(h.fence().block);
}

/// A beacon due inside the window is found after the typed word (the operator may take a while), and refuses.
#[test]
fn beacon_due_in_window_refuses_3_nothing_sent() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    h.set_pending(Pending {
        aprs_next_s: Some(8),
        ..Pending::default()
    });
    let o = parrot(Line::new(&mut r), &[], "transmit\n");
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains("APRS beacon is due"), "{}", o.err);
    assert!(frames(&h).iter().all(|f| !is_tx_class(f)));
    assert!(h.tx_log().is_empty());
}

#[test]
fn power_forced_low_and_shown_in_plan() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    assert_ne!(
        core_key(&mut r, "power"),
        "0",
        "the corpus channel is not at the lowest level"
    );
    let o = parrot(Line::new(&mut r), &[], "transmit\n");
    assert_eq!(o.code, 0, "{}", o.text());
    assert_eq!(core_key(&mut r, "power"), "0");
    let line = o
        .out
        .lines()
        .find(|l| l.contains("power:"))
        .expect("a power line");
    assert!(line.contains("L-") && line.contains("the lowest"), "{line}");
    // the plan was shown before the question, and names what the operator needs
    let plan_at = o.out.find("On-air test: parrot").expect("the plan");
    let ask_at = o.out.find("Type `transmit`").expect("the question");
    assert!(plan_at < ask_at);
    for want in [
        "frequency:",
        "mode:        dmr, CC",
        "talk target: 91 (group)",
        "held 2.0 s, 1 key-up",
        "at most about 4.1 s per key-up",
        "DMR tail",
        "You, the operator, are responsible",
    ] {
        assert!(o.out.contains(want), "{want}:\n{}", o.out);
    }
    // the steps down happened before anything transmit-class
    let f = frames(&h);
    let first_tx = f.iter().position(is_tx_class).unwrap();
    let last_power = f
        .iter()
        .rposition(|x| x.0 == RADIO && x.1 == [7, 0xFF])
        .expect("op 7 -1");
    assert!(last_power < first_tx);
}

#[test]
fn no_test_tone_falls_back_to_mic_and_says_so() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    h.set_features(false, false);
    let o = parrot(Line::new(&mut r), &[], "transmit\n");
    assert!(o.out.contains("no DMR test tone"), "{}", o.out);
    assert!(o.out.contains("the microphone"), "{}", o.out);
    assert!(
        frames(&h)
            .iter()
            .all(|f| f.0 != RADIO || f.1.first() != Some(&33)),
        "no op 33"
    );
    assert!(o.code == 0 || o.code == 9, "{}", o.text());
}

#[test]
fn compare_without_voice_capture_refused() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    h.set_features(true, false);
    let n = frames(&h).len();
    let o = parrot(Line::new(&mut r), &["--compare"], "transmit\n");
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains("--compare needs voice capture"), "{}", o.err);
    assert!(o.err.contains("no voice capture"), "{}", o.err);
    // reads only: not even the fence
    assert!(frames(&h)[n..].iter().all(|f| f.0 != RADIO && f.0 != PTT));
}

#[test]
fn wrong_word_exits_5_nothing_sent() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    for word in ["nope\n", "Transmit\n", ""] {
        let o = parrot(Line::new(&mut r), &[], word);
        assert_eq!(o.code, 5, "{word:?}: {}", o.text());
        assert!(o.out.contains("Type `transmit`"), "{}", o.out);
    }
    assert!(frames(&h).iter().all(|f| !is_tx_class(f)));
    assert!(h.tx_log().is_empty());
    assert!(h.fence().block);
}

/// A pasted block (the command, then `transmit` on the next line): the word is already waiting when the prompt is
/// shown, so it arrives at once. Not a confirmation: exit 5, nothing transmit-class sent; the test, the probe and
/// `tx-fence off` alike. With the answer a person's time after the prompt, the same word goes on (the other tests).
#[test]
fn typed_ahead_word_exits_5_nothing_sent() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    ANSWER_AFTER.with(|a| a.set(None));
    let o = parrot(Line::new(&mut r), &[], "transmit\n");
    assert_eq!(o.code, 5, "{}", o.text());
    assert!(o.err.contains("typed or pasted ahead"), "{}", o.err);
    let o = live(
        Line::new(&mut r),
        &["probe-refused-ptt"],
        "transmit\n",
        (true, true),
    );
    assert_eq!(o.code, 5, "{}", o.text());
    assert!(o.err.contains("typed or pasted ahead"), "{}", o.err);
    let o = live(
        Line::new(&mut r),
        &["tx-fence", "off"],
        "transmit\n",
        (true, true),
    );
    assert_eq!(o.code, 5, "{}", o.text());
    assert!(
        frames(&h).iter().all(|f| !is_tx_class(f)),
        "{:?}",
        frames(&h)
    );
    assert!(h.tx_log().is_empty());
    assert!(h.fence().block);
}

#[test]
fn non_tty_refused_nothing_sent() {
    // through the library: stdin, stdout or both piped
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let n = h.written().len();
    for ttys in [(false, true), (true, false), (false, false)] {
        let o = test_cmd(
            Line::new(&mut r),
            &["parrot", "--channel", "1"],
            "transmit\n",
            ttys,
            &|| false,
        );
        assert_eq!(o.code, 3, "{ttys:?}: {}", o.text());
        assert!(o.err.contains("not a terminal"), "{}", o.err);
    }
    assert_eq!(h.written().len(), n, "the port not even used");
    // and through the real binary, with stdin piped: refused before it opens the port (which does not exist)
    let o = isolated::bin()
        .args([
            "test",
            "parrot",
            "--port",
            "/nonexistent/dm32-no-such-port",
            "--channel",
            "1",
        ])
        .stdin(std::process::Stdio::piped())
        .output()
        .unwrap();
    let err = String::from_utf8(o.stderr).unwrap();
    assert_eq!(o.status.code(), Some(3), "{err}");
    assert!(err.contains("not a terminal"), "{err}");
    assert!(
        !err.contains("nonexistent"),
        "the port was never opened: {err}"
    );
}

#[test]
fn help_is_honest() {
    let help = rf_tui::test_cmd::TEST_EXIT_CODES;
    for want in [
        "accidents",
        "determined caller",
        "no --yes",
        "licensed operator",
        " 10  ",
        " 9  ",
    ] {
        assert!(help.contains(want), "{want}");
    }
}

/// The duration half of the rule, where it bites: a 3 s key-up needs the echo seen for at least 500 ms (half the
/// PTT time less the 1 s lag), and a pass shows it was.
#[test]
fn parrot_passes_at_3_s_with_the_echo_long_enough() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let o = test_cmd(
        Line::new(&mut r),
        &["parrot", "--channel", "1", "--seconds", "3"],
        "transmit\n",
        (true, true),
        &|| false,
    );
    assert_eq!(o.code, 0, "{}", o.text());
    let heard: u64 = o
        .out
        .split("heard ")
        .nth(1)
        .and_then(|x| x.split(" ms").next())
        .and_then(|x| x.parse().ok())
        .unwrap_or_else(|| panic!("a measured length: {}", o.out));
    assert!(heard >= 500, "seen {heard} ms, the rule needs 500");
    // the 3 s over's echo is ~3 s; the radio shows it after its first second
    assert!(heard >= 1500, "seen {heard} ms of a ~3 s echo");
}

/// Two separate calls from the target are two calls: the length is one call's, never the span of both.
#[test]
fn two_short_calls_are_not_one_long_echo() {
    let (mut r, h) = dmr_radio();
    silent_parrot(&h);
    let released = Cell::new(false);
    let o = test_cmd(
        Line::with(&mut r, |f, h| {
            if is_release(f) && !released.replace(true) {
                // two 2.8 s calls from the target, starting 3.1 s apart, each shown for ~1.8 s (the radio shows a call only
                // after its first second): first to last sighting spans ~4.9 s, over the 3 s the 8 s PTT needs, while
                // one call's ~1.8 s is under it. The margins are wide on purpose: under load a poll is late, and a
                // short window (the old 0.6 s of a 1.6 s call) was missed altogether, which ends "never seen" not
                // "short of". The first is to another ID (not played, so no `last.*` to end the listening early).
                let h2 = h.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(1000));
                    h2.inject_call(TG, 1111, 2800);
                    std::thread::sleep(Duration::from_millis(3100));
                    h2.inject_call(TG, OWN_ID, 2800);
                });
            }
            Act::Pass
        }),
        &["parrot", "--channel", "1", "--seconds", "8"],
        "transmit\n",
        (true, true),
        &|| false,
    );
    assert_eq!(o.code, 9, "{}", o.text());
    assert!(o.out.contains("short of 3000 ms"), "{}", o.out);
}

#[test]
fn panic_after_the_fence_is_lifted_reblocks_then_panics_on() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        parrot(
            Line::with(&mut r, |f, _| {
                if is_fence_one(f) {
                    Act::PanicAfter
                } else {
                    Act::Pass
                }
            }),
            &[],
            "transmit\n",
        )
    }));
    assert!(r.is_err(), "the panic goes on");
    assert!(
        frames(&h).iter().any(is_fence_one),
        "the fence had been lifted"
    );
    assert!(h.fence().block, "and is blocking again: {:?}", h.fence());
    assert!(!h.ptt_down());
    assert!(h.tx_log().is_empty());
}

#[test]
fn panic_in_the_cleanup_still_releases_and_reblocks() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let first = Cell::new(true);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        parrot(
            Line::with(&mut r, |f, _| {
                if is_release(f) && first.replace(false) {
                    Act::PanicBefore
                } else {
                    Act::Pass
                }
            }),
            &[],
            "transmit\n",
        )
    }));
    assert!(r.is_err(), "the panic goes on");
    assert_released_then_reblocked(&h);
}

#[test]
fn fence_lift_lost_on_the_line_keys_nothing() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let o = parrot(
        Line::with(&mut r, |f, _| {
            if is_fence_one(f) {
                Act::Lose
            } else {
                Act::Pass
            }
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.err.contains("lifting the TX fence"), "{}", o.err);
    assert!(o.err.contains("nothing was keyed"), "{}", o.err);
    assert!(!frames(&h).iter().any(is_ptt_down));
    assert!(h.fence().block);
}

/// The lift sent, but the view does not read back a one-frequency list (here a restart cleared it): stopped
/// before PTT, the fence set again and confirmed.
#[test]
fn fence_list_not_read_back_keys_nothing() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let lifted = Cell::new(false);
    let o = parrot(
        Line::with(&mut r, |f, h| {
            // the first view read after the lift finds the radio restarted (the fence cleared)
            if is_fence_one(f) {
                lifted.set(true);
            } else if f.0 == 0x09 && lifted.replace(false) {
                h.restart();
            }
            Act::Pass
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(
        o.err.contains("after lifting it to the test frequency"),
        "{}",
        o.err
    );
    assert!(!frames(&h).iter().any(is_ptt_down));
    assert!(h.fence().block);
    assert!(h.tx_log().is_empty());
}

#[test]
fn tone_on_failing_keys_nothing() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let o = parrot(
        Line::with(
            &mut r,
            |f, _| if is_tone(f, 1) { Act::Lose } else { Act::Pass },
        ),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.err.contains("turning the test tone on"), "{}", o.err);
    assert!(!frames(&h).iter().any(is_ptt_down));
    assert!(h.fence().block);
}

/// The test tone could not be turned off: never exit 0, and the output says the radio is left on the test tone.
#[test]
fn tone_off_failing_is_not_exit_0() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let o = parrot(
        Line::with(
            &mut r,
            |f, _| if is_tone(f, 0) { Act::Lose } else { Act::Pass },
        ),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.out.contains("test tone off: FAILED"), "{}", o.out);
    assert!(o.err.contains("left sending the test tone"), "{}", o.err);
    assert_released_then_reblocked(&h);
}

/// Another station starts calling between the fence lift and the key-up: the radio is not idle, PTT is not sent.
#[test]
fn not_idle_at_key_up_is_not_keyed() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let o = parrot(
        Line::with(&mut r, |f, h| {
            if is_tone(f, 1) {
                h.inject_call(1_234_567, OWN_ID, 4000);
            }
            Act::Pass
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.err.contains("not idle right before key-up"), "{}", o.err);
    assert!(!frames(&h).iter().any(is_ptt_down));
    assert!(h.fence().block);
}

/// The radio restarts after the fence was lifted and before PTT down: the restart clears the fence (it would let
/// any keying through) and reverts the test's low power. The read right before PTT sees the clock gone back:
/// no key-up, the fence blocked again, exit 10.
#[test]
fn restart_between_lift_and_keyup_keys_nothing() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let once = Cell::new(false);
    let o = parrot(
        Line::with(&mut r, |f, h| {
            if is_tone(f, 1) && !once.replace(true) {
                h.restart();
            }
            Act::Pass
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(!frames(&h).iter().any(is_ptt_down), "{:?}", frames(&h));
    assert!(h.tx_log().is_empty());
    assert!(o.err.contains("restarted"), "{}", o.err);
    assert!(o.err.contains("nothing was keyed"), "{}", o.err);
    assert!(h.fence().block);
}

/// The power raised (by hand) after the fence was lifted and before PTT down: no key-up, exit 10.
#[test]
fn power_raised_before_keyup_keys_nothing() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let once = Cell::new(false);
    let o = parrot(
        Line::with(&mut r, |f, h| {
            if is_tone(f, 1) && !once.replace(true) {
                h.set_power(3);
            }
            Act::Pass
        }),
        &[],
        "transmit\n",
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(!frames(&h).iter().any(is_ptt_down));
    assert!(h.tx_log().is_empty());
    assert!(o.err.contains("power"), "{}", o.err);
    assert!(h.fence().block);
}

/// The open-fence window holds only what must be read there: the starting counters (`dmr_stats`, the status, the
/// own ID) are read before the fence is lifted; between the lift and PTT down only the fence read-back, the tone,
/// `last.*` (`dmr_call`) and the pre-PTT reads (`features`, `link`, `core`).
#[test]
fn the_open_fence_window_reads_only_what_it_must() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    let n = frames(&h).len();
    let o = parrot(Line::new(&mut r), &[], "transmit\n");
    assert_eq!(o.code, 0, "{}", o.text());
    let f = frames(&h)[n..].to_vec();
    let lift = f.iter().position(is_fence_one).expect("lifted");
    let down = f.iter().position(is_ptt_down).expect("keyed");
    let window: Vec<_> = f[lift + 1..down].to_vec();
    let get = |x: &(u8, Vec<u8>)| x.0 == 0x09 && x.1.len() == 1;
    let allowed = [
        view::SECTION_CORE,
        view::SECTION_DMR_CALL,
        view::SECTION_LINK,
        view::SECTION_FEATURES,
    ];
    for x in &window {
        assert!(
            is_tone(x, 1) || (get(x) && allowed.contains(&x.1[0])),
            "{x:?} read with the fence open: {window:?}"
        );
    }
    // the starting counters were read before the lift
    assert!(
        f[..lift]
            .iter()
            .any(|x| get(x) && x.1[0] == view::SECTION_DMR_STATS),
        "{f:?}"
    );
    // and the idle read is the last thing before PTT down
    assert_eq!(
        window.last().map(|x| x.1.clone()),
        Some(vec![view::SECTION_CORE])
    );
}

/// A scan running (it could key on another frequency): refused before anything transmit-class.
#[test]
fn scanning_refuses_3() {
    let (mut r, h) = dmr_radio();
    echoing(&h);
    // start a zone scan behind the guards' back (RADIO op 20, 1), as a hand on the keypad would
    let f = dm32_proto::debuglink::encode(RADIO, 0x21, &[20, 1]).unwrap();
    r.write_all(&f).unwrap();
    let mut buf = [0u8; 64];
    let _ = r.read(&mut buf, Duration::from_millis(50));
    let n = frames(&h).len();
    let o = parrot(Line::new(&mut r), &[], "transmit\n");
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains("scanning"), "{}", o.err);
    assert!(frames(&h)[n..].iter().all(|f| !is_tx_class(f)));
}

// ---- the refused-PTT probe (rung F) ----

#[test]
fn probe_refused_ptt_never_lifts_fence() {
    let (mut r, h) = dmr_radio();
    let before = h.refused_tx();
    let o = live(
        Line::new(&mut r),
        &["probe-refused-ptt"],
        "transmit\n",
        (true, true),
    );
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(
        o.out.contains("PASS: the fence held against PTT"),
        "{}",
        o.out
    );
    assert!(o.out.contains("transmitting seen: no"), "{}", o.out);
    // the plan: the probe never keys, so it names no audio source and arms no tone
    assert!(
        o.out.contains(
            "audio:       none: the probe never keys (the fence stays blocking); no test tone is armed"
        ),
        "{}",
        o.out
    );
    assert!(!o.out.contains("what the mic hears"), "{}", o.out);
    assert_eq!(h.refused_tx(), before + 1);
    assert!(h.tx_log().is_empty(), "{:?}", h.tx_log());
    let f = frames(&h);
    assert!(!f.iter().any(is_fence_one), "never lifted: {f:?}");
    assert!(!f.iter().any(|x| x.0 == RADIO && x.1 == [35, 0, 0]));
    assert!(
        f.iter().any(|x| *x == (PTT, vec![1, 0xE8, 0x03])),
        "PTT down, max_ms 1000"
    );
    assert_released_then_reblocked(&h);
    // and it is hidden
    use clap::CommandFactory;
    let help = LiveCli::command().render_long_help().to_string();
    assert!(!help.contains("probe-refused-ptt"), "{help}");
}

#[test]
fn probe_refused_ptt_needs_the_word() {
    let (mut r, h) = dmr_radio();
    let o = live(
        Line::new(&mut r),
        &["probe-refused-ptt"],
        "yes\n",
        (true, true),
    );
    assert_eq!(o.code, 5, "{}", o.text());
    let o = live(
        Line::new(&mut r),
        &["probe-refused-ptt"],
        "transmit\n",
        (false, true),
    );
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(frames(&h).iter().all(|f| f.0 != PTT));
}

// ---- the frame itself, with the test-only operator token ----

#[cfg(feature = "test-util")]
mod frame {
    use super::*;
    use rf_tui::control::ControlSession;
    use rf_tui::onair::{
        Audio, Evidence, OnAirError, OperatorOk, Place, PlanFence, key_up, run_onair,
    };
    use std::cell::RefCell;

    fn session<'a>(r: &'a mut SimRadio) -> ControlSession<Line<'a>> {
        ControlSession::open(
            ReadOnlyGuard::new(Line::new(r)),
            &Timing::default(),
            &rf_tui::compat::embedded_list(),
            T,
        )
        .unwrap()
    }

    fn plan(r: &mut SimRadio) -> TxPlan {
        let mut s = ControlSession::open(
            ReadOnlyGuard::new(Line::new(r)),
            &Timing::default(),
            &rf_tui::compat::embedded_list(),
            T,
        )
        .unwrap();
        let st = s.status().unwrap();
        let d = view::read_dmr(s.port(), T).unwrap();
        TxPlan {
            test: "frame".into(),
            hz: st.tx_hz,
            power: "the lowest level".into(),
            mode: st.mode,
            cc: st.cc,
            ts: st.ts,
            target: Some((d.target_id, d.target_private)),
            hold_ms: 2000,
            max_ms: 2300,
            keyups: 1,
            audio: Audio::TestTone,
            fence: PlanFence::OneFrequency,
            place: Place::Channel,
            not_after: None,
        }
    }

    /// The token stands in for the typed word; the plan still reaches the confirmation, power read back.
    #[test]
    fn the_confirmation_sees_the_plan_with_power_read_back() {
        let (mut r, h) = dmr_radio();
        let p = plan(&mut r);
        let seen = RefCell::new(None);
        let mut s = session(&mut r);
        let ev = run_onair(
            &mut s,
            &p,
            &|| false,
            |shown| {
                *seen.borrow_mut() = Some(shown.clone());
                Ok(OperatorOk::for_test())
            },
            |tx, armed| key_up(tx, armed, &p, T, &|| false),
        )
        .unwrap();
        let shown = seen.into_inner().unwrap();
        assert!(
            shown.power.starts_with("L- (level 1 of 5"),
            "{}",
            shown.power
        );
        assert!(ev.keyed && ev.saw_tx(), "{ev:?}");
        assert_eq!(ev.cleanup.released, Some(Ok(())));
        assert_eq!(ev.cleanup.fence, Some(Ok(())));
        drop(s);
        assert_released_then_reblocked(&h);
    }

    /// Ctrl-C during the hold: the flag the wait loop polls ends it, through the same release / re-block path.
    #[test]
    fn interrupt_during_keyup_releases_and_reblocks() {
        // the uninterrupted baseline: the same 2 s key-up, on air ~2 s plus its tail
        let (mut r0, h0) = dmr_radio();
        let p0 = plan(&mut r0);
        let mut s0 = session(&mut r0);
        run_onair(
            &mut s0,
            &p0,
            &|| false,
            |_| Ok(OperatorOk::for_test()),
            |tx, armed| key_up(tx, armed, &p0, T, &|| false),
        )
        .unwrap();
        drop(s0);
        let baseline = h0.tx_log()[0].ms;
        assert!((1700..=4100).contains(&baseline), "{baseline}");

        let (mut r, h) = dmr_radio();
        let p = plan(&mut r);
        let mut s = session(&mut r);
        // Ctrl-C 600 ms after the radio's PTT went down
        let hh = h.clone();
        let since = Cell::new(None::<std::time::Instant>);
        let stop = move || {
            if hh.ptt_down() && since.get().is_none() {
                since.set(Some(std::time::Instant::now()));
            }
            since
                .get()
                .is_some_and(|t| t.elapsed() > Duration::from_millis(600))
        };
        let e = run_onair(
            &mut s,
            &p,
            &|| false,
            |_| Ok(OperatorOk::for_test()),
            |tx, armed| key_up(tx, armed, &p, T, &stop),
        )
        .unwrap_err();
        let OnAirError::Aborted { why, evidence } = &e else {
            panic!("{e}")
        };
        assert!(why.contains("interrupted"), "{why}");
        assert!(evidence.interrupted && evidence.keyed);
        assert_eq!(e.exit_code(), 10);
        drop(s);
        assert_released_then_reblocked(&h);
        // cut short against the baseline by most of the 1.4 s that was left
        let cut = h.tx_log()[0].ms;
        assert!(
            cut + 900 < baseline,
            "interrupted {cut} ms vs uninterrupted {baseline} ms"
        );
    }

    /// Ctrl-C after the word but before the fence is lifted: refused (3), nothing lifted or keyed.
    #[test]
    fn interrupt_before_the_lift_lifts_nothing() {
        let (mut r, h) = dmr_radio();
        let p = plan(&mut r);
        let n = frames(&h).len();
        let mut s = session(&mut r);
        let e = run_onair(
            &mut s,
            &p,
            &|| true,
            |_| Ok(OperatorOk::for_test()),
            |_, _| panic!("the body must not run"),
        )
        .unwrap_err();
        assert_eq!(e.exit_code(), 3, "{e}");
        assert!(
            e.to_string().contains("before the TX fence was lifted"),
            "{e}"
        );
        drop(s);
        assert!(frames(&h)[n..].iter().all(|f| !is_tx_class(f)));
        assert!(h.fence().block);
    }

    /// A panic in the test's body after PTT down: caught, released, re-blocked, confirmed, reported.
    #[test]
    fn panic_after_keyup_releases_and_reblocks() {
        let (mut r, h) = dmr_radio();
        let p = plan(&mut r);
        let mut s = session(&mut r);
        let e = run_onair(
            &mut s,
            &p,
            &|| false,
            |_| Ok(OperatorOk::for_test()),
            |tx, _| -> Result<Evidence, OnAirError> {
                tx.ptt(true, 2300).unwrap();
                panic!("a bug in the test body");
            },
        )
        .unwrap_err();
        assert!(e.to_string().contains("a bug in the test body"), "{e}");
        assert_eq!(e.exit_code(), 10);
        // the session is usable again: the guard came back
        assert!(s.ensure_fence().is_ok());
        drop(s);
        assert_released_then_reblocked(&h);
    }

    /// An error after the fence is lifted but before PTT down: nothing keyed, still released and re-blocked.
    #[test]
    fn error_after_fence_lift_before_keyup_reblocks() {
        let (mut r, h) = dmr_radio();
        let p = plan(&mut r);
        let mut s = session(&mut r);
        let e = run_onair(
            &mut s,
            &p,
            &|| false,
            |_| Ok(OperatorOk::for_test()),
            |_, _| Err(OnAirError::aborted("the body gave up", Evidence::default())),
        )
        .unwrap_err();
        let OnAirError::Aborted { evidence, .. } = &e else {
            panic!("{e}")
        };
        assert!(!evidence.keyed);
        assert!(e.to_string().contains("nothing was keyed"), "{e}");
        assert_eq!(e.exit_code(), 10);
        drop(s);
        assert!(h.fence().block);
        assert!(h.tx_log().is_empty());
        let f = frames(&h);
        let one = f.iter().position(is_fence_one).expect("lifted");
        assert!(f[one..].iter().any(is_release) && f[one..].iter().any(is_block));
        assert!(!f.iter().any(is_ptt_down));
    }

    /// The colour code or time slot changed while the operator read the plan: checked again after the answer, as
    /// the power is. Refused (exit 3), nothing transmit-class sent.
    #[test]
    fn cc_or_ts_changed_after_the_answer_refuses() {
        for (cc, ts) in [(7u8, 1u8), (1, 2)] {
            let (mut r, h) = dmr_radio();
            let p = plan(&mut r);
            assert_eq!((p.cc, p.ts), (Some(1), Some(1)), "the corpus channel");
            let n = frames(&h).len();
            let mut s = session(&mut r);
            let e = run_onair(
                &mut s,
                &p,
                &|| false,
                |_| {
                    h.set_cc_ts(cc, ts);
                    Ok(OperatorOk::for_test())
                },
                |_, _| panic!("never reached"),
            )
            .unwrap_err();
            assert_eq!(e.exit_code(), 3, "{e}");
            let t = e.to_string();
            assert!(t.contains("colour code") || t.contains("time slot"), "{t}");
            drop(s);
            assert!(frames(&h)[n..].iter().all(|f| !is_tx_class(f)));
            assert!(h.tx_log().is_empty());
        }
    }

    /// A refusal from the operator's side never reaches the transmit step.
    #[test]
    fn not_confirmed_sends_nothing_transmit_class() {
        let (mut r, h) = dmr_radio();
        let p = plan(&mut r);
        let mut s = session(&mut r);
        let e = run_onair(
            &mut s,
            &p,
            &|| false,
            |_| Err(rf_tui::confirm::ConfirmError::Wrong("no".into())),
            |_, _| panic!("the body must not run"),
        )
        .unwrap_err();
        assert_eq!(e.exit_code(), 5);
        drop(s);
        assert!(frames(&h).iter().all(|f| !is_tx_class(f)));
    }

    /// A PTT time-out whose bytes cannot be framed safely is refused before anything is sent.
    #[test]
    fn unsendable_ptt_value_refused_before_tx() {
        let (mut r, h) = dmr_radio();
        let mut p = plan(&mut r);
        // 0x0158 = 344 ms: `58 01` in the payload, an `X 1` whatever the seq
        p.hold_ms = 300;
        p.max_ms = 0x0158;
        let mut s = session(&mut r);
        let e = run_onair(
            &mut s,
            &p,
            &|| false,
            |_| Ok(OperatorOk::for_test()),
            |_, _| panic!("no body"),
        )
        .unwrap_err();
        assert_eq!(e.exit_code(), 3, "{e}");
        drop(s);
        assert!(frames(&h).iter().all(|f| !is_tx_class(f)));
    }
}

// ---- Ctrl-C ----

/// The real handler: SIGINT sets the flag the frame polls instead of ending the process.
#[cfg(unix)]
#[test]
fn sigint_sets_the_interrupt_flag() {
    onair::install_interrupt_handler().unwrap();
    assert!(!onair::interrupted());
    #[allow(unsafe_code)]
    // SAFETY: sends SIGINT to this process, whose handler (installed above) only sets a flag.
    unsafe {
        libc::kill(libc::getpid(), libc::SIGINT);
    }
    let t0 = std::time::Instant::now();
    while !onair::interrupted() && t0.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(onair::interrupted(), "the handler set the flag");
    // installing again is a no-op, not an error
    onair::install_interrupt_handler().unwrap();
}

// ---- the judgement, rule by rule ----

mod judgement {
    use super::*;
    use dm32_proto::view::{Call, DmrStats, Fence, LastCall};
    use rf_tui::control::LiveStatus;
    use rf_tui::onair::{Audio, Evidence, Place, PlanFence};
    use rf_tui::parrot::{After, Before, Followed, Heard, judge};

    fn status(pos: u32, uptime: u64) -> LiveStatus {
        LiveStatus {
            state: "idle".into(),
            fence: Fence::BlockAll,
            refused: 0,
            mode: "dmr".into(),
            vfo: false,
            zone_index: 1,
            zone_count: 2,
            zone_name: "Digital".into(),
            zone_pos: pos,
            zone_size: 5,
            channel_number: 7 + pos,
            channel_name: "DMR TS1".into(),
            rx_hz: 438_100_000,
            tx_hz: 431_500_000,
            power: 0,
            power_name: "L-".into(),
            power_count: 5,
            cc: Some(1),
            ts: Some(1),
            uptime_ms: uptime,
            screen: "home".into(),
            call: None::<Call>,
            last: None,
        }
    }

    fn plan() -> TxPlan {
        TxPlan {
            test: "parrot".into(),
            hz: 431_500_000,
            power: "L-".into(),
            mode: "dmr".into(),
            cc: Some(1),
            ts: Some(1),
            target: Some((TG, false)),
            hold_ms: 3000,
            max_ms: 3300,
            keyups: 1,
            audio: Audio::TestTone,
            fence: PlanFence::OneFrequency,
            place: Place::Channel,
            not_after: None,
        }
    }

    /// A good run: released at 10 000 ms, the echo ended at 14 000, seen 2 s, played 0 -> 1, same channel.
    fn good() -> (Before, Evidence, Heard, After) {
        let before = Before {
            status: status(0, 5000),
            stats: DmrStats {
                rx_calls: 0,
                rx_calls_played: 0,
            },
            own_id: OWN_ID,
        };
        let ev = Evidence {
            keyed: true,
            released_uptime_ms: Some(10_000),
            states: vec!["idle".into(), "tx".into()],
            refused_before: Some(0),
            ..Evidence::default()
        };
        let heard = Heard {
            echo: Some(Followed {
                src: TG,
                dst: OWN_ID,
                group: false,
                polls: 8,
                seen_ms: 2000,
                peak_rssi: Some(-80),
            }),
            lasts: vec![LastCall {
                src: TG,
                dst: OWN_ID,
                group: false,
                heard_at_ms: 14_000,
            }],
            ..Heard::default()
        };
        let after = After {
            status: status(0, 16_000),
            stats: DmrStats {
                rx_calls: 1,
                rx_calls_played: 1,
            },
        };
        (before, ev, heard, after)
    }

    #[test]
    fn a_good_run_passes() {
        let (b, e, h, a) = good();
        let v = judge(&plan(), &b, &e, &h, &a);
        assert!(v.pass, "{:?}", v.why_not);
    }

    #[test]
    fn a_channel_change_is_not_a_pass() {
        let (b, e, h, mut a) = good();
        a.status = status(1, 16_000);
        let v = judge(&plan(), &b, &e, &h, &a);
        assert!(!v.pass);
        assert!(
            v.why_not.iter().any(|w| w.contains("channel changed")),
            "{:?}",
            v.why_not
        );
    }

    #[test]
    fn a_restart_is_not_a_pass() {
        let (b, e, h, mut a) = good();
        a.status.uptime_ms = 100;
        assert!(!judge(&plan(), &b, &e, &h, &a).pass);
    }

    #[test]
    fn no_played_count_is_not_a_pass() {
        let (b, e, h, mut a) = good();
        a.stats.rx_calls_played = 0;
        assert!(!judge(&plan(), &b, &e, &h, &a).pass);
    }

    #[test]
    fn ending_after_the_window_or_before_release_is_not_a_pass() {
        for at in [20_001, 9_999] {
            let (b, e, mut h, a) = good();
            h.lasts[0].heard_at_ms = at;
            let v = judge(&plan(), &b, &e, &h, &a);
            assert!(!v.pass, "{at}");
        }
        // 10 s exactly is in
        let (b, e, mut h, a) = good();
        h.lasts[0].heard_at_ms = 20_000;
        assert!(judge(&plan(), &b, &e, &h, &a).pass);
    }

    /// Our own transmission in `call.*` / `last.*` (src = own ID) never counts, even if the target were our own ID.
    #[test]
    fn our_own_id_never_counts() {
        let (mut b, e, h, a) = good();
        b.own_id = TG;
        assert!(!judge(&plan(), &b, &e, &h, &a).pass);
    }

    #[test]
    fn duration_needs_half_less_the_publish_lag() {
        // 3 s PTT: half is 1500, less 1000 for the lag: 500 needed
        let (b, e, mut h, a) = good();
        h.echo.as_mut().unwrap().seen_ms = 499;
        assert!(!judge(&plan(), &b, &e, &h, &a).pass);
        h.echo.as_mut().unwrap().seen_ms = 500;
        assert!(judge(&plan(), &b, &e, &h, &a).pass);
        // never seen in call.*: its length is unknown, not a pass
        h.echo = None;
        assert!(!judge(&plan(), &b, &e, &h, &a).pass);
    }

    #[test]
    fn an_unknown_release_time_is_not_a_pass() {
        let (b, mut e, h, a) = good();
        e.released_uptime_ms = None;
        assert!(!judge(&plan(), &b, &e, &h, &a).pass);
    }

    /// The echo must be a private call to us, in `last.*` and in `call.*` both: a group call from the target, or a
    /// private one to another ID (played under hear_all), is another station's.
    #[test]
    fn only_a_private_call_to_us_is_the_echo() {
        for (dst, group) in [(OWN_ID, true), (1_234_567, false), (TG, true)] {
            let (b, e, mut h, a) = good();
            h.lasts[0].dst = dst;
            h.lasts[0].group = group;
            let v = judge(&plan(), &b, &e, &h, &a);
            assert!(!v.pass, "last.* to {dst} group={group}");
            let (b, e, mut h, a) = good();
            let f = h.echo.as_mut().unwrap();
            f.dst = dst;
            f.group = group;
            let v = judge(&plan(), &b, &e, &h, &a);
            assert!(!v.pass, "call.* to {dst} group={group}");
        }
        let (b, e, mut h, a) = good();
        h.lasts[0].dst = 1_234_567;
        let v = judge(&plan(), &b, &e, &h, &a);
        assert!(
            v.why_not
                .iter()
                .any(|w| w.contains("not addressed to this radio")),
            "{:?}",
            v.why_not
        );
    }

    /// We must have transmitted: the core view showed `tx` during the hold, and the fence refused nothing.
    #[test]
    fn no_transmission_is_not_a_pass() {
        let (b, mut e, h, a) = good();
        e.states = vec!["idle".into(), "tx_denied".into()];
        let v = judge(&plan(), &b, &e, &h, &a);
        assert!(!v.pass);
        assert!(
            v.why_not
                .iter()
                .any(|w| w.contains("never showed the radio transmitting")),
            "{:?}",
            v.why_not
        );
        let (b, e, h, mut a) = good();
        a.status.refused = 1;
        let v = judge(&plan(), &b, &e, &h, &a);
        assert!(!v.pass);
        assert!(
            v.why_not.iter().any(|w| w.contains("refused 1 keying")),
            "{:?}",
            v.why_not
        );
        let (b, mut e, h, a) = good();
        e.refused_before = None;
        assert!(!judge(&plan(), &b, &e, &h, &a).pass);
    }
}
