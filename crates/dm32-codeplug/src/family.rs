//! Which firmware's codeplug dialect a model speaks. The two families share the image layout and differ in the
//! interpretation of some records (kind and system registries, NXDN and P25 blocks, the key store, a few record
//! extras, the settings area's extras, validation, CSV and the merge policy).
//!
//! The family is a **required** argument wherever an image is interpreted: there is deliberately no `Default`, so a
//! caller that forgot to choose does not compile.
//!
//! ```compile_fail,E0061
//! use dm32_codeplug::{image::Image, model::decode};
//! let _ = decode(&Image::blank());
//! ```
//!
//! `Upstream` is upstream RadioFoundry's editor at dd35ee19e (site/static/js), held to its own goldens
//! (conformance/codeplug-upstream); `Fork` is the fork's web app at c33a716.
//!
//! An image does not say which family wrote it: [`image_family`] reads the content markers of the fork-vs-upstream
//! reference (§1.3), and [`migration_check`] lists what changes meaning when a codeplug made for one family goes to a
//! radio of the other (reference §8.3, spec §8.7), by safety class.

use crate::image::Image;
use crate::keyring::KEY_RING_SYSTEM;
use crate::kv::{AreaState, KV_ADDR, KV_SIZE, dedupe, parse_area};
use crate::model::{Codeplug, decode, encode};
use crate::records::{
    CH_SIZE, CONTACT_SIZE, CONTACTS, FM_SQUELCH_OPEN, MAX_CHANNELS, ZONE_DATA, ZONE_LAYOUT,
    channel_offset, decode_channel, zone_is_80,
};
use crate::systems::{MAX_TRAFFIC, SYS_TX, SYSTEM_KEY, TRAFFIC_KEY};
use crate::tags::{TAG_KEY_BASE, TAG_TX, parse_tag, tag_is_live};

/// A firmware family: the fork (`Fork`) or upstream RadioFoundry (`Upstream`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Fork,
    Upstream,
}

// --- which family an image was written for (reference §1.3) ---

/// What [`image_family`] makes of an image's markers (reference §1.3). The image itself carries no family: these are
/// content markers, counted one per record that shows one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFamily {
    /// Markers of the fork only.
    Fork { markers: usize },
    /// Markers of upstream RadioFoundry only.
    Upstream { markers: usize },
    /// Markers of both: written by one family and edited by the other, or hand-made.
    Mixed { fork: usize, upstream: usize },
    /// No marker: a plain FM/DMR image, which means the same to both but for the record-level differences the
    /// migration check lists.
    Neutral,
}

/// One marker found in an image: which family it points to, what it is and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub family: Family,
    pub what: &'static str,
    pub item: String,
}

/// The fork's DMR privacy markers at channel record 0x34 (0x5AA5 AES-256 .. 0x5AAA AES-128 TX).
const PRIV_AES256: u16 = 0x5AA5;
const PRIV_BASIC: u16 = 0x5AA6;
const PRIV_ENHANCED: u16 = 0x5AA7;
const PRIV_OFF: u16 = 0x5AA8;
const PRIV_AES128_RX: u16 = 0x5AA9;
const PRIV_AES128_TX: u16 = 0x5AAA;
/// The fork's settings keys: zone priority (0x1E00 + zone slot), the startup image, the YSF and M17 identities.
const ZONE_PRIORITY: std::ops::RangeInclusive<u16> = 0x1E00..=0x1E43;
const BOOT_IMAGE: u16 = 0x2000;
const YSF_IDENTITY: u16 = 0x0A06;
const M17_IDENTITY: u16 = 0x0A07;
/// The fork's colour splash at EEPROM 0xB000 (upstream's layout growth room).
const SPLASH: usize = 0xB000;
const SPLASH_MAGIC: &[u8; 4] = b"RFB1";
/// A system record's header length.
const SYS_HDR: usize = 28;

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn record(img: &Image, n: u16) -> Option<[u8; CH_SIZE]> {
    let b = img.bytes();
    let (bm, bit, off) = channel_offset(n);
    (b[bm] & (1 << bit) != 0).then(|| b[off..off + CH_SIZE].try_into().expect("a record"))
}

/// The fork's GHz marker: a frequency word whose top nibble is 0xA or 0xB (1000-1199.99999 MHz).
fn ghz(r: &[u8]) -> bool {
    [0x10, 0x14]
        .iter()
        .any(|&o| matches!(r[o + 3] >> 4, 0xA | 0xB))
}

