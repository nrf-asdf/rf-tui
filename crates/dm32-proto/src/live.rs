//! Live control of the radio over the debug link: the two permission classes above the read-only guard.
//!
//! - [`ControlGuard`]: the reads [`guard::allowed`] takes, plus KEY (kinds 0, 2 and 3, actions up, down and back
//!   only) and the RADIO ops on the control list ([`RadioOp`]), including the TX fence set to block every
//!   transmission. Built only from a [`ControlPermit`], which only the module that confirmed the fence may mint.
//! - [`TxGuard`]: wraps a `ControlGuard` and additionally sends PTT, RADIO op 33 (the DMR test tone), RADIO op 35
//!   with exactly one frequency and RADIO op 35 lifting the fence (`[35, 0, 0]`, `live tx-fence off`) ([`TxOp`]).
//!   Built only from a [`TxPermit`], which only the module that took the operator's typed confirmation may mint.
//! - [`block_all`]: the TX fence set to block everything, through a plain [`ReadOnlyGuard`]. It needs no permit: it
//!   can only take transmission away, and the fence has to be in place before a `ControlPermit` can exist.
//!
//! Every frame is checked twice before it leaves: the typed op against its allowlist, then the whole frame again at
//! the write ([`control_allowed`], [`tx_allowed`]: command, payload shape and values, length field, CRC, and no
//! stream hazard), so a frame built any other way is refused at the wire too. Each frame's seq is chosen so that
//! the frame holds no [`stream_hazard`] ([`debug_frame`]); a payload whose own bytes hold one has no clean frame and
//! is refused. Frames are [`MIN_WRITE_GAP`] apart, as the read-only guard keeps them, which also covers the
//! firmware's one RADIO request per 20 ms.
//!
//! Frame layouts are `rfoundry_debug.py`'s (`key`, `key_hold`, `wake`, `ptt`, `radio`, `tx_limit`), little endian.
//!
//! **What this does not do.** It stops a careless caller, not a determined one (see [`guard::WritePermit`] for the
//! layered protection, which these permits share, and `tests/permit_callers.rs` for the scan). It does not check the
//! radio's state: that the fence still blocks before each command (a restart clears it), and that the radio is on
//! the home screen before a key, are the control module's checks, made with GET_VIEW. Nor does it release PTT when
//! a `TxGuard` is dropped: the firmware's PTT time-out (`max_ms`, at most 10 s) is the net under a caller that dies.

use crate::cps::stream_hazard;
use crate::debuglink::{FrameError, encode};
use crate::guard::{self, MIN_WRITE_GAP, REPLY_TIMEOUT, ReadOnlyGuard, debug_parts};
use crate::session::{DebugLink, LinkError};
use crate::transport::Transport;
use std::fmt;
use std::io;
use std::time::{Duration, Instant};

/// KEY (debuglink.md 3.4): kind u8 + arguments.
pub const CMD_KEY: u8 = 0x06;
/// PTT (3.5): down u8, max ms u16.
pub const CMD_PTT: u8 = 0x07;
/// RADIO (3.8): op u8 + arguments.
pub const CMD_RADIO: u8 = 0x0A;

const KIND_GESTURE: u8 = 0;
const KIND_WAKE: u8 = 2;
const KIND_HOLD: u8 = 3;
/// The firmware caps every key hold, and every PTT time-out, at 10 s.
const HOLD_MAX_MS: u16 = 10_000;
const PTT_MAX_MS: u16 = 10_000;

const OP_SCAN: u8 = 20;
const OP_VOLUME: u8 = 30;
const OP_TONE_BURST: u8 = 23;
const OP_TEST_TONE: u8 = 33;
const OP_FENCE: u8 = 35;
const OP_VOICE_CAPTURE: u8 = 41;
const VOLUME_MAX: u8 = 16;
const VOLUME_KNOB: u8 = 0xFF;
const CAPTURE_MAX: u8 = 32;
const DMR_PRIVATE: u32 = 1 << 24;
const DMR_ID_MAX: u32 = DMR_PRIVATE - 1;
/// Op 31's "keep" for mode and colour code.
const KEEP: u8 = 0xFF;

/// The first seq hint, as the debug-link session's.
const FIRST_SEQ: u8 = 0x41;

/// The KEY actions a script may send: the ones that move between channels or leave a screen. Select, the digits,
/// quick, context, PTT, emergency and the user keys are not here, so no key press can reach a menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum KeyAction {
    Up = 1,
    Down = 2,
    Back = 6,
}

