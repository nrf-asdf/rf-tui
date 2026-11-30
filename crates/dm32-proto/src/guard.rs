//! The guards between the code and the radio.
//!
//! - [`ReadOnlyGuard`]: only read requests reach the radio. Every port is opened behind it
//!   ([`crate::serial::open_readonly`]).
//! - [`WriteGuard`]: wraps a `ReadOnlyGuard` and additionally sends the CPS shim's write commands (`X 1/2/3`, `C 5`),
//!   but only inside the approved plan it was built with, and only for a holder of a [`WritePermit`].
//!
//! # The byte-stream hazard for writes
//!
//! The radio's CPS shim (cps_openfw.c `process`, `needed`, `junk`) parses a byte stream, not separate writes. It
//! skips bytes no request starts with (anything but `R W X C D`), takes a request whose header gives its length as
//! that many bytes, and takes whatever has come as the request after 3 ms of quiet (no length in the header) or
//! 50 ms (a request still short of its header's length). So the contents of one of our frames are re-read as
//! requests when the frame's start is lost, or when the line stalls for 50 ms inside it: the shim handles the part
//! that came, and the rest arrives as a fresh stream. Every such fault restarts parsing at some offset of a frame we
//! sent and reads on through contiguous bytes of it (a lost byte inside an `X 2`'s data does not: the frame is
//! still taken whole, one byte short, and verify catches the shifted data).
//!
//! What a re-parse can do, from the firmware:
//!
//! - `X 3` (`58 03`) commits the pending sector, half merged.
//! - `X 2` (`58 02 addr len ..`) merges bytes into the pending sector at addresses of its own choosing: inside our
//!   approved sector but outside our approved ranges, such as `KEEP_OUT`, and our own `X 3` then commits them.
//! - `X 1` (`58 01 s s s`) drops the pending sector, and with no sector pending prepares any sector the firmware's
//!   `writable()` allows, for a nested `X 2` and `X 3` to write.
//! - `C 6 0` / `C 6 1` (`43 06 ..`) save and reboot, once a `C 0` came earlier in the session. A `C 0` is easy to
//!   arm by accident: `43 00` is a name ending in `C` and padded with NUL, and a lone `43` at the end of a cut frame
//!   is handled after the stall as `C` with the (cleared) buffer's `00` behind it. So the guard does not rely on
//!   never arming it; it never lets `43 06` out.
//! - Everything else is harmless: `R` makes the radio talk (our next exact echo then fails), `W 1-4` and `X 4` are
//!   acknowledged no-ops, other `X` subcommands drop the pending sector (fail safe), other `C` commands and `D` only
//!   answer.
//!
//! A pending partial request never joins our next frame: [`MIN_WRITE_GAP`] (120 ms) outlasts the shim's 50 ms stall,
//! so whatever is held is handled on its own first. A hazard therefore has to lie inside one frame, and
//! [`stream_hazard`] refuses every frame the `WriteGuard` sends (headers, `X 2` data, reads and debug-link frames
//! alike) that holds `58 01`, `58 02`, `58 03` or `43 06` anywhere past its first byte. On the two corpora in
//! `conformance/codeplug` no editor-region byte pair matches an `X` pattern or `43 06`, so a JS-identical plan is
//! refused only for data like that, and the refusal names the offset.
//!
//! What stays with the other layers: the firmware's `writable()` never prepares the radio's own areas, a cut `X 2`
//! that the shim acknowledges having merged only part of passes its echo and is caught by read-back verify, and
//! sector commits are journalled, so a reboot leaves each sector old or new.

use crate::cps::{self, NAK, ProtoError, X_MERGE_MAX};
use crate::crc::crc16_ccitt_false;
use crate::transport::Transport;
use dm32_codeplug::image::{DM32_PHYS_BASE, EDITOR_REGIONS, KEEP_OUT};
use std::fmt;
use std::io;
use std::time::{Duration, Instant};

const PSEARCH: &[u8] = b"PSEARCH";
const CMD_VERSION: u8 = 0x02;
const CMD_INFO_CHIP: u8 = 0x0B;
const CMD_READ_MEM: u8 = 0x0C;
const CMD_STORAGE: u8 = 0x0F;
const READ_MAX: u16 = 1000;
const CPS_LEN_MAX: u16 = 32768;

