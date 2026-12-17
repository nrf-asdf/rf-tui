//! `rf-tui live`: the TX fence held while the tool controls the radio, against the simulated radio.
//!
//! The codeplug is the synthetic conformance corpus (never a real one): zone 0 "Local FM" (channels 1-6, FM; 1
//! "Simplex 1", 3 "DCS Normal"), zone 1 "Digital" (7 "DMR TS1" to TG91, 8 "DMR TS2"), own ID 9990001.

use std::cell::Cell;
use std::io::{BufRead, Cursor};
use std::rc::Rc;
use std::time::Duration;

use clap::Parser;
use dm32_codeplug::fields::Tone;
use dm32_proto::debuglink::{Decoder, encode};
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::Timing;
use dm32_proto::transport::Transport;
use dm32_proto::view::{self, Fence};
use dm32_sim::{SimConfig, SimHandle, SimRadio};
use rf_tui::confirm::{ConfirmError, Tty, typed_confirmation};
use rf_tui::control::ControlSession;
use rf_tui::live_cmd::{LiveCmd, LiveEnv, run_live_with};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const CORPUS_UPSTREAM: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");
const T: Duration = Duration::from_millis(400);

const KEY: u8 = 0x06;
const PTT: u8 = 0x07;
const RADIO: u8 = 0x0A;

fn radio() -> (SimRadio, SimHandle) {
    let r = SimRadio::new(SimConfig::firmware_dm32().with_codeplug(CORPUS));
    let h = r.handle();
    (r, h)
}

fn radio_upstream() -> (SimRadio, SimHandle) {
    let r = SimRadio::new(SimConfig::upstream().with_codeplug(CORPUS_UPSTREAM));
    let h = r.handle();
    (r, h)
}

/// A list that admits no build at all.
fn empty_list() -> known_good::List {
    known_good::List {
        epochs: Vec::new(),
        waivers: Vec::new(),
        ..rf_tui::compat::embedded_list()
    }
}

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: LiveCmd,
}

fn parse(args: &[&str]) -> LiveCmd {
    let mut v = vec!["live"];
    v.extend_from_slice(args);
    v.extend_from_slice(&["--port", "sim"]);
    Cli::try_parse_from(v).expect("parses").cmd
}

thread_local! {
    /// How long after the prompt the typed answer is taken to arrive: a person by default (`None`: the real clock,
    /// so a line already waiting arrives at once).
    static ANSWER_AFTER: Cell<Option<Duration>> = const { Cell::new(Some(Duration::from_secs(2))) };
}

/// The terminal answering after [`ANSWER_AFTER`].
fn answering<R>(t: Tty<R>) -> Tty<R> {
    match ANSWER_AFTER.with(Cell::get) {
        Some(d) => t.answered_after(d),
        None => t,
    }
}

struct Run {
    code: i32,
    out: String,
    err: String,
}

/// One `live` command over `t`, with stdin and stdout as given.
fn run_on<T: Transport>(t: T, args: &[&str], input: &str, ttys: (bool, bool)) -> Run {
    run_on_list(t, args, input, ttys, rf_tui::compat::embedded_list())
}