/// KEY kind 0 gestures a script may send (REPEAT and the raw DOWN / UP edges are not here).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Gesture {
    Press = 0,
    Long = 1,
}

/// One KEY request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// Kind 0 `<BBBb`: action, gesture, value 0.
    Gesture(KeyAction, Gesture),
    /// Kind 2: wake the backlight (the UI drops the first key after it went off).
    Wake,
    /// Kind 3 `<BBH`: hold the action's key for ms (at most 10 000).
    Hold(KeyAction, u16),
}

impl Key {
    pub fn payload(&self) -> Vec<u8> {
        match *self {
            Key::Gesture(a, g) => vec![KIND_GESTURE, a as u8, g as u8, 0],
            Key::Wake => vec![KIND_WAKE],
            Key::Hold(a, ms) => {
                let mut p = vec![KIND_HOLD, a as u8];
                p.extend_from_slice(&ms.to_le_bytes());
                p
            }
        }
    }
}

/// RADIO op 20's commands a script may send: the ones that end a scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ScanStop {
    /// Stay where the scan is.
    Stop = 0,
    /// Back to where it started.
    Cancel = 4,
}

/// The RADIO ops on the control list (spec 5.1), with their arguments; [`encode`](Self::encode) gives the op byte
/// and the arguments as `rfoundry_debug.py` packs them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadioOp {
    /// 1: next (+) / previous (-) channel in the zone.
    ChannelStep(i8),
    /// 2: position in the zone, 0-based.
    ZonePos(u16),
    /// 3: zone index.
    Zone(u16),
    /// 4: VFO on / off.
    Vfo(bool),
    /// 5: VFO frequency, Hz.
    VfoSet(u32),
    /// 6: VFO step.
    VfoStep(i8),
    /// 7: power level step (temporary on a channel).
    Power(i8),
    /// 8: squelch step.
    Squelch(i8),
    /// 9: 12.5 kHz (`wide` false) or 25 kHz.
    Bandwidth { wide: bool },
    /// 10: which 1 TX, 2 RX, 3 both; kind 0 none, 1 CTCSS (Hz x 10), 2 DCS, 3 DCS inverted.
    Tone { which: u8, kind: u8, value: u16 },
    /// 11: monitor (open squelch) on / off.
    Monitor(bool),
    /// 12: clear temporary changes.
    ClearTemporary,
    /// 15: DMR talk target (24-bit ID or talkgroup; the guard refuses a larger one).
    DmrTarget { id: u32, private: bool },
    /// 16: a codeplug contact as the talk target.
    DmrContact(u16),
    /// 17: talk to the last call heard.
    DmrCallBack,
    /// 18: back to the channel's talk target.
    DmrTargetClear,
    /// 20: end a scan.
    Scan(ScanStop),
    /// 30: speaker volume step 0-16, or 0xFF back to the knob.
    Volume(u8),
    /// 31: mode (0xFF keep), colour code (0xFF keep), timeslot (0 keep).
    Mode { mode: u8, cc: u8, ts: u8 },
    /// 32: copy the channel on view to the VFO.
    VfoCopy,
    /// 41: capture the next n received voice frames (at most 32; 0 stops). Receive only.
    VoiceCapture(u8),
    /// 35 `[1, 0]`: the TX fence, blocking every transmission.
    FenceBlock,
}

impl RadioOp {
    /// Op 10 for a typed tone.
    pub fn tone(which: crate::subtone::Which, t: dm32_codeplug::fields::Tone) -> RadioOp {
        let (kind, value) = crate::subtone::kind_value(&t);
        RadioOp::Tone {
            which: which as u8,
            kind,
            value,
        }
    }

