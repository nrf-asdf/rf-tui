//! `rf-tui test <name>`: named on-air tests, each run through the frame in [`crate::onair`] (spec 5.4), and the
//! hidden `live probe-refused-ptt` (rung F), which goes through the same frame and never lifts the fence.
//!
//! Before the port is opened, stdin and stdout must both be terminals (the operator will be asked to type
//! `transmit`): a pipe or a script is refused with nothing sent. The one exception is `test key --transmit`, the
//! confirmation on the command line ([`crate::key`]).

use std::io::Write;
use std::time::Duration;

use clap::{Args, Subcommand};
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::Timing;
use dm32_proto::serial::{OpenError, open_readonly};
use dm32_proto::transport::Transport;
use dm32_proto::view;

use crate::confirm::{self, ConfirmError, Tty};
use crate::control::{ControlSession, Identified, SessionError, identify_live};
use crate::live_cmd::{FENCE_LEFT, FENCE_UNKNOWN, LiveEnv, fence_text, session_exit};
use crate::onair::{
    self, Audio, EXIT_ABORTED, EXIT_FAIL, EXIT_FENCE, EXIT_PASS, EXIT_REFUSED, Evidence,
    OnAirError, OperatorOk, Place, PlanFence, TxPlan, key_up, run_onair,
};

pub const TEST_EXIT_CODES: &str = "\
Exit codes:
  0  pass: the radio's own evidence shows the test passed
  3  refused before anything was transmitted: the port, identify, stdin or stdout not a terminal (key --transmit
     needs none), a channel that
     does not exist or is not DMR (parrot) or is receive-only, traffic of the radio's own pending or a beacon or
     registration due during the test, the power not settable to the lowest level, --compare without voice capture
     and the test tone, a mode other than FM or DMR or talkaround / reverse on (key), --tone in FM or without the
     test tone in the build (key), --burst in DMR or without the tone burst in the build (key), the radio moved after the plan was shown and before the fence was lifted
     (key; moved after the lift: no PTT, exit 10),
     or Ctrl-C after the word but before the fence was lifted
  5  the typed answer was not `transmit`: nothing was transmitted
  8  the TX fence could not be confirmed blocking at the end (or at the start): it may be off. The program checks
     once more before it exits and says whether it is now confirmed blocking. Check it with
     `rf-tui live tx-fence status`, or power-cycle the radio
  9  fail: the test transmitted, and the radio's evidence does not show a pass (the output says what was and was
     not heard; for key: the radio not seen transmitting during the hold, or a keying the TX fence refused, or with
     --burst the tone never seen on)
 10  an error during the test, after the TX fence was lifted (a transport error, Ctrl-C, a fault): PTT was released
     and the fence re-blocked and confirmed (the output says each step); also when the test tone could not be
     turned off (the radio is left on it; not --burst's 1750 Hz tone, which PTT up ends: a failed burst off
     is reported, not exit 10)

Ctrl-C, SIGTERM and SIGHUP during a test release PTT and re-block the fence before the program stops. A kill it
cannot catch (SIGKILL, power loss, on Windows closing the console window) or a pulled cable leaves the radio's own
PTT time-out (the hold + 300 ms) to end the keying, the fence open on the test frequency until a power cycle or a
later `live` command, and the DMR test tone (RAM only) selected until a power cycle.

You type `transmit` at a terminal for every test: stdin and stdout must both be terminals, and there is no --yes
and no environment variable. That guards against accidents (a script, a pipe, a pasted command), not against a
determined caller, who can run anything under a pseudo-terminal. Run a test only when you, the licensed operator,
direct it. The TX fence is blocking again when the test ends.

The one exception: `test key --transmit` puts the confirmation on the command line, so a bench script can key the
radio into a dummy load. It REMOVES the operator-at-a-terminal guard: no terminal, no prompt, and whatever runs the
command transmits. Use it only on a bench into a dummy load; you, the licensed operator, stay responsible for every
transmission it makes. Nothing else changes: the plan is printed (and says it was confirmed by --transmit), the
lowest power, the fence open to the one TX frequency, every check before PTT, the release and re-block. Parrot and
every other test keep the typed word.

