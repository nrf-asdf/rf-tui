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
//! A byte held from a cut frame (a request still short of its header) cannot combine with our next frame into a
//! hazard. Byte 0 of every frame we send is `58` (X), `43` (C 5), `52` (R), `50` (PSEARCH, junk to the shim) or `A5`
//! (debug link, junk), so a held byte plus our byte 0 forms a harmless sub-command: `X 0x58/0x43/0x52/0x50/0xA5`
//! (drop the pending sector and refuse), `C 0x58/0x43/0x52/0xA5` (answer only) or `C 0x50` (`C P`, taken as
//! gap-terminated text). Either way the shim then parses on from inside our frame, past byte 0, where
//! [`stream_hazard`] keeps it clean. Normally the byte is not even held that long: the shim handles a short request
//! after its 50 ms stall (on its tick, or when our next bytes arrive; cps_feed), and [`MIN_WRITE_GAP`] is 120 ms. A
//! hazard therefore has to lie inside one frame, and [`stream_hazard`] refuses every frame the `WriteGuard` sends
//! (headers, `X 2` data, reads and debug-link frames alike) that holds `58 01`, `58 02`, `58 03` or `43 06` anywhere
//! past its first byte.
//!
//! Real codeplug data does hold those pairs (a 6.25 kHz UHF frequency `75 43 06 4x`, BCD IDs with `4306` or `5801`,
//! key bytes; and headers, whose address and length bytes vary). So the send-time refusal is never the only check:
//! [`cps::merge_frames`] frames every run so that no frame holds a hazard (splitting a pair in the data between two
//! frames, and choosing boundaries whose headers are clean too), and [`cps::preflight`] runs it over the whole plan
//! before the backup and the confirmation, so a plan that cannot be framed is refused with nothing sent. The frames
//! match the web app's wherever its framing is already clean; elsewhere they differ on the wire only.
//!
//! What stays with the other layers:
//!
//! - The firmware's `writable()` never prepares the radio's own areas.
//! - A cut `X 2` that the shim acknowledges having merged only part of passes its echo, and read-back verify
//!   catches it. (With the cut inside the 8-byte header, `len > req_len - 8u` underflows at cps_openfw.c:437 and the
//!   shim merges `req[6] << 8` cleared zeros over our own range, then acknowledges. [`cps::merge_frames`] caps a
//!   frame at 255 data bytes, so `req[6]` is `00` and such a cut merges nothing; [`WriteGuard::merge`] itself still
//!   takes up to 1024.)
//! - A lost or cut byte of an `X 1` leaves the shim preparing a different sector (a cut last byte is read as the
//!   buffer's cleared `00`), yet the echo is still `58 01`. That is harmless only because the shim drops every `X 2`
//!   byte outside its pending sector (cps_openfw.c:442), so our merges land nowhere and the commit rewrites that sector
//!   unchanged. Verify then fails on our run.
//! - Sector commits are journalled, so a reboot leaves each sector old or new.

#[cfg(feature = "test-util")]
use crate::cps::X_MERGE_MAX;
use crate::cps::{self, MERGE_FRAME_MAX, NAK, ProtoError};
use crate::crc::crc16_ccitt_false;
use crate::transport::{Transport, drain_bounded};
use dm32_codeplug::iddb::{AREA1, AREA1_SIZE, AREA2, DM32_OPENFW_END};
use dm32_codeplug::image::{DM32_PHYS_BASE, EDITOR_REGIONS, KEEP_OUT};
use std::fmt;
use std::io;
use std::time::{Duration, Instant};

