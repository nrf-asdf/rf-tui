//! Parser for the stock CPS `R 9` radio-info reply.

use crate::transport::{Transport, drain_bounded};
use crate::version::ParseError;
use dm32_codeplug::image::Image;
use dm32_codeplug::plan::{Run, SECTOR, write_ranges};
use std::time::{Duration, Instant};

pub const R9_REQUEST: [u8; 8] = [0x52, 0x09, 0, 0, 0, 0, 0, 0x20];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioInfo {
    pub struct_version: u32,
    pub radio_type: u32,
    pub git: String,
    pub build: String,
    pub flash_id: u32,
    pub features: Option<u16>,
}

fn u32_le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn cstr(b: &[u8]) -> Result<String, ParseError> {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    let s = &b[..end];
    if !s.is_ascii() {
        return Err(ParseError::NotAscii);
    }
    Ok(String::from_utf8_lossy(s).into_owned())
}

/// Parse `'R'`, big-endian u16 length, then the little-endian info structure.
pub fn parse_r9_reply(bytes: &[u8]) -> Result<RadioInfo, ParseError> {
    match bytes.first() {
        Some(b'-') => return Err(ParseError::Refused),
        Some(b'R') => {}
        _ => return Err(ParseError::Short),
    }
    if bytes.len() < 3 {
        return Err(ParseError::Short);
    }
    let len = usize::from(u16::from_be_bytes([bytes[1], bytes[2]]));
    let body = bytes.get(3..3 + len).ok_or(ParseError::Short)?;
    if body.len() < 44 {
        return Err(ParseError::Short);
    }
    Ok(RadioInfo {
        struct_version: u32_le(body, 0),
        radio_type: u32_le(body, 4),
        git: cstr(&body[8..24])?,
        build: cstr(&body[24..40])?,
        flash_id: u32_le(body, 40),
        features: (body.len() >= 46).then(|| u16::from_le_bytes([body[44], body[45]])),
    })
}

pub const DM32_FLASH_BASE: u32 = 0x700000;
pub const CPS_REPLY_MAX: u16 = 32768;

/// `R`, area, address (BE32), length (BE16).
pub fn read_request(area: u8, addr: u32, len: u16) -> [u8; 8] {
    let a = addr.to_be_bytes();
    let l = len.to_be_bytes();
    [0x52, area, a[0], a[1], a[2], a[3], l[0], l[1]]
}

#[derive(Debug, Clone, Copy)]
pub struct CpsTiming {
    /// One deadline for the whole wait of each try.
    pub reply: Duration,
    pub retry_waits: [Duration; 4],
}

impl Default for CpsTiming {
    fn default() -> Self {
        Self {
            reply: Duration::from_millis(8000),
            retry_waits: [300, 1000, 2000, 3000].map(Duration::from_millis),
        }
    }
}

