//! mode_dstar.js: kind 9. Three 8-byte space-padded calls: URCALL, RPT1, RPT2.
use super::bytes::{grow, is_js_space};
use super::{KindCodec, KindCtx, Params, ParamsMismatch, Problem};
use crate::records::Channel;

const CALL_LEN: usize = 8;

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// `readCall`: a short block reads empty; bytes are Latin-1 characters, trailing JS whitespace trimmed.
fn read_call(b: &[u8], i: usize) -> String {
    let from = i * CALL_LEN;
    if b.len() < from + CALL_LEN {
        return String::new();
    }
    let s: String = b[from..from + CALL_LEN]
        .iter()
        .map(|&c| c as char)
        .collect();
    s.trim_end_matches(is_js_space).to_string()
}

#[derive(Clone, Copy, PartialEq)]
enum Key {
    Ur,
    Rpt1,
    Rpt2,
}

/// `routeCall`: URCALL E / I / U right-aligns; a repeater "BASE M" (base 1-6 characters) pads its
/// base to 7 so the module letter lands in column 8.
fn route_call(key: Key, raw: &str) -> String {
    let call = js_trim(raw).to_uppercase();
    if key == Key::Ur {
        return if matches!(call.as_str(), "E" | "I" | "U") {
            format!("{call:>8}")
        } else {
            call
        };
    }
    // /^([A-Z0-9]{1,6}) +([A-Z])$/
    let chars: Vec<char> = call.chars().collect();
    let base = chars
        .iter()
        .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        .count();
    if (1..=6).contains(&base) {
        let rest = &chars[base..];
        let spaces = rest.iter().take_while(|&&c| c == ' ').count();
        if spaces >= 1 && rest.len() == spaces + 1 && rest[spaces].is_ascii_uppercase() {
            let b: String = chars[..base].iter().collect();
            return format!("{b:<7}{}", rest[spaces]);
        }
    }
    call
}

/// `dstarCallValid`.
pub fn call_valid(ur: bool, raw: &str) -> bool {
    if ur {
        return raw.chars().count() <= 8
            && raw
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '/' || c == ' ');
    }
    let value = route_call(Key::Rpt1, raw);
    if value.is_empty() {
        return true;
    }
    // length 8 and /^[A-Z0-9]+ *[A-Z]$/
    if value.encode_utf16().count() != CALL_LEN {
        return false;
    }
    let chars: Vec<char> = value.chars().collect();
    let Some((last, rest)) = chars.split_last() else {
        return false;
    };
    let rest: Vec<char> = {
        let n = rest.iter().rev().take_while(|&&c| c == ' ').count();
        rest[..rest.len() - n].to_vec()
    };
    last.is_ascii_uppercase()
        && !rest.is_empty()
        && rest
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

pub struct Dstar;

impl KindCodec for Dstar {
    fn id(&self) -> u8 {
        9
    }
    fn own_freqs(&self) -> bool {
        true
    }
    fn default_tx(&self) -> bool {
        true
    }
    fn new_params(&self) -> Params {
        Params::Dstar {
            ur: String::new(),
            rpt1: String::new(),
            rpt2: String::new(),
        }
    }
    fn decode(&self, b: &[u8]) -> Params {
        Params::Dstar {
            ur: read_call(b, 0),
            rpt1: read_call(b, 1),
            rpt2: read_call(b, 2),
        }
    }
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        let Params::Dstar { ur, rpt1, rpt2 } = p else {
            return Err(ParamsMismatch::new(9, p));
        };
        let calls = [
            route_call(Key::Ur, ur),
            route_call(Key::Rpt1, rpt1),
            route_call(Key::Rpt2, rpt2),
        ];
        if prev.is_none_or(|p| p.is_empty()) && calls.iter().all(|c| c.is_empty()) {
            return Ok(grow(prev, 0));
        }
        let mut v = grow(prev, 3 * CALL_LEN);
        for (i, call) in calls.iter().enumerate() {
            let units: Vec<u16> = call.encode_utf16().collect();
            for j in 0..CALL_LEN {
                // JS: charCodeAt(j) || 0x20, stored into a Uint8Array (low 8 bits)
                let c = units.get(j).copied().unwrap_or(0);
                v[i * CALL_LEN + j] = if c == 0 { 0x20 } else { c as u8 };
            }
        }
        Ok(v)
    }
    fn validate(&self, _ch: &Channel, p: &Params, _ctx: &KindCtx, out: &mut Vec<Problem>) {
        let Params::Dstar { ur, rpt1, rpt2 } = p else {
            return;
        };
        if !call_valid(true, ur) {
            out.push(Problem::err("ur", "dstar_ur_chars"));
        }
        let (r1, r2) = (js_trim(rpt1), js_trim(rpt2));
        if r1.is_empty() != r2.is_empty() {
            let f = if r1.is_empty() { "rpt1" } else { "rpt2" };
            out.push(Problem::err(f, "dstar_route_pair"));
        }
        for (key, value) in [("rpt1", r1), ("rpt2", r2)] {
            if !call_valid(false, value) {
                out.push(Problem::err(key, "dstar_rpt_format"));
            }
        }
    }
}