/// A three-byte UTF-8 sequence (upstream's editor writes CJK names so).
fn utf8_3(b: &[u8]) -> bool {
    b.windows(3).any(|w| {
        (0xE0..=0xEF).contains(&w[0])
            && (0x80..=0xBF).contains(&w[1])
            && (0x80..=0xBF).contains(&w[2])
            && std::str::from_utf8(w).is_ok()
    })
}

/// Bytes 0x80-0x9F, which the fork's firmware rejects in a name and upstream's draws as glyphs or UTF-8.
fn c1_bytes(b: &[u8]) -> bool {
    b.iter().any(|x| (0x80..=0x9F).contains(x))
}

/// The settings area's entries, first of each key (none unless the area is valid).
fn area(img: &Image) -> Vec<(u16, Vec<u8>)> {
    let a = parse_area(
        img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE]
            .try_into()
            .expect("a sector"),
    );
    if a.state == AreaState::Valid {
        dedupe(&a.entries)
    } else {
        Vec::new()
    }
}

fn is_system(v: &[u8]) -> bool {
    v.len() >= SYS_HDR && v[0] != 0 && v[0] != 0xFF
}

/// System `idx` (0-based, key 0x0100 + idx) of the area, when there is one.
fn system_type(entries: &[(u16, Vec<u8>)], idx: u8) -> Option<u8> {
    crate::kv::get_value(entries, SYSTEM_KEY + idx as u16)
        .filter(|v| is_system(v))
        .map(|v| v[0])
}

/// Every marker of reference §1.3 the image holds, one per record.
///
/// One row of §1.3 is left out: T3 system options 0x0008 / 0x0010 ("upstream, high"). The fork's own web app (c33a716,
/// `mode_t3.js:19`) writes both bits (follow all, learn the system), though the fork's firmware does not read them,
/// so the fork's modes corpus would read as mixed. The migration check still lists them (U4).
pub fn image_markers(img: &Image) -> Vec<Marker> {
    let mut out = Vec::new();
    let mut mark = |family, what, item: String| out.push(Marker { family, what, item });
    let entries = area(img);
    let fork = Family::Fork;
    let up = Family::Upstream;
    for n in 1..=MAX_CHANNELS {
        let Some(r) = record(img, n) else { continue };
        let item = format!("channel {n}");
        if ghz(&r) {
            mark(fork, "GHz frequency", item);
            continue;
        }
        let Some(ch) = decode_channel(n, &r, fork) else {
            continue;
        };
        let dmr = r[0x18] == 1;
        if dmr && (PRIV_AES256..=PRIV_AES128_TX).contains(&u16le(&r, 0x34)) {
            mark(fork, "DMR privacy marker at 0x34", item.clone());
        }
        if r[0x18] == 0 && r[0x26] & 0x80 != 0 && r[0x27] & 0x80 != 0 {
            mark(fork, "MDC-1200 ANI", item.clone());
        }
        if r[0x37] == FM_SQUELCH_OPEN {
            mark(fork, "squelch 22 (open)", item.clone());
        }
        if utf8_3(&r[..16]) {
            mark(up, "UTF-8 name", item.clone());
        }
        let Some(raw) = crate::kv::get_value(&entries, TAG_KEY_BASE + n - 1) else {
            continue;
        };
        let Some(tag) = parse_tag(raw, fork) else {
            continue;
        };
        if !tag_is_live(&tag, &ch, &r[..16].try_into().expect("a name")) {
            continue;
        }
        let p = &tag.params;
        match tag.kind.id() {
            6..=9 => mark(fork, "kind 6-9 (YSF, M17, NXDN-S, D-STAR)", item),
            5 if p.is_empty() => mark(fork, "kind 5 with no block (AM)", item),
            5 if p.first() == Some(&0x25) || p.as_slice() == [0, 0] => {
                mark(up, "kind 5 with an AES block", item)
            }
            4 if p.len() == 12 || (p.len() > 5 && p[5] & 1 != 0) => {
                mark(fork, "NXDN Type-C block", item)
            }
            2 if p.len() == 8 => mark(fork, "P25 8-byte block", item),
            3 if p.first().is_some_and(|b| b & 0x06 != 0) => mark(fork, "P25T rx key", item),
            _ => {}
        }
    }
    for (key, v) in &entries {
        let key = *key;
        if (SYSTEM_KEY..SYSTEM_KEY + 0xFF).contains(&key) && is_system(v) {
            let item = format!("system {}", key - SYSTEM_KEY + 1);
            if matches!(v[0], 4 | 5) {
                mark(up, "system of type 4 or 5", item);
            }
        } else if (TRAFFIC_KEY..TRAFFIC_KEY + MAX_TRAFFIC).contains(&key) && !v.is_empty() {
            let item = format!("traffic key 0x{key:04X}");
            if v[0] == KEY_RING_SYSTEM {
                mark(fork, "keyring key (system 0xFF)", item);
            } else if matches!(system_type(&entries, v[0]), Some(4 | 5)) {
                mark(up, "traffic key of a type 4/5 system", item);
            }
        } else if ZONE_PRIORITY.contains(&key) || key == BOOT_IMAGE {
            mark(
                fork,
                "zone priority or startup image key",
                format!("settings key 0x{key:04X}"),
            );
        }
    }
    if &img.bytes()[SPLASH..SPLASH + 4] == SPLASH_MAGIC {
        mark(fork, "RFB1 colour splash", "EEPROM 0xB000".to_string());
    }
    out
}