/// A debug-link frame is admitted only for a read command with exactly the
/// payload shape that command takes, and a valid CRC.
fn debug_frame_allowed(b: &[u8]) -> bool {
    if b.len() < 8 || b[0] != 0xA5 || b[1] != 0x5A {
        return false;
    }
    let plen = usize::from(u16::from_le_bytes([b[4], b[5]]));
    if b.len() != 8 + plen {
        return false;
    }
    let crc = u16::from_le_bytes([b[6 + plen], b[7 + plen]]);
    if crc != crc16_ccitt_false(&b[2..6 + plen]) {
        return false;
    }
    let p = &b[6..6 + plen];
    let len_ok = |l: &[u8]| (1..=READ_MAX).contains(&u16::from_le_bytes([l[0], l[1]]));
    match b[2] {
        CMD_VERSION | CMD_INFO_CHIP => p.is_empty(),
        CMD_READ_MEM => p.len() == 6 && len_ok(&p[4..6]),
        CMD_STORAGE => match p.first() {
            Some(0) => p.len() == 1,
            Some(1) => p.len() == 7 && len_ok(&p[5..7]),
            _ => false, // CLAIM and anything else
        },
        _ => false,
    }
}

/// A CPS read: `R area addr_be32 len_be16`, areas 1, 2, 9 only.
fn cps_read_allowed(b: &[u8]) -> bool {
    if b.len() != 8 || b[0] != b'R' || !matches!(b[1], 1 | 2 | 9) {
        return false;
    }
    (1..=CPS_LEN_MAX).contains(&u16::from_be_bytes([b[6], b[7]]))
}

/// The whole allowlist: read-only requests and nothing else.
pub fn allowed(bytes: &[u8]) -> bool {
    bytes == PSEARCH || cps_read_allowed(bytes) || debug_frame_allowed(bytes)
}

/// Minimum quiet time between the end of one guarded write and the start of the next.
///
/// The shim's partial-request stall is 50 ms. The margin over it (70 ms) covers
/// USB transfer latency and tick jitter, neither of which has been measured on
/// real hardware, so it is deliberately generous.
pub const MIN_WRITE_GAP: Duration = Duration::from_millis(120);

/// Wraps a transport so that only read requests reach the radio.
///
/// Stream-safety invariant: the radio parses a byte stream, not separate
/// writes. An allowed debug frame can be read by the CPS shim as a harmful
/// request if it arrives within 3 ms of the previous byte during a CPS session,
/// or within the shim's 50 ms stall window after a partial `R` or `PSEARCH`
/// (cps-protocol.md sections 1 and 2.1). Example: READ_MEM with seq 0x43 is
/// `A5 5A 0C 43 06 00 ...`; the shim drops A5/5A/0C as junk and parses
/// `43 06 00` as `C 6 0`, which saves and reboots the radio. Seq 0x58 can begin
/// an `X 1` request. So the guard does not rely on callers draining first: it
/// enforces [`MIN_WRITE_GAP`] between consecutive writes.
pub struct ReadOnlyGuard<T: Transport> {
    inner: T,
    last_write_end: Option<Instant>,
}

impl<T: Transport> ReadOnlyGuard<T> {
    pub fn new(inner: T) -> Self {
        Self {
            inner,
            last_write_end: None,
        }
    }
}

impl<T: Transport> Transport for ReadOnlyGuard<T> {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if !allowed(bytes) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refused by read-only guard",
            ));
        }
        if let Some(t) = self.last_write_end {
            let left = MIN_WRITE_GAP.saturating_sub(t.elapsed());
            if !left.is_zero() {
                std::thread::sleep(left);
            }
        }
        let r = self.inner.write_all(bytes);
        // Restamp even on failure: a partial write may have reached the wire.
        self.last_write_end = Some(Instant::now());
        r
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}

// --- Writing: the permit and the write guard ---

/// Bytes in a flash sector: the unit of `X 1` / `X 3` and of the radio's sector journal.
pub const SECTOR: u32 = 4096;
/// The shim drops a pending sector after this long without a byte from the host (cps_openfw.h `CPS_SESSION_MS`).
pub const CPS_SESSION: Duration = Duration::from_secs(10);
/// How long a typed step waits for its echo by default (link.js: `Math.max(3000, this.timeout)`).
pub const REPLY_TIMEOUT: Duration = Duration::from_millis(3000);

