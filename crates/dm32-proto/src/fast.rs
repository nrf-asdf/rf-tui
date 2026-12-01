//! The fast codeplug protocol (the firmware's `docs/spec/cps-fast.md`; `core/cps/cps_fast.c`): the debug link's
//! CODEPLUG command (0x1C), whole 4 KB blocks as LZ4 streams, CRC-32 sums.
//!
//! - Reads ([`FastLink`], [`fast_info`], [`fast_sums`], [`fast_read_block`], [`fast_status`]): INFO, SUMS, READ and
//!   STATUS only, each a pure read on the radio (`op_info`, `op_sums`, `op_read`, `op_status`), and on the read-only
//!   allowlist ([`crate::guard::allowed`]) in exactly the shapes they take, hazard-checked.
//! - Writes ([`FastWriteGuard`]): BEGIN (direct only), BLOCK, DATA, END, COMMIT, ABORT, STATUS, for a holder of a
//!   stage 4 [`WritePermit`], and only for the whole blocks the session's [`Purpose`] names.
//!
//! # Stream safety
//!
//! Every frame either side of the guard sends is checked with [`stream_hazard`]: no `58 01`, `58 02`, `58 03` or
//! `43 06` anywhere past its first byte (`A5`), header, seq and CRC included (see [`crate::guard`] for why). The seq
//! is ours to choose, so each frame goes out with the first seq from the counter on whose frame is clean. A DATA
//! frame also carries stream bytes and their offset, which no seq changes: [`plan_chunks`] cuts the stream so that
//! no DATA holds a pair (a pair in the stream is split between two DATA) and no DATA starts at an offset whose own
//! bytes form one (0x158, 0x258, 0x358, 0x643). A block's BLOCK frame carries its CRC-32 and stream length. When no
//! encoding of a block can be framed that way it is refused by [`preflight`] / [`FastWriteGuard::preflight`] before
//! BEGIN, with nothing sent ([`FastError::Unframable`]).
//!
//! # No 120 ms gap between fast frames
//!
//! [`MIN_WRITE_GAP`] exists because the CPS shim (cps_openfw.c) could re-read our bytes: a frame whose start is lost
//! or that stalls is handed to the shim, which holds a short request for its 50 ms stall (`CPS_STALL_MS`,
//! cps_openfw.h:19) and could join it to what comes next. Between fast frames the gap buys no safety and the firmware
//! does not need it:
//!
//! - **Safety does not rest on timing.** Every frame starts with `A5` and holds no hazard pair past it, so the
//!   concatenation of everything we send holds none at all: a pair across two frames ends in `A5`, which ends no
//!   hazard. Whatever the shim is handed (a cut frame's tail, a held byte followed by our next frame, a request that
//!   swallows bytes of the next frames, cps_openfw.c:525-576 `needed`), a request can only start at a pair of
//!   adjacent bytes of that stream (or a held byte and the cleared `00` behind it, cps_openfw.c:632, 644, 647), and
//!   none is a write or a reboot. This is the guard's argument ([`crate::guard`]), applied to the whole stream.
//! - **No CPS session is opened by a fast session.** The host link hands bytes to the CPS shim only in
//!   `dispatch_main` (hostlink.c:318-321), which is also the only place the mode becomes CPS; a debug frame is taken
//!   by the side protocol (hostlink.c:260-292, 336-340) and the CODEPLUG handler (cps_fast.c:603-659) never calls
//!   into the shim's request path (`cps_feed`), only `cps_openfw_vfo_overlay` / `cps_openfw_vfo_written`, which
//!   touch no session. The shim's session is set only by its own `handle` (cps_openfw.c:588).
//! - **A debug frame is recognised back to back.** In idle mode always (hostlink.c:287-288); in a CPS session right
//!   after another side frame (`side_ended`, hostlink.c:332, 339-340) or after 3 ms of quiet with no CPS request
//!   half taken (hostlink.c:331-332). A CPS session left by earlier traffic ends 10 s after its last CPS byte
//!   (hostlink.c:602-604, hostlink.h:47; the shim's own session and pending sector at cps_openfw.c:697-700), debug
//!   frames not counting.
//!
//! So the guard sends its frames with no gap, a DATA window of up to [`WINDOW`] in one write. It waits only where
//! the line may hold someone else's bytes, and drains the input after:
//!
//! - [`MIN_WRITE_GAP`] before its first frame: the port's last write may have been a CPS request (its 3 ms request
//!   boundary, and the shim's 50 ms stall for any half-taken request).
//! - [`FAULT_GAP`] (220 ms) after any failure (no answer, a refusal, a garbled reply), its reads through
//!   [`Transport::write_all`] and [`FastWriteGuard::reads`] included (a failed read owes it too). A fault may have
//!   left half a debug frame in the radio's parser, which waits `DL_FRAME_TIMEOUT_MS` (200 ms, dl_frame.h:25)
//!   before dropping it: a frame sent sooner is taken as that frame's payload. MIN_WRITE_GAP's 120 ms is shorter
//!   than that, hence the longer gap. Bytes a fault hands to the CPS shim are held until its stall, and a frame sent
//!   meanwhile is read as their continuation. Both lose the frame (an answer missing, then the recovery); neither can
//!   write, by the above.
//! - After a fault in idle mode the stray bytes can also start another protocol: `E0` a hotspot trial
//!   (hostlink.c:298), `C0` or `$` the KISS/NMEA TNC when the user turned it on (aprs_host.c:26-33), `7E` PPP where
//!   built. None of them writes the flash; they cost liveness only (TNC mode holds the port until 30 s without a
//!   byte of its own, hostlink.h:48, and our frames sent meanwhile go to it and are lost: the write fails and is
//!   re-run).
//!
//! [`crate::guard::ReadOnlyGuard`] likewise skips the gap between two consecutive CODEPLUG frames (both on the
//! allowlist, so both hazard-checked), and keeps it before the first.

use crate::cps::stream_hazard;
use crate::debuglink::{CMD_ERROR, Decoder, REPLY_BIT, Status, encode};
use crate::guard::{IddbArea, MIN_WRITE_GAP, ReadOnlyGuard, WriteGuard, WritePermit, check_range};
use crate::lz4::{
    BLANK_CRC, BLOCK, Lz4Error, crc32, lz4_decode_block, lz4_encode_block, lz4_encode_radio,
};
use crate::transport::{Transport, drain_bounded};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

