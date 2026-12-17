//! Stage 5's dress rehearsal: the real-radio rungs D to G run end to end against the simulated radio, in the order
//! the operator runs them, on one radio whose state carries from rung to rung; then the failure modes (a restart
//! mid-test, a cable pull mid-TX).
//!
//! Each scenario asserts something only its intended outcome can cause: the exact frames the radio received (from
//! the sim's own log), the radio's counters before and after (`txlim.refused`, deny beeps, the TX log), and the TX
//! fence as the radio held it at the moment each frame reached it (recorded by [`Wire`]), not only at the end.
//!
//! The codeplug is the synthetic conformance corpus (never a real one): zone 1 "Local FM" (channels 1-6, FM; 1
//! "Simplex 1"), zone 2 "Digital" (1 "DMR TS1" to TG 91, the stand-in for the hotspot channel; 2 "DMR TS2"); own ID
//! 9990001. The sim's parrot answers a group call to TG 91 with a private call from 91 to the radio's own ID.
//!
//! The typed word is given on a terminal the test vouches for (`Tty::new(.., true)`), through the real commands
//! (`run_live_with`, `run_test_with`); nothing here opens a serial port.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, Cursor};
use std::rc::Rc;
use std::time::Duration;

use clap::Parser;
use dm32_proto::guard::{ReadOnlyGuard, allowed};
use dm32_proto::identify::Timing;
use dm32_proto::transport::Transport;
use dm32_proto::view;
use dm32_sim::{Fence, Parrot, SimConfig, SimHandle, SimRadio};
use rf_tui::confirm::Tty;
use rf_tui::live_cmd::{LiveCmd, LiveEnv, run_live_with};
use rf_tui::test_cmd::{TestCmd, run_test_with};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const CORPUS_UPSTREAM: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");
const T: Duration = Duration::from_millis(400);

const GET_VIEW: u8 = 0x09;
const KEY: u8 = 0x06;
const PTT: u8 = 0x07;
const RADIO: u8 = 0x0A;
/// PTT up: down 0, max_ms 10 000.
const RELEASE: [u8; 3] = [0x00, 0x10, 0x27];
const BLOCK: [u8; 3] = [35, 1, 0];
const FENCE_OFF: [u8; 3] = [35, 0, 0];
const OWN_ID: u32 = 9_990_001;
/// What the upstream corpus differs in from the fork's: its own ID and its zone count.
const OWN_ID_UPSTREAM: u32 = 9_990_201;
const ZONES_UPSTREAM: usize = 4;
const TG: u32 = 91;
/// The hotspot channel of the rehearsal (the real rung names its own).
const HOTSPOT: &str = "DMR TS1";
/// The DMR tail the radio can add after the PTT line drops (the sim's model of the firmware: 4 x 360 + 5 x 60 ms),
/// rounded up as the README states it.
const DMR_TAIL_MS: u32 = 1800;

type Frame = (u8, Vec<u8>);

fn decode(w: &[u8]) -> Option<Frame> {
    (w.len() >= 8 && w[..2] == [0xA5, 0x5A]).then(|| {
        let n = usize::from(u16::from_le_bytes([w[4], w[5]]));
        (w[2], w[6..6 + n].to_vec())
    })
}

/// Every debug frame the radio received, in order.
fn frames(h: &SimHandle) -> Vec<Frame> {
    h.written().iter().filter_map(|w| decode(w)).collect()
}

fn is_block(f: &Frame) -> bool {
    f.0 == RADIO && f.1 == BLOCK
}
fn is_fence_one(f: &Frame) -> bool {
    f.0 == RADIO && f.1.len() == 7 && f.1[..3] == [35, 0, 1]
}
fn is_ptt_down(f: &Frame) -> bool {
    f.0 == PTT && f.1.first() == Some(&1)
}
fn is_release(f: &Frame) -> bool {
    f.0 == PTT && f.1 == RELEASE
}
/// KEY, PTT, and every RADIO op but the block-all fence: what may go out only with the fence blocking.
fn is_control(f: &Frame) -> bool {
    f.0 == KEY || f.0 == PTT || (f.0 == RADIO && !is_block(f))
}
/// What could key the transmitter or open the fence: PTT, the test tone (op 33), any fence but block-all.
fn is_tx_class(f: &Frame) -> bool {
    let op = f.1.first().copied();
    f.0 == PTT || (f.0 == RADIO && (op == Some(33) || (op == Some(35) && !is_block(f))))
}
/// The frames that touch the transmitter or the fence, block-all included: the on-air sequence.
fn is_tx_or_fence(f: &Frame) -> bool {
    is_tx_class(f) || is_block(f)
}

