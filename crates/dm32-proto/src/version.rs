//! Parser for the debug-link `VERSION` reply (`key=value` ASCII lines).

use std::collections::BTreeMap;

use crate::debuglink::{CMD_VERSION, Frame, REPLY_BIT};

/// Why an identification reply could not be parsed. Shared by the VERSION and
/// `R 9` parsers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("required key `{0}` is missing")]
    Missing(&'static str),
    #[error("radio refused the request")]
    Refused,
    #[error("unexpected reply command {0:#04x}")]
    WrongCommand(u8),
    #[error("reply status {0:#04x} is not OK")]
    Status(u8),
    #[error("reply is too short or malformed")]
    Short,
    #[error("reply carries more bytes than requested")]
    Long,
    #[error("reply flag byte is {0:#04x}, not 0 or 1")]
    BadFlag(u8),
    #[error("reply text is not ASCII")]
    NotAscii,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionInfo {
    pub proto: u32,
    pub git: String,
    pub git_time: Option<u64>,
    pub release: Option<String>,
    pub board: String,
    pub features: Vec<String>,
    pub codec: Option<String>,
    pub preset: Option<String>,
    pub programming_locked: bool,
    pub cps_read_pin: bool,
    /// Every key seen, including the ones lifted into fields above.
    pub raw: BTreeMap<String, String>,
}

/// Parse VERSION text. Unknown keys are kept in `raw` and otherwise ignored.
pub fn parse(text: &str) -> Result<VersionInfo, ParseError> {
    let mut raw = BTreeMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            raw.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let get = |k: &str| raw.get(k).cloned();
    let flag = |k: &str| raw.get(k).is_some_and(|v| v == "1");
    Ok(VersionInfo {
        proto: get("proto").and_then(|v| v.parse().ok()).unwrap_or(0),
        git: get("git").ok_or(ParseError::Missing("git"))?,
        git_time: get("git_time").and_then(|v| v.parse().ok()),
        release: get("release"),
        board: get("board").ok_or(ParseError::Missing("board"))?,
        features: get("features")
            .map(|v| {
                v.split(',')
                    .filter(|f| !f.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default(),
        codec: get("codec"),
        preset: get("preset"),
        programming_locked: flag("programming_locked"),
        cps_read_pin: flag("cps_read_pin"),
        raw,
    })
}

/// Parse a VERSION reply frame: cmd `0x82`, status byte 0, then ASCII text.
pub fn version_from_frame(f: &Frame) -> Result<VersionInfo, ParseError> {
    if f.cmd != CMD_VERSION | REPLY_BIT {
        return Err(ParseError::WrongCommand(f.cmd));
    }
    let (&status, text) = f.payload.split_first().ok_or(ParseError::Short)?;
    if status != 0 {
        return Err(ParseError::Status(status));
    }
    if !text.is_ascii() {
        return Err(ParseError::NotAscii);
    }
    parse(std::str::from_utf8(text).map_err(|_| ParseError::NotAscii)?)
}
