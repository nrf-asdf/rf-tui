//! Debug link framing: `A5 5A cmd seq len_le16 payload crc_le16`.
//! The CRC covers `cmd` through the end of the payload (RadioFoundry debuglink.md section 2).

use crate::crc::crc16_ccitt_false;

pub const CMD_VERSION: u8 = 0x02;
pub const REPLY_BIT: u8 = 0x80;
pub const CMD_ERROR: u8 = 0xFF;

const SYNC: [u8; 2] = [0xA5, 0x5A];
const HEADER_LEN: usize = 6;
const MAX_REQUEST_PAYLOAD: usize = 64;
const MAX_REPLY_PAYLOAD: usize = 1024;
/// Without a sync pair, noise is kept (uncounted) up to this size, then discarded as junk.
const MAX_UNSYNCED: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error("payload too long")]
    TooLong,
    #[error("frame CRC mismatch")]
    BadCrc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub cmd: u8,
    pub seq: u8,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    UnknownCommand,
    BadArgument,
    Busy,
    Unavailable,
    BadCrc,
    TooLong,
    Refused,
    Other(u8),
}

impl Status {
    pub fn from_byte(b: u8) -> Self {
        match b {
            0 => Self::Ok,
            1 => Self::UnknownCommand,
            2 => Self::BadArgument,
            3 => Self::Busy,
            4 => Self::Unavailable,
            5 => Self::BadCrc,
            6 => Self::TooLong,
            7 => Self::Refused,
            n => Self::Other(n),
        }
    }
}

pub fn encode(cmd: u8, seq: u8, payload: &[u8]) -> Result<Vec<u8>, FrameError> {
    if payload.len() > MAX_REQUEST_PAYLOAD {
        return Err(FrameError::TooLong);
    }
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len() + 2);
    out.extend_from_slice(&SYNC);
    out.push(cmd);
    out.push(seq);
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.extend_from_slice(payload);
    let crc = crc16_ccitt_false(&out[2..]);
    out.extend_from_slice(&crc.to_le_bytes());
    Ok(out)
}

/// Incremental frame decoder for reply bytes.
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
    junk: usize,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Discard any buffered partial data (the junk count is kept).
    pub fn reset(&mut self) {
        self.buf.clear();
    }

    /// Bytes dropped so far because they preceded a sync pair.
    pub fn junk(&self) -> usize {
        self.junk
    }

    /// Next complete frame or framing error; `None` when more bytes are needed.
    pub fn next_frame(&mut self) -> Option<Result<Frame, FrameError>> {
        let Some(pos) = self.buf.windows(2).position(|w| w == SYNC) else {
            if self.buf.len() > MAX_UNSYNCED {
                let keep = usize::from(self.buf.last() == Some(&SYNC[0]));
                let drop = self.buf.len() - keep;
                self.buf.drain(..drop);
                self.junk += drop;
            }
            return None;
        };
        if pos > 0 {
            self.buf.drain(..pos);
            self.junk += pos;
        }
        if self.buf.len() < HEADER_LEN {
            return None;
        }
        let len = usize::from(u16::from_le_bytes([self.buf[4], self.buf[5]]));
        if len > MAX_REPLY_PAYLOAD {
            // Skip only the sync pair; the following bytes may hold a real frame.
            self.buf.drain(..2);
            return Some(Err(FrameError::TooLong));
        }
        let total = HEADER_LEN + len + 2;
        if self.buf.len() < total {
            return None;
        }
        let crc_got = u16::from_le_bytes([self.buf[total - 2], self.buf[total - 1]]);
        if crc16_ccitt_false(&self.buf[2..total - 2]) != crc_got {
            // The header may be corrupt: skip only the sync pair so a valid frame
            // inside the would-be span is still found.
            self.buf.drain(..2);
            return Some(Err(FrameError::BadCrc));
        }
        let frame_bytes: Vec<u8> = self.buf.drain(..total).collect();
        Some(Ok(Frame {
            cmd: frame_bytes[2],
            seq: frame_bytes[3],
            payload: frame_bytes[HEADER_LEN..total - 2].to_vec(),
        }))
    }
}
