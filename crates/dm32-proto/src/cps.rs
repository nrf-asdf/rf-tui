//! Parser for the stock CPS `R 9` radio-info reply.

use crate::transport::{Transport, drain_bounded};
use crate::version::ParseError;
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
            progress(out.len() as u32, len);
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

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProtoError {
    #[error("X 2 would carry {len} bytes; at most {X_MERGE_MAX}")]
    MergeTooLong { len: usize },
    #[error("{request:02X?} is not a request with an echo reply (X 1, X 2, X 3 or C 5)")]
    NotEchoed { request: Vec<u8> },
    #[error("the radio refused {request:02X?}")]
    Refused { request: Vec<u8> },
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
            request: request.to_vec(),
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
            request: request.to_vec(),
        })
    } else {
        Err(ProtoError::EchoMismatch {
            expected: expected.to_vec(),
            got: reply.to_vec(),
        })
    }
}
