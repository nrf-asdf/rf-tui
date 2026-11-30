//! mode_t3.js: kind 1 (DMR Tier III), system type 1 (the 39-byte block, its secret K + PSN) and its entry class 0
//! (the control channel's colour code).
use serde::{Deserialize, Serialize};

use super::bytes::{grow, put16, put32, s8, u8, u16, u32};
use super::{
    EntryClass, EntryCodec, EntryFields, EntryRef, FieldsMismatch, KindCodec, KindFlags, Params,
    ParamsMismatch, Problem, Secret, SecretCodec, SysFields, SystemType,
};
use crate::records::Channel;

pub const T3_BLOCK: usize = 39;
pub const T3_SITES: usize = 8;
pub const T3_LCN: u16 = 4094;
pub const T3_CTRL: usize = 4;
/// The highest DMR ID a key may hold (JS `ID_MAX`, CODEPLUG_DMR_ID_MAX).
pub const ID_MAX: u32 = 16_776_415;

/// The network model's NET bits: tiny, small, large, huge.
const NET_BITS: [u32; 4] = [9, 7, 4, 2];

/// JS `netMax(model)`.
pub fn net_max(model: u8) -> u16 {
    ((1u32 << NET_BITS[usize::from(model & 3)]) - 1) as u16
}

/// JS `siteMax(model)`.
pub fn site_max(model: u8) -> u16 {
    ((1u32 << (12 - NET_BITS[usize::from(model & 3)])) - 1) as u16
}

/// The category, "a" or "b" in the JS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum T3Category {
    A,
    B,
}

/// The options word (bytes 5-6): the bits the editor knows. Others are kept as stored.
const OPT_ALL_CALLS: u16 = 0x0002;
const OPT_EMERGENCY_ANY: u16 = 0x0004;
const OPT_FOLLOW_ALL: u16 = 0x0008;
const OPT_LEARN_SYSTEM: u16 = 0x0010;
const OPT_PRIVATE_CALLS: u16 = 0x0020;
const OPT_REGISTER_TALKGROUPS: u16 = 0x0040;
const OPT_ACCEPT_ALS: u16 = 0x0080;
const OPT_ACCEPT_KILL: u16 = 0x0100;
const OPT_NO_ROAMING: u16 = 0x0200;
const OPT_ACCEPT_STUN: u16 = 0x0400;
const OPT_IP_GATEWAY: u16 = 0x1000;
const OPT_MASK: u16 = OPT_ALL_CALLS
    | OPT_EMERGENCY_ANY
    | OPT_FOLLOW_ALL
    | OPT_LEARN_SYSTEM
    | OPT_PRIVATE_CALLS
    | OPT_REGISTER_TALKGROUPS
    | OPT_ACCEPT_ALS
    | OPT_ACCEPT_KILL
    | OPT_NO_ROAMING
    | OPT_ACCEPT_STUN
    | OPT_IP_GATEWAY;

/// JS `t3System.identity`: "tiny · NET 3 · A".
pub fn identity(f: &SysFields) -> String {
    let SysFields::T3 {
        model,
        net,
        category,
        ..
    } = f
    else {
        return String::new();
    };
    let name = ["tiny", "small", "large", "huge"]
        .get(usize::from(*model))
        .copied()
        .unwrap_or("undefined");
    let cat = match category {
        T3Category::A => 'A',
        T3Category::B => 'B',
    };
    format!("{name} \u{b7} NET {net} \u{b7} {cat}")
}

/// The ownId check of JS `validate` (`s.ownId > ID_MAX`). The `SystemType::validate` signature carries no system
/// header, so the validator (Task 7) calls this with the header's `ownId`.
pub fn own_id_range(own_id: u32, out: &mut Vec<Problem>) {
    if own_id > ID_MAX {
        out.push(
            Problem::err("ownId", "range")
                .with("min", 0)
                .with("max", i64::from(ID_MAX)),
        );
    }
}

pub struct T3;

impl KindCodec for T3 {
    fn id(&self) -> u8 {
        1
    }
    fn system_type(&self) -> Option<u8> {
        Some(1)
    }
    /// The record holds the system's first control channel.
    fn own_freqs(&self) -> bool {
        false
    }
    /// A site grants every transmission.
    fn default_tx(&self) -> bool {
        true
    }
    fn flags(&self) -> KindFlags {
        KindFlags { no_fallback: 0x10 }
    }
    fn record_fields(&self) -> &'static [&'static str] {
        &["contact", "rxList", "acceptBadCrc"]
    }
    fn new_params(&self) -> Params {
        Params::T3 {}
    }
    fn decode(&self, _b: &[u8]) -> Params {
        Params::T3 {}
    }
    /// JS `prev ?? []`: the block is never touched.
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        let Params::T3 {} = p else {
            return Err(ParamsMismatch::new(1, p));
        };
        Ok(prev.unwrap_or(&[]).to_vec())
    }
    fn validate(&self, _ch: &Channel, _p: &Params, _out: &mut Vec<Problem>) {}
}

// --- system type 1 ---

pub struct T3System;