/// `DL_CMD_CODEPLUG` (debuglink_proto.h).
pub const CMD_CODEPLUG: u8 = 0x1C;
/// Stream bytes per DATA (`CPSF_DATA_MAX`, cps_fast.h:22).
pub const DATA_MAX: usize = 61;
/// DATA requests a host may send before reading their answers (cps-fast.md 3.6).
pub const WINDOW: usize = 8;
/// Blocks per SUMS (`CPSF_SUMS_MAX`).
pub const SUMS_MAX: u8 = 16;
/// Stream bytes per READ reply (`CPSF_READ_MAX`).
pub const READ_MAX: usize = 1000;
/// BLOCK formats (cps-fast.md 3): an LZ4 stream, or a blank block (no stream).
pub const FMT_LZ4: u8 = 1;
pub const FMT_BLANK: u8 = 2;
/// The fast protocol's block, as an address step.
const BLOCK32: u32 = BLOCK as u32;
/// How long a request waits for its answer by default: END writes the flash through the journal (two sector
/// rewrites, the erase alone up to 400 ms at worst, cps-fast.md 10).
pub const REPLY_TIMEOUT: Duration = Duration::from_millis(3000);
/// How long a busy (3) answer is waited out, re-asking every 20 ms (tools/cps_fast.py `ok`).
const BUSY_WAIT: Duration = Duration::from_secs(5);
/// The quiet owed after a failure: longer than the debug link's half-frame time-out (`DL_FRAME_TIMEOUT_MS` 200 ms,
/// dl_frame.h:25), so a frame cut by the fault has been dropped by the radio's parser before the next one starts
/// (else its first bytes would be taken as the dropped frame's payload: lost, not harmful), and than the shim's
/// 50 ms stall.
pub const FAULT_GAP: Duration = Duration::from_millis(220);
/// The seq counter's next value, for the whole process: every [`FastLink`] and [`FastWriteGuard`] starts from it and
/// moves it past each seq it takes, so a new link continues where the last one stopped (0x41 at the start).
///
/// The firmware keeps no seq state: the debug link's parser stores a frame's seq and echoes it in the reply
/// (dl_frame.c:96, 144; hostlink.c never reads it), so any byte is a valid seq and none is a "duplicate" to the radio.
/// The hazard is ours: answers are matched by seq, and a link that restarted at 0x41 would take a late answer to the
/// previous link's request with that seq (a lost answer arriving after its time-out) as the answer to its own. With
/// the counter carried over, a new link's first seq is the clean seq after the previous link's last, so a late answer
/// can only be matched by a request 256 seqs on. Each seq is still the first from the counter on whose frame holds no
/// hazard pair ([`clean_frame`]). Two wires live on one port at the same time are unsafe: they now start adjacent (no
/// longer 128 apart) and would take each other's answers; no caller does this (a guard's reads go through
/// [`FastWriteGuard::reads`], which shares its wire).
static NEXT_SEQ: AtomicU8 = AtomicU8::new(0x41);
/// Passes over one block, the first included, before its last failure is returned.
const ATTEMPTS: usize = 3;

/// The CODEPLUG operations (cps-fast.md 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Info,
    Sums,
    Read,
    Begin,
    Block,
    Data,
    End,
    Commit,
    Status,
    Abort,
}

impl Op {
    pub fn byte(self) -> u8 {
        self as u8
    }
}

/// A refusal's reason byte (cps-fast.md 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Range,
    Storage,
    NoStaging,
    StageFull,
    StageBusy,
    State,
    Crc,
    Stream,
    Flash,
    Other(u8),
}

impl Reason {
    pub fn from_byte(b: u8) -> Self {
        match b {
            1 => Self::Range,
            2 => Self::Storage,
            3 => Self::NoStaging,
            4 => Self::StageFull,
            5 => Self::StageBusy,
            6 => Self::State,
            7 => Self::Crc,
            8 => Self::Stream,
            9 => Self::Flash,
            n => Self::Other(n),
        }
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Range => {
                f.write_str("RANGE: a block outside the image, or touching the radio's own areas")
            }
            Self::Storage => f.write_str("STORAGE: the flash can't be written"),
            Self::NoStaging => f.write_str("NO_STAGING: no staging area"),
            Self::StageFull => f.write_str("STAGE_FULL: the staging area is full"),
            Self::StageBusy => f.write_str("STAGE_BUSY: the staging area is taken"),
            Self::State => {
                f.write_str("STATE: an operation out of order (no session, or no block open)")
            }
            Self::Crc => f.write_str("CRC: the block decoded, but not to the CRC-32 BLOCK gave"),
            Self::Stream => f.write_str("STREAM: a corrupt LZ4 stream or a gap in the offsets"),
            Self::Flash => f.write_str("FLASH: a flash erase, program or read-back failed"),
            Self::Other(n) => write!(f, "reason {n}"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FastError {
    #[error("CODEPLUG {op:?}: refused: {reason}")]
    Refused { op: Op, reason: Reason },
    /// Any status but OK and refused: 1 unknown command (firmware older than the protocol), 2 bad argument, 3 busy
    /// (for longer than the busy wait), 4 unavailable (built without it).
    #[error("CODEPLUG {op:?}: answered {status:?}")]
    Status { op: Op, status: Status },
    /// The radio could not decode our frame (an error frame: bad CRC, too long).
    #[error("CODEPLUG {op:?}: the radio could not read the request ({status:?})")]
    ErrorFrame { op: Op, status: Status },
    #[error("CODEPLUG {op:?}: no answer")]
    NoAnswer { op: Op },
    #[error("CODEPLUG {op:?}: {what}")]
    Malformed { op: Op, what: &'static str },
    #[error("CODEPLUG: {what}")]
    BadArgument { what: &'static str },
    #[error("CODEPLUG {op:?}: no seq frames it without a stream hazard")]
    StreamHazard { op: Op },
    #[error("block 0x{addr:05X} changed on every read: try again")]
    BlockChanged { addr: u32 },
    #[error("block 0x{addr:05X}: the radio's stream does not decode: {source}")]
    Decode { addr: u32, source: Lz4Error },
    #[error("block 0x{addr:05X}: CRC-32 0x{got:08X}, the radio said 0x{want:08X}")]
    CrcMismatch { addr: u32, want: u32, got: u32 },
    // --- the write guard ---
    #[error("0x{addr:05X} is not the start of a 4 KB block")]
    NotABlock { addr: u32 },
    #[error("block 0x{addr:05X} is not in this session's purpose")]
    NotInPurpose { addr: u32 },
    #[error(
        "block 0x{addr:05X}: the radio's own bytes (a fresh read) must come with a codeplug block"
    )]
    HaveMissing { addr: u32 },
    #[error(
        "block 0x{addr:05X} would change 0x{at:05X}, a byte outside the plan's ranges (the fresh read's byte must stay)"
    )]
    UnplannedByteChanged { addr: u32, at: u32 },
    #[error(
        "block 0x{addr:05X} can't be sent safely over the debug link: its {frame} frame would hold bytes the radio's \
         CPS shim could read as a write or reboot, whatever the encoding. Change the data, or report it"
    )]
    Unframable { addr: u32, frame: &'static str },
    #[error("block 0x{addr:05X} is planned twice")]
    Duplicate { addr: u32 },
    #[error("block 0x{addr:05X} was not preflighted for this session")]
    NotPreflighted { addr: u32 },
    #[error("BEGIN only after a preflight of the session's blocks")]
    NoPlan,
    #[error("no write session: BEGIN first")]
    NoSession,
    #[error("a block is open: END it first")]
    BlockOpen,
    #[error("no block open: BLOCK first")]
    NoBlock,
    #[error(transparent)]
    Purpose(#[from] crate::guard::GuardError),
    #[error("CODEPLUG: I/O error: {0}")]
    Io(#[from] io::Error),
}

// --- frames, seqs and answers ---

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().expect("4 bytes"))
}

fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

