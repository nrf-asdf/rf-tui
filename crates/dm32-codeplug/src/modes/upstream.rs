//! Upstream RadioFoundry's own kinds and system types (site/static/js/codeplug at dd35ee19e: mode_p25.js, mode_nxdn.js,
//! mode_aes.js; mode_ysf.js at 7cdaf075c): kind 2 and 3 with no crypto bytes, kind 4 with the cipher byte and an
//! optional type-4 system, kind 5 DMR AES-256, kind 103 YSF, and system types 4 (NXDN) and 5 (DMR AES) with their
//! per-system traffic keys (channelmodes.js `trafficKeys`, key family 0x1900).
//!
//! The fork's kinds of the same ids are in `p25.rs` and `nxdn.rs` (kind 5 is the fork's AM, `am.rs`).

use super::bytes::{grow, put16, u8, u16};
use super::p25::{NAC_ANY, NAC_DEFAULT, NAC_REPEAT_ANY, tg_range};
use super::{
    EntryClass, EntryRef, FieldsMismatch, KindCodec, KindCtx, KindFlags, Params, ParamsMismatch,
    Problem, SecretCodec, SysFields, SystemType,
};
use crate::records::Channel;
use crate::systems::{TrafficKey, TrafficSecret};

// --- kind 2, conventional P25: bytes 0-4 only ---

const NAC_SET: u16 = 0x8000;

fn nac_field(f: u16, dflt: u16) -> u16 {
    if f & NAC_SET != 0 && f & 0x7000 == 0 {
        f & 0x0FFF
    } else {
        dflt
    }
}

fn nac_out(v: u16, dflt: u16) -> u16 {
    if v == dflt { 0 } else { NAC_SET | (v & 0x0FFF) }
}

fn tx_nac_default(rx: u16) -> u16 {
    if rx == NAC_ANY { NAC_DEFAULT } else { rx }
}

/// mode_p25.js `p25Kind` at dd35ee19e: squelch and the two NACs (5 bytes); no encryption fields.
pub struct UpstreamP25;

impl KindCodec for UpstreamP25 {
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
        Params::UpstreamP25 {
            squelch: 0,
            rx_nac: NAC_DEFAULT,
            tx_nac: NAC_DEFAULT,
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
        Params::UpstreamP25 {
            squelch: u8::from(sq == 1),
            rx_nac: rx,
            tx_nac: tx,
        }
    }
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        let Params::UpstreamP25 {
            squelch,
            rx_nac,
            tx_nac,
        } = p
        else {
            return Err(ParamsMismatch::new(2, p));
        };
        let mut v = grow(prev, 5);
        v[0] = (v[0] & !3) | u8::from(*squelch == 1);
        put16(&mut v, 1, nac_out(*rx_nac, NAC_DEFAULT));
        put16(&mut v, 3, nac_out(*tx_nac, tx_nac_default(*rx_nac)));
        Ok(v)
    }
    fn validate(&self, _ch: &Channel, p: &Params, ctx: &KindCtx, out: &mut Vec<Problem>) {
        tg_range(ctx.contact, out);
        if let Params::UpstreamP25 { rx_nac, tx_nac, .. } = p {
            if *rx_nac == NAC_REPEAT_ANY {
                out.push(Problem::err("rxNac", "p25_nac_repeat"));
            }
            if *tx_nac == NAC_ANY || *tx_nac == NAC_REPEAT_ANY {
                out.push(Problem::err("txNac", "p25_nac_any_tx"));
            }
        }
    }
}

// --- kind 3, trunked P25: byte 0 bit 0 only ---

/// mode_p25.js `p25TrunkKind` at dd35ee19e: follow every grant; no receive key.
pub struct UpstreamP25Trunk;

