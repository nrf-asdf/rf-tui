//! Systems, their entries and secrets, and the kinds' radio-wide settings, in the settings area
//! (channelmodes.js `decodeModes` :110-162, `encodeSystem` :223-243, `encodeEntry` :245-271 and the
//! systems, secrets, entries and settings parts of `modeEntries` :275-339, :369-378).
//!
//! A record left as it was keeps its bytes: a system block whose decoded fields equal the model's,
//! an entry whose decoded value equals the model's, a secret or a kind's settings record that
//! decodes the same. A system of a type this crate does not know is passed through as stored.
//!
//! A secret (a T3 K and PSN, or the raw secret record of any other type) lives on its system, as
//! JS `s.secret` does: it goes wherever the system goes (deleted, renumbered, reordered), a new
//! system has none, and it never reaches serde or `Debug`.
//!
//! So do the records a system's type owns beyond those (a T3 system's short data poll setting at 0x0800 + n and its
//! supplementary data at 0x0900 + n, read by the firmware at the system's own number: dmr-trunking-codeplug.md 5):
//! they are read onto the system and written at the number it is written at, so a renumbered system keeps them, two
//! systems that swap numbers swap them, and a new system at a removed one's number has none. Upstream RadioFoundry's
//! editor does the same since aa447f57 (PR #1998), but its oracle has no T3 renumber case, so no golden pins that.
//! The fork web app ([web_app] in UPSTREAM.lock, whose goldens conformance/regen.sh makes) still leaves them at the
//! number they were read at: a deviation from it (`OWNED_RECORDS_MOVE` in tests/systems.rs).

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::family::Family;
use crate::fields::{name_decode, name_encode};
use crate::kv::get_value;
use crate::modes::bytes::{u16, u32};
use crate::modes::{
    EntryFields, FieldsMismatch, M17Settings, NxdnSettings, P25Settings, Secret, SysFields,
    YsfSettings, system_type,
};
use crate::records::Channel;
use crate::tags::name_check;

/// channelmodes.js `MODE_KEY` and `MODE_LIMITS`.
pub const SYSTEM_KEY: u16 = 0x0100;
pub const ENTRY_KEY: u16 = 0x0200;
pub const SECRET_KEY: u16 = 0x0300;
pub const MAX_SYSTEMS: u8 = 255;
pub const MAX_ENTRIES: usize = 256;
/// Upstream's traffic-key family (channelmodes.js `MODE_KEY.traffic`, `MODE_LIMITS.traffic`).
pub const TRAFFIC_KEY: u16 = 0x1900;
pub const MAX_TRAFFIC: u16 = 1024;
/// The system header's flag bits (JS `SYS`).
pub const SYS_NEEDS_KEY: u8 = 0x01;
pub const SYS_TX: u8 = 0x02;
/// JS `SHARE`.
pub const SHARE_OFF: u8 = 0;
pub const SHARE_IDENTITY: u8 = 1;
pub const SHARE_WHOLE: u8 = 2;
const SYS_HDR: usize = 28;
const ENTRY_HDR: usize = 4;

/// A fallback reference as decoded (channelmodes.js `fallbackRef`): the channel it names, found
/// with a matching name check, or a number as read (no such channel, or the name no longer
/// matches). `Channel(n)` follows its channel as a JS object reference does: `Codeplug::renumber`
/// and `assign_numbers` remap it, `remove_channel` clears it; `Number(n)` never moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackRef {
    /// A channel of the model, by number; the stored check is recomputed from its name on write.
    Channel(u16),
    /// A number as read; the stored check is kept while the number is the one stored.
    Number(u16),
}

/// An entry's channel words, class 0 only (JS `chan`, `rxHz`, `txHz`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct EntryFreq {
    pub chan: u16,
    pub rx_hz: u32,
    pub tx_hz: u32,
}

/// A system entry (7.2). `freq` is `Some` exactly when decode read class 0; `fields` is `Some`
/// for a class the system's type knows. `raw` is the record as read (`None` for a new entry): an
/// entry that still decodes to the same value is written back as `raw`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub cls: u8,
    pub group: u8,
    pub control: bool,
    /// The flags byte without the control bit (JS `flags & ~1`).
    pub flags: u8,
    pub freq: Option<EntryFreq>,
    pub fields: Option<EntryFields>,
    #[serde(skip)]
    pub raw: Option<Vec<u8>>,
}