/// The frame for `payload` with the first seq from `from` on (skipping `avoid`) whose frame holds no hazard.
fn clean_frame(payload: &[u8], from: u8, avoid: &[u8]) -> Option<(u8, Vec<u8>)> {
    (0..=255u8)
        .map(|i| from.wrapping_add(i))
        .filter(|s| !avoid.contains(s))
        .map(|s| {
            (
                s,
                encode(CMD_CODEPLUG, s, payload).expect("a CODEPLUG payload fits"),
            )
        })
        .find(|(_, f)| stream_hazard(f).is_none())
}

/// Whether at least `need` seqs frame `payload` cleanly.
fn clean_seqs(payload: &[u8], need: usize) -> bool {
    (0..=255u8)
        .filter(|&s| stream_hazard(&encode(CMD_CODEPLUG, s, payload).expect("fits")).is_none())
        .take(need)
        .count()
        == need
}

/// One answer: its status byte and what follows it, or an error frame's status.
enum Answer {
    Reply(u8, Vec<u8>),
    Error(u8),
}

/// What a link keeps between requests: the seq counter and the decoder (so a late answer read with an earlier one is
/// not lost), and the reply time-out.
struct Wire {
    seq: u8,
    dec: Decoder,
    stash: BTreeMap<u8, Answer>,
    timeout: Duration,
}

impl Wire {
    /// A counter that continues the process's ([`NEXT_SEQ`]).
    fn new(timeout: Duration) -> Self {
        Self::starting(NEXT_SEQ.load(Ordering::Relaxed), timeout)
    }

    fn starting(seq: u8, timeout: Duration) -> Self {
        Self {
            seq,
            dec: Decoder::new(),
            stash: BTreeMap::new(),
            timeout,
        }
    }

    /// The next request's frame: a clean seq from the counter on, not in `avoid`; the counter moves past it.
    fn frame(&mut self, op: Op, payload: &[u8], avoid: &[u8]) -> Result<(u8, Vec<u8>), FastError> {
        let (s, f) = clean_frame(payload, self.seq, avoid).ok_or(FastError::StreamHazard { op })?;
        self.seq = s.wrapping_add(1);
        NEXT_SEQ.store(self.seq, Ordering::Relaxed);
        Ok((s, f))
    }

    /// Wait for the answers to `seqs` (each request's seq, in the order sent). Each answer extends the deadline by
    /// the time-out, as a window's answers stream in. `None` for an answer that never came.
    fn collect(&mut self, t: &mut dyn Transport, seqs: &[u8]) -> io::Result<Vec<Option<Answer>>> {
        let mut deadline = Instant::now() + self.timeout;
        let mut buf = [0u8; 1100];
        loop {
            while let Some(f) = self.dec.next_frame() {
                let Ok(f) = f else { continue };
                if !seqs.contains(&f.seq) {
                    continue; // a late answer to an earlier request
                }
                let a = if f.cmd == CMD_ERROR {
                    Answer::Error(f.payload.first().copied().unwrap_or(0))
                } else if f.cmd == CMD_CODEPLUG | REPLY_BIT && !f.payload.is_empty() {
                    Answer::Reply(f.payload[0], f.payload[1..].to_vec())
                } else {
                    continue;
                };
                self.stash.insert(f.seq, a);
                deadline = Instant::now() + self.timeout;
            }
            if seqs.iter().all(|s| self.stash.contains_key(s)) {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let n = t.read(&mut buf, left)?;
            self.dec.feed(&buf[..n]);
        }
        Ok(seqs.iter().map(|s| self.stash.remove(s)).collect())
    }

    /// Forget whatever came that wasn't asked for (after a failure).
    fn reset(&mut self) {
        self.dec.reset();
        self.stash.clear();
    }
}

/// An answer as a result: OK's data, or the typed failure.
fn ok(op: Op, a: Option<Answer>) -> Result<Vec<u8>, FastError> {
    match a {
        None => Err(FastError::NoAnswer { op }),
        Some(Answer::Error(s)) => Err(FastError::ErrorFrame {
            op,
            status: Status::from_byte(s),
        }),
        Some(Answer::Reply(0, d)) => Ok(d),
        Some(Answer::Reply(7, d)) => Err(FastError::Refused {
            op,
            reason: Reason::from_byte(d.first().copied().unwrap_or(0)),
        }),
        Some(Answer::Reply(s, _)) => Err(FastError::Status {
            op,
            status: Status::from_byte(s),
        }),
    }
}

fn is_busy(r: &Result<Vec<u8>, FastError>) -> bool {
    matches!(
        r,
        Err(FastError::Status {
            status: Status::Busy,
            ..
        })
    )
}

// --- reads ---

/// The read side of the fast protocol over any transport (normally a [`ReadOnlyGuard`], or a [`FastWriteGuard`]
/// for a write session's verify, through [`FastWriteGuard::reads`]): INFO, SUMS, READ, STATUS.
pub struct FastLink<'t> {
    port: Port<'t>,
    wire: Wire,
}

/// What a [`FastLink`] reads over: any transport, or a write guard lending it its port (whose quiet after a failure
/// the link's requests keep, [`GuardPort`]).
enum Port<'t> {
    Plain(&'t mut dyn Transport),
    Guard(&'t mut dyn GuardPort),
}

impl Port<'_> {
    fn transport(&mut self) -> &mut dyn Transport {
        match self {
            Port::Plain(t) => &mut **t,
            Port::Guard(g) => &mut **g,
        }
    }
}

/// A [`FastWriteGuard`] as its [`reads`](FastWriteGuard::reads) link sees it.
trait GuardPort: Transport {
    /// Wait out any quiet the guard owes and drain the input. `true` when it did: the link then forgets its own
    /// half-read answers too, as the guard's [`Wire::reset`] would.
    fn settle_owed(&mut self) -> io::Result<bool>;
    /// A request failed: the next frame owes [`FAULT_GAP`].
    fn fault(&mut self);
}

impl<'t> FastLink<'t> {
    pub fn new(t: &'t mut dyn Transport, timeout: Duration) -> Self {
        Self {
            port: Port::Plain(t),
            wire: Wire::new(timeout),
        }
    }

    /// Start the seq counter at `seq` (each request takes the first clean seq from the counter on, and the counter
    /// moves past it; by default a new link continues the process's counter, [`NEXT_SEQ`]). Answers are matched by
    /// seq, so two counters on one port must not overlap: on a [`FastWriteGuard`], read through
    /// [`FastWriteGuard::reads`], which shares the guard's counter.
    pub fn with_seq(mut self, seq: u8) -> Self {
        self.wire.seq = seq;
        self
    }

    fn transport(&mut self) -> &mut dyn Transport {
        self.port.transport()
    }