impl KindCodec for UpstreamP25Trunk {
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
    fn flags(&self) -> KindFlags {
        KindFlags { no_fallback: 0x10 }
    }
    fn record_fields(&self) -> &'static [&'static str] {
        &["contact", "rxList", "acceptBadCrc"]
    }
    fn new_params(&self) -> Params {
        Params::UpstreamP25t { follow_all: false }
    }
    fn decode(&self, b: &[u8]) -> Params {
        Params::UpstreamP25t {
            follow_all: u8(b, 0) & 1 != 0,
        }
    }
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        let Params::UpstreamP25t { follow_all } = p else {
            return Err(ParamsMismatch::new(3, p));
        };
        let mut v = grow(prev, 1);
        v[0] = (v[0] & !1) | u8::from(*follow_all);
        Ok(v)
    }
    fn validate(&self, _ch: &Channel, _p: &Params, ctx: &KindCtx, out: &mut Vec<Problem>) {
        tg_range(ctx.contact, out);
    }
}

// --- kind 4, conventional NXDN: the cipher byte and the system's key ---

pub const RAN_MAX: u8 = 63;
const TX_RAN_SET: u8 = 0x80;
pub const TX_RAN_DEFAULT: u8 = 1;
const RATE_4800: u8 = 0x04;
/// Byte 3's cipher: 1 is the NXDN scrambler (0 clear; anything else refuses PTT on the radio).
const SCRAMBLER: u8 = 1;
const SEED_MAX: u32 = 32767;
pub const UNIT_MAX: u32 = 65519;

fn tx_default(rx: u8) -> u8 {
    if rx != 0 { rx } else { TX_RAN_DEFAULT }
}

/// mode_nxdn.js `nxdnKind` at dd35ee19e: rate, squelch and RANs (3 bytes), plus the scrambler key ID the channel
/// transmits with (5 bytes) when it has one; an optional type-4 system holds the keys.
pub struct UpstreamNxdn;

impl KindCodec for UpstreamNxdn {
    fn id(&self) -> u8 {
        4
    }
    fn system_type(&self) -> Option<u8> {
        Some(4)
    }
    fn optional_system(&self) -> bool {
        true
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
        Params::UpstreamNxdn {
            rate9600: true,
            squelch: 0,
            rx_ran: 0,
            tx_ran: TX_RAN_DEFAULT,
            tx_key_id: None,
        }
    }
    fn decode(&self, b: &[u8]) -> Params {
        let f = u8(b, 0);
        let mut rx = u8(b, 1);
        if rx > RAN_MAX {
            rx = 0;
        }
        let t = u8(b, 2);
        Params::UpstreamNxdn {
            rate9600: f & RATE_4800 == 0,
            squelch: u8::from(f & 3 == 1),
            rx_ran: rx,
            tx_ran: if t & 0xC0 == TX_RAN_SET {
                t & RAN_MAX
            } else {
                tx_default(rx)
            },
            tx_key_id: (b.len() >= 5 && u8(b, 3) == SCRAMBLER).then(|| u8(b, 4)),
        }
    }
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        let Params::UpstreamNxdn {
            rate9600,
            squelch,
            rx_ran,
            tx_ran,
            tx_key_id,
        } = p
        else {
            return Err(ParamsMismatch::new(4, p));
        };
        let mut v = grow(prev, if tx_key_id.is_some() { 5 } else { 3 });
        let rx = if *rx_ran <= RAN_MAX { *rx_ran } else { 0 };
        v[0] = (v[0] & !7) | u8::from(*squelch == 1) | if *rate9600 { 0 } else { RATE_4800 };
        v[1] = rx;
        v[2] = if *tx_ran == tx_default(rx) {
            0
        } else {
            TX_RAN_SET | (tx_ran & RAN_MAX)
        };
        if let Some(id) = tx_key_id {
            v[3] = SCRAMBLER;
            v[4] = *id;
        } else if v.len() >= 5 && v[3] == SCRAMBLER {
            v[3..5].fill(0);
        }
        Ok(v)
    }
    fn encrypts_tx(&self, p: &Params) -> bool {
        matches!(
            p,
            Params::UpstreamNxdn {
                tx_key_id: Some(_),
                ..
            }
        )
    }
    fn validate(&self, ch: &Channel, p: &Params, ctx: &KindCtx, out: &mut Vec<Problem>) {
        super::nxdn::target_range(ctx.contact, out);
        if let Params::UpstreamNxdn {
            tx_key_id: Some(id),
            ..
        } = p
            && !ctx
                .system
                .is_some_and(|s| s.traffic_keys().iter().any(|k| k.id == u32::from(*id)))
        {
            out.push(Problem::err("txKeyId", "nxdn_missing_tx_key"));
        }
        if ch.dmr_id_override.is_some_and(|id| id > UNIT_MAX) {
            out.push(Problem::warn("dmrId", "nxdn_unit_range").with("max", UNIT_MAX as i64));
        }
    }
}