/// [`run_on`] against a given known-good list.
fn run_on_list<T: Transport>(
    t: T,
    args: &[&str],
    input: &str,
    ttys: (bool, bool),
    list: known_good::List,
) -> Run {
    let cmd = parse(args);
    let mut reader = Cursor::new(input.as_bytes().to_vec());
    let mut env = LiveEnv {
        known_good: list,
        timing: Timing::default(),
        timeout: T,
        input: answering(Tty::new(&mut reader as &mut dyn BufRead, ttys.0)),
        stdout_tty: ttys.1,
        poll: Duration::from_millis(250),
        stop: &|| false,
        on_confirmed: &|| Ok(()),
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_live_with(
        |_| Ok(ReadOnlyGuard::new(t)),
        &cmd,
        &mut env,
        &mut out,
        &mut err,
    );
    Run {
        code,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

fn run(r: SimRadio, args: &[&str]) -> Run {
    run_on(r, args, "", (false, false))
}

/// The debug frames written to the sim: (cmd, payload).
fn frames(h: &SimHandle) -> Vec<(u8, Vec<u8>)> {
    h.written()
        .into_iter()
        .filter(|w| w.len() >= 8 && w[..2] == [0xA5, 0x5A])
        .map(|w| {
            let n = usize::from(u16::from_le_bytes([w[4], w[5]]));
            (w[2], w[6..6 + n].to_vec())
        })
        .collect()
}

fn is_fence_block(f: &(u8, Vec<u8>)) -> bool {
    f.0 == RADIO && f.1 == [35, 1, 0]
}

/// KEY, PTT, and every RADIO op but the block-all fence.
fn is_control(f: &(u8, Vec<u8>)) -> bool {
    f.0 == KEY || f.0 == PTT || (f.0 == RADIO && !is_fence_block(f))
}

fn core_key(r: &mut dyn Transport, k: &str) -> String {
    view::read_section(r, T, view::SECTION_CORE, "core")
        .unwrap()
        .get(k)
        .unwrap_or_else(|| panic!("core has {k}"))
        .to_string()
}

#[test]
fn open_blocks_and_confirms_fence() {
    let (r, h) = radio();
    assert!(!h.fence().block);
    let mut s = ControlSession::open(
        ReadOnlyGuard::new(r),
        &Timing::default(),
        &rf_tui::compat::embedded_list(),
        T,
    )
    .unwrap_or_else(|e| panic!("open: {e}"));
    assert!(
        h.fence().block,
        "the fence is blocking once the session is open"
    );
    assert_eq!(s.status().unwrap().fence, Fence::BlockAll);
    // the block-all fence went out before any control frame, and was read back in the core view
    let f = frames(&h);
    let block = f.iter().position(is_fence_block).expect("fence sent");
    assert!(f[..block].iter().all(|x| !is_control(x)));
    assert!(
        f[block + 1..]
            .iter()
            .any(|x| x.0 == 0x09 && x.1 == [view::SECTION_CORE]),
        "the core view read back after the fence"
    );
}

#[test]
fn open_blocks_and_confirms_fence_upstream() {
    let (r, h) = radio_upstream();
    assert!(!h.fence().block);
    let mut s = ControlSession::open(
        ReadOnlyGuard::new(r),
        &Timing::default(),
        &rf_tui::compat::embedded_list(),
        T,
    )
    .unwrap_or_else(|e| panic!("open: {e}"));
    assert!(h.fence().block);
    assert_eq!(s.status().unwrap().fence, Fence::BlockAll);
    let f = frames(&h);
    let block = f.iter().position(is_fence_block).expect("fence sent");
    assert!(f[..block].iter().all(|x| !is_control(x)));
}

/// The refusal twin: a list that does not admit the upstream build refuses live control before anything is sent.
#[test]
fn live_refused_on_unlisted_build_upstream() {
    let (r, h) = radio_upstream();
    let o = run_on_list(r, &["channel", "2"], "", (false, false), empty_list());
    assert_eq!(o.code, 3, "{}{}", o.out, o.err);
    assert!(
        o.err.contains("read-only for live") && o.err.contains("dd35ee19"),
        "{}",
        o.err
    );
    let f = frames(&h);
    assert!(!f.iter().any(is_fence_block) && f.iter().all(|x| !is_control(x)));
    assert!(!h.fence().block);
    assert_eq!(h.channel(), 1);
}

/// Spec 4.1 and 6.1: `live status` and `live watch` are reads and need no `live` epoch. On an upstream build no list
/// admits, both work and send nothing but reads, while control (`channel`) is still refused with nothing sent.
#[test]
fn status_and_watch_work_on_unlisted_build_upstream() {
    let (mut r, h) = radio_upstream();
    let o = run_on_list(
        Borrowed(&mut r),
        &["status"],
        "",
        (false, false),
        empty_list(),
    );
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    assert!(o.out.contains("firmware: git dd35ee19"), "{}", o.out);
    let o = run_on_list(
        WallClock::new(&mut r, &h),
        &["watch", "--for", "1"],
        "",
        (false, false),
        empty_list(),
    );
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    let f = frames(&h);
    assert!(
        f.iter().all(|x| !is_control(x) && !is_fence_block(x)),
        "status and watch only read"
    );
    let o = run_on_list(r, &["channel", "2"], "", (false, false), empty_list());
    assert_eq!(o.code, 3, "{}{}", o.out, o.err);
    assert!(o.err.contains("read-only for live"), "{}", o.err);
    let f = frames(&h);
    assert!(!f.iter().any(is_fence_block) && f.iter().all(|x| !is_control(x)));
    assert!(!h.fence().block);
    assert_eq!(h.channel(), 1);
}

/// `live tx-fence status` only reads (the identify probes and the core view), like `live status`: on an upstream build
/// no list admits it works and sends nothing else, while `tx-fence off`, which changes the fence, still needs the
/// `live` area.
#[test]
fn tx_fence_status_works_on_unlisted_build_upstream() {
    let (mut r, h) = radio_upstream();
    let o = run_on_list(
        Borrowed(&mut r),
        &["tx-fence", "status"],
        "",
        (false, false),
        empty_list(),
    );
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    assert!(o.out.contains("tx fence: off"), "{}", o.out);
    assert!(
        frames(&h)
            .iter()
            .all(|x| !is_control(x) && !is_fence_block(x)),
        "tx-fence status only reads"
    );
    let o = run_on_list(
        r,
        &["tx-fence", "off"],
        "transmit\n",
        (true, true),
        empty_list(),
    );
    assert_eq!(o.code, 3, "{}{}", o.out, o.err);
    assert!(o.err.contains("read-only for live"), "{}", o.err);
    assert!(
        frames(&h)
            .iter()
            .all(|x| !is_control(x) && !is_fence_block(x))
    );
}

/// The reads still need a DM-32 over the debug link: an unlisted upstream build reporting another board gets no
/// `live status` either.
#[test]
fn status_on_unlisted_build_still_needs_a_dm32_upstream() {
    let mut c = SimConfig::upstream().with_codeplug(CORPUS_UPSTREAM);
    c.version_text = c.version_text.replace("board=DM-32UV", "board=DM-36");
    let r = SimRadio::new(c);
    let h = r.handle();
    let o = run_on_list(r, &["status"], "", (false, false), empty_list());
    assert_eq!(o.code, 3, "{}{}", o.out, o.err);
    assert!(o.err.contains("not a DM-32"), "{}", o.err);
    assert!(
        frames(&h)
            .iter()
            .all(|x| !is_control(x) && !is_fence_block(x))
    );
}

#[test]
fn key_refused_off_home_screen_upstream() {
    let (r, h) = radio_upstream();
    h.set_screen("menu");
    let o = run(r, &["key", "down"]);
    assert_eq!(o.code, 3, "{}", o.err);
    assert!(o.err.contains("menu"), "the screen is named: {}", o.err);
    let f = frames(&h);
    assert!(f.iter().all(|x| !is_control(x)), "no control frame");
    assert!(!f.iter().any(is_fence_block), "nothing sent at all");
    assert_eq!(h.channel(), 1);
}

#[test]
fn channel_by_name_confirmed_in_view_upstream() {
    let (r, h) = radio_upstream();
    let o = run(r, &["channel", "--name", "DCS Normal"]);
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    assert_eq!(h.channel(), 3);
    assert!(o.out.contains("DCS Normal"), "{}", o.out);
    assert!(h.fence().block);
}

#[test]
fn zone_by_name_confirmed_in_view_upstream() {
    let (r, h) = radio_upstream();
    let o = run(r, &["zone", "--name", "Digital"]);
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    assert_eq!(h.zone(), 1);
    assert_eq!(h.channel(), 7);
}

/// A radio that restarts (clearing the fence) whenever a view is read after a fence frame: the fence can never be
/// confirmed.
struct RestartsAfterFence {
    inner: SimRadio,
    h: SimHandle,
    fenced: bool,
}

impl Transport for RestartsAfterFence {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        if b.len() > 8 && b[2] == RADIO && b[6] == 35 {
            self.fenced = true;
        } else if self.fenced && b.len() > 6 && b[2] == 0x09 {
            self.h.restart();
            self.fenced = false;
        }
        self.inner.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}

#[test]
fn fence_unconfirmable_exits_8_sends_no_control() {
    let (r, h) = radio();
    let t = RestartsAfterFence {
        inner: r,
        h: h.clone(),
        fenced: false,
    };
    let o = run_on(t, &["channel", "2"], "", (false, false));
    assert_eq!(o.code, 8, "{}", o.err);
    assert!(o.err.contains("fence"), "{}", o.err);
    let f = frames(&h);
    assert!(f.iter().any(is_fence_block), "the fence was tried");
    assert!(
        f.iter().all(|x| !is_control(x)),
        "no control frame: {:?}",
        f.iter().filter(|x| is_control(x)).collect::<Vec<_>>()
    );
    assert_eq!(h.channel(), 1);
}

#[test]
fn restart_mid_session_reblocks_before_next_command() {
    let (r, h) = radio();
    let mut s = ControlSession::open(
        ReadOnlyGuard::new(r),
        &Timing::default(),
        &rf_tui::compat::embedded_list(),
        T,
    )
    .unwrap();
    s.ensure_fence().unwrap();
    h.restart();
    assert!(!h.fence().block, "a restart clears the fence");
    let before = frames(&h).len();
    s.ensure_fence().unwrap();
    assert!(h.fence().block, "re-blocked");
    s.command(|g| g.radio(dm32_proto::live::RadioOp::ChannelStep(1)))
        .unwrap();
    let after = frames(&h)[before..].to_vec();
    let block = after.iter().position(is_fence_block).expect("re-blocked");
    let step = after.iter().position(is_control).expect("the step");
    assert!(block < step, "the fence went out before the next command");
    // and the re-block was read back before the step
    assert!(
        after[block + 1..step]
            .iter()
            .any(|x| x.0 == 0x09 && x.1 == [view::SECTION_CORE])
    );
    assert_eq!(s.reblocks(), 1);
}

/// A radio that, once armed, restarts before the next request and is fenced again by someone else at once: the view
/// reads blocking, only the clock going backwards shows the restart.
struct RestartsAndReblocks {
    inner: SimRadio,
    h: SimHandle,
    arm: Rc<Cell<bool>>,
}

impl Transport for RestartsAndReblocks {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        if self.arm.replace(false) {
            self.h.restart();
            self.inner
                .write_all(&encode(RADIO, 0x10, &[35, 1, 0]).unwrap())?;
            let mut d = Decoder::new();
            let mut buf = [0u8; 256];
            while d.next_frame().is_none() {
                let n = self.inner.read(&mut buf, T)?;
                assert!(n > 0, "the glitch's fence answered");
                d.feed(&buf[..n]);
            }
        }
        self.inner.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}

#[test]
fn restart_seen_only_in_the_clock_still_reblocks() {
    let (r, h) = radio();
    let arm = Rc::new(Cell::new(false));
    let t = RestartsAndReblocks {
        inner: r,
        h: h.clone(),
        arm: arm.clone(),
    };
    let mut s = ControlSession::open(
        ReadOnlyGuard::new(t),
        &Timing::default(),
        &rf_tui::compat::embedded_list(),
        T,
    )
    .unwrap();
    h.advance(5000);
    s.ensure_fence().unwrap();
    arm.set(true);
    let before = frames(&h).len();
    s.ensure_fence().unwrap();
    let blocks = frames(&h)[before..]
        .iter()
        .filter(|f| is_fence_block(f))
        .count();
    assert_eq!(blocks, 2, "the glitch's and the session's own re-block");
    assert_eq!(s.reblocks(), 1);
    assert!(h.fence().block);
}

#[test]
fn key_refused_off_home_screen() {
    let (r, h) = radio();
    h.set_screen("menu");
    let o = run(r, &["key", "down"]);
    assert_eq!(o.code, 3, "{}", o.err);
    assert!(o.err.contains("menu"), "the screen is named: {}", o.err);
    let f = frames(&h);
    assert!(f.iter().all(|x| !is_control(x)), "no control frame");
    assert!(!f.iter().any(is_fence_block), "nothing sent at all");
    assert_eq!(h.channel(), 1);
}

#[test]
fn key_on_home_screen_moves_the_channel() {
    let (r, h) = radio();
    let o = run(r, &["key", "up"]);
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    assert_eq!(h.channel(), 2);
    assert!(h.fence().block);
}

#[test]
fn channel_by_name_confirmed_in_view() {
    let (r, h) = radio();
    let o = run(r, &["channel", "--name", "DCS Normal"]);
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    assert_eq!(h.channel(), 3);
    assert!(o.out.contains("DCS Normal"), "{}", o.out);
    assert!(h.fence().block);
}

#[test]
fn channel_by_position_and_unknown_channel() {
    let (r, h) = radio();
    let o = run(r, &["channel", "2"]);
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    assert_eq!(h.channel(), 2);

    // past the end of the zone: refused before anything is sent
    let (r, h) = radio();
    let o = run(r, &["channel", "99"]);
    assert_eq!(o.code, 3, "{}", o.err);
    let f = frames(&h);
    assert!(!f.iter().any(is_fence_block) && f.iter().all(|x| !is_control(x)));
}

#[test]
fn zone_by_name_confirmed_in_view() {
    let (r, h) = radio();
    let o = run(r, &["zone", "--name", "Digital"]);
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    assert_eq!(h.zone(), 1);
    assert_eq!(h.channel(), 7);
}

#[test]
fn unknown_name_puts_the_radio_back() {
    let (mut r, h) = radio();
    let o = run_on(Borrowed(&mut r), &["channel", "3"], "", (false, false));
    assert_eq!(o.code, 0, "{}", o.err);
    for args in [
        ["channel", "--name", "No Such"],
        ["zone", "--name", "No Such"],
    ] {
        let o = run_on(Borrowed(&mut r), &args, "", (false, false));
        assert_eq!(o.code, 3, "{args:?}: {}", o.err);
        assert!(o.err.contains("No Such"), "{}", o.err);
        assert_eq!(
            (h.zone(), h.channel()),
            (0, 3),
            "{args:?}: back where it started"
        );
        assert!(h.fence().block);
    }
}

#[test]
fn exit_leaves_fence_blocking_and_says_how_to_clear() {
    let (r, h) = radio();
    let o = run(r, &["channel", "2"]);
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(h.fence().block, "still blocking after the command");
    assert!(o.err.contains("rf-tui live tx-fence off"), "{}", o.err);
    assert!(o.err.contains("power"), "{}", o.err);
}

#[test]
fn power_low_is_seen_in_the_view() {
    let (mut r, _h) = radio();
    assert_ne!(core_key(&mut r, "power"), "0");
    let o = run_on(Borrowed(&mut r), &["power", "low"], "", (false, false));
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    assert_eq!(core_key(&mut r, "power"), "0");
}

#[test]
fn tx_fence_status_is_read_only() {
    let (r, h) = radio();
    let o = run(r, &["tx-fence", "status"]);
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(o.out.contains("off"), "{}", o.out);
    assert!(
        frames(&h)
            .iter()
            .all(|x| !is_control(x) && !is_fence_block(x))
    );
}

#[test]
fn tx_fence_off_needs_tty() {
    let (mut r, h) = radio();
    let o = run_on(Borrowed(&mut r), &["channel", "2"], "", (false, false));
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(h.fence().block);
    let n = h.written().len();
    // stdin piped; stdout piped; both: the typed word on stdin counts for nothing
    for ttys in [(false, true), (true, false), (false, false)] {
        let o = run_on(Borrowed(&mut r), &["tx-fence", "off"], "transmit\n", ttys);
        assert_eq!(o.code, 2, "{ttys:?}: {}", o.err);
        assert!(o.err.contains("terminal"), "{}", o.err);
    }
    assert_eq!(h.written().len(), n, "nothing sent, the port not even used");
    assert!(h.fence().block, "still blocking");
}

#[test]
fn tx_fence_off_help_is_honest() {
    use clap::CommandFactory;
    let mut c = Cli::command();
    let fence = c.find_subcommand_mut("tx-fence").unwrap();
    let off = fence.find_subcommand_mut("off").unwrap();
    let help = off.render_long_help().to_string();
    assert!(help.contains("accidents"), "{help}");
    assert!(help.contains("determined"), "{help}");
}

#[test]
fn exit_8_after_success_is_in_the_help() {
    assert!(
        rf_tui::live_cmd::LIVE_EXIT_CODES.contains(
            "8 also when the command itself succeeded but the fence could not be confirmed"
        )
    );
}

#[test]
fn tx_fence_off_with_typed_word() {
    let confirm = |input: &str, ttys: (bool, bool)| {
        let mut out = Vec::new();
        let r = typed_confirmation(
            "transmit",
            &mut Tty::new(Cursor::new(input.as_bytes().to_vec()), ttys.0)
                .answered_after(Duration::from_millis(1500)),
            &mut Tty::new(&mut out, ttys.1),
        );
        (r, String::from_utf8(out).unwrap())
    };
    let (r, prompt) = confirm("transmit\n", (true, true));
    assert!(r.is_ok(), "{r:?}");
    assert!(prompt.contains("`transmit`"), "{prompt}");
    assert!(matches!(confirm("  transmit  \n", (true, true)).0, Ok(())));
    assert!(matches!(
        confirm("Transmit\n", (true, true)).0,
        Err(ConfirmError::Wrong(_))
    ));
    assert!(matches!(
        confirm("yes\n", (true, true)).0,
        Err(ConfirmError::Wrong(_))
    ));
    assert!(matches!(
        confirm("", (true, true)).0,
        Err(ConfirmError::NoAnswer)
    ));
    // not a terminal on either side: refused before the prompt, the input never read
    for ttys in [(false, true), (true, false)] {
        let (r, prompt) = confirm("transmit\n", ttys);
        assert!(matches!(r, Err(ConfirmError::NotATerminal(_))), "{r:?}");
        assert!(prompt.is_empty());
    }
}

#[test]
fn tx_fence_off_typed_wrong_word_exits_5_fence_kept() {
    let (mut r, h) = radio();
    // blocked, as a control command leaves it
    let o = run_on(Borrowed(&mut r), &["channel", "2"], "", (false, false));
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(h.fence().block);
    let n = frames(&h).len();
    let o = run_on(
        Borrowed(&mut r),
        &["tx-fence", "off"],
        "nope\n",
        (true, true),
    );
    assert_eq!(o.code, 5, "{}", o.err);
    assert!(h.fence().block, "still blocking");
    assert!(
        frames(&h)[n..]
            .iter()
            .all(|x| !is_control(x) && !is_fence_block(x))
    );
}

/// `tx-fence off` after the typed word: the session sets and confirms the block first (as every control command
/// does), then the transmit guard sends `[35, 0, 0]` and the view reads `txlim=off`.
#[test]
fn tx_fence_off_lifts_after_typed_word() {
    let (mut r, h) = radio();
    let o = run_on(Borrowed(&mut r), &["channel", "2"], "", (false, false));
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(h.fence().block);
    let n = frames(&h).len();
    let o = run_on(
        Borrowed(&mut r),
        &["tx-fence", "off"],
        "transmit\n",
        (true, true),
    );
    assert_eq!(o.code, 0, "{}\n{}", o.out, o.err);
    assert!(o.out.contains("tx fence: off"), "{}", o.out);
    assert_eq!(h.fence(), dm32_sim::Fence::default(), "lifted");
    let sent = frames(&h)[n..].to_vec();
    let block = sent.iter().position(is_fence_block).expect("blocked first");
    let off = sent
        .iter()
        .position(|f| f.0 == RADIO && f.1 == [35, 0, 0])
        .expect("lifted");
    assert!(block < off);
    // nothing else that transmits or controls
    assert!(
        sent.iter()
            .all(|f| !is_control(f) || (f.0 == RADIO && f.1 == [35, 0, 0])),
        "{sent:?}"
    );
}

#[test]
fn watch_prints_calls() {
    let (mut r, h) = radio();
    // to the DMR zone first (a control command), then watch the same radio
    let o = run_on(
        Borrowed(&mut r),
        &["zone", "--name", "Digital"],
        "",
        (false, false),
    );
    assert_eq!(o.code, 0, "{}", o.err);
    let n = frames(&h).len();
    h.inject_call(1_234_567, 91, 2500);
    let o = run_on(
        WallClock::new(&mut r, &h),
        &["watch", "--for", "4"],
        "",
        (false, false),
    );
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(o.out.contains("src=1234567"), "{}", o.out);
    assert!(o.out.contains("dst=91"), "{}", o.out);
    assert!(o.out.contains("group"), "{}", o.out);
    // watching sends no control frame and does not touch the fence
    assert!(
        frames(&h)[n..]
            .iter()
            .all(|x| !is_control(x) && !is_fence_block(x))
    );

    // a call too short to show in `call.*` (published in whole seconds) is still printed, from `last.*`
    let mut w = WallClock::new(&mut r, &h);
    w.call_at_poll = Some((2, 7_654_321, 91, 600));
    let o = run_on(w, &["watch", "--for", "3", "--json"], "", (false, false));
    assert_eq!(o.code, 0, "{}", o.err);
    let line = o
        .out
        .lines()
        .next()
        .unwrap_or_else(|| panic!("a call: {}", o.err));
    let v: serde_json::Value = serde_json::from_str(line).unwrap();
    assert_eq!(v["src"], 7_654_321);
    assert_eq!(v["group"], true);
    assert!(
        v["ms"].is_null(),
        "no duration for a call seen only once it ended: {v}"
    );
}

/// The sim's clock moves only when told: this moves it by the real time between requests, so a call injected
/// now runs while `watch` polls in real time.
struct WallClock<'a> {
    inner: &'a mut SimRadio,
    h: SimHandle,
    at: std::time::Instant,
    /// Before the nth `dmr_call` read, another station calls: (n, src, dst, ms).
    call_at_poll: Option<(u32, u32, u32, u32)>,
    /// Before the nth `dmr_call` read, the radio restarts.
    restart_at_poll: Option<u32>,
    polls: u32,
}

impl<'a> WallClock<'a> {
    fn new(inner: &'a mut SimRadio, h: &SimHandle) -> Self {
        Self {
            inner,
            h: h.clone(),
            at: std::time::Instant::now(),
            call_at_poll: None,
            restart_at_poll: None,
            polls: 0,
        }
    }
}

impl Transport for WallClock<'_> {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        let ms = self.at.elapsed().as_millis() as u32;
        self.at = std::time::Instant::now();
        self.h.advance(ms);
        if b.len() > 7 && b[2] == 0x09 && b[6] == view::SECTION_DMR_CALL {
            self.polls += 1;
            if let Some((n, src, dst, ms)) = self.call_at_poll
                && n == self.polls
            {
                self.h.inject_call(src, dst, ms);
            }
            if self.restart_at_poll == Some(self.polls) {
                self.h.restart();
            }
        }
        self.inner.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}

/// A second command on the same simulated radio.
struct Borrowed<'a>(&'a mut SimRadio);

