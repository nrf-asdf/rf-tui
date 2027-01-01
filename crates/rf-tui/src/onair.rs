//! The on-air test frame (spec 5.4): the one place a [`TxPermit`] is minted, and the only code in rf-tui that can
//! key the transmitter.
//!
//! **The licensed operator is in charge. Nothing transmits unless they direct that test at that time**, by typing
//! `transmit` at a real terminal (stdin and stdout both terminals; no `--yes`, no environment variable), or, for
//! `test key` only, by giving `--transmit` on its command line ([`OperatorOk::from_transmit_flag`]: the operator's
//! choice for bench scripts into a dummy load, which removes the at-a-terminal guard). That confirmation guards against accidents, not against a determined caller (spec 1): anything run under a
//! pseudo-terminal can type the word, and the firmware's own `rfoundry_debug.py` can key the radio without rf-tui.
//!
//! # The frame, as built ([`run_onair`])
//!
//! Over an open [`ControlSession`] (the fence blocking and confirmed):
//!
//! 1. **Read-only checks** (exit 3, nothing but reads sent): the views read (`core`, `channel`, `dmr`, `dmr_call`,
//!    `link`, the four pending sections, VERSION and `voice_cap`); the radio idle, where the plan's [`Place`] says
//!    (a channel the test chose, never the VFO; or, for a test that keys where the radio already is, the same
//!    channel or VFO, the same RX frequency, and talkaround / reverse off), at the plan's frequency and mode, not
//!    RX-only; the talk target the plan's and not the radio's own ID; nothing the radio
//!    would send by itself pending (`data.*`, `em.state`, `aprs.*`, `roam.*`); the DMR test tone only in DMR; the
//!    1750 Hz tone burst only in FM and on a build whose VERSION carries `tone_burst_max_ms`; the PTT, fence and
//!    burst frames sendable (a value whose bytes form a stream hazard is refused, never sent).
//! 2. **Low power**: RADIO op 7 stepped down, each step read back, until the view shows the lowest level.
//! 3. **The plan** goes to the operator ([`TxPlan`]'s `Display`: frequency, power, mode, CC / TS, talk target, PTT
//!    time, the on-air bound, key-ups, and that the operator is responsible) and the **typed confirmation** is asked.
//! 4. **Again, after the answer**: nothing pending, no timed transmission of the radio's own (`aprs.next_s`,
//!    `data.ars_next_ms`; a roam survey shows as pending) due within the test's window + 10 s, the radio where the
//!    plan says (frequency, mode, colour code and time slot, talk target, the power still the lowest). Then the
//!    fence is checked blocking once more.
//! 5. **Transmit** ([`ControlSession::transmit`]): the fence lifted to the one frequency and read back as a
//!    one-frequency list (or, for the refused-PTT probe, read back still blocking: it never lifts), the test tone on
//!    when the plan uses it, then the test's body ([`key_up`]). Right before PTT down, in this order: the `features`
//!    view (no scan), the `link` view (the clock not gone back since the last fence check, [`Armed`]: a restart
//!    clears the fence and reverts the test's low power), and last the `core` view (idle, the fence as the plan has
//!    it, the power still the lowest, the plan's mode, TX frequency and place: `place_now`). Any of those wrong: no PTT, the cleanup below, exit 10. Then PTT down with
//!    `max_ms` = hold + 300, polling the `core` view and the interrupt flag, until the hold ends. With the 1750 Hz
//!    burst ([`Audio::Burst`]), RADIO op 23 on (`max_ms` = the hold) goes at the first poll whose `core` view shows
//!    `state=tx`, never before (op 23 keys the radio itself when it is not transmitting); a refusal stops the test
//!    (the cleanup below); each later poll reads the `features` view for `tone_burst=1`.
//!    Ctrl-C (or SIGTERM / SIGHUP, the ctrlc crate's `termination`) after the word but before step 5 refuses with
//!    nothing lifted.
//! 6. **Cleanup, on every path out of step 5** (an error, a transport failure, Ctrl-C / SIGTERM / SIGHUP, a panic
//!    in the body; a panic anywhere else in step 5 or in this cleanup is caught around the whole step, PTT up and
//!    the fence blocked again (`emergency`), the fence confirmed, then the panic goes on): PTT
//!    released first (one retry), then the fence re-blocked (one retry), then the test tone off, then the 1750 Hz
//!    burst off when it was sent (on the panic path, whenever the plan uses it; PTT up already ends the burst in the
//!    firmware, radio_sm.c `ptt_release`, so a failed off is reported, never exit 10 as the DMR test tone's is),
//!    then the fence confirmed blocking in the `core` view ([`ControlSession::ensure_fence`], which sets it again if
//!    it is not).
//!    Re-blocking is never relied on to cut RF: the firmware checks the fence when it keys, not while it transmits
//!    (below), so a keying it already armed runs on until PTT is released (and then its tail, up to ~1.74 s in DMR).
//!    What could not be done is reported; the radio's own PTT time-out (`max_ms`) is the net under a release that
//!    could not be sent.
//!
//! `TxGuard` has no drop guard: step 6 is entirely this file's. The test's own judgement (the parrot's echo, the
//! key test's verdict) happens after, with the fence blocking again.
//!
//! # Where the firmware checks the fence
//!
//! In the tree the radio runs (`DM32-nxdn-p25/build/current`, paths relative to it): the debug link's PTT
//! (debuglink.c:397-414 `cmd_ptt`) holds the PTT key's line (input_task.c:421-441 `input_inject_ptt`), so it reaches
//! the radio core's `ptt_down` (radio_sm.c:7817) as the PTT key does. There `tx_check` (:7893; :1799-1872) denies PTT
//! when `tx_limit_allows(view.ch.tx_hz)` is false (:1817, counted at :7895-7896), FM and DMR alike, before either
//! keys. Then every keying of the transmitter goes through `key_rf` (:1732-1748), which checks the limit again on the
//! frequency it is about to key: FM's `fm_key` (:7747) and DMR's `dmr_ptt_down` through `key_tx` (:3001, :1750).
//! On the VFO, `load_vfo` copies the VFO into `view.ch` (:1431-1450), so the same checks read the VFO's own TX
//! frequency; the `core` view's `tx_hz` is that same `view.ch.tx_hz` (debuglink_view.c:114). The exception is a
//! trunked channel (P25 / NXDN, :1814-1817), checked on the system's frequency when the grant keys it: the frame
//! keys only FM and DMR. The fork has no talkaround or reverse (no `split` key in the `core` view); where a build
//! shows one on, a test that keys where the radio is refuses ([`split_refusal`]).
//!
//! # What makes the permit hard to mint
//!
//! `Typed`, the one `OperatorConfirmed`, is private to this file and built only in [`permit`], which takes an
//! [`OperatorOk`]. An `OperatorOk` comes from [`confirm_transmit`] (the typed word at a terminal), from
//! [`OperatorOk::from_transmit_flag`] (`test key --transmit` only, held there by the same scan), or, with feature
//! `test-util` only, `OperatorOk::for_test`, which `dm32-proto/tests/permit_callers.rs` keeps out of every shipped
//! file and out of any target that names a real port. As with the other permits, this stops a careless caller, not a
//! determined one.

use std::any::Any;
use std::fmt;
use std::io::{BufRead, Write};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dm32_proto::live::{
    CMD_PTT, CMD_RADIO, LiveError, OperatorConfirmed, RadioOp, TxGuard, TxOp, TxPermit, debug_frame,
};
use dm32_proto::transport::Transport;
use dm32_proto::view::{self, Fence};

use crate::confirm::{ConfirmError, Tty, typed_confirmation};
use crate::control::{ControlSession, LiveStatus, SessionError};

/// The word the operator types.
pub const TRANSMIT_WORD: &str = "transmit";