impl Entry {
    /// JS `sameValue(entryFields(a), entryFields(b))`: every field but `raw`.
    fn same_value(&self, o: &Entry) -> bool {
        self.cls == o.cls
            && self.group == o.group
            && self.control == o.control
            && self.flags == o.flags
            && self.freq == o.freq
            && self.fields == o.fields
    }
}

/// A system (7.1): its header, its type's block and its entries. `fields` is `None` for a type
/// this crate does not know; such a system is written back as found (`raw_header` +
/// `raw_block` when nothing is stored at its key).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct System {
    /// 1..=255 (key 0x0100 + number - 1); 0 takes the lowest free number on encode. Sealed: read it with
    /// [`System::number`]; it changes only through the model's safe API (`add_system`, `renumber`,
    /// `assign_numbers`, `remove_system`).
    pub(crate) number: u8,
    pub type_id: u8,
    /// The header's flag byte as read: bit 0 needs-key, bit 1 transmit, the rest kept.
    pub flags: u8,
    pub sharing: u8,
    pub own_id: u32,
    /// Sealed (a reference to a channel): read it with [`System::fallback`], set it with
    /// `Codeplug::set_system_fallback`, which checks the channel is there.
    pub(crate) fallback: Option<FallbackRef>,
    pub name: String,
    pub fields: Option<SysFields>,
    pub entries: Vec<Entry>,
    /// The header and type block as stored, for a type this crate does not know (sealed: written back as found).
    #[serde(skip)]
    pub(crate) raw_header: Vec<u8>,
    #[serde(skip)]
    pub(crate) raw_block: Vec<u8>,
    /// JS `s.secret`. Private: read and set through the accessors; never serialised.
    #[serde(skip)]
    secret: SecretSlot,
    /// JS `s.trafficKeys` (upstream types 4 and 5): the system's own traffic keys. Private (the keys' bytes are secret):
    /// read them with [`System::traffic_keys`]; never serialised.
    #[serde(skip)]
    traffic_keys: Vec<TrafficKey>,
    /// The records of its type's own family as read, in [`SystemType::owned_keys`] order (`None`: not stored); written
    /// at the number the system is written at. Empty for a new system.
    #[serde(skip)]
    pub(crate) owned: Vec<Option<Vec<u8>>>,
    /// The family whose registry the system's type is read with (the model's).
    #[serde(skip)]
    pub(crate) family: Family,
}

/// A traffic key's secret: an NXDN scrambler seed or an AES key as hex text (JS `seed` / `key`), or none (a redacted
/// model). Its `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub enum TrafficSecret {
    Seed(u32),
    Key(String),
    None,
}

impl std::fmt::Debug for TrafficSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TrafficSecret::Seed(_) => "Seed(<redacted>)",
            TrafficSecret::Key(_) => "Key(<redacted>)",
            TrafficSecret::None => "None",
        })
    }
}

/// One of an upstream system's traffic keys (JS `{slot, id, flags, key | seed}`): the record at 0x1900 + slot. A key
/// with no slot takes the first free one on encode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrafficKey {
    pub(crate) slot: Option<u16>,
    pub id: u32,
    pub flags: u8,
    secret: TrafficSecret,
}

impl TrafficKey {
    pub fn new(id: u32, flags: u8, secret: TrafficSecret) -> TrafficKey {
        TrafficKey {
            slot: None,
            id,
            flags,
            secret,
        }
    }

    /// The settings-area key it was read at (or written at); `None` for a new key.
    pub fn slot(&self) -> Option<u16> {
        self.slot
    }

    /// The secret. Name the call site: it must not reach output, logs or error text.
    pub fn secret(&self) -> &TrafficSecret {
        &self.secret
    }

    pub fn has_secret(&self) -> bool {
        self.secret != TrafficSecret::None
    }

    pub(crate) fn set_secret(&mut self, s: TrafficSecret) {
        self.secret = s;
    }
}

impl System {
    /// channelmodes.js `newSystem`: identity sharing, the type's default transmit and new
    /// fields; `None` for a type this crate does not know.
    pub fn new(type_id: u8, name: &str, f: Family) -> Option<System> {
        let t = system_type(type_id, f)?;
        Some(System {
            number: 0,
            type_id,
            flags: if t.default_tx() { SYS_TX } else { 0 },
            sharing: SHARE_IDENTITY,
            own_id: 0,
            fallback: None,
            name: name.to_string(),
            fields: Some(t.new_fields()),
            entries: Vec::new(),
            raw_header: Vec::new(),
            raw_block: Vec::new(),
            secret: SecretSlot::None,
            traffic_keys: Vec::new(),
            owned: Vec::new(),
            family: f,
        })
    }

