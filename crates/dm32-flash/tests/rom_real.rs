//! Stage 7a Task 2: the boot ROM on a real port, against the simulated radio (`dm32-sim`): the operator's two prompts,
//! the wait's deadline, slow cable mode (`stub.js` `waitForRom` `repeat`) against a cable that carries the answer
//! later than the ROM's 48 ms window (`sim` cable latency), and the failures classified as the web flasher does them.
//! No test opens a serial device.

use std::time::{Duration, Instant};

use dm32_flash::handoff::{
    Entry, QuietPrompt, ROM_REPEAT, ROM_REPEAT_AFTER, RadioOff, Refusal, RomFailure, RomPrompt,
    SWITCH_OFF, SWITCH_ON, enter_with,
};
use dm32_flash::stub::Timing;
use dm32_sim::{RomTiming, SimConfig, SimHandle, SimRadio};

/// The host's waits, short where the sim answers at once (as `dm32-sim/tests/stub.rs` has them).
fn quick() -> Timing {
    Timing {
        header: Duration::from_millis(1000),
        body_base: Duration::from_millis(1000),
        tries: 3,
        retry_pause: Duration::from_millis(1),
        read_first: Duration::from_millis(1000),
        read_next: Duration::from_millis(1000),
        drain_quiet: Duration::from_millis(5),
        drain_limit: Duration::from_millis(200),
        timer_span: Duration::from_millis(60),
        sums_base: Duration::from_millis(1000),
        sums_per: Duration::from_millis(5),
        write_base: Duration::from_millis(1000),
        dl_reply: Duration::from_millis(1000),
        dl_tries: 4,
        after_enter: Duration::from_millis(1),
        enter_drain: Duration::from_millis(5),
        hello_within: Duration::from_millis(3000),
        attach_drain: Duration::from_millis(5),
        rom_wait: Duration::from_millis(5000),
        rom_ack: Duration::from_millis(1000),
        rom_repeat: None,
        rom_repeat_after: ROM_REPEAT_AFTER,
    }
}

/// The boot ROM's measured 48 ms window; the greeting 300 ms after power-on (inside the measured 0.6 to 2.7 s would
/// only slow the tests); the firmware's start short.
const ROM: RomTiming = RomTiming {
    greet_ms: 300,
    window_ms: 48,
    boot_ms: 60,
};

fn radio(f: impl FnOnce(&mut SimConfig)) -> (SimRadio, SimHandle) {
    let mut c = SimConfig::firmware_dm32();
    c.rom = ROM;
    f(&mut c);
    let r = SimRadio::new(c);
    let h = r.handle();
    (r, h)
}

/// The operator: records what the tool says and switches the radio on when told to (a power cycle of the sim).
struct Operator {
    lines: Vec<String>,
    countdowns: Vec<Duration>,
    radio: Option<SimHandle>,
}

impl Operator {
    fn new(radio: &SimHandle) -> Self {
        Self {
            lines: Vec::new(),
            countdowns: Vec::new(),
            radio: Some(radio.clone()),
        }
    }
}

impl RomPrompt for Operator {
    fn say(&mut self, line: &str) {
        self.lines.push(line.to_string());
        if line == SWITCH_ON
            && let Some(h) = &self.radio
        {
            h.power_cycle();
        }
    }
    fn countdown(&mut self, left: Duration) {
        self.countdowns.push(left);
    }
}

fn failure(e: &dm32_flash::handoff::EnterError) -> RomFailure {
    match &e.refusal {
        Refusal::BootRom { failure, .. } => *failure,
        other => panic!("not a boot ROM refusal: {other:?}"),
    }
}

#[test]
fn slow_cable_constants_are_the_web_flashers() {
    // stub.js:79 ROM_REPEAT = 30, ROM_REPEAT_AFTER = 150
    assert_eq!(ROM_REPEAT, Duration::from_millis(30));
    assert_eq!(ROM_REPEAT_AFTER, Duration::from_millis(150));
    let d = Timing::default();
    assert_eq!(d.rom_repeat, None, "slow cable mode is asked for");
    assert_eq!(d.rom_repeat_after, Duration::from_millis(150));
    assert_eq!(d.rom_wait, Duration::from_secs(120));
    assert_eq!(SWITCH_OFF, "Switch the radio off now. Keep the cable in.");
    assert_eq!(SWITCH_ON, "Switch it on.");
}