/// How long a DMR over can stay on air after the PTT line drops: up to three end-tone tail holds and the superframe
/// it is in (4 x 360 ms) plus the terminator and the queued bursts (5 x 60 ms), 1740 ms (dm32-sim `TxEvent`), rounded
/// up.
pub const DMR_TAIL_MS: u32 = 1800;
/// The PTT time-out the frame gives the radio beyond the hold: `max_ms` = hold + 300.
pub const PTT_MARGIN_MS: u32 = 300;
/// The firmware's cap on PTT `max_ms`.
pub const PTT_MAX_MS: u32 = 10_000;
/// A timed transmission of the radio's own due within the test's window plus this refuses the test.
pub const TIMER_MARGIN_MS: u32 = 10_000;
/// How often the hold reads the `core` view.
/// How often the hold reads the radio's views (the transmit log's `poll_ms`).
pub const HOLD_POLL_MS: u64 = 250;
const HOLD_POLL: Duration = Duration::from_millis(HOLD_POLL_MS);
/// The hold reads no view when less than this is left of it (a read takes the guard's 120 ms gap and the answer).
const READ_ROOM: Duration = Duration::from_millis(150);
/// The longest the hold loop sleeps before it looks at the interrupt flag again.
const SLICE: Duration = Duration::from_millis(20);
/// Status reads after a power step before giving up on seeing it.
const TRIES: u32 = 6;

/// Exit codes of the on-air tests (`test parrot`, `test key`, `live probe-refused-ptt`).
pub const EXIT_PASS: i32 = 0;
pub const EXIT_REFUSED: i32 = 3;
pub const EXIT_NOT_CONFIRMED: i32 = 5;
pub const EXIT_FENCE: i32 = 8;
pub const EXIT_FAIL: i32 = 9;
pub const EXIT_ABORTED: i32 = 10;

// --- the operator's confirmation and the permit ---

/// The operator typed `transmit` at a terminal for one test. Consumed by [`run_onair`] or [`lift_fence`].
#[must_use = "an OperatorOk does nothing until a test is run with it"]
pub struct OperatorOk {
    _sealed: (),
}

impl OperatorOk {
    /// The tests' token: an `OperatorOk` that no one typed. Feature `test-util` only; never named in shipped code
    /// (`dm32-proto/tests/permit_callers.rs`), and only by test targets that open no port.
    #[cfg(feature = "test-util")]
    pub fn for_test() -> Self {
        Self { _sealed: () }
    }
}

impl OperatorOk {
    /// `test key --transmit`: the operator put the confirmation on the command line (their choice, for a bench script
    /// keying into a dummy load). It removes the operator-at-a-terminal guard. Called only from `test key`'s
    /// `--transmit` path (`dm32-proto/tests/permit_callers.rs` holds every other file, tests included, to that).
    pub(crate) fn from_transmit_flag() -> Self {
        Self { _sealed: () }
    }
}

impl fmt::Debug for OperatorOk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OperatorOk")
    }
}

/// Asks for [`TRANSMIT_WORD`] ([`typed_confirmation`]: both ends terminals, checked before anything is written or
/// read) and gives the operator's `OperatorOk` when it was typed.
pub fn confirm_transmit<R: BufRead, W: Write>(
    input: &mut Tty<R>,
    output: &mut Tty<W>,
) -> Result<OperatorOk, ConfirmError> {
    typed_confirmation(TRANSMIT_WORD, input, output)?;
    Ok(OperatorOk { _sealed: () })
}

/// The one `OperatorConfirmed`: private to this file, built only in [`permit`].
struct Typed {
    _sealed: (),
}

// SAFETY (the trait's contract: radio safety and the operator's licence): a `Typed` is built only in `permit`, which
// takes an `OperatorOk`, which only `confirm_transmit` (the typed word at a terminal) and `from_transmit_flag` (the
// operator's `test key --transmit`, by their own choice) build outside the test-only constructor.
#[allow(unsafe_code)]
unsafe impl OperatorConfirmed for Typed {}

/// The operator's confirmation becomes the transmit permit. The only call of `TxPermit::new` in rf-tui.
fn permit(ok: OperatorOk) -> TxPermit {
    drop(ok);
    TxPermit::new(Typed { _sealed: () })
}

/// What the body of a test is given with the transmit guard: the radio's clock at the last fence check before the
/// lift ([`ControlSession::checked_uptime_ms`]). Built only by [`run_onair`], so [`key_up`] runs only inside it.
#[derive(Debug)]
pub struct Armed {
    uptime_ms: u64,
}

impl Armed {
    /// The radio's clock (`link` `uptime_ms`) at the last fence check before the lift.
    pub fn uptime_ms(&self) -> u64 {
        self.uptime_ms
    }
}

// --- Ctrl-C ---

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static HANDLER: OnceLock<Result<(), String>> = OnceLock::new();

/// Ctrl-C (SIGINT; the console's Ctrl-C on Windows) sets a flag instead of ending the process: the hold loop sees it
/// and the frame releases PTT, re-blocks and confirms before the program stops. Installed by the real commands right
/// after the operator's confirmation (so Ctrl-C at the prompt still ends the program at once), once per process.
pub fn install_interrupt_handler() -> Result<(), String> {
    HANDLER
        .get_or_init(|| {
            ctrlc::set_handler(|| INTERRUPTED.store(true, Ordering::SeqCst))
                .map_err(|e| format!("installing the Ctrl-C handler: {e}"))
        })
        .clone()
}

/// Whether Ctrl-C was pressed since the handler was installed.
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

// --- the plan ---

/// The audio the radio keys with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audio {
    /// RADIO op 33: the DMR voice test signal in place of the microphone.
    TestTone,
    /// The microphone: the build has no test tone.
    Mic,
    /// None: the test never keys (the refused-PTT probe), so no audio is chosen and no tone is armed.
    None,
    /// The microphone, as the test was asked (`test key` without `--tone`).
    MicChosen,
    /// RADIO op 23 (`test key --burst`): the firmware's steady 1750 Hz tone (`RADIO_BURST_HZ`) in place of the
    /// microphone, FM only. Sent by [`key_up`] only once the hold has seen `state=tx` (op 23 keys the radio itself
    /// when it is not transmitting), with `max_ms` = the hold; off after PTT up and the re-block.
    Burst,
}

/// Where the radio must be for the test, checked before and after the operator's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A channel (the test moved the radio there, as the parrot does): the VFO is refused.
    Channel,
    /// Where the radio was when the plan was made, not moved: the VFO or that channel (zone index, position and
    /// number), on the same RX frequency, with talkaround / reverse off.
    AsFound {
        rx_hz: u32,
        vfo: bool,
        zone_index: u32,
        zone_pos: u32,
        channel_number: u32,
    },
}

/// What the frame does with the fence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanFence {
    /// Lifted to the plan's one frequency for the key-up.
    OneFrequency,
    /// Never lifted: the refused-PTT probe, which expects the radio to refuse.
    StaysBlocking,
}

/// One on-air test as the operator is asked to confirm it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxPlan {
    /// The test's name, as the operator ran it.
    pub test: String,
    /// The transmit frequency (Hz): the channel's, and the one frequency the fence opens to.
    pub hz: u32,
    /// The power level, as read back from the radio after [`run_onair`] set the lowest.
    pub power: String,
    /// `core` `mode` (`dmr`, `fm`).
    pub mode: String,
    pub cc: Option<u32>,
    pub ts: Option<u32>,
    /// The DMR talk target: ID and private.
    pub target: Option<(u32, bool)>,
    /// How long PTT is held (ms).
    pub hold_ms: u32,
    /// The radio's own PTT time-out (the PTT frame's `max_ms`).
    pub max_ms: u16,
    pub keyups: u32,
    pub audio: Audio,
    pub fence: PlanFence,
    pub place: Place,
    /// `test key --not-after`: no fence lift and no PTT down after this time ([`run_onair`] checks it after the
    /// confirmation, before the fence is lifted; [`key_up`] right before PTT down). `None`: no limit.
    pub not_after: Option<jiff::Timestamp>,
}

/// Why `not_after` stops the test now, `None` while it is still before it.
pub fn past_not_after(not_after: Option<jiff::Timestamp>) -> Option<String> {
    let t = not_after?;
    let now = jiff::Timestamp::now();
    (now > t).then(|| {
        format!(
            "it is past --not-after ({}; now {})",
            utc_ms(t),
            utc_ms(now)
        )
    })
}

