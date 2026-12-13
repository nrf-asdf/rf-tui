//! mode_nxdn.js: kind 4 (conventional NXDN) and kind 8 (NXDN scrambler), plus the radio-wide unit ID
//! (key 0x0A04).
use serde::{Deserialize, Serialize};

use super::bytes::{grow, put16, u8, u16};
use super::{KindCodec, KindCtx, Params, ParamsMismatch, Problem};
use crate::records::{CallType, Channel, Contact};

pub const RAN_MAX: u8 = 63;
const TX_RAN_SET: u8 = 0x80;
pub const TX_RAN_DEFAULT: u8 = 1;
const RATE_4800: u8 = 0x04;
pub const UNIT_MAX: u32 = 65519;
const SCRAMBLER_MARK: u8 = 2;

/// The TX RAN a block that leaves it unset sends: the RX RAN, RAN 1 when that is every RAN (0).
fn tx_default(rx: u8) -> u8 {
    if rx != 0 { rx } else { TX_RAN_DEFAULT }
}

struct Conv {
    rate9600: bool,
    squelch: u8,
    rx_ran: u8,
    tx_ran: u8,
    aes: bool,
    key_id: u8,
}

fn decode_conv(b: &[u8]) -> Conv {
    let f = u8(b, 0);
    let mut rx = u8(b, 1);
    if rx > RAN_MAX {
        rx = 0;
    }
    let t = u8(b, 2);
    let aes = u8(b, 3) & 1 != 0;
    Conv {
        rate9600: f & RATE_4800 == 0,
        squelch: u8::from(f & 3 == 1),
        rx_ran: rx,
        tx_ran: if t & 0xC0 == TX_RAN_SET {
            t & RAN_MAX
        } else {
            tx_default(rx)
        },
        aes,
        key_id: if aes { u8(b, 4) & 0x3F } else { 0 },
    }
}

fn encode_conv(c: &Conv, prev: Option<&[u8]>) -> Vec<u8> {
    let mut v = grow(prev, 5);
    let rx = if c.rx_ran <= RAN_MAX { c.rx_ran } else { 0 };
    v[0] = (v[0] & !7) | u8::from(c.squelch == 1) | if c.rate9600 { 0 } else { RATE_4800 };
    v[1] = rx;
    v[2] = if c.tx_ran == tx_default(rx) {
        0
    } else {
        TX_RAN_SET | (c.tx_ran & RAN_MAX)
    };
    v[3] = (v[3] & !1) | u8::from(c.aes);
    v[4] = if c.aes { c.key_id & 0x3F } else { 0 };
    v
}

/// `targetRange`: a group is 1 to 65535 and a unit 1 to 65519; a contact out of range calls group 1. `contact` is the
/// channel's resolved contact (a dangling number is no object in JS, so no check).
pub fn target_range(contact: Option<&Contact>, out: &mut Vec<Problem>) {
    let Some(t) = contact else { return };
    if t.call == CallType::Group && t.id > 0xFFFF {
        out.push(Problem::warn("contact", "nxdn_group_range"));
    }
    if t.call == CallType::Private && t.id > UNIT_MAX {
        out.push(Problem::warn("contact", "nxdn_unit_range").with("max", UNIT_MAX as i64));
    }
}

/// Both NXDN kinds' `validate`: `targetRange` on the contact, then the unit-range warning on the DMR ID override.
fn validate_nxdn(ch: &Channel, ctx: &KindCtx, out: &mut Vec<Problem>) {
    target_range(ctx.contact, out);
    if ch.dmr_id_override.is_some_and(|id| id > UNIT_MAX) {
        out.push(Problem::warn("dmrId", "nxdn_unit_range").with("max", UNIT_MAX as i64));
    }
}

// R2d: the NXDN block codec is per family (fork: AES bit, keyring KID, Type-C; upstream: cipher byte, system key ID).
pub struct Nxdn;