    /// Op byte + arguments.
    pub fn encode(&self) -> Vec<u8> {
        fn with(op: u8, args: &[u8]) -> Vec<u8> {
            let mut v = vec![op];
            v.extend_from_slice(args);
            v
        }
        match *self {
            RadioOp::ChannelStep(d) => with(1, &d.to_le_bytes()),
            RadioOp::ZonePos(p) => with(2, &p.to_le_bytes()),
            RadioOp::Zone(i) => with(3, &i.to_le_bytes()),
            RadioOp::Vfo(on) => with(4, &[u8::from(on)]),
            RadioOp::VfoSet(hz) => with(5, &hz.to_le_bytes()),
            RadioOp::VfoStep(d) => with(6, &d.to_le_bytes()),
            RadioOp::Power(d) => with(7, &d.to_le_bytes()),
            RadioOp::Squelch(d) => with(8, &d.to_le_bytes()),
            RadioOp::Bandwidth { wide } => with(9, &[u8::from(wide)]),
            RadioOp::Tone { which, kind, value } => {
                let v = value.to_le_bytes();
                with(10, &[which, kind, v[0], v[1]])
            }
            RadioOp::Monitor(on) => with(11, &[u8::from(on)]),
            RadioOp::ClearTemporary => vec![12],
            RadioOp::DmrTarget { id, private } => {
                let t = (id & DMR_ID_MAX) | if private { DMR_PRIVATE } else { 0 };
                with(15, &t.to_le_bytes())
            }
            RadioOp::DmrContact(i) => with(16, &i.to_le_bytes()),
            RadioOp::DmrCallBack => vec![17],
            RadioOp::DmrTargetClear => vec![18],
            RadioOp::Scan(c) => vec![OP_SCAN, c as u8],
            RadioOp::Volume(s) => vec![OP_VOLUME, s],
            RadioOp::Mode { mode, cc, ts } => vec![31, mode, cc, ts],
            RadioOp::VfoCopy => vec![32],
            RadioOp::VoiceCapture(n) => vec![OP_VOICE_CAPTURE, n],
            RadioOp::FenceBlock => vec![OP_FENCE, 1, 0],
        }
    }
}

/// The TX fence set to block every transmission (RADIO op 35, `[1, 0]`).
pub fn fence_block_frame() -> RadioOp {
    RadioOp::FenceBlock
}

/// What only a [`TxGuard`] sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxOp {
    /// RADIO op 35 `<BBI>`: no block, the radio keys only on this one frequency (Hz).
    FenceOne(u32),
    /// RADIO op 33: the DMR voice test signal in place of the mic (on) or the mic again.
    TestTone(bool),
    /// RADIO op 23: the steady 1750 Hz tone in place of the mic on an FM channel, keying the radio up while on. The
    /// radio ends it by itself `max_ms` after it started (`[23, 1, lo, hi]`); off is `[23, 0]` and carries no time-out.
    ToneBurst { on: bool, max_ms: u16 },
    /// RADIO op 35 `[0, 0]`: no block and no list, the fence lifted: the radio may transmit anywhere again
    /// (`live tx-fence off`).
    FenceOff,
    /// PTT `<BH>`: hold (down) or release, with the firmware's time-out (at most 10 000 ms).
    Ptt { down: bool, max_ms: u16 },
}

impl TxOp {
    /// PTT up as `rfoundry_debug.py`'s `ptt(False)` sends it: `max_ms` 10 000, payload `[0x00, 0x10, 0x27]`.
    pub fn release() -> TxOp {
        TxOp::Ptt {
            down: false,
            max_ms: PTT_MAX_MS,
        }
    }

    pub fn cmd(&self) -> u8 {
        match self {
            TxOp::Ptt { .. } => CMD_PTT,
            TxOp::FenceOne(_) | TxOp::TestTone(_) | TxOp::ToneBurst { .. } | TxOp::FenceOff => {
                CMD_RADIO
            }
        }
    }

    pub fn payload(&self) -> Vec<u8> {
        match *self {
            TxOp::FenceOne(hz) => {
                let mut p = vec![OP_FENCE, 0, 1];
                p.extend_from_slice(&hz.to_le_bytes());
                p
            }
            TxOp::TestTone(on) => vec![OP_TEST_TONE, u8::from(on)],
            TxOp::ToneBurst { on: true, max_ms } => {
                let mut p = vec![OP_TONE_BURST, 1];
                p.extend_from_slice(&max_ms.to_le_bytes());
                p
            }
            TxOp::ToneBurst { on: false, .. } => vec![OP_TONE_BURST, 0],
            TxOp::FenceOff => vec![OP_FENCE, 0, 0],
            TxOp::Ptt { down, max_ms } => {
                let mut p = vec![u8::from(down)];
                p.extend_from_slice(&max_ms.to_le_bytes());
                p
            }
        }
    }
}

// --- the allowlists ---

fn bool_byte(b: u8) -> bool {
    b <= 1
}