impl CpsTiming {
    pub fn fast() -> Self {
        Self {
            reply: Duration::from_millis(50),
            retry_waits: [Duration::from_millis(5); 4],
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CpsError {
    #[error("radio refused R {area} 0x{addr:06X} (len {len})")]
    Refused { area: u8, addr: u32, len: u16 },
    #[error("no reply to R {area} 0x{addr:06X} after {tries} tries")]
    NoReply { area: u8, addr: u32, tries: u8 },
    #[error("range R {area} 0x{addr:06X}+0x{len:X} runs past the 32-bit address space")]
    OutOfRange { area: u8, addr: u32, len: u32 },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

const TRIES: u8 = 5;

enum Attempt {
    Data(Vec<u8>),
    Refused,
    Retry,
}

pub struct CpsReader<'t> {
    t: &'t mut dyn Transport,
    timing: CpsTiming,
}

impl<'t> CpsReader<'t> {
    pub fn new(t: &'t mut dyn Transport, timing: CpsTiming) -> Self {
        Self { t, timing }
    }

    /// Reads exactly `out.len()` bytes before `deadline`; false on timeout.
    fn fill(&mut self, out: &mut [u8], deadline: Instant) -> Result<bool, CpsError> {
        let mut got = 0;
        while got < out.len() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            let n = self.t.read(&mut out[got..], left)?;
            got += n;
        }
        Ok(true)
    }

    fn attempt(&mut self, req: &[u8; 8], max: u16) -> Result<Attempt, CpsError> {
        drain_bounded(
            self.t,
            Duration::from_millis(20),
            Duration::from_millis(100),
        )?;
        self.t.write_all(req)?;
        let deadline = Instant::now() + self.timing.reply;
        let mut b = [0u8; 1];
        loop {
            if !self.fill(&mut b, deadline)? {
                return Ok(Attempt::Retry);
            }
            match b[0] {
                0xFC | 0xFE => continue,
                b'-' => return Ok(Attempt::Refused),
                b'R' => break,
                _ => return Ok(Attempt::Retry),
            }
        }
        let mut lb = [0u8; 2];
        if !self.fill(&mut lb, deadline)? {
            return Ok(Attempt::Retry);
        }
        let len = u16::from_be_bytes(lb);
        if len > max {
            return Ok(Attempt::Retry);
        }
        let mut data = vec![0u8; usize::from(len)];
        if !self.fill(&mut data, deadline)? {
            return Ok(Attempt::Retry);
        }
        Ok(Attempt::Data(data))
    }

    /// One request, up to 5 tries. The reply may be shorter than asked.
    pub fn read(&mut self, area: u8, addr: u32, len: u16) -> Result<Vec<u8>, CpsError> {
        let req = read_request(area, addr, len);
        for i in 0..TRIES {
            match self.attempt(&req, len)? {
                Attempt::Data(d) => return Ok(d),
                Attempt::Refused => return Err(CpsError::Refused { area, addr, len }),
                Attempt::Retry => {
                    if let Some(w) = self.timing.retry_waits.get(usize::from(i)) {
                        std::thread::sleep(*w);
                    }
                }
            }
        }
        Err(CpsError::NoReply {
            area,
            addr,
            tries: TRIES,
        })
    }

    /// Reads `len` bytes from `addr` in requests of at most `chunk`, advancing
    /// by the length the radio actually returned.
    pub fn read_range(
        &mut self,
        area: u8,
        addr: u32,
        len: u32,
        chunk: u16,
        progress: &mut dyn FnMut(u32, u32),
    ) -> Result<Vec<u8>, CpsError> {
        self.read_range_until(area, addr, len, chunk, &mut |got, len| {
            progress(got, len);
            false
        })
    }

    /// [`read_range`](Self::read_range), with `progress` answering after each
    /// request whether to stop there: a stopped read returns what it has
    /// (shorter than `len`), the same requests sent up to that point.
    pub fn read_range_until(
        &mut self,
        area: u8,
        addr: u32,
        len: u32,
        chunk: u16,
        progress: &mut dyn FnMut(u32, u32) -> bool,
    ) -> Result<Vec<u8>, CpsError> {
        let chunk = u32::from(chunk.clamp(1, CPS_REPLY_MAX));
        if u64::from(addr) + u64::from(len) > 1 << 32 {
            return Err(CpsError::OutOfRange { area, addr, len });
        }
        let mut out = Vec::with_capacity(len.min(1 << 20) as usize);
        while (out.len() as u32) < len {
            let done = out.len() as u32;
            let at = addr + done;
            let ask = (len - done).min(chunk) as u16;
            let got = self.read(area, at, ask)?;
            if got.is_empty() {
                return Err(CpsError::NoReply {
                    area,
                    addr: at,
                    tries: 1,
                });
            }
            out.extend_from_slice(&got);
            if progress(out.len() as u32, len) {
                break;
            }
        }
        Ok(out)
    }
}

// --- Write commands (X 1/2/3) and close (C 5) ---
//
// Bytes as the web app sends them (link.js `cpsWriteParts`, `cpsClose`); behaviour as the firmware's shim has it
// (cps_openfw.c `cmd_write`, `cmd_control`). These only encode and check: sending is `guard::WriteGuard`'s, and only
// inside an approved plan.

/// The refusal byte, `-`. Also the normal reply to every `C` command.
pub const NAK: u8 = 0x2D;
/// The most data one `X 2` carries (link.js chunks at 1024; the shim's request buffer is 2048 with the header).
pub const X_MERGE_MAX: usize = 1024;
/// The most data one `X 2` frame from [`merge_frames`] carries (the controller's stage 4 ruling; the web app sends up
/// to 1024). At most 255 the length's high byte is always `00`, so an `X 2` a stall cuts to 7 bytes or fewer merges
/// nothing: the firmware's underflow (cps_openfw.c :437, `len > req_len - 8u` with `req_len < 8`) takes the length
/// from `req[6]` and the cleared `req[7]`, and that is `00 00`. Above 255 the same cut merges up to `req[6] << 8`
/// cleared zeros over our range and acknowledges. Cuts at 8 bytes or more are clipped to what came, as before; verify
/// catches every short merge.
pub const MERGE_FRAME_MAX: usize = 255;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProtoError {
    #[error("X 2 would carry {len} bytes; at most {X_MERGE_MAX}")]
    MergeTooLong { len: usize },
    /// `head` is the request's first (at most) two bytes and `len` its whole length: never its data, which an `X 2`
    /// fills with traffic keys when it writes the settings area, and which an error message must not print.
    #[error("{head:02X?} ({len} bytes) is not a request with an echo reply (X 1, X 2, X 3 or C 5)")]
    NotEchoed { head: Vec<u8>, len: usize },
    /// `head` and `len` as for [`ProtoError::NotEchoed`]: the command, never the data.
    #[error("the radio refused the {len}-byte request {head:02X?}")]
    Refused { head: Vec<u8>, len: usize },
    #[error("the reply {got:02X?} is not the exact echo {expected:02X?}")]
    EchoMismatch { expected: Vec<u8>, got: Vec<u8> },
}

/// `X 1`: prepare the sector `sector` (a physical address >> 12, 24 bits big-endian). The radio reads the sector
/// into its buffer; nothing is written until `X 3`.
///
/// # Panics
/// On a sector number wider than 24 bits (a caller bug: the wire cannot say it, and truncating would name a
/// different sector).
pub fn x_prepare(sector: u32) -> [u8; 5] {
    assert!(
        sector <= 0x00FF_FFFF,
        "X 1 sector {sector:#X} is wider than 24-bit"
    );
    let s = sector.to_be_bytes();
    [0x58, 0x01, s[1], s[2], s[3]]
}

/// `X 2`: merge `data` into the pending sector at the physical address `phys_addr` (`58 02 addr_be32 len_be16 data`).
pub fn x_merge(phys_addr: u32, data: &[u8]) -> Result<Vec<u8>, ProtoError> {
    if data.len() > X_MERGE_MAX {
        return Err(ProtoError::MergeTooLong { len: data.len() });
    }
    let mut f = Vec::with_capacity(8 + data.len());
    f.extend_from_slice(&[0x58, 0x02]);
    f.extend_from_slice(&phys_addr.to_be_bytes());
    f.extend_from_slice(&(data.len() as u16).to_be_bytes());
    f.extend_from_slice(data);
    Ok(f)
}

/// `X 3`: commit the pending sector (through the radio's sector journal).
pub fn x_commit() -> [u8; 2] {
    [0x58, 0x03]
}

/// `C 5`: close the session; the radio re-reads its codeplug if a sector was committed.
pub fn close_c5() -> [u8; 2] {
    [0x43, 0x05]
}

/// The exact reply `request` succeeds with: `58 0n` for `X n` (n = 1, 2, 3; the shim's `ack()`), `2D` for `C 5`.
pub fn expected_echo(request: &[u8]) -> Result<&'static [u8], ProtoError> {
    match request {
        [0x58, 0x01, ..] => Ok(&[0x58, 0x01]),
        [0x58, 0x02, ..] => Ok(&[0x58, 0x02]),
        [0x58, 0x03] => Ok(&[0x58, 0x03]),
        [0x43, 0x05] => Ok(&[NAK]),
        _ => Err(ProtoError::NotEchoed {
            head: request.iter().take(2).copied().collect(),
            len: request.len(),
        }),
    }
}

/// Whether `reply` is exactly the echo `request` succeeds with. Stricter than the web app (which takes any two
/// bytes that do not start with `2D`): a stray or late byte, a short reply or a long one is a failure, never a guess.
pub fn expect_echo(request: &[u8], reply: &[u8]) -> Result<(), ProtoError> {
    let expected = expected_echo(request)?;
    if reply == expected {
        Ok(())
    } else if reply == [NAK] {
        Err(ProtoError::Refused {
            head: request.iter().take(2).copied().collect(),
            len: request.len(),
        })
    } else {
        Err(ProtoError::EchoMismatch {
            expected: expected.to_vec(),
            got: reply.to_vec(),
        })
    }
}

// --- The byte-stream hazard, and X 2 framing that avoids it ---

/// Byte pairs that, read by the shim as the start of a request, could write or reboot (see `guard`'s module docs).
const HAZARDS: [([u8; 2], &str); 4] = [
    ([0x58, 0x01], "X 1 (prepare a sector)"),
    ([0x58, 0x02], "X 2 (merge into the pending sector)"),
    ([0x58, 0x03], "X 3 (commit the pending sector)"),
    ([0x43, 0x06], "C 6 (save and reboot)"),
];

pub(crate) fn is_hazard(a: u8, b: u8) -> bool {
    HAZARDS.iter().any(|(p, _)| p == &[a, b])
}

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

/// Every such place in `frame`, in order (a frame can hold several; [`stream_hazard`] is the first).
pub fn stream_hazards(frame: &[u8]) -> Vec<(usize, &'static str)> {
    frame
        .windows(2)
        .enumerate()
        .skip(1)
        .filter_map(|(i, w)| {
            HAZARDS
                .iter()
                .find(|(p, _)| w == p)
                .map(|&(_, what)| (i, what))
        })
        .collect()
}

/// No `X 2` framing of the run at image address `run` keeps every frame clear of a hazard: a frame has to start at
/// image address `addr` (the run starts there, or a hazard pair in the data forces a split there), and that address's
/// own bytes form one ([`frame_start_ok`] is false).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "this edit can't be sent safely over the CPS shim at 0x{addr:05X} (in the run at 0x{run:05X}): a write frame would \
     have to start at that address, and its address bytes could be read by the radio as a write or reboot command. \
     Change the value, or report it"
)]
pub struct HazardError {
    pub run: u32,
    pub addr: u32,
}