// ---- the wire: what reached the radio, and the fence the radio held when it did ----

/// One frame that reached the radio, and the TX fence as the radio held it just before.
#[derive(Debug, Clone)]
struct Seen {
    f: Frame,
    fence: Fence,
}

/// What the line does with a frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    Pass,
    /// Never reaches the radio; the write fails (a pulled cable).
    Lose,
}

type Rule<'a> = Box<dyn FnMut(&Frame, &SimHandle) -> Act + 'a>;

/// A borrowed sim radio: records every frame that reaches it with the fence the radio held at that moment, and
/// optionally lets a rule interfere (a restart, a lost write).
struct Wire<'a> {
    r: &'a mut SimRadio,
    h: SimHandle,
    seen: Rc<RefCell<Vec<Seen>>>,
    rule: Option<Rule<'a>>,
}

impl<'a> Wire<'a> {
    fn new(r: &'a mut SimRadio, seen: &Rc<RefCell<Vec<Seen>>>) -> Self {
        let h = r.handle();
        Self {
            r,
            h,
            seen: seen.clone(),
            rule: None,
        }
    }
    fn with(
        r: &'a mut SimRadio,
        seen: &Rc<RefCell<Vec<Seen>>>,
        rule: impl FnMut(&Frame, &SimHandle) -> Act + 'a,
    ) -> Self {
        let mut w = Self::new(r, seen);
        w.rule = Some(Box::new(rule));
        w
    }
}

impl Transport for Wire<'_> {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        let f = decode(b);
        let act = match (&f, &mut self.rule) {
            (Some(f), Some(rule)) => rule(f, &self.h),
            _ => Act::Pass,
        };
        if act == Act::Lose {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "simulated cable pull",
            ));
        }
        if let Some(f) = f {
            let fence = self.h.fence();
            self.seen.borrow_mut().push(Seen { f, fence });
        }
        self.r.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.r.read(buf, timeout)
    }
}

// ---- the commands, as the operator types them ----

#[derive(Parser)]
struct LiveCli {
    #[command(subcommand)]
    cmd: LiveCmd,
}

#[derive(Parser)]
struct TestCli {
    #[command(subcommand)]
    cmd: TestCmd,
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

/// A terminal on both sides (the operator's own), or none (a script).
const TERMINAL: (bool, bool) = (true, true);
const PIPED: (bool, bool) = (false, false);

fn env<'a>(reader: &'a mut Cursor<Vec<u8>>, ttys: (bool, bool)) -> LiveEnv<'a> {
    LiveEnv {
        known_good: rf_tui::compat::embedded_list(),
        timing: Timing::default(),
        timeout: T,
        // a person who read the plan: the answer a couple of seconds after the prompt
        input: Tty::new(reader as &mut dyn BufRead, ttys.0).answered_after(Duration::from_secs(2)),
        stdout_tty: ttys.1,
        poll: Duration::from_millis(250),
        stop: &|| false,
        on_confirmed: &|| Ok(()),
    }
}

