//! INFO_CHIP (debuglink.md 3.9): chip UID and family.

use crate::memory::ReadError;
use crate::session::DebugLink;
use crate::version::ParseError;

pub const CMD_INFO_CHIP: u8 = 0x0B;

const UID_OFFSET: usize = 6;
const MIN_LEN: usize = 18;
const FAMILY_OFFSET: usize = 28;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipFamily {
    Stm32F4,
    HrC7000,
    Other(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChipInfo {
    pub uid: [u32; 3],
    /// `None` when the reply is too short to carry the family byte (older firmware).
    pub family: Option<ChipFamily>,
}

/// Parse the INFO_CHIP reply after the status byte.
pub fn parse_info_chip(after_status: &[u8]) -> Result<ChipInfo, ParseError> {
    if after_status.len() < MIN_LEN {
        return Err(ParseError::Short);
    }
    let word = |i: usize| {
        let o = UID_OFFSET + 4 * i;
        u32::from_le_bytes(after_status[o..o + 4].try_into().expect("4 bytes"))
    };
    let family = after_status.get(FAMILY_OFFSET).map(|&b| match b {
        0 => ChipFamily::Stm32F4,
        1 => ChipFamily::HrC7000,
        n => ChipFamily::Other(n),
    });
    Ok(ChipInfo {
        uid: [word(0), word(1), word(2)],
        family,
    })
}

impl DebugLink<'_> {
    pub fn info_chip(&mut self) -> Result<ChipInfo, ReadError> {
        let r = self.request(CMD_INFO_CHIP, &[])?;
        Ok(parse_info_chip(&r)?)
    }
}
