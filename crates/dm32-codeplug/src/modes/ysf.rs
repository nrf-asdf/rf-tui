//! mode_ysf.js: kind 6. The channel holds the data type, deviation, RX/TX DG-ID and the destination;
//! the source, downlink and uplink call signs are the radio-wide record (key 0x0A06).
use serde::{Deserialize, Serialize};

use super::bytes::{grow, pack_call, u8, unpack_call};
use super::{KindCodec, KindCtx, Params, ParamsMismatch, Problem};
use crate::records::Channel;

pub const DGID_MAX: u8 = 127;
const TX_DGID_SET: u8 = 0x80;
const DT_MASK: u8 = 0x03;
const NARROW: u8 = 0x04;
pub const CALLSIGN_LEN: usize = 10;
pub const DEST_ALL: &str = "ALL";

pub struct Ysf;

impl KindCodec for Ysf {
    fn id(&self) -> u8 {
        6
    }
    fn own_freqs(&self) -> bool {
        true
    }
    fn default_tx(&self) -> bool {
        true
    }
    fn new_params(&self) -> Params {
        Params::Ysf {
            dt: 0,
            narrow: true,
            rx_dgid: 0,
            tx_dgid: 0,
            dest: DEST_ALL.into(),
        }
    }
    fn decode(&self, b: &[u8]) -> Params {
        let f = if b.is_empty() { NARROW } else { b[0] };
        let mut rx = u8(b, 1);
        if rx > DGID_MAX {
            rx = 0;
        }
        let t = u8(b, 2);
        let dest = unpack_call(b, 3, CALLSIGN_LEN);
        Params::Ysf {
            dt: f & DT_MASK,
            narrow: f & NARROW != 0,
            rx_dgid: rx,
            tx_dgid: if t & TX_DGID_SET != 0 {
                t & DGID_MAX
            } else {
                rx
            },
            dest: if dest.is_empty() {
                DEST_ALL.into()
            } else {
                dest
            },
        }
    }
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        let Params::Ysf {
            dt,
            narrow,
            rx_dgid,
            tx_dgid,
            dest,
        } = p
        else {
            return Err(ParamsMismatch::new(6, p));
        };
        let mut v = grow(prev, 13);
        let rx = if *rx_dgid <= DGID_MAX { *rx_dgid } else { 0 };
        v[0] = (v[0] & !7) | (dt & DT_MASK) | if *narrow { NARROW } else { 0 };
        v[1] = rx;
        v[2] = if *tx_dgid == rx {
            0
        } else {
            TX_DGID_SET | (tx_dgid & DGID_MAX)
        };
        let d = if dest.is_empty() { DEST_ALL } else { dest };
        pack_call(&mut v, 3, CALLSIGN_LEN, d);
        Ok(v)
    }
    fn validate(&self, _ch: &Channel, p: &Params, _ctx: &KindCtx, out: &mut Vec<Problem>) {
        if let Params::Ysf { dest, .. } = p
            && !dest.is_empty()
            && (dest.encode_utf16().count() > CALLSIGN_LEN
                || dest.chars().any(|c| !(' '..='~').contains(&c)))
        {
            out.push(Problem::warn("dest", "ysf_dest_chars"));
        }
    }
}

/// Radio-wide record, key 0x0A06: the source, downlink and uplink call signs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct YsfSettings {
    pub src: String,
    pub down: String,
    pub up: String,
}

impl YsfSettings {
    pub const KEY: u16 = 0x0A06;

    pub fn decode(b: &[u8]) -> Self {
        Self {
            src: unpack_call(b, 0, CALLSIGN_LEN),
            down: unpack_call(b, 10, CALLSIGN_LEN),
            up: unpack_call(b, 20, CALLSIGN_LEN),
        }
    }

    /// `None` deletes the record.
    pub fn encode(&self, prev: Option<&[u8]>) -> Option<Vec<u8>> {
        if self.src.is_empty() && self.down.is_empty() && self.up.is_empty() {
            return None;
        }
        let mut v = grow(prev, 30);
        pack_call(&mut v, 0, CALLSIGN_LEN, &self.src);
        pack_call(&mut v, 10, CALLSIGN_LEN, &self.down);
        pack_call(&mut v, 20, CALLSIGN_LEN, &self.up);
        Some(v)
    }
}