/// Byte pairs that, read by the shim as the start of a request, could write or reboot (see the module docs).
const HAZARDS: [([u8; 2], &str); 4] = [
    ([0x58, 0x01], "X 1 (prepare a sector)"),
    ([0x58, 0x02], "X 2 (merge into the pending sector)"),
    ([0x58, 0x03], "X 3 (commit the pending sector)"),
    ([0x43, 0x06], "C 6 (save and reboot)"),
];

/// The first place in `frame`, past its own first byte, where a shim that lost the frame's start or stalled inside
/// it would read a request that can write or reboot: `(offset, what it would be)`. `None` when there is none.
pub fn stream_hazard(frame: &[u8]) -> Option<(usize, &'static str)> {
    frame.windows(2).enumerate().skip(1).find_map(|(i, w)| {
        HAZARDS
            .iter()
            .find(|(p, _)| w == p)
            .map(|&(_, what)| (i, what))
    })
}

/// The proof a [`WritePermit`] is minted from: a value of a type that implements this exists only once every write
/// gate has passed.
///
/// # Safety
///
/// Not memory safety: radio safety. Implement it only for a private type that the gate module constructs after all
/// eight gates of the stage 4 plan passed (encode_checked, identify, STORAGE INFO, UID re-read and fresh read,
/// settings-area merge, plan, backup saved, typed confirmation), and nowhere else. The one implementor that ships
/// lives in `crates/rf-tui/src/gates.rs`; `testutil::TestGates` (feature `test-util`) is the tests' stand-in.
/// See [`WritePermit`] for why this is an `unsafe trait`.
#[allow(unsafe_code)] // declaring it, which is the point; implementing it is what the lints fence
pub unsafe trait GatesPassed {}

/// Permission to build one [`WriteGuard`]. Not `Clone`, not `Copy`, no `Default`: it is consumed by
/// [`WriteGuard::new`], so one pass through the gates buys one write session.
///
/// # Who can make one, and why it is built this way
///
/// The threat is a future careless caller (a new command, a test helper promoted to `src/`, a refactor), not malice:
/// code that writes to the radio without having run the gates, compiled and shipped without anyone noticing. Rust
/// has no visibility for "one module of another crate", so the permit is protected in layers, each one checked by
/// the compiler or by a test:
///
/// 1. **The only constructor takes a [`GatesPassed`] value**, and `GatesPassed` is an `unsafe trait`: implementing it
///    takes an `unsafe impl`, which no reviewer reads past.
/// 2. **The lints make that `unsafe impl` impossible almost everywhere.** `dm32-codeplug` and `dm32-sim`
///    `#![forbid(unsafe_code)]`; `dm32-proto`, `rf-tui`'s library and its binary `#![deny(unsafe_code)]`, allowed
///    back in only by file (`safe_write.rs` for its OS calls, this file to declare the trait, `testutil.rs` for the
///    test token, and `gates.rs`).
/// 3. **Inside `rf-tui`, privacy does the rest**: the implementing type is private to `gates.rs`, so no other
///    module can construct it, and so no other module can mint a permit.
/// 4. **The test token stays out of shipped code**: `TestGates` exists only with the `test-util` feature, which only
///    dev-dependencies enable; CI's `cargo check -p rf-tui --release` builds without it, so a `src/` use fails
///    there.
/// 5. **`tests/permit_callers.rs` scans every crate's source** and fails if `WritePermit::new`, an implementation of
///    `GatesPassed`, `TestGates`, or an `allow(unsafe_code)` turns up outside the files named above, or if one of
///    the lint attributes is removed.
///
/// A sealed trait cannot do this (its implementor would have to live in this crate, which cannot see the gates),
/// and a private field alone protects only within one crate.
#[must_use = "a permit does nothing until a WriteGuard is built with it"]
pub struct WritePermit {
    _sealed: (),
}

impl WritePermit {
    /// Mint a permit from the gates' proof. See the type's docs for who may call this.
    pub fn new<G: GatesPassed>(proof: G) -> Self {
        drop(proof);
        Self { _sealed: () }
    }
}

impl fmt::Debug for WritePermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WritePermit")
    }
}