    /// JS `s.trafficKeys`: the system's traffic keys (upstream types 4 and 5; empty otherwise).
    pub fn traffic_keys(&self) -> &[TrafficKey] {
        &self.traffic_keys
    }

    /// Add a traffic key (JS `s.trafficKeys.push`); it takes the first free slot on encode.
    pub fn add_traffic_key(&mut self, mut k: TrafficKey) {
        k.slot = None;
        self.traffic_keys.push(k);
    }

    /// Remove the traffic keys of an ID (JS `filter`); how many went.
    pub fn remove_traffic_keys(&mut self, id: u32) -> usize {
        let n = self.traffic_keys.len();
        self.traffic_keys.retain(|k| k.id != id);
        n - self.traffic_keys.len()
    }

    pub(crate) fn traffic_keys_mut(&mut self) -> &mut Vec<TrafficKey> {
        &mut self.traffic_keys
    }

    /// The family the system was made or read for.
    pub fn family(&self) -> Family {
        self.family
    }

    /// Whether the system is read from the image (JS `s.raw` truthy), not made since.
    pub(crate) fn is_stored(&self) -> bool {
        !self.raw_header.is_empty()
    }

    /// The system's number (0: none yet).
    pub fn number(&self) -> u8 {
        self.number
    }

    /// JS `s.fallback`.
    pub fn fallback(&self) -> Option<FallbackRef> {
        self.fallback
    }

    /// The header as stored (a type this crate does not know is written back from it).
    pub fn raw_header(&self) -> &[u8] {
        &self.raw_header
    }

    /// The type's block as stored.
    pub fn raw_block(&self) -> &[u8] {
        &self.raw_block
    }

    /// Whether the system has a secret (a decoded key, or a secret record kept raw).
    pub fn has_secret(&self) -> bool {
        !matches!(self.secret, SecretSlot::None)
    }

    /// The secret. Its bytes must not reach output, logs or error text.
    pub fn secret(&self) -> &SecretSlot {
        &self.secret
    }

    /// Set the secret; `SecretSlot::None` clears it (the record is deleted on encode).
    pub fn set_secret(&mut self, secret: SecretSlot) {
        self.secret = secret;
    }

    pub fn clear_secret(&mut self) {
        self.secret = SecretSlot::None;
    }

    pub fn tx(&self) -> bool {
        self.flags & SYS_TX != 0
    }

    pub fn needs_key(&self) -> bool {
        self.flags & SYS_NEEDS_KEY != 0
    }

    pub fn set_tx(&mut self, on: bool) {
        self.flags = if on {
            self.flags | SYS_TX
        } else {
            self.flags & !SYS_TX
        };
    }

    pub fn set_needs_key(&mut self, on: bool) {
        self.flags = if on {
            self.flags | SYS_NEEDS_KEY
        } else {
            self.flags & !SYS_NEEDS_KEY
        };
    }
}

/// A secret record kept as stored: a type without a secret codec, or a T3 record too short for a
/// key (JS `{raw}`). The bytes are private; `Debug` never shows them.
#[derive(Clone, PartialEq, Eq)]
pub struct RawSecret(Vec<u8>);

impl RawSecret {
    pub fn new(b: Vec<u8>) -> Self {
        Self(b)
    }

    /// The bytes. Name the call site: they must not reach output, logs or error text.
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for RawSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// A system's secret (JS `s.secret`): none, the record kept raw, or the type's decoded key.
/// `Debug` names the variant only.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum SecretSlot {
    #[default]
    None,
    Raw(RawSecret),
    Decoded(Secret),
}

impl std::fmt::Debug for SecretSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SecretSlot::None => "None",
            SecretSlot::Raw(_) => "Raw(<redacted>)",
            SecretSlot::Decoded(_) => "Decoded(<redacted>)",
        })
    }
}

/// The kinds' radio-wide records at 0x0A00 + kind id (JS `m.modeSettings`): P25 2, NXDN 4,
/// YSF 6, M17 7. Each is written only when its decoded value differs; one that encodes to
/// nothing deletes its record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct KindSettings {
    pub p25: P25Settings,
    pub nxdn: NxdnSettings,
    pub ysf: YsfSettings,
    pub m17: M17Settings,
}