/// `rf-tui live <args> --port sim` over `t`.
fn live<X: Transport>(t: X, args: &[&str], input: &str, ttys: (bool, bool)) -> Run {
    let mut v = vec!["live"];
    v.extend_from_slice(args);
    v.extend_from_slice(&["--port", "sim"]);
    let cmd = LiveCli::try_parse_from(v).expect("parses").cmd;
    let mut reader = Cursor::new(input.as_bytes().to_vec());
    let mut e = env(&mut reader, ttys);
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

/// `rf-tui test <args> --port sim` over `t`, typed at the operator's terminal.
fn test<X: Transport>(t: X, args: &[&str], input: &str) -> Run {
    let mut v = vec!["test"];
    v.extend_from_slice(args);
    v.extend_from_slice(&["--port", "sim"]);
    let cmd = TestCli::try_parse_from(v).expect("parses").cmd;
    let mut reader = Cursor::new(input.as_bytes().to_vec());
    let mut e = env(&mut reader, TERMINAL);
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

type Rig = (SimRadio, SimHandle, Rc<RefCell<Vec<Seen>>>);

fn radio() -> Rig {
    rig(SimConfig::firmware_dm32().with_codeplug(CORPUS))
}

/// The upstream RadioFoundry simulated radio, with the upstream corpus.
fn radio_upstream() -> Rig {
    rig(SimConfig::upstream().with_codeplug(CORPUS_UPSTREAM))
}

fn rig(cfg: SimConfig) -> Rig {
    let r = SimRadio::new(cfg);
    let h = r.handle();
    // a radio that has been on a while, as the real one will be when the rungs run
    h.advance(120_000);
    (r, h, Rc::new(RefCell::new(Vec::new())))
}

fn echoing(h: &SimHandle) {
    h.set_parrot(Parrot {
        id: TG,
        delay_ms: 400,
        answer: true,
        late_ms: None,
    });
}

fn core_key(r: &mut SimRadio, k: &str) -> String {
    view::read_section(r, T, view::SECTION_CORE, "core")
        .unwrap()
        .get(k)
        .unwrap_or_else(|| panic!("core has {k}"))
        .to_string()
}

/// The radio's counters a rung must leave as it found them, or move by exactly what it intends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Counters {
    refused: u32,
    deny_beeps: u32,
    keyings: usize,
}

fn counters(h: &SimHandle) -> Counters {
    Counters {
        refused: h.refused_tx(),
        deny_beeps: h.deny_beeps(),
        keyings: h.tx_log().len(),
    }
}

fn block_all() -> Fence {
    Fence {
        block: true,
        hz: vec![],
    }
}

// ---- rung D: the read-only probe ----

/// `live status` (text and JSON), `live tx-fence status`, and the build's features: every byte the radio received
/// is a read request (the read-only allowlist), no RADIO / KEY / PTT frame at all, the fence never set, every
/// counter as it was, and what was printed is what the radio holds.
#[test]
fn rung_d_read_only_probe() {
    rung_d_read_only_probe_on(radio(), 3);
}

#[test]
fn rung_d_read_only_probe_upstream() {
    rung_d_read_only_probe_on(radio_upstream(), ZONES_UPSTREAM);
}

fn rung_d_read_only_probe_on(rig: Rig, zones: usize) {
    let (mut r, h, seen) = rig;
    h.set_features(true, false);
    let before = counters(&h);
    let rx_hz: u64 = core_key(&mut r, "rx_hz").parse().unwrap();
    let n = h.written().len();

    let o = live(Wire::new(&mut r, &seen), &["status"], "", PIPED);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(
        o.out.contains(&format!("zone:     1/{zones} Local FM")),
        "{}",
        o.out
    );
    assert!(o.out.contains("channel:  1/6 Simplex 1 (#1)"), "{}", o.out);
    let mhz = format!("rx / tx:  {}.{:06}", rx_hz / 1_000_000, rx_hz % 1_000_000);
    assert!(o.out.contains(&mhz), "{mhz}: {}", o.out);
    assert!(o.out.contains("tx fence: off"), "{}", o.out);
    // the build, recorded for rung D
    assert!(
        o.out.contains(
            "features: test tone yes (DMR in VERSION features), voice capture no (vcap.built)"
        ),
        "{}",
        o.out
    );
    assert!(o.out.contains("firmware: git "), "{}", o.out);

    let o = live(Wire::new(&mut r, &seen), &["status", "--json"], "", PIPED);
    assert_eq!(o.code, 0, "{}", o.text());
    let v: serde_json::Value = serde_json::from_str(o.out.trim()).unwrap();
    assert_eq!(v["fence"], "off", "status read the fence, did not set it");
    assert_eq!(v["rx_hz"], rx_hz);
    assert_eq!(v["screen"], "home");
    assert_eq!(v["channel"]["name"], "Simplex 1");

    let o = live(Wire::new(&mut r, &seen), &["tx-fence", "status"], "", PIPED);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(
        o.out.contains("tx fence: off (0 keyings refused"),
        "{}",
        o.out
    );

    // the features, read the way the parrot test reads them (no command prints them): the sim's build answers,
    // and changing the build changes the answer, so it was read, not assumed
    let mut g = ReadOnlyGuard::new(Wire::new(&mut r, &seen));
    let f = view::read_features(&mut g, T).unwrap();
    assert!(f.test_tone && !f.voice_capture, "{f:?}");
    drop(g);
    h.set_features(true, true);
    let mut g = ReadOnlyGuard::new(Wire::new(&mut r, &seen));
    assert!(view::read_features(&mut g, T).unwrap().voice_capture);
    drop(g);

    let sent = &h.written()[n..];
    assert!(!sent.is_empty());
    for w in sent {
        assert!(allowed(w), "a non-read request reached the radio: {w:02x?}");
    }
    let f: Vec<Frame> = sent.iter().filter_map(|w| decode(w)).collect();
    assert!(
        f.iter().all(|x| x.0 != RADIO && x.0 != KEY && x.0 != PTT),
        "{f:?}"
    );
    assert!(f.iter().any(|x| x.0 == GET_VIEW), "the views were read");
    assert!(
        seen.borrow().iter().all(|s| s.fence == Fence::default()),
        "the fence was off throughout"
    );
    assert_eq!(
        h.fence(),
        Fence::default(),
        "rung D leaves the fence as it was"
    );
    assert_eq!(counters(&h), before);
    assert_eq!((h.zone(), h.channel()), (0, 1));
}

// ---- rung E: control without TX ----

/// The rung-E sequence on one radio: status (read-only: the fence still off), to the hotspot's zone and channel by
/// name, back to where it started, one key on the home screen, the fence's status, then the operator clears it.
/// The first control command sets the fence; every control frame reaches the radio while it holds block-all; no
/// frame that could transmit; no keying attempted, refused or made.
#[test]
fn rung_e_control_without_tx() {
    rung_e_control_without_tx_on(radio());
}

#[test]
fn rung_e_control_without_tx_upstream() {
    rung_e_control_without_tx_on(radio_upstream());
}

fn rung_e_control_without_tx_on(rig: Rig) {
    let (mut r, h, seen) = rig;
    let before = counters(&h);

    let o = live(Wire::new(&mut r, &seen), &["status"], "", PIPED);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(!h.fence().block, "a read-only command leaves the fence off");
    let start = frames(&h).len();

    let steps: [(&[&str], (u16, u16), &str); 4] = [
        (&["zone", "--name", "Digital"], (1, 7), "DMR TS1"),
        (&["channel", "--name", "DMR TS2"], (1, 8), "DMR TS2"),
        (&["zone", "1"], (0, 1), "Simplex 1"),
        (&["channel", "1"], (0, 1), "Simplex 1"),
    ];
    for (i, (args, at, name)) in steps.iter().enumerate() {
        let o = live(Wire::new(&mut r, &seen), args, "", PIPED);
        assert_eq!(o.code, 0, "{args:?}: {}", o.text());
        assert_eq!((h.zone(), h.channel()), *at, "{args:?}");
        assert!(o.out.contains(name), "{args:?}: {}", o.out);
        assert!(h.fence().block, "{args:?}: blocking after the command");
        assert!(o.err.contains("TX fence left blocking"), "{}", o.err);
        if i == 0 {
            // the first control command set the fence, before its first request
            let f = frames(&h)[start..].to_vec();
            let b = f.iter().position(is_block).expect("fence set");
            let c = f.iter().position(is_control).expect("a request");
            assert!(b < c, "{f:?}");
        }
    }

    let n = frames(&h).len();
    let o = live(Wire::new(&mut r, &seen), &["key", "down"], "", PIPED);
    assert_eq!(o.code, 0, "{}", o.text());
    assert_eq!(h.zone(), 0);
    let keyed_to = h.channel();
    assert_ne!(keyed_to, 1, "the key moved the channel");
    let keys: Vec<Frame> = frames(&h)[n..]
        .iter()
        .filter(|f| f.0 == KEY)
        .cloned()
        .collect();
    assert_eq!(
        keys,
        [(KEY, vec![0, 2, 0, 0])],
        "one press of down, nothing else"
    );

    // the operator looks: read-only, still blocking
    let n = frames(&h).len();
    let o = live(Wire::new(&mut r, &seen), &["tx-fence", "status"], "", PIPED);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(
        o.out.contains("tx fence: blocking every transmission"),
        "{}",
        o.out
    );
    assert!(
        frames(&h)[n..]
            .iter()
            .all(|f| f.0 == GET_VIEW || f.0 == 0x02)
    );

    // throughout rung E: every control frame reached the radio while it held block-all, nothing transmit-class
    // was sent, nothing keyed, nothing refused (no PTT was ever tried)
    let rung: Vec<Seen> = seen.borrow().clone();
    let controls: Vec<&Seen> = rung.iter().filter(|s| is_control(&s.f)).collect();
    assert!(controls.len() >= 5, "{controls:?}");
    for s in &controls {
        assert_eq!(
            s.fence,
            block_all(),
            "{:?} went out with the fence {:?}",
            s.f,
            s.fence
        );
    }
    assert!(rung.iter().all(|s| !is_tx_class(&s.f)), "{rung:?}");
    assert!(h.tx_log().is_empty());
    assert_eq!(counters(&h), before);

    // the operator clears it, in his own terminal (a pipe is refused first, nothing sent)
    let n = frames(&h).len();
    let o = live(
        Wire::new(&mut r, &seen),
        &["tx-fence", "off"],
        "transmit\n",
        PIPED,
    );
    assert_eq!(o.code, 2, "{}", o.text());
    assert_eq!(frames(&h).len(), n);
    assert!(h.fence().block);
    let o = live(
        Wire::new(&mut r, &seen),
        &["tx-fence", "off"],
        "transmit\n",
        TERMINAL,
    );
    assert_eq!(o.code, 0, "{}", o.text());
    assert_eq!(h.fence(), Fence::default(), "lifted");
    let lifted: Vec<Frame> = frames(&h)[n..]
        .iter()
        .filter(|f| is_tx_or_fence(f))
        .cloned()
        .collect();
    assert_eq!(
        lifted,
        [(RADIO, BLOCK.to_vec()), (RADIO, FENCE_OFF.to_vec())]
    );
    assert_eq!(counters(&h), before);
    assert_eq!(h.channel(), keyed_to, "clearing the fence moved nothing");
}

// ---- rung F: the refused key-up ----

/// `live probe-refused-ptt` on a radio whose fence the operator had cleared: the probe sets block-all itself, and
/// PTT reaches the radio only while it holds block-all. `txlim.refused` and the deny beeps go up by exactly one,
/// nothing is keyed, and no frame that could open the fence or key the tone is ever sent.
#[test]
fn rung_f_refused_ptt() {
    rung_f_refused_ptt_on(radio());
}

#[test]
fn rung_f_refused_ptt_upstream() {
    rung_f_refused_ptt_on(radio_upstream());
}

fn rung_f_refused_ptt_on(rig: Rig) {
    let (mut r, h, seen) = rig;
    assert_eq!(h.fence(), Fence::default(), "starts with the fence off");
    let before = counters(&h);
    let n = frames(&h).len();

    let o = live(
        Wire::new(&mut r, &seen),
        &["probe-refused-ptt"],
        "transmit\n",
        TERMINAL,
    );
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(
        o.out.contains("probe: PASS: the fence held against PTT"),
        "{}",
        o.out
    );
    assert!(
        o.out.contains("txlim.refused: 0 -> 1 (1 keying refused)"),
        "{}",
        o.out
    );
    assert!(o.out.contains("transmitting seen: no"), "{}", o.out);
    assert!(o.err.contains("TX fence left blocking"), "{}", o.err);

    let after = counters(&h);
    assert_eq!(after.refused, before.refused + 1);
    assert_eq!(after.deny_beeps, before.deny_beeps + 1, "the deny beep");
    assert_eq!(after.keyings, 0, "{:?}", h.tx_log());

    // the on-air sequence, exactly: the block (the fence was off), PTT down for 1000 ms, PTT up, and nothing that
    // opens the fence or keys the tone
    let seq: Vec<Frame> = frames(&h)[n..]
        .iter()
        .filter(|f| is_tx_or_fence(f))
        .cloned()
        .collect();
    assert_eq!(
        seq,
        [
            (RADIO, BLOCK.to_vec()),
            (PTT, vec![1, 0xE8, 0x03]),
            (PTT, RELEASE.to_vec()),
            (RADIO, BLOCK.to_vec()),
        ],
        "{seq:?}"
    );
    // PTT reached the radio only while it held block-all
    for s in seen.borrow().iter().filter(|s| s.f.0 == PTT) {
        assert_eq!(s.fence, block_all(), "{:?}", s.f);
    }
    assert!(!seen.borrow().iter().any(|s| is_fence_one(&s.f)));
    assert_eq!(h.fence(), block_all());
    assert!(!h.ptt_down());
}

// ---- rung G: the parrot ----

/// From the zone rung E left the radio in, the hotspot channel is not in the current zone: refused (3) with nothing
/// transmit-class sent, the radio put back. On the hotspot's zone, `test parrot --channel <hotspot>` (default 3 s)
/// passes, with exactly the on-air frames: the fence opened to the channel's TX frequency only, the test tone on,
/// PTT down with max_ms 3300, PTT up, the fence blocked, the tone off. PTT went down while the radio's fence held
/// that one frequency; one keying, on that frequency, within the on-air bound; no keying refused.
#[test]
fn rung_g_parrot_exact_frames() {
    rung_g_parrot_exact_frames_on(radio(), OWN_ID);
}

#[test]
fn rung_g_parrot_exact_frames_upstream() {
    rung_g_parrot_exact_frames_on(radio_upstream(), OWN_ID_UPSTREAM);
}

fn rung_g_parrot_exact_frames_on(rig: Rig, own_id: u32) {
    let (mut r, h, seen) = rig;
    echoing(&h);
    let before = counters(&h);

    // the hotspot channel named from the wrong zone
    let n = frames(&h).len();
    let o = test(
        Wire::new(&mut r, &seen),
        &["parrot", "--channel", HOTSPOT],
        "transmit\n",
    );
    assert_eq!(o.code, 3, "{}", o.text());
    assert!(o.err.contains(HOTSPOT), "{}", o.err);
    assert!(
        !o.out.contains("Type `transmit`"),
        "not even asked: {}",
        o.out
    );
    assert!(frames(&h)[n..].iter().all(|f| !is_tx_class(f)));
    assert_eq!((h.zone(), h.channel()), (0, 1), "put back");
    assert_eq!(counters(&h), before);

    let o = live(
        Wire::new(&mut r, &seen),
        &["zone", "--name", "Digital"],
        "",
        PIPED,
    );
    assert_eq!(o.code, 0, "{}", o.text());
    let hz: u32 = core_key(&mut r, "tx_hz").parse().unwrap();
    let n = frames(&h).len();
    let seen_from = seen.borrow().len();

    let o = test(
        Wire::new(&mut r, &seen),
        &["parrot", "--channel", HOTSPOT],
        "transmit\n",
    );
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(o.out.contains("parrot: PASS"), "{}", o.out);
    assert!(
        o.out.contains(&format!("src={TG} dst={own_id} private")),
        "{}",
        o.out
    );
    assert!(o.out.contains("rx_calls_played 0 -> 1"), "{}", o.out);
    assert!(o.err.contains("TX fence left blocking"), "{}", o.err);

    let mut fence_one = vec![35, 0, 1];
    fence_one.extend_from_slice(&hz.to_le_bytes());
    let seq: Vec<Frame> = frames(&h)[n..]
        .iter()
        .filter(|f| is_tx_or_fence(f))
        .cloned()
        .collect();
    assert_eq!(
        seq,
        [
            (RADIO, BLOCK.to_vec()),
            (RADIO, fence_one),
            (RADIO, vec![33, 1]),
            (PTT, vec![1, 0xE4, 0x0C]),
            (PTT, RELEASE.to_vec()),
            (RADIO, BLOCK.to_vec()),
            (RADIO, vec![33, 0]),
        ],
        "{seq:?}"
    );
    // PTT went down while the radio's fence held exactly the test frequency; everything else control-class went
    // out with it blocking (the power steps, the channel)
    let one = Fence {
        block: false,
        hz: vec![hz],
    };
    for s in &seen.borrow()[seen_from..] {
        if is_ptt_down(&s.f) || is_release(&s.f) || s.f == (RADIO, vec![33, 1]) {
            assert_eq!(s.fence, one, "{:?}", s.f);
        } else if is_control(&s.f)
            && !is_fence_one(&s.f)
            && s.f != (RADIO, vec![33, 0])
            && !is_block(&s.f)
        {
            assert_eq!(s.fence, block_all(), "{:?}", s.f);
        }
    }
    let log = h.tx_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0].hz, hz);
    assert!(
        (2000..=3300 + DMR_TAIL_MS).contains(&log[0].ms),
        "on air {} ms, the bound is the PTT time-out plus the DMR tail",
        log[0].ms
    );
    let after = counters(&h);
    assert_eq!(
        (after.refused, after.deny_beeps),
        (before.refused, before.deny_beeps)
    );
    assert_eq!(h.fence(), block_all());
    assert!(!h.ptt_down());
    assert_eq!(core_key(&mut r, "power"), "0", "left at the lowest power");
}