fn key_action(a: u8) -> bool {
    [KeyAction::Up, KeyAction::Down, KeyAction::Back]
        .iter()
        .any(|k| *k as u8 == a)
}

fn key_ok(p: &[u8]) -> bool {
    match p {
        [KIND_GESTURE, a, g, 0] => {
            key_action(*a) && (*g == Gesture::Press as u8 || *g == Gesture::Long as u8)
        }
        [KIND_WAKE] => true,
        [KIND_HOLD, a, lo, hi] => {
            key_action(*a) && (1..=HOLD_MAX_MS).contains(&u16::from_le_bytes([*lo, *hi]))
        }
        _ => false,
    }
}

/// RADIO payloads on the control list: the op, its exact argument length, and every bounded value debuglink.md 3.8
/// gives (on / off bytes, the tone's which and type, the scan command, volume, mode / colour code / timeslot, the
/// capture count, the DMR target's 25 bits). Unbounded values (a frequency, a position, a tone's value) are the
/// radio core's to refuse.
fn radio_control_ok(p: &[u8]) -> bool {
    let Some((&op, a)) = p.split_first() else {
        return false;
    };
    match op {
        1 | 6 | 7 | 8 => a.len() == 1,
        2 | 3 | 16 => a.len() == 2,
        4 | 9 | 11 => matches!(a, [b] if bool_byte(*b)),
        5 => a.len() == 4,
        // which 1 TX, 2 RX, 3 both; type 0 none, 1 CTCSS, 2 DCS, 3 DCS inverted
        10 => matches!(a, [w, k, _, _] if (1..=3).contains(w) && *k <= 3),
        12 | 17 | 18 | 32 => a.is_empty(),
        15 => matches!(a, [x, y, z, w] if u32::from_le_bytes([*x, *y, *z, *w]) < 2 * DMR_PRIVATE),
        OP_SCAN => matches!(a, [c] if *c == ScanStop::Stop as u8 || *c == ScanStop::Cancel as u8),
        OP_VOLUME => matches!(a, [s] if *s <= VOLUME_MAX || *s == VOLUME_KNOB),
        // mode 0-4 (FM, DMR, P25, NXDN, YSF) or 0xFF keep; colour code 0-15 or 0xFF keep; timeslot 1, 2 or 0 keep
        31 => {
            matches!(a, [m, cc, ts] if (*m <= 4 || *m == KEEP) && (*cc <= 15 || *cc == KEEP) && *ts <= 2)
        }
        OP_VOICE_CAPTURE => matches!(a, [n] if *n <= CAPTURE_MAX),
        OP_FENCE => a == [1, 0],
        _ => false,
    }
}

fn control_payload_ok(cmd: u8, p: &[u8]) -> bool {
    match cmd {
        CMD_KEY => key_ok(p),
        CMD_RADIO => radio_control_ok(p),
        _ => false,
    }
}

fn tx_payload_ok(cmd: u8, p: &[u8]) -> bool {
    match (cmd, p) {
        (CMD_PTT, [down, lo, hi]) => {
            bool_byte(*down) && (1..=PTT_MAX_MS).contains(&u16::from_le_bytes([*lo, *hi]))
        }
        (CMD_RADIO, [OP_TEST_TONE, on]) => bool_byte(*on),
        // on with a time-out of 1-10 000 ms (as PTT: no "no limit"), or off with nothing after it
        (CMD_RADIO, [OP_TONE_BURST, 1, lo, hi]) => {
            (1..=PTT_MAX_MS).contains(&u16::from_le_bytes([*lo, *hi]))
        }
        (CMD_RADIO, [OP_TONE_BURST, 0]) => true,
        // no block flag, exactly one frequency
        (CMD_RADIO, [OP_FENCE, 0, 1, _, _, _, _]) => true,
        // no block flag, no frequency: the fence lifted
        (CMD_RADIO, [OP_FENCE, 0, 0]) => true,
        _ => false,
    }
}

fn frame_ok(frame: &[u8], payload_ok: fn(u8, &[u8]) -> bool) -> bool {
    debug_parts(frame).is_some_and(|(cmd, p)| payload_ok(cmd, p)) && stream_hazard(frame).is_none()
}

/// The control allowlist, on a whole frame: KEY kinds 0 / 2 / 3 with an allowed action, a RADIO op on the control
/// list (op 20 stop or cancel only, op 35 block-all only), a valid frame, no stream hazard. Nothing else.
pub fn control_allowed(frame: &[u8]) -> bool {
    frame_ok(frame, control_payload_ok)
}

