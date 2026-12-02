//! IDDB (debuglink.md 3.23): the radio's DMR ID database as the radio reads it, and the text it shows for one ID.
//! Read only (debuglink_iddb.c `debuglink_cmd_iddb`). And CODEPLUG op 0 INFO (debuglink.md 3.20, cps-fast.md 3.1):
//! where the radio's open-firmware flash ends (`openfw_end`), which bounds the database's area 2. Read only too
//! (cps_fast.c `op_info`); no other CODEPLUG operation is ever sent.

use crate::cps::{stream_hazard, stream_hazards};
use crate::debuglink::encode;
use crate::memory::ReadError;
use crate::session::DebugLink;
use crate::version::ParseError;

/// `DL_CMD_IDDB` (debuglink_proto.h).
pub const CMD_IDDB: u8 = 0x1F;
/// `DL_CMD_CODEPLUG` (debuglink_proto.h): the fast codeplug protocol. Only its op 0, INFO, is on the allowlist.
pub const CMD_CODEPLUG: u8 = 0x1C;
/// `openfw_flash - openfw_eeprom` on the DM-32 (board.c: 0x720000 - 0x700000), which the database areas assume.
pub const DM32_FLASH_OFFSET: u32 = 0x2_0000;
/// CODEPLUG INFO's reply after the status byte (cps-fast.md 3.1; cps_fast.c `op_info` returns 27 with the status).
const INFO_LEN: usize = 26;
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
        "DMR ID {id} can't be asked over the link: in its frame {}",
        describe_hazards(.hazards)
    )]
    StreamHazard {
        id: u32,
        /// Every distinct `(offset, what it would start)` the frames of all 256 seqs hold, in the order met.
        hazards: Vec<(usize, &'static str)>,
    },
}

/// "byte 4 would start X; byte 9 would start Y".
fn describe_hazards(hazards: &[(usize, &'static str)]) -> String {
    hazards
        .iter()
        .map(|(offset, what)| format!("byte {offset} would start {what}"))
        .collect::<Vec<_>>()
        .join("; ")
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
        other => return Err(ParseError::BadFlag(other)),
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

/// The first seq, from the link's next one on, whose frame for `cmd` + `payload` holds no stream hazard (the guards'
/// allowlist refuses any other); `Err` with every distinct hazard the 256 seqs hit when each has one (then the
/// payload's own bytes hold one). Sets the link to send with that seq.
fn clean_seq(
    link: &mut DebugLink<'_>,
    cmd: u8,
    payload: &[u8],
) -> Result<(), Vec<(usize, &'static str)>> {
    let hint = link.next_seq();
    let mut hazards = Vec::new();
    for i in 0..=255u8 {
        let seq = hint.wrapping_add(i);
        let frame = encode(cmd, seq, payload).expect("a short payload encodes");
        match stream_hazard(&frame) {
            None => {
                link.set_next_seq(seq);
                return Ok(());
            }
            Some(_) => {
                for h in stream_hazards(&frame) {
                    if !hazards.contains(&h) {
                        hazards.push(h);
                    }
                }
            }
        }
    }
    Err(hazards)
}

/// Ask the radio for `id` (0: the database only). The request goes out with the first seq, from the link's next one
/// on, whose frame holds no stream hazard (the guards' allowlist refuses any other); an ID whose own bytes hold one
/// is [`LookupError::StreamHazard`] with nothing sent.
pub fn iddb_lookup(link: &mut DebugLink<'_>, id: u32) -> Result<Lookup, LookupError> {
    let payload = id.to_le_bytes();
    if let Err(hazards) = clean_seq(link, CMD_IDDB, &payload) {
        return Err(LookupError::StreamHazard { id, hazards });
    }
    let r = link.request(CMD_IDDB, &payload).map_err(ReadError::from)?;
    Ok(parse_lookup(&r).map_err(ReadError::from)?)
}

/// CODEPLUG INFO, the fields a database write needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeplugInfo {
    /// Flags bit 1: the flash can be written (`storage_ready()`).
    pub flash_writable: bool,
    /// `openfw_flash - openfw_eeprom` (bytes 12..16): where the radio's open-firmware flash starts, as an offset from
    /// the EEPROM image. The database reader's areas are `flash_base() + 0x30000` and `+ 0xB8000` (dmr_iddb.c:23-24),
    /// so they are where the write guard puts them only when this is [`DM32_FLASH_OFFSET`].
    pub flash_offset: u32,
    /// `openfw_end - openfw_eeprom`: the image's end as an offset from the EEPROM image.
    pub end_offset: u32,
    /// `openfw_eeprom` (physical).
    pub openfw_eeprom: u32,
}

impl CodeplugInfo {
    /// `openfw_end`, physical (the parse has checked the sum fits in 32 bits).
    pub fn openfw_end_phys(&self) -> u32 {
        self.openfw_eeprom + self.end_offset
    }
}

#[derive(Debug, thiserror::Error)]
pub enum InfoError {
    /// No answer, a status other than OK (4: built without the fast protocol; 7: programming locked), I/O.
    #[error("CODEPLUG INFO: {0}")]
    Read(#[from] ReadError),
    /// An answer this build does not know how to read.
    #[error("CODEPLUG INFO: {0}")]
    Malformed(&'static str),
}

/// The INFO reply after the status byte (cps-fast.md 3.1): version 1, flags, block 4096, ..., `openfw_flash`'s offset
/// at 12, the image's end at 16 and `openfw_eeprom` at 20 (LE). Anything else is [`InfoError::Malformed`]: a layout
/// this build does not know is never guessed at.
pub fn parse_info(b: &[u8]) -> Result<CodeplugInfo, InfoError> {
    let le32 = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().expect("4 bytes"));
    if b.len() != INFO_LEN {
        return Err(InfoError::Malformed("not 26 bytes after the status"));
    }
    if b[0] != 1 {
        return Err(InfoError::Malformed("a protocol version other than 1"));
    }
    if u16::from_le_bytes([b[2], b[3]]) != 4096 {
        return Err(InfoError::Malformed("a block size other than 4096"));
    }
    let (end_offset, openfw_eeprom) = (le32(16), le32(20));
    if openfw_eeprom.checked_add(end_offset).is_none() {
        return Err(InfoError::Malformed("an end past the 32-bit address space"));
    }
    Ok(CodeplugInfo {
        flash_writable: b[1] & 2 != 0,
        flash_offset: le32(12),
        end_offset,
        openfw_eeprom,
    })
}

/// CODEPLUG op 0 (INFO): payload `[0]`, sent with a hazard-free seq as [`iddb_lookup`] does (the payload itself never
/// holds one, so some seq is always clean).
pub fn codeplug_info(link: &mut DebugLink<'_>) -> Result<CodeplugInfo, InfoError> {
    clean_seq(link, CMD_CODEPLUG, &[0]).expect("some seq frames [0] cleanly");
    let r = link.request(CMD_CODEPLUG, &[0]).map_err(ReadError::from)?;
    parse_info(&r)
}