impl SystemType for T3System {
    fn id(&self) -> u8 {
        1
    }
    fn id_len(&self) -> u8 {
        4
    }
    fn default_tx(&self) -> bool {
        true
    }
    fn new_fields(&self) -> SysFields {
        SysFields::T3 {
            model: 0,
            net: 0,
            category: T3Category::A,
            color_code: 1,
            all_calls: false,
            emergency_any: false,
            follow_all: false,
            learn_system: false,
            private_calls: true,
            register_talkgroups: false,
            accept_als: false,
            accept_kill: false,
            no_roaming: false,
            accept_stun: false,
            ip_gateway: false,
            fallback_hold: 0,
            plan_base_hz: 0,
            plan_first_lcn: 0,
            plan_sep: 0,
            plan_tx_low: false,
            plan_no_learn: false,
            plan_split_hz: 0,
            leave_dbm: 0,
            power_save: 0,
            sites: Vec::new(),
        }
    }
    fn decode(&self, v: &[u8]) -> SysFields {
        let opts = u16(v, 5);
        let n = usize::from(u8(v, 22)).min(T3_SITES);
        SysFields::T3 {
            model: u8(v, 0) & 3,
            net: u16(v, 1),
            category: if u8(v, 3) == 2 {
                T3Category::B
            } else {
                T3Category::A
            },
            color_code: u8(v, 4) & 0x0F,
            all_calls: opts & OPT_ALL_CALLS != 0,
            emergency_any: opts & OPT_EMERGENCY_ANY != 0,
            follow_all: opts & OPT_FOLLOW_ALL != 0,
            learn_system: opts & OPT_LEARN_SYSTEM != 0,
            private_calls: opts & OPT_PRIVATE_CALLS != 0,
            register_talkgroups: opts & OPT_REGISTER_TALKGROUPS != 0,
            accept_als: opts & OPT_ACCEPT_ALS != 0,
            accept_kill: opts & OPT_ACCEPT_KILL != 0,
            no_roaming: opts & OPT_NO_ROAMING != 0,
            accept_stun: opts & OPT_ACCEPT_STUN != 0,
            ip_gateway: opts & OPT_IP_GATEWAY != 0,
            fallback_hold: u8(v, 7),
            plan_base_hz: u32(v, 8),
            plan_first_lcn: u16(v, 12),
            plan_sep: u8(v, 14) & 7,
            plan_tx_low: u8(v, 15) & 1 != 0,
            plan_no_learn: u8(v, 15) & 2 != 0,
            plan_split_hz: u32(v, 16),
            leave_dbm: s8(v, 20),
            power_save: if u8(v, 21) <= 7 { u8(v, 21) } else { 0 },
            sites: (0..n).map(|i| u16(v, 23 + 2 * i)).collect(),
        }
    }
    fn encode(&self, f: &SysFields, prev: Option<&[u8]>) -> Result<Vec<u8>, FieldsMismatch> {
        let SysFields::T3 {
            model,
            net,
            category,
            color_code,
            all_calls,
            emergency_any,
            follow_all,
            learn_system,
            private_calls,
            register_talkgroups,
            accept_als,
            accept_kill,
            no_roaming,
            accept_stun,
            ip_gateway,
            fallback_hold,
            plan_base_hz,
            plan_first_lcn,
            plan_sep,
            plan_tx_low,
            plan_no_learn,
            plan_split_hz,
            leave_dbm,
            power_save,
            sites,
        } = f
        else {
            return Err(FieldsMismatch {
                owner: "system type 1".to_string(),
                got: f.name(),
            });
        };
        let mut v = grow(prev, T3_BLOCK);
        v[0] = (v[0] & !3) | (*model & 3);
        put16(&mut v, 1, *net);
        v[3] = match category {
            T3Category::B => 2,
            T3Category::A => 1,
        };
        v[4] = *color_code & 0x0F;
        let bit = |on: bool, b: u16| if on { b } else { 0 };
        let opts = bit(*all_calls, OPT_ALL_CALLS)
            | bit(*emergency_any, OPT_EMERGENCY_ANY)
            | bit(*follow_all, OPT_FOLLOW_ALL)
            | bit(*learn_system, OPT_LEARN_SYSTEM)
            | bit(*private_calls, OPT_PRIVATE_CALLS)
            | bit(*register_talkgroups, OPT_REGISTER_TALKGROUPS)
            | bit(*accept_als, OPT_ACCEPT_ALS)
            | bit(*accept_kill, OPT_ACCEPT_KILL)
            | bit(*no_roaming, OPT_NO_ROAMING)
            | bit(*accept_stun, OPT_ACCEPT_STUN)
            | bit(*ip_gateway, OPT_IP_GATEWAY);
        let kept = u16(&v, 5) & !OPT_MASK;
        put16(&mut v, 5, kept | opts);
        v[7] = *fallback_hold;
        put32(&mut v, 8, *plan_base_hz);
        put16(&mut v, 12, *plan_first_lcn);
        v[14] = *plan_sep & 7;
        v[15] = (v[15] & !3) | u8::from(*plan_tx_low) | (u8::from(*plan_no_learn) << 1);
        put32(&mut v, 16, *plan_split_hz);
        v[20] = *leave_dbm as u8;
        v[21] = *power_save & 7;
        let sites = &sites[..sites.len().min(T3_SITES)];
        v[22] = sites.len() as u8;
        v[23..39].fill(0);

        for (i, s) in sites.iter().enumerate() {
            put16(&mut v, 23 + 2 * i, *s);
        }
        Ok(v)
    }
    fn classes(&self) -> &[EntryClass] {
        &CLASSES
    }
    fn secret(&self) -> Option<&dyn SecretCodec> {
        Some(&T3Secret)
    }
    fn owned_keys(&self, n: u8) -> Vec<u16> {
        vec![0x0800 + u16::from(n), 0x0900 + u16::from(n)]
    }
    fn validate(&self, f: &SysFields, entries: &[EntryRef], out: &mut Vec<Problem>) {
        // ownId (> ID_MAX) is the header's: see `own_id_range`
        let SysFields::T3 {
            model, net, sites, ..
        } = f
        else {
            return;
        };
        if *net > net_max(*model) {
            out.push(Problem::err("net", "t3_net_range").with("max", i64::from(net_max(*model))));
        }
        if sites.len() > T3_SITES {
            out.push(
                Problem::err("sites", "too_many")
                    .with("max", T3_SITES as i64)
                    .with("count", sites.len() as i64),
            );
        }
        if sites.iter().any(|x| *x > site_max(*model)) {
            out.push(
                Problem::err("sites", "range")
                    .with("min", 0)
                    .with("max", i64::from(site_max(*model))),
            );
        }
        if entries.iter().filter(|e| e.control).count() > T3_CTRL {
            out.push(Problem::warn("entries", "t3_ctrl_extra").with("max", T3_CTRL as i64));
        }
    }
}