/// `t` in UTC to the millisecond (truncated), fixed width: `YYYY-MM-DDTHH:MM:SS.mmmZ`.
pub fn utc_ms(t: jiff::Timestamp) -> String {
    t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// The parrot's PTT time-out: `seconds` x 1000 + 300, refused above the firmware's 10 000.
pub fn parrot_max_ms(seconds: u32) -> Result<u16, String> {
    let ms = seconds
        .checked_mul(1000)
        .and_then(|m| m.checked_add(PTT_MARGIN_MS))
        .filter(|m| *m <= PTT_MAX_MS)
        .ok_or_else(|| {
            format!(
                "{seconds} s of PTT needs a time-out above the radio's {PTT_MAX_MS} ms cap: at most {} s",
                (PTT_MAX_MS - PTT_MARGIN_MS) / 1000
            )
        })?;
    Ok(ms as u16)
}

impl TxPlan {
    /// The longest one key-up can be on air: the PTT line held at most `max_ms` (the radio drops it itself then),
    /// and a DMR tail after it.
    pub fn on_air_bound_ms(&self) -> u32 {
        u32::from(self.max_ms) + DMR_TAIL_MS
    }

    /// The window a timed transmission of the radio's own must stay out of: every key-up's bound, plus
    /// [`TIMER_MARGIN_MS`].
    pub fn timer_window_ms(&self) -> u32 {
        self.keyups
            .max(1)
            .saturating_mul(self.on_air_bound_ms())
            .saturating_add(TIMER_MARGIN_MS)
    }
}

pub(crate) fn mhz(hz: u32) -> String {
    format!("{}.{:06}", hz / 1_000_000, hz % 1_000_000)
}

fn secs(ms: u32) -> String {
    format!("{}.{} s", ms / 1000, (ms % 1000) / 100)
}

impl fmt::Display for TxPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "On-air test: {}", self.test)?;
        match self.fence {
            PlanFence::OneFrequency => writeln!(
                f,
                "  frequency:   {} MHz (the TX fence opens to this one frequency for the test, then blocks again)",
                mhz(self.hz)
            )?,
            PlanFence::StaysBlocking => writeln!(
                f,
                "  frequency:   {} MHz (the TX fence stays blocking: the radio must refuse to key)",
                mhz(self.hz)
            )?,
        }
        if let Place::AsFound { rx_hz, vfo, .. } = self.place {
            writeln!(
                f,
                "  receive:     {} MHz ({}; the radio is not moved, it keys on the frequency above)",
                mhz(rx_hz),
                if vfo { "the VFO" } else { "the channel" }
            )?;
        }
        writeln!(f, "  power:       {}", self.power)?;
        write!(f, "  mode:        {}", self.mode)?;
        if let (Some(c), Some(t)) = (self.cc, self.ts) {
            write!(f, ", CC {c}, TS {t}")?;
        }
        writeln!(f)?;
        match self.target {
            Some((id, private)) => writeln!(
                f,
                "  talk target: {id} ({})",
                if private { "private" } else { "group" }
            )?,
            None => writeln!(f, "  talk target: none")?,
        }
        match self.audio {
            Audio::TestTone => writeln!(
                f,
                "  audio:       the DMR test tone (RADIO op 33), not the microphone"
            )?,
            Audio::Mic => writeln!(
                f,
                "  audio:       the microphone (this build has no DMR test tone): what the mic hears goes on air"
            )?,
            Audio::None => writeln!(
                f,
                "  audio:       none: the probe never keys (the fence stays blocking); no test tone is armed"
            )?,
            Audio::MicChosen => writeln!(
                f,
                "  audio:       the microphone: what the mic hears goes on air"
            )?,
            Audio::Burst => writeln!(
                f,
                "  audio:       a steady 1750 Hz tone (RADIO op 23), not the microphone"
            )?,
        }
        writeln!(
            f,
            "  PTT:         held {}, {} key-up{} (the radio's own PTT time-out: {} ms)",
            secs(self.hold_ms),
            self.keyups,
            if self.keyups == 1 { "" } else { "s" },
            self.max_ms
        )?;
        match self.fence {
            PlanFence::OneFrequency if self.mode == "fm" => writeln!(
                f,
                "  on air:      PTT {} (cut by the radio at {} ms) + the radio's FM tail after release, if it is set \
                 to send one (a roger beep or end tone, an MDC-1200 ID, a DCS tail): rf-tui does not bound that \
                 tail, the radio's own settings do",
                secs(self.hold_ms),
                self.max_ms
            )?,
            PlanFence::OneFrequency => writeln!(
                f,
                "  on air:      at most about {} per key-up: PTT {} (cut by the radio at {} ms) + up to ~{} DMR tail \
                 after release",
                secs(self.on_air_bound_ms()),
                secs(self.hold_ms),
                self.max_ms,
                secs(DMR_TAIL_MS)
            )?,
            PlanFence::StaysBlocking => writeln!(
                f,
                "  on air:      none expected. Should the fence fail, at most about {} (PTT time-out {} ms + up to \
                 ~{} DMR tail)",
                secs(self.on_air_bound_ms()),
                self.max_ms,
                secs(DMR_TAIL_MS)
            )?,
        }
        writeln!(
            f,
            "You, the operator, are responsible for this transmission: run it only if you hold the licence for it \
             and the frequency is clear."
        )
    }
}

// --- evidence, cleanup, errors ---

/// What the frame did, step by step, after the fence was lifted: each `Some` is an attempt and its outcome.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cleanup {
    /// PTT up (after one retry when the first failed).
    pub released: Option<Result<(), String>>,
    /// The fence set to block every transmission again.
    pub reblocked: Option<Result<(), String>>,
    /// The test tone off, when it had been turned on.
    pub tone_off: Option<Result<(), String>>,
    /// RADIO op 23 off, when the 1750 Hz burst had been sent on (after the re-block). PTT up already ends the burst
    /// in the firmware, so a failure here is reported, never [`TONE_LEFT_ON`].
    pub burst_off: Option<Result<(), String>>,
    /// The `core` view read back blocking (set again when it was not).
    pub fence: Option<Result<(), String>>,
    /// Why the fence had to be set again at that check, each time.
    pub reblock_notes: Vec<String>,
}

fn outcome(f: &mut fmt::Formatter<'_>, what: &str, r: &Option<Result<(), String>>) -> fmt::Result {
    match r {
        None => Ok(()),
        Some(Ok(())) => writeln!(f, "  {what}: done"),
        Some(Err(e)) => writeln!(f, "  {what}: FAILED ({e})"),
    }
}

impl fmt::Display for Cleanup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        outcome(f, "PTT released", &self.released)?;
        outcome(f, "TX fence re-blocked", &self.reblocked)?;
        outcome(f, "test tone off", &self.tone_off)?;
        outcome(f, "1750 Hz tone burst off", &self.burst_off)?;
        outcome(
            f,
            "TX fence confirmed blocking in the radio's view",
            &self.fence,
        )?;
        for n in &self.reblock_notes {
            writeln!(f, "  note: the TX fence was set again: {n}")?;
        }
        Ok(())
    }
}

/// What a test saw while it transmitted, and how the frame ended it.
#[derive(Debug, Clone, Default)]
pub struct Evidence {
    /// PTT down was sent (it may have reached the radio even when its answer did not come back).
    pub keyed: bool,
    /// The time-out the radio said it applied.
    pub ptt_applied_ms: Option<u16>,
    pub ptt_down_at: Option<Instant>,
    /// When the radio's answer to PTT down came back (it keyed before answering); `None`: no answer.
    pub ptt_down_answered: Option<Instant>,
    /// When the radio's answer to PTT up came back, PTT having gone down; `None`: not keyed, or no answer.
    pub ptt_up_answered: Option<Instant>,
    /// The radio's clock (`link` `uptime_ms`) and when it was read, during the hold.
    pub clock: Option<(Instant, u64)>,
    /// When PTT up was sent, and the radio's clock then (from `clock` and the host's elapsed time).
    pub released_at: Option<Instant>,
    pub released_uptime_ms: Option<u64>,
    /// `core` `state` during the hold, in order, each change once (`idle`, `tx`, `tx_denied`, ...).
    pub states: Vec<String>,
    /// `txlim.refused` before PTT down.
    pub refused_before: Option<u32>,
    /// Ctrl-C ended the hold.
    pub interrupted: bool,
    pub cleanup: Cleanup,
    /// The first and the last hold poll whose `core` view showed `state=tx` (host time), and how many did.
    pub tx_seen: Option<(Instant, Instant)>,
    pub tx_polls: u32,
    /// RADIO op 23 on was sent (set before sending: it may have reached the radio even when its answer did not come
    /// back), so the cleanup sends it off.
    pub burst_sent: bool,
    /// A hold poll after the burst was sent read the `features` view showing `tone_burst=1`.
    pub burst_seen: bool,
    /// The test body panicked: the frame caught it, released PTT and re-blocked (an `Aborted`). A caller leaves the
    /// radio alone after it (`test key` does not put the power back).
    pub panicked: bool,
}