#[test]
fn rom_prompts_off_then_on() {
    let (mut r, h) = radio(|_| {});
    let mut op = Operator::new(&h);
    let link = enter_with(&mut r, Entry::BootRom, quick(), &mut op).expect("the stub answers");
    assert_eq!(link.origin().how, Entry::BootRom);
    assert_eq!(link.last_hello().version, 7, "the stub's HELLO");
    drop(link);
    assert_eq!(op.lines, [SWITCH_OFF, SWITCH_ON]);
    // the countdown starts once the radio is to be switched on, with the wait's time left
    assert!(!op.countdowns.is_empty());
    assert!(
        op.countdowns[0] <= Duration::from_millis(5000),
        "{:?}",
        op.countdowns
    );
}

/// When this host's timers are too coarse for slow cable mode: the 95th percentile of 40 sleeps of 2 ms, if it is over
/// 10 ms. The answers go out every 30 ms against the boot ROM's 48 ms window, and the sim follows real time, so a host
/// that sleeps far longer than asked (macOS at background QoS, where a 2 ms sleep takes about 60 ms, as on a busy CI
/// runner) misses the window every time, as a real radio would on that host: that tests the host, not rf-tui.
fn coarse_timers() -> Option<Duration> {
    let mut d: Vec<Duration> = (0..40)
        .map(|_| {
            let t = Instant::now();
            std::thread::sleep(Duration::from_millis(2));
            t.elapsed()
        })
        .collect();
    d.sort();
    Some(d[37]).filter(|p| *p > Duration::from_millis(10))
}

/// A cable that carries the host's bytes 60 ms late (beyond the ROM's 48 ms window): the answer sent on the greeting
/// arrives after the ROM gave up; sent ahead every 30 ms (slow cable mode), one is already on its way.
#[test]
fn rom_slow_cable_meets_late_window() {
    let (mut r, h) = radio(|c| c.cable_latency_ms = 60);
    let mut op = Operator::new(&h);
    let e = match enter_with(&mut r, Entry::BootRom, quick(), &mut op) {
        Ok(_) => panic!("the answer can't make the window without slow cable mode"),
        Err(e) => e,
    };
    assert_eq!(failure(&e), RomFailure::Late, "{e}");
    let m = e.to_string();
    assert!(m.contains("--slow-cable"), "{m}");

    if let Some(p95) = coarse_timers() {
        eprintln!("slow cable mode's load not judged: this host's 2 ms sleeps take {p95:?} (p95)");
        return;
    }
    // a host thread held back more than about 18 ms between two answers (30 ms apart, against the 48 ms window) misses,
    // as on a real radio, so a loaded runner gets up to 3 tries, each of which may miss only as Late
    for tries in 1..=3 {
        let (mut r, h) = radio(|c| c.cable_latency_ms = 60);
        let mut op = Operator::new(&h);
        let mut t = quick();
        t.rom_repeat = Some(ROM_REPEAT);
        let mut link = match enter_with(&mut r, Entry::BootRom, t, &mut op) {
            Ok(link) => link,
            Err(e) if tries < 3 && failure(&e) == RomFailure::Late => continue,
            Err(e) => panic!("slow cable mode loads (try {tries}): {e}"),
        };
        assert_eq!(link.last_hello().version, 7);
        // the stub works over the slow cable
        link.config(&dm32_flash::stub::BoardProfile::DM32).unwrap();
        assert_eq!(op.lines, [SWITCH_OFF, SWITCH_ON]);
        return;
    }
}

/// Slow cable mode that still misses (a cable that carries nothing to the radio, `stub.js` rom-deaf): the ROM gives up
/// after its greeting, and the advice says the answers were already sent ahead (no slower sending helps).
#[test]
fn rom_late_even_with_the_answer_sent_ahead() {
    let (mut r, h) = radio(|c| c.faults.deaf_cable = true);
    let mut op = Operator::new(&h);
    let mut t = quick();
    t.rom_repeat = Some(ROM_REPEAT);
    let e = match enter_with(&mut r, Entry::BootRom, t, &mut op) {
        Ok(_) => panic!("nothing reaches the radio"),
        Err(e) => e,
    };
    assert_eq!(failure(&e), RomFailure::Late, "{e}");
    assert!(e.to_string().contains("sent ahead"), "{e}");
}