/// Whether an `X 2` frame may start at image address `image_addr`: its address bytes (`02 a3 a2 a1 a0` in the
/// header) hold no hazard pair. Every other header pair can be avoided by the choice of length, so this is exactly
/// the set of addresses a frame can start at: false for low 16 bits `5801`, `5802`, `5803` and `4306`. For the
/// planner, which can extend a run that would start at such an address back over unchanged bytes.
pub fn frame_start_ok(image_addr: u32) -> bool {
    u32::try_from(u64::from(image_addr) + u64::from(DM32_FLASH_BASE)).is_ok_and(|p| {
        let a = p.to_be_bytes();
        !is_hazard(0x02, a[0]) && (0..3).all(|k| !is_hazard(a[k], a[k + 1]))
    })
}

/// The `X 2` frames that write `data` at image address `image_addr`: at most [`MERGE_FRAME_MAX`] (255) bytes each,
/// together carrying `data` exactly once and in order, and none of them ([`stream_hazard`]) holding a hazard past its
/// first byte, header included.
///
/// When 255-byte chunks from the run's start are already clean, they are returned unchanged. For a run of at most
/// 255 bytes that is one frame, byte for byte the web app's (link.js `cpsWriteParts` chunks at 1024 from the run's
/// start). A longer run departs from the web app on the wire only (the controller's ruling for stage 4: the bytes
/// reaching flash are the same): the 255-byte cap keeps every length's high byte `00`, which closes the firmware's
/// `X 2` underflow-zeros path ([`MERGE_FRAME_MAX`]). Where a chunk is not clean, a hazard pair inside the data is
/// split between its two bytes, and boundaries are chosen so that no header (address, length, and the junction with
/// the first data byte) forms one either. Among framings with the fewest frames, one whose frames do not end on a
/// lone `58` or `43` is preferred: such a byte, held after a cut, is handled as `X 0` (drops the pending sector, fails
/// safe) or `C 0` (arms nothing we send, as no frame holds `43 06`).
///
/// The run must lie in one 4 KB sector (the planner's contract, which [`preflight`] checks): every frame goes into
/// the one pending sector.
///
/// The only failure is a frame that must start at an address whose low 16 bits are `5801`, `5802`, `5803` or
/// `4306` (the run starts there, or a hazard pair in the data forces a split there). Stage 4 refuses such a plan at
/// [`preflight`], before anything is sent.
pub fn merge_frames(image_addr: u32, data: &[u8]) -> Result<Vec<Vec<u8>>, HazardError> {
    let n = data.len();
    let phys = |i: usize| -> Option<u32> {
        u32::try_from(u64::from(image_addr) + u64::from(DM32_FLASH_BASE) + i as u64).ok()
    };
    let frame = |i: usize, len: usize| -> Vec<u8> {
        x_merge(phys(i).expect("checked"), &data[i..i + len])
            .expect("len <= MERGE_FRAME_MAX < X_MERGE_MAX")
    };
    let plain: Option<Vec<Vec<u8>>> = (0..n)
        .step_by(MERGE_FRAME_MAX)
        .map(|i| {
            phys(i + MERGE_FRAME_MAX.min(n - i))?;
            let f = frame(i, MERGE_FRAME_MAX.min(n - i));
            stream_hazard(&f).is_none().then_some(f)
        })
        .collect();
    if let Some(frames) = plain {
        return Ok(frames);
    }

    // first hazard pair (data[j], data[j + 1]) at or after i, else n
    let mut next_bad = vec![n; n + 1];
    for j in (0..n.saturating_sub(1)).rev() {
        next_bad[j] = if is_hazard(data[j], data[j + 1]) {
            j
        } else {
            next_bad[j + 1]
        };
    }
    let max_len = |i: usize| MERGE_FRAME_MAX.min(n - i).min(next_bad[i] - i + 1);
    // the header and its junction with the first data byte: `58 02 a3 a2 a1 a0 l1 l0 d0`. The address pairs depend
    // on the start only; the rest on the length too.
    let addr_ok = |i: usize| -> Option<[u8; 4]> {
        let a = phys(i)?;
        frame_start_ok(image_addr + i as u32).then(|| a.to_be_bytes())
    };
    let len_ok = |a: [u8; 4], i: usize, len: usize| -> bool {
        let l = (len as u16).to_be_bytes();
        phys(i + len).is_some()
            && !is_hazard(a[3], l[0])
            && !is_hazard(l[0], l[1])
            && !is_hazard(l[1], data[i])
    };
    const FRAME: u32 = 1 << 8;
    let lone = |b: u8| u32::from(b == 0x58 || b == 0x43);
    // cost[i]: frames * FRAME + lone-ending frames, for data[i..]; choice[i]: the first frame's length
    let mut cost = vec![u32::MAX; n + 1];
    let mut choice = vec![0usize; n + 1];
    cost[n] = 0;
    for i in (0..n).rev() {
        let Some(a) = addr_ok(i) else {
            continue;
        };
        for len in (1..=max_len(i)).rev() {
            if cost[i + len] == u32::MAX || !len_ok(a, i, len) {
                continue;
            }
            let c = cost[i + len] + FRAME + lone(data[i + len - 1]);
            if c < cost[i] {
                cost[i] = c;
                choice[i] = len;
            }
        }
    }
    if cost[0] == u32::MAX {
        // name the farthest start a clean framing reaches
        let mut reach = vec![false; n + 1];
        reach[0] = true;
        let mut far = 0;
        for i in 0..n {
            if !reach[i] {
                continue;
            }
            far = i;
            let Some(a) = addr_ok(i) else {
                continue;
            };
            for len in 1..=max_len(i) {
                if len_ok(a, i, len) {
                    reach[i + len] = true;
                }
            }
        }
        return Err(HazardError {
            run: image_addr,
            addr: image_addr.wrapping_add(far as u32),
        });
    }
    let mut frames = Vec::new();
    let mut i = 0;
    while i < n {
        frames.push(frame(i, choice[i]));
        i += choice[i];
    }
    Ok(frames)
}

