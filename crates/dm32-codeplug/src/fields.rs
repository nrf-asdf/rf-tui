//! Field codecs: exact ports of fields.js and csv.js `mhz()`.

use std::fmt;

use serde::Serialize;

/// Packed BCD, most significant digit first in the word; `None` if a nibble is not 0-9.
fn bcd(word: u32, digits: u32) -> Option<u32> {
    let mut v = 0u32;
    for i in (0..digits).rev() {
        let d = (word >> (4 * i)) & 0xF;
        if d > 9 {
            return None;
        }
        v = v * 10 + d;
    }
    Some(v)
}

/// The low `digits` decimal digits of `v` as packed BCD (higher digits are dropped, as in JS).
fn to_bcd(mut v: u64, digits: u32) -> u32 {
    let mut w = 0u32;
    for i in 0..digits {
        w |= ((v % 10) as u32) << (4 * i);
        v /= 10;
    }
    w
}

/// Frequency in Hz: 8 BCD digits of 10 Hz as a LE word. `None` if malformed or 0.
pub fn freq_decode(b: [u8; 4]) -> Option<u32> {
    match bcd(u32::from_le_bytes(b), 8) {
        Some(v) if v != 0 => Some(v * 10),
        _ => None,
    }
}

pub fn freq_encode(hz: u32) -> [u8; 4] {
    // Math.round(hz / 10): halves round up
    to_bcd((hz as u64 + 5) / 10, 8).to_le_bytes()
}

/// DMR ID or talkgroup: 8 BCD digits in reading order. fields.js returns 0 for a malformed
/// value or one above 24 bits; here that is `None`.
pub fn bcd_id_decode(b: [u8; 4]) -> Option<u32> {
    match bcd(u32::from_be_bytes(b), 8) {
        Some(v) if v <= 0xFF_FFFF => Some(v),
        _ => None,
    }
}

pub fn bcd_id_encode(id: u32) -> [u8; 4] {
    to_bcd(id as u64, 8).to_be_bytes()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Tone {
    None,
    /// Tenths of Hz (670 = 67.0 Hz).
    Ctcss(u16),
    /// Octal value as written (0o023 for D023).
    Dcs { code: u16, inverted: bool },
}

/// getTone: malformed words read as `None`.
pub fn tone_decode(v: u16) -> Tone {
    if v == 0 || v == 0xFFFF {
        return Tone::None;
    }
    if v & 0x8000 != 0 {
        let mut code = 0u16;
        for i in (0..3).rev() {
            let d = (v >> (4 * i)) & 0xF;
            if d > 7 {
                return Tone::None;
            }
            code = code * 8 + d;
        }
        return Tone::Dcs { code, inverted: v & 0x4000 != 0 };
    }
    if v & 0x4000 != 0 {
        return Tone::None;
    }
    match bcd(v as u32, 4) {
        Some(t) if (300..=3000).contains(&t) => Tone::Ctcss(t as u16),
        _ => Tone::None,
    }
}

/// putTone: anything that cannot be a tone is written as 0xFFFF, like `None`.
pub fn tone_encode(t: &Tone) -> u16 {
    match *t {
        Tone::Dcs { code, inverted } if code <= 0o777 => {
            0x8000
                | if inverted { 0x4000 } else { 0 }
                | ((code >> 6) & 7) << 8
                | ((code >> 3) & 7) << 4
                | (code & 7)
        }
        Tone::Ctcss(t) if (300..=3000).contains(&t) => to_bcd(t as u64, 4) as u16,
        _ => 0xFFFF,
    }
}

impl fmt::Display for Tone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Tone::None => Ok(()),
            Tone::Ctcss(t) => write!(f, "{}.{}", t / 10, t % 10),
            Tone::Dcs { code, inverted } => {
                write!(f, "D{:03o}{}", code, if inverted { 'I' } else { 'N' })
            }
        }
    }
}

/// getName: Latin-1 up to the first 0x00 or 0xFF.
pub fn name_decode(b: &[u8]) -> String {
    b.iter().take_while(|&&c| c != 0x00 && c != 0xFF).map(|&c| c as char).collect()
}

/// putName: the text then 0xFF padding. Works on UTF-16 code units like JS `charCodeAt`;
/// anything outside Latin-1, and 0xFF itself, becomes '?'.
pub fn name_encode(s: &str, len: usize) -> Vec<u8> {
    let mut out = vec![0xFF; len];
    for (slot, c) in out.iter_mut().zip(s.encode_utf16()) {
        *slot = if c < 0x100 && c != 0xFF { c as u8 } else { 0x3F };
    }
    out
}

/// csv.js `mhz`: `toFixed(5)` then strip up to two trailing zeros.
pub fn mhz(hz: u32) -> String {
    let s = format!("{:.5}", hz as f64 / 1e6);
    let t = s.strip_suffix("00").or_else(|| s.strip_suffix('0')).unwrap_or(&s);
    t.to_string()
}