/// The transmit allowlist, on a whole frame: PTT (time-out 1-10 000 ms), RADIO op 33, RADIO op 23 (burst on with a
/// time-out of 1-10 000 ms, or off), RADIO op 35 with exactly one frequency or lifting the fence (`[35, 0, 0]`), a
/// valid frame, no stream hazard. Nothing else (the control ops go through the [`ControlGuard`]).
pub fn tx_allowed(frame: &[u8]) -> bool {
    frame_ok(frame, tx_payload_ok)
}

fn read_allowed(frame: &[u8]) -> bool {
    guard::allowed(frame) && stream_hazard(frame).is_none()
}

fn fence_block_allowed(frame: &[u8]) -> bool {
    debug_parts(frame).is_some_and(|(cmd, p)| cmd == CMD_RADIO && p == [OP_FENCE, 1, 0])
        && stream_hazard(frame).is_none()
}

// --- frames and errors ---

#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    #[error("refused by the {guard} guard: {what}; nothing was sent")]
    Refused { guard: &'static str, what: String },
    #[error(
        "not sent: byte {offset} of the frame would start {pattern} whatever its seq, if the radio lost the frame's start or stalled there"
    )]
    StreamHazard {
        offset: usize,
        pattern: &'static str,
    },
    #[error("debug link: command 0x{cmd:02X} answered too short")]
    ShortReply { cmd: u8 },
    #[error("debug link: {0}")]
    Encode(FrameError),
    #[error(transparent)]
    Link(#[from] LinkError),
}

/// The frame for `cmd` and `payload` with the first seq from `hint` on (wrapping) that leaves it free of every
/// [`stream_hazard`]: `(seq, frame)`. A payload whose own bytes hold a hazard has none: [`LiveError::StreamHazard`].
pub fn debug_frame(cmd: u8, payload: &[u8], hint: u8) -> Result<(u8, Vec<u8>), LiveError> {
    let mut first = None;
    for i in 0..=255u8 {
        let seq = hint.wrapping_add(i);
        let frame = encode(cmd, seq, payload).map_err(LiveError::Encode)?;
        match stream_hazard(&frame) {
            None => return Ok((seq, frame)),
            Some(h) => {
                first.get_or_insert(h);
            }
        }
    }
    // 256 tries each found a hazard, so `first` is set; no panic on this path either way (the on-air frame relies
    // on nothing here unwinding)
    let (offset, pattern) = first.unwrap_or((0, "a stream hazard"));
    Err(LiveError::StreamHazard { offset, pattern })
}

/// The port as one guard sees it: every write checked against that guard's allowlist and [`MIN_WRITE_GAP`] after
/// the last.
struct Wire<'a, T: Transport> {
    inner: &'a mut T,
    last_write_end: &'a mut Option<Instant>,
    allow: fn(&[u8]) -> bool,
    guard: &'static str,
}

impl<T: Transport> Transport for Wire<'_, T> {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if !(self.allow)(bytes) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("refused by the {} guard", self.guard),
            ));
        }
        if let Some(t) = *self.last_write_end {
            let left = MIN_WRITE_GAP.saturating_sub(t.elapsed());
            if !left.is_zero() {
                std::thread::sleep(left);
            }
        }
        let r = self.inner.write_all(bytes);
        // Restamp even on failure: a partial write may have reached the wire.
        *self.last_write_end = Some(Instant::now());
        r
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}

/// One request through `allow`: the typed check, a hazard-free seq from `*seq` on, the frame checked again at the
/// write, and the reply matched by seq. Returns the reply after the status byte.
#[allow(clippy::too_many_arguments)]
fn request<T: Transport>(
    inner: &mut T,
    last_write_end: &mut Option<Instant>,
    seq: &mut u8,
    timeout: Duration,
    guard: &'static str,
    payload_ok: fn(u8, &[u8]) -> bool,
    allow: fn(&[u8]) -> bool,
    cmd: u8,
    payload: &[u8],
    what: &dyn fmt::Debug,
) -> Result<Vec<u8>, LiveError> {
    if !payload_ok(cmd, payload) {
        return Err(LiveError::Refused {
            guard,
            what: format!("{what:?}"),
        });
    }
    let (s, _) = debug_frame(cmd, payload, *seq)?;
    *seq = s.wrapping_add(1);
    let mut wire = Wire {
        inner,
        last_write_end,
        allow,
        guard,
    };
    Ok(DebugLink::new(&mut wire, timeout)
        .with_seq(s)
        .request(cmd, payload)?)
}