impl Transport for Borrowed<'_> {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.0.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.0.read(buf, timeout)
    }
}

/// Faults keyed on the RADIO op 2 (zone position) requests the radio sees, counted from 1.
#[derive(Default)]
struct Faults {
    /// From the nth op 2 on, the request is lost on the line (never reaches the radio, so no reply).
    drop_op2_from: Option<u32>,
    /// Once the nth op 2 has gone, the radio restarts before the next view read (once).
    restart_after_op2: Option<u32>,
    /// Once the nth op 2 has gone, the radio restarts before the next view read, and again before the view read
    /// after every fence frame: the fence can no longer be confirmed.
    hostile_after_op2: Option<u32>,
}

struct Faulty {
    inner: SimRadio,
    h: SimHandle,
    f: Faults,
    op2s: u32,
    restart_next_view: bool,
    hostile: bool,
    /// Lose the next view request (armed from the test).
    drop_view: Rc<Cell<bool>>,
}

impl Faulty {
    fn new(f: Faults) -> (Self, SimHandle, Rc<Cell<bool>>) {
        let (inner, h) = radio();
        let drop_view = Rc::new(Cell::new(false));
        (
            Self {
                inner,
                h: h.clone(),
                f,
                op2s: 0,
                restart_next_view: false,
                hostile: false,
                drop_view: drop_view.clone(),
            },
            h,
            drop_view,
        )
    }
}

