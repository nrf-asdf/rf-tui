//! Field codecs: exact ports of fields.js and csv.js `mhz()`.

use std::fmt;

use serde::Serialize;

use crate::family::Family;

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

/// The fork's GHz marker: a frequency word's top nibble 0xA or 0xB adds 1000 or 1100 MHz to its low seven BCD digits
/// (fork firmware `codeplug.c` `freq` / `put_freq`, its site's `fields.js` `getFreq` / `putFreq`).
const FREQ_GHZ_MARK: u32 = 0xA;
const FREQ_GHZ_BASE: u32 = 1_000_000_000;
/// The fork's highest channel frequency, 1199.99999 MHz.
pub const FREQ_MAX: u32 = 1_199_999_990;

/// The highest channel frequency family `f`'s firmware reads: the fork's GHz marker reaches [`FREQ_MAX`]; upstream
/// stops below 1 GHz.
pub fn freq_max(f: Family) -> u32 {
    match f {
        Family::Fork => FREQ_MAX,
        Family::Upstream => FREQ_GHZ_BASE - 10,
    }
}

/// Frequency in Hz: 8 BCD digits of 10 Hz as a LE word. `None` if malformed or 0. Upstream's reading: the fork's GHz
/// marker is malformed BCD here, and the record is skipped, as upstream's firmware skips it.
pub fn freq_decode(b: [u8; 4]) -> Option<u32> {
    match bcd(u32::from_le_bytes(b), 8) {
        Some(v) if v != 0 => Some(v * 10),
        _ => None,
    }
}

/// [`freq_decode`] as the fork reads it: a word with the GHz marker is 1000-1199.99999 MHz.
pub fn freq_decode_fork(b: [u8; 4]) -> Option<u32> {
    let w = u32::from_le_bytes(b);
    let top = w >> 28;
    if top < FREQ_GHZ_MARK {
        return freq_decode(b);
    }
    if top > FREQ_GHZ_MARK + 1 {
        return None;
    }
    let v = bcd(w & 0x0FFF_FFFF, 7)?;
    Some(FREQ_GHZ_BASE + ((top - FREQ_GHZ_MARK) * 10_000_000 + v) * 10)
}

/// Family `f`'s reading of a channel's frequency word.
pub fn freq_decode_in(b: [u8; 4], f: Family) -> Option<u32> {
    match f {
        Family::Fork => freq_decode_fork(b),
        Family::Upstream => freq_decode(b),
    }
}

