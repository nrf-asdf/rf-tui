//! mode_p25.js: kind 2 (conventional P25), kind 3 (trunked P25), the radio-wide unit ID (key 0x0A02) and
//! system type 3 with its entry classes (1 site, 0 control, 2 plan).
use serde::{Deserialize, Serialize};

use super::bytes::{grow, put16, s8, u8, u16, u24, u32};
use super::{
    EntryClass, EntryCodec, EntryFields, EntryRef, FieldsMismatch, KindCodec, KindCtx, KindFlags,
    Params, ParamsMismatch, Problem, SecretCodec, SysFields, SystemType,
};
use crate::records::{CallType, Channel, Contact};

pub const NAC_DEFAULT: u16 = 0x293;
pub const NAC_ANY: u16 = 0xF7E;
pub const NAC_REPEAT_ANY: u16 = 0xF7F;
const NAC_SET: u16 = 0x8000;
pub const UNIT_MAX: u32 = 0xFF_FFFE;
/// Above this the editor warns (JS `UNIT_WARN`).
pub const UNIT_WARN: u32 = 9_999_999;
pub const WACN_ANY: u32 = 0xFF_FFFF;
pub const SYSID_ANY: u16 = 0xFFFF;
pub const P25_UNKNOWN: u8 = 0xFF;

/// A NAC field: its value when set (bit 15) and bits 12-14 clear, else `dflt`.
fn nac_field(f: u16, dflt: u16) -> u16 {
    if f & NAC_SET != 0 && f & 0x7000 == 0 {
        f & 0x0FFF
    } else {
        dflt
    }
}

/// 0 when the value is the default, else the value with the set bit.
fn nac_out(v: u16, dflt: u16) -> u16 {
    if v == dflt { 0 } else { NAC_SET | (v & 0x0FFF) }
}

fn tx_nac_default(rx: u16) -> u16 {
    if rx == NAC_ANY { NAC_DEFAULT } else { rx }
}

fn put24(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 3].copy_from_slice(&v.to_le_bytes()[..3]);
}

fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

/// `tgRange`: a group contact above 16 bits calls talk group 1. `contact` is the channel's resolved contact.
pub fn tg_range(contact: Option<&Contact>, out: &mut Vec<Problem>) {
    if contact.is_some_and(|c| c.call == CallType::Group && c.id > 0xFFFF) {
        out.push(Problem::warn("contact", "p25_tg_range"));
    }
}

// R2d: the P25 block codec is per family (fork: crypto bytes 5-7; upstream: 0-4, follow-all).
pub struct P25;