/// Why [`preflight`] refused a plan.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PreflightError {
    #[error(
        "the run at 0x{addr:05X} ({len} bytes) crosses a 4 KB sector; a planner bug, nothing was sent"
    )]
    CrossesSector { addr: u32, len: usize },
    #[error(transparent)]
    Hazard(#[from] HazardError),
}

/// Every run of a plan lies in one 4 KB sector and can be framed ([`merge_frames`]): checked before the backup and
/// the confirmation, so a plan the writer could not send whole is refused with nothing sent. `runs` are
/// `(image address, bytes)`.
pub fn preflight(runs: &[(u32, &[u8])]) -> Result<(), PreflightError> {
    for &(addr, d) in runs {
        let last = u64::from(addr) + (d.len() as u64).max(1) - 1;
        if u64::from(addr) / 4096 != last / 4096 {
            return Err(PreflightError::CrossesSector { addr, len: d.len() });
        }
        merge_frames(addr, d)?;
    }
    Ok(())
}

/// The Rust-only post-pass over the web-app-equal plan (`dm32_codeplug::plan::plan`): every run whose start address
/// cannot start an `X 2` frame ([`frame_start_ok`]) is extended backward, one byte at a time, with the bytes of `have`
/// in front of it until its start can. Those bytes are unchanged by construction (the plan stopped at the first
/// changed byte, and `keep_identity` bytes are `have`'s), so they are exactly what the radio holds and the flash
/// result is identical; only the wire differs from the web app's. Taking them from `have` is correct whatever
/// `want` or `keep_identity` was.
///
/// A run never grows into another sector, past the edge of its region, into KEEP_OUT, or into the run before it. When
/// extending is blocked the run is returned as it is and [`preflight`] refuses it: the pass never guesses. A start
/// outside every write range is left alone too. The order, the count and every other run are unchanged.
pub fn make_framable(runs: &[Run], have: &Image) -> Vec<Run> {
    make_framable_with(runs, have, frame_start_ok)
}