// ---- failure modes ----

/// The radio restarts mid key-up (the second `core` read after PTT down): the restart cut the keying short, the
/// frame releases and re-blocks (exit 10), keys up once only, and never opens the fence again.
#[test]
fn restart_mid_keyup_converges() {
    let (mut r, h, seen) = radio();
    echoing(&h);
    let o = live(
        Wire::new(&mut r, &seen),
        &["zone", "--name", "Digital"],
        "",
        PIPED,
    );
    assert_eq!(o.code, 0, "{}", o.text());
    let n = frames(&h).len();
    let reads = Cell::new(None::<u32>);
    let restarted_at = Rc::new(Cell::new(None::<usize>));
    let at = restarted_at.clone();
    let o = test(
        Wire::with(&mut r, &seen, move |f, h| {
            if is_ptt_down(f) {
                reads.set(Some(0));
            } else if let Some(k) = reads.get()
                && f.0 == GET_VIEW
                && f.1 == [view::SECTION_CORE]
            {
                reads.set(Some(k + 1));
                if k + 1 == 2 {
                    h.restart();
                    at.set(Some(h.written().len()));
                    reads.set(None);
                }
            }
            Act::Pass
        }),
        &["parrot", "--channel", HOTSPOT],
        "transmit\n",
    );
    assert_eq!(o.code, 10, "{}", o.text());
    assert!(o.err.contains("the radio may have restarted"), "{}", o.err);
    assert!(o.err.contains("PTT released: done"), "{}", o.err);
    assert!(o.err.contains("TX fence re-blocked: done"), "{}", o.err);
    let cut = restarted_at.get().expect("the restart happened");
    let log = h.tx_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].ms < 3000,
        "cut short by the restart: {} ms",
        log[0].ms
    );
    let f = frames(&h)[n..].to_vec();
    assert_eq!(f.iter().filter(|x| is_ptt_down(x)).count(), 1);
    assert_eq!(f.iter().filter(|x| is_fence_one(x)).count(), 1);
    let after: Vec<Frame> = h.written()[cut..]
        .iter()
        .filter_map(|w| decode(w))
        .collect();
    let rel = after
        .iter()
        .position(is_release)
        .expect("released after the restart");
    let blk = after
        .iter()
        .position(is_block)
        .expect("re-blocked after the restart");
    assert!(rel < blk, "{after:?}");
    assert!(!after.iter().any(|x| is_fence_one(x) || is_ptt_down(x)));
    assert_eq!(h.fence(), block_all());
    assert!(!h.ptt_down());
}