/// channelmodes.js `identityKey`: the type and the first `id_len` octets of the block encoded
/// fresh, as `"type:o,o,o"`; two systems with the same are the same system. `None` for a type
/// this crate does not know (or fields that are not the type's).
pub fn identity_key(s: &System) -> Option<String> {
    let t = system_type(s.type_id, s.family)?;
    // upstream: a type with no identity octets (NXDN) has no identity
    if s.family == Family::Upstream && t.id_len() == 0 {
        return None;
    }
    let b = t.encode(s.fields.as_ref()?, None).ok()?;
    let n = (t.id_len() as usize).min(b.len());
    let octets: Vec<String> = b[..n].iter().map(|x| x.to_string()).collect();
    Some(format!("{}:{}", s.type_id, octets.join(",")))
}

// --- decode ---

/// channelmodes.js `decodeSystemRecord`'s guard: long enough, and a type byte that is not 0 or 0xFF.
fn is_system(v: &[u8]) -> bool {
    v.len() >= SYS_HDR && v[0] != 0 && v[0] != 0xFF
}

fn fb_of(v: &[u8]) -> (u16, u16) {
    (u16(v, 8), u16(v, 10))
}

/// modebytes.js `nameCheck` of a name as a channel record stores it.
pub(crate) fn check_of(name: &str, f: Family) -> u16 {
    name_check(&name_encode(name, 16, f).try_into().unwrap())
}

/// channelmodes.js `fallbackRef` against the channels the model decoded.
pub(crate) fn fallback_ref(
    chan: u16,
    check: u16,
    channels: &[&Channel],
    f: Family,
) -> Option<FallbackRef> {
    if chan == 0 {
        return None;
    }
    Some(
        match channels
            .iter()
            .find(|c| c.number == chan)
            .filter(|c| check_of(&c.name, f) == check)
        {
            Some(_) => FallbackRef::Channel(chan),
            None => FallbackRef::Number(chan),
        },
    )
}

fn decode_entry(type_id: u8, v: &[u8], f: Family) -> Entry {
    let cls = v[1];
    let body = &v[ENTRY_HDR..];
    let class = system_type(type_id, f).and_then(|t| t.classes().iter().find(|c| c.cls == cls));
    Entry {
        cls,
        group: v[2],
        control: v[3] & 1 != 0,
        flags: v[3] & !1,
        freq: (cls == 0).then(|| EntryFreq {
            chan: u16(body, 0),
            rx_hz: u32(body, 2),
            tx_hz: u32(body, 6),
        }),
        fields: class.map(|c| c.decode(body)),
        raw: Some(v.to_vec()),
    }
}

/// What `decode_modes` reads.
pub(crate) struct Decoded {
    pub systems: Vec<System>,
    pub orphan_entries: Vec<Vec<u8>>,
    pub kind_settings: KindSettings,
}

/// channelmodes.js `decodeModes`, the systems, entries, secrets and settings part. `entries` is
/// the deduped area (empty unless valid); `channels` the channels the model decoded.
pub(crate) fn decode_modes(
    entries: &[(u16, Vec<u8>)],
    channels: &[&Channel],
    f: Family,
) -> Decoded {
    let mut systems = Vec::new();
    for n in 0..MAX_SYSTEMS {
        let Some(raw) = get_value(entries, SYSTEM_KEY + n as u16).filter(|v| is_system(v)) else {
            continue;
        };
        let t = system_type(raw[0], f);
        let secret = match get_value(entries, SECRET_KEY + n as u16) {
            None => SecretSlot::None,
            Some(sec) => t
                .and_then(|t| t.secret())
                .and_then(|c| c.decode(sec))
                .map_or_else(
                    || SecretSlot::Raw(RawSecret::new(sec.to_vec())),
                    SecretSlot::Decoded,
                ),
        };
        let (chan, check) = fb_of(raw);
        systems.push(System {
            number: n + 1,
            type_id: raw[0],
            flags: raw[1],
            sharing: raw[2],
            own_id: u32(raw, 4),
            fallback: fallback_ref(chan, check, channels, f),
            name: name_decode(&raw[12..SYS_HDR], f),
            fields: t.map(|t| t.decode(&raw[SYS_HDR..])),
            entries: Vec::new(),
            raw_header: raw[..SYS_HDR].to_vec(),
            raw_block: raw[SYS_HDR..].to_vec(),
            secret,
            traffic_keys: Vec::new(),
            owned: t.map_or(Vec::new(), |t| {
                t.owned_keys(n)
                    .into_iter()
                    .map(|k| get_value(entries, k).map(<[u8]>::to_vec))
                    .collect()
            }),
            family: f,
        });
    }
    // upstream: each traffic-key record its owner's type decodes, on that system, in the area's order
    if f == Family::Upstream {
        for (key, v) in entries {
            if !(TRAFFIC_KEY..TRAFFIC_KEY + MAX_TRAFFIC).contains(key) || v.is_empty() {
                continue;
            }
            let Some(s) = systems
                .iter_mut()
                .find(|s| s.number as u16 == v[0] as u16 + 1)
            else {
                continue;
            };
            let codec = system_type(s.type_id, f).and_then(|t| t.traffic());
            if let Some(mut k) = codec.and_then(|c| c.decode(v)) {
                k.slot = Some(*key);
                s.traffic_keys.push(k);
            }
        }
    }
    let mut orphan_entries = Vec::new();
    for (_, v) in entry_family(entries) {
        let owner = (v.len() >= ENTRY_HDR)
            .then(|| {
                systems
                    .iter_mut()
                    .find(|s| s.number as u16 == v[0] as u16 + 1)
            })
            .flatten();
        match owner {
            Some(s) => {
                let e = decode_entry(s.type_id, &v, f);
                s.entries.push(e);
            }
            None => orphan_entries.push(v),
        }
    }
    let rec = |key| get_value(entries, key).unwrap_or(&[]);
    Decoded {
        systems,
        orphan_entries,
        kind_settings: KindSettings {
            p25: P25Settings::decode(rec(P25Settings::KEY)),
            nxdn: NxdnSettings::decode(rec(NxdnSettings::KEY)),
            ysf: YsfSettings::decode(rec(YsfSettings::KEY)),
            m17: M17Settings::decode(rec(M17Settings::KEY)),
        },
    }
}

