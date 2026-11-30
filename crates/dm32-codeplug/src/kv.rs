//! The RFKV settings area (RadioFoundry docs/spec/codeplug-settings.md, kv.js): keyed values in one
//! 4 KB sector of the EEPROM image. Unknown keys and duplicates are kept in order on parse.

use serde::Serialize;

pub const KV_SIZE: usize = 0x1000;
pub const KV_VERSION: u8 = 1;
/// The header length this version writes.
pub const KV_HDR: usize = 16;
const MAGIC: [u8; 4] = *b"RFKV";

/// Where the area lives in the image: EEPROM base 0 + 0xE000.
pub const KV_ADDR: usize = 0xE000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AreaState {
    Valid,
    /// An erased sector.
    Empty,
    /// Anything else that is not a valid area, version 0 included.
    Bad,
    /// Our magic with a later version; never rewritten.
    Newer,
}

/// `Debug` is a summary (state, header length, entry count): the entries hold the radio's secrets (system
/// secrets, traffic keys) as stored, and a derived `Debug` would print every byte of them.
#[derive(Clone, PartialEq, Eq)]
pub struct KvArea {
    pub state: AreaState,
    /// The header bytes as found (`hdr` of them); empty unless the area is `Valid`.
    pub header: Vec<u8>,
    /// Entries in stored order, duplicates kept; only a `Valid` area has any.
    pub entries: Vec<(u16, Vec<u8>)>,
}

impl std::fmt::Debug for KvArea {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "KvArea {{ state: {:?}, header: {} bytes, entries: {} }}",
            self.state,
            self.header.len(),
            self.entries.len()
        )
    }
}

/// The sector is full: the entries do not fit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AreaFull;

impl std::fmt::Display for AreaFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("codeplug settings area full")
    }
}
impl std::error::Error for AreaFull {}

/// Standard zlib/IEEE CRC-32 (flasher/bytes.js `crc32`).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn none(state: AreaState) -> KvArea {
    KvArea {
        state,
        header: Vec::new(),
        entries: Vec::new(),
    }
}

/// kv.js `decodeArea`.
pub fn parse_area(s: &[u8; KV_SIZE]) -> KvArea {
    if s[..4] != MAGIC {
        return none(if s.iter().all(|&x| x == 0xFF) {
            AreaState::Empty
        } else {
            AreaState::Bad
        });
    }
    if s[4] != KV_VERSION {
        return none(if s[4] > KV_VERSION {
            AreaState::Newer
        } else {
            AreaState::Bad
        });
    }
    let hdr = s[5] as usize;
    let len = u16le(s, 6) as usize;
    if hdr < KV_HDR || hdr + len > KV_SIZE {
        return none(AreaState::Bad);
    }
    let data = &s[hdr..hdr + len];
    let crc = u32::from_le_bytes([s[8], s[9], s[10], s[11]]);
    if crc32(data) != crc {
        return none(AreaState::Bad);
    }
    let mut entries = Vec::new();
    let mut o = 0;
    while o < len {
        if o + 4 > len {
            return none(AreaState::Bad);
        }
        let key = u16le(data, o);
        let n = u16le(data, o + 2) as usize;
        if o + 4 + n > len {
            return none(AreaState::Bad);
        }
        entries.push((key, data[o + 4..o + 4 + n].to_vec()));
        o += 4 + n;
    }
    KvArea {
        state: AreaState::Valid,
        header: s[..hdr].to_vec(),
        entries,
    }
}

/// The value of the first entry of `key`.
pub fn get_value(entries: &[(u16, Vec<u8>)], key: u16) -> Option<&[u8]> {
    entries
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.as_slice())
}

/// The first of each key, in order (kv.js `dedupe`).
pub fn dedupe(entries: &[(u16, Vec<u8>)]) -> Vec<(u16, Vec<u8>)> {
    let mut seen = std::collections::HashSet::new();
    entries
        .iter()
        .filter(|(k, _)| seen.insert(*k))
        .cloned()
        .collect()
}

/// kv.js `encodeArea`: header, deduped entries, 0xFF to the end. `stored` is the sector now in the
/// image: when it holds a valid area its header length and header bytes 12.. are kept as found,
/// otherwise a new header (reserved bytes 0) is written. A `Newer` area is never re-encoded: `stored`
/// is returned as it is. Errors when the entries do not fit (JS throws RangeError).
pub fn encode_area(a: &KvArea, stored: &[u8; KV_SIZE]) -> Result<[u8; KV_SIZE], AreaFull> {
    if a.state == AreaState::Newer {
        return Ok(*stored);
    }
    let prev = parse_area(stored);
    let prev_valid = prev.state == AreaState::Valid;
    if prev.state == AreaState::Newer {
        return Ok(*stored);
    }
    let entries = dedupe(&a.entries);
    let hdr = if prev_valid {
        stored[5] as usize
    } else {
        KV_HDR
    };
    let len: usize = entries.iter().map(|(_, v)| 4 + v.len()).sum();
    if hdr + len > KV_SIZE {
        return Err(AreaFull);
    }
    let mut s = [0xFFu8; KV_SIZE];
    let mut o = hdr;
    for (k, v) in &entries {
        s[o..o + 2].copy_from_slice(&k.to_le_bytes());
        s[o + 2..o + 4].copy_from_slice(&(v.len() as u16).to_le_bytes());
        s[o + 4..o + 4 + v.len()].copy_from_slice(v);
        o += 4 + v.len();
    }
    s[..4].copy_from_slice(&MAGIC);
    s[4] = KV_VERSION;
    s[5] = hdr as u8;
    s[6..8].copy_from_slice(&(len as u16).to_le_bytes());
    let crc = crc32(&s[hdr..hdr + len]);
    s[8..12].copy_from_slice(&crc.to_le_bytes());
    if prev_valid {
        s[12..hdr].copy_from_slice(&stored[12..hdr]);
    } else {
        s[12..hdr].fill(0);
    }
    Ok(s)
}