/// What the output says when the test tone could not be turned off.
pub const TONE_LEFT_ON: &str = "the DMR test tone could not be turned off: the radio is left sending the test tone in \
place of the microphone on its next transmission. Power-cycle the radio before using it by hand";

impl Evidence {
    /// The tone-off request failed: the test cannot exit 0 (it exits 10, [`TONE_LEFT_ON`]).
    pub fn tone_left_on(&self) -> bool {
        matches!(self.cleanup.tone_off, Some(Err(_)))
    }

    /// The `core` view showed the radio transmitting during the hold.
    pub fn saw_tx(&self) -> bool {
        self.states.iter().any(|s| s == "tx")
    }

    /// Host time from the first to the last hold poll that showed `state=tx` (0 with one such poll).
    pub fn tx_seen_ms(&self) -> Option<u64> {
        self.tx_seen.map(|(a, b)| {
            u64::try_from(b.saturating_duration_since(a).as_millis()).unwrap_or(u64::MAX)
        })
    }
}

#[derive(Debug)]
pub enum OnAirError {
    /// Refused before the fence was lifted or PTT sent: nothing transmit-class went out (control requests may have:
    /// the power level, a channel change; the output says).
    Refused(String),
    /// The operator's confirmation: not a terminal (nothing asked), no answer, or not the word.
    NotConfirmed(ConfirmError),
    /// The session before the transmit step (the fence could not be confirmed, a request failed).
    Session(SessionError),
    /// Something failed after the fence was lifted (or, for the probe, after the transmit step began); the frame
    /// released PTT, re-blocked and confirmed the fence: `evidence.cleanup`.
    Aborted {
        why: String,
        evidence: Box<Evidence>,
    },
    /// As `Aborted`, or after a clean test, but the fence could not be confirmed blocking at the end: it may be off.
    FenceUnknown {
        why: String,
        evidence: Box<Evidence>,
    },
}

impl fmt::Display for OnAirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OnAirError::Refused(w) => write!(f, "refused: {w}; nothing was transmitted"),
            OnAirError::NotConfirmed(e) => write!(f, "{e}; nothing was transmitted"),
            OnAirError::Session(e) => write!(f, "{e}; nothing was transmitted"),
            OnAirError::Aborted { why, evidence } => {
                writeln!(
                    f,
                    "stopped: {why}{}",
                    if evidence.keyed {
                        " (after PTT down)"
                    } else {
                        " (before PTT down: nothing was keyed)"
                    }
                )?;
                write!(f, "{}", evidence.cleanup)
            }
            OnAirError::FenceUnknown { why, evidence } => {
                writeln!(f, "stopped: {why}")?;
                write!(f, "{}", evidence.cleanup)?;
                if matches!(evidence.cleanup.released, Some(Err(_))) {
                    writeln!(
                        f,
                        "PTT up could not be sent: the radio's own PTT time-out ends the keying (the PTT frame's \
                         max_ms)."
                    )?;
                }
                write!(
                    f,
                    "TX fence state unknown: it could not be confirmed blocking, so it may still be open on the test \
                     frequency. Check it with `rf-tui live tx-fence status`, or power-cycle the radio"
                )
            }
        }
    }
}

impl std::error::Error for OnAirError {}

impl OnAirError {
    /// The exit code: 3 refused before TX, 5 not the word, 8 the fence could not be confirmed, 10 an error during
    /// TX (released and re-blocked).
    pub fn exit_code(&self) -> i32 {
        match self {
            OnAirError::Refused(_) => EXIT_REFUSED,
            OnAirError::NotConfirmed(ConfirmError::NotATerminal(_)) => EXIT_REFUSED,
            OnAirError::NotConfirmed(ConfirmError::Io(_)) => EXIT_REFUSED,
            OnAirError::NotConfirmed(_) => EXIT_NOT_CONFIRMED,
            OnAirError::Session(SessionError::FenceLost(_)) => EXIT_FENCE,
            OnAirError::Session(_) => EXIT_REFUSED,
            OnAirError::Aborted { .. } => EXIT_ABORTED,
            OnAirError::FenceUnknown { .. } => EXIT_FENCE,
        }
    }

    /// An error in a test's body, with what it saw so far.
    pub fn aborted(why: impl Into<String>, evidence: Evidence) -> Self {
        OnAirError::Aborted {
            why: why.into(),
            evidence: Box::new(evidence),
        }
    }
}

fn refused(what: impl fmt::Display) -> OnAirError {
    OnAirError::Refused(what.to_string())
}

// --- the frame ---

/// Run one on-air test (module docs). `confirm` shows the operator the plan (with the power level read back) and
/// asks; `body` runs with the transmit guard once the fence is lifted and the tone on, and keys up ([`key_up`]).
/// Release, re-block and the view confirmation run after `body` on every path; `Ok` only when the fence was
/// confirmed blocking at the end.
pub fn run_onair<T: Transport>(
    session: &mut ControlSession<T>,
    plan: &TxPlan,
    stop: &dyn Fn() -> bool,
    confirm: impl FnOnce(&TxPlan) -> Result<OperatorOk, ConfirmError>,
    body: impl FnOnce(&mut TxGuard<T>, &Armed) -> Result<Evidence, OnAirError>,
) -> Result<Evidence, OnAirError> {
    pre_checks(session, plan)?;
    let power = set_lowest_power(session)?;
    let shown = TxPlan {
        power,
        ..plan.clone()
    };
    let ok = confirm(&shown).map_err(OnAirError::NotConfirmed)?;
    recheck(session, &shown)?;
    session.ensure_fence().map_err(OnAirError::Session)?;
    // Ctrl-C after the word (the handler is in place from then on): stop here, with nothing lifted
    if stop() {
        return Err(refused(
            "interrupted (Ctrl-C) after the confirmation, before the TX fence was lifted: nothing was lifted or keyed",
        ));
    }
    if let Some(why) = past_not_after(shown.not_after) {
        return Err(refused(format!(
            "{why}, after the confirmation: the TX fence was not lifted and nothing was keyed"
        )));
    }

    let armed = Armed {
        uptime_ms: session.checked_uptime_ms(),
    };
    let notes_before = session.reblock_reasons().len();
    let timeout = session.timeout();
    let r = session.transmit(permit(ok), |tx| {
        match catch_unwind(AssertUnwindSafe(|| {
            transmit(tx, &shown, timeout, &armed, body)
        })) {
            Ok(done) => Ok(done),
            // A panic in the frame's own steps (the fence, the tone) or in its cleanup: PTT up and the fence blocked
            // again here, each attempt itself guarded, before the panic goes on.
            Err(p) => Err((p, Box::new(emergency(tx, shown.audio == Audio::Burst)))),
        }
    });
    let (why, mut ev) = match r {
        Ok(done) => done,
        Err((p, mut c)) => {
            c.fence = Some(
                catch_unwind(AssertUnwindSafe(|| session.ensure_fence()))
                    .map_err(|q| format!("panicked: {}", panic_text(&*q)))
                    .and_then(|r| r.map_err(|e| e.to_string())),
            );
            eprintln!(
                "the on-air frame panicked ({}); before passing the panic on:\n{c}",
                panic_text(&*p)
            );
            resume_unwind(p);
        }
    };
    let fence = session.ensure_fence().map_err(|e| e.to_string());
    ev.cleanup.reblock_notes = session.reblock_reasons()[notes_before..].to_vec();
    ev.cleanup.fence = Some(fence.clone());
    match (why, fence) {
        (why, Err(e)) => Err(OnAirError::FenceUnknown {
            why: why.unwrap_or_else(|| {
                format!("the TX fence could not be confirmed blocking after the test ({e})")
            }),
            evidence: Box::new(ev),
        }),
        (Some(why), Ok(())) => Err(OnAirError::Aborted {
            why,
            evidence: Box::new(ev),
        }),
        (None, Ok(())) => Ok(ev),
    }
}