/// Review Focus 3: a ROM that never greets: the wait ends at its deadline with the reason, never later.
#[test]
fn rom_wait_gives_up_at_deadline_with_reason() {
    let (mut r, h) = radio(|c| c.rom.greet_ms = 10_000_000);
    let mut op = Operator::new(&h);
    let mut t = quick();
    t.rom_wait = Duration::from_secs(2);
    let t0 = Instant::now();
    let e = match enter_with(&mut r, Entry::BootRom, t.clone(), &mut op) {
        Ok(_) => panic!("nothing greets"),
        Err(e) => e,
    };
    let took = t0.elapsed();
    assert!(took < Duration::from_millis(2500), "{took:?}");
    assert!(took >= Duration::from_secs(2), "{took:?}");
    assert_eq!(failure(&e), RomFailure::Silent, "{e}");
    assert!(e.to_string().contains("boot ROM did not answer"), "{e}");
    assert!(!e.codec_parked);
    // slow cable mode's answers going out all along don't keep it waiting either
    let (mut r, h) = radio(|c| c.rom.greet_ms = 10_000_000);
    let mut op = Operator::new(&h);
    t.rom_repeat = Some(ROM_REPEAT);
    let t0 = Instant::now();
    let e = enter_with(&mut r, Entry::BootRom, t, &mut op)
        .err()
        .unwrap();
    assert!(t0.elapsed() < Duration::from_millis(2500));
    assert_eq!(failure(&e), RomFailure::Silent, "{e}");
}

/// A cable that sends back what the host sends (the CH340 case, `stub.js:285-290`): reported, with what the cable
/// did, when the boot ROM does not take the loader; and when nothing but the echo ever comes back.
#[test]
fn rom_echo_reported() {
    // the ROM greets, takes the answer, and refuses every block: the failure names the echo
    let (mut r, h) = radio(|c| {
        c.faults.rom_echo = true;
        c.faults.rom_nak = true;
    });
    let mut op = Operator::new(&h);
    let e = enter_with(&mut r, Entry::BootRom, quick(), &mut op)
        .err()
        .unwrap();
    assert_eq!(failure(&e), RomFailure::Echo, "{e}");
    let m = e.to_string();
    assert!(
        m.contains("not acknowledged") && m.contains("echoes"),
        "{m}"
    );

    // slow cable mode on an echoing cable whose radio never greets: only the echo of its own answers comes back
    let (mut r, h) = radio(|c| {
        c.faults.rom_echo = true;
        c.rom.greet_ms = 10_000_000;
    });
    let mut op = Operator::new(&h);
    let mut t = quick();
    t.rom_wait = Duration::from_millis(1500);
    t.rom_repeat = Some(ROM_REPEAT);
    let e = enter_with(&mut r, Entry::BootRom, t, &mut op)
        .err()
        .unwrap();
    assert_eq!(failure(&e), RomFailure::Echo, "{e}");
    assert!(e.to_string().contains("echoes"), "{e}");

    // an echoing cable that works is not a failure
    let (mut r, h) = radio(|c| c.faults.rom_echo = true);
    let mut op = Operator::new(&h);
    let mut t = quick();
    t.rom_repeat = Some(ROM_REPEAT);
    enter_with(&mut r, Entry::BootRom, t, &mut op)
        .expect("an echoing cable loads in slow cable mode");
}

/// The ROM's two frames come through as other bytes (a cable reading the line at the wrong rate, `stub.js`
/// rom-garbled): two short bursts 25 to 300 ms apart, then quiet, with no greeting in them.
#[test]
fn rom_garbled_reported() {
    struct Garbled {
        t0: Option<Instant>,
        sent: [bool; 2],
    }
    impl dm32_proto::transport::Transport for Garbled {
        fn write_all(&mut self, _: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn read(&mut self, buf: &mut [u8], t: Duration) -> std::io::Result<usize> {
            if t.is_zero() {
                return Ok(0);
            }
            let t0 = *self.t0.get_or_insert_with(Instant::now);
            let el = t0.elapsed();
            // 02 24 00 03 read at the wrong rate, then the sign-off 50 ms later, likewise
            if !self.sent[0] && el >= Duration::from_millis(100) {
                self.sent[0] = true;
                buf[..5].copy_from_slice(&[0x70, 0x80, 0x70, 0x00, 0x7c]);
                return Ok(5);
            }
            if !self.sent[1] && el >= Duration::from_millis(150) {
                self.sent[1] = true;
                buf[..4].copy_from_slice(&[0x7c, 0x80, 0x70, 0x00]);
                return Ok(4);
            }
            std::thread::sleep(t.min(Duration::from_millis(1)));
            Ok(0)
        }
    }
    let mut g = Garbled {
        t0: None,
        sent: [false; 2],
    };
    let mut t = quick();
    t.rom_wait = Duration::from_secs(3);
    let t0 = Instant::now();
    let e = enter_with(&mut g, Entry::BootRom, t, &mut QuietPrompt)
        .err()
        .unwrap();
    assert_eq!(failure(&e), RomFailure::Garbled, "{e}");
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "reported once the line is quiet"
    );
    assert!(e.to_string().contains("wrong rate"), "{e}");
}