/// Which family the image was written for, from its markers (reference §1.3): one side only → that family; both →
/// mixed; none → neutral.
pub fn image_family(img: &Image) -> ImageFamily {
    let ms = image_markers(img);
    let fork = ms.iter().filter(|m| m.family == Family::Fork).count();
    let upstream = ms.len() - fork;
    match (fork, upstream) {
        (0, 0) => ImageFamily::Neutral,
        (f, 0) => ImageFamily::Fork { markers: f },
        (0, u) => ImageFamily::Upstream { markers: u },
        (f, u) => ImageFamily::Mixed {
            fork: f,
            upstream: u,
        },
    }
}

// --- the migration check (reference §8.3, spec §8.7) ---

/// A migration hit's safety class (reference §3): (a) transmits in the clear where the source family encrypts;
/// (b) changes RF behaviour; (c) cosmetic or parsing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HitClass {
    A,
    B,
    C,
}

impl HitClass {
    /// `(a)`, `(b)` or `(c)`.
    pub fn label(self) -> &'static str {
        match self {
            HitClass::A => "(a)",
            HitClass::B => "(b)",
            HitClass::C => "(c)",
        }
    }
}

/// One thing that changes meaning when a codeplug written for one family goes to a radio of the other. `id` is the
/// row of reference §8.3 (`A1`..`A4`, `B1`..`B14`, `C1`..`C3`, fork → upstream) or of spec §8.7 (`U1`..`U7`,
/// upstream → fork); `item` names the record (`channel 12 "Name"`, `system 3 "Name"`, ...).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub class: HitClass,
    pub id: &'static str,
    pub item: String,
    pub message: String,
}

/// Every hit of moving `cp` (decoded for `cp.family()`) to a radio of family `to`, class (a) first, then (b), then
/// (c), each in row order; empty when the families are the same.
///
/// The check reads what a write would send, the model encoded (its edits included). The encoder also tidies some
/// records a hit is about (the fork's clears a P25T tag's transmit bit when it has an rx key, A4), so a hit the image
/// the model was decoded from holds, and that the encoder alone takes away, counts too while its record is still in
/// the model; a hit an edit took away does not. A model that does not encode is read from its image (a write of it is
/// refused anyway). Channels the model cannot hold (the fork's GHz channels, B10) are read from the image.
pub fn migration_check(cp: &Codeplug, to: Family) -> Vec<Hit> {
    let from = cp.family();
    if from == to {
        return Vec::new();
    }
    let base = cp.base();
    let check = |img: &Image| {
        let m = decode(img, from);
        let hits = match from {
            Family::Fork => fork_to_upstream(img, &m, base),
            Family::Upstream => upstream_to_fork(img, &m),
        };
        (hits, records(img, &m))
    };
    let has = |hs: &[Hit], h: &Hit| {
        hs.iter()
            .any(|x| x.id == h.id && record_of(&x.item) == record_of(&h.item))
    };
    let (in_base, _) = check(base);
    let mut hits = match encode(cp) {
        Ok(img) => {
            let (mut hits, present) = check(&img);
            // what the encoder alone does to the image as read
            let tidied = match encode(&decode(base, from)) {
                Ok(t) => check(&t).0,
                Err(_) => in_base.clone(),
            };
            for h in in_base {
                let tidy = !has(&tidied, &h) && present.iter().any(|p| p == record_of(&h.item));
                if tidy && !has(&hits, &h) {
                    hits.push(h);
                }
            }
            hits
        }
        Err(_) => in_base,
    };
    // class, then row (A1 before A2, B2 before B10), then record order (the sort is stable)
    hits.sort_by_key(|h| (h.class, h.id[1..].parse::<u8>().unwrap_or(u8::MAX)));
    hits
}