impl Transport for Faulty {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        let radio = b.len() > 6 && b[2] == RADIO;
        let get_view = b.len() > 6 && b[2] == 0x09;
        if radio && b[6] == 2 {
            self.op2s += 1;
            if self.f.restart_after_op2 == Some(self.op2s) {
                self.restart_next_view = true;
            }
            if self.f.hostile_after_op2 == Some(self.op2s) {
                self.hostile = true;
                self.restart_next_view = true;
            }
            if self.f.drop_op2_from.is_some_and(|n| self.op2s >= n) {
                return Ok(());
            }
        }
        if radio && b[6] == 35 && self.hostile {
            self.restart_next_view = true;
        }
        if get_view {
            if self.drop_view.replace(false) {
                return Ok(());
            }
            if std::mem::take(&mut self.restart_next_view) {
                self.h.restart();
            }
        }
        self.inner.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}

#[test]
fn restart_during_the_last_command_is_caught_at_the_end() {
    let (t, h, _) = Faulty::new(Faults {
        restart_after_op2: Some(1),
        ..Faults::default()
    });
    let o = run_on(t, &["channel", "1"], "", (false, false));
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(h.fence().block, "set again after the restart");
    assert!(o.err.contains("TX fence was set again"), "{}", o.err);
    assert!(o.err.contains("restarted"), "the reason: {}", o.err);
    assert!(o.err.contains("TX fence left blocking"), "{}", o.err);
}