/// Step 5 and the cleanup of step 6 (module docs): `(why it stopped early, the evidence)`.
fn transmit<T: Transport>(
    tx: &mut TxGuard<T>,
    plan: &TxPlan,
    timeout: Duration,
    armed: &Armed,
    body: impl FnOnce(&mut TxGuard<T>, &Armed) -> Result<Evidence, OnAirError>,
) -> (Option<String>, Evidence) {
    let mut tone_sent = false;
    let r = (|| -> Result<Evidence, OnAirError> {
        let none = Evidence::default;
        match plan.fence {
            PlanFence::OneFrequency => {
                tx.fence_one(plan.hz).map_err(|e| {
                    OnAirError::aborted(
                        format!("lifting the TX fence to {} MHz: {e}", mhz(plan.hz)),
                        none(),
                    )
                })?;
                expect_fence(
                    tx,
                    timeout,
                    Fence::List(1),
                    "after lifting it to the test frequency",
                )?;
            }
            PlanFence::StaysBlocking => {
                expect_fence(tx, timeout, Fence::BlockAll, "before the probe")?;
            }
        }
        if plan.audio == Audio::TestTone {
            tone_sent = true;
            tx.test_tone(true).map_err(|e| {
                OnAirError::aborted(format!("turning the test tone on: {e}"), none())
            })?;
        }
        match catch_unwind(AssertUnwindSafe(|| body(&mut *tx, armed))) {
            Ok(r) => r,
            Err(p) => Err(OnAirError::aborted(
                format!("the test panicked: {}", panic_text(&*p)),
                Evidence {
                    // a panic says nothing of how far it got: assume PTT went down, and the burst on
                    keyed: true,
                    burst_sent: plan.audio == Audio::Burst,
                    panicked: true,
                    ..Evidence::default()
                },
            )),
        }
    })();
    let (why, mut ev) = match r {
        Ok(ev) => (None, ev),
        Err(OnAirError::Aborted { why, evidence } | OnAirError::FenceUnknown { why, evidence }) => {
            (Some(why), *evidence)
        }
        Err(e) => (
            Some(e.to_string()),
            Evidence {
                keyed: true,
                burst_sent: plan.audio == Audio::Burst,
                ..Evidence::default()
            },
        ),
    };
    cleanup(tx, tone_sent, &mut ev);
    (why, ev)
}

/// After a panic in the transmit step: PTT up, then the fence blocked, then the tone off, then (`burst`: the plan's
/// audio is the 1750 Hz burst, which may have been sent) op 23 off, each tried twice where the cleanup does, each
/// guarded against a panic of its own.
fn emergency<T: Transport>(tx: &mut TxGuard<T>, burst: bool) -> Cleanup {
    fn guarded(f: impl FnOnce() -> Result<(), LiveError>) -> Result<(), String> {
        catch_unwind(AssertUnwindSafe(f))
            .map_err(|p| format!("panicked: {}", panic_text(&*p)))
            .and_then(|r| r.map_err(|e| e.to_string()))
    }
    let released = guarded(|| tx.release()).or_else(|_| guarded(|| tx.release()));
    let reblocked = guarded(|| tx.block_fence()).or_else(|_| guarded(|| tx.block_fence()));
    let tone_off = guarded(|| tx.test_tone(false));
    let burst_off = burst.then(|| guarded(|| tx.tone_burst(false, 0)));
    Cleanup {
        released: Some(released),
        reblocked: Some(reblocked),
        tone_off: Some(tone_off),
        burst_off,
        ..Cleanup::default()
    }
}

/// Step 6 (module docs), up to the view confirmation, which [`run_onair`] does with the session: PTT up first, then
/// the fence blocked, then the tone off, then the 1750 Hz burst off when it was sent (`ev.burst_sent`). Each tried
/// even when the one before failed.
fn cleanup<T: Transport>(tx: &mut TxGuard<T>, tone_sent: bool, ev: &mut Evidence) {
    let at = Instant::now();
    let released = tx.release().or_else(|_| tx.release());
    if ev.keyed && released.is_ok() {
        ev.ptt_up_answered = Some(Instant::now());
    }
    ev.released_at = Some(at);
    ev.released_uptime_ms = ev.clock.map(|(when, up)| {
        up + u64::try_from(at.saturating_duration_since(when).as_millis()).unwrap_or(u64::MAX / 2)
    });
    ev.cleanup.released = Some(released.map_err(|e| e.to_string()));
    let reblocked = tx.block_fence().or_else(|_| tx.block_fence());
    ev.cleanup.reblocked = Some(reblocked.map_err(|e| e.to_string()));
    if tone_sent {
        ev.cleanup.tone_off = Some(tx.test_tone(false).map_err(|e| e.to_string()));
    }
    if ev.burst_sent {
        ev.cleanup.burst_off = Some(tx.tone_burst(false, 0).map_err(|e| e.to_string()));
    }
}