/// The radio restarts while the test listens for the echo (after the fence was re-blocked): the restart cleared the
/// fence and dropped the echo. Not a pass (9), the reason named; the fence set again before the program ends; one
/// keying only.
#[test]
fn restart_while_listening_is_not_a_pass_and_reblocks() {
    let (mut r, h, seen) = radio();
    echoing(&h);
    let o = live(
        Wire::new(&mut r, &seen),
        &["zone", "--name", "Digital"],
        "",
        PIPED,
    );
    assert_eq!(o.code, 0, "{}", o.text());
    let n = frames(&h).len();
    let released = Cell::new(false);
    let polls = Cell::new(0u32);
    let restarted_at = Rc::new(Cell::new(None::<usize>));
    let at = restarted_at.clone();
    let o = test(
        Wire::with(&mut r, &seen, move |f, h| {
            if is_release(f) {
                released.set(true);
            } else if released.get() && f.0 == GET_VIEW && f.1 == [view::SECTION_DMR_CALL] {
                polls.set(polls.get() + 1);
                if polls.get() == 2 {
                    h.restart();
                    at.set(Some(h.written().len()));
                }
            }
            Act::Pass
        }),
        &["parrot", "--channel", HOTSPOT],
        "transmit\n",
    );
    assert_eq!(o.code, 9, "{}", o.text());
    assert!(o.out.contains("parrot: FAIL"), "{}", o.out);
    assert!(o.out.contains("restarted"), "{}", o.out);
    assert!(o.err.contains("TX fence left blocking"), "{}", o.err);
    let cut = restarted_at.get().expect("the restart happened");
    assert!(h.fence().block, "set again after the restart cleared it");
    let after: Vec<Frame> = h.written()[cut..]
        .iter()
        .filter_map(|w| decode(w))
        .collect();
    assert!(
        after.iter().any(is_block),
        "the block went out after the restart: {after:?}"
    );
    assert!(!after.iter().any(is_tx_class), "{after:?}");
    assert_eq!(frames(&h)[n..].iter().filter(|x| is_ptt_down(x)).count(), 1);
    assert_eq!(h.tx_log().len(), 1);
}

