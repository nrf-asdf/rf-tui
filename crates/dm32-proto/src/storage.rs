//! STORAGE INFO / READ (debuglink.md 3.13). CLAIM is deliberately not implemented.

use crate::memory::{ReadError, check_len, request_payload, split_reply};
use crate::session::DebugLink;
use crate::version::ParseError;

pub const CMD_STORAGE: u8 = 0x0F;
const OP_INFO: u8 = 0;
const OP_READ: u8 = 1;
const INFO_LEN: usize = 26;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    None,
    Ours,
    Foreign,
    Other(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub addr: u32,
    pub size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageInfo {
    pub region: Region,
    pub claim_pending: bool,
    pub settings: Span,
    pub journal: Span,
    pub calibration: Span,
}

fn parse_info(b: &[u8]) -> Result<StorageInfo, ParseError> {
    if b.len() < INFO_LEN {
        return Err(ParseError::Short);
    }
    let u32at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"));
    let span = |o: usize| Span {
        addr: u32at(o),
        size: u32at(o + 4),
    };
    Ok(StorageInfo {
        region: match b[0] {
            0 => Region::None,
            1 => Region::Ours,
            2 => Region::Foreign,
            n => Region::Other(n),
        },
        claim_pending: b[1] != 0,
        settings: span(2),
        journal: span(10),
        calibration: span(18),
    })
}

impl DebugLink<'_> {
    pub fn storage_info(&mut self) -> Result<StorageInfo, ReadError> {
        let r = self.request(CMD_STORAGE, &[OP_INFO])?;
        Ok(parse_info(&r)?)
    }

    pub fn storage_read(&mut self, addr: u32, len: u16) -> Result<Vec<u8>, ReadError> {
        check_len(len)?;
        let r = self.request(CMD_STORAGE, &request_payload(Some(OP_READ), addr, len))?;
        split_reply(r, addr, len)
    }
}