/// Set the TX fence to block every transmission, through the read-only guard of an open port, and wait for the
/// radio's answer. The one live command that needs no permit: it can only take transmission away, and it has to be
/// sent before the fence can be confirmed and a [`ControlPermit`] minted. Confirm it with GET_VIEW `core` (`txlim`).
pub fn block_all<T: Transport>(
    port: &mut ReadOnlyGuard<T>,
    timeout: Duration,
) -> Result<(), LiveError> {
    let (inner, last) = port.parts_mut();
    let op = RadioOp::FenceBlock;
    let mut seq = FIRST_SEQ;
    request(
        inner,
        last,
        &mut seq,
        timeout,
        "fence",
        |cmd, p| cmd == CMD_RADIO && p == [OP_FENCE, 1, 0],
        fence_block_allowed,
        CMD_RADIO,
        &op.encode(),
        &op,
    )
    .map(drop)
}

// --- the permits ---

/// The proof a [`ControlPermit`] is minted from: a value of a type that implements this exists only once the TX
/// fence has been set to block every transmission and confirmed in the `core` view (spec 5.2).
///
/// # Safety
///
/// Not memory safety: radio safety. Implement it only for a private type that the control module constructs after
/// it read the fence back as blocking, and nowhere else. The one implementor that ships lives in
/// `crates/rf-tui/src/control.rs`, and nothing else implements it, tests included: tests build their guard with
/// `ControlGuard::new_for_test` (feature `test-util`), which takes no permit and no serial port. The layers that hold
/// this are [`guard::WritePermit`]'s, checked by `tests/permit_callers.rs`.
#[allow(unsafe_code)] // declaring it, which is the point; implementing it is what the lints fence
pub unsafe trait FenceConfirmed {}

/// Permission to build one [`ControlGuard`]. Not `Clone`, not `Copy`, no `Default`: consumed by
/// [`ControlGuard::new`]. Who can make one, and what that does not stop: [`guard::WritePermit`].
#[must_use = "a permit does nothing until a ControlGuard is built with it"]
pub struct ControlPermit {
    _sealed: (),
}

impl ControlPermit {
    /// Mint a permit from the fence's proof. Only `crates/rf-tui/src/control.rs` may call this.
    pub fn new<F: FenceConfirmed>(proof: F) -> Self {
        drop(proof);
        Self { _sealed: () }
    }
}

impl fmt::Debug for ControlPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ControlPermit")
    }
}

/// The proof a [`TxPermit`] is minted from: a value of a type that implements this exists only once the operator
/// typed `transmit` at a real terminal (stdin and stdout a tty) for one named on-air test (spec 5.4).
///
/// # Safety
///
/// Not memory safety: radio safety, and the operator's licence. Implement it only for a private type that the on-air
/// test module constructs after the operator's typed confirmation, and nowhere else: the one implementor that ships
/// lives in `crates/rf-tui/src/onair.rs`. No `--yes`, environment variable or script may stand in for it. A test
/// way in, when there is one, takes a test token and only a `TestTransport`, as `ControlGuard::new_for_test` does,
/// and is policed by the same scan.
#[allow(unsafe_code)] // declaring it, which is the point; implementing it is what the lints fence
pub unsafe trait OperatorConfirmed {}

/// Permission to build one [`TxGuard`]. Not `Clone`, not `Copy`, no `Default`: consumed by [`TxGuard::new`], so one
/// confirmation buys one transmit session. Who can make one, and what that does not stop: [`guard::WritePermit`].
#[must_use = "a permit does nothing until a TxGuard is built with it"]
pub struct TxPermit {
    _sealed: (),
}

impl TxPermit {
    /// Mint a permit from the operator's proof. Only `crates/rf-tui/src/onair.rs` may call this.
    pub fn new<O: OperatorConfirmed>(proof: O) -> Self {
        drop(proof);
        Self { _sealed: () }
    }
}

impl fmt::Debug for TxPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TxPermit")
    }
}

// --- the guards ---

