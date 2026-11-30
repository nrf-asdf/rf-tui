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
                    tries: TRIES,
                });
            }
            out.extend_from_slice(&got);
            progress(out.len() as u32, len);
        }
        Ok(out)
    }
}