    /// One request's frame out: on a guard's port after any quiet the guard owes, the link's own decoder reset with
    /// the guard's drain.
    fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        if let Port::Guard(g) = &mut self.port
            && g.settle_owed()?
        {
            self.wire.reset();
        }
        self.transport().write_all(frame)
    }

    /// A request failed: on a guard's port its next frame owes [`FAULT_GAP`], as after the guard's own steps.
    fn fault(&mut self) {
        if let Port::Guard(g) = &mut self.port {
            g.fault();
        }
    }

    /// One read request and its answer's data. Every read op is stateless on the radio, so one that gets no answer is
    /// asked again (three tries, as tools/cps_fast.py), and busy is waited out.
    fn request(&mut self, op: Op, args: &[u8]) -> Result<Vec<u8>, FastError> {
        let mut p = vec![op.byte()];
        p.extend_from_slice(args);
        let busy_until = Instant::now() + BUSY_WAIT;
        let mut tries = 0;
        loop {
            let (s, f) = self.wire.frame(op, &p, &[])?;
            self.send(&f)?;
            let a = self
                .wire
                .collect(self.port.transport(), &[s])?
                .pop()
                .flatten();
            let r = ok(op, a);
            if is_busy(&r) && Instant::now() < busy_until {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            if r.is_err() {
                self.fault();
            }
            tries += 1;
            if matches!(r, Err(FastError::NoAnswer { .. })) && tries < ATTEMPTS {
                self.wire.reset();
                continue;
            }
            return r;
        }
    }
}

/// INFO (cps-fast.md 3.1): the radio's layout and limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FastInfo {
    pub version: u8,
    pub staging: bool,
    pub writable: bool,
    pub block: u16,
    pub sums_max: u8,
    pub data_max: u8,
    pub read_max: u16,
    pub ee_size: u32,
    pub flash_start: u32,
    pub end: u32,
    pub openfw_eeprom: u32,
    pub stage_max: u16,
}

pub fn fast_info(link: &mut FastLink<'_>) -> Result<FastInfo, FastError> {
    let d = link.request(Op::Info, &[])?;
    let bad = |what| Err(FastError::Malformed { op: Op::Info, what });
    if d.len() != 26 {
        return bad("not 26 bytes after the status");
    }
    let i = FastInfo {
        version: d[0],
        staging: d[1] & 1 != 0,
        writable: d[1] & 2 != 0,
        block: le16(&d[2..]),
        sums_max: d[4],
        data_max: d[5],
        read_max: le16(&d[6..]),
        ee_size: le32(&d[8..]),
        flash_start: le32(&d[12..]),
        end: le32(&d[16..]),
        openfw_eeprom: le32(&d[20..]),
        stage_max: le16(&d[24..]),
    };
    if i.version != 1 {
        return bad("a protocol version other than 1");
    }
    if usize::from(i.block) != BLOCK {
        return bad("a block size other than 4096");
    }
    // the limits this client sends by: a radio taking less would refuse our requests
    if i.sums_max < SUMS_MAX
        || usize::from(i.data_max) < DATA_MAX
        || usize::from(i.read_max) < READ_MAX
    {
        return bad("limits below the protocol's (16 sums, 61 data, 1000 read)");
    }
    Ok(i)
}

/// SUMS (cps-fast.md 3.2): the CRC-32 of each of `count` blocks from `addr`, and which are blank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sums {
    pub addr: u32,
    /// Bit i: block i is all 0xFF.
    pub blank_mask: u16,
    pub crcs: Vec<u32>,
}

pub fn fast_sums(link: &mut FastLink<'_>, addr: u32, count: u8) -> Result<Sums, FastError> {
    if !(1..=SUMS_MAX).contains(&count) {
        return Err(FastError::BadArgument {
            what: "SUMS takes 1 to 16 blocks",
        });
    }
    if !addr.is_multiple_of(BLOCK32) {
        return Err(FastError::BadArgument {
            what: "SUMS starts at a block",
        });
    }
    let mut args = addr.to_le_bytes().to_vec();
    args.push(count);
    let d = link.request(Op::Sums, &args)?;
    let n = usize::from(count);
    if d.len() != 7 + 4 * n || le32(&d) != addr || d[4] != count {
        return Err(FastError::Malformed {
            op: Op::Sums,
            what: "an answer for other blocks",
        });
    }
    Ok(Sums {
        addr,
        blank_mask: le16(&d[5..]),
        crcs: d[7..].chunks(4).map(le32).collect(),
    })
}

/// STATUS (cps-fast.md 3.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FastStatus {
    /// 0 idle, 1 a session between blocks, 2 a block open, 3 committing, 4 done, 5 failed.
    pub state: u8,
    pub mode: u8,
    pub blocks: u16,
    pub copied: u16,
    pub reason: u8,
}

fn parse_status(d: &[u8]) -> Result<FastStatus, FastError> {
    if d.len() != 7 {
        return Err(FastError::Malformed {
            op: Op::Status,
            what: "not 7 bytes after the status",
        });
    }
    Ok(FastStatus {
        state: d[0],
        mode: d[1],
        blocks: le16(&d[2..]),
        copied: le16(&d[4..]),
        reason: d[6],
    })
}

pub fn fast_status(link: &mut FastLink<'_>) -> Result<FastStatus, FastError> {
    parse_status(&link.request(Op::Status, &[])?)
}

/// READ's payload for `addr` from `offset`, or the nearest offset below it that frames cleanly (an offset whose low
/// bytes are `58 01..03` or `43 06` can't be asked for; reading from a few bytes earlier and dropping them can).
fn read_args(addr: u32, offset: usize) -> (usize, Vec<u8>) {
    let mut o = offset;
    loop {
        let mut a = addr.to_le_bytes().to_vec();
        a.extend_from_slice(&(o as u16).to_le_bytes());
        let mut p = vec![Op::Read.byte()];
        p.extend_from_slice(&a);
        if clean_seqs(&p, 1) || o == 0 {
            return (o, a);
        }
        o -= 1;
    }
}

/// READ (cps-fast.md 3.3) of one block: its stream in windows of up to 1000 bytes, decoded and checked against its
/// CRC-32. A CRC or length that changes between two windows means the block changed meanwhile: it is read again from
/// the start (three passes at most). A blank block comes back as 4096 bytes of 0xFF.
pub fn fast_read_block(link: &mut FastLink<'_>, addr: u32) -> Result<[u8; BLOCK], FastError> {
    if !addr.is_multiple_of(BLOCK32) {
        return Err(FastError::BadArgument {
            what: "READ takes a block",
        });
    }
    let mut last = None;
    'pass: for _ in 0..ATTEMPTS {
        let mut stream = Vec::new();
        let mut head: Option<(u8, u16, u32)> = None;
        loop {
            let (from, args) = read_args(addr, stream.len());
            let d = link.request(Op::Read, &args)?;
            if d.len() < 14 || le32(&d) != addr || usize::from(le16(&d[11..])) != from || d[13] != 0
            {
                return Err(FastError::Malformed {
                    op: Op::Read,
                    what: "an answer for another block or offset",
                });
            }
            let h = (d[4], le16(&d[5..]), le32(&d[7..]));
            if head.is_some_and(|x| x != h) {
                last = Some(FastError::BlockChanged { addr });
                continue 'pass;
            }
            head = Some(h);
            let (fmt, total, crc) = h;
            if fmt == FMT_BLANK {
                if total != 0 || crc != BLANK_CRC {
                    return Err(FastError::Malformed {
                        op: Op::Read,
                        what: "a blank block with a stream or not the blank CRC",
                    });
                }
                return Ok([0xFF; BLOCK]);
            }
            if fmt != FMT_LZ4 {
                return Err(FastError::Malformed {
                    op: Op::Read,
                    what: "a format other than LZ4 or blank",
                });
            }
            let skip = stream.len() - from;
            let win = &d[14..];
            if win.len() <= skip || from + win.len() > usize::from(total) {
                return Err(FastError::Malformed {
                    op: Op::Read,
                    what: "a window of the wrong size",
                });
            }
            stream.extend_from_slice(&win[skip..]);
            if stream.len() == usize::from(total) {
                let data = lz4_decode_block(&stream)
                    .map_err(|source| FastError::Decode { addr, source })?;
                let got = crc32(&data);
                if got == crc {
                    return Ok(data);
                }
                last = Some(FastError::CrcMismatch {
                    addr,
                    want: crc,
                    got,
                });
                continue 'pass;
            }
        }
    }
    Err(last.expect("every pass ends in a return or sets it"))
}