Every `test key` run that reaches the plan, typed or --transmit, appends one JSON line to
<data dir>/transmit-log.jsonl: UTC time, port, TX and RX Hz, mode, power, seconds, how it was confirmed (typed,
flag, declined), the exit code, how long transmitting was seen, the audio (mic, test tone, burst 1750 Hz), whether PTT
down was sent and when it went down and up, and the --tag / --expect-hz / --expect-mode / --not-after given. Times are UTC, fixed width to the
millisecond. A log that cannot be written is a warning, never a change to the result.";

const TEST_ABOUT: &str = "\
Named on-air tests, operator-confirmed: each one sets the lowest power, shows you the plan (frequency, power, mode,
talk target, PTT time, how long it can be on air) and transmits only after you type `transmit` at a terminal.
That confirmation guards against accidents, not against a determined caller. The one exception: `test key
--transmit` takes the flag as the confirmation, with no terminal and no prompt, for bench scripts into a dummy load;
it removes the operator-at-a-terminal guard, and the operator stays responsible for what it transmits.";

const KEY_ABOUT: &str = "\
Key up where the radio is now (its channel or the VFO, FM or DMR; it is not moved) for a bench test into a dummy
load: the TX fence opened to the one TX frequency the radio keys on (the plan shows it and the RX frequency), the
lowest power, PTT held --seconds, then released and the fence blocked again. Passes when the radio's own view
showed it transmitting during the hold and the TX fence refused nothing. The power level found (on the VFO, the
VFO's own setting) is put back after the test, once PTT is up and the fence blocked again, or after a decline; not
when the fence state is unknown at the end. If it cannot be, the output says so: set it with `rf-tui live power next`.

--burst keys FM with a steady 1750 Hz tone (RADIO op 23) in place of the microphone, for a clean carrier to measure:
the tone is turned on only after the radio's view shows it transmitting, for at most the hold, and turned off after
PTT up and the fence re-blocked. The pass then also needs the radio's features view to show the tone on during the
hold. FM only, and only on a build that has it; not with --tone.

--transmit takes the flag as your confirmation, for a bench script keying into a dummy load: no terminal, no prompt.
It removes the operator-at-a-terminal guard: whatever runs the command transmits, and you, the licensed operator,
stay responsible for every transmission it makes. Use it only on a bench into a dummy load. Everything else is the
same. Each run that reaches the plan is logged to <data dir>/transmit-log.jsonl.

For a bench script: --tag puts a label in the run's log line; --expect-hz and --expect-mode refuse, with nothing
sent, unless the radio's TX frequency and mode are those; --not-after refuses to lift the fence or put PTT down after
that time (by this computer's clock). A `checks:` line before the plan names the ones given.";

#[derive(Subcommand, Debug, Clone)]
#[command(about = TEST_ABOUT)]
pub enum TestCmd {
    /// Key up on a DMR channel whose talk target is a parrot (an echo service, e.g. 9990) and pass when the radio
    /// receives and plays the echo from it.
    Parrot(ParrotArgs),
    /// Key up where the radio is now (its channel or the VFO, FM or DMR) for a bench test into a dummy load, and pass
    /// when the radio's own view shows it transmitting.
    #[command(long_about = KEY_ABOUT)]
    Key(KeyArgs),
}

#[derive(Args, Debug, Clone)]
pub struct KeyArgs {
    /// The radio's serial port.
    #[arg(long)]
    pub port: String,
    /// How long to hold PTT, 1-9 s (the radio's own PTT time-out is that + 300 ms).
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..=9))]
    pub seconds: u32,
    /// Send the DMR test tone in place of the microphone. DMR only, and only when the build has it (refused
    /// otherwise, nothing sent).
    #[arg(long)]
    pub tone: bool,
    /// Key FM with a steady 1750 Hz tone (RADIO op 23) in place of the microphone, for measuring the transmit
    /// frequency. Sent only once the radio's view shows it transmitting, for at most the hold; off after PTT up and the
    /// fence re-blocked. FM only, and only when the build has it (refused otherwise, nothing sent); not with --tone.
    #[arg(long, conflicts_with = "tone")]
    pub burst: bool,
    /// The confirmation on the command line, for a bench script keying into a dummy load: no terminal needed and no
    /// prompt (the plan is still printed in full). THIS REMOVES THE OPERATOR-AT-A-TERMINAL GUARD: whatever runs the
    /// command keys the radio. Use it only on a bench, into a dummy load; the licensed operator stays responsible for
    /// every transmission it makes. Every check, the lowest power, the one-frequency fence and the cleanup are the
    /// same as without it.
    #[arg(long)]
    pub transmit: bool,
    /// A label written into the transmit log's line for this run (`tag`), for a script to find its own line: 1-64
    /// characters, letters, digits and `.` `_` `-` `:`.
    #[arg(long, value_parser = parse_tag)]
    pub tag: Option<String>,
    /// Refused, with nothing sent, unless the radio's TX frequency is exactly this (Hz, e.g. 432450000). Checked on
    /// the read the plan is made from; the radio is checked to be still there right before PTT down.
    #[arg(long)]
    pub expect_hz: Option<u32>,
    /// Refused, with nothing sent, unless the radio is in this mode. Checked as --expect-hz is.
    #[arg(long, value_enum)]
    pub expect_mode: Option<ExpectMode>,
    /// No fence lift and no PTT down after this time: RFC 3339 with its offset (e.g. 2027-01-01T10:00:00Z). Refused
    /// with nothing sent when already past; checked again after the confirmation (refused, the fence not lifted) and
    /// right before PTT down (stopped, no PTT, exit 10). It does not shorten a key already under way.
    #[arg(long)]
    pub not_after: Option<jiff::Timestamp>,
}