const PSEARCH: &[u8] = b"PSEARCH";
const CMD_VERSION: u8 = 0x02;
/// GET_VIEW (debuglink_proto.h `DL_CMD_GET_VIEW`; debuglink.c `cmd_get_view` :432-452): renders one view section
/// as text, a pure read.
const CMD_GET_VIEW: u8 = 0x09;
const CMD_INFO_CHIP: u8 = 0x0B;
const CMD_READ_MEM: u8 = 0x0C;
const CMD_STORAGE: u8 = 0x0F;
/// IDDB (debuglink_proto.h `DL_CMD_IDDB`; debuglink_iddb.c): looks one DMR ID up in the database, a pure read.
const CMD_IDDB: u8 = crate::iddb::CMD_IDDB;
/// CODEPLUG (debuglink_proto.h `DL_CMD_CODEPLUG`; cps_fast.c): the fast protocol. Its pure reads only: INFO (op 0),
/// SUMS (1), READ (2) and STATUS (8) (`op_info`, `op_sums`, `op_read`, `op_status`); every other operation (BEGIN,
/// BLOCK, DATA, END, COMMIT, ABORT) can write and is refused here ([`crate::fast::FastWriteGuard`] sends them).
const CMD_CODEPLUG: u8 = crate::iddb::CMD_CODEPLUG;
const READ_MAX: u16 = 1000;
const CPS_LEN_MAX: u16 = 32768;

/// A debug-link frame is admitted only for a read command with exactly the
/// payload shape that command takes, and a valid CRC.
fn debug_frame_allowed(b: &[u8]) -> bool {
    let Some((cmd, p)) = debug_parts(b) else {
        return false;
    };
    let len_ok = |l: &[u8]| (1..=READ_MAX).contains(&u16::from_le_bytes([l[0], l[1]]));
    match cmd {
        CMD_VERSION | CMD_INFO_CHIP => p.is_empty(),
        // one section byte; and, as the frame carries a caller-chosen seq and section, never a frame the CPS shim
        // could re-read as a write or reboot past its first byte (seq 0x58 then `01`, section 0x43 then CRC `06`, ...)
        CMD_GET_VIEW => p.len() == 1 && cps::stream_hazard(b).is_none(),
        CMD_READ_MEM => p.len() == 6 && len_ok(&p[4..6]),
        // a u32 DMR ID; the ID is the caller's, so as for GET_VIEW never a frame with a hazard past its first byte
        CMD_IDDB => p.len() == 4 && cps::stream_hazard(b).is_none(),
        // the pure reads in their exact shapes: INFO, SUMS (a block, 1..=16 of them), READ (a block, an offset),
        // STATUS; the seq, address and offset are the caller's, so never a frame with a hazard past its first byte
        CMD_CODEPLUG => {
            let block =
                |a: &[u8]| u32::from_le_bytes([a[0], a[1], a[2], a[3]]).is_multiple_of(SECTOR);
            let shape = match p.first() {
                Some(0) | Some(8) => p.len() == 1,
                Some(1) => p.len() == 6 && block(&p[1..5]) && (1..=16).contains(&p[5]),
                Some(2) => p.len() == 7 && block(&p[1..5]),
                _ => false,
            };
            shape && cps::stream_hazard(b).is_none()
        }
        CMD_STORAGE => match p.first() {
            Some(0) => p.len() == 1,
            Some(1) => p.len() == 7 && len_ok(&p[5..7]),
            _ => false, // CLAIM and anything else
        },
        _ => false,
    }
}

/// A whole debug-link frame (sync, a length field that matches, a valid CRC): its command and payload.
pub(crate) fn debug_parts(b: &[u8]) -> Option<(u8, &[u8])> {
    if b.len() < 8 || b[0] != 0xA5 || b[1] != 0x5A {
        return None;
    }
    let plen = usize::from(u16::from_le_bytes([b[4], b[5]]));
    if b.len() != 8 + plen {
        return None;
    }
    let crc = u16::from_le_bytes([b[6 + plen], b[7 + plen]]);
    if crc != crc16_ccitt_false(&b[2..6 + plen]) {
        return None;
    }
    Some((b[2], &b[6..6 + plen]))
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
    /// The last write was a CODEPLUG frame: the next one, if also CODEPLUG, needs no gap.
    last_fast: bool,
}