/// [`make_framable`] with the start test given: the seam the tests use to reach the sector, region and KEEP_OUT stops,
/// which no real hazard address meets.
pub fn make_framable_with(runs: &[Run], have: &Image, start_ok: impl Fn(u32) -> bool) -> Vec<Run> {
    let ranges = write_ranges();
    let mut out: Vec<Run> = Vec::with_capacity(runs.len());
    for run in runs {
        let mut r = run.clone();
        // the run's own region: it cannot grow below its start
        let floor = ranges
            .iter()
            .find(|&&(s, e)| r.addr as usize >= s && (r.addr as usize) < e)
            .map(|&(s, _)| s as u32);
        let sector = r.addr / SECTOR * SECTOR;
        let last_end = out.last().map_or(0, Run::end);
        if let Some(floor) = floor {
            let floor = floor.max(sector).max(last_end);
            while !start_ok(r.addr) && r.addr > floor {
                r.addr -= 1;
                r.bytes.insert(0, have.bytes()[r.addr as usize]);
            }
        }
        out.push(r);
    }
    out
}

/// An `X 2` frame's physical address and data, if `frame` is exactly one well-formed `X 2`.
pub fn parse_merge(frame: &[u8]) -> Option<(u32, &[u8])> {
    if frame.len() < 8 || frame[..2] != [0x58, 0x02] {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([frame[6], frame[7]]));
    (frame.len() == 8 + len).then(|| {
        (
            u32::from_be_bytes([frame[2], frame[3], frame[4], frame[5]]),
            &frame[8..],
        )
    })
}