/// The entries family, sorted by key (the order decode reads it in).
fn entry_family(list: &[(u16, Vec<u8>)]) -> Vec<(u16, Vec<u8>)> {
    let mut fam: Vec<_> = list
        .iter()
        .filter(|(k, _)| (ENTRY_KEY..ENTRY_KEY + MAX_ENTRIES as u16).contains(k))
        .cloned()
        .collect();
    fam.sort_by_key(|(k, _)| *k);
    fam
}

// --- encode ---

/// The settings area's entries while the modes are applied: `changed` is JS's `out !== entries`.
pub(crate) struct Entries {
    pub list: Vec<(u16, Vec<u8>)>,
    pub changed: bool,
    /// Octets of entries that would not fit their family (validate's sizing count only).
    pub overflow: usize,
}

impl Entries {
    pub fn get(&self, key: u16) -> Option<&[u8]> {
        get_value(&self.list, key)
    }

    /// kv.js `setValue` when the bytes differ: replaced in place, appended when new.
    pub fn set(&mut self, key: u16, v: Vec<u8>) {
        if self.get(key) == Some(v.as_slice()) {
            return;
        }
        match self.list.iter().position(|(k, _)| *k == key) {
            Some(i) => self.list[i].1 = v,
            None => self.list.push((key, v)),
        }
        self.changed = true;
    }

    pub fn del(&mut self, key: u16) {
        if self.get(key).is_some() {
            self.list.retain(|(k, _)| *k != key);
            self.changed = true;
        }
    }
}

/// channelmodes.js `fallbackOut`: a channel reference as stored (number and check). `names` are
/// the model's channels keyed by the number they are written at (after `assignNumbers`), with
/// that number and their name: a reference to a number no channel is written at goes (as
/// model.js `remove` drops a reference to a removed channel). `Channel(c)` always holds the
/// number its channel has now: the model's edits remap it when the channel moves.
pub(crate) fn fallback_out(
    r: Option<FallbackRef>,
    was: Option<(u16, u16)>,
    names: &HashMap<u16, (u16, &str)>,
    f: Family,
) -> (u16, u16) {
    match r {
        None => (0, 0),
        Some(FallbackRef::Channel(c)) => match names.get(&c) {
            Some(&(n, name)) => (n, check_of(name, f)),
            None => (0, 0),
        },
        Some(FallbackRef::Number(c)) => {
            let w = was.unwrap_or((0, 0));
            (c, if c == w.0 { w.1 } else { 0 })
        }
    }
}

