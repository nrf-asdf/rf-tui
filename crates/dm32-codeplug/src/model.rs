//! The codeplug model: `decode(&Image) -> Codeplug` and `encode(&Codeplug) -> Image` (port of
//! model.js `decode` / `encode`, plus the channel-tag and settings-area parts of channelmodes.js
//! that apply to what 3a models).
//!
//! `encode` clones the image the model came from and rewrites only what the model says changed:
//! a record whose decoded value differs from what is stored, the bank bitmaps, the packed zone
//! table, and the settings area when an entry changed. Everything the model does not carry (VFO
//! records, DTMF, APRS, systems, the keyring, boot images) stays exactly as in `base`.
//!
//! Where the web app is lossy by design, so is this: a set bitmap bit over a record that does not
//! decode is cleared, sparse zone slots are packed, a 16-channel zone table is rewritten in the
//! 80-channel layout, a tag that is no longer live is dropped from the settings area, and the
//! last-used-channel table (`LUCZ`) is clamped.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;

use crate::fields::{bcd_id_decode, bcd_id_encode, name_decode, name_encode};
use crate::image::Image;
use crate::kv::{
    AreaFull, AreaState, KV_ADDR, KV_SIZE, KvArea, dedupe, encode_area, get_value, parse_area,
};
use crate::records::{
    APRS_BASE, APRS_SIZE, CH_SIZE, CONTACT_SIZE, CONTACTS, Channel, Contact, LIST_COUNTS,
    LIST_SIZE, LISTS, MAX_APRS, MAX_CHANNELS, MAX_CONTACTS, MAX_RX_LISTS, MAX_ZONES, RxList,
    ZONE_BITMAP, ZONE_DATA, ZONE_LAYOUT, ZONE_RECORD, Zone, channel_offset, decode_aprs_name,
    decode_channel, decode_contact, decode_rx_list, decode_zone, encode_channel, encode_contact,
    encode_rx_list, encode_zone, zone_is_80,
};
use crate::tags::{
    ChannelTag, Kind, TAG_BASE_OWN, TAG_FALLBACK, TAG_KEY_BASE, TAG_TX, name_check, parse_tag,
    tag_is_live,
};

const GENERAL: usize = 0xE0;
const BOOT_TEXT: usize = 0x7540;
const LUCZ: usize = 0x6000;
/// Tags are keys `0x0400 .. 0x0400 + 1024` (channelmodes.js `MODE_LIMITS.tags`).
const TAG_KEYS: u16 = 1024;
/// Tag flag bits a writer preserves as found: `0xF0 | reserved 0x08`.
const TAG_KEEP: u8 = 0xF8;
/// Kinds 1 (T3) and 3 (P25T) own flag bit `noFallback`.
const TAG_NO_FALLBACK: u8 = 0x10;
const KIND_P25T: u8 = 3;
const KIND_T3: u8 = 1;
const SYSTEM_KEY: u16 = 0x0100;
const SYSTEMS: u16 = 255;
const ENTRY_KEY: u16 = 0x0200;
const ENTRIES: u16 = 256;
const SYSTEM_HDR: usize = 28;

/// The general settings 3a models (records.js `decodeGeneral`'s record-backed fields).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct General {
    /// JS `radioName` (8 characters).
    pub callsign: String,
    /// `None` when unset or malformed (JS 0).
    pub dmr_id: Option<u32>,
    pub group_hang: u8,
    pub private_hang: u8,
    pub boot_line1: String,
    pub boot_line2: String,
}

/// A channel and, when the settings area holds a live tag for it, its kind.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ChannelEntry {
    #[serde(flatten)]
    pub channel: Channel,
    /// `Some` only for a live tag of a known kind; otherwise `None` and the base mode shows.
    ///
    /// Read-only until stage 3b: setting or clearing it does not build a tag with parameters (a
    /// new kind would be written with empty params and TX off), so do not edit it.
    pub kind: Option<Kind>,
    /// The raw stored tag, kept for any live tag (an unknown kind too, which JS keeps as a kind
    /// and so must `encode`). Not serialised.
    #[serde(skip)]
    pub tag: Option<Vec<u8>>,
}