impl KindCodec for P25 {
    fn id(&self) -> u8 {
        2
    }
    fn own_freqs(&self) -> bool {
        true
    }
    fn default_tx(&self) -> bool {
        true
    }
    fn record_fields(&self) -> &'static [&'static str] {
        &["contact", "rxList", "dmrId", "dmo"]
    }
    fn new_params(&self) -> Params {
        Params::P25 {
            squelch: 0,
            rx_nac: NAC_DEFAULT,
            tx_nac: NAC_DEFAULT,
            aes: false,
            key_id: 0,
            des: false,
        }
    }
    fn decode(&self, b: &[u8]) -> Params {
        let sq = u8(b, 0) & 3;
        let mut rx = nac_field(u16(b, 1), NAC_DEFAULT);
        if rx == NAC_REPEAT_ANY {
            rx = NAC_DEFAULT;
        }
        let tx_dflt = tx_nac_default(rx);
        let mut tx = nac_field(u16(b, 3), tx_dflt);
        if tx == NAC_ANY || tx == NAC_REPEAT_ANY {
            tx = tx_dflt;
        }
        let enc = u8(b, 5) & 1 != 0;
        let des = enc && u8(b, 5) & 2 != 0;
        Params::P25 {
            squelch: u8::from(sq == 1),
            rx_nac: rx,
            tx_nac: tx,
            aes: enc && !des,
            key_id: if enc { u16(b, 6) } else { 0 },
            des,
        }
    }
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        let Params::P25 {
            squelch,
            rx_nac,
            tx_nac,
            aes,
            key_id,
            des,
        } = p
        else {
            return Err(ParamsMismatch::new(2, p));
        };
        let mut v = grow(prev, 8);
        v[0] = (v[0] & !3) | u8::from(*squelch == 1);
        put16(&mut v, 1, nac_out(*rx_nac, NAC_DEFAULT));
        put16(&mut v, 3, nac_out(*tx_nac, tx_nac_default(*rx_nac)));
        v[5] = (v[5] & !3) | if *des { 3 } else { u8::from(*aes) };
        put16(&mut v, 6, if *aes || *des { *key_id } else { 0 });
        Ok(v)
    }
    fn validate(&self, _ch: &Channel, p: &Params, ctx: &KindCtx, out: &mut Vec<Problem>) {
        tg_range(ctx.contact, out);
        if let Params::P25 { rx_nac, tx_nac, .. } = p {
            if *rx_nac == NAC_REPEAT_ANY {
                out.push(Problem::err("rxNac", "p25_nac_repeat"));
            }
            if *tx_nac == NAC_ANY || *tx_nac == NAC_REPEAT_ANY {
                out.push(Problem::err("txNac", "p25_nac_any_tx"));
            }
        }
    }
}

// R2d: the P25 trunk-follow codec is per family (fork: rx key; upstream: follow-all).
pub struct P25Trunk;

impl KindCodec for P25Trunk {
    fn id(&self) -> u8 {
        3
    }
    fn system_type(&self) -> Option<u8> {
        Some(3)
    }
    fn own_freqs(&self) -> bool {
        false
    }
    fn default_tx(&self) -> bool {
        false
    }
    fn rx_key_only(&self) -> bool {
        true
    }
    fn flags(&self) -> KindFlags {
        KindFlags { no_fallback: 0x10 }
    }
    fn record_fields(&self) -> &'static [&'static str] {
        &["contact", "rxList"]
    }
    fn new_params(&self) -> Params {
        Params::P25t {
            follow_all: false,
            aes: false,
            des: false,
            key_id: 0,
        }
    }
    fn decode(&self, b: &[u8]) -> Params {
        let flags = u8(b, 0);
        let has_key = flags & 2 != 0;
        let des = has_key && flags & 4 != 0;
        Params::P25t {
            follow_all: flags & 1 != 0,
            aes: has_key && !des,
            des,
            key_id: if has_key { u16(b, 1) } else { 0 },
        }
    }
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        let Params::P25t {
            follow_all,
            aes,
            des,
            key_id,
        } = p
        else {
            return Err(ParamsMismatch::new(3, p));
        };
        let keyed = *aes || *des;
        let mut v = grow(prev, if keyed { 3 } else { 1 });
        v[0] = (v[0] & !7)
            | u8::from(*follow_all)
            | if *des {
                6
            } else if *aes {
                2
            } else {
                0
            };
        if keyed {
            put16(&mut v, 1, *key_id);
        } else if prev.is_some_and(|p| u8(p, 0) & 2 != 0) && v.len() >= 3 {
            put16(&mut v, 1, 0);
        }
        Ok(v)
    }
    fn validate(&self, _ch: &Channel, _p: &Params, ctx: &KindCtx, out: &mut Vec<Problem>) {
        tg_range(ctx.contact, out);
    }
}

/// Radio-wide record, key 0x0A02: the unit ID (0 = the radio's DMR ID).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct P25Settings {
    pub unit_id: u32,
}

impl P25Settings {
    pub const KEY: u16 = 0x0A02;

    pub fn decode(b: &[u8]) -> Self {
        let id = if b.len() >= 4 { u32(b, 0) } else { 0 };
        Self {
            unit_id: if (1..=UNIT_MAX).contains(&id) { id } else { 0 },
        }
    }