// --- kind 5, DMR AES-256 ---

pub const AES_KIND: u8 = 5;
pub const AES_ALG: u8 = 0x25;
pub const AES_KEY_BYTES: usize = 32;

/// mode_aes.js `aesKind`: the block `[0x25, key ID]` (`[0, 0]` for no key); the keys are the type-5 system's.
pub struct Aes;

impl KindCodec for Aes {
    fn id(&self) -> u8 {
        AES_KIND
    }
    fn system_type(&self) -> Option<u8> {
        Some(AES_KIND)
    }
    fn own_freqs(&self) -> bool {
        true
    }
    fn default_tx(&self) -> bool {
        true
    }
    fn record_fields(&self) -> &'static [&'static str] {
        &[
            "contact",
            "rxList",
            "dmrId",
            "colorCode",
            "timeslot",
            "dmo",
            "noBeep",
            "aliasTs1",
            "aliasTs2",
        ]
    }
    fn new_params(&self) -> Params {
        Params::Aes { id: None }
    }
    fn decode(&self, b: &[u8]) -> Params {
        Params::Aes {
            id: (b.len() >= 2 && b[0] == AES_ALG).then(|| b[1]),
        }
    }
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        let Params::Aes { id } = p else {
            return Err(ParamsMismatch::new(AES_KIND, p));
        };
        let mut v = grow(prev, 2);
        v[0] = if id.is_some() { AES_ALG } else { 0 };
        v[1] = id.unwrap_or(0);
        Ok(v)
    }
    fn encrypts_tx(&self, p: &Params) -> bool {
        matches!(p, Params::Aes { id: Some(_) })
    }
    fn validate(&self, _ch: &Channel, p: &Params, ctx: &KindCtx, out: &mut Vec<Problem>) {
        let Params::Aes { id } = p else { return };
        let has = id.is_some_and(|id| {
            ctx.system
                .is_some_and(|s| s.traffic_keys().iter().any(|k| k.id == u32::from(id)))
        });
        if !has {
            out.push(Problem::warn("system", "mode_no_secret"));
        }
    }
}

// --- kind 103, YSF (mode_ysf.js at 7cdaf075c) ---

/// Upstream's YSF kind id (0x67; the fork's YSF is 6).
pub const YSF_KIND: u8 = 103;
/// mode_ysf.js `DGID_MAX`: a DG-ID above it reads, and is written, as 0.
pub const YSF_DGID_MAX: u8 = 99;
const YSF_FLAG_VW: u8 = 0x01;

/// mode_ysf.js `ysfKind`: TX and RX DG-ID and the TX voice (DN, or VW when bit 0 of byte 2 is set); its own
/// frequencies, no system, and nothing to validate on the channel. Its radio-wide record (key 0x0A67, the callsign) is
/// carried untouched: the kind is read-only here.
pub struct UpstreamYsf;