fn panic_text(p: &(dyn Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".into())
}

fn expect_fence(
    t: &mut dyn Transport,
    timeout: Duration,
    want: Fence,
    when: &str,
) -> Result<(), OnAirError> {
    let c = view::read_core(t, timeout).map_err(|e| {
        OnAirError::aborted(
            format!("reading the TX fence {when}: {e}"),
            Evidence::default(),
        )
    })?;
    if c.fence != want {
        return Err(OnAirError::aborted(
            format!("the TX fence {when} reads {:?}, not {want:?}", c.fence),
            Evidence::default(),
        ));
    }
    Ok(())
}

/// The key-up most tests make. Right before it, in this order (the idle read last, nearest PTT down): the
/// `features` view must show no scan running; the `link` view's clock must not have gone back since the last fence
/// check (`armed`: a restart clears the fence and reverts the test's low power); and the `core` view must show the
/// radio idle, the fence as the plan has it, the power at the lowest level, as the frame set it, and the plan's mode,
/// TX frequency and place ([`Place`]: the VFO or a channel; for `AsFound` the same channel and RX frequency). Anything else:
/// no PTT, nothing keyed. Then PTT down with the plan's `max_ms`, held `hold_ms` while the `core` view is read about
/// every 250 ms (the fence must stay as the plan has it: a restart clears it) and the `link` view about every second
/// (the clock must not go back; each read moves the anchor PTT up is timed from); `stop` (Ctrl-C) is looked at
/// every 20 ms. With [`Audio::Burst`]: RADIO op 23 on (`max_ms` = the hold) at the first poll that shows `state=tx`
/// (`burst_sent` set before it is sent; a failure stops the test), then each later poll reads the `features` view and
/// sets `burst_seen` on `tone_burst=1`. It does not release or turn the burst off: [`run_onair`] does, right after it
/// returns, on every path.
pub fn key_up<T: Transport>(
    tx: &mut TxGuard<T>,
    armed: &Armed,
    plan: &TxPlan,
    timeout: Duration,
    stop: &dyn Fn() -> bool,
) -> Result<Evidence, OnAirError> {
    let mut ev = Evidence::default();
    if stop() {
        ev.interrupted = true;
        return Err(OnAirError::aborted(
            "interrupted (Ctrl-C) before key-up",
            ev,
        ));
    }
    let want = match plan.fence {
        PlanFence::OneFrequency => Fence::List(1),
        PlanFence::StaysBlocking => Fence::BlockAll,
    };
    let burst_ms = match plan.audio {
        Audio::Burst => match burst_max_ms(plan) {
            Ok(ms) => Some(ms),
            Err(e) => return Err(OnAirError::aborted(format!("{e}: PTT not sent"), ev)),
        },
        _ => None,
    };
    if let Err(e) = scan_off(tx, timeout) {
        return Err(OnAirError::aborted(format!("{e}: PTT not sent"), ev));
    }
    match view::read_link(tx, timeout) {
        Ok(l) if l.uptime_ms < armed.uptime_ms => {
            return Err(OnAirError::aborted(
                format!(
                    "the radio restarted after the last fence check (its clock went from {} ms back to {} ms): the \
                     restart cleared the fence and the test's low power; PTT not sent",
                    armed.uptime_ms, l.uptime_ms
                ),
                ev,
            ));
        }
        Ok(_) => {}
        Err(e) => {
            return Err(OnAirError::aborted(
                format!("reading the link view before key-up: {e}"),
                ev,
            ));
        }
    }
    let core = view::read_section(tx, timeout, view::SECTION_CORE, "core")
        .and_then(|cs| view::parse_core(&cs).map(|c| (c, cs)));
    match core {
        Ok((c, cs)) => {
            let power = cs.get("power").map(str::to_string);
            ev.refused_before = Some(c.refused);
            if let Err(why) = place_now(&cs, plan) {
                return Err(OnAirError::aborted(
                    format!("{why} right before key-up: PTT not sent"),
                    ev,
                ));
            }
            if c.state != "idle" {
                return Err(OnAirError::aborted(
                    format!(
                        "the radio is not idle right before key-up (state `{}`): PTT not sent",
                        c.state
                    ),
                    ev,
                ));
            }
            if c.fence != want {
                return Err(OnAirError::aborted(
                    format!(
                        "the TX fence reads {:?} right before key-up, not {want:?}: the radio may have restarted; \
                         PTT not sent",
                        c.fence
                    ),
                    ev,
                ));
            }
            if power.as_deref() != Some("0") {
                return Err(OnAirError::aborted(
                    format!(
                        "the power is not the lowest level right before key-up (`power={}`; the frame set it to 0): \
                         PTT not sent",
                        power.as_deref().unwrap_or("?")
                    ),
                    ev,
                ));
            }
            if let Some(why) = past_not_after(plan.not_after) {
                return Err(OnAirError::aborted(
                    format!("{why} right before key-up: PTT not sent"),
                    ev,
                ));
            }
            ev.states.push(c.state);
        }
        Err(e) => {
            return Err(OnAirError::aborted(
                format!("reading the core view before key-up: {e}"),
                ev,
            ));
        }
    }
    ev.keyed = true;
    let down = Instant::now();
    ev.ptt_down_at = Some(down);
    match tx.ptt(true, plan.max_ms) {
        Ok(ms) => {
            ev.ptt_applied_ms = Some(ms);
            ev.ptt_down_answered = Some(Instant::now());
        }
        Err(e) => return Err(OnAirError::aborted(format!("PTT down: {e}"), ev)),
    }
    match view::read_link(tx, timeout) {
        Ok(l) => ev.clock = Some((Instant::now(), l.uptime_ms)),
        Err(e) => {
            return Err(OnAirError::aborted(
                format!("reading the link view during key-up: {e}"),
                ev,
            ));
        }
    }
    let end = down + Duration::from_millis(u64::from(plan.hold_ms));
    let mut last_read = Instant::now();
    let mut polls = 0u32;
    loop {
        if stop() {
            ev.interrupted = true;
            return Err(OnAirError::aborted(
                "interrupted (Ctrl-C) during key-up",
                ev,
            ));
        }
        let now = Instant::now();
        if now >= end {
            return Ok(ev);
        }
        if now.duration_since(last_read) < HOLD_POLL || end - now <= READ_ROOM {
            std::thread::sleep(SLICE.min(end - now));
            continue;
        }
        last_read = now;
        polls += 1;
        let tx_now;
        match view::read_core(tx, timeout) {
            Ok(c) => {
                tx_now = c.state == "tx";
                if tx_now {
                    let at = Instant::now();
                    ev.tx_seen = Some((ev.tx_seen.map_or(at, |(first, _)| first), at));
                    ev.tx_polls += 1;
                }
                if ev.states.last() != Some(&c.state) {
                    ev.states.push(c.state.clone());
                }
                if c.fence != want {
                    return Err(OnAirError::aborted(
                        format!(
                            "the TX fence changed during key-up (it reads {:?}, not {want:?}): the radio may have \
                             restarted",
                            c.fence
                        ),
                        ev,
                    ));
                }
            }
            Err(e) => {
                return Err(OnAirError::aborted(
                    format!("reading the core view during key-up: {e}"),
                    ev,
                ));
            }
        }
        // the 1750 Hz burst: on at the first poll that shows the radio transmitting (never before: op 23 keys the
        // radio itself when it is not), then each later poll looks for it in the features view
        if let Some(ms) = burst_ms {
            if !ev.burst_sent && tx_now {
                ev.burst_sent = true;
                if let Err(e) = tx.tone_burst(true, ms) {
                    return Err(OnAirError::aborted(
                        format!("turning the 1750 Hz tone burst on: {e}"),
                        ev,
                    ));
                }
            }
            // the same poll that sent op 23 reads too, so a short hold still sees the burst
            if ev.burst_sent && end.saturating_duration_since(Instant::now()) > READ_ROOM {
                match view::read_section(tx, timeout, view::SECTION_FEATURES, "features") {
                    Ok(f) => {
                        if f.get("tone_burst") == Some("1") {
                            ev.burst_seen = true;
                        }
                    }
                    Err(e) => {
                        return Err(OnAirError::aborted(
                            format!("reading the features view during key-up: {e}"),
                            ev,
                        ));
                    }
                }
            }
        }
        if polls.is_multiple_of(4) && end.saturating_duration_since(Instant::now()) > READ_ROOM {
            match view::read_link(tx, timeout) {
                Ok(l) => {
                    if ev.clock.is_some_and(|(_, up)| l.uptime_ms < up) {
                        return Err(OnAirError::aborted(
                            "the radio's clock went back during key-up: the radio may have restarted",
                            ev,
                        ));
                    }
                    ev.clock = Some((Instant::now(), l.uptime_ms));
                }
                Err(e) => {
                    return Err(OnAirError::aborted(
                        format!("reading the link view during key-up: {e}"),
                        ev,
                    ));
                }
            }
        }
    }
}

/// The `core` view read right before PTT down against the plan: the mode and TX frequency (what the fence was lifted
/// for), and the place (the VFO or a channel; for [`Place::AsFound`] the same channel, RX frequency, and talkaround /
/// reverse off). A key that is missing or garbled is a mismatch, never a pass.
fn place_now(cs: &view::Section, plan: &TxPlan) -> Result<(), String> {
    let get = |k: &str| {
        cs.get(k)
            .ok_or_else(|| format!("the core view has no `{k}` key"))
    };
    let num = |k: &str| -> Result<u32, String> {
        let v = get(k)?;
        v.parse()
            .map_err(|_| format!("the core view's `{k}` is `{v}`, not a number"))
    };
    let mode = get("mode")?;
    if mode != plan.mode {
        return Err(format!(
            "the radio is in {mode} now, the plan says {}",
            plan.mode
        ));
    }
    let tx_hz = num("tx_hz")?;
    if tx_hz != plan.hz {
        return Err(format!(
            "the radio's TX frequency is {} MHz now, the plan (and the fence) says {} MHz",
            mhz(tx_hz),
            mhz(plan.hz)
        ));
    }
    let vfo = get("vfo")? != "0";
    match plan.place {
        Place::Channel => {
            if vfo {
                return Err("the radio is on the VFO now, the plan was a channel".into());
            }
        }
        Place::AsFound {
            rx_hz,
            vfo: plan_vfo,
            zone_index,
            zone_pos,
            channel_number,
        } => {
            match (plan_vfo, vfo) {
                (true, false) => return Err("the radio left the VFO for a channel".into()),
                (false, true) => {
                    return Err("the radio is on the VFO now, the plan was a channel".into());
                }
                (false, false)
                    if (num("zone_index")?, num("zone_pos")?, num("channel_number")?)
                        != (zone_index, zone_pos, channel_number) =>
                {
                    return Err("the radio is on another channel than the plan's".into());
                }
                _ => {}
            }
            let rx = num("rx_hz")?;
            if rx != rx_hz {
                return Err(format!(
                    "the radio receives on {} MHz now, the plan says {} MHz",
                    mhz(rx),
                    mhz(rx_hz)
                ));
            }
            if let Some(why) = split_refusal(cs) {
                return Err(why);
            }
        }
    }
    Ok(())
}

/// What the `features` view says is scanning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScanState {
    /// Nothing scanning, dual watch off (or the build has no scan).
    Off,
    /// `scan` is `zone`, `vfo` or `dual`.
    Scanning(String),
    /// Dual watch on: the two channels (`dual.a`, `dual.b`).
    Dual { a: String, b: String },
}