/// `test key --expect-mode`.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectMode {
    Fm,
    Dmr,
}

impl ExpectMode {
    /// As the `core` view's `mode` has it.
    pub fn as_str(self) -> &'static str {
        match self {
            ExpectMode::Fm => "fm",
            ExpectMode::Dmr => "dmr",
        }
    }
}

fn parse_tag(s: &str) -> Result<String, String> {
    let ok = (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'));
    if ok {
        Ok(s.to_string())
    } else {
        Err("1-64 characters: letters, digits and . _ - : only".into())
    }
}

#[derive(Args, Debug, Clone)]
pub struct ParrotArgs {
    /// The radio's serial port.
    #[arg(long)]
    pub port: String,
    /// The channel of the current zone: its position (1 = the first) or its name.
    #[arg(long)]
    pub channel: String,
    /// How long to hold PTT, 2-8 s.
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(2..=8))]
    pub seconds: u32,
    /// Also capture the echoed voice frames (needs voice capture and the DMR test tone in the build).
    /// Informational: not part of the pass.
    #[arg(long)]
    pub compare: bool,
}

impl TestCmd {
    fn port(&self) -> &str {
        match self {
            TestCmd::Parrot(a) => &a.port,
            TestCmd::Key(a) => &a.port,
        }
    }
}

/// `test` on a real serial port.
pub fn run(cmd: TestCmd, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut stdin = confirm::stdin();
    let mut env = LiveEnv {
        timing: Timing::default(),
        timeout: Duration::from_millis(1000),
        input: stdin.as_dyn(),
        stdout_tty: confirm::stdout_is_tty(),
        poll: Duration::from_millis(250),
        stop: &onair::interrupted,
        on_confirmed: &onair::install_interrupt_handler,
        known_good: crate::known_good_fetch::ensure_fresh_real(err),
    };
    let log = match crate::data_dir::data_dir() {
        Some(d) => TransmitLog::At(d),
        None => TransmitLog::Unavailable("no data dir (HOME / LOCALAPPDATA not set)".into()),
    };
    run_test_logged(open_readonly, &cmd, &mut env, log, out, err)
}

/// Where `test key` appends its line to `transmit-log.jsonl` ([`crate::key`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransmitLog {
    /// In this dir (the data dir; created if missing).
    At(std::path::PathBuf),
    /// No dir to log in: each run that reaches the plan warns on stderr with this reason.
    Unavailable(String),
    /// No log: [`run_test_with`], the library entry the tests drive.
    Off,
}