/// The read-only guard plus the control list: keys that move between channels or leave a screen, and the RADIO
/// ops that change what the radio receives on (never stored settings, never a transmission). See the module docs.
///
/// Built from the read-only guard of an already open port (so [`crate::serial::open_readonly`] stays the only way to
/// open one) and a [`ControlPermit`]. The typed requests wait for the radio's answer and return an error for any
/// status but OK. The raw [`Transport::write_all`] takes only what [`guard::allowed`] takes (reads), and only
/// without a stream hazard, so GET_VIEW and the other reads go through a `DebugLink` over this guard.
pub struct ControlGuard<T: Transport> {
    inner: T,
    last_write_end: Option<Instant>,
    seq: u8,
    reply_timeout: Duration,
}

impl<T: Transport> ControlGuard<T> {
    pub fn new(port: ReadOnlyGuard<T>, permit: ControlPermit) -> Self {
        drop(permit);
        Self::build(port)
    }

    /// The tests' way in: no permit, the test token, and only a [`guard::TestTransport`] (never a serial port).
    /// Feature `test-util` only.
    #[cfg(feature = "test-util")]
    pub fn new_for_test(port: ReadOnlyGuard<T>, _token: crate::testutil::TestGates) -> Self
    where
        T: guard::TestTransport,
    {
        Self::build(port)
    }

    fn build(port: ReadOnlyGuard<T>) -> Self {
        let (inner, last_write_end) = port.into_parts();
        Self {
            inner,
            last_write_end,
            seq: FIRST_SEQ,
            reply_timeout: REPLY_TIMEOUT,
        }
    }

    /// How long each typed request waits for its answer.
    pub fn with_reply_timeout(mut self, d: Duration) -> Self {
        self.reply_timeout = d;
        self
    }

    /// The transport, to read what a test recorded. Feature `test-util` only.
    #[cfg(feature = "test-util")]
    pub fn transport(&self) -> &T {
        &self.inner
    }

    fn control(
        &mut self,
        cmd: u8,
        payload: &[u8],
        what: &dyn fmt::Debug,
    ) -> Result<Vec<u8>, LiveError> {
        request(
            &mut self.inner,
            &mut self.last_write_end,
            &mut self.seq,
            self.reply_timeout,
            "control",
            control_payload_ok,
            control_allowed,
            cmd,
            payload,
            what,
        )
    }

    /// KEY kind 0: `action` with `gesture`. The firmware answers busy while an injected key is still held.
    pub fn key(&mut self, action: KeyAction, gesture: Gesture) -> Result<(), LiveError> {
        let k = Key::Gesture(action, gesture);
        self.control(CMD_KEY, &k.payload(), &k).map(drop)
    }

    /// KEY kind 2: wake the backlight.
    pub fn wake(&mut self) -> Result<(), LiveError> {
        self.control(CMD_KEY, &Key::Wake.payload(), &Key::Wake)
            .map(drop)
    }

    /// KEY kind 3: hold `action`'s key for `ms` (1-10 000).
    pub fn hold(&mut self, action: KeyAction, ms: u16) -> Result<(), LiveError> {
        let k = Key::Hold(action, ms);
        self.control(CMD_KEY, &k.payload(), &k).map(drop)
    }

    /// One RADIO op on the control list.
    /// A DMR target above 24 bits is refused (the encoding would mask it to another ID).
    pub fn radio(&mut self, op: RadioOp) -> Result<(), LiveError> {
        if let RadioOp::DmrTarget { id, .. } = op
            && id > DMR_ID_MAX
        {
            return Err(LiveError::Refused {
                guard: "control",
                what: format!("DMR target {id} is over 24 bits"),
            });
        }
        self.control(CMD_RADIO, &op.encode(), &op).map(drop)
    }

    /// The TX fence set to block every transmission. Confirm it with GET_VIEW `core` (`txlim`).
    pub fn block_fence(&mut self) -> Result<(), LiveError> {
        self.radio(fence_block_frame())
    }
}

impl<T: Transport> Transport for ControlGuard<T> {
    /// Reads only (the read-only [`guard::allowed`] list), nothing with a stream hazard.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        Wire {
            inner: &mut self.inner,
            last_write_end: &mut self.last_write_end,
            allow: read_allowed,
            guard: "control (read path)",
        }
        .write_all(bytes)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}