impl ScanState {
    /// Why a control command or a key-up must not go ahead; `None` when nothing is scanning.
    pub(crate) fn refusal(&self) -> Option<String> {
        match self {
            ScanState::Off => None,
            ScanState::Scanning(v) if v == "dual" => Some(
                "dual watch is on: turn it off on the radio first (the radio alternates between two channels)"
                    .into(),
            ),
            ScanState::Scanning(v) => Some(format!(
                "a {v} scan is running (`scan={v}`, the radio is scanning): turn it off on the radio first"
            )),
            ScanState::Dual { a, b } => Some(format!(
                "dual watch is on (A {a}, B {b}): turn it off on the radio first"
            )),
        }
    }

    /// One line for `live status`.
    pub(crate) fn text(&self) -> String {
        match self {
            ScanState::Off => "off".into(),
            ScanState::Scanning(v) => v.clone(),
            ScanState::Dual { a, b } => format!("dual (A {a}, B {b})"),
        }
    }
}

/// Reads the scan state from the `features` view. A missing key is an error, never "off".
pub(crate) fn scan_state(t: &mut dyn Transport, timeout: Duration) -> Result<ScanState, String> {
    let f = view::read_section(t, timeout, view::SECTION_FEATURES, "features")
        .map_err(|e| format!("reading the features view: {e}"))?;
    let built = match f.get("scan.built") {
        Some("0") => false,
        Some("1") => true,
        v => return Err(format!("the features view has scan.built={v:?}")),
    };
    // dual watch is built separately (`dual.built`) and its keys are printed whatever `scan.built` says: always read
    // them, a missing one is an error unless the build says it has no dual watch
    let dual_unbuilt = f.get("dual.built") == Some("0");
    let a = match f.get("dual.a") {
        Some(v) => v.to_string(),
        None if dual_unbuilt => "-".into(),
        None => return Err("the features view has no `dual.a` key".into()),
    };
    let b = match f.get("dual.b") {
        Some(v) => v.to_string(),
        None if dual_unbuilt => "-".into(),
        None => return Err("the features view has no `dual.b` key".into()),
    };
    let scan = match f.get("scan") {
        Some(v) => v.to_string(),
        None if !built => "off".into(),
        None => return Err("the features view has no `scan` key".into()),
    };
    if a != "-" {
        return Ok(ScanState::Dual { a, b });
    }
    if scan == "off" {
        Ok(ScanState::Off)
    } else {
        Ok(ScanState::Scanning(scan))
    }
}

/// The `features` view shows no scan running (`scan=off`, dual watch off), or the build has none (`scan.built=0`).
pub(crate) fn scan_off(t: &mut dyn Transport, timeout: Duration) -> Result<(), String> {
    match scan_state(t, timeout)?.refusal() {
        None => Ok(()),
        Some(why) => Err(format!(
            "{why}: the radio could key on another channel's frequency"
        )),
    }
}

// --- the checks before and after the confirmation ---

fn view_err(e: impl fmt::Display) -> OnAirError {
    refused(format!("reading the radio's view: {e}"))
}

/// Step 1 (module docs).
fn pre_checks<T: Transport>(s: &mut ControlSession<T>, plan: &TxPlan) -> Result<(), OnAirError> {
    if plan.keyups != 1 {
        return Err(refused("this frame makes exactly one key-up per test"));
    }
    // a time-out shorter than the hold only ends the keying sooner (the probe's 1000 ms under a 1200 ms hold)
    if plan.hold_ms == 0 || plan.max_ms == 0 || u32::from(plan.max_ms) > PTT_MAX_MS {
        return Err(refused(format!(
            "PTT held {} ms with a time-out of {} ms: both must be above 0, the time-out at most {PTT_MAX_MS} ms",
            plan.hold_ms, plan.max_ms
        )));
    }
    // the frames this test would send, each with a hazard-free seq: a value whose own bytes form a stream hazard is
    // refused now, not at PTT down
    let down = TxOp::Ptt {
        down: true,
        max_ms: plan.max_ms,
    };
    if let Err(e) = debug_frame(CMD_PTT, &down.payload(), 0) {
        return Err(refused(format!(
            "PTT down with max_ms {}: {e}",
            plan.max_ms
        )));
    }
    if plan.fence == PlanFence::OneFrequency
        && let Err(e) = debug_frame(CMD_RADIO, &TxOp::FenceOne(plan.hz).payload(), 0)
    {
        return Err(refused(format!(
            "the TX fence on {} MHz: {e}",
            mhz(plan.hz)
        )));
    }
    let st = s.status().map_err(view_err)?;
    where_plan_says(s, &st, plan, false)?;
    let timeout = s.timeout();
    scan_off(s.port(), timeout).map_err(refused)?;
    if plan.audio == Audio::TestTone {
        // RADIO op 33 replaces the DMR encoder's input only (debuglink_view_radio.c:375-384): in any other mode the
        // microphone would go on air under a plan that says test tone
        if plan.mode != "dmr" {
            return Err(refused(format!(
                "the plan uses the DMR test tone, and the radio is in {}: the tone is DMR only",
                plan.mode
            )));
        }
        let timeout = s.timeout();
        let f = view::read_features(s.port(), timeout).map_err(view_err)?;
        if !f.test_tone {
            return Err(refused(
                "the plan uses the DMR test tone, which this build does not have",
            ));
        }
    }
    if plan.audio == Audio::Burst {
        // RADIO op 23 is the FM transmitter's tone: on a DMR channel the firmware refuses it with the error beep
        if plan.mode != "fm" {
            return Err(refused(format!(
                "the plan uses the 1750 Hz tone burst, and the radio is in {}: the burst is FM only",
                plan.mode
            )));
        }
        let ms = burst_max_ms(plan).map_err(refused)?;
        if let Err(e) = debug_frame(
            CMD_RADIO,
            &TxOp::ToneBurst {
                on: true,
                max_ms: ms,
            }
            .payload(),
            0,
        ) {
            return Err(refused(format!("the tone burst with max_ms {ms}: {e}")));
        }
        let timeout = s.timeout();
        let f = view::read_features(s.port(), timeout).map_err(view_err)?;
        if !f.tone_burst {
            return Err(refused(
                "the plan uses the 1750 Hz tone burst, which this build does not have",
            ));
        }
    }
    nothing_pending(s, plan)
}

/// The burst's `max_ms`: the hold, within the firmware's 1-10 000 ms (`INPUT_INJECT_MAX_MS`).
fn burst_max_ms(plan: &TxPlan) -> Result<u16, String> {
    u16::try_from(plan.hold_ms)
        .ok()
        .filter(|ms| (1..=10_000).contains(ms))
        .ok_or_else(|| {
            format!(
                "a tone burst of {} ms: the radio takes 1-10000 ms",
                plan.hold_ms
            )
        })
}

/// Step 4 (module docs): the same checks again, the power at the lowest level, no timer due.
fn recheck<T: Transport>(s: &mut ControlSession<T>, plan: &TxPlan) -> Result<(), OnAirError> {
    let st = s.status().map_err(view_err)?;
    where_plan_says(s, &st, plan, true)?;
    let timeout = s.timeout();
    scan_off(s.port(), timeout).map_err(refused)?;
    nothing_pending(s, plan)?;
    timers_clear(s, plan)
}