/// The record a hit's item names, without its name or note: `channel 12`, `settings key 0x2000`.
fn record_of(item: &str) -> &str {
    let cut = [" \"", " ("]
        .iter()
        .filter_map(|p| item.find(p))
        .min()
        .unwrap_or(item.len());
    &item[..cut]
}

/// Every record of the image a hit can name, as [`record_of`] gives it.
fn records(img: &Image, m: &Codeplug) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    out.extend(
        m.channels()
            .iter()
            .map(|e| format!("channel {}", e.channel.number())),
    );
    out.extend(
        m.zones()
            .iter()
            .filter_map(|z| z.slot())
            .map(|s| format!("zone {s}")),
    );
    out.extend(
        m.contacts()
            .iter()
            .map(|c| format!("contact {}", c.number())),
    );
    out.extend(m.aprs().iter().map(|a| format!("APRS {}", a.number())));
    out.extend(m.systems().iter().map(|s| format!("system {}", s.number())));
    out.extend(
        m.keyring()
            .keys()
            .iter()
            .map(|k| format!("keyring key {} {}", k.alg().token(), k.id())),
    );
    out.extend(
        area(img)
            .iter()
            .map(|(k, _)| format!("settings key 0x{k:04X}")),
    );
    if &img.bytes()[SPLASH..SPLASH + 4] == SPLASH_MAGIC {
        out.push("EEPROM 0xB000".to_string());
    }
    out
}

struct Hits(Vec<Hit>);

impl Hits {
    fn add(&mut self, class: HitClass, id: &'static str, item: &str, message: &str) {
        self.0.push(Hit {
            class,
            id,
            item: item.to_string(),
            message: message.to_string(),
        });
    }
}

fn channel_item(n: u16, name: &str) -> String {
    format!("channel {n} \"{name}\"")
}

/// Every record name of the image (channels, zones, contacts), as stored, with its item.
fn names(img: &Image, m: &Codeplug) -> Vec<(String, Vec<u8>)> {
    let b = img.bytes();
    let mut out = Vec::new();
    for e in m.channels() {
        let c = &e.channel;
        if let Some(r) = record(img, c.number()) {
            out.push((channel_item(c.number(), &c.name), r[..16].to_vec()));
        }
    }
    let stride = 16 + 2 * if zone_is_80(b[ZONE_LAYOUT]) { 80 } else { 16 };
    for z in m.zones() {
        if let Some(s) = z.slot() {
            let off = ZONE_DATA + s as usize * stride;
            out.push((
                format!("zone {s} \"{}\"", z.name),
                b[off..off + 16].to_vec(),
            ));
        }
    }
    for c in m.contacts() {
        let off = CONTACTS + (c.number() as usize - 1) * CONTACT_SIZE;
        out.push((
            format!("contact {} \"{}\"", c.number(), c.name),
            b[off..off + 16].to_vec(),
        ));
    }
    out
}