impl KindCodec for UpstreamYsf {
    fn id(&self) -> u8 {
        YSF_KIND
    }
    fn own_freqs(&self) -> bool {
        true
    }
    fn default_tx(&self) -> bool {
        true
    }
    fn new_params(&self) -> Params {
        Params::UpstreamYsf {
            tx_dgid: 0,
            rx_dgid: 0,
            tx_vw: false,
        }
    }
    fn decode(&self, b: &[u8]) -> Params {
        let dgid = |v: u8| if v <= YSF_DGID_MAX { v } else { 0 };
        Params::UpstreamYsf {
            tx_dgid: dgid(u8(b, 0)),
            rx_dgid: dgid(u8(b, 1)),
            tx_vw: u8(b, 2) & YSF_FLAG_VW != 0,
        }
    }
    fn encode(&self, p: &Params, prev: Option<&[u8]>) -> Result<Vec<u8>, ParamsMismatch> {
        let Params::UpstreamYsf {
            tx_dgid,
            rx_dgid,
            tx_vw,
        } = p
        else {
            return Err(ParamsMismatch::new(YSF_KIND, p));
        };
        let dgid = |v: u8| if v <= YSF_DGID_MAX { v } else { 0 };
        let mut v = grow(prev, 3);
        v[0] = dgid(*tx_dgid);
        v[1] = dgid(*rx_dgid);
        v[2] = if *tx_vw { YSF_FLAG_VW } else { 0 };
        Ok(v)
    }
    fn validate(&self, _ch: &Channel, _p: &Params, _ctx: &KindCtx, _out: &mut Vec<Problem>) {}
}

// --- traffic keys (channelmodes.js `traffic` modules) ---

/// A system type's traffic-key record codec (JS `module.traffic`): records `[system, alg, ...]` at 0x1900 + slot.
pub trait TrafficCodec: Sync {
    /// The most keys a system of the type holds (JS `traffic.max`).
    fn max(&self) -> usize;
    /// The key a record holds, `None` when it is not one of the type's (`slot` is left `None`).
    fn decode(&self, v: &[u8]) -> Option<TrafficKey>;
    /// The record for system index `system` (number - 1); `Err` with JS's message when the key cannot be written.
    fn encode(&self, system: u8, k: &TrafficKey) -> Result<Vec<u8>, &'static str>;
}

/// mode_nxdn.js `nxdnSystem.traffic`: `[sys, 1, id u16, flags, seed u16]`, IDs 0-63, seeds 1-32767.
pub struct NxdnTraffic;

impl TrafficCodec for NxdnTraffic {
    fn max(&self) -> usize {
        64
    }
    fn decode(&self, v: &[u8]) -> Option<TrafficKey> {
        if v.len() != 7 || v[1] != SCRAMBLER {
            return None;
        }
        let (id, seed) = (u16(v, 2), u32::from(u16(v, 5)));
        (id <= u16::from(RAN_MAX) && (1..=SEED_MAX).contains(&seed))
            .then(|| TrafficKey::new(u32::from(id), v[4], TrafficSecret::Seed(seed)))
    }
    fn encode(&self, system: u8, k: &TrafficKey) -> Result<Vec<u8>, &'static str> {
        let seed = match k.secret() {
            TrafficSecret::Seed(s) => *s,
            _ => return Err("Invalid NXDN traffic key"),
        };
        let mut v = vec![system, SCRAMBLER, 0, 0, k.flags, 0, 0];
        put16(&mut v, 2, k.id as u16);
        put16(&mut v, 5, seed as u16);
        Ok(v)
    }
}

/// mode_aes.js `aesSystem.traffic`: `[sys, 0x25, id, 0, flags, 32 key bytes]`, IDs 0-255.
pub struct AesTraffic;

const AES_RECORD_LEN: usize = 5 + AES_KEY_BYTES;

/// modebytes.js `unhex`: hex text with whitespace, `:` and `-` allowed; `None` unless whole octets.
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let t: String = s
        .chars()
        .filter(|c| !(c.is_whitespace() || *c == ':' || *c == '-'))
        .collect();
    if !t.len().is_multiple_of(2) || !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..t.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&t[i..i + 2], 16).ok())
        .collect()
}

/// modebytes.js `hex`: upper case.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