/// The radio idle, on a channel, at the plan's frequency, mode, colour code and time slot and talk target, the
/// channel not RX-only (and, after the answer, the power still the lowest).
fn where_plan_says<T: Transport>(
    s: &mut ControlSession<T>,
    st: &LiveStatus,
    plan: &TxPlan,
    low_power: bool,
) -> Result<(), OnAirError> {
    match plan.place {
        Place::Channel => {
            if st.vfo {
                return Err(refused(
                    "the radio is on the VFO: an on-air test runs on a channel",
                ));
            }
        }
        Place::AsFound {
            rx_hz,
            vfo,
            zone_index,
            zone_pos,
            channel_number,
        } => {
            match (vfo, st.vfo) {
                (true, false) => {
                    return Err(refused(
                        "the radio left the VFO for a channel: the plan was the VFO",
                    ));
                }
                (false, true) => {
                    return Err(refused(
                        "the radio is on the VFO now: the plan was a channel",
                    ));
                }
                (false, false)
                    if (st.zone_index, st.zone_pos, st.channel_number)
                        != (zone_index, zone_pos, channel_number) =>
                {
                    return Err(refused(
                        "the radio is on another channel than the plan's: run the test again there",
                    ));
                }
                _ => {}
            }
            if st.rx_hz != rx_hz {
                return Err(refused(format!(
                    "the radio receives on {} MHz, the plan says {} MHz",
                    mhz(st.rx_hz),
                    mhz(rx_hz)
                )));
            }
            let timeout = s.timeout();
            let core = view::read_section(s.port(), timeout, view::SECTION_CORE, "core")
                .map_err(view_err)?;
            if let Some(why) = split_refusal(&core) {
                return Err(refused(why));
            }
        }
    }
    if st.state != "idle" {
        return Err(refused(format!(
            "the radio is not idle (state `{}`): try again when the channel is quiet",
            st.state
        )));
    }
    if st.tx_hz != plan.hz || st.mode != plan.mode {
        return Err(refused(format!(
            "the radio is on {} MHz {}, the plan says {} MHz {}",
            mhz(st.tx_hz),
            st.mode,
            mhz(plan.hz),
            plan.mode
        )));
    }
    if st.cc != plan.cc || st.ts != plan.ts {
        let show = |v: Option<u32>| v.map_or("none".to_string(), |v| v.to_string());
        return Err(refused(format!(
            "the radio's colour code / time slot is {} / {}, the plan says {} / {}",
            show(st.cc),
            show(st.ts),
            show(plan.cc),
            show(plan.ts)
        )));
    }
    if low_power && st.power != 0 {
        return Err(refused(format!(
            "the power is `{}` again, not the lowest level",
            st.power_name
        )));
    }
    let timeout = s.timeout();
    let ch = view::read_channel(s.port(), timeout).map_err(view_err)?;
    if ch.rx_only {
        return Err(refused(format!("channel `{}` is receive-only", ch.name)));
    }
    if ch.tx_hz != plan.hz {
        return Err(refused(format!(
            "the channel view shows TX {} MHz, the plan says {} MHz",
            mhz(ch.tx_hz),
            mhz(plan.hz)
        )));
    }
    if let Some((id, private)) = plan.target {
        let d = view::read_dmr(s.port(), timeout).map_err(view_err)?;
        if (d.target_id, d.target_private) != (id, private) {
            return Err(refused(format!(
                "the radio's talk target is {} ({}), the plan says {id}",
                d.target_id,
                if d.target_private { "private" } else { "group" }
            )));
        }
        if d.own_id == id {
            return Err(refused(match plan.place {
                Place::Channel => {
                    "the talk target is the radio's own DMR ID: an echo could not be told from our own transmission"
                }
                Place::AsFound { .. } => {
                    "the talk target is the radio's own DMR ID: a call to itself; set another talk target first"
                }
            }));
        }
    }
    Ok(())
}

/// The `core` view's `split` (talkaround or reverse, upstream's radio-features.md 6.3), for a test that keys where
/// the radio is: either moves the transmitter off the channel's own pair, and the firmware the radio runs (the fork)
/// has neither, so how it reaches the fence could not be checked: refused. No `split` key (the fork) or `0`: off. A
/// value rf-tui does not know is refused, never taken as off.
pub fn split_refusal(core: &view::Section) -> Option<String> {
    let what = match core.get("split") {
        None | Some("0") => return None,
        Some("1") => "talkaround is on (split=1)".to_string(),
        Some("2") => "reverse is on (split=2)".to_string(),
        Some(v) => {
            format!("the view's talkaround / reverse state is `split={v}`, not one rf-tui knows")
        }
    };
    Some(format!(
        "{what}: the frequency the radio keys with it on was not checked against the TX fence; turn it off at the \
         radio first"
    ))
}

/// Nothing the radio would send by itself waiting: the fence's one-frequency list lets any keying through while it
/// is open.
fn nothing_pending<T: Transport>(
    s: &mut ControlSession<T>,
    _plan: &TxPlan,
) -> Result<(), OnAirError> {
    let timeout = s.timeout();
    let p = view::read_pending(s.port(), timeout).map_err(view_err)?;
    if p.any() {
        let mut what = Vec::new();
        if p.data {
            what.push("DMR data (SMS, a signal or an ARS registration)");
        }
        if p.emergency {
            what.push("an emergency (em.state not idle)");
        }
        if p.aprs {
            what.push("APRS (a beacon or a message)");
        }
        if p.roam {
            what.push("roaming (a site search or survey)");
        }
        return Err(refused(format!(
            "the radio has its own traffic waiting: {}. The open fence would let it through on the test frequency; \
             try again when it is done",
            what.join(", ")
        )));
    }
    Ok(())
}

/// No timed transmission of the radio's own (an APRS beacon, an ARS registration) due within the test's window.
fn timers_clear<T: Transport>(s: &mut ControlSession<T>, plan: &TxPlan) -> Result<(), OnAirError> {
    let timeout = s.timeout();
    let within = plan.timer_window_ms();
    let aprs = view::read_section(s.port(), timeout, view::SECTION_APRS, "aprs")
        .and_then(|x| view::parse_aprs_next_s(&x))
        .map_err(view_err)?;
    if let Some(n) = aprs
        && u64::from(n) * 1000 <= u64::from(within)
    {
        return Err(refused(format!(
            "an APRS beacon is due in {n} s, inside the test's window ({}): try again after it",
            secs(within)
        )));
    }
    let ars = view::read_section(s.port(), timeout, view::SECTION_DMR_DATA, "dmr_data")
        .and_then(|x| view::parse_ars_next_ms(&x))
        .map_err(view_err)?;
    if let Some(at) = ars {
        let now = view::read_link(s.port(), timeout)
            .map_err(view_err)?
            .uptime_ms as u32;
        let due_in = at.wrapping_sub(now) as i32;
        if i64::from(due_in) <= i64::from(within) {
            return Err(refused(format!(
                "a DMR ARS registration is due {}, inside the test's window ({}): try again after it",
                if due_in <= 0 {
                    "now".to_string()
                } else {
                    format!("in {}", secs(due_in as u32))
                },
                secs(within)
            )));
        }
    }
    Ok(())
}

/// Step 2 (module docs): RADIO op 7 one step down at a time, each seen in the view, to the lowest level. The text
/// for the plan.
fn set_lowest_power<T: Transport>(s: &mut ControlSession<T>) -> Result<String, OnAirError> {
    let mut st = s.status().map_err(view_err)?;
    for _ in 0..st.power_count.max(1) {
        if st.power == 0 {
            break;
        }
        let want = st.power - 1;
        s.command(|g| g.radio(RadioOp::Power(-1)))
            .map_err(|e| match e {
                SessionError::FenceLost(_) => OnAirError::Session(e),
                e => refused(format!("stepping the power down: {e}")),
            })?;
        let mut seen = false;
        for _ in 0..TRIES {
            st = s.status().map_err(view_err)?;
            if st.power == want {
                seen = true;
                break;
            }
        }
        if !seen {
            return Err(refused(format!(
                "the radio's view does not show the lower power level (it shows `{}`)",
                st.power_name
            )));
        }
    }
    if st.power != 0 {
        return Err(refused(format!(
            "the power could not be set to the lowest level (the view shows `{}`)",
            st.power_name
        )));
    }
    Ok(format!(
        "{} (level 1 of {}, the lowest; set for this test and read back from the radio)",
        st.power_name, st.power_count
    ))
}

// --- the fence lifted ---

/// `live tx-fence off`: RADIO op 35 `[0, 0]` through the transmit guard, with the operator's confirmation, then the
/// `core` view read back: `Ok` only when it shows `txlim=off`. The only path in rf-tui that leaves the fence off.
pub fn lift_fence<T: Transport>(
    session: &mut ControlSession<T>,
    ok: OperatorOk,
) -> Result<(), String> {
    let timeout = session.timeout();
    session
        .transmit(permit(ok), |tx| tx.fence_off())
        .map_err(|e: LiveError| format!("the radio did not take it: {e}"))?;
    let c = view::read_core(session.port(), timeout)
        .map_err(|e| format!("sent, but the core view could not be read back: {e}"))?;
    match c.fence {
        Fence::Off => Ok(()),
        f => Err(format!("sent, but the core view shows the fence as {f:?}")),
    }
}
