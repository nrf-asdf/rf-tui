//! Parser for the stock CPS `R 9` radio-info reply.

use crate::version::ParseError;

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