// --- chunking and preflight ---

/// DATA's payload: op, offset, the stream bytes.
fn data_payload(off: usize, bytes: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(3 + bytes.len());
    p.push(Op::Data.byte());
    p.extend_from_slice(&(off as u16).to_le_bytes());
    p.extend_from_slice(bytes);
    p
}

fn is_hazard(a: u8, b: u8) -> bool {
    crate::cps::is_hazard(a, b)
}

/// Where to cut `stream` into DATA pieces: `(offset, length)` in order, each 1..=61 bytes, together the whole stream
/// once, and each DATA frame clean for at least [`WINDOW`] seqs (so a window's eight distinct seqs always exist):
/// no hazard pair inside a piece, no piece starting at an offset whose own bytes form one, and the CRC-16 avoidable
/// by the seq. Longest pieces first. `None` when no cutting exists: a pair in the stream whose cut falls on such an
/// offset.
pub fn plan_chunks(stream: &[u8]) -> Option<Vec<(usize, usize)>> {
    let l = stream.len();
    if l == 0 {
        return Some(Vec::new());
    }
    // next_haz[i]: the first h >= i with a hazard pair at (h, h+1)
    let mut next_haz = vec![usize::MAX; l + 1];
    for i in (0..l.saturating_sub(1)).rev() {
        next_haz[i] = if is_hazard(stream[i], stream[i + 1]) {
            i
        } else {
            next_haz[i + 1]
        };
    }
    let start_ok = |o: usize| {
        let b = (o as u16).to_le_bytes();
        !is_hazard(b[0], b[1])
    };
    let far = |s: usize| (s + DATA_MAX).min(l).min(next_haz[s].saturating_add(1));
    // Depth first, longest piece first; a start from which no cutting exists is remembered, so each start is
    // explored once
    let mut dead = vec![false; l + 1];
    let next_end = |s: usize, below: usize, dead: &[bool]| {
        (s + 1..below).rev().find(|&e| {
            (e == l || (start_ok(e) && !dead[e]))
                && clean_seqs(&data_payload(s, &stream[s..e]), WINDOW)
        })
    };
    let mut path: Vec<(usize, usize)> = Vec::new();
    let (mut s, mut below) = (0, far(0) + 1);
    loop {
        match next_end(s, below, &dead) {
            Some(e) => {
                path.push((s, e));
                if e == l {
                    return Some(path.into_iter().map(|(s, e)| (s, e - s)).collect());
                }
                s = e;
                below = far(e) + 1;
            }
            None => {
                dead[s] = true;
                let (ps, pe) = path.pop()?;
                s = ps;
                below = pe;
            }
        }
    }
}

/// One block made ready to send: its BLOCK payload and its stream cut into DATA pieces.
#[derive(Debug, Clone)]
struct Prepared {
    block: Vec<u8>,
    stream: Vec<u8>,
    chunks: Vec<(usize, usize)>,
}

/// The stream encodings of a block, tried in turn: ours, the radio's, and all literals (one sequence); the same
/// 4096 bytes each, at different stream offsets, so a cut that one can't make another may not need.
fn encoding(b: &[u8; BLOCK], k: usize) -> Vec<u8> {
    match k {
        0 => lz4_encode_block(b),
        1 => lz4_encode_radio(b),
        _ => {
            let mut lit = vec![0xF0];
            let mut n = BLOCK - 15;
            while n >= 255 {
                lit.push(255);
                n -= 255;
            }
            lit.push(n as u8);
            lit.extend_from_slice(b);
            lit
        }
    }
}

fn prepare(addr: u32, b: &[u8; BLOCK]) -> Result<Prepared, FastError> {
    let crc = crc32(b);
    // The block's address travels in this frame under the debug link's CRC-16 only: the CRC-32 below covers the
    // block's bytes, not where they go. A corrupted address that still passes the CRC-16 (1 corruption in 65,536)
    // and lands on a block the radio accepts (`block_ok`, cps_fast.c:153-165) writes these bytes there. The write's
    // SUMS verify of every planned block (rf-tui `write::verify_sums`, before COMMIT) then finds the planned block
    // unchanged and the write fails, uncommitted: rf-tui tests/fast_cmd.rs `wrong_address_caught_by_verify`. The
    // block it landed on is not in the verify (it is outside the plan). The radio bounds the address only by
    // `block_ok` (any 4 KB block of the EEPROM or flash image clear of its own areas), not by this guard's purpose, so
    // the run's backup holds that block's old bytes only if it lands inside the span the backup covers.
    let block_payload = |fmt: u8, len: usize| {
        let mut p = vec![Op::Block.byte()];
        p.extend_from_slice(&addr.to_le_bytes());
        p.push(fmt);
        p.extend_from_slice(&(len as u16).to_le_bytes());
        p.extend_from_slice(&crc.to_le_bytes());
        p
    };
    if b.iter().all(|&x| x == 0xFF) {
        let p = block_payload(FMT_BLANK, 0);
        if !clean_seqs(&p, 1) {
            return Err(FastError::Unframable {
                addr,
                frame: "BLOCK",
            });
        }
        return Ok(Prepared {
            block: p,
            stream: Vec::new(),
            chunks: Vec::new(),
        });
    }
    let mut frame = "BLOCK";
    for stream in (0..3).map(|k| encoding(b, k)) {
        // never trust an encoder with the radio's flash: the stream must decode, by the radio's rules, to the block
        if lz4_decode_block(&stream).ok().as_ref() != Some(b) {
            continue;
        }
        let p = block_payload(FMT_LZ4, stream.len());
        if !clean_seqs(&p, 1) {
            continue;
        }
        match plan_chunks(&stream) {
            Some(chunks) => {
                return Ok(Prepared {
                    block: p,
                    stream,
                    chunks,
                });
            }
            None => frame = "DATA",
        }
    }
    Err(FastError::Unframable { addr, frame })
}

/// Whether every block can be sent with hazard-free frames: for the plan, before the backup and the confirmation (as
/// [`crate::cps::preflight`] is for the X path). Nothing is sent. The guard checks again, with the purpose, in
/// [`FastWriteGuard::preflight`].
pub fn preflight(blocks: &[(u32, &[u8; BLOCK])]) -> Result<(), FastError> {
    for &(addr, b) in blocks {
        if !addr.is_multiple_of(BLOCK32) {
            return Err(FastError::NotABlock { addr });
        }
        prepare(addr, b)?;
    }
    Ok(())
}

// --- the write guard ---