impl ChannelEntry {
    /// A plain channel: no tag.
    pub fn plain(channel: Channel) -> ChannelEntry {
        ChannelEntry {
            channel,
            kind: None,
            tag: None,
        }
    }

    /// The tag's parameter bytes (empty for a plain channel).
    pub fn params(&self) -> Vec<u8> {
        self.parsed_tag().map(|t| t.params).unwrap_or_default()
    }

    fn parsed_tag(&self) -> Option<ChannelTag> {
        self.tag.as_deref().and_then(parse_tag)
    }

    /// JS `c.kind` truthy: a live tag of any kind (an unknown one included).
    fn kind_id(&self) -> Option<u8> {
        match self.kind {
            Some(k) => Some(k.id()),
            None => self
                .parsed_tag()
                .and_then(|t| matches!(t.kind, Kind::Unknown(_)).then(|| t.kind.id())),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Codeplug {
    pub general: General,
    pub channels: Vec<ChannelEntry>,
    pub zones: Vec<Zone>,
    pub contacts: Vec<Contact>,
    pub rx_lists: Vec<RxList>,
    /// APRS configuration numbers and names, read-only (names only until stage 3b); the CSV
    /// APRS column refers to them. Not serialised and not written by `encode`.
    #[serde(skip)]
    pub aprs_names: Vec<(u8, String)>,
    /// The settings area as stored, carried untouched unless an entry changes.
    #[serde(skip)]
    pub kv: KvArea,
    #[serde(skip)]
    base: Image,
}

impl Codeplug {
    /// The image this model was decoded from.
    pub fn base(&self) -> &Image {
        &self.base
    }
}

fn arr<const N: usize>(b: &[u8], off: usize) -> [u8; N] {
    b[off..off + N].try_into().unwrap()
}

fn kv_sector(b: &[u8]) -> [u8; KV_SIZE] {
    arr(b, KV_ADDR)
}

fn channel_used(b: &[u8], n: u16) -> bool {
    let (bm, bit, _) = channel_offset(n);
    b[bm] & (1 << bit) != 0
}

fn decode_general(b: &[u8]) -> General {
    let g = GENERAL;
    General {
        callsign: name_decode(&b[g..g + 8]),
        dmr_id: bcd_id_decode(arr(b, g + 8)).filter(|&v| v != 0),
        group_hang: if b[g + 0x18] == 0xFF { 0 } else { b[g + 0x18] },
        private_hang: if b[g + 0x19] == 0xFF { 0 } else { b[g + 0x19] },
        boot_line1: name_decode(&b[BOOT_TEXT..BOOT_TEXT + 16]),
        boot_line2: name_decode(&b[BOOT_TEXT + 16..BOOT_TEXT + 32]),
    }
}

/// model.js `decode`.
pub fn decode(img: &Image) -> Codeplug {
    let b = img.bytes();
    let mut contacts = Vec::new();
    for n in 1..=MAX_CONTACTS {
        let off = CONTACTS + (n as usize - 1) * CONTACT_SIZE;
        if let Some(c) = decode_contact(n, &arr(b, off)) {
            contacts.push(c);
        }
    }
    let mut rx_lists = Vec::new();
    for n in 1..=MAX_RX_LISTS {
        let count = b[LIST_COUNTS + n as usize - 1];
        let off = LISTS + (n as usize - 1) * LIST_SIZE;
        if let Some(l) = decode_rx_list(n, count, &arr(b, off)) {
            rx_lists.push(l);
        }
    }

    let mut aprs_names = Vec::new();
    for n in 1..=MAX_APRS {
        let off = APRS_BASE + (n as usize - 1) * APRS_SIZE;
        if let Some(name) = decode_aprs_name(&arr(b, off)) {
            aprs_names.push((n, name));
        }
    }

    let kv = parse_area(&kv_sector(b));
    let mut channels = Vec::new();
    for n in 1..=MAX_CHANNELS {
        if !channel_used(b, n) {
            continue;
        }
        let off = channel_offset(n).2;
        let rec: [u8; CH_SIZE] = arr(b, off);
        let Some(ch) = decode_channel(n, &rec) else {
            continue;
        };
        let mut entry = ChannelEntry::plain(ch);
        if kv.state == AreaState::Valid
            && let Some(raw) = get_value(&kv.entries, TAG_KEY_BASE + n - 1)
            && let Some(tag) = parse_tag(raw)
            && tag_is_live(&tag, &entry.channel, &arr(&rec, 0))
        {
            entry.kind = match tag.kind {
                Kind::Unknown(_) => None,
                k => Some(k),
            };
            entry.tag = Some(raw.to_vec());
        }
        channels.push(entry);
    }

    let eighty = zone_is_80(b[ZONE_LAYOUT]);
    let stride = 16 + 2 * if eighty { 80 } else { 16 };
    let mut zones = Vec::new();
    for slot in 0..MAX_ZONES {
        if b[ZONE_BITMAP + (slot >> 3)] & (1 << (slot & 7)) == 0 {
            continue;
        }
        let off = ZONE_DATA + slot * stride;
        if let Some(z) = decode_zone(slot as u8, &b[off..off + stride], eighty) {
            zones.push(z);
        }
    }

    Codeplug {
        general: decode_general(b),
        channels,
        zones,
        contacts,
        rx_lists,
        aprs_names,
        kv,
        base: img.clone(),
    }
}

// --- encode ---

/// model.js `assignNumbers`: a record without a valid, unused number (0 here) gets the lowest free
/// one; past `max` it gets none (`None`, JS `null`).
fn assign_numbers(nums: &[u32], max: u32) -> Vec<Option<u32>> {
    let mut taken = HashSet::new();
    let mut out = vec![None; nums.len()];
    let mut todo = Vec::new();
    for (i, &n) in nums.iter().enumerate() {
        if (1..=max).contains(&n) && !taken.contains(&n) {
            taken.insert(n);
            out[i] = Some(n);
        } else {
            todo.push(i);
        }
    }
    let mut n = 1;
    for i in todo {
        while taken.contains(&n) {
            n += 1;
        }
        out[i] = (n <= max).then_some(n);
        taken.insert(n);
    }
    out
}

/// model.js `same(a, b, CHANNEL_KEYS)`: every decoded key equal, numbers within 0.00005.
fn same_channel(a: &Channel, b: &Channel) -> bool {
    let near = |x: f64, y: f64| x == y || (x - y).abs() < 0.00005;
    let id = |c: &Channel| c.dmr_id_override.filter(|&v| v != 0);
    a.name == b.name
        && a.rx_hz == b.rx_hz
        && a.tx_hz == b.tx_hz
        && a.dmr == b.dmr
        && a.power == b.power
        && a.tot_15s == b.tot_15s
        && a.rx_tone == b.rx_tone
        && a.tx_tone == b.tx_tone
        && a.flags == b.flags
        && a.squelch == b.squelch
        && a.color_code == b.color_code
        && a.ts2 == b.ts2
        && a.tx_contact == b.tx_contact
        && a.rx_list == b.rx_list
        && a.aprs == b.aprs
        && id(a) == id(b)
        && a.privacy == b.privacy
        && near(a.lat, b.lat)
        && near(a.lon, b.lon)
}

fn same_contact(have: &Contact, c: &Contact) -> bool {
    let ts = |c: &Contact| c.ts.filter(|&t| t != 0);
    have.name == c.name && have.id == c.id && have.call == c.call && ts(have) == ts(c)
}

/// The settings area's entries while tags are applied: `changed` is JS's `out !== entries`.
struct Entries {
    list: Vec<(u16, Vec<u8>)>,
    changed: bool,
}

impl Entries {
    fn set(&mut self, key: u16, v: Vec<u8>) {
        if get_value(&self.list, key) == Some(v.as_slice()) {
            return;
        }
        match self.list.iter().position(|(k, _)| *k == key) {
            Some(i) => self.list[i].1 = v,
            None => self.list.push((key, v)),
        }
        self.changed = true;
    }

    fn del(&mut self, key: u16) {
        if get_value(&self.list, key).is_some() {
            self.list.retain(|(k, _)| *k != key);
            self.changed = true;
        }
    }
}

/// modebytes.js `nameCheck` of a name as a channel record stores it.
fn check_of(name: &str) -> u16 {
    name_check(&name_encode(name, 16).try_into().unwrap())
}

/// channelmodes.js `encodeTag`.
fn tag_bytes(
    kind: u8,
    system: u8,
    check: u16,
    flags: u8,
    fb: (u16, u16),
    params: &[u8],
) -> Vec<u8> {
    let at = if flags & TAG_FALLBACK != 0 { 9 } else { 5 };
    let mut v = vec![0u8; at + params.len()];
    v[0] = kind;
    v[1] = system;
    v[2..4].copy_from_slice(&check.to_le_bytes());
    v[4] = flags;
    if at > 5 {
        v[5..7].copy_from_slice(&fb.0.to_le_bytes());
        v[7..9].copy_from_slice(&fb.1.to_le_bytes());
    }
    v[at..].copy_from_slice(params);
    v
}

/// What a tag's fallback reference was at decode (channelmodes.js `fallbackRef`).
enum Fallback {
    None,
    /// The channel, found with a matching name check.
    Channel(u16),
    /// A number as read (stale: no such channel, or its name no longer matches).
    Number(u16),
}

fn fallback_of(tag: Option<&ChannelTag>, base_names: &HashMap<u16, String>) -> Fallback {
    match tag.and_then(|t| t.fallback) {
        Some((n, check)) if n != 0 => match base_names.get(&n) {
            Some(name) if check_of(name) == check => Fallback::Channel(n),
            _ => Fallback::Number(n),
        },
        _ => Fallback::None,
    }
}

/// channelmodes.js `modeEntries`, the tags part: one tag for each channel of a kind, at its
/// number; another goes when no channel is at its number or its check is the name there now or the
/// name the image had there; else it is stale and kept.
fn apply_tags(
    out: &mut Entries,
    channels: &[(&ChannelEntry, u16)],
    base_names: &HashMap<u16, String>,
) {
    let tagged: BTreeMap<u16, &ChannelEntry> = channels
        .iter()
        .filter(|(e, _)| e.kind_id().is_some())
        .map(|&(e, n)| (TAG_KEY_BASE + n - 1, e))
        .collect();
    let names: HashMap<u16, &str> = channels
        .iter()
        .map(|&(e, n)| (n, e.channel.name.as_str()))
        .collect();
    let family: Vec<(u16, Vec<u8>)> = out
        .list
        .iter()
        .filter(|(k, _)| (TAG_KEY_BASE..TAG_KEY_BASE + TAG_KEYS).contains(k))
        .cloned()
        .collect();
    for (key, value) in family {
        if tagged.contains_key(&key) {
            continue;
        }
        let n = key - TAG_KEY_BASE + 1;
        let stale = match (names.get(&n), parse_tag(&value)) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(cur), Some(t)) => {
                t.check == check_of(cur)
                    || base_names
                        .get(&n)
                        .is_some_and(|was| t.check == check_of(was))
            }
        };
        if stale {
            out.del(key);
        }
    }
    // JS Map order: by insertion (channel order); the keys are unique, so any order writes alike
    for &(e, n) in channels {
        let key = TAG_KEY_BASE + n - 1;
        let Some(kind) = e.kind_id() else { continue };
        if tagged.get(&key).is_none_or(|t| !std::ptr::eq(*t, e)) {
            continue;
        }
        let here = get_value(&out.list, key).and_then(parse_tag);
        let read = e.parsed_tag();
        let src = match (&here, &read) {
            (Some(h), _) if h.kind.id() == kind => Some(h),
            (_, Some(r)) if r.kind.id() == kind => Some(r),
            _ => None,
        };
        let params = src.map(|t| t.params.clone()).unwrap_or_default();
        let read_flags = read.as_ref().map_or(0, |t| t.flags);
        // P25T's rxKeyOnly: a keyed channel never transmits
        let keyed = kind == KIND_P25T
            && read
                .as_ref()
                .is_some_and(|t| t.params.first().is_some_and(|f| f & 2 != 0));
        let tx = read_flags & TAG_TX != 0 && !keyed;
        let mut flags = src.map_or(0, |t| t.flags & TAG_KEEP)
            | if tx { TAG_TX } else { 0 }
            | (read_flags & TAG_BASE_OWN);
        if kind == KIND_T3 || kind == KIND_P25T {
            flags = (flags & !TAG_NO_FALLBACK) | (read_flags & TAG_NO_FALLBACK);
        }
        let fb = match fallback_of(read.as_ref(), base_names) {
            Fallback::None => (0, 0),
            Fallback::Channel(c) => match names.get(&c) {
                Some(name) => (c, check_of(name)),
                // the channel was removed from the model: the reference goes with it
                None => (0, 0),
            },
            Fallback::Number(c) => {
                let was = src.and_then(|t| t.fallback).unwrap_or((0, 0));
                (c, if c == was.0 { was.1 } else { 0 })
            }
        };
        if fb.0 != 0 {
            flags |= TAG_FALLBACK;
        }
        let system = read.as_ref().and_then(|t| t.system).unwrap_or(0xFF);
        out.set(
            key,
            tag_bytes(kind, system, check_of(&e.channel.name), flags, fb, &params),
        );
    }
}

// --- systems and their entries (not modelled; carried, but normalised as the web app does) ---

fn is_system(v: &[u8]) -> bool {
    v.len() >= SYSTEM_HDR && v[0] != 0 && v[0] != 0xFF
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4)
        .map_or(0, |x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

fn system_at(list: &[(u16, Vec<u8>)], n: u16) -> Option<&[u8]> {
    get_value(list, SYSTEM_KEY + n).filter(|v| is_system(v))
}

/// The entries family, sorted by key (the order decode reads it in).
fn entry_family(list: &[(u16, Vec<u8>)]) -> Vec<(u16, Vec<u8>)> {
    let mut fam: Vec<_> = list
        .iter()
        .filter(|(k, _)| (ENTRY_KEY..ENTRY_KEY + ENTRIES).contains(k))
        .cloned()
        .collect();
    fam.sort_by_key(|(k, _)| *k);
    fam
}

/// channelmodes.js `standIn`: the first control channel of system `sys` (an entry of class 0 with
/// the control bit and a non-zero rx), as (rx, tx); tx falls back to rx.
fn control_channel(list: &[(u16, Vec<u8>)], sys: u8) -> Option<(u32, u32)> {
    if sys as u16 >= SYSTEMS {
        return None;
    }
    system_at(list, sys as u16)?;
    entry_family(list).iter().find_map(|(_, v)| {
        if v.len() < 4 || v[0] != sys || v[1] != 0 || v[3] & 1 == 0 {
            return None;
        }
        let (rx, tx) = (u32_at(&v[4..], 2), u32_at(&v[4..], 6));
        (rx != 0).then_some((rx, if tx != 0 { tx } else { rx }))
    })
}

/// channelmodes.js `encodeSystem` on a record left as read: a known type's `idLen` byte is the
/// module's (T3 4, P25T 5) and a fallback check without a fallback channel is zeroed; a fallback
/// follows its channel's name. Unknown types are kept as found.
fn normalise_systems(
    out: &mut Entries,
    channels: &[(&ChannelEntry, u16)],
    base_names: &HashMap<u16, String>,
) {
    for n in 0..SYSTEMS {
        let Some(prev) = system_at(&out.list, n) else {
            continue;
        };
        let id_len = match prev[0] {
            1 => 4,
            3 => 5,
            _ => continue,
        };
        let mut v = prev.to_vec();
        v[3] = id_len;
        let chan = u16::from_le_bytes([v[8], v[9]]);
        let check = u16::from_le_bytes([v[10], v[11]]);
        let fb = if chan == 0 {
            (0, 0)
        } else if base_names
            .get(&chan)
            .is_some_and(|nm| check_of(nm) == check)
        {
            // the channel it named: its check follows the name; a removed channel takes the reference
            match channels.iter().find(|(_, c)| *c == chan) {
                Some((e, _)) => (chan, check_of(&e.channel.name)),
                None => (0, 0),
            }
        } else {
            (chan, check)
        };
        v[8..10].copy_from_slice(&fb.0.to_le_bytes());
        v[10..12].copy_from_slice(&fb.1.to_le_bytes());
        out.set(SYSTEM_KEY + n, v);
    }
}

/// channelmodes.js `modeEntries`, the entries part: the family is rewritten from 0x0200 in
/// system order, orphans last, when it is not already so.
fn normalise_entries(out: &mut Entries) {
    let present: Vec<bool> = (0..SYSTEMS)
        .map(|n| system_at(&out.list, n).is_some())
        .collect();
    let has = |b: u8| (b as u16) < SYSTEMS && present[b as usize];
    let fam = entry_family(&out.list);
    let mut want: Vec<&Vec<u8>> = Vec::new();
    for n in 0..SYSTEMS as u8 {
        if present[n as usize] {
            want.extend(
                fam.iter()
                    .map(|(_, v)| v)
                    .filter(|v| v.len() >= 4 && v[0] == n),
            );
        }
    }
    want.extend(
        fam.iter()
            .map(|(_, v)| v)
            .filter(|v| !(v.len() >= 4 && has(v[0])))
            .filter(|v| v.first().is_none_or(|&b| !has(b))),
    );
    want.truncate(ENTRIES as usize);
    let same = fam.len() == want.len()
        && fam
            .iter()
            .zip(&want)
            .enumerate()
            .all(|(i, ((k, v), w))| *k == ENTRY_KEY + i as u16 && v == *w);
    if same {
        return;
    }
    let want: Vec<Vec<u8>> = want.into_iter().cloned().collect();
    out.list
        .retain(|(k, _)| !(ENTRY_KEY..ENTRY_KEY + ENTRIES).contains(k));
    for (i, v) in want.into_iter().enumerate() {
        out.list.push((ENTRY_KEY + i as u16, v));
    }
    out.changed = true;
}

/// The decoded names of the channels an image stores, by number (model.js `channelNames`).
fn channel_names(b: &[u8]) -> HashMap<u16, String> {
    (1..=MAX_CHANNELS)
        .filter(|&n| channel_used(b, n))
        .filter_map(|n| decode_channel(n, &arr(b, channel_offset(n).2)).map(|c| (n, c.name)))
        .collect()
}

/// model.js `encode`. `AreaFull` when the settings area's entries no longer fit (JS throws).
pub fn encode(cp: &Codeplug) -> Result<Image, AreaFull> {
    let mut img = cp.base.clone();
    let b = img.bytes_mut();

    // numberAll, for the tables modelled
    let ch_nums = assign_numbers(
        &cp.channels
            .iter()
            .map(|e| e.channel.number as u32)
            .collect::<Vec<_>>(),
        MAX_CHANNELS as u32,
    );
    let ct_nums = assign_numbers(
        &cp.contacts
            .iter()
            .map(|c| c.number as u32)
            .collect::<Vec<_>>(),
        MAX_CONTACTS as u32,
    );
    let ls_nums = assign_numbers(
        &cp.rx_lists
            .iter()
            .map(|l| l.number as u32)
            .collect::<Vec<_>>(),
        MAX_RX_LISTS as u32,
    );

    let sys_list: Vec<(u16, Vec<u8>)> = if cp.kv.state == AreaState::Valid {
        dedupe(&cp.kv.entries)
    } else {
        Vec::new()
    };

    // Channels: records first, then the in-use bitmaps. A channel of a kind keeps its safe stand-in
    // record (syncModes; the stand-in frequencies of a kind with a system are not modelled).
    let mut bits = [0u8; MAX_CHANNELS as usize / 8];
    let mut numbered: Vec<(&ChannelEntry, u16)> = Vec::new();
    for (e, n) in cp.channels.iter().zip(&ch_nums) {
        let Some(n) = n.map(|n| n as u16) else {
            continue;
        };
        numbered.push((e, n));
        bits[(n as usize - 1) >> 3] |= 1 << ((n - 1) & 7);
        let tagged = e.kind_id().is_some();
        let mut flat = e.channel.clone();
        flat.number = n;
        if tagged && e.parsed_tag().is_none_or(|t| t.flags & TAG_BASE_OWN == 0) {
            flat.dmr = true;
            flat.flags.rx_only = true;
            // a kind without frequencies of its own (T3, P25T) holds its system's first control channel
            if let (Some(kind), Some(sys)) = (e.kind_id(), e.parsed_tag().and_then(|t| t.system))
                && (kind == KIND_T3 || kind == KIND_P25T)
                && let Some((rx, tx)) = control_channel(&sys_list, sys)
            {
                flat.rx_hz = rx;
                flat.tx_hz = tx;
            }
        }
        if !flat.dmr || tagged {
            flat.privacy = None;
        }
        let off = channel_offset(n).2;
        let stored: [u8; CH_SIZE] = arr(b, off);
        if !decode_channel(n, &stored).is_some_and(|d| same_channel(&d, &flat)) {
            b[off..off + CH_SIZE].copy_from_slice(&encode_channel(&flat, &stored));
        }
    }
    for bank in 0..8 {
        let at = channel_offset((bank * 128 + 1) as u16).0;
        b[at..at + 16].copy_from_slice(&bits[bank * 16..bank * 16 + 16]);
    }

    // Zones: packed into slots 0..n-1 in model order, the 80-channel layout. A 16-channel table is
    // rewritten whole.
    let eighty = zone_is_80(b[ZONE_LAYOUT]);
    if !eighty && !cp.zones.is_empty() {
        b[ZONE_DATA..ZONE_DATA + MAX_ZONES * ZONE_RECORD].fill(0);
    }
    let zones = &cp.zones[..cp.zones.len().min(MAX_ZONES)];
    for (slot, z) in zones.iter().enumerate() {
        let channels: Vec<u16> = z.channels.iter().copied().filter(|&n| n != 0).collect();
        let off = ZONE_DATA + slot * ZONE_RECORD;
        let stored: [u8; ZONE_RECORD] = arr(b, off);
        let same = eighty && {
            let have: Vec<u16> = (0..80)
                .map(|i| u16::from_le_bytes([stored[16 + 2 * i], stored[17 + 2 * i]]))
                .take_while(|&n| n != 0)
                .collect();
            name_decode(&stored[..16]) == z.name && have == channels
        };
        if !same {
            let want = Zone {
                slot: slot as u8,
                name: z.name.clone(),
                channels,
            };
            b[off..off + ZONE_RECORD].copy_from_slice(&encode_zone(&want, &stored));
        }
    }
    for slot in 0..MAX_ZONES {
        let a = ZONE_BITMAP + (slot >> 3);
        let bit = 1u8 << (slot & 7);
        b[a] = if slot < zones.len() {
            b[a] | bit
        } else {
            b[a] & !bit
        };
    }

    // Contacts: a number without a contact is erased, as the radio deletes one
    let contacts: HashMap<u32, &Contact> = cp
        .contacts
        .iter()
        .zip(&ct_nums)
        .filter_map(|(c, n)| n.map(|n| (n, c)))
        .collect();
    for n in 1..=MAX_CONTACTS {
        let off = CONTACTS + (n as usize - 1) * CONTACT_SIZE;
        let stored: [u8; CONTACT_SIZE] = arr(b, off);
        let have = decode_contact(n, &stored);
        match contacts.get(&(n as u32)) {
            Some(c) => {
                if !have.as_ref().is_some_and(|h| same_contact(h, c)) {
                    let mut c = (*c).clone();
                    c.number = n;
                    b[off..off + CONTACT_SIZE].copy_from_slice(&encode_contact(&c, &stored));
                }
            }
            None if have.is_some() => b[off..off + CONTACT_SIZE].fill(0xFF),
            None => {}
        }
    }

    // RX group lists: the record, then the count that makes it visible
    let lists: HashMap<u32, &RxList> = cp
        .rx_lists
        .iter()
        .zip(&ls_nums)
        .filter_map(|(l, n)| n.map(|n| (n, l)))
        .collect();
    for n in 1..=MAX_RX_LISTS {
        let off = LISTS + (n as usize - 1) * LIST_SIZE;
        let count = b[LIST_COUNTS + n as usize - 1];
        let Some(l) = lists.get(&(n as u32)) else {
            if count != 0 && count != 0xFF {
                b[LIST_COUNTS + n as usize - 1] = 0;
            }
            continue;
        };
        let members: Vec<u16> = l
            .members
            .iter()
            .copied()
            .filter(|&c| c != 0)
            .take(32)
            .collect();
        let stored: [u8; LIST_SIZE] = arr(b, off);
        let have = decode_rx_list(n, count, &stored);
        if !have.is_some_and(|h| h.name == l.name && h.members == members) {
            let want = RxList {
                number: n,
                name: l.name.clone(),
                members,
            };
            b[off..off + LIST_SIZE].copy_from_slice(&encode_rx_list(&want, &stored));
            b[LIST_COUNTS + n as usize - 1] = want.members.len() as u8 + 1;
        }
    }

    encode_general(&cp.general, b);

    // The settings area: tags, and any entry the model's `kv` changed. Never over a newer area.
    let sector = kv_sector(b);
    let area = parse_area(&sector);
    if area.state != AreaState::Newer {
        let mut out = Entries {
            list: dedupe(&cp.kv.entries),
            changed: cp.kv != area,
        };
        let base_names = channel_names(cp.base.bytes());
        normalise_systems(&mut out, &numbered, &base_names);
        normalise_entries(&mut out);
        apply_tags(&mut out, &numbered, &base_names);
        if out.changed {
            let next = KvArea {
                state: AreaState::Valid,
                header: Vec::new(),
                entries: out.list,
            };
            let s = encode_area(&next, &sector)?;
            if s != sector {
                b[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&s);
            }
        }
    }

    fix_lucz(b, &cp.zones, &numbered);
    Ok(img)
}

/// records.js `encodeGeneral`, the fields modelled: each written only when it differs.
fn encode_general(s: &General, b: &mut [u8]) {
    let was = decode_general(b);
    let g = GENERAL;
    if was.callsign != s.callsign {
        b[g..g + 8].copy_from_slice(&name_encode(&s.callsign, 8));
    }
    let id = s.dmr_id.filter(|&v| v != 0);
    if was.dmr_id != id {
        match id {
            Some(id) => b[g + 8..g + 12].copy_from_slice(&bcd_id_encode(id)),
            None => b[g + 8..g + 12].fill(0xFF),
        }
    }
    if was.group_hang != s.group_hang {
        b[g + 0x18] = s.group_hang;
    }
    if was.private_hang != s.private_hang {
        b[g + 0x19] = s.private_hang;
    }
    if was.boot_line1 != s.boot_line1 {
        b[BOOT_TEXT..BOOT_TEXT + 16].copy_from_slice(&name_encode(&s.boot_line1, 16));
    }
    if was.boot_line2 != s.boot_line2 {
        b[BOOT_TEXT + 16..BOOT_TEXT + 32].copy_from_slice(&name_encode(&s.boot_line2, 16));
    }
}

/// model.js `fixLucz`: the last used channel of each zone must stay inside the zone; All
/// Channels' must be a stored channel.
fn fix_lucz(b: &mut [u8], zones: &[Zone], channels: &[(&ChannelEntry, u16)]) {
    if &b[LUCZ..LUCZ + 4] != b"LUCZ" {
        return;
    }
    for (slot, z) in zones.iter().enumerate() {
        if b[LUCZ + 4 + slot] as usize >= z.channels.len() {
            b[LUCZ + 4 + slot] = 0;
        }
    }
    let all = b[LUCZ + 72] as u16 | (b[LUCZ + 73] as u16) << 8;
    if !channels.iter().any(|&(_, n)| n == all.wrapping_add(1)) {
        b[LUCZ + 72] = 0;
        b[LUCZ + 73] = 0;
    }
}