impl<T: Transport> ReadOnlyGuard<T> {
    pub fn new(inner: T) -> Self {
        Self {
            inner,
            last_write_end: None,
            last_fast: false,
        }
    }

    /// For the live guards ([`crate::live`]): the port and when it was last written, so the gap carries over.
    pub(crate) fn into_parts(self) -> (T, Option<Instant>) {
        (self.inner, self.last_write_end)
    }

    /// For [`crate::fast::FastWriteGuard::into_x_guard`]: a port handed back with when it was last written, so the
    /// gap carries over.
    pub(crate) fn from_parts(inner: T, last_write_end: Option<Instant>) -> Self {
        Self {
            inner,
            last_write_end,
            last_fast: false,
        }
    }

    /// For [`crate::live::block_fence`]: the port and its last write time, borrowed.
    pub(crate) fn parts_mut(&mut self) -> (&mut T, &mut Option<Instant>) {
        (&mut self.inner, &mut self.last_write_end)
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
        // Two consecutive CODEPLUG frames (on this allowlist, so both hazard-checked) need no gap between them
        // (crate::fast's docs, with the firmware's evidence); every other frame, and the first CODEPLUG frame after
        // one, waits it out.
        let fast = debug_parts(bytes).is_some_and(|(c, _)| c == CMD_CODEPLUG);
        if let Some(t) = self.last_write_end
            && !(fast && self.last_fast)
        {
            let left = MIN_WRITE_GAP.saturating_sub(t.elapsed());
            if !left.is_zero() {
                std::thread::sleep(left);
            }
        }
        let r = self.inner.write_all(bytes);
        // Restamp even on failure: a partial write may have reached the wire.
        self.last_write_end = Some(Instant::now());
        self.last_fast = fast;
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

pub use crate::cps::stream_hazard;

/// The proof a [`WritePermit`] is minted from: a value of a type that implements this exists only once every write
/// gate has passed.
///
/// # Safety
///
/// Not memory safety: radio safety. Implement it only for a private type that the gate module constructs after all
/// eight gates of the stage 4 plan passed (encode_checked, identify, STORAGE INFO, UID re-read and fresh read,
/// settings-area merge, plan, backup saved, typed confirmation), and nowhere else. The one implementor that ships
/// lives in `crates/rf-tui/src/gates.rs`, and nothing else implements it, tests included: tests build their guard
/// with `WriteGuard::new_for_test` (feature `test-util`), which takes no permit and no serial port. See [`WritePermit`] for why this is an
/// `unsafe trait`.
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
///    back in only by file (`safe_write.rs` for its OS calls, this file to declare the trait, and `gates.rs`).
/// 3. **Inside `rf-tui`, privacy does the rest**: the implementing type is private to `gates.rs`, so no other
///    module can construct it, and so no other module can mint a permit.
/// 4. **Tests cannot reach a real port.** dev-dependencies (and so `test-util`) apply to `tests/`, `examples/` and
///    `benches/` too, so the tests' way in is not a permit at all: `WriteGuard::new_for_test` (feature `test-util`) takes the test token
///    `TestGates` (feature `test-util` only; CI's `cargo check -p rf-tui --release` builds without it) and only a
///    transport implementing [`TestTransport`], which `SerialTransport` does not and, by the orphan rule, no crate
///    but this one could make it.
/// 5. **`tests/permit_callers.rs` scans every `.rs` file of every crate** (`src`, `tests`, `examples`, `benches`,
///    `build.rs`) and fails if:
///    - `WritePermit::new`, an implementation of `GatesPassed`, or an `allow(unsafe_code)` turns up outside the files
///      named above;
///    - `TestTransport` is implemented anywhere but `dm32-proto/src/testutil.rs`, `dm32-sim/src/radio.rs` and
///      `dm32-proto/tests/write_guard.rs` (an allowlist: a wrapper around `serialport` or a device file would
///      otherwise let the test token drive a radio);
///    - `TestGates` is named in `src/` outside this crate;
///    - a non-src target (a top-level file of `tests/`, `examples/` or `benches/`, with the files in that
///      directory's subdirectories it can include) names `TestGates` or `new_for_test` and also `open_readonly`,
///      `serial::`, `SerialTransport` or `serialport`;
///    - one of the lint attributes is removed.
///
/// **What this does not do.** It stops a careless caller, not a determined one. Someone who renames the trait on
/// import, builds a needle out of pieces, or adds their file to an allowlist can get past the scan; the scan's job is
/// to make that a deliberate act a reviewer sees in the diff, not an accident.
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

// --- The flasher's stub link: the port without the read-only guard ---

/// The proof a [`StubPortPermit`] is minted from: a value of a type that implements this exists only once a real
/// port's own flash gate (gate 0 of `crates/rf-tui/src/gates/flash.rs`) has passed: the cable's USB ID checked, and
/// a read-only identify (through this guard) found a DM-32UV on the open firmware, or nothing (recovery only).
///
/// # Safety
///
/// Not memory safety: radio safety, as [`GatesPassed`]. Implement it only for a private type that the flash gate
/// file constructs after that decision passed, and nowhere else; `dm32-proto/tests/permit_callers.rs` fails if
/// `StubPortPermit::new` or an implementation of this trait turns up in any other file.
#[allow(unsafe_code)] // declaring it, which is the point; implementing it is what the lints fence
pub unsafe trait RealPortChecked {}

/// Permission to take the read-only guard off one open port for the flasher's stub link ([`ReadOnlyGuard::
/// into_stub_port`]). Not `Clone`, not `Copy`, no `Default`: consumed by `into_stub_port`.
///
/// Why the flasher needs the guard off at all: its `DL_STUB` frames (`dm32-flash`'s `handoff.rs`) load code into the
/// radio's RAM and hand the SoC to it, and the stub's own frames after that are not debug-link frames; neither is a
/// read, so neither is on [`allowed`]. What stands between those frames and the radio instead is the flash gates in
/// `crates/rf-tui/src/gates/flash.rs` (gate 0, the cable and identify, mints this; the flash permit, minted there
/// too, is what `StubWriter` takes to write). The same layers as [`WritePermit`]'s protect it.
#[must_use = "a permit does nothing until a port is converted with it"]
pub struct StubPortPermit {
    _sealed: (),
}

impl StubPortPermit {
    /// Mint a permit from gate 0's proof. Only the flash gate file may call this (see the type's docs).
    pub fn new<G: RealPortChecked>(proof: G) -> Self {
        drop(proof);
        Self { _sealed: () }
    }
}

impl fmt::Debug for StubPortPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StubPortPermit")
    }
}