/// What a write session may write: whole 4 KB blocks, by image offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    /// The codeplug plan's ranges, `(image address, length)`: the same ranges stage 4's
    /// [`crate::guard::WriteGuard::new`] takes, each checked the same way (inside one editor region, clear of
    /// `KEEP_OUT`, inside one 4 KB sector). The session may write the blocks they lie in, and in those blocks may
    /// change only the bytes inside the ranges: every other byte must equal the radio's own (the fresh read's
    /// `have`, required for every codeplug block). So a stale image can't revert what the radio changed after the
    /// read, outside the plan.
    Codeplug { ranges: Vec<(u32, u32)> },
    /// The DMR ID database: every page of its two areas below `openfw_end` ([`IddbArea`]), nothing else.
    Iddb { area: IddbArea },
}

/// One block of a session's plan: its image offset, the 4096 bytes to write, and the radio's own bytes from a fresh
/// read (required for every codeplug block; not looked at for the database).
pub type PlannedBlock<'a> = (u32, &'a [u8; BLOCK], Option<&'a [u8; BLOCK]>);

/// A permit-gated session of the fast protocol's writes, direct mode only.
///
/// Built like [`crate::guard::WriteGuard`]: from the read-only guard of an already open port, and a [`WritePermit`]
/// (one pass through the gates buys one guard, of any kind), with the session's [`Purpose`]. Tests build it with
/// `new_for_test` (feature `test-util`): the test token and a [`crate::guard::TestTransport`] only, never a serial
/// port; `tests/permit_callers.rs` holds both constructors in place.
///
/// What it sends, and nothing else:
///
/// - [`preflight`](Self::preflight) first, nothing sent: each block of the session is in the purpose, whole and
///   aligned, every byte outside the plan's ranges is the radio's (codeplug), and it can be framed; the blocks are encoded and cut
///   here, and only these encodings are ever sent.
/// - [`begin`](Self::begin): BEGIN direct (`03 00`). Staged mode is never sent: the DM-32 has no staging area and the
///   guard has no way to ask for one.
/// - [`block`](Self::block), [`data`](Self::data), [`end`](Self::end): one preflighted block's BLOCK, its DATA in order
///   (up to [`WINDOW`] at once), END. [`write_block`](Self::write_block) does all three with the recovery of
///   cps-fast.md 3.4 / 3.6.
/// - [`commit`](Self::commit), [`abort`](Self::abort), [`status`](Self::status).
/// - [`into_x_guard`](Self::into_x_guard): with no session open, the same session's purpose as a stage 4
///   [`WriteGuard`] (no second permit), for the blocks no encoding frames and for reads the fast guard doesn't send.
/// - Through [`Transport::write_all`]: INFO, SUMS, READ and STATUS only (the read allowlist's CODEPLUG frames), with
///   no block open, after any gap a failure owes; no other debug-link or CPS frame while the guard exists. Read
///   through [`reads`](Self::reads), which shares the guard's seq counter.
///
/// Every frame is hazard-free ([`stream_hazard`]); see the module docs for the (absent) gap between frames.
pub struct FastWriteGuard<T: Transport> {
    inner: T,
    wire: Wire,
    /// The quiet owed before the next frame: [`MIN_WRITE_GAP`] before the first, [`FAULT_GAP`] after a failure.
    owed: Option<Duration>,
    last_write_end: Option<Instant>,
    blocks: BTreeSet<u32>,
    /// Codeplug: the plan's ranges (only their bytes may differ from `have`). `None`: the database.
    ranges: Option<Vec<(u32, u32)>>,
    /// The database: its area. `None`: a codeplug session.
    area: Option<IddbArea>,
    plan: BTreeMap<u32, Prepared>,
    session: bool,
    /// The open block and how many of its pieces went out and were answered.
    open: Option<(u32, usize)>,
}

impl<T: Transport> FastWriteGuard<T> {
    pub fn new(
        port: ReadOnlyGuard<T>,
        permit: WritePermit,
        purpose: Purpose,
    ) -> Result<Self, FastError> {
        drop(permit);
        Self::build(port, purpose)
    }

    /// The tests' way in: no permit, the test token, and only a [`crate::guard::TestTransport`] (never a serial
    /// port), with the same checks and the same guard. Feature `test-util` only.
    ///
    /// ```compile_fail
    /// fn f(p: dm32_proto::guard::ReadOnlyGuard<dm32_proto::serial::SerialTransport>) {
    ///     let _ = dm32_proto::fast::FastWriteGuard::new_for_test(
    ///         p,
    ///         dm32_proto::testutil::TestGates,
    ///         dm32_proto::fast::Purpose::Codeplug { ranges: vec![] },
    ///     );
    /// }
    /// ```
    #[cfg(feature = "test-util")]
    pub fn new_for_test(
        port: ReadOnlyGuard<T>,
        _token: crate::testutil::TestGates,
        purpose: Purpose,
    ) -> Result<Self, FastError>
    where
        T: crate::guard::TestTransport,
    {
        Self::build(port, purpose)
    }

    fn build(port: ReadOnlyGuard<T>, purpose: Purpose) -> Result<Self, FastError> {
        let (blocks, ranges, area) = match purpose {
            Purpose::Codeplug { ranges } => {
                for &(addr, len) in &ranges {
                    check_range(addr, len)?;
                }
                let blocks = ranges.iter().map(|&(a, _)| a - a % BLOCK32).collect();
                (blocks, Some(ranges), None)
            }
            Purpose::Iddb { area } => (area.pages()?.into_iter().collect(), None, Some(area)),
        };
        let (inner, last_write_end) = port.into_parts();
        Ok(Self {
            inner,
            wire: Wire::new(REPLY_TIMEOUT),
            owed: Some(MIN_WRITE_GAP),
            last_write_end,
            blocks,
            ranges,
            area,
            plan: BTreeMap::new(),
            session: false,
            open: None,
        })
    }

    /// How long each request waits for its answer.
    pub fn with_reply_timeout(mut self, d: Duration) -> Self {
        self.wire.timeout = d;
        self
    }