impl KindCodec for Nxdn {
    fn id(&self) -> u8 {
        4
    }
    fn own_freqs(&self) -> bool {
        true
    }
    fn default_tx(&self) -> bool {
        true
    }
    fn record_fields(&self) -> &'static [&'static str] {
        &["contact", "dmrId"]
    }
    fn new_params(&self) -> Params {
        Params::Nxdn {
            rate9600: true,
            squelch: 0,
            rx_ran: 0,
            tx_ran: TX_RAN_DEFAULT,
            aes: false,
            key_id: 0,
        }
    }
    fn decode(&self, b: &[u8]) -> Params {
        let c = decode_conv(b);
        Params::Nxdn {
            rate9600: c.rate9600,
            squelch: c.squelch,
            rx_ran: c.rx_ran,
            tx_ran: c.tx_ran,
            aes: c.aes,
            key_id: c.key_id,
        }
    }
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        match p {
            Params::Nxdn {
                rate9600,
                squelch,
                rx_ran,
                tx_ran,
                aes,
                key_id,
            } => Ok(encode_conv(
                &Conv {
                    rate9600: *rate9600,
                    squelch: *squelch,
                    rx_ran: *rx_ran,
                    tx_ran: *tx_ran,
                    aes: *aes,
                    key_id: *key_id,
                },
                prev,
            )),
            other => Err(ParamsMismatch::new(4, other)),
        }
    }
    fn validate(&self, ch: &Channel, _p: &Params, ctx: &KindCtx, out: &mut Vec<Problem>) {
        validate_nxdn(ch, ctx, out);
    }
}

// R2d: the NXDN scrambler kind is fork-only.
pub struct NxdnScrambler;

impl KindCodec for NxdnScrambler {
    fn id(&self) -> u8 {
        8
    }
    fn own_freqs(&self) -> bool {
        true
    }
    fn default_tx(&self) -> bool {
        true
    }
    fn record_fields(&self) -> &'static [&'static str] {
        &["contact", "dmrId"]
    }
    fn new_params(&self) -> Params {
        Params::NxdnS {
            rate9600: true,
            squelch: 0,
            rx_ran: 0,
            tx_ran: TX_RAN_DEFAULT,
            key_id: None,
        }
    }
    fn decode(&self, b: &[u8]) -> Params {
        let c = decode_conv(b);
        let trunk = u8(b, 5) & 1 != 0;
        let key_id = (b.len() >= 5 && b[3] == SCRAMBLER_MARK && b[4] <= 63 && !trunk).then(|| b[4]);
        Params::NxdnS {
            rate9600: c.rate9600,
            squelch: c.squelch,
            rx_ran: c.rx_ran,
            tx_ran: c.tx_ran,
            key_id,
        }
    }
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        let Params::NxdnS {
            rate9600,
            squelch,
            rx_ran,
            tx_ran,
            key_id,
        } = p
        else {
            return Err(ParamsMismatch::new(8, p));
        };
        // encodeConv with p.aes undefined: clear
        let mut v = encode_conv(
            &Conv {
                rate9600: *rate9600,
                squelch: *squelch,
                rx_ran: *rx_ran,
                tx_ran: *tx_ran,
                aes: false,
                key_id: 0,
            },
            prev,
        );
        let key = key_id.filter(|&k| k <= 63);
        v[3] = if key.is_some() { SCRAMBLER_MARK } else { 0 };
        v[4] = key.unwrap_or(0);
        if v.len() > 5 {
            v[5] &= !3;
        }
        Ok(v)
    }
    fn validate(&self, ch: &Channel, _p: &Params, ctx: &KindCtx, out: &mut Vec<Problem>) {
        validate_nxdn(ch, ctx, out);
    }
}

/// Radio-wide record, key 0x0A04: the unit ID (0 = the radio's DMR ID where it fits, else 1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NxdnSettings {
    pub unit_id: u16,
}

impl NxdnSettings {
    pub const KEY: u16 = 0x0A04;

    pub fn decode(b: &[u8]) -> Self {
        let id = if b.len() >= 2 { u16(b, 0) } else { 0 };
        Self {
            unit_id: if (1..=UNIT_MAX).contains(&u32::from(id)) {
                id
            } else {
                0
            },
        }
    }

    /// `None` deletes the record.
    pub fn encode(&self, prev: Option<&[u8]>) -> Option<Vec<u8>> {
        if self.unit_id == 0 {
            return None;
        }
        let mut v = grow(prev, 2);
        put16(&mut v, 0, self.unit_id);
        Some(v)
    }
}

/// `unitFallback`: the unit ID a radio with this DMR ID uses when the record leaves it unset.
pub fn unit_fallback(dmr_id: u32) -> u32 {
    if (1..=UNIT_MAX).contains(&dmr_id) {
        dmr_id
    } else {
        1
    }
}