impl TrafficCodec for AesTraffic {
    fn max(&self) -> usize {
        256
    }
    fn decode(&self, v: &[u8]) -> Option<TrafficKey> {
        if v.len() != AES_RECORD_LEN || v[1] != AES_ALG || v[3] != 0 {
            return None;
        }
        Some(TrafficKey::new(
            u32::from(v[2]),
            v[4],
            TrafficSecret::Key(hex(&v[5..])),
        ))
    }
    fn encode(&self, system: u8, k: &TrafficKey) -> Result<Vec<u8>, &'static str> {
        let bytes = match k.secret() {
            TrafficSecret::Key(h) => unhex(h),
            _ => None,
        };
        let Some(bytes) = bytes.filter(|b| b.len() == AES_KEY_BYTES && k.id <= 255) else {
            return Err("Invalid AES traffic key");
        };
        let mut v = vec![system, AES_ALG, k.id as u8, 0, k.flags];
        v.extend_from_slice(&bytes);
        Ok(v)
    }
}

// --- system types 4 and 5 ---

/// mode_nxdn.js `nxdnSystem`: no block, no identity, its own ID (a unit ID up to 65519) overrides the radio-wide one.
pub struct NxdnSystem;

impl SystemType for NxdnSystem {
    fn id(&self) -> u8 {
        4
    }
    fn id_len(&self) -> u8 {
        0
    }
    fn default_tx(&self) -> bool {
        true
    }
    fn own_id_max(&self) -> Option<u32> {
        Some(UNIT_MAX)
    }
    fn new_fields(&self) -> SysFields {
        SysFields::Nxdn {}
    }
    fn decode(&self, _b: &[u8]) -> SysFields {
        SysFields::Nxdn {}
    }
    fn encode(&self, f: &SysFields, prev: Option<&[u8]>) -> Result<Vec<u8>, FieldsMismatch> {
        match f {
            SysFields::Nxdn {} => Ok(grow(prev, 0)),
            other => Err(FieldsMismatch {
                owner: "system type 4".into(),
                got: other.name(),
            }),
        }
    }
    fn classes(&self) -> &[EntryClass] {
        &[]
    }
    fn secret(&self) -> Option<&dyn SecretCodec> {
        None
    }
    fn owned_keys(&self, _n: u8) -> Vec<u16> {
        Vec::new()
    }
    fn traffic(&self) -> Option<&dyn TrafficCodec> {
        Some(&NxdnTraffic)
    }
    fn validate(&self, _f: &SysFields, _own_id: u32, _e: &[EntryRef], _out: &mut Vec<Problem>) {}
}

/// mode_aes.js `aesSystem`: the block is the network byte (the identity, 1 octet).
pub struct AesSystem;

impl SystemType for AesSystem {
    fn id(&self) -> u8 {
        AES_KIND
    }
    fn id_len(&self) -> u8 {
        1
    }
    fn default_tx(&self) -> bool {
        true
    }
    fn new_fields(&self) -> SysFields {
        SysFields::Aes { network: 1 }
    }
    fn decode(&self, b: &[u8]) -> SysFields {
        SysFields::Aes {
            network: b.first().copied().unwrap_or(1),
        }
    }
    fn encode(&self, f: &SysFields, prev: Option<&[u8]>) -> Result<Vec<u8>, FieldsMismatch> {
        let SysFields::Aes { network } = f else {
            return Err(FieldsMismatch {
                owner: "system type 5".into(),
                got: f.name(),
            });
        };
        let mut v = grow(prev, 1);
        v[0] = *network;
        Ok(v)
    }
    fn classes(&self) -> &[EntryClass] {
        &[]
    }
    fn secret(&self) -> Option<&dyn SecretCodec> {
        None
    }
    fn owned_keys(&self, _n: u8) -> Vec<u16> {
        Vec::new()
    }
    fn traffic(&self) -> Option<&dyn TrafficCodec> {
        Some(&AesTraffic)
    }
    fn validate(&self, _f: &SysFields, _own_id: u32, _e: &[EntryRef], _out: &mut Vec<Problem>) {}
}

/// mode_p25.js `noTx` at dd35ee19e: WACN 0xBEE00-0xBEEFF or system ID 0x00A, which the radio never transmits on.
pub fn p25_no_tx(f: &SysFields) -> bool {
    match f {
        SysFields::P25 { wacn, sysid, .. } => {
            wacn.is_some_and(|w| w & 0xF_FF00 == 0xB_EE00) || *sysid == Some(0x00A)
        }
        _ => false,
    }
}