/// One typed write step, by image address (the wire carries image address + `DM32_PHYS_BASE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Prepare { sector: u32 },
    Merge { addr: u32, len: usize },
    Commit { sector: u32 },
    Close,
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Step::Prepare { sector } => write!(f, "X 1 sector 0x{sector:05X}"),
            Step::Merge { addr, len } => write!(f, "X 2 0x{addr:05X}+{len}"),
            Step::Commit { sector } => write!(f, "X 3 sector 0x{sector:05X}"),
            Step::Close => f.write_str("C 5"),
        }
    }
}

/// Why the write guard refused or a step failed. Addresses are image addresses.
#[derive(Debug, thiserror::Error)]
pub enum GuardError {
    #[error("write range 0x{addr:05X}+{len} is empty or runs past the address space")]
    BadRange { addr: u32, len: u32 },
    #[error("write range 0x{addr:05X}+{len} is not inside one editor region")]
    OutsideEditorRegions { addr: u32, len: u32 },
    #[error("write range 0x{addr:05X}+{len} overlaps KEEP_OUT (the radio's settings block)")]
    KeepOut { addr: u32, len: u32 },
    #[error("write range 0x{addr:05X}+{len} crosses a 4 KB sector")]
    CrossesSector { addr: u32, len: u32 },
    #[error("0x{addr:05X} is not the start of a sector")]
    NotSectorStart { addr: u32 },
    #[error("sector 0x{sector:05X} is not in the approved plan")]
    SectorNotApproved { sector: u32 },
    #[error("no sector is pending: X 1 first")]
    NoPendingSector,
    #[error("an X 2 of no bytes at 0x{addr:05X}")]
    MergeEmpty { addr: u32 },
    #[error("an X 2 of {len} bytes at 0x{addr:05X}: at most {X_MERGE_MAX}")]
    MergeTooLong { addr: u32, len: usize },
    #[error("X 2 0x{addr:05X}+{len} is not inside one approved range")]
    MergeOutsideRanges { addr: u32, len: usize },
    #[error("X 2 0x{addr:05X}+{len} is not inside the pending sector 0x{sector:05X}")]
    MergeOutsidePendingSector { addr: u32, len: usize, sector: u32 },
    #[error(
        "not sent: byte {offset} of the frame would start {pattern} if the radio lost the frame's start or stalled there"
    )]
    StreamHazard {
        offset: usize,
        pattern: &'static str,
    },
    #[error("{step}: no answer")]
    NoAnswer { step: Step },
    #[error("{step}: {source}")]
    Proto { step: Step, source: ProtoError },
    #[error("{step}: I/O error: {source}")]
    Io { step: Step, source: io::Error },
}

fn sector_of(addr: u32) -> u32 {
    addr - addr % SECTOR
}

/// An approved range: inside one editor region, clear of `KEEP_OUT`, inside one sector.
fn check_range(addr: u32, len: u32) -> Result<(), GuardError> {
    let (a, end) = (u64::from(addr), u64::from(addr) + u64::from(len));
    if len == 0 || end > 1 << 32 {
        return Err(GuardError::BadRange { addr, len });
    }
    if !EDITOR_REGIONS
        .iter()
        .any(|&(ra, rb)| a >= ra as u64 && end <= rb as u64)
    {
        return Err(GuardError::OutsideEditorRegions { addr, len });
    }
    if KEEP_OUT
        .iter()
        .any(|&(ka, kb)| a < kb as u64 && (ka as u64) < end)
    {
        return Err(GuardError::KeepOut { addr, len });
    }
    if a / u64::from(SECTOR) != (end - 1) / u64::from(SECTOR) {
        return Err(GuardError::CrossesSector { addr, len });
    }
    Ok(())
}