    /// Check and prepare the session's blocks, nothing sent: each `(image offset, the 4096 bytes to write, the
    /// radio's own bytes from a fresh read)`. For a codeplug block `have` is required, and every byte outside the
    /// purpose's ranges (unplanned editor bytes, KEEP_OUT, bytes outside the editor regions) must equal it
    /// ([`FastError::UnplannedByteChanged`]); for the database it is not looked at. Replaces any earlier plan; refused
    /// while a block is open. A refused plan leaves no plan.
    pub fn preflight(&mut self, blocks: &[PlannedBlock<'_>]) -> Result<(), FastError> {
        if self.open.is_some() {
            return Err(FastError::BlockOpen);
        }
        self.plan.clear();
        let mut plan = BTreeMap::new();
        for &(addr, b, have) in blocks {
            if !addr.is_multiple_of(BLOCK32) {
                return Err(FastError::NotABlock { addr });
            }
            if !self.blocks.contains(&addr) {
                return Err(FastError::NotInPurpose { addr });
            }
            if let Some(ranges) = &self.ranges {
                let have = have.ok_or(FastError::HaveMissing { addr })?;
                let planned = |x: u32| ranges.iter().any(|&(a, l)| x >= a && x - a < l);
                if let Some(at) = (addr..addr + BLOCK32)
                    .find(|&x| !planned(x) && b[(x - addr) as usize] != have[(x - addr) as usize])
                {
                    return Err(FastError::UnplannedByteChanged { addr, at });
                }
            }
            if plan.insert(addr, prepare(addr, b)?).is_some() {
                return Err(FastError::Duplicate { addr });
            }
        }
        self.plan = plan;
        Ok(())
    }

    /// Waits out any quiet owed (from the last write), then drains the input and forgets half-read answers.
    fn settle(&mut self) -> io::Result<()> {
        if let Some(gap) = self.owed.take() {
            if let Some(t) = self.last_write_end {
                let left = gap.saturating_sub(t.elapsed());
                if !left.is_zero() {
                    std::thread::sleep(left);
                }
            }
            drain_bounded(
                &mut self.inner,
                Duration::from_millis(20),
                Duration::from_millis(100),
            )?;
            self.wire.reset();
        }
        Ok(())
    }

    /// A failure owes the next frame [`FAULT_GAP`].
    fn failed(&mut self) {
        self.owed = Some(FAULT_GAP);
    }

    /// Run fast reads (SUMS, READ, STATUS: a write session's verify) on this guard's port with the guard's own seq
    /// counter and reply decoder, so a late answer to one of the guard's requests is never taken as a read's (the
    /// counter never reuses a recent seq). Use this rather than a separate [`FastLink`] over the guard, whose
    /// counter would run beside the guard's. The reads keep the guard's quiet: a request of theirs that fails owes
    /// the next frame (a read's own retry, or the guard's next step) [`FAULT_GAP`], and a quiet waited out before
    /// one of them resets the link's decoder, the one the guard's half-read answers are in.
    pub fn reads<R>(&mut self, f: impl FnOnce(&mut FastLink<'_>) -> R) -> R {
        let wire = std::mem::replace(&mut self.wire, Wire::starting(0, Duration::ZERO));
        let mut link = FastLink {
            port: Port::Guard(self),
            wire,
        };
        let r = f(&mut link);
        let wire = link.wire;
        self.wire = wire;
        r
    }

    /// Writes `frames` (one write: a window goes out together) after any gap owed, and waits for their answers.
    fn exchange(&mut self, frames: &[(u8, Vec<u8>)]) -> Result<Vec<Option<Answer>>, FastError> {
        debug_assert!(frames.len() <= WINDOW);
        self.settle()?;
        let mut bytes = Vec::new();
        for (_, f) in frames {
            // every frame was built by clean_frame; checked again here, where it leaves
            if stream_hazard(f).is_some() {
                return Err(FastError::StreamHazard { op: Op::Data });
            }
            bytes.extend_from_slice(f);
        }
        let r = self.inner.write_all(&bytes);
        self.last_write_end = Some(Instant::now());
        r?;
        let seqs: Vec<u8> = frames.iter().map(|(s, _)| *s).collect();
        Ok(self.wire.collect(&mut self.inner, &seqs)?)
    }

    /// One request alone, busy waited out; any failure owes the next frame a gap.
    fn one(&mut self, op: Op, args: &[u8]) -> Result<Vec<u8>, FastError> {
        let mut p = vec![op.byte()];
        p.extend_from_slice(args);
        let busy_until = Instant::now() + BUSY_WAIT;
        loop {
            let f = self.wire.frame(op, &p, &[])?;
            let a = self.exchange(&[f])?.pop().flatten();
            let r = ok(op, a);
            if is_busy(&r) && Instant::now() < busy_until {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            if r.is_err() {
                self.failed();
            }
            return r;
        }
    }

    /// BEGIN, direct mode. Only after a [`preflight`](Self::preflight). A lost answer is settled by STATUS (a direct
    /// session open is ours: the port has one owner).
    pub fn begin(&mut self) -> Result<(), FastError> {
        if self.plan.is_empty() {
            return Err(FastError::NoPlan);
        }
        match self.one(Op::Begin, &[0]) {
            Ok(_) => {}
            Err(FastError::NoAnswer { .. }) => {
                let s = parse_status(&self.one(Op::Status, &[])?)?;
                if !(s.state == 1 && s.mode == 0) {
                    return Err(FastError::NoAnswer { op: Op::Begin });
                }
            }
            Err(e) => return Err(e),
        }
        self.session = true;
        self.open = None;
        Ok(())
    }

    /// BLOCK for a preflighted block: opens it (again, if it was open: the way to start a block over).
    pub fn block(&mut self, addr: u32) -> Result<(), FastError> {
        if !self.session {
            return Err(FastError::NoSession);
        }
        let p = self
            .plan
            .get(&addr)
            .ok_or(FastError::NotPreflighted { addr })?;
        let args = p.block[1..].to_vec();
        self.open = None;
        self.one(Op::Block, &args)?;
        self.open = Some((addr, 0));
        Ok(())
    }

    /// The open block's next DATA pieces, up to `window` (1..=[`WINDOW`]) in one write, then their answers. Returns
    /// how many stream bytes the radio has. Any piece unanswered, refused, or answered with a count other than its
    /// own end fails the window ([`write_block`](Self::write_block) then sends the block again from BLOCK).
    pub fn data(&mut self, window: usize) -> Result<usize, FastError> {
        let (addr, next) = self.open.ok_or(FastError::NoBlock)?;
        let p = &self.plan[&addr];
        let n = window.clamp(1, WINDOW).min(p.chunks.len() - next);
        if n == 0 {
            return Ok(p.stream.len());
        }
        let (payloads, ends): (Vec<Vec<u8>>, Vec<usize>) = p.chunks[next..next + n]
            .iter()
            .map(|&(off, len)| (data_payload(off, &p.stream[off..off + len]), off + len))
            .unzip();
        let reached = *ends.last().expect("n > 0");
        let mut frames: Vec<(u8, Vec<u8>)> = Vec::with_capacity(n);
        for payload in &payloads {
            let avoid: Vec<u8> = frames.iter().map(|(s, _)| *s).collect();
            frames.push(self.wire.frame(Op::Data, payload, &avoid)?);
        }
        let answers = self.exchange(&frames)?;
        for (a, end) in answers.into_iter().zip(ends) {
            match ok(Op::Data, a) {
                Ok(d) if d.len() == 2 && usize::from(le16(&d)) == end => {}
                Ok(_) => {
                    self.failed();
                    return Err(FastError::Malformed {
                        op: Op::Data,
                        what: "a received count other than the piece's end",
                    });
                }
                Err(e) => {
                    self.failed();
                    return Err(e);
                }
            }
        }
        self.open = Some((addr, next + n));
        Ok(reached)
    }

    /// END: the radio decodes, checks the CRC-32 and writes the block. Only once every piece is answered.
    pub fn end(&mut self) -> Result<(), FastError> {
        let (addr, next) = self.open.ok_or(FastError::NoBlock)?;
        if next != self.plan[&addr].chunks.len() {
            return Err(FastError::BlockOpen);
        }
        self.open = None;
        self.one(Op::End, &[]).map(drop)
    }

    /// One preflighted block: BLOCK, its DATA in windows of [`WINDOW`], END. A pass that goes wrong (a DATA answer
    /// missing or refused, END refused STATE after its answer was lost, a CRC or stream refusal at END) is repeated
    /// from BLOCK with one DATA at a time (cps-fast.md 3.6); every operation is safe to repeat (3.4). RANGE, STORAGE
    /// and FLASH refusals, and a failure on the last of three passes, are returned.
    pub fn write_block(&mut self, addr: u32) -> Result<(), FastError> {
        if !self.plan.contains_key(&addr) {
            return Err(FastError::NotPreflighted { addr });
        }
        if !self.session {
            return Err(FastError::NoSession);
        }
        let mut window = WINDOW;
        let mut last = None;
        for _ in 0..ATTEMPTS {
            match self.pass(addr, window) {
                Ok(()) => return Ok(()),
                Err(e) if !recoverable(&e) => return Err(e),
                Err(e) => last = Some(e),
            }
            window = 1;
        }
        Err(last.expect("three passes failed"))
    }

    fn pass(&mut self, addr: u32, window: usize) -> Result<(), FastError> {
        self.block_retry(addr)?;
        while self
            .open
            .is_some_and(|(_, next)| next < self.plan[&addr].chunks.len())
        {
            self.data(window)?;
        }
        match self.end() {
            Err(FastError::NoAnswer { .. }) => {
                // the END may or may not have arrived: ask again. OK: it hadn't; STATE: it had and the block is
                // written, or it wasn't and the block was dropped; either way the pass is repeated from BLOCK
                self.open = None;
                self.one(Op::End, &[]).map(drop)
            }
            r => r,
        }
    }

    /// BLOCK, asked again when its answer is lost (BLOCK starts the block again, 3.4).
    fn block_retry(&mut self, addr: u32) -> Result<(), FastError> {
        let mut r = self.block(addr);
        for _ in 1..ATTEMPTS {
            if !matches!(r, Err(FastError::NoAnswer { .. })) {
                break;
            }
            r = self.block(addr);
        }
        r
    }

    /// COMMIT: the direct session ends and the radio re-reads its codeplug. A lost answer: COMMIT again, then STATUS
    /// (state 4, done) if that is refused STATE or unanswered.
    pub fn commit(&mut self) -> Result<(), FastError> {
        if !self.session {
            return Err(FastError::NoSession);
        }
        if self.open.is_some() {
            return Err(FastError::BlockOpen);
        }
        let r = match self.one(Op::Commit, &[]) {
            // COMMIT is safe to repeat (cps-fast.md 3.4): sent again; if the first had arrived the session is over
            // and the second is refused STATE, so STATUS says whether it ended done (4)
            Err(FastError::NoAnswer { .. }) => match self.one(Op::Commit, &[]) {
                Ok(_) => Ok(()),
                Err(FastError::NoAnswer { .. })
                | Err(FastError::Refused {
                    reason: Reason::State,
                    ..
                }) => {
                    let s = parse_status(&self.one(Op::Status, &[])?)?;
                    if s.state == 4 {
                        Ok(())
                    } else {
                        Err(FastError::NoAnswer { op: Op::Commit })
                    }
                }
                Err(e) => Err(e),
            },
            r => r.map(drop),
        };
        // only a COMMIT known to have ended the session (answered, or STATUS done after a lost answer) ends it here:
        // after any other failure the session may still be open, and `into_x_guard` stays refused
        if r.is_ok() {
            self.session = false;
        }
        r
    }

    /// ABORT: the session ends without a commit (a direct session that wrote blocks re-reads the codeplug).
    pub fn abort(&mut self) -> Result<(), FastError> {
        self.session = false;
        self.open = None;
        self.one(Op::Abort, &[]).map(drop)
    }

    pub fn status(&mut self) -> Result<FastStatus, FastError> {
        parse_status(&self.one(Op::Status, &[])?)
    }

    /// The stream bytes a preflighted block sends (0 for a blank block), for the caller's progress and timing.
    pub fn stream_len(&self, addr: u32) -> Option<usize> {
        self.plan.get(&addr).map(|p| p.stream.len())
    }

    /// The same write session on the X path: a stage 4 [`WriteGuard`] over this guard's port with exactly this guard's
    /// purpose (codeplug: the plan's ranges, checked again as [`WriteGuard::new`] checks them; the database: its
    /// area, as [`WriteGuard::new_iddb`]), for the blocks no encoding lets the fast protocol frame
    /// ([`FastError::Unframable`]) and for the database's lookups after the write. No permit is minted or taken: the
    /// one this guard was built with bought one write session, and this is that session going on in the other
    /// protocol, its bound unchanged. One way only: the X guard cannot become a fast one again.
    ///
    /// Only with no session open (after COMMIT or ABORT, or before BEGIN): else the guard comes back unchanged as the
    /// error. Any quiet a failure owes is waited out and the input drained first; the X guard then keeps
    /// [`MIN_WRITE_GAP`] from this guard's last frame.
    #[allow(clippy::result_large_err)] // the guard itself, handed back
    pub fn into_x_guard(mut self) -> Result<WriteGuard<T>, Self> {
        if self.session || self.open.is_some() {
            return Err(self);
        }
        if self.settle().is_err() {
            return Err(self);
        }
        let port = ReadOnlyGuard::from_parts(self.inner, self.last_write_end);
        let built = match (self.area, self.ranges) {
            (Some(area), _) => WriteGuard::build_iddb(port, area),
            (None, Some(ranges)) => WriteGuard::build(port, &ranges),
            (None, None) => unreachable!("a guard has a purpose"),
        };
        // the purpose was checked when this guard was built, by the same checks
        Ok(built.expect("the purpose passed the same checks when the fast guard was built"))
    }
}

impl<T: Transport> GuardPort for FastWriteGuard<T> {
    fn settle_owed(&mut self) -> io::Result<bool> {
        let owed = self.owed.is_some();
        self.settle()?;
        Ok(owed)
    }
    fn fault(&mut self) {
        self.failed();
    }
}

/// Whether a pass's failure is one sending the block again can mend.
fn recoverable(e: &FastError) -> bool {
    match e {
        FastError::NoAnswer { .. } | FastError::ErrorFrame { .. } | FastError::Malformed { .. } => {
            true
        }
        // STATE at DATA or END: the block was dropped, or END's lost answer had written it; at BLOCK it means no
        // session, which sending again does not mend
        FastError::Refused { op, reason } => match reason {
            Reason::State => matches!(op, Op::Data | Op::End),
            Reason::Crc | Reason::Stream => true,
            _ => false,
        },
        _ => false,
    }
}

impl<T: Transport> Transport for FastWriteGuard<T> {
    /// INFO, SUMS, READ and STATUS only (the read allowlist's CODEPLUG frames, hazard-checked there), with no block
    /// open. No other debug-link frame and no CPS byte while the guard exists.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let fast_read = crate::guard::allowed(bytes)
            && crate::guard::debug_parts(bytes).is_some_and(|(c, _)| c == CMD_CODEPLUG);
        if !fast_read {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refused by fast write guard: only the fast protocol's reads, and writes through its steps",
            ));
        }
        if self.open.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refused by fast write guard: a block is open",
            ));
        }
        // a failed step owes this frame its gap and drain too
        self.settle()?;
        let r = self.inner.write_all(bytes);
        self.last_write_end = Some(Instant::now());
        r
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}