/// An open port with the read-only guard taken off for the flasher's stub link (see [`StubPortPermit`]). Every byte
/// goes through as written; the first write still waits out [`MIN_WRITE_GAP`] after the guard's last one.
pub struct StubPort<T: Transport> {
    inner: T,
    last_write_end: Option<Instant>,
}

impl<T: Transport> ReadOnlyGuard<T> {
    /// The port without the read-only guard, for the flasher's stub link. Takes a [`StubPortPermit`], which only the
    /// flash gate file mints after a real port's gate 0 passed.
    pub fn into_stub_port(self, permit: StubPortPermit) -> StubPort<T> {
        drop(permit);
        let (inner, last_write_end) = self.into_parts();
        StubPort {
            inner,
            last_write_end,
        }
    }
}

impl<T: Transport> Transport for StubPort<T> {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if let Some(t) = self.last_write_end.take() {
            let left = MIN_WRITE_GAP.saturating_sub(t.elapsed());
            if !left.is_zero() {
                std::thread::sleep(left);
            }
        }
        self.inner.write_all(bytes)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}

/// A transport that is not a serial port: the only kind `WriteGuard::new_for_test` (feature `test-util`) takes. Implemented by
/// `testutil`'s scripted transports and by the sim's radio; test files implement it for their own wrappers.
///
/// It cannot be sealed (the sim, downstream of this crate, implements it). `SerialTransport` is safe by construction:
/// it is defined in this crate, so the orphan rule lets no other crate implement this trait for it, and this crate
/// does not. But any crate can implement it for its own wrapper around a `serialport` port or a device file, and the
/// compiler cannot tell such a wrapper from a test double. That is held by `tests/permit_callers.rs`, which allows
/// implementations in three named files only (see [`WritePermit`], layer 5): a check against a careless caller, not
/// a determined one.
///
/// ```compile_fail
/// fn takes<T: dm32_proto::guard::TestTransport>() {}
/// takes::<dm32_proto::serial::SerialTransport>();
/// ```
pub trait TestTransport: Transport {}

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
    #[error("an X 2 of {len} bytes at 0x{addr:05X}: at most {cap}")]
    MergeTooLong { addr: u32, len: usize, cap: usize },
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
    #[error(
        "openfw_end 0x{openfw_end_phys:06X} is not a page boundary above the database's area 2 (0x{IDDB_AREA2_PHYS_START:06X}) \
         and at most 0x{IDDB_OPENFW_END_MAX:06X}"
    )]
    BadOpenfwEnd { openfw_end_phys: u32 },
    #[error("not one well-formed X 2 frame")]
    NotAMergeFrame,
    #[error(
        "an X 2 frame of {len} bytes at 0x{addr:05X}: merge_frame takes at most {MERGE_FRAME_MAX}"
    )]
    FrameTooLong { addr: u32, len: usize },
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
pub(crate) fn check_range(addr: u32, len: u32) -> Result<(), GuardError> {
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

// --- The DMR ID database session ---

/// Area 1 of the DMR ID database, physical: the radio reader's `flash_base() + 0x30000`, 256 KB (dmr_iddb.c:23-26,
/// with board.c's `openfw_flash` 0x720000).
pub const IDDB_AREA1_PHYS: std::ops::Range<u32> =
    (AREA1 + DM32_PHYS_BASE)..(AREA1 + AREA1_SIZE + DM32_PHYS_BASE);
/// Where area 2 starts, physical (`flash_base() + 0xB8000`); it runs up to the radio's `openfw_end`.
pub const IDDB_AREA2_PHYS_START: u32 = AREA2 + DM32_PHYS_BASE;
/// The highest `openfw_end` a database session takes: the DM-32UV's (board.c), where its native codeplug starts.
pub const IDDB_OPENFW_END_MAX: u32 = DM32_OPENFW_END;

/// Whether `[a, b)` (image addresses) overlaps a half-open span of `spans`.
const fn overlaps_any(a: usize, b: usize, spans: &[(usize, usize)]) -> bool {
    let mut i = 0;
    while i < spans.len() {
        if a < spans[i].1 && spans[i].0 < b {
            return true;
        }
        i += 1;
    }
    false
}

// The database areas, checked when this crate compiles rather than trusted: whole pages, area 1 below area 2, clear
// of every codeplug region the editor writes, and above the radio's own areas (the EEPROM image 0x700000, the
// calibration copy, settings ring, journal, satellite and stub sectors up to 0x720000), and below the native codeplug.
const _: () = {
    let a1 = (IDDB_AREA1_PHYS.start - DM32_PHYS_BASE) as usize;
    let a1_end = (IDDB_AREA1_PHYS.end - DM32_PHYS_BASE) as usize;
    let a2 = (IDDB_AREA2_PHYS_START - DM32_PHYS_BASE) as usize;
    let top = (IDDB_OPENFW_END_MAX - DM32_PHYS_BASE) as usize;
    assert!(
        a1.is_multiple_of(SECTOR as usize)
            && a1_end.is_multiple_of(SECTOR as usize)
            && a2.is_multiple_of(SECTOR as usize)
    );
    assert!(IDDB_AREA1_PHYS.start >= 0x720000);
    assert!(a1 < a1_end && a1_end <= a2 && a2 < top);
    assert!(IDDB_OPENFW_END_MAX <= 0xF00000);
    assert!(!overlaps_any(a1, a1_end, &EDITOR_REGIONS) && !overlaps_any(a2, top, &EDITOR_REGIONS));
    assert!(!overlaps_any(a1, a1_end, &KEEP_OUT) && !overlaps_any(a2, top, &KEEP_OUT));
};

/// The database space of one radio: its `openfw_end` (physical), from the radio at run time. A
/// [`WriteGuard::new_iddb`] session writes whole 4 KB pages of area 1 ([`IDDB_AREA1_PHYS`]) and of area 2
/// ([`IDDB_AREA2_PHYS_START`] up to `openfw_end_phys`), and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IddbArea {
    pub openfw_end_phys: u32,
}