fn fork_to_upstream(img: &Image, m: &Codeplug, base: &Image) -> Vec<Hit> {
    use HitClass::{A, B, C};
    let mut h = Hits(Vec::new());
    let entries = area(img);
    for e in m.channels() {
        let c = &e.channel;
        let n = c.number();
        let Some(r) = record(img, n) else { continue };
        let item = channel_item(n, &c.name);
        let dmr = r[0x18] == 1;
        match (dmr, u16le(&r, 0x34)) {
            (true, PRIV_AES256 | PRIV_ENHANCED) => h.add(
                A,
                "A1",
                &item,
                "per-channel DMR AES-256/Enhanced privacy is not read upstream: transmits in the clear (or with the radio-wide privacy)",
            ),
            (true, PRIV_BASIC) => h.add(
                A,
                "A2",
                &item,
                "per-channel DMR Basic privacy key is lost upstream: transmits in the clear unless the radio-wide privacy is on",
            ),
            (true, PRIV_OFF) => h.add(
                B,
                "B5",
                &item,
                "per-channel privacy Off is not read upstream: may encrypt with the radio-wide Basic slot",
            ),
            (true, PRIV_AES128_RX | PRIV_AES128_TX) => h.add(
                B,
                "B6",
                &item,
                "DMR AES-128 is not read upstream: receive only, no decryption",
            ),
            _ => {}
        }
        if let Some(tag) = e.tag().and_then(|t| parse_tag(t, Family::Fork)) {
            let p = &tag.params;
            match tag.kind.id() {
                2 if p.len() >= 6 && p[5] & 1 != 0 => h.add(
                    A,
                    "A3",
                    &item,
                    "encrypted P25 (AES/DES): upstream reads no encryption fields and transmits in the clear",
                ),
                3 if p.first().is_some_and(|b| b & 0x02 != 0) && tag.flags & TAG_TX != 0 => h.add(
                    A,
                    "A4",
                    &item,
                    "P25T channel with an rx key and transmit allowed: upstream may transmit in the clear",
                ),
                4 => {
                    if p.len() > 3 && p[3] & 1 != 0 {
                        h.add(
                            B,
                            "B1",
                            &item,
                            "NXDN AES: upstream reads a scrambler with no system key, so transmit is inhibited and the encryption lost",
                        );
                    }
                    if p.len() > 5 && p[5] & 1 != 0 {
                        h.add(
                            B,
                            "B2",
                            &item,
                            "NXDN Type-C trunking: upstream runs conventional NXDN on the control channel frequency",
                        );
                    }
                }
                5 => h.add(
                    B,
                    "B3",
                    &item,
                    "AM channel (kind 5): upstream reads DMR AES with no key, a DMR receive-only channel",
                ),
                6..=9 => h.add(
                    B,
                    "B4",
                    &item,
                    "YSF, M17, NXDN-S or D-STAR kind: upstream parks it (no receive audio, no transmit)",
                ),
                _ => {}
            }
        }
        if r[0x19] != 0 {
            h.add(
                B,
                "B7",
                &item,
                "power level: same level index, different watts upstream (L- .. H become 0.5 W .. 9 W)",
            );
        }
        if r[0x37] != 0 {
            h.add(
                B,
                "B8",
                &item,
                "per-channel squelch (22 is open on the fork): upstream ignores it",
            );
        }
        if r[0x18] == 0 && r[0x26] & 0x80 != 0 && r[0x27] & 0x80 != 0 {
            h.add(
                B,
                "B9",
                &item,
                "MDC-1200 ANI: upstream no longer sends the ID",
            );
        }
        let band = |hz| crate::validate::listen_band(hz, Family::Upstream).is_some();
        if (band(c.rx_hz) || band(c.tx_hz)) && !c.flags.rx_only {
            h.add(
                B,
                "B14",
                &item,
                "listen band (65-137 MHz) with transmit allowed on the fork: upstream shows it receive only, but the stored record still allows transmit",
            );
        }
    }
    // the model cannot hold a GHz channel: the image it was decoded from can
    for n in 1..=MAX_CHANNELS {
        if m.channels().iter().any(|e| e.channel.number() == n) {
            continue;
        }
        if let Some(r) = record(base, n).filter(|r| ghz(r)) {
            let name = crate::fields::name_decode(&r[..16], Family::Fork);
            h.add(
                B,
                "B10",
                &channel_item(n, &name),
                "GHz frequency (1000-1199.99999 MHz): upstream skips the channel",
            );
        }
    }
    for (key, _) in entries.iter().filter(|(k, _)| ZONE_PRIORITY.contains(k)) {
        let slot = (key - ZONE_PRIORITY.start()) as u8;
        let name = m
            .zones()
            .iter()
            .find(|z| z.slot() == Some(slot))
            .map_or(String::new(), |z| z.name.clone());
        h.add(
            B,
            "B11",
            &format!("zone {slot} \"{name}\""),
            "zone priority channel: upstream has no priority watch",
        );
    }
    for a in m.aprs().iter().filter(|a| a.tx_hz != 0) {
        h.add(
            B,
            "B12",
            &format!("APRS {} \"{}\"", a.number(), a.name),
            "APRS frequency set: upstream beacons on it (the fork ignores it)",
        );
    }
    for s in m.systems() {
        if s.type_id == 3
            && s.flags & SYS_TX != 0
            && s.fields
                .as_ref()
                .is_some_and(crate::modes::upstream::p25_no_tx)
        {
            h.add(
                B,
                "B13",
                &format!("system {} \"{}\"", s.number(), s.name),
                "P25 system in the no-transmit range (WACN 0xBEExx or system ID 0x00A): upstream never transmits on it",
            );
        }
    }
    for k in m.keyring().keys() {
        let home = match k.alg().byte() {
            1 => "orphaned upstream; it can be re-homed to a new NXDN system (type 4)",
            0x25 => "orphaned upstream; it can be re-homed to a new DMR AES system (type 5)",
            _ => "orphaned upstream; this algorithm has no upstream home",
        };
        h.add(
            C,
            "C1",
            &format!("keyring key {} {}", k.alg().token(), k.id()),
            home,
        );
    }
    for (key, what) in [
        (BOOT_IMAGE, "startup image"),
        (YSF_IDENTITY, "YSF identity"),
        (M17_IDENTITY, "M17 identity"),
    ] {
        if crate::kv::get_value(&entries, key).is_some() {
            h.add(
                C,
                "C2",
                &format!("settings key 0x{key:04X} ({what})"),
                "ignored upstream",
            );
        }
    }
    if &img.bytes()[SPLASH..SPLASH + 4] == SPLASH_MAGIC {
        h.add(
            C,
            "C2",
            "EEPROM 0xB000 (colour splash)",
            "ignored upstream; 0xB000 is upstream's layout growth room",
        );
    }
    for (item, b) in names(img, m) {
        if c1_bytes(&b) {
            h.add(
                C,
                "C3",
                &item,
                "name bytes 0x80-0x9F render differently upstream",
            );
        }
    }
    h.0
}