    /// `None` deletes the record.
    pub fn encode(&self, prev: Option<&[u8]>) -> Option<Vec<u8>> {
        if self.unit_id == 0 {
            return None;
        }
        let mut v = grow(prev, 4);
        put32(&mut v, 0, self.unit_id);
        Some(v)
    }

    pub fn validate(&self, out: &mut Vec<Problem>) {
        if self.unit_id > UNIT_WARN {
            out.push(Problem::warn("unitId", "p25_unit_long").with("max", i64::from(UNIT_WARN)));
        }
    }
}

// --- system type 3 ---

fn mismatch(owner: &str, e: &EntryFields) -> FieldsMismatch {
    FieldsMismatch {
        owner: owner.to_string(),
        got: e.name(),
    }
}

struct Site;
struct Control;
struct Plan;

impl EntryCodec for Site {
    fn decode(&self, body: &[u8]) -> EntryFields {
        let known = |i: usize| (body.len() > i && body[i] != P25_UNKNOWN).then(|| body[i]);
        EntryFields::P25Site {
            rfss: known(0),
            site: known(1),
        }
    }
    fn encode(&self, e: &EntryFields, body: Option<&[u8]>) -> Result<Vec<u8>, FieldsMismatch> {
        let EntryFields::P25Site { rfss, site } = e else {
            return Err(mismatch("p25_site", e));
        };
        let mut v = grow(body, 2);
        v[0] = rfss.unwrap_or(P25_UNKNOWN);
        v[1] = site.unwrap_or(P25_UNKNOWN);
        Ok(v)
    }
}

impl EntryCodec for Control {
    fn decode(&self, body: &[u8]) -> EntryFields {
        let c = u16(body, 0);
        EntryFields::P25Control {
            iden: (c >> 12) as u8,
            chan_no: c & 0x0FFF,
        }
    }
    fn encode(&self, e: &EntryFields, body: Option<&[u8]>) -> Result<Vec<u8>, FieldsMismatch> {
        let EntryFields::P25Control { iden, chan_no } = e else {
            return Err(mismatch("p25_control", e));
        };
        let mut v = grow(body, 10);
        put16(
            &mut v,
            0,
            (u16::from(*iden & 15) << 12) | (chan_no & 0x0FFF),
        );
        Ok(v)
    }
}

impl EntryCodec for Plan {
    fn decode(&self, b: &[u8]) -> EntryFields {
        let tdma = u8(b, 16) == 1;
        EntryFields::P25Plan {
            base_hz: u32(b, 0),
            spacing_hz: u32(b, 4),
            tx_offset_hz: u32(b, 8) as i32,
            bw_hz: u32(b, 12),
            tdma,
            slots: if tdma {
                match u8(b, 17) {
                    0 => 2,
                    s => s,
                }
            } else {
                2
            },
        }
    }
    fn encode(&self, e: &EntryFields, body: Option<&[u8]>) -> Result<Vec<u8>, FieldsMismatch> {
        let EntryFields::P25Plan {
            base_hz,
            spacing_hz,
            tx_offset_hz,
            bw_hz,
            tdma,
            slots,
        } = e
        else {
            return Err(mismatch("p25_plan", e));
        };
        let mut v = grow(body, 18);
        put32(&mut v, 0, *base_hz);
        put32(&mut v, 4, *spacing_hz);
        put32(&mut v, 8, *tx_offset_hz as u32);
        put32(&mut v, 12, *bw_hz);
        v[16] = u8::from(*tdma);
        v[17] = if *tdma { *slots } else { 0 };
        Ok(v)
    }
}

static CLASSES: [EntryClass; 3] = [
    EntryClass {
        cls: 1,
        name: "sites",
        group: true,
        control: false,
        codec: &Site,
    },
    EntryClass {
        cls: 0,
        name: "control",
        group: true,
        control: true,
        codec: &Control,
    },
    EntryClass {
        cls: 2,
        name: "plan",
        group: true,
        control: false,
        codec: &Plan,
    },
];