/// A frequency word: 8 BCD digits of 10 Hz, or at 1 GHz and above the fork's GHz marker (which upstream reads as
/// malformed, skipping the record rather than wrapping it onto another frequency). Validation keeps an upstream
/// channel below 1 GHz.
pub fn freq_encode(hz: u32) -> [u8; 4] {
    // Math.round(hz / 10): halves round up
    let v = (hz as u64 + 5) / 10;
    let ghz = (FREQ_GHZ_BASE / 10) as u64;
    if v < ghz {
        return to_bcd(v, 8).to_le_bytes();
    }
    // 0..19999999: its top digit rides in the marker nibble
    let rem = v - ghz;
    (to_bcd(rem % 10_000_000, 7) | ((FREQ_GHZ_MARK + (rem / 10_000_000) as u32) << 28))
        .to_le_bytes()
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
#[serde(rename_all = "snake_case")]
pub enum Tone {
    None,
    /// Tenths of Hz (670 = 67.0 Hz).
    Ctcss(u16),
    /// Octal value as written (0o023 for D023).
    Dcs {
        code: u16,
        inverted: bool,
    },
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
        return Tone::Dcs {
            code,
            inverted: v & 0x4000 != 0,
        };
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

/// getName for the family `f`. The fork: Latin-1 up to the first 0x00 or 0xFF. Upstream (fields.js at dd35ee19e):
/// font.h's glyph bytes 0x80, 0x82, 0x84, 0x85 as their characters, a three-byte UTF-8 sequence (U+0800 and up) as one
/// character, any other byte Latin-1. A UTF-8 sequence for a UTF-16 surrogate (which JS keeps as a lone surrogate and
/// Rust cannot hold) reads as its three Latin-1 bytes.
pub fn name_decode(b: &[u8], f: Family) -> String {
    match f {
        Family::Fork => b
            .iter()
            .take_while(|&&c| c != 0x00 && c != 0xFF)
            .map(|&c| c as char)
            .collect(),
        Family::Upstream => {
            let mut s = String::new();
            let mut i = 0;
            while i < b.len() {
                let c = b[i];
                if c == 0x00 || c == 0xFF {
                    break;
                }
                if let Some(&(t, _)) = GLYPHS.iter().find(|(_, g)| *g == c) {
                    s.push(t);
                    i += 1;
                    continue;
                }
                if c & 0xF0 == 0xE0 && i + 2 < b.len() {
                    let (c1, c2) = (b[i + 1], b[i + 2]);
                    if c1 & 0xC0 == 0x80 && c2 & 0xC0 == 0x80 {
                        let cp = (u32::from(c & 0x0F) << 12)
                            | (u32::from(c1 & 0x3F) << 6)
                            | u32::from(c2 & 0x3F);
                        if let Some(ch) = char::from_u32(cp).filter(|_| cp >= 0x800) {
                            s.push(ch);
                            i += 3;
                            continue;
                        }
                    }
                }
                s.push(c as char);
                i += 1;
            }
            s
        }
    }
}

/// font.h's extra glyphs (upstream fields.js `TEXT_TO_BYTE`): the character and the byte the radio draws it as.
const GLYPHS: [(char, u8); 4] = [
    ('\u{2026}', 0x80),
    ('\u{2192}', 0x82),
    ('\u{2912}', 0x84),
    ('\u{2913}', 0x85),
];

/// The bytes upstream's putName gives one character (fields.js `putName`): a glyph its byte, ASCII and Latin-1
/// (U+00A0-U+00FE) and the glyph bytes 0x81/0x83 one byte, the rest of the BMP from U+0800 three UTF-8 bytes, anything
/// else '?'.
fn upstream_char_bytes(ch: char) -> Vec<u8> {
    if let Some(&(_, b)) = GLYPHS.iter().find(|(t, _)| *t == ch) {
        return vec![b];
    }
    let cp = ch as u32;
    match cp {
        0x81 | 0x83 | 0x20..=0x7E | 0xA0..=0xFE => vec![cp as u8],
        0x800..=0xFFFF => vec![
            0xE0 | (cp >> 12) as u8,
            0x80 | ((cp >> 6) & 0x3F) as u8,
            0x80 | (cp & 0x3F) as u8,
        ],
        _ => vec![0x3F],
    }
}

/// putName for the family `f`: the text then 0xFF padding. The fork works on UTF-16 code units like JS `charCodeAt`;
/// anything outside Latin-1, and 0xFF itself, becomes '?'. Upstream writes [`upstream_char_bytes`] per character and
/// never cuts a character in half.
pub fn name_encode(s: &str, len: usize, f: Family) -> Vec<u8> {
    let mut out = vec![0xFF; len];
    match f {
        Family::Fork => {
            for (slot, c) in out.iter_mut().zip(s.encode_utf16()) {
                *slot = if c < 0x100 && c != 0xFF {
                    c as u8
                } else {
                    0x3F
                };
            }
        }
        Family::Upstream => {
            let mut i = 0;
            for ch in s.chars() {
                let bytes = upstream_char_bytes(ch);
                if i + bytes.len() > len {
                    break;
                }
                out[i..i + bytes.len()].copy_from_slice(&bytes);
                i += bytes.len();
            }
        }
    }
    out
}

/// Upstream fields.js `nameBytes`: the bytes a name takes (a glyph or a Latin-1 character one, a BMP character from
/// U+0800 three, anything else one).
pub fn name_bytes(s: &str) -> usize {
    s.chars()
        .map(|ch| {
            // a glyph (U+2026 and up) is one byte; every other BMP character from U+0800 three; the rest one
            let three = (0x800..=0xFFFF).contains(&(ch as u32));
            if three && !GLYPHS.iter().any(|(t, _)| *t == ch) {
                3
            } else {
                1
            }
        })
        .sum()
}

/// csv.js `mhz`: `toFixed(5)` then strip up to two trailing zeros.
pub fn mhz(hz: u32) -> String {
    let s = format!("{:.5}", hz as f64 / 1e6);
    let t = s
        .strip_suffix("00")
        .or_else(|| s.strip_suffix('0'))
        .unwrap_or(&s);
    t.to_string()
}

/// getCoord: 24-bit location (7.3.3): bit 23 sign (south / west), bits 22-15 whole degrees,
/// bits 14-0 in 1/10000 degree (capped at 9999).
pub fn coord_decode(hi: u8, mid: u8, lo: u8) -> f64 {
    let v = ((hi as u32) << 16) | ((mid as u32) << 8) | lo as u32;
    let deg = (v >> 15) & 0xFF;
    let frac = (v & 0x7FFF).min(9999);
    let x = deg as f64 + frac as f64 / 10000.0;
    if v & 0x80_0000 != 0 { -x } else { x }
}

/// coordBytes: `[hi, mid, lo]`. JS `Math.round` rounds halves up.
pub fn coord_encode(x: f64) -> [u8; 3] {
    let x = if x.is_nan() { 0.0 } else { x };
    let a = x.abs().min(255.9999);
    let mut deg = a.floor() as u32;
    let mut frac = ((a - deg as f64) * 10000.0 + 0.5).floor() as u32;
    if frac > 9999 {
        deg += 1;
        frac = 0;
    }
    let v = (if x < 0.0 { 0x80_0000 } else { 0 }) | (deg << 15) | frac;
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}
