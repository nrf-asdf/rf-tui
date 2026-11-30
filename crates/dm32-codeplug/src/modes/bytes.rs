//! modebytes.js: the byte helpers the kind codecs share. Little-endian fields that read 0 past a
//! short record's end, and `grow`.

pub use crate::tags::name_check;

pub fn u8(b: &[u8], o: usize) -> u8 {
    b.get(o).copied().unwrap_or(0)
}

pub fn u16(b: &[u8], o: usize) -> u16 {
    if o + 2 <= b.len() {
        u16::from_le_bytes([b[o], b[o + 1]])
    } else {
        0
    }
}

pub fn u24(b: &[u8], o: usize) -> u32 {
    if o + 3 <= b.len() {
        u32::from_le_bytes([b[o], b[o + 1], b[o + 2], 0])
    } else {
        0
    }
}

pub fn u32(b: &[u8], o: usize) -> u32 {
    if o + 4 <= b.len() {
        u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
    } else {
        0
    }
}

pub fn s8(b: &[u8], o: usize) -> i8 {
    u8(b, o) as i8
}

pub fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

pub fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}

/// prev's bytes, at least `len` long (zeros added), or `len` zeros: a record written over the one
/// stored keeps the bytes no field covers.
pub fn grow(prev: Option<&[u8]>, len: usize) -> Vec<u8> {
    let prev = prev.unwrap_or(&[]);
    let mut v = vec![0u8; len.max(prev.len())];
    v[..prev.len()].copy_from_slice(prev);
    v
}

/// A call sign of `len` ASCII characters, space padded: a byte outside 0x20..=0x7E reads as a space;
/// trailing spaces are dropped (mode_m17.js / mode_ysf.js `unpackCall`).
pub(super) fn unpack_call(b: &[u8], off: usize, len: usize) -> String {
    let s: String = (0..len)
        .map(|i| match u8(b, off + i) {
            c @ 0x20..=0x7E => c as char,
            _ => ' ',
        })
        .collect();
    s.trim_end_matches(' ').to_string()
}

/// `packCall`: the string's UTF-16 code units (JS `charCodeAt`), space padded, anything outside
/// 0x20..=0x7E a space.
pub(super) fn pack_call(v: &mut [u8], off: usize, len: usize, s: &str) {
    let units: Vec<u16> = s.encode_utf16().collect();
    for (i, slot) in v[off..off + len].iter_mut().enumerate() {
        let c = units.get(i).copied().unwrap_or(0x20);
        *slot = if (0x20..=0x7E).contains(&c) {
            c as u8
        } else {
            0x20
        };
    }
}

/// JS `String.prototype.trim` / `trimEnd` whitespace (not Rust's: U+0085 is not JS whitespace).
pub(super) fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}
