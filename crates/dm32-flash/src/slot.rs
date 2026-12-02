//! The HR_C7000 codec slot at 0x030E8000: its header and checks. dm32-flash only keeps a slot (a write goes around
//! it), so only reading is here.
//!
//! The rules are the web flasher's `parseSlot` (`site/static/js/flasher/c7000.js:192-220`: `readSlot`'s magic,
//! version 2, parts inside the slot, at most 64 relocations, the chained CRC-32, the codec signature; then the board's
//! code and table windows), which `tools/hrc7000_codec.py` `parse_slot` matches bar the windows. On top, cheaply, the
//! radio's own boot check (`platform/hrc7000/codec_slot.h` `codec_slot_check`): entry points even and inside the
//! code, the code's word alignment kept by the move, and every relocation a code word (not a signature word) that
//! holds an address inside the stock code. A slot the radio would refuse at boot is no codec to keep.
//!
//! Header (`codec_slot_t`, 128 bytes, little endian words): magic, version, code_off, code_len, code_ram, tab_off,
//! tab_len, tab_ram, 7 entry points, stock_tag, crc, rel_off, rel_count, reserved.

use crate::map;
use sha2::{Digest, Sha256};

pub const SLOT_MAGIC: u32 = 0x4352_4444; // "DDRC"
pub const SLOT_VERSION: u32 = 2;
pub const HEADER_LEN: usize = 128;
pub const REL_MAX: u32 = 64;
/// The codec code's first two words.
pub const CODEC_SIG: [u32; 2] = [0x1525_14D8, 0x74C7_76CD];
pub const ENTRIES: usize = 7;

/// A slot that passed every check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    /// Bytes the slot uses: to the end of its tables or its relocation list, whichever is later.
    pub length: usize,
    pub version: u32,
    /// The code's stock run address (`code_ram`).
    pub run: u32,
    pub tables_ram: u32,
    /// Which stock build the codec came from (its version number: 49 for DM32.01.01.049).
    pub tag: u32,
    pub crc: u32,
    pub entries: [u32; ENTRIES],
    pub relocations: Vec<u32>,
    pub code_sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SlotError {
    #[error("codec slot: {0} bytes, shorter than its header")]
    Short(usize),
    #[error("codec slot: no slot here (magic 0x{0:08X})")]
    Magic(u32),
    #[error(
        "codec slot: version {0}, only version 2 is read (a version 1 slot is from before the codec moved)"
    )]
    Version(u32),
    #[error("codec slot: its code or tables lie outside the slot")]
    Parts,
    #[error("codec slot: its relocation list is damaged")]
    Relocations,
    #[error("codec slot: CRC-32 0x{got:08X}, the header says 0x{want:08X}")]
    Crc { got: u32, want: u32 },
    #[error("codec slot: the code does not start with the codec's signature")]
    Signature,
    #[error("codec slot: its code or tables do not fit the DM-32's codec windows")]
    Window,
    #[error("codec slot: an entry point is odd or outside the code")]
    Entry,
    #[error("codec slot: moving the code would change its word alignment")]
    Alignment,
    #[error("codec slot: relocation at code offset 0x{0:X} is not an address inside the code")]
    RelocationTarget(u32),
}

/// zlib's CRC-32 (reflected 0xEDB88320), continuing from `crc` as `zlib.crc32(data, crc)` does (0 to start).
pub fn crc32(data: &[u8], crc: u32) -> u32 {
    let mut c = !crc;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            };
        }
    }
    !c
}

fn word(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

/// Check a slot as read from the radio (or a backup): the bytes from 0x030E8000, any length up to the slot's 96 KB.
pub fn parse_slot(slot: &[u8]) -> Result<Slot, SlotError> {
    if slot.len() < HEADER_LEN {
        return Err(SlotError::Short(slot.len()));
    }
    let w = |i: usize| word(slot, 4 * i);
    let len = slot.len() as u64;
    if w(0) != SLOT_MAGIC {
        return Err(SlotError::Magic(w(0)));
    }
    if w(1) != SLOT_VERSION {
        return Err(SlotError::Version(w(1)));
    }
    let (code_off, code_len, run, tab_off, tab_len, tab_ram) = (w(2), w(3), w(4), w(5), w(6), w(7));
    if (code_off as usize) < HEADER_LEN
        || code_len == 0
        || code_off as u64 + code_len as u64 > len
        || tab_off as u64 + tab_len as u64 > len
    {
        return Err(SlotError::Parts);
    }
    let (rel_off, rel_count) = (w(17), w(18));
    if rel_count > REL_MAX || rel_off % 4 != 0 || rel_off as u64 + 4 * rel_count as u64 > len {
        return Err(SlotError::Relocations);
    }
    let code = &slot[code_off as usize..(code_off + code_len) as usize];
    let tables = &slot[tab_off as usize..(tab_off + tab_len) as usize];
    let rel_bytes = &slot[rel_off as usize..(rel_off + 4 * rel_count) as usize];
    let crc = crc32(rel_bytes, crc32(tables, crc32(code, 0)));
    if crc != w(16) {
        return Err(SlotError::Crc {
            got: crc,
            want: w(16),
        });
    }
    // codec_slot.h: code_len >= 8, the two signature words
    if code.len() < 8 || word(code, 0) != CODEC_SIG[0] || word(code, 4) != CODEC_SIG[1] {
        return Err(SlotError::Signature);
    }
    // c7000.js parseSlot: the board's windows
    let [run_lo, run_hi] = map::CODEC_RUN;
    let [tab_lo, tab_hi] = map::CODEC_TABLES;
    if code_len > run_hi - run_lo
        || tab_ram < tab_lo
        || tab_ram as u64 + tab_len as u64 > tab_hi as u64
    {
        return Err(SlotError::Window);
    }
    // codec_slot.h codec_slot_check: what the radio itself refuses at boot
    let entries: [u32; ENTRIES] = std::array::from_fn(|i| w(8 + i));
    if entries.iter().any(|&e| e >= code_len || e & 1 != 0) {
        return Err(SlotError::Entry);
    }
    if run_lo.wrapping_sub(run) & 3 != 0 {
        return Err(SlotError::Alignment);
    }
    let relocations: Vec<u32> = (0..rel_count as usize)
        .map(|i| word(rel_bytes, 4 * i))
        .collect();
    for &off in &relocations {
        if off & 3 != 0 || off < 8 || off > code_len - 4 {
            return Err(SlotError::RelocationTarget(off));
        }
        let v = word(code, off as usize);
        if v < run || v - run >= code_len {
            return Err(SlotError::RelocationTarget(off));
        }
    }
    Ok(Slot {
        length: std::cmp::max(
            tab_off as usize + tab_len as usize,
            rel_off as usize + 4 * rel_count as usize,
        ),
        version: w(1),
        run,
        tables_ram: tab_ram,
        tag: w(15),
        crc,
        entries,
        relocations,
        code_sha256: Sha256::digest(code).into(),
    })
}
