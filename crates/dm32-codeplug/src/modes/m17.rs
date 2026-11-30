//! mode_m17.js: kind 7. Byte 0 bits 0-3 the CAN, bytes 1-9 the destination; the source call sign is
//! the radio-wide record (key 0x0A07).
use serde::{Deserialize, Serialize};

use super::bytes::{grow, pack_call, u8, unpack_call};
use super::{KindCodec, KindCtx, Params, ParamsMismatch, Problem};
use crate::records::Channel;

pub const CAN_MAX: u8 = 15;
pub const CALLSIGN_LEN: usize = 9;
pub const DEST_ALL: &str = "ALL";

fn conv_encode(can: u8, dest: &str, prev: Option<&[u8]>) -> Vec<u8> {
    let mut v = grow(prev, 1 + CALLSIGN_LEN);
    v[0] = (v[0] & !CAN_MAX) | (can & CAN_MAX);
    let d = if dest.is_empty() { DEST_ALL } else { dest };
    pack_call(&mut v, 1, CALLSIGN_LEN, &d.to_uppercase());
    v
}

/// `callOk`: empty, or at most 9 characters of the M17 alphabet.
pub fn call_ok(s: &str) -> bool {
    s.is_empty()
        || (s.encode_utf16().count() <= CALLSIGN_LEN
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-/. ".contains(c)))
}

pub struct M17;

impl KindCodec for M17 {
    fn id(&self) -> u8 {
        7
    }
    fn own_freqs(&self) -> bool {
        true
    }
    fn default_tx(&self) -> bool {
        true
    }
    fn new_params(&self) -> Params {
        Params::M17 {
            can: 0,
            dest: DEST_ALL.into(),
        }
    }
    fn decode(&self, b: &[u8]) -> Params {
        let dest = unpack_call(b, 1, CALLSIGN_LEN);
        Params::M17 {
            can: u8(b, 0) & CAN_MAX,
            dest: if dest.is_empty() {
                DEST_ALL.into()
            } else {
                dest
            },
        }
    }
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        match p {
            Params::M17 { can, dest } => Ok(conv_encode(*can, dest, prev)),
            other => Err(ParamsMismatch::new(7, other)),
        }
    }
    fn validate(&self, _ch: &Channel, p: &Params, _ctx: &KindCtx, out: &mut Vec<Problem>) {
        if let Params::M17 { dest, .. } = p
            && !call_ok(dest)
        {
            out.push(Problem::warn("dest", "m17_call_chars"));
        }
    }
}

/// Radio-wide record, key 0x0A07: the source call sign (blank: the radio's name is sent).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct M17Settings {
    pub src: String,
}

impl M17Settings {
    pub const KEY: u16 = 0x0A07;

    pub fn decode(b: &[u8]) -> Self {
        Self {
            src: unpack_call(b, 0, CALLSIGN_LEN),
        }
    }

    /// `None` deletes the record.
    pub fn encode(&self, prev: Option<&[u8]>) -> Option<Vec<u8>> {
        if self.src.is_empty() {
            return None;
        }
        let mut v = grow(prev, CALLSIGN_LEN);
        pack_call(&mut v, 0, CALLSIGN_LEN, &self.src.to_uppercase());
        Some(v)
    }

    pub fn validate(&self, out: &mut Vec<Problem>) {
        if !call_ok(&self.src) {
            out.push(Problem::warn("src", "m17_call_chars"));
        }
    }
}