fn upstream_to_fork(img: &Image, m: &Codeplug) -> Vec<Hit> {
    use HitClass::{A, B, C};
    let mut h = Hits(Vec::new());
    for e in m.channels() {
        let c = &e.channel;
        let n = c.number();
        let Some(r) = record(img, n) else { continue };
        let item = channel_item(n, &c.name);
        if let Some(tag) = e.tag().and_then(|t| parse_tag(t, Family::Upstream)) {
            match tag.kind.id() {
                5 => h.add(
                    B,
                    "U1",
                    &item,
                    "DMR AES channel (kind 5): the fork reads it as AM, receive only",
                ),
                4 if tag.params.get(3) == Some(&1) => h.add(
                    A,
                    "U2",
                    &item,
                    "NXDN scrambler (cipher 1): the fork reads NXDN AES with a keyring key ID and may transmit with a wrong or missing key, or in the clear",
                ),
                _ => {}
            }
        }
        if r[0x37] != 0 {
            h.add(
                B,
                "U5",
                &item,
                "per-channel squelch: upstream's firmware ignores it, the fork applies it",
            );
        }
        if r[0x19] != 0 {
            h.add(
                B,
                "U6",
                &item,
                "power level: same level index, different power on the fork (watts become L- .. H)",
            );
        }
    }
    for s in m.systems() {
        let item = format!("system {} \"{}\"", s.number(), s.name);
        match s.type_id {
            4 | 5 => {
                let keys = s.traffic_keys().len();
                h.add(
                    B,
                    "U3",
                    &item,
                    &format!(
                        "{} system and its {keys} traffic key{}: the fork ignores them",
                        if s.type_id == 4 { "NXDN" } else { "DMR AES" },
                        if keys == 1 { "" } else { "s" }
                    ),
                );
            }
            1 if matches!(
                s.fields,
                Some(crate::modes::SysFields::T3 { follow_all, learn_system, .. }) if follow_all || learn_system
            ) =>
            {
                h.add(
                    C,
                    "U4",
                    &item,
                    "T3 options follow every grant / learn the system code: the fork ignores them",
                );
            }
            _ => {}
        }
    }
    for (item, b) in names(img, m) {
        if utf8_3(&b) || c1_bytes(&b) {
            h.add(
                C,
                "U7",
                &item,
                "UTF-8 or glyph name bytes: the fork shows them differently",
            );
        }
    }
    h.0
}
