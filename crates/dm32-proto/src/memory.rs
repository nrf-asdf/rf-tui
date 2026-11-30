//! READ_MEM (debuglink.md 3.10), plus the error type shared by the debug-link reads.

use crate::session::{DebugLink, LinkError};
use crate::version::ParseError;

pub const CMD_READ_MEM: u8 = 0x0C;
pub const READ_MEM_MAX: u16 = 1000;

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    Link(#[from] LinkError),
    #[error("debug link reply: {0}")]
    Parse(#[from] ParseError),
    #[error("reply address {got:#010x} does not match request {want:#010x}")]
    Mismatch { want: u32, got: u32 },
}

pub(crate) fn request_payload(prefix: Option<u8>, addr: u32, len: u16) -> Vec<u8> {
    let mut p = Vec::with_capacity(7);
    p.extend(prefix);
    p.extend_from_slice(&addr.to_le_bytes());
    p.extend_from_slice(&len.to_le_bytes());
    p
}

/// Check the echoed address and the byte count of a READ_MEM-shaped reply.
pub(crate) fn split_reply(reply: Vec<u8>, addr: u32, len: u16) -> Result<Vec<u8>, ReadError> {
    if reply.len() < 4 {
        return Err(ParseError::Short.into());
    }
    let got = u32::from_le_bytes(reply[..4].try_into().expect("4 bytes"));
    if got != addr {
        return Err(ReadError::Mismatch { want: addr, got });
    }
    if reply.len() - 4 != usize::from(len) {
        return Err(ParseError::Short.into());
    }
    Ok(reply[4..].to_vec())
}

impl DebugLink<'_> {
    pub fn read_mem(&mut self, addr: u32, len: u16) -> Result<Vec<u8>, ReadError> {
        let r = self.request(CMD_READ_MEM, &request_payload(None, addr, len))?;
        split_reply(r, addr, len)
    }

    /// Reads `len` bytes in pieces of at most [`READ_MEM_MAX`].
    pub fn read_mem_range(&mut self, addr: u32, len: u32) -> Result<Vec<u8>, ReadError> {
        let mut out = Vec::with_capacity(len as usize);
        let mut done = 0u32;
        while done < len {
            let n = (len - done).min(u32::from(READ_MEM_MAX)) as u16;
            out.extend(self.read_mem(addr.wrapping_add(done), n)?);
            done += u32::from(n);
        }
        Ok(out)
    }
}