impl IddbArea {
    /// The page-aligned image addresses of every database page, area 1 then area 2. `openfw_end_phys` must be a page
    /// boundary above area 2's start and at most [`IDDB_OPENFW_END_MAX`]: anything else is refused rather than
    /// rounded, since a radio reporting it is not one whose map we know.
    pub(crate) fn pages(self) -> Result<Vec<u32>, GuardError> {
        let end = self.openfw_end_phys;
        if !end.is_multiple_of(SECTOR) || end <= IDDB_AREA2_PHYS_START || end > IDDB_OPENFW_END_MAX
        {
            return Err(GuardError::BadOpenfwEnd {
                openfw_end_phys: end,
            });
        }
        Ok(IDDB_AREA1_PHYS
            .step_by(SECTOR as usize)
            .chain((IDDB_AREA2_PHYS_START..end).step_by(SECTOR as usize))
            .map(|p| p - DM32_PHYS_BASE)
            .collect())
    }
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
///
/// # The DMR ID database session
///
/// [`new_iddb`](Self::new_iddb) builds the same guard for the database instead of the codeplug: its approved ranges
/// are every whole 4 KB page of the two database areas ([`IddbArea`]), and only those. No codeplug region, no
/// `KEEP_OUT`, nothing of the radio's own areas, nothing at or past `openfw_end`: a page outside the areas is
/// [`GuardError::SectorNotApproved`] at `X 1`, a merge running past a page's end [`GuardError::MergeOutsideRanges`].
/// Every other check (typed steps, exact echoes, the pending sector, stream hazards, [`MIN_WRITE_GAP`], the raw path's
/// reads-only) is the codeplug session's, unchanged. The firmware does not narrow this for us: its `writable()`
/// (cps_openfw.c:359-377) takes any sector of the EEPROM image (0x700000..0x710000) or of 0x720000..`openfw_end`
/// clear of the settings ring, journal and native codeplug, the 1 MB flash codeplug image included. Within the areas
/// the guard admits any page: which pages change is the planner's, as the codeplug plan's ranges are.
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
        Self::build(port, ranges)
    }

    /// The tests' way in: no permit, the test token, and only a [`TestTransport`] (never a serial port), with the
    /// same range checks and the same guard. Feature `test-util` only.
    #[cfg(feature = "test-util")]
    pub fn new_for_test(
        port: ReadOnlyGuard<T>,
        _token: crate::testutil::TestGates,
        ranges: &[(u32, u32)],
    ) -> Result<Self, GuardError>
    where
        T: TestTransport,
    {
        Self::build(port, ranges)
    }

    /// A database session (see the type's docs): every whole page of the two database areas below
    /// `area.openfw_end_phys`, nothing else. The same permit as [`new`](Self::new); one pass through the gates buys
    /// one session of either kind.
    pub fn new_iddb(
        port: ReadOnlyGuard<T>,
        permit: WritePermit,
        area: IddbArea,
    ) -> Result<Self, GuardError> {
        drop(permit);
        Self::build_iddb(port, area)
    }

    /// [`new_iddb`](Self::new_iddb) for tests, as [`new_for_test`](Self::new_for_test) is for [`new`](Self::new):
    /// the test token, a [`TestTransport`] only. Feature `test-util` only.
    #[cfg(feature = "test-util")]
    pub fn new_iddb_for_test(
        port: ReadOnlyGuard<T>,
        _token: crate::testutil::TestGates,
        area: IddbArea,
    ) -> Result<Self, GuardError>
    where
        T: TestTransport,
    {
        Self::build_iddb(port, area)
    }

    pub(crate) fn build_iddb(port: ReadOnlyGuard<T>, area: IddbArea) -> Result<Self, GuardError> {
        let ranges: Vec<(u32, u32)> = area.pages()?.into_iter().map(|p| (p, SECTOR)).collect();
        Ok(Self {
            inner: port.inner,
            last_write_end: port.last_write_end,
            ranges,
            pending: None,
            reply_timeout: REPLY_TIMEOUT,
            session: CPS_SESSION,
        })
    }

    pub(crate) fn build(port: ReadOnlyGuard<T>, ranges: &[(u32, u32)]) -> Result<Self, GuardError> {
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

    /// `X 2` of `data` at image address `addr`: at most [`MERGE_FRAME_MAX`] (255) data bytes, the cap that keeps a
    /// stall-cut header from merging zeros (see [`MERGE_FRAME_MAX`]); more is [`GuardError::MergeTooLong`], with
    /// nothing sent.
    pub fn merge(&mut self, addr: u32, data: &[u8]) -> Result<(), GuardError> {
        self.merge_capped(addr, data, MERGE_FRAME_MAX)
    }

    /// Tests only: [`merge`](Self::merge) with the web app's cap of [`X_MERGE_MAX`] (1024) data bytes, to prove the
    /// firmware's length underflow.
    #[cfg(feature = "test-util")]
    pub fn merge_raw(&mut self, addr: u32, data: &[u8]) -> Result<(), GuardError> {
        self.merge_capped(addr, data, X_MERGE_MAX)
    }

    fn merge_capped(&mut self, addr: u32, data: &[u8], cap: usize) -> Result<(), GuardError> {
        self.expire();
        let sector = self.pending.ok_or(GuardError::NoPendingSector)?;
        let len = data.len();
        if len == 0 {
            return Err(GuardError::MergeEmpty { addr });
        }
        if len > cap {
            return Err(GuardError::MergeTooLong { addr, len, cap });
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

    /// `X 2` of one frame from [`cps::merge_frames`], with every check of [`merge`](Self::merge), and at most
    /// [`MERGE_FRAME_MAX`] (255) data bytes: the cap that keeps a stall-cut header from merging zeros (the same cap
    /// [`merge`](Self::merge) enforces).
    pub fn merge_frame(&mut self, frame: &[u8]) -> Result<(), GuardError> {
        let (phys, data) = cps::parse_merge(frame).ok_or(GuardError::NotAMergeFrame)?;
        let addr = phys
            .checked_sub(DM32_PHYS_BASE)
            .ok_or(GuardError::NotAMergeFrame)?;
        if data.len() > MERGE_FRAME_MAX {
            return Err(GuardError::FrameTooLong {
                addr,
                len: data.len(),
            });
        }
        self.merge(addr, data)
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
    /// With `clear` (every typed step), the input is drained after the gap and right before the write, as link.js
    /// clears it before every X: a late byte of the step before, even one that arrives during the gap, is never read
    /// as this step's reply. Bounded, so a line that never goes quiet cannot hold the write.
    fn send_frame(&mut self, bytes: &[u8], clear: bool) -> io::Result<()> {
        if let Some(t) = self.last_write_end {
            let left = MIN_WRITE_GAP.saturating_sub(t.elapsed());
            if !left.is_zero() {
                std::thread::sleep(left);
            }
        }
        if clear {
            drain_bounded(
                &mut self.inner,
                Duration::from_millis(20),
                Duration::from_millis(100),
            )?;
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
        self.send_frame(frame, true)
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
        self.send_frame(bytes, false)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}