#[test]
fn fence_lost_at_the_end_is_not_reported_as_blocking() {
    let (t, h, _) = Faulty::new(Faults {
        hostile_after_op2: Some(1),
        ..Faults::default()
    });
    let o = run_on(t, &["channel", "1"], "", (false, false));
    assert_eq!(
        o.code, 8,
        "the command succeeded, the fence was not confirmed after: {}",
        o.err
    );
    assert!(
        o.out.contains("Simplex 1"),
        "its own outcome first: {}",
        o.out
    );
    assert!(!h.fence().block);
    assert!(o.err.contains("TX fence state unknown"), "{}", o.err);
    assert!(!o.err.contains("TX fence left blocking"), "{}", o.err);
}

#[test]
fn a_walk_failing_partway_says_where_the_radio_is() {
    // the third position request and everything after it is lost: the search stops on position 3, and the way
    // back is lost too
    let (t, h, _) = Faulty::new(Faults {
        drop_op2_from: Some(3),
        ..Faults::default()
    });
    let o = run_on(t, &["channel", "--name", "No Such"], "", (false, false));
    assert_eq!(o.code, 6, "{}", o.err);
    assert_eq!(h.channel(), 3);
    assert!(o.err.contains("not back where it started"), "{}", o.err);
    assert!(o.err.contains("DCS Normal"), "the position now: {}", o.err);
    assert!(o.err.contains("Simplex 1"), "where it started: {}", o.err);
    assert!(h.fence().block);
    assert!(o.err.contains("TX fence left blocking"), "{}", o.err);
}

#[test]
fn a_fence_lost_partway_through_a_walk_says_requests_were_sent() {
    let (t, h, _) = Faulty::new(Faults {
        hostile_after_op2: Some(2),
        ..Faults::default()
    });
    let o = run_on(t, &["channel", "--name", "No Such"], "", (false, false));
    assert_eq!(o.code, 8, "{}", o.err);
    assert!(
        o.err
            .contains("this request was not sent; earlier requests in this command were"),
        "{}",
        o.err
    );
    assert!(
        !o.err.contains("; no control command was sent"),
        "requests were sent before the fence was lost: {}",
        o.err
    );
    assert!(o.err.contains("search stopped partway"), "{}", o.err);
    assert!(o.err.contains("TX fence state unknown"), "{}", o.err);
    let f = frames(&h);
    assert_eq!(
        f.iter().filter(|x| x.0 == RADIO && x.1[0] == 2).count(),
        2,
        "no request after the fence was lost"
    );
}

#[test]
fn a_fence_lost_on_the_second_request_says_the_first_was_sent() {
    // exactly one request has gone out when the fence is lost
    let (t, h, _) = Faulty::new(Faults {
        hostile_after_op2: Some(1),
        ..Faults::default()
    });
    let o = run_on(t, &["channel", "--name", "No Such"], "", (false, false));
    assert_eq!(o.code, 8, "{}", o.err);
    assert_eq!(
        frames(&h)
            .iter()
            .filter(|x| x.0 == RADIO && x.1[0] == 2)
            .count(),
        1
    );
    assert!(
        o.err
            .contains("this request was not sent; earlier requests in this command were"),
        "{}",
        o.err
    );
    assert!(!o.err.contains("no control command was sent"), "{}", o.err);
}

#[test]
fn a_reblock_after_a_failed_view_read_gives_that_reason() {
    let (t, h, drop_view) = Faulty::new(Faults::default());
    let mut s = ControlSession::open(
        ReadOnlyGuard::new(t),
        &Timing::default(),
        &rf_tui::compat::embedded_list(),
        T,
    )
    .unwrap();
    drop_view.set(true);
    s.ensure_fence().unwrap();
    assert_eq!(s.reblocks(), 1);
    let why = &s.reblock_reasons()[0];
    assert!(why.contains("reading the core view"), "{why}");
    assert!(!why.contains("restart"), "{why}");
    assert!(h.fence().block);
}

#[test]
fn watch_reports_a_restart() {
    let (mut r, h) = radio();
    let o = run_on(Borrowed(&mut r), &["channel", "2"], "", (false, false));
    assert_eq!(o.code, 0, "{}", o.err);
    h.advance(5000);
    let mut w = WallClock::new(&mut r, &h);
    w.restart_at_poll = Some(3);
    let o = run_on(w, &["watch", "--for", "2"], "", (false, false));
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(o.out.contains("radio restarted"), "{}", o.out);
    assert!(o.out.contains("s into the watch"), "{}", o.out);
    assert!(o.out.contains("TX fence now: off"), "{}", o.out);
}

// ---- the typed word must not arrive before a person could have read the prompt ----

/// A line already waiting when the prompt is shown (a pasted block: the command, then `transmit`) is not a
/// confirmation: an answer that arrives under a second after the prompt is refused.
#[test]
fn typed_ahead_answer_is_refused() {
    let mut out = Vec::new();
    let r = typed_confirmation(
        "transmit",
        &mut Tty::new(Cursor::new(b"transmit\n".to_vec()), true),
        &mut Tty::new(&mut out, true),
    );
    assert!(r.is_err(), "an answer with no delay was accepted: {r:?}");
}

/// The same through `tx-fence off`: exit 5, nothing lifted.
#[test]
fn tx_fence_off_typed_ahead_exits_5_fence_kept() {
    let (mut r, h) = radio();
    let o = run_on(Borrowed(&mut r), &["channel", "2"], "", (false, false));
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(h.fence().block);
    let n = frames(&h).len();
    ANSWER_AFTER.with(|a| a.set(None));
    let o = run_on(
        Borrowed(&mut r),
        &["tx-fence", "off"],
        "transmit\n",
        (true, true),
    );
    assert_eq!(o.code, 5, "{}\n{}", o.out, o.err);
    assert!(h.fence().block, "still blocking");
    assert!(
        frames(&h)[n..]
            .iter()
            .all(|x| !is_control(x) && !is_fence_block(x))
    );
}

/// The timing rule, at its edge: under a second refused, a second or more accepted.
#[test]
fn answer_after_the_delay_is_accepted() {
    let at = |ms: u64| {
        let mut out = Vec::new();
        typed_confirmation(
            "transmit",
            &mut Tty::new(Cursor::new(b"transmit\n".to_vec()), true)
                .answered_after(Duration::from_millis(ms)),
            &mut Tty::new(&mut out, true),
        )
    };
    assert!(matches!(at(0), Err(ConfirmError::TooSoon(_))));
    assert!(matches!(at(999), Err(ConfirmError::TooSoon(_))));
    assert!(at(1000).is_ok());
    assert!(at(4000).is_ok());
    assert_eq!(rf_tui::confirm::MIN_ANSWER, Duration::from_secs(1));
}

static DISCARDED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn mark_discarded() {
    DISCARDED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// A reader that records whether the discard had run when it was first read.
struct Checked {
    inner: Cursor<Vec<u8>>,
    discarded_first: Option<bool>,
}

impl std::io::Read for Checked {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        std::io::Read::read(&mut self.inner, b)
    }
}

impl BufRead for Checked {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        self.discarded_first
            .get_or_insert_with(|| DISCARDED.load(std::sync::atomic::Ordering::SeqCst) == 1);
        self.inner.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        self.inner.consume(n)
    }
}

