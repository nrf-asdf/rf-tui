//! Stock-firmware identification (`PSEARCH`).

pub const PSEARCH: &[u8; 7] = b"PSEARCH";

const MODEL: &[u8; 7] = b"DP570UV";

/// Stock firmware answers `06` followed by the model string. Anything else is
/// not a recognised stock DM-32UV.
pub fn parse_psearch(bytes: &[u8]) -> Option<String> {
    match bytes {
        [0x06, model @ ..] if model == MODEL => Some("DP570UV".to_string()),
        _ => None,
    }
}