/// channelmodes.js `encodeSystem` over `prev`, the record at the system's key.
fn encode_system(
    s: &System,
    prev: Option<&[u8]>,
    names: &HashMap<u16, (u16, &str)>,
) -> Result<Option<Vec<u8>>, FieldsMismatch> {
    let was = prev.filter(|v| is_system(v));
    let f = s.family;
    let (Some(t), Some(fields)) = (system_type(s.type_id, f), s.fields.as_ref()) else {
        // a type this crate doesn't know: as found
        let raw = [s.raw_header.as_slice(), s.raw_block.as_slice()].concat();
        return Ok(prev
            .map(<[u8]>::to_vec)
            .or((!raw.is_empty()).then_some(raw)));
    };
    let old = was.filter(|w| w[0] == s.type_id).map(|w| &w[SYS_HDR..]);
    let block = match old {
        Some(o) if t.decode(o) == *fields => o.to_vec(),
        _ => t.encode(fields, old)?,
    };
    let mut v = vec![0u8; SYS_HDR];
    v[0] = s.type_id;
    // upstream (channelmodes.js `systemTx`): a P25 system on a network ID the radio never transmits on is written
    // with TX clear, whatever the model says
    let no_tx = f == Family::Upstream && crate::modes::upstream::p25_no_tx(fields);
    let flags = if no_tx { s.flags & !SYS_TX } else { s.flags };
    v[1] =
        (was.map_or(0, |w| w[1]) & !(SYS_TX | SYS_NEEDS_KEY)) | (flags & (SYS_TX | SYS_NEEDS_KEY));
    v[2] = s.sharing;
    v[3] = t.id_len();
    v[4..8].copy_from_slice(&s.own_id.to_le_bytes());
    let fb = fallback_out(s.fallback, was.map(fb_of), names, f);
    v[8..10].copy_from_slice(&fb.0.to_le_bytes());
    v[10..12].copy_from_slice(&fb.1.to_le_bytes());
    match was {
        Some(w) if name_decode(&w[12..SYS_HDR], f) == s.name => {
            v[12..].copy_from_slice(&w[12..SYS_HDR])
        }
        _ => v[12..].copy_from_slice(&name_encode(&s.name, 16, f)),
    }
    v.extend_from_slice(&block);
    Ok(Some(v))
}

/// channelmodes.js `encodeEntry` for system `s`, written at number `num` (1-based).
fn encode_entry(s: &System, num: u8, e: &Entry) -> Result<Option<Vec<u8>>, FieldsMismatch> {
    let n = num - 1;
    if let Some(raw) = e.raw.as_deref().filter(|r| r.len() >= ENTRY_HDR)
        && raw[0] == n
        && decode_entry(s.type_id, raw, s.family).same_value(e)
    {
        return Ok(Some(raw.to_vec()));
    }
    let Some(t) = system_type(s.type_id, s.family) else {
        return Ok(e.raw.clone());
    };
    let mut body = e
        .raw
        .as_deref()
        .map_or(Vec::new(), |r| r.get(ENTRY_HDR..).unwrap_or(&[]).to_vec());
    if e.cls == 0 {
        let f = e.freq.unwrap_or_default();
        body.resize(body.len().max(10), 0);
        body[0..2].copy_from_slice(&f.chan.to_le_bytes());
        body[2..6].copy_from_slice(&f.rx_hz.to_le_bytes());
        body[6..10].copy_from_slice(&f.tx_hz.to_le_bytes());
    }
    if let (Some(class), Some(fields)) = (t.classes().iter().find(|c| c.cls == e.cls), &e.fields) {
        body = class.encode(fields, Some(&body))?;
    }
    let mut v = vec![n, e.cls, e.group, (e.flags & !1) | u8::from(e.control)];
    v.extend_from_slice(&body);
    Ok(Some(v))
}

/// The systems as they will be written: each with its number (model.js `assignNumbers`), those
/// past 255 dropped.
pub(crate) fn numbered(systems: &[System]) -> Vec<(&System, u8)> {
    let mut taken = HashSet::new();
    let mut out: Vec<Option<u8>> = vec![None; systems.len()];
    let mut todo = Vec::new();
    for (i, s) in systems.iter().enumerate() {
        if s.number >= 1 && taken.insert(s.number) {
            out[i] = Some(s.number);
        } else {
            todo.push(i);
        }
    }
    let mut n: u16 = 1;
    for i in todo {
        while taken.contains(&(n as u8)) && n <= MAX_SYSTEMS as u16 {
            n += 1;
        }
        if n <= MAX_SYSTEMS as u16 {
            out[i] = Some(n as u8);
            taken.insert(n as u8);
        }
        n += 1;
    }
    systems
        .iter()
        .zip(out)
        .filter_map(|(s, n)| n.map(|n| (s, n)))
        .collect()
}