/// A [`ReadOnlyGuard`] that may also write, inside one approved plan.
///
/// Built from the read-only guard of an already open port (so [`crate::serial::open_readonly`] stays the only way to
/// open one), a [`WritePermit`], and the plan's ranges: `(image address, length)` pairs, each inside one
/// `EDITOR_REGIONS` span, clear of `KEEP_OUT` and inside one 4 KB sector, all checked here. The ranges are plain
/// pairs because the plan's `Run`s belong to `dm32-codeplug` (the planner is pure and the model crate has no I/O);
/// the writer passes `(run.addr, run.bytes.len())`.
///
/// Writes go only through the typed steps, each of which sends one frame, waits for the reply and requires the exact
/// echo ([`cps::expect_echo`]):
///
/// - [`prepare`](Self::prepare) (`X 1`) only for a sector some range lies in;
/// - [`merge`](Self::merge) (`X 2`) only with a sector pending, at most 1024 bytes, wholly inside one range and the
///   pending sector;
/// - [`commit`](Self::commit) (`X 3`) only with a sector pending;
/// - [`close`](Self::close) (`C 5`).
///
/// The raw [`Transport::write_all`] takes only what [`allowed`] takes (reads), and debug-link frames only while no
/// sector is pending. `C 0`, `C 6` and every other request are refused on every path. Every frame, typed or raw,
/// waits out [`MIN_WRITE_GAP`] and is refused if [`stream_hazard`] finds a hazard in it, which also refuses a few
/// reads the read-only guard takes (an address holding `43 06`, a debug frame with seq `0x43`).
///
/// The pending sector is tracked as the firmware keeps it: set only by an `X 1` answered with its exact echo,
/// dropped by every `X 3` (answered or not), by `C 5`, by an `X 1` (the firmware refuses one while a sector is
/// pending, and drops it), by any failed step, and after [`CPS_SESSION`] without a frame. Where the guard cannot know
/// the radio's state (no answer), it assumes no sector is pending, which can only make it refuse more.
pub struct WriteGuard<T: Transport> {
    inner: T,
    last_write_end: Option<Instant>,
    ranges: Vec<(u32, u32)>,
    pending: Option<u32>,
    reply_timeout: Duration,
    session: Duration,
}

impl<T: Transport> WriteGuard<T> {
    pub fn new(
        port: ReadOnlyGuard<T>,
        permit: WritePermit,
        ranges: &[(u32, u32)],
    ) -> Result<Self, GuardError> {
        drop(permit);
        for &(addr, len) in ranges {
            check_range(addr, len)?;
        }
        Ok(Self {
            inner: port.inner,
            last_write_end: port.last_write_end,
            ranges: ranges.to_vec(),
            pending: None,
            reply_timeout: REPLY_TIMEOUT,
            session: CPS_SESSION,
        })
    }

    /// How long each typed step waits for its echo.
    pub fn with_reply_timeout(mut self, d: Duration) -> Self {
        self.reply_timeout = d;
        self
    }

    /// Forget the pending sector sooner than the firmware does. Only shortening is taken (believing a sector pending
    /// longer than the radio keeps it could only be wrong one way), so this is clamped to [`CPS_SESSION`].
    pub fn with_session_timeout(mut self, d: Duration) -> Self {
        self.session = d.min(CPS_SESSION);
        self
    }

    pub fn session_timeout(&self) -> Duration {
        self.session
    }

    /// The image address of the sector the guard believes pending on the radio.
    pub fn pending(&self) -> Option<u32> {
        if self.expired() { None } else { self.pending }
    }

    fn expired(&self) -> bool {
        self.last_write_end
            .is_some_and(|t| t.elapsed() >= self.session)
    }

    fn expire(&mut self) {
        if self.expired() {
            self.pending = None;
        }
    }

    /// `X 1` for the sector at image address `sector` (4 KB aligned), which some approved range must lie in.
    pub fn prepare(&mut self, sector: u32) -> Result<(), GuardError> {
        self.expire();
        if !sector.is_multiple_of(SECTOR) {
            return Err(GuardError::NotSectorStart { addr: sector });
        }
        if !self.ranges.iter().any(|&(a, _)| sector_of(a) == sector) {
            return Err(GuardError::SectorNotApproved { sector });
        }
        let frame = cps::x_prepare((sector + DM32_PHYS_BASE) / SECTOR);
        self.pending = None;
        self.exchange(&frame, Step::Prepare { sector })?;
        self.pending = Some(sector);
        Ok(())
    }