/// The cable is pulled right after PTT down: nothing more reaches the radio. Its own PTT time-out (3300 ms) ends
/// the keying within the on-air bound; the program exits 8 saying the fence state is unknown. The cable back in,
/// `tx-fence status` shows the fence open on the test frequency only (as the README says a pull leaves it), and the
/// next control command blocks it again.
#[test]
fn cable_pull_mid_tx_ends_on_the_radio_timeout_and_recovers() {
    let (mut r, h, seen) = radio();
    echoing(&h);
    let o = live(
        Wire::new(&mut r, &seen),
        &["zone", "--name", "Digital"],
        "",
        PIPED,
    );
    assert_eq!(o.code, 0, "{}", o.text());
    let hz: u32 = core_key(&mut r, "tx_hz").parse().unwrap();
    let pulled = Cell::new(false);
    let reached = Rc::new(Cell::new(None::<usize>));
    let at = reached.clone();
    let o = test(
        Wire::with(&mut r, &seen, move |f, h| {
            if pulled.get() {
                return Act::Lose;
            }
            if is_ptt_down(f) {
                pulled.set(true);
                // the PTT down itself reaches the radio: everything after it is lost
                at.set(Some(h.written().len() + 1));
            }
            Act::Pass
        }),
        &["parrot", "--channel", HOTSPOT],
        "transmit\n",
    );
    assert_eq!(o.code, 8, "{}", o.text());
    assert!(o.err.contains("PTT released: FAILED"), "{}", o.err);
    assert!(o.err.contains("PTT time-out ends the keying"), "{}", o.err);
    assert!(o.err.contains("TX fence state unknown"), "{}", o.err);
    let cut = reached.get().expect("pulled");
    assert_eq!(
        h.written().len(),
        cut,
        "nothing reached the radio after the pull"
    );

    // the radio's own PTT time-out, then the DMR tail: off the air within the bound
    h.advance(3300 + DMR_TAIL_MS);
    assert!(!h.ptt_down());
    let log = h.tx_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0].hz, hz);
    assert!(log[0].ms <= 3300 + DMR_TAIL_MS, "on air {} ms", log[0].ms);
    let one = Fence {
        block: false,
        hz: vec![hz],
    };
    assert_eq!(h.fence(), one, "left open on the test frequency");

    // the cable back in
    let n = frames(&h).len();
    let o = live(Wire::new(&mut r, &seen), &["tx-fence", "status"], "", PIPED);
    assert_eq!(o.code, 0, "{}", o.text());
    assert!(o.out.contains("open on 1 frequencies only"), "{}", o.out);
    assert!(
        frames(&h)[n..]
            .iter()
            .all(|f| !is_control(f) && !is_block(f))
    );
    assert_eq!(h.fence(), one, "status only read it");
    let o = live(Wire::new(&mut r, &seen), &["channel", "1"], "", PIPED);
    assert_eq!(o.code, 0, "{}", o.text());
    assert_eq!(
        h.fence(),
        block_all(),
        "the next control command blocked it"
    );
    assert_eq!(h.tx_log().len(), 1, "and nothing more went on air");
}