/// channelmodes.js `modeEntries`, the systems and secrets parts. `names`: the model's channels by
/// the number they are written at, with that number and their name. A system's secret is written
/// at the number the system is written at.
pub(crate) fn apply_systems(
    out: &mut Entries,
    systems: &[(&System, u8)],
    names: &HashMap<u16, (u16, &str)>,
    f: Family,
) -> Result<(), FieldsMismatch> {
    for n in 0..MAX_SYSTEMS {
        let key = SYSTEM_KEY + n as u16;
        let skey = SECRET_KEY + n as u16;
        let prev = out.get(key).map(<[u8]>::to_vec);
        let Some(&(s, _)) = systems.iter().find(|(_, num)| *num == n + 1) else {
            // a system the model no longer has was deleted: its secret and its type's own records with it
            if let Some(was) = prev.as_deref().filter(|v| is_system(v)) {
                let owned = system_type(was[0], f).map_or(Vec::new(), |t| t.owned_keys(n));
                out.del(key);
                out.del(skey);
                for k in owned {
                    out.del(k);
                }
            }
            continue;
        };
        if let Some(v) = encode_system(s, prev.as_deref(), names)? {
            out.set(key, v);
        }
        // its type's own records, at its number: as read when it was read here, moved with it when it was renumbered,
        // none for a new system (as upstream since aa447f57; the fork web app deviation in the module doc)
        if let Some(t) = system_type(s.type_id, f) {
            for (i, k) in t.owned_keys(n).into_iter().enumerate() {
                match s.owned.get(i).cloned().flatten() {
                    Some(v) => out.set(k, v),
                    None => out.del(k),
                }
            }
        }
        match &s.secret {
            SecretSlot::None => out.del(skey),
            SecretSlot::Raw(r) => out.set(skey, r.expose().to_vec()),
            SecretSlot::Decoded(k) => {
                let Some(codec) = system_type(s.type_id, f).and_then(|t| t.secret()) else {
                    continue;
                };
                let sp = out.get(skey).map(<[u8]>::to_vec);
                if !sp
                    .as_deref()
                    .and_then(|p| codec.decode(p))
                    .is_some_and(|d| d == *k)
                {
                    out.set(skey, codec.encode(k, sp.as_deref()));
                }
            }
        }
    }

    Ok(())
}

/// Why the traffic keys could not be written (JS throws with this message).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrafficError(pub &'static str);

/// channelmodes.js `modeEntries`, the traffic-key part (upstream; after the systems, before the entries): each key of
/// the model written at its slot, a key without one at the first slot no entry holds; a stored record of a type that
/// has keys goes when its owner system is gone, or when the type decodes it and its system no longer holds a key at
/// that slot. Records of no system's type (the fork's keyring at system 0xFF, unknown types) stay as stored.
///
/// Renumbering a system keeps its keys, as in upstream's editor since 21918e0e: a slot the model has just written is
/// never deleted (`renumbered_system_keeps_its_traffic_keys`).
///
/// `sizing` (validate's area count): keys past the family are counted as extra entries instead of refusing. Returns
/// the octets of the keys that did not fit (sizing only). A key that takes a free slot does not keep it in the model,
/// as in upstream's editor.
pub(crate) fn apply_traffic(
    out: &mut Entries,
    systems: &[(&System, u8)],
    stored: &[(u16, Vec<u8>)],
    sizing: bool,
    f: Family,
) -> Result<usize, TrafficError> {
    let in_family = |k: u16| (TRAFFIC_KEY..TRAFFIC_KEY + MAX_TRAFFIC).contains(&k);
    let mut pending: Vec<Vec<u8>> = Vec::new();
    let mut written = HashSet::new();
    for &(s, num) in systems {
        let Some(codec) = system_type(s.type_id, f).and_then(|t| t.traffic()) else {
            continue;
        };
        for k in &s.traffic_keys {
            let v = codec.encode(num - 1, k).map_err(TrafficError)?;
            match k.slot {
                Some(slot) => {
                    out.set(slot, v);
                    written.insert(slot);
                }
                None => pending.push(v),
            }
        }
    }
    for (key, v) in stored {
        if !in_family(*key) || v.is_empty() || written.contains(key) {
            continue;
        }
        let owner = get_value(stored, SYSTEM_KEY + v[0] as u16).filter(|r| is_system(r));
        let Some(codec) = owner
            .and_then(|r| system_type(r[0], f))
            .and_then(|t| t.traffic())
        else {
            continue;
        };
        let s = systems
            .iter()
            .find(|(_, n)| *n as u16 == v[0] as u16 + 1)
            .map(|(s, _)| *s);
        let gone = match s {
            None => true,
            Some(s) => {
                !s.is_stored()
                    || (codec.decode(v).is_some()
                        && !s.traffic_keys.iter().any(|k| k.slot == Some(*key)))
            }
        };
        if gone {
            out.del(*key);
        }
    }
    let occupied: HashSet<u16> = out.list.iter().map(|(k, _)| *k).collect();
    let mut slot = TRAFFIC_KEY;
    let mut overflow = 0;
    for v in pending {
        while occupied.contains(&slot) {
            slot += 1;
        }
        if in_family(slot) {
            out.set(slot, v);
            slot += 1;
        } else if sizing {
            overflow += 4 + v.len();
        } else {
            return Err(TrafficError("Traffic-key record limit exceeded"));
        }
    }
    Ok(overflow)
}