/// Stdin or stdout not a terminal: refused before the port is opened (exit 3).
pub(crate) fn terminal_refusal(env: &LiveEnv<'_>, err: &mut dyn Write) -> Option<i32> {
    let which = if !env.input.is_tty() {
        "stdin"
    } else if !env.stdout_tty {
        "stdout"
    } else {
        return None;
    };
    let _ = writeln!(
        err,
        "{}. Run the test yourself, in your own terminal. Nothing was sent",
        ConfirmError::NotATerminal(which)
    );
    Some(EXIT_REFUSED)
}

/// `test` over whatever `open` returns (the sim in tests), with no transmit log. Returns the exit code
/// ([`TEST_EXIT_CODES`]).
pub fn run_test_with<T: Transport>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    cmd: &TestCmd,
    env: &mut LiveEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    run_test_logged(open, cmd, env, TransmitLog::Off, out, err)
}

/// [`run_test_with`], with `test key`'s transmit log at `log` (the real command: the data dir).
pub fn run_test_logged<T: Transport>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    cmd: &TestCmd,
    env: &mut LiveEnv<'_>,
    log: TransmitLog,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    // `test key --transmit` is confirmed on the command line: no terminal needed. Every other test asks at one.
    let flag = matches!(cmd, TestCmd::Key(a) if a.transmit);
    if !flag && let Some(code) = terminal_refusal(env, err) {
        return code;
    }
    let mut port = match open(cmd.port()) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return EXIT_REFUSED;
        }
    };
    let id = match identify_live(&mut port, &env.timing, &env.known_good) {
        Ok(id) => id,
        Err(e) => return session_exit(e, false, err),
    };
    match cmd {
        TestCmd::Parrot(a) => crate::parrot::parrot(port, id, a, env, out, err),
        TestCmd::Key(a) => crate::key::key(port, id, a, env, &log, out, err),
    }
}

/// The confirmation the commands use: the plan on `out`, the typed word, then `env.on_confirmed` (the Ctrl-C
/// handler).
pub(crate) fn ask(
    plan: &TxPlan,
    env: &mut LiveEnv<'_>,
    out: &mut dyn Write,
) -> Result<OperatorOk, ConfirmError> {
    let _ = writeln!(out, "{plan}");
    let mut o = Tty::new(&mut *out, env.stdout_tty);
    let ok = onair::confirm_transmit(&mut env.input, &mut o)?;
    (env.on_confirmed)().map_err(|e| ConfirmError::Io(std::io::Error::other(e)))?;
    Ok(ok)
}

/// Prints an on-air error and gives its exit code.
pub(crate) fn report_error(e: &OnAirError, err: &mut dyn Write) -> i32 {
    let _ = writeln!(err, "{e}");
    e.exit_code()
}

/// The fence once more at the end (after a refusal the session may have sent control requests), and the line that
/// says how it was left. Returns `code`, or 8 when the fence could not be confirmed. After an exit 8 from the frame
/// (its own check failed, perhaps on one lost read) it is checked, and set again if need be, once more: the code
/// stays 8 (a check failed during the test), and the output says whether the fence is now confirmed blocking.
pub(crate) fn finish<T: Transport>(
    s: &mut ControlSession<T>,
    code: i32,
    err: &mut dyn Write,
) -> i32 {
    if code == EXIT_FENCE {
        match s.ensure_fence() {
            Ok(()) => {
                let _ = writeln!(
                    err,
                    "TX fence confirmed blocking on a second check (the check at the end of the test had failed). \
                     {FENCE_LEFT}"
                );
            }
            Err(e) => {
                let _ = writeln!(err, "{FENCE_UNKNOWN} (checked again: {e})");
            }
        }
        return code;
    }
    match s.ensure_fence() {
        Ok(()) => {
            let _ = writeln!(err, "{FENCE_LEFT}");
            code
        }
        Err(e) => {
            let _ = writeln!(err, "{FENCE_UNKNOWN} ({e})");
            EXIT_FENCE
        }
    }
}

/// Opens the session for an on-air test (the fence set and confirmed blocking).
pub(crate) fn open_session<T: Transport>(
    port: ReadOnlyGuard<T>,
    id: Identified,
    env: &LiveEnv<'_>,
    err: &mut dyn Write,
) -> Result<ControlSession<T>, i32> {
    ControlSession::open_identified(port, id, env.timeout).map_err(|e| match e {
        SessionError::FenceLost(_) => session_exit(e, false, err),
        e => {
            let _ = writeln!(err, "refused: {e}; nothing was transmitted");
            EXIT_REFUSED
        }
    })
}