// --- the operator's Enter on a real port (final review, Important 1) ---

/// The sim radio, counting the boot ROM answers (`02 14 00 03`) the host writes.
struct Counting {
    r: SimRadio,
    answers: std::rc::Rc<std::cell::Cell<usize>>,
    writes: std::rc::Rc<std::cell::Cell<usize>>,
}

impl dm32_proto::transport::Transport for Counting {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.writes.set(self.writes.get() + 1);
        if b == [0x02, 0x14, 0x00, 0x03] {
            self.answers.set(self.answers.get() + 1);
        }
        self.r.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.r.read(buf, timeout)
    }
}

/// A real port's operator: after [`SWITCH_OFF`] the prompt waits for Enter (`off`); what was written to the port by
/// then is noted; the radio is switched on at [`SWITCH_ON`].
struct EnterOperator {
    lines: Vec<String>,
    off: RadioOff,
    radio: SimHandle,
    writes: std::rc::Rc<std::cell::Cell<usize>>,
    writes_at_enter: Option<usize>,
    lines_at_enter: Vec<String>,
}

impl RomPrompt for EnterOperator {
    fn say(&mut self, line: &str) {
        self.lines.push(line.to_string());
        if line == SWITCH_ON {
            self.radio.power_cycle();
        }
    }
    fn countdown(&mut self, _: Duration) {}
    fn radio_off(&mut self) -> RadioOff {
        self.writes_at_enter = Some(self.writes.get());
        self.lines_at_enter = self.lines.clone();
        self.off
    }
}

fn counted(h_cfg: impl FnOnce(&mut SimConfig)) -> (Counting, SimHandle) {
    let (r, h) = radio(h_cfg);
    (
        Counting {
            r,
            answers: Default::default(),
            writes: Default::default(),
        },
        h,
    )
}

/// Enter after the first prompt: the prompts in order, nothing written before the Enter (not even slow cable mode's
/// answers), then the greeting and the stub's HELLO.
#[test]
fn rom_enter_confirms_the_radio_off() {
    for repeat in [None, Some(ROM_REPEAT)] {
        let (mut t, h) = counted(|_| {});
        let mut op = EnterOperator {
            lines: Vec::new(),
            off: RadioOff::Confirmed,
            radio: h.clone(),
            writes: t.writes.clone(),
            writes_at_enter: None,
            lines_at_enter: Vec::new(),
        };
        let mut timing = quick();
        timing.rom_repeat = repeat;
        let link = enter_with(&mut t, Entry::BootRom, timing, &mut op).expect("the stub answers");
        assert_eq!(link.last_hello().version, 7, "{repeat:?}");
        drop(link);
        assert_eq!(op.lines, [SWITCH_OFF, SWITCH_ON], "{repeat:?}");
        assert_eq!(
            op.lines_at_enter,
            [SWITCH_OFF],
            "Enter is asked after the first prompt only"
        );
        assert_eq!(
            op.writes_at_enter,
            Some(0),
            "{repeat:?}: nothing sent before the Enter"
        );
        if repeat.is_some() {
            assert!(
                t.answers.get() > 0,
                "slow cable mode answers after the Enter"
            );
        }
    }
}

/// No terminal to press Enter on: refused before anything is sent, and the radio is never told to switch on.
#[test]
fn rom_without_a_terminal_is_refused() {
    let (mut t, h) = counted(|_| {});
    let mut op = EnterOperator {
        lines: Vec::new(),
        off: RadioOff::NoTerminal,
        radio: h.clone(),
        writes: t.writes.clone(),
        writes_at_enter: None,
        lines_at_enter: Vec::new(),
    };
    let mut timing = quick();
    timing.rom_repeat = Some(ROM_REPEAT);
    let e = enter_with(&mut t, Entry::BootRom, timing, &mut op)
        .err()
        .expect("refused");
    assert!(matches!(e.refusal, Refusal::NoTerminal), "{e}");
    assert!(e.to_string().contains("terminal"), "{e}");
    assert_eq!(op.lines, [SWITCH_OFF]);
    assert_eq!(t.writes.get(), 0, "nothing sent");
    assert_eq!(t.answers.get(), 0);
    assert!(!e.codec_parked);
}
