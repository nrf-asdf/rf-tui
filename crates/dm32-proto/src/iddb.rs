//! IDDB (debuglink.md 3.23): the radio's DMR ID database as the radio reads it, and the text it shows for one ID.
//! Read only (debuglink_iddb.c `debuglink_cmd_iddb`).

use crate::cps::stream_hazard;
use crate::debuglink::encode;
use crate::memory::ReadError;
use crate::session::DebugLink;
use crate::version::ParseError;

/// `DL_CMD_IDDB` (debuglink_proto.h).
pub const CMD_IDDB: u8 = 0x1F;
/// The longest text the radio answers with (`DMR_IDDB_TEXT_MAX`).
pub const TEXT_MAX: usize = 48;
const FIXED: usize = 6;

/// One answer: the database's format letter (`N`, `n`, `C`; 0 for no database or one the build doesn't read), its
/// record count, and the ID's text when found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lookup {
    pub format: u8,
    pub records: u32,
    pub found: bool,
    pub text: String,
}

#[derive(Debug, thiserror::Error)]
pub enum LookupError {
    #[error(transparent)]
    Read(#[from] ReadError),
    /// The ID's own bytes hold a pair the CPS shim could read as a write or reboot (`58 01`, `43 06`, ...), so no
    /// frame asking for it is safe to send. Nothing was sent.
    #[error(
        "DMR ID {id} can't be asked over the link: byte {offset} of its frame would start {pattern}"
    )]
    StreamHazard {
        id: u32,
        offset: usize,
        pattern: &'static str,
    },
}

/// The reply after the status byte: format u8, records u32 LE, found u8 (0 or 1), then the text (none when not
/// found; at most [`TEXT_MAX`] ASCII characters, no terminator).
pub fn parse_lookup(b: &[u8]) -> Result<Lookup, ParseError> {
    if b.len() < FIXED {
        return Err(ParseError::Short);
    }
    let found = match b[5] {
        0 => false,
        1 => true,
        _ => return Err(ParseError::Short),
    };
    let text = &b[FIXED..];
    if text.len() > TEXT_MAX || (!found && !text.is_empty()) {
        return Err(ParseError::Long);
    }
    if !text.is_ascii() {
        return Err(ParseError::NotAscii);
    }
    Ok(Lookup {
        format: b[0],
        records: u32::from_le_bytes(b[1..5].try_into().expect("4 bytes")),
        found,
        text: String::from_utf8(text.to_vec()).expect("ASCII"),
    })
}

/// Ask the radio for `id` (0: the database only). The request goes out with the first seq, from the link's next one
/// on, whose frame holds no stream hazard (the guards' allowlist refuses any other); an ID whose own bytes hold one
/// is [`LookupError::StreamHazard`] with nothing sent.
pub fn iddb_lookup(link: &mut DebugLink<'_>, id: u32) -> Result<Lookup, LookupError> {
    let payload = id.to_le_bytes();
    let hint = link.next_seq();
    let mut first = None;
    let mut clean = None;
    for i in 0..=255u8 {
        let seq = hint.wrapping_add(i);
        let frame = encode(CMD_IDDB, seq, &payload).expect("a 4-byte payload encodes");
        match stream_hazard(&frame) {
            None => {
                clean = Some(seq);
                break;
            }
            Some(h) => {
                first.get_or_insert(h);
            }
        }
    }
    let Some(seq) = clean else {
        let (offset, pattern) = first.expect("256 seqs tried, each with a hazard");
        return Err(LookupError::StreamHazard {
            id,
            offset,
            pattern,
        });
    };
    link.set_next_seq(seq);
    let r = link.request(CMD_IDDB, &payload).map_err(ReadError::from)?;
    Ok(parse_lookup(&r).map_err(ReadError::from)?)
}