/// A [`ControlGuard`] that may also transmit: PTT, the DMR test tone, the fence lifted to one frequency or lifted
/// altogether. Built from a `ControlGuard` and a [`TxPermit`]; [`into_control`](Self::into_control) gives the control
/// guard back. The control ops are not reachable through it, except [`block_fence`](Self::block_fence), which can
/// only take transmission away; reads are, through [`Transport`].
///
/// Dropping it does not release PTT or re-block the fence: the caller does both on every exit path, and the
/// firmware's PTT time-out is the net under a caller that cannot.
pub struct TxGuard<T: Transport> {
    control: ControlGuard<T>,
}

impl<T: Transport> TxGuard<T> {
    pub fn new(control: ControlGuard<T>, permit: TxPermit) -> Self {
        drop(permit);
        Self { control }
    }

    /// The tests' way in: no permit, the test token, and only a [`guard::TestTransport`] (never a serial port), as
    /// [`ControlGuard::new_for_test`]. Feature `test-util` only.
    #[cfg(feature = "test-util")]
    pub fn new_for_test(control: ControlGuard<T>, _token: crate::testutil::TestGates) -> Self
    where
        T: guard::TestTransport,
    {
        Self { control }
    }

    fn tx(&mut self, op: TxOp) -> Result<Vec<u8>, LiveError> {
        let c = &mut self.control;
        request(
            &mut c.inner,
            &mut c.last_write_end,
            &mut c.seq,
            c.reply_timeout,
            "transmit",
            tx_payload_ok,
            tx_allowed,
            op.cmd(),
            &op.payload(),
            &op,
        )
    }

    /// RADIO op 35: the radio may key on `hz` only.
    pub fn fence_one(&mut self, hz: u32) -> Result<(), LiveError> {
        self.tx(TxOp::FenceOne(hz)).map(drop)
    }

    /// RADIO op 35 `[0, 0]`: the fence lifted, the radio may transmit anywhere again.
    pub fn fence_off(&mut self) -> Result<(), LiveError> {
        self.tx(TxOp::FenceOff).map(drop)
    }

    /// RADIO op 35 `[1, 0]`, through the control list: block every transmission again. The one control op a
    /// `TxGuard` sends: it only takes transmission away, so the on-air frame can re-block right after PTT up without
    /// giving up the transmit guard first (the test tone still has to be turned off after it). Re-blocking does not
    /// stop a DMR keying the radio already armed (the firmware checks the fence once, at PTT down): release PTT first.
    pub fn block_fence(&mut self) -> Result<(), LiveError> {
        self.control.block_fence()
    }

    /// RADIO op 33: the DMR test tone in place of the mic (on), or the mic again.
    pub fn test_tone(&mut self, on: bool) -> Result<(), LiveError> {
        self.tx(TxOp::TestTone(on)).map(drop)
    }

    /// RADIO op 23: the 1750 Hz burst (keys the radio up on an FM channel) for at most `max_ms` (1-10 000), or off.
    pub fn tone_burst(&mut self, on: bool, max_ms: u16) -> Result<(), LiveError> {
        self.tx(TxOp::ToneBurst { on, max_ms }).map(drop)
    }

    /// PTT down, with the firmware's time-out `max_ms` (1-10 000), or up. Returns the time-out the radio applied.
    ///
    /// `down` false goes to [`release`](Self::release) whatever `max_ms` is, so an error path that writes
    /// `ptt(false, 0)` still releases.
    pub fn ptt(&mut self, down: bool, max_ms: u16) -> Result<u16, LiveError> {
        let op = if down {
            TxOp::Ptt { down, max_ms }
        } else {
            TxOp::release()
        };
        let r = self.tx(op)?;
        match r.as_slice() {
            [lo, hi, ..] => Ok(u16::from_le_bytes([*lo, *hi])),
            _ => Err(LiveError::ShortReply { cmd: CMD_PTT }),
        }
    }

    /// PTT up: always exactly [`TxOp::release`] (`[0x00, 0x10, 0x27]`, the oracle's `ptt(False)`), whose payload is
    /// on the transmit list and has a hazard-free frame at every seq, so a release is never refused before it is
    /// sent.
    pub fn release(&mut self) -> Result<(), LiveError> {
        self.tx(TxOp::release()).map(drop)
    }

    /// The control guard back, with no transmit permission.
    pub fn into_control(self) -> ControlGuard<T> {
        self.control
    }
}

impl<T: Transport> Transport for TxGuard<T> {
    /// Reads only, as the [`ControlGuard`]'s.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.control.write_all(bytes)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.control.read(buf, timeout)
    }
}