    /// `X 2` of `data` at image address `addr`.
    pub fn merge(&mut self, addr: u32, data: &[u8]) -> Result<(), GuardError> {
        self.expire();
        let sector = self.pending.ok_or(GuardError::NoPendingSector)?;
        let len = data.len();
        if len == 0 {
            return Err(GuardError::MergeEmpty { addr });
        }
        if len > X_MERGE_MAX {
            return Err(GuardError::MergeTooLong { addr, len });
        }
        let end = u64::from(addr) + len as u64;
        if !self
            .ranges
            .iter()
            .any(|&(a, l)| addr >= a && end <= u64::from(a) + u64::from(l))
        {
            return Err(GuardError::MergeOutsideRanges { addr, len });
        }
        // inside one range means inside one sector, as the ranges were checked
        if sector_of(addr) != sector {
            return Err(GuardError::MergeOutsidePendingSector { addr, len, sector });
        }
        let frame =
            cps::x_merge(addr + DM32_PHYS_BASE, data).map_err(|source| GuardError::Proto {
                step: Step::Merge { addr, len },
                source,
            })?;
        if let Some((offset, pattern)) = stream_hazard(&frame) {
            return Err(GuardError::StreamHazard { offset, pattern });
        }
        let r = self.exchange(&frame, Step::Merge { addr, len });
        if r.is_err() {
            self.pending = None;
        }
        r
    }

    /// `X 3`: commit the pending sector. Returns its image address.
    pub fn commit(&mut self) -> Result<u32, GuardError> {
        self.expire();
        let sector = self.pending.take().ok_or(GuardError::NoPendingSector)?;
        self.exchange(&cps::x_commit(), Step::Commit { sector })?;
        Ok(sector)
    }

    /// `C 5`: end the session (the radio drops any pending sector and re-reads its codeplug if one was committed).
    pub fn close(&mut self) -> Result<(), GuardError> {
        self.pending = None;
        self.exchange(&cps::close_c5(), Step::Close)
    }

    /// Waits out the gap, writes, restamps (even on failure: a partial write may have reached the wire).
    fn send_frame(&mut self, bytes: &[u8]) -> io::Result<()> {
        if let Some(t) = self.last_write_end {
            let left = MIN_WRITE_GAP.saturating_sub(t.elapsed());
            if !left.is_zero() {
                std::thread::sleep(left);
            }
        }
        let r = self.inner.write_all(bytes);
        self.last_write_end = Some(Instant::now());
        r
    }

    /// One typed frame out and its exact echo back.
    fn exchange(&mut self, frame: &[u8], step: Step) -> Result<(), GuardError> {
        if let Some((offset, pattern)) = stream_hazard(frame) {
            return Err(GuardError::StreamHazard { offset, pattern });
        }
        let want = cps::expected_echo(frame)
            .map_err(|source| GuardError::Proto { step, source })?
            .len();
        self.send_frame(frame)
            .map_err(|source| GuardError::Io { step, source })?;
        let got = self
            .read_reply(want)
            .map_err(|source| GuardError::Io { step, source })?;
        if got.is_empty() {
            return Err(GuardError::NoAnswer { step });
        }
        cps::expect_echo(frame, &got).map_err(|source| GuardError::Proto { step, source })
    }

    /// Up to `want` bytes before the reply deadline; a leading `2D` (the shim's one-byte refusal) ends it early.
    fn read_reply(&mut self, want: usize) -> io::Result<Vec<u8>> {
        let deadline = Instant::now() + self.reply_timeout;
        let mut got = Vec::with_capacity(want);
        let mut buf = [0u8; 2];
        while got.len() < want && !(want > 1 && got.first() == Some(&NAK)) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let n = self.inner.read(&mut buf[..want - got.len()], left)?;
            got.extend_from_slice(&buf[..n]);
        }
        Ok(got)
    }
}

impl<T: Transport> Transport for WriteGuard<T> {
    /// Reads only (the [`allowed`] list), debug-link frames only with no sector pending, nothing with a stream hazard.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let deny = |why: &str| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                why.to_string(),
            ))
        };
        if !allowed(bytes) {
            return deny(
                "refused by write guard: writes go through prepare, merge, commit and close",
            );
        }
        self.expire();
        if bytes.starts_with(&[0xA5, 0x5A]) && self.pending.is_some() {
            return deny("refused by write guard: no debug-link frame while a sector is pending");
        }
        if let Some((offset, pattern)) = stream_hazard(bytes) {
            return deny(&format!(
                "refused by write guard: byte {offset} of the frame could be read as {pattern}"
            ));
        }
        self.send_frame(bytes)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}