// --- entry class 0 ---

struct Channels;

impl EntryCodec for Channels {
    fn decode(&self, body: &[u8]) -> EntryFields {
        EntryFields::T3Channel {
            cc: (u8(body, 10) != 0xFF && body.len() >= 11).then(|| u8(body, 10) & 0x0F),
        }
    }
    fn encode(&self, e: &EntryFields, body: Option<&[u8]>) -> Result<Vec<u8>, FieldsMismatch> {
        let EntryFields::T3Channel { cc } = e else {
            return Err(FieldsMismatch {
                owner: "t3_channel".to_string(),
                got: e.name(),
            });
        };
        let mut v = grow(body, 11);
        v[10] = cc.map_or(0xFF, |c| c & 0x0F);
        Ok(v)
    }
}

static CLASSES: [EntryClass; 1] = [EntryClass {
    cls: 0,
    name: "channels",
    group: false,
    control: true,
    codec: &Channels,
}];

// --- the secret (key 0x0300 + n): K, 16 octets, then the PSN (3, most significant first; 0 = none) ---

struct T3Secret;

/// JS `unhex` as `validKey` uses it: whitespace, `:` and `-` dropped, then exactly 32 hex digits.
fn key_from_text(t: &str) -> Option<[u8; 16]> {
    let s: Vec<u8> = t
        .chars()
        .filter(|c| !(super::bytes::is_js_space(*c) || *c == ':' || *c == '-'))
        .map(|c| {
            if c.is_ascii_hexdigit() {
                Some(c as u8)
            } else {
                None
            }
        })
        .collect::<Option<_>>()?;
    if s.len() != 32 {
        return None;
    }
    let nib = |c: u8| (c as char).to_digit(16).unwrap() as u8;
    let mut k = [0u8; 16];
    for (i, b) in k.iter_mut().enumerate() {
        *b = nib(s[2 * i]) << 4 | nib(s[2 * i + 1]);
    }
    Some(k)
}

impl SecretCodec for T3Secret {
    fn decode(&self, v: &[u8]) -> Option<Secret> {
        if v.len() < 16 {
            return None;
        }
        let key: [u8; 16] = v[..16].try_into().ok()?;
        let psn = if v.len() >= 19 {
            u32::from(v[16]) << 16 | u32::from(v[17]) << 8 | u32::from(v[18])
        } else {
            0
        };
        Secret::new(key, psn)
    }
    fn encode(&self, s: &Secret, prev: Option<&[u8]>) -> Vec<u8> {
        // no PSN: 16 octets, nothing after the key
        let mut v = if s.psn() != 0 {
            grow(prev.filter(|p| p.len() >= 19), 19)
        } else {
            vec![0u8; 16]
        };
        v[..16].copy_from_slice(s.expose_key());
        if s.psn() != 0 {
            v[16..19].copy_from_slice(&s.psn().to_be_bytes()[1..]);
        }
        v
    }
    fn valid(&self, key_text: &str, psn: i64) -> bool {
        key_from_text(key_text).is_some() && (0..=0xFF_FFFF).contains(&psn)
    }
    fn parse(&self, key_text: &str, psn: u32) -> Option<Secret> {
        Secret::new(key_from_text(key_text)?, psn)
    }
}