/// What was typed ahead is discarded after the prompt is shown and before the answer is read (the real stdin's
/// discard is `tcflush` / `FlushConsoleInputBuffer`; here a hook that counts), through `as_dyn` as the commands
/// hold it.
#[test]
fn pending_input_is_discarded_before_the_answer_is_read() {
    let mut out = Vec::new();
    let mut t = Tty::new(
        Checked {
            inner: Cursor::new(b"transmit\n".to_vec()),
            discarded_first: None,
        },
        true,
    )
    .discarding(mark_discarded)
    .answered_after(Duration::from_secs(2));
    assert_eq!(DISCARDED.load(std::sync::atomic::Ordering::SeqCst), 0);
    let r = typed_confirmation("transmit", &mut t.as_dyn(), &mut Tty::new(&mut out, true));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(DISCARDED.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(t.get_mut().discarded_first, Some(true));
    assert!(String::from_utf8(out).unwrap().contains("Type `transmit`"));
}

/// Rung D records what the build can do: `live status` prints the test tone (DMR in VERSION `features=`), voice
/// capture (`vcap.built`) and the firmware's git / release, in text and in `--json`; reads only.
#[test]
fn status_shows_the_build_features() {
    let (mut r, h) = radio();
    for (tone, vcap) in [(true, false), (false, true)] {
        h.set_features(tone, vcap);
        let n = frames(&h).len();
        let o = run_on(Borrowed(&mut r), &["status"], "", (false, false));
        assert_eq!(o.code, 0, "{}", o.err);
        let yes = |b: bool| if b { "yes" } else { "no" };
        let want = format!(
            "features: test tone {} (DMR in VERSION features), voice capture {} (vcap.built)",
            yes(tone),
            yes(vcap)
        );
        assert!(o.out.contains(&want), "{want}\n{}", o.out);
        assert!(o.out.contains("firmware: git "), "{}", o.out);
        let o = run_on(Borrowed(&mut r), &["status", "--json"], "", (false, false));
        assert_eq!(o.code, 0, "{}", o.err);
        let v: serde_json::Value = serde_json::from_str(o.out.trim()).unwrap();
        assert_eq!(v["features"]["test_tone"], tone);
        assert_eq!(v["features"]["voice_capture"], vcap);
        assert!(v["firmware"]["git"].is_string(), "{v}");
        assert!(
            frames(&h)[n..]
                .iter()
                .all(|x| !is_control(x) && !is_fence_block(x)),
            "status only reads"
        );
    }
}

// ---- dual watch / scan: control refused, status shows it ----

/// Starts a scan behind the tool's back, as a hand on the keypad would (RADIO op 20: 1 zone, 3 dual watch).
fn start_scan(r: &mut SimRadio, cmd: u8) {
    let f = encode(RADIO, 0x21, &[20, cmd, 0, 0]).unwrap();
    r.write_all(&f).unwrap();
    let mut buf = [0u8; 64];
    let _ = r.read(&mut buf, Duration::from_millis(50));
}

/// Every control command, refused with nothing sent while the radio scans.
fn assert_all_refused(cmd: u8, needle: &str) {
    let cases: &[&[&str]] = &[
        &["zone", "2"],
        &["zone", "--name", "Digital"],
        &["channel", "2"],
        &["vfo", "145.500"],
        &["mode", "fm"],
        &["power", "low"],
        &["key", "up"],
        &["tone", "both", "off"],
    ];
    for args in cases {
        let (mut r, h) = radio();
        start_scan(&mut r, cmd);
        let n = frames(&h).len();
        let o = run(r, args);
        assert_eq!(o.code, 3, "{args:?}: {}", o.err);
        assert!(o.err.contains(needle), "{args:?}: {}", o.err);
        assert!(o.err.contains("nothing was sent"), "{args:?}: {}", o.err);
        let f = frames(&h);
        assert!(
            f[n..].iter().all(|x| !is_control(x) && !is_fence_block(x)),
            "{args:?}: {:?}",
            &f[n..]
        );
    }
}

#[test]
fn control_refused_with_dual_watch_on() {
    assert_all_refused(3, "dual watch is on (A ");
}

#[test]
fn control_refused_with_zone_scan_running() {
    assert_all_refused(1, "a zone scan is running");
}

#[test]
fn status_shows_dual_watch_and_still_works() {
    let (mut r, _h) = radio();
    start_scan(&mut r, 3);
    let o = run(r, &["status"]);
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(o.out.contains("scan:     dual (A 0:0, B vfo)"), "{}", o.out);
    let (mut r, _h) = radio();
    start_scan(&mut r, 3);
    let o = run(r, &["status", "--json"]);
    let v: serde_json::Value = serde_json::from_str(o.out.trim()).unwrap();
    assert_eq!(v["scan"]["state"], "dual", "{}", o.out);
    assert_eq!(v["scan"]["dual"]["a"], "0:0", "{}", o.out);
    assert_eq!(v["scan"]["dual"]["b"], "vfo", "{}", o.out);
}

#[test]
fn status_shows_scan_off() {
    let (r, _h) = radio();
    let o = run(r, &["status"]);
    assert!(o.out.contains("scan:     off"), "{}", o.out);
    let (r, _h) = radio();
    let o = run(r, &["status", "--json"]);
    let v: serde_json::Value = serde_json::from_str(o.out.trim()).unwrap();
    assert_eq!(v["scan"]["state"], "off", "{}", o.out);
}

#[test]
fn watch_and_fence_status_work_during_dual_watch() {
    let (mut r, _h) = radio();
    start_scan(&mut r, 3);
    let o = run(r, &["tx-fence", "status"]);
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    let (mut r, _h) = radio();
    start_scan(&mut r, 3);
    let o = run(r, &["watch", "--for", "1"]);
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
}

#[test]
fn dual_watch_refused_even_when_scan_is_not_built() {
    let (mut r, h) = radio();
    start_scan(&mut r, 3);
    h.set_scan_unbuilt(true);
    let n = frames(&h).len();
    let o = run(r, &["channel", "2"]);
    assert_eq!(o.code, 3, "{}", o.err);
    assert!(o.err.contains("dual watch is on (A "), "{}", o.err);
    assert!(frames(&h)[n..].iter().all(|x| !is_control(x)));
}

/// Spec 8.2: a radio whose family cannot be told (here both families' feature tokens) gets no live control: refused at
/// identify, nothing but the identify probes sent.
#[test]
fn unknown_family_refuses_live_control() {
    let mut c = SimConfig::firmware_dm32().with_codeplug(CORPUS);
    c.version_text = c.version_text.replace("features=", "features=BT_PTT,");
    for args in [&["key", "up"][..], &["status"], &["channel", "1"]] {
        let r = SimRadio::new(c.clone());
        let h = r.handle();
        let o = run(r, args);
        assert_eq!(o.code, 3, "{args:?}: {}{}", o.out, o.err);
        assert!(
            o.err.contains("cannot tell whether the radio's firmware"),
            "{args:?}: {}",
            o.err
        );
        let f = frames(&h);
        assert!(f.iter().all(|x| !is_control(x)), "no control frame");
        assert!(!f.iter().any(is_fence_block), "no fence frame either");
        assert_eq!(h.channel(), 1);
    }
}

// ---- tone: RADIO op 10, the TX / RX sub-audio tone (temporary), read back from the channel view ----

/// The RADIO op 10 payloads written to the sim.
fn tone_ops(h: &SimHandle) -> Vec<Vec<u8>> {
    frames(h)
        .into_iter()
        .filter(|f| f.0 == RADIO && f.1.first() == Some(&10))
        .map(|f| f.1)
        .collect()
}

#[test]
fn tone_refusals_exit_2_with_nothing_sent() {
    let cases: &[&[&str]] = &[
        &["tone", "tx", "88.6"],  // not a standard CTCSS tone
        &["tone", "tx", "88"],    // 88.0: not standard either
        &["tone", "tx", "88.55"], // one decimal
        &["tone", "tx", "260.0"], // the radio takes it, the standard list does not
        &["tone", "tx", "x"],
        &["tone", "both", "dcs", "024"], // not a standard DCS code
        &["tone", "both", "dcs", "028"], // not octal
        &["tone", "both", "dcs"],        // no code
        &["tone", "tx", "88.5", "023"],  // a code after a CTCSS tone
        &["tone", "tx", "off", "023"],
        &["tone", "tx", "off", "--inverted"],
        &["tone", "tx", "88.5", "--inverted"],
    ];
    for args in cases {
        let (r, h) = radio();
        let o = run(r, args);
        assert_eq!(o.code, 2, "{args:?}: {}{}", o.out, o.err);
        assert!(o.err.contains("nothing was sent"), "{args:?}: {}", o.err);
        assert!(frames(&h).is_empty(), "{args:?}: the port is not even used");
    }
    // `which` and the tone are required, and `which` is tx, rx or both: clap's usage error, exit 2
    for args in [
        &["live", "tone", "left", "88.5", "--port", "sim"][..],
        &["live", "tone", "tx", "--port", "sim"],
    ] {
        let e = Cli::try_parse_from(args).err().expect("a usage error");
        assert_eq!(e.exit_code(), 2, "{args:?}");
    }
}

#[test]
fn tone_bytes_on_the_wire_and_confirmed_in_the_view() {
    let cases: &[(&[&str], [u8; 5], &str)] = &[
        (
            &["tone", "tx", "88.5"],
            [10, 1, 1, 0x75, 0x03],
            "RX tone none, TX tone CTCSS 88.5 Hz",
        ),
        (
            &["tone", "rx", "67.0"],
            [10, 2, 1, 0x9E, 0x02],
            "RX tone CTCSS 67.0 Hz, TX tone none",
        ),
        (
            &["tone", "both", "dcs", "023"],
            [10, 3, 2, 19, 0],
            "RX tone DCS 023N, TX tone DCS 023N",
        ),
        (
            &["tone", "rx", "dcs", "754", "--inverted"],
            [10, 2, 3, 0xEC, 0x01],
            "RX tone DCS 754I, TX tone none",
        ),
        (
            &["tone", "both", "dcs", "23"],
            [10, 3, 2, 19, 0],
            "RX tone DCS 023N, TX tone DCS 023N",
        ),
    ];
    for (args, bytes, said) in cases {
        let (r, h) = radio();
        let o = run(r, args);
        assert_eq!(o.code, 0, "{args:?}: {}", o.err);
        assert_eq!(tone_ops(&h), vec![bytes.to_vec()], "{args:?}");
        assert!(o.out.contains(said), "{args:?}: {}", o.out);
        assert!(o.out.contains("temporary"), "{args:?}: {}", o.out);
    }
}

#[test]
fn tone_off_on_a_toned_channel() {
    let (mut r, h) = radio();
    // channel 2 "CTCSS Rpt": 88.5 Hz both ways
    let f = encode(RADIO, 0x21, &[2, 1, 0]).unwrap();
    r.write_all(&f).unwrap();
    let mut buf = [0u8; 64];
    let _ = r.read(&mut buf, Duration::from_millis(50));
    h.advance(25);
    let o = run_on(
        Borrowed(&mut r),
        &["tone", "both", "off"],
        "",
        (false, false),
    );
    assert_eq!(o.code, 0, "{}", o.err);
    assert_eq!(tone_ops(&h), vec![vec![10, 3, 0, 0, 0]]);
    assert!(o.out.contains("RX tone none, TX tone none"), "{}", o.out);
    let c = view::read_channel(&mut r, T).unwrap();
    assert_eq!(
        (c.name.as_str(), c.rx_tone, c.tx_tone),
        ("CTCSS Rpt", Tone::None, Tone::None)
    );
}

#[test]
fn tone_confirmed_upstream() {
    let (r, h) = radio_upstream();
    let o = run(r, &["tone", "both", "100.0"]);
    assert_eq!(o.code, 0, "{}", o.err);
    assert_eq!(tone_ops(&h), vec![vec![10, 3, 1, 0xE8, 0x03]]);
    assert!(
        o.out
            .contains("RX tone CTCSS 100.0 Hz, TX tone CTCSS 100.0 Hz"),
        "{}",
        o.out
    );
    assert!(h.fence().block);
}

#[test]
fn tone_fence_blocking_before_and_after() {
    let (r, h) = radio();
    let o = run(r, &["tone", "tx", "88.5"]);
    assert_eq!(o.code, 0, "{}", o.err);
    let f = frames(&h);
    let block = f.iter().position(is_fence_block).expect("fence sent");
    let tone = f
        .iter()
        .position(|x| x.0 == RADIO && x.1[0] == 10)
        .expect("tone sent");
    assert!(block < tone, "the fence first");
    assert!(
        f[..tone].iter().filter(|x| is_control(x)).count() == 0,
        "no other control frame before it"
    );
    // the core view (the fence) read between the block and the tone, and again after it
    assert!(
        f[block..tone]
            .iter()
            .any(|x| x.0 == 0x09 && x.1 == [view::SECTION_CORE])
    );
    assert!(
        f[tone..]
            .iter()
            .any(|x| x.0 == 0x09 && x.1 == [view::SECTION_CORE])
    );
    assert!(
        f.iter()
            .all(|x| !(x.0 == RADIO && x.1[0] == 35 && x.1[1] == 0)),
        "never lifted"
    );
    assert!(h.fence().block, "still blocking after the command");
    assert!(o.err.contains("TX fence left blocking"), "{}", o.err);
}

#[test]
fn tone_refused_outside_fm_with_nothing_sent() {
    let (mut r, h) = radio();
    // zone 1 "Digital": DMR
    let f = encode(RADIO, 0x21, &[3, 1, 0]).unwrap();
    r.write_all(&f).unwrap();
    let mut buf = [0u8; 64];
    let _ = r.read(&mut buf, Duration::from_millis(50));
    h.advance(25);
    let n = frames(&h).len();
    let o = run_on(
        Borrowed(&mut r),
        &["tone", "both", "88.5"],
        "",
        (false, false),
    );
    assert_eq!(o.code, 3, "{}", o.err);
    assert!(o.err.contains("FM"), "{}", o.err);
    assert!(o.err.contains("nothing was sent"), "{}", o.err);
    assert!(
        frames(&h)[n..]
            .iter()
            .all(|x| !is_control(x) && !is_fence_block(x))
    );
}

/// The radio takes op 10 but applies another tone (its payload's value changed on the way to it).
struct OtherTone {
    inner: SimRadio,
}

impl Transport for OtherTone {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        if b.len() > 11 && b[2] == RADIO && b[6] == 10 {
            let mut p = b[6..11].to_vec();
            p[3..5].copy_from_slice(&1000u16.to_le_bytes());
            return self.inner.write_all(&encode(RADIO, b[3], &p).unwrap());
        }
        self.inner.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}

#[test]
fn tone_not_seen_exits_6() {
    let (r, h) = radio();
    let o = run_on(
        OtherTone { inner: r },
        &["tone", "both", "88.5"],
        "",
        (false, false),
    );
    assert_eq!(o.code, 6, "{}{}", o.out, o.err);
    assert!(o.err.contains("does not show"), "{}", o.err);
    assert!(o.err.contains("CTCSS 100.0 Hz"), "what it shows: {}", o.err);
    assert!(h.fence().block);
    assert!(o.err.contains("TX fence left blocking"), "{}", o.err);
}

#[test]
fn status_shows_the_tones() {
    let (mut r, h) = radio();
    let f = encode(RADIO, 0x21, &[2, 2, 0]).unwrap();
    r.write_all(&f).unwrap();
    let mut buf = [0u8; 64];
    let _ = r.read(&mut buf, Duration::from_millis(50));
    h.advance(25);
    let o = run_on(Borrowed(&mut r), &["status"], "", (false, false));
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(
        o.out.contains("tones:    RX DCS 023N, TX DCS 023N"),
        "{}",
        o.out
    );
    let o = run_on(Borrowed(&mut r), &["status", "--json"], "", (false, false));
    let v: serde_json::Value = serde_json::from_str(o.out.trim()).unwrap();
    assert_eq!(v["tones"]["rx"]["kind"], "dcs", "{}", o.out);
    assert_eq!(v["tones"]["rx"]["code"], "023", "{}", o.out);
    assert_eq!(v["tones"]["rx"]["inverted"], false, "{}", o.out);
    assert!(
        v.get("tones_error").is_none(),
        "no error key at the top: {}",
        o.out
    );
    assert!(v["tones"].get("error").is_none(), "{}", o.out);
    let (r, _h) = radio_upstream();
    let o = run(r, &["status", "--json"]);
    let v: serde_json::Value = serde_json::from_str(o.out.trim()).unwrap();
    assert_eq!(v["tones"]["tx"]["kind"], "none", "{}", o.out);
}

#[test]
fn status_json_ctcss_tone() {
    let (mut r, h) = radio();
    let f = encode(RADIO, 0x21, &[2, 1, 0]).unwrap();
    r.write_all(&f).unwrap();
    let mut buf = [0u8; 64];
    let _ = r.read(&mut buf, Duration::from_millis(50));
    h.advance(25);
    let o = run_on(Borrowed(&mut r), &["status", "--json"], "", (false, false));
    let v: serde_json::Value = serde_json::from_str(o.out.trim()).unwrap();
    assert_eq!(v["tones"]["tx"]["kind"], "ctcss", "{}", o.out);
    assert_eq!(v["tones"]["tx"]["hz"], 88.5, "{}", o.out);
    let o = run_on(Borrowed(&mut r), &["status"], "", (false, false));
    assert!(
        o.out
            .contains("tones:    RX CTCSS 88.5 Hz, TX CTCSS 88.5 Hz"),
        "{}",
        o.out
    );
}

fn tone_of(args: &[&str]) -> Result<Tone, String> {
    match parse(args) {
        LiveCmd::Tone(a) => rf_tui::live_cmd::parse_tone_args(&a),
        _ => unreachable!(),
    }
}

#[test]
fn tone_parser_forms() {
    let d023 = Tone::Dcs {
        code: 0o023,
        inverted: false,
    };
    assert_eq!(tone_of(&["tone", "tx", "OFF"]), Ok(Tone::None));
    assert_eq!(tone_of(&["tone", "tx", "DCS", "023"]), Ok(d023));
    assert_eq!(tone_of(&["tone", "tx", "dcs", "23"]), Ok(d023));
    assert_eq!(
        tone_of(&["tone", "tx", "dcs", "0023"]),
        Ok(d023),
        "leading zeros"
    );
    assert_eq!(
        tone_of(&["tone", "tx", "88.50"]),
        Ok(Tone::Ctcss(885)),
        "trailing zeros"
    );
    assert_eq!(tone_of(&["tone", "tx", "067.0"]), Ok(Tone::Ctcss(670)));
    assert_eq!(tone_of(&["tone", "tx", "0088.5"]), Ok(Tone::Ctcss(885)));
    assert_eq!(
        tone_of(&["tone", "tx", "100"]),
        Ok(Tone::Ctcss(1000)),
        "a whole number of Hz"
    );
    let e = tone_of(&["tone", "tx", "88"]).unwrap_err();
    assert!(e.contains("did you mean 88.5"), "{e}");
    let e = tone_of(&["tone", "tx", "88.55"]).unwrap_err();
    assert!(e.contains("at most one decimal"), "{e}");
    let e = tone_of(&["tone", "tx", "dcs", "024"]).unwrap_err();
    assert!(e.contains("octal digits"), "{e}");
    assert!(
        !e.contains("three octal digits"),
        "the rule is not three digits: {e}"
    );
    assert!(e.contains("did you mean 023 or 025"), "{e}");
}

#[test]
fn tone_note_says_where_the_tone_lives() {
    use rf_tui::live_cmd::tone_note;
    assert_eq!(tone_note(false, "P"), "(temporary on a channel)");
    let v = tone_note(true, "/dev/x");
    assert!(v.contains("saved with the VFO"), "{v}");
    assert!(v.contains("a restart included"), "{v}");
    assert!(v.contains("rf-tui live tone --port /dev/x both off"), "{v}");
    assert!(!v.contains("temporary"), "{v}");
}

#[test]
fn tone_already_set_sends_nothing() {
    let (mut r, h) = radio();
    // channel 2 "CTCSS Rpt": 88.5 Hz both ways
    let f = encode(RADIO, 0x21, &[2, 1, 0]).unwrap();
    r.write_all(&f).unwrap();
    let mut buf = [0u8; 64];
    let _ = r.read(&mut buf, Duration::from_millis(50));
    h.advance(25);
    let o = run_on(
        Borrowed(&mut r),
        &["tone", "both", "88.5"],
        "",
        (false, false),
    );
    assert_eq!(o.code, 0, "{}", o.err);
    assert!(
        o.out
            .contains("RX tone CTCSS 88.5 Hz, TX tone CTCSS 88.5 Hz (already set)"),
        "{}",
        o.out
    );
    assert!(tone_ops(&h).is_empty(), "no op 10: {:?}", tone_ops(&h));
    assert!(h.fence().block);
    // one side matching is not enough
    let o = run_on(
        Borrowed(&mut r),
        &["tone", "tx", "100.0"],
        "",
        (false, false),
    );
    assert_eq!(o.code, 0, "{}", o.err);
    assert_eq!(tone_ops(&h).len(), 1);
}

#[test]
fn tone_refused_during_talkaround_or_reverse() {
    use rf_tui::live_cmd::split_refusal;
    let core =
        |extra: &str| view::parse_section(&format!("section=core\nstate=idle\n{extra}")).unwrap();
    // no `split` key: a build without talkaround / reverse (the fork's)
    assert_eq!(split_refusal(&core("")), None);
    assert_eq!(split_refusal(&core("split=0\n")), None);
    let w = split_refusal(&core("split=1\n")).expect("talkaround refused");
    assert!(w.contains("talkaround"), "{w}");
    assert!(
        split_refusal(&core("split=2\n"))
            .expect("reverse refused")
            .contains("reverse")
    );
    assert!(
        split_refusal(&core("split=x\n")).is_some(),
        "a garbled value is not taken as off"
    );
}

#[test]
fn tone_line_keeps_the_note_when_already_set() {
    use rf_tui::live_cmd::{tone_line, tone_note};
    let t = (Tone::Ctcss(885), Tone::Ctcss(885));
    let vfo = tone_note(true, "P");
    let l = tone_line(t, true, &vfo);
    assert!(
        l.starts_with("RX tone CTCSS 88.5 Hz, TX tone CTCSS 88.5 Hz (already set)"),
        "{l}"
    );
    assert!(
        l.contains("saved with the VFO"),
        "the VFO note on a re-run: {l}"
    );
    let l = tone_line(t, false, &tone_note(false, "P"));
    assert_eq!(
        l,
        "RX tone CTCSS 88.5 Hz, TX tone CTCSS 88.5 Hz (temporary on a channel)"
    );
}