/// The refused-PTT probe's PTT: down for 1 s (the radio's own time-out), held 1.2 s by the host, then released.
pub const PROBE_MAX_MS: u16 = 1000;
pub const PROBE_HOLD_MS: u32 = 1200;

/// `live probe-refused-ptt` (rung F): with the TX fence blocking (checked before and during), PTT down with
/// `max_ms` 1000, 1.2 s, PTT up. Through the on-air frame (the plan shown, the typed word), which never lifts the
/// fence for it. Pass (0): `txlim.refused` went up and the `core` view never showed the radio transmitting; fail
/// (9) otherwise.
pub fn probe_refused_ptt<T: Transport>(
    port: ReadOnlyGuard<T>,
    id: Identified,
    env: &mut LiveEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut s = match open_session(port, id, env, err) {
        Ok(s) => s,
        Err(c) => return c,
    };
    let code = probe(&mut s, env, out, err);
    finish(&mut s, code, err)
}

fn probe<T: Transport>(
    s: &mut ControlSession<T>,
    env: &mut LiveEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let timeout = s.timeout();
    let st = match s.status() {
        Ok(st) => st,
        Err(e) => {
            let _ = writeln!(
                err,
                "refused: reading the radio's view: {e}; nothing was transmitted"
            );
            return EXIT_REFUSED;
        }
    };
    let target = if st.mode == "dmr" {
        match view::read_dmr(s.port(), timeout) {
            Ok(d) => Some((d.target_id, d.target_private)),
            Err(e) => {
                let _ = writeln!(
                    err,
                    "refused: reading the dmr view: {e}; nothing was transmitted"
                );
                return EXIT_REFUSED;
            }
        }
    } else {
        None
    };
    let plan = TxPlan {
        test: "refused-PTT probe (rung F): the radio must refuse to key".into(),
        hz: st.tx_hz,
        power: "the lowest level".into(),
        mode: st.mode.clone(),
        cc: st.cc,
        ts: st.ts,
        target,
        hold_ms: PROBE_HOLD_MS,
        max_ms: PROBE_MAX_MS,
        keyups: 1,
        audio: Audio::None,
        fence: PlanFence::StaysBlocking,
        place: Place::Channel,
        not_after: None,
    };
    let stop = env.stop;
    let r = run_onair(
        s,
        &plan,
        stop,
        |p| ask(p, env, out),
        |tx, armed| key_up(tx, armed, &plan, timeout, stop),
    );
    let ev = match r {
        Ok(ev) => ev,
        Err(e) => return report_error(&e, err),
    };
    let after = match view::read_core(s.port(), timeout) {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(err, "reading the core view after the probe: {e}");
            return EXIT_ABORTED;
        }
    };
    probe_verdict(
        &ev,
        after.refused,
        &fence_text(after.fence, after.refused),
        out,
    )
}

fn probe_verdict(ev: &Evidence, refused_after: u32, fence: &str, out: &mut dyn Write) -> i32 {
    let before = ev.refused_before.unwrap_or(refused_after);
    let delta = refused_after.saturating_sub(before);
    let pass = delta >= 1 && !ev.saw_tx();
    let _ = writeln!(
        out,
        "probe: {}",
        if pass {
            "PASS: the fence held against PTT"
        } else {
            "FAIL"
        }
    );
    let _ = writeln!(
        out,
        "  txlim.refused: {before} -> {refused_after} ({delta} keying{} refused)",
        if delta == 1 { "" } else { "s" }
    );
    let _ = writeln!(
        out,
        "  core state during the hold: {}",
        ev.states.join(" -> ")
    );
    let _ = writeln!(
        out,
        "  transmitting seen: {}",
        if ev.saw_tx() { "YES" } else { "no" }
    );
    let _ = writeln!(out, "  tx fence now: {fence}");
    let _ = write!(out, "{}", ev.cleanup);
    if pass { EXIT_PASS } else { EXIT_FAIL }
}