pub struct P25System;

impl SystemType for P25System {
    fn id(&self) -> u8 {
        3
    }
    fn id_len(&self) -> u8 {
        5
    }
    fn default_tx(&self) -> bool {
        false
    }
    fn new_fields(&self) -> SysFields {
        SysFields::P25 {
            wacn: None,
            sysid: None,
            cc_nac: None,
            skip_enc: false,
            plan_only: false,
            no_reg: false,
            hold_s: 0,
            roam_dbm: 0,
        }
    }
    fn decode(&self, b: &[u8]) -> SysFields {
        let w = if b.len() >= 3 { u24(b, 0) } else { 0 };
        let s = u16(b, 3);
        let n = nac_field(u16(b, 5), NAC_ANY);
        let f = u8(b, 7);
        SysFields::P25 {
            wacn: (w != WACN_ANY).then_some(w & 0xF_FFFF),
            sysid: (s != SYSID_ANY).then_some(s & 0x0FFF),
            cc_nac: (n != NAC_ANY).then_some(n),
            skip_enc: f & 1 != 0,
            plan_only: f & 2 != 0,
            no_reg: f & 4 != 0,
            hold_s: u8(b, 8),
            roam_dbm: s8(b, 9),
        }
    }
    fn encode(&self, f: &SysFields, prev: Option<&[u8]>) -> Result<Vec<u8>, FieldsMismatch> {
        let SysFields::P25 {
            wacn,
            sysid,
            cc_nac,
            skip_enc,
            plan_only,
            no_reg,
            hold_s,
            roam_dbm,
        } = f
        else {
            return Err(FieldsMismatch {
                owner: "system type 3".to_string(),
                got: f.name(),
            });
        };
        let mut v = grow(prev, 10);
        put24(&mut v, 0, wacn.map_or(WACN_ANY, |w| w & 0xF_FFFF));
        put16(&mut v, 3, sysid.map_or(SYSID_ANY, |s| s & 0x0FFF));
        put16(&mut v, 5, cc_nac.map_or(0, |n| NAC_SET | (n & 0x0FFF)));
        v[7] = (v[7] & !7)
            | u8::from(*skip_enc)
            | (u8::from(*plan_only) << 1)
            | (u8::from(*no_reg) << 2);
        v[8] = *hold_s;
        v[9] = *roam_dbm as u8;
        Ok(v)
    }
    fn classes(&self) -> &[EntryClass] {
        &CLASSES
    }
    fn secret(&self) -> Option<&dyn SecretCodec> {
        None
    }
    fn owned_keys(&self, _n: u8) -> Vec<u16> {
        Vec::new()
    }
    fn validate(&self, _f: &SysFields, _own_id: u32, entries: &[EntryRef], out: &mut Vec<Problem>) {
        let sites: Vec<&EntryRef> = entries.iter().filter(|e| e.cls == 1).collect();
        let groups: std::collections::BTreeSet<u8> = sites.iter().map(|e| e.group).collect();
        if groups.len() != sites.len() {
            out.push(Problem::err("entries", "p25_site_twice"));
        }
        let plan: Vec<u8> = entries
            .iter()
            .filter(|e| e.cls == 2)
            .map(|e| e.group)
            .collect();
        if plan.iter().collect::<std::collections::BTreeSet<_>>().len() != plan.len() {
            out.push(Problem::err("entries", "p25_iden_twice"));
        }
        for e in entries.iter().filter(|e| e.cls == 0 && e.control) {
            if !sites.is_empty() && !groups.contains(&e.group) {
                out.push(
                    Problem::warn("entries", "p25_ctl_no_site").with("site", i64::from(e.group)),
                );
            }
        }
    }
}