/// channelmodes.js `modeEntries`, the entries part: the family rewritten from 0x0200 up, in system
/// order, when any record changed. Runs after the keyring (JS order: systems, keyring, entries).
pub(crate) fn apply_entries(
    out: &mut Entries,
    systems: &[(&System, u8)],
    orphans: &[Vec<u8>],
) -> Result<(), FieldsMismatch> {
    let mut order: Vec<&(&System, u8)> = systems.iter().collect();
    order.sort_by_key(|(_, n)| *n);
    let mut want = Vec::new();
    for &&(s, num) in &order {
        for e in &s.entries {
            if let Some(v) = encode_entry(s, num, e)? {
                want.push(v);
            }
        }
    }
    let nums: HashSet<u8> = systems.iter().map(|(_, n)| n - 1).collect();
    want.extend(
        orphans
            .iter()
            .filter(|v| v.first().is_none_or(|b| !nums.contains(b)))
            .cloned(),
    );
    want.truncate(MAX_ENTRIES);
    let have = entry_family(&out.list);
    let same = have.len() == want.len()
        && have
            .iter()
            .zip(&want)
            .enumerate()
            .all(|(i, ((k, v), w))| *k == ENTRY_KEY + i as u16 && v == w);
    if !same {
        out.list
            .retain(|(k, _)| !(ENTRY_KEY..ENTRY_KEY + MAX_ENTRIES as u16).contains(k));
        for (i, v) in want.into_iter().enumerate() {
            out.list.push((ENTRY_KEY + i as u16, v));
        }
        out.changed = true;
    }
    Ok(())
}

/// channelmodes.js `modeEntries`, the kinds' radio-wide records: written when a field changed;
/// none when the module says so.
pub(crate) fn apply_kind_settings(out: &mut Entries, s: &KindSettings) {
    fn one<T: PartialEq>(
        out: &mut Entries,
        key: u16,
        s: &T,
        decode: fn(&[u8]) -> T,
        encode: impl Fn(&T, Option<&[u8]>) -> Option<Vec<u8>>,
    ) {
        let prev = out.get(key).map(<[u8]>::to_vec);
        if decode(prev.as_deref().unwrap_or(&[])) == *s {
            return;
        }
        match encode(s, prev.as_deref()) {
            Some(v) => out.set(key, v),
            None => out.del(key),
        }
    }
    one(
        out,
        P25Settings::KEY,
        &s.p25,
        P25Settings::decode,
        P25Settings::encode,
    );
    one(
        out,
        NxdnSettings::KEY,
        &s.nxdn,
        NxdnSettings::decode,
        NxdnSettings::encode,
    );
    one(
        out,
        YsfSettings::KEY,
        &s.ysf,
        YsfSettings::decode,
        YsfSettings::encode,
    );
    one(
        out,
        M17Settings::KEY,
        &s.m17,
        M17Settings::decode,
        M17Settings::encode,
    );
}

/// channelmodes.js `standIn`'s control channel: the first entry of system number `sys` of class 0
/// with the control bit and a receive frequency, as (rx, tx); tx falls back to rx. `None` when no
/// system has that number (JS: the reference is a number as read, not a system).
pub(crate) fn control_channel(systems: &[System], sys: u8) -> Option<(u32, u32)> {
    let s = systems.iter().find(|s| s.number == sys)?;
    s.entries.iter().find_map(|e| {
        let f = e.freq?;
        (e.cls == 0 && e.control && f.rx_hz != 0)
            .then_some((f.rx_hz, if f.tx_hz != 0 { f.tx_hz } else { f.rx_hz }))
    })
}
