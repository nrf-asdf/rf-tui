//! The radio's keyring and the secrets' redaction (channelmodes.js 519-570 and `modeEntries` 306-327, records.js
//! `redactDmrBasicKeys` 175-181).
//!
//! A traffic key is a record at `0x1900 + slot` of the settings area: `[0xFF, alg, id lo, id hi, flags, key..]`
//! (docs/spec/air-encryption.md 4). The model holds the keys the editor can decode; every other record there (an
//! algorithm it does not know, a known one too short for its key, a key of another system) stays in the area as it
//! is, and `encode` never deletes or moves it.
//!
//! # Secrecy
//!
//! A key's bytes are private to [`Key`]: its `Debug` shows `<redacted>`, it has no `Display`, and serde does not
//! emit them (the field is skipped, so a serialised key is `slot`, `alg`, `id` and `flags` only). Only
//! [`Key::expose_hex`] and [`Key::expose_bytes`] return them, and only the encoder and the tests that hold a fake
//! key call those.
//!
//! [`without_secrets`] and [`redacted`] are what every output of the model goes through: the first on an image
//! (a file export without keys), the second on a model (`show --json`, the CSV).
//!
//! # Slots
//!
//! `encode` takes `&Codeplug` and stays pure. JS's `encode` writes the slot it picked for a key without one back to
//! the model; here [`Codeplug::assign_key_slots`] does that, by running the same code `encode` runs (one
//! implementation, [`apply_keyring`]), so the slot it writes back is the slot `encode` wrote the record at.

use serde::Serialize;

use crate::family::Family;
use crate::image::Image;
use crate::kv::{AreaState, KV_ADDR, KV_SIZE, KvArea, dedupe, encode_area, parse_area};
use crate::model::{Codeplug, EditError, decode};
use crate::records::{CH_SIZE, MAX_CHANNELS, PrivacyKind, channel_offset, privacy_kind};
use crate::systems::{Entries, SECRET_KEY, TrafficSecret};

/// `KEY_BASE` and `KEY_MAX`: the keyring is the keys `0x1900 .. 0x1900 + 0x400`.
pub const KEY_BASE: u16 = 0x1900;
pub const KEY_MAX: u16 = 0x400;
/// `KEY_RING_SYSTEM`: "no system", the radio's own keyring.
pub const KEY_RING_SYSTEM: u8 = 0xFF;
/// `SCRAMBLER_ALG` and `SCRAMBLER_SEED_MAX` (mode_nxdn.js): an NXDN scrambler key is a 15-bit seed.
pub const SCRAMBLER_SEED_MAX: u32 = 32767;
/// The record's header: system byte, algorithm, id (2), flags.
const KEY_HDR: usize = 5;
/// `SECRET_FAMILIES`: the system secrets `0x0300 + 0x100` and the traffic keys.
const SECRET_COUNT: u16 = 0x100;

/// The algorithms the editor knows (channelmodes.js `KEY_ALGS`): P25's ALGID and NXDN's cipher type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum KeyAlg {
    #[serde(rename = "p25")]
    P25,
    #[serde(rename = "p25des")]
    P25Des,
    #[serde(rename = "nxdn")]
    Nxdn,
    /// DMR AES-256, Motorola layout.
    #[serde(rename = "dmr")]
    Dmr,
    #[serde(rename = "dmr128")]
    Dmr128,
    #[serde(rename = "arc4")]
    Arc4,
    /// The scrambler of NXDN kind 8: a two-byte seed.
    #[serde(rename = "nxdn_scrambler")]
    NxdnScrambler,
}

/// (algorithm, byte, token, key length in bytes), channelmodes.js `KEY_ALGS` and `keyBytes`.
const ALGS: [(KeyAlg, u8, &str, usize); 7] = [
    (KeyAlg::P25, 0x84, "p25", 32),
    (KeyAlg::P25Des, 0x81, "p25des", 8),
    (KeyAlg::Nxdn, 3, "nxdn", 32),
    (KeyAlg::Dmr, 0x25, "dmr", 32),
    (KeyAlg::Dmr128, 0x24, "dmr128", 16),
    (KeyAlg::Arc4, 0x21, "arc4", 5),
    (KeyAlg::NxdnScrambler, 1, "nxdn_scrambler", 2),
];

impl KeyAlg {
    fn row(self) -> &'static (KeyAlg, u8, &'static str, usize) {
        ALGS.iter()
            .find(|r| r.0 == self)
            .expect("every algorithm has a row")
    }

    /// The algorithm byte of the record.
    pub fn byte(self) -> u8 {
        self.row().1
    }

    /// The algorithm of a record's byte; `None` for one the editor does not know.
    pub fn from_byte(b: u8) -> Option<KeyAlg> {
        ALGS.iter().find(|r| r.1 == b).map(|r| r.0)
    }

    /// The editor's token (and the serde name).
    pub fn token(self) -> &'static str {
        self.row().2
    }

    pub fn from_token(t: &str) -> Option<KeyAlg> {
        ALGS.iter().find(|r| r.2 == t).map(|r| r.0)
    }

    /// KEY_ALGS' `idMin` (0 when absent) and `idMax`: the IDs a key of the algorithm can have.
    pub fn id_bounds(self) -> (u16, u16) {
        match self {
            KeyAlg::P25 | KeyAlg::P25Des => (0, 0xFFFF),
            KeyAlg::Nxdn | KeyAlg::NxdnScrambler => (0, 63),
            KeyAlg::Dmr | KeyAlg::Dmr128 | KeyAlg::Arc4 => (1, 255),
        }
    }

    /// The DMR privacy kind of a channel that names a key of this algorithm (modesview.js `DMR_KEY_PRIVACY`); `None`
    /// for an algorithm no DMR channel names.
    pub fn dmr_privacy(self) -> Option<PrivacyKind> {
        match self {
            KeyAlg::Arc4 => Some(PrivacyKind::Enhanced),
            KeyAlg::Dmr128 => Some(PrivacyKind::Aes128),
            KeyAlg::Dmr => Some(PrivacyKind::Aes),
            _ => None,
        }
    }

    /// The key's length in bytes (`keyBytes`).
    pub fn key_len(self) -> usize {
        self.row().3
    }
}

/// A key's hex as the editor holds it, which may be wrong: JS keeps whatever was typed and `encode` skips a key that
/// `validKeyHex` refuses. Private; `Debug` is `<redacted>`; no `Display`; never serialised.
#[derive(Clone, Default, PartialEq, Eq)]
struct KeyBytes(String);

impl std::fmt::Debug for KeyBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// A traffic key of the keyring (JS `{slot, alg, id, flags, key}`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Key {
    /// The record's slot (`0x1900 + slot`); `None` for a new key, which `encode` puts at the first free one. Sealed:
    /// [`Key::with_slot`] and `Codeplug::set_key_slot` refuse a slot past the family, and the keyring refuses one
    /// another key holds.
    pub(crate) slot: Option<u16>,
    /// Sealed: fixed when the key is made ([`Key::new`]); the editor offers no algorithm change on a key.
    pub(crate) alg: KeyAlg,
    /// Sealed: channels name a key by its ID, so it changes only through `Codeplug::set_key_id`, which moves them.
    pub(crate) id: u16,
    pub flags: u8,
    /// Skipped by serde: a serialised key has no bytes in it, redacted or otherwise.
    #[serde(skip)]
    bytes: KeyBytes,
}

impl Key {
    /// A new key (no slot) of `alg` and `id`, its key as hex (any case; wrong hex is kept and skipped by
    /// `encode`, as in the editor).
    pub fn new(alg: KeyAlg, id: u16, flags: u8, hex: &str) -> Key {
        Key {
            slot: None,
            alg,
            id,
            flags,
            bytes: KeyBytes(hex.to_string()),
        }
    }

    /// The same key at a slot; a slot past the keyring family (`>= KEY_MAX`) is refused.
    pub fn with_slot(mut self, slot: u16) -> Result<Key, EditError> {
        check_slot(slot)?;
        self.slot = Some(slot);
        Ok(self)
    }

    /// The record's slot; `None` for a key not yet written.
    pub fn slot(&self) -> Option<u16> {
        self.slot
    }

    /// The key's algorithm.
    pub fn alg(&self) -> KeyAlg {
        self.alg
    }

    /// The key's ID (what a channel names it by).
    pub fn id(&self) -> u16 {
        self.id
    }

    /// Replace the key's hex (wrong hex is kept and skipped by `encode`).
    pub fn set_hex(&mut self, hex: &str) {
        self.bytes = KeyBytes(hex.to_string());
    }

    /// Empty the key (what [`redacted`] does): the key is then invalid, so `encode` skips it.
    pub fn clear_bytes(&mut self) {
        self.bytes = KeyBytes::default();
    }

    /// `validKeyHex`: the right length for the algorithm, hex digits only, and for the scrambler a seed of
    /// 1..=32767.
    pub fn is_valid(&self) -> bool {
        valid_key_hex(self.alg.byte(), &self.bytes.0)
    }

    /// The key as hex. **A secret**: callers are the encoder and tests holding fake keys.
    pub fn expose_hex(&self) -> &str {
        &self.bytes.0
    }

    /// The key's bytes, when it is valid. **A secret**, as [`Key::expose_hex`].
    pub fn expose_bytes(&self) -> Option<Vec<u8>> {
        self.is_valid().then(|| hex_to_bytes(&self.bytes.0))
    }
}

/// A slot is one of the keyring family's: `0..KEY_MAX`.
pub(crate) fn check_slot(slot: u16) -> Result<(), EditError> {
    if slot >= KEY_MAX {
        return Err(EditError::KeySlot { slot });
    }
    Ok(())
}

/// The keys of the radio's own keyring, in the order the settings area lists them (JS `m.keyring`). Sealed: read with
/// [`Keyring::keys`], changed through the model (`Codeplug::add_key`, `remove_key`, `edit_key`, `set_key_slot`,
/// `set_key_id`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Keyring {
    pub(crate) keys: Vec<Key>,
}

impl Keyring {
    /// The keys, in order.
    pub fn keys(&self) -> &[Key] {
        &self.keys
    }
}

/// channelmodes.js `hexToBytes`, for a string `valid_key_hex` accepted: pairs of digits.
fn hex_to_bytes(s: &str) -> Vec<u8> {
    let nib = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
    s.as_bytes()
        .chunks_exact(2)
        .map(|p| nib(p[0]) << 4 | nib(p[1]))
        .collect()
}

fn bytes_to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// `scramblerSeed`: the first two bytes of the key, little-endian. For valid hex only (check `valid_key_hex` first);
/// JS `parseInt` prefix parsing of malformed pairs is not ported.
pub fn scrambler_seed(hex: &str) -> u16 {
    let b = hex_to_bytes(hex);
    u16::from(b.first().copied().unwrap_or(0)) | u16::from(b.get(1).copied().unwrap_or(0)) << 8
}

/// `scramblerKeyHex`: a seed as the key's hex, `""` outside 1..=32767.
pub fn scrambler_key_hex(seed: u32) -> String {
    if !(1..=SCRAMBLER_SEED_MAX).contains(&seed) {
        return String::new();
    }
    bytes_to_hex(&[seed as u8, (seed >> 8) as u8])
}

/// `validKeyHex`: a known algorithm, a string of exactly the key's length in hex digits and, for the scrambler, a
/// seed `scrambler_key_hex` accepts.
pub fn valid_key_hex(alg: u8, s: &str) -> bool {
    let Some(a) = KeyAlg::from_byte(alg) else {
        return false;
    };
    s.len() == 2 * a.key_len()
        && s.bytes().all(|c| c.is_ascii_hexdigit())
        && (a != KeyAlg::NxdnScrambler || !scrambler_key_hex(scrambler_seed(s).into()).is_empty())
}

fn in_family(key: u16, base: u16, n: u16) -> bool {
    (base..base + n).contains(&key)
}

/// A key of the keyring family.
fn in_ring(key: u16) -> bool {
    in_family(key, KEY_BASE, KEY_MAX)
}

/// `isSecret`: a system secret or a traffic key. The families are the same in both editors (0x0300 + 256 and
/// 0x1900 + 1024: the fork's keyring, upstream's per-system traffic keys).
pub fn is_secret_key(key: u16) -> bool {
    in_family(key, SECRET_KEY, SECRET_COUNT) || in_ring(key)
}

/// `decodeKey`: a traffic key record of the keyring with an algorithm the editor knows, long enough for its key.
fn decode_key(key: u16, v: &[u8]) -> Option<Key> {
    if v.first() != Some(&KEY_RING_SYSTEM) {
        return None;
    }
    let alg = KeyAlg::from_byte(*v.get(1)?)?;
    if v.len() < KEY_HDR + alg.key_len() {
        return None;
    }
    Some(Key {
        slot: Some(key - KEY_BASE),
        alg,
        id: u16::from(v[2]) | u16::from(v[3]) << 8,
        flags: v[4],
        bytes: KeyBytes(bytes_to_hex(&v[KEY_HDR..KEY_HDR + alg.key_len()])),
    })
}

/// The fork's keyring from the settings area's (deduped) entries, in their order (`decodeModes`). Upstream has none:
/// its keys are its systems' own (`System::traffic_keys`).
pub(crate) fn decode_ring(entries: &[(u16, Vec<u8>)]) -> Keyring {
    Keyring {
        keys: entries
            .iter()
            .filter(|(k, _)| in_ring(*k))
            .filter_map(|(k, v)| decode_key(*k, v))
            .collect(),
    }
}

/// channelmodes.js `modeEntries` 306-327: a key of the model at its record, a new one at the first free slot; a
/// record of a known algorithm the model no longer has goes, any other traffic key stays as it is.
///
/// Returns each key's slot after the pass: its own, or the first free one picked for a key with none (JS
/// `k.slot = n`); a key that was skipped (invalid hex, no free slot) keeps what it had.
///
/// One deviation, for a model the editor never builds: a key whose slot is past the family (>= 0x400) is skipped.
/// JS writes it at 0x1D00 and up, outside `SECRET_FAMILIES`, so `withoutSecrets` would not strip it; skipping is safer,
/// and neither decode nor CSV can reach such a key (ruling recorded in the SDD ledger). Slots are picked in key order against the area as it is at that
/// point, as JS does: a key without a slot in front of a later key with an explicit slot can pick the slot that
/// key then overwrites.
pub(crate) fn apply_keyring(out: &mut Entries, ring: &Keyring) -> Vec<Option<u16>> {
    let mut slots: Vec<Option<u16>> = ring.keys.iter().map(|k| k.slot).collect();
    let stale: Vec<u16> = out
        .list
        .iter()
        .filter(|(k, v)| in_ring(*k) && decode_key(*k, v).is_some())
        .filter(|(k, _)| !ring.keys.iter().any(|x| x.slot == Some(k - KEY_BASE)))
        .map(|(k, _)| *k)
        .collect();
    for k in stale {
        out.del(k);
    }
    for (i, k) in ring.keys.iter().enumerate() {
        let Some(key_bytes) = k.expose_bytes() else {
            continue;
        };
        let slot = match k.slot {
            Some(s) => s,
            None => {
                let mut n = 0;
                while n < KEY_MAX && out.get(KEY_BASE + n).is_some() {
                    n += 1;
                }
                if n >= KEY_MAX {
                    continue;
                }
                slots[i] = Some(n);
                n
            }
        };
        if slot >= KEY_MAX {
            continue;
        }
        let at = KEY_BASE + slot;
        let mut v = vec![
            KEY_RING_SYSTEM,
            k.alg.byte(),
            k.id as u8,
            (k.id >> 8) as u8,
            k.flags,
        ];
        v.extend_from_slice(&key_bytes);
        if let Some(prev) = out.get(at)
            && prev.get(1) == Some(&k.alg.byte())
            && prev.len() > v.len()
        {
            let keep = prev[v.len()..].to_vec();
            v.extend_from_slice(&keep);
        }
        out.set(at, v);
    }
    slots
}

/// Where a DMR channel record keeps its Basic Privacy key: the byte `redact_dmr_basic_keys` zeroes and
/// `restore_secrets` puts back.
const BASIC_KEY_OFFSET: usize = 0x36;

/// Whether a channel record is a digital one whose privacy marker says Basic, i.e. whose byte at
/// [`BASIC_KEY_OFFSET`] is a secret. The one test strip and restore share.
fn is_dmr_basic(r: &[u8]) -> bool {
    r[0x18] == 1 && privacy_kind(r) == Some(PrivacyKind::Basic)
}

/// records.js `redactDmrBasicKeys`: the key byte of every digital channel record whose privacy marker says Basic is
/// zeroed, deleted channels' records included (a record keeps its key after the channel is deleted).
fn redact_dmr_basic_keys(b: &mut [u8]) {
    for n in 1..=MAX_CHANNELS {
        let at = channel_offset(n).2;
        let Some(r) = b.get_mut(at..at + CH_SIZE) else {
            continue;
        };
        if is_dmr_basic(r) {
            r[BASIC_KEY_OFFSET] = 0;
        }
    }
}

/// channelmodes.js `withoutSecrets`: a copy of the image with every secret taken out: the DMR Basic Privacy keys
/// zeroed, and every system secret and traffic key removed from a valid settings area (the rest of the area
/// deduped, the first of each key). An area that is not valid, or is of a newer version, is left alone.
///
/// `_family` is the family whose secrets these are; the settings-area families are the same in both. Upstream has no
/// DMR Basic Privacy marker (its own `withoutSecrets` zeroes no record byte), but the key byte behind a fork marker is
/// zeroed for it too, so a fork image read as upstream never exports a fork key number (an upstream image holds no
/// such marker, so its export is upstream's).
pub fn without_secrets(img: &Image, _family: Family) -> Image {
    let mut out = img.clone();
    redact_dmr_basic_keys(out.bytes_mut());
    let Some(sector) = out.bytes().get(KV_ADDR..KV_ADDR + KV_SIZE) else {
        return out;
    };
    let sector: [u8; KV_SIZE] = sector.try_into().expect("a sector");
    let area = parse_area(&sector);
    if area.state != AreaState::Valid {
        return out;
    }
    let entries = dedupe(&area.entries);
    let kept: Vec<_> = entries
        .iter()
        .filter(|(k, _)| !is_secret_key(*k))
        .cloned()
        .collect();
    if kept.len() != entries.len() {
        let next = KvArea {
            state: AreaState::Valid,
            header: Vec::new(),
            entries: kept,
        };
        // fewer entries than were there: they fit
        if let Ok(s) = encode_area(&next, &sector) {
            out.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&s);
        }
    }
    out
}

/// Whether two images carry the same secrets: every channel record's DMR Basic Privacy key (which records are Basic,
/// and their key bytes), and the settings area's system secrets and traffic keys (deduped, the first of each key, in
/// any order). A settings area that is not valid in either is compared whole. Nothing is printed or returned of them.
pub fn same_secrets(a: &Image, b: &Image) -> bool {
    fn basic(img: &Image) -> Vec<Option<u8>> {
        (1..=MAX_CHANNELS)
            .map(|n| {
                let at = channel_offset(n).2;
                img.bytes()
                    .get(at..at + CH_SIZE)
                    .filter(|r| is_dmr_basic(r))
                    .map(|r| r[BASIC_KEY_OFFSET])
            })
            .collect()
    }
    fn kv(img: &Image) -> Option<Vec<(u16, Vec<u8>)>> {
        let sector: [u8; KV_SIZE] = img
            .bytes()
            .get(KV_ADDR..KV_ADDR + KV_SIZE)?
            .try_into()
            .ok()?;
        let area = parse_area(&sector);
        if area.state != AreaState::Valid {
            return None;
        }
        let mut s: Vec<_> = dedupe(&area.entries)
            .into_iter()
            .filter(|(k, _)| is_secret_key(*k))
            .collect();
        s.sort();
        Some(s)
    }
    let areas = match (kv(a), kv(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a.bytes().get(KV_ADDR..KV_ADDR + KV_SIZE) == b.bytes().get(KV_ADDR..KV_ADDR + KV_SIZE),
    };
    areas && basic(a) == basic(b)
}

/// What [`restore_secrets`] put back, by kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Restored {
    pub traffic_keys: usize,
    pub system_secrets: usize,
    pub privacy_keys: usize,
}

/// Why a model's secrets could not be put back. The text names the record (algorithm and ID, system number), never
/// its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotRestored {
    Mismatch(String),
}

impl std::fmt::Display for NotRestored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotRestored::Mismatch(what) => write!(f, "no matching secret in the source: {what}"),
        }
    }
}

impl std::error::Error for NotRestored {}

/// The inverse of [`without_secrets`] on a model: puts back, from the decoded `from`, every secret `without_secrets`
/// takes out, so a draft saved without them can be written again.
///
/// - Traffic keys, matched by algorithm and ID: a key of the model with no bytes takes the bytes of `from`'s key; a
///   key of `from` the model lacks is added (a draft file cannot carry a key, so the stripped model has none). A key
///   of the model with no bytes and no match in `from` is a mismatch.
/// - System secrets, by system number and type: a system of the model with no secret takes `from`'s, when `from`'s
///   system of that number has the same type; a system of that number with a secret and another type is a mismatch,
///   and a system `from` does not have is left alone.
/// - Channel Basic Privacy keys, by channel number: a Basic-privacy channel takes the key of `from`'s channel of
///   that number when that one is Basic too; the records of deleted channels in the base image the same way.
/// - Records of the secret families come back into the settings area as they were, so the ones the model does not
///   decode (an algorithm it does not know, a secret of no system) and the bytes a record carries past its key
///   survive.
///
/// All or nothing: on `Err` the model is as it was.
pub fn restore_secrets(cp: &mut Codeplug, from: &Image) -> Result<Restored, NotRestored> {
    let src = decode(from, cp.family);
    let mut w = cp.clone();
    let mut done = Restored::default();

    // upstream's traffic keys, per system: matched by system number, type and key ID
    for s in &mut w.systems {
        let Some(m) = src.systems.iter().find(|m| m.number == s.number) else {
            continue;
        };
        let theirs = m.traffic_keys();
        if theirs.is_empty() {
            continue;
        }
        if m.type_id != s.type_id {
            return Err(NotRestored::Mismatch(format!(
                "system {} traffic keys (the source's system of that number is another type)",
                s.number
            )));
        }
        let number = s.number;
        for k in s.traffic_keys_mut().iter_mut().filter(|k| !k.has_secret()) {
            let Some(t) = theirs.iter().find(|t| t.id == k.id) else {
                return Err(NotRestored::Mismatch(format!(
                    "system {number} traffic key id {}",
                    k.id
                )));
            };
            k.set_secret(t.secret().clone());
            done.traffic_keys += 1;
        }
        for t in theirs {
            if s.traffic_keys().iter().any(|k| k.id == t.id) {
                continue;
            }
            let held = s
                .traffic_keys()
                .iter()
                .any(|k| k.slot.is_some() && k.slot == t.slot);
            let mut add = t.clone();
            if held {
                add.slot = None;
            }
            s.traffic_keys_mut().push(add);
            done.traffic_keys += 1;
        }
    }

    // traffic keys
    for k in &mut w.keyring.keys {
        if k.is_valid() {
            continue;
        }
        let Some(m) = src
            .keyring
            .keys
            .iter()
            .find(|m| m.alg == k.alg && m.id == k.id)
        else {
            return Err(NotRestored::Mismatch(format!(
                "traffic key {} id {}",
                k.alg.token(),
                k.id
            )));
        };
        k.bytes = m.bytes.clone();
        done.traffic_keys += 1;
    }
    for m in &src.keyring.keys {
        if w.keyring
            .keys
            .iter()
            .any(|k| k.alg == m.alg && k.id == m.id)
        {
            continue;
        }
        let mut add = m.clone();
        if add.slot.is_some_and(|s| {
            w.keyring.keys.iter().any(|k| k.slot == Some(s))
                || w.keyring.keys.len() >= usize::from(KEY_MAX)
        }) {
            add.slot = None;
        }
        w.keyring.keys.push(add);
        done.traffic_keys += 1;
    }

    // system secrets
    for s in &mut w.systems {
        let Some(m) = src.systems.iter().find(|m| m.number == s.number) else {
            continue;
        };
        if !m.has_secret() || s.has_secret() {
            continue;
        }
        if m.type_id != s.type_id {
            return Err(NotRestored::Mismatch(format!(
                "system {} secret (the source's system of that number is another type)",
                s.number
            )));
        }
        s.set_secret(m.secret().clone());
        done.system_secrets += 1;
    }

    // channel Basic Privacy keys: the model's channels, then every record of the base image
    for e in &mut w.channels {
        let n = e.channel.number;
        let Some(p) = e.channel.privacy.as_mut() else {
            continue;
        };
        if p.kind != PrivacyKind::Basic {
            continue;
        }
        let from_key = src
            .channels
            .iter()
            .find(|c| c.channel.number == n)
            .and_then(|c| c.channel.privacy)
            .filter(|q| q.kind == PrivacyKind::Basic);
        if let Some(q) = from_key {
            p.key = q.key;
            done.privacy_keys += 1;
        }
    }
    for n in 1..=MAX_CHANNELS {
        let at = channel_offset(n).2;
        let (Some(have), Some(was)) = (
            w.base.bytes().get(at..at + CH_SIZE),
            from.bytes().get(at..at + CH_SIZE),
        ) else {
            continue;
        };
        if is_dmr_basic(have) && is_dmr_basic(was) {
            let key = was[BASIC_KEY_OFFSET];
            w.base.bytes_mut()[at + BASIC_KEY_OFFSET] = key;
        }
    }

    // the records themselves, back in the settings area: the ones the model does not decode, and the tail a decoded
    // record may carry past its key (`apply_keyring` and `apply_systems` write over a record they hold and keep what
    // follows the key). One a restored key or secret does not claim is dropped on encode as it is without the
    // restore (a deleted system's secret, a key the model no longer has).
    if w.kv.state == AreaState::Valid && src.kv.state == AreaState::Valid {
        // in the source's order, so the area stores what it stored: the model's records stay where they are, a
        // secret it lacks goes where the source had it
        let mut rest = std::mem::take(&mut w.kv.entries);
        let mut merged = Vec::with_capacity(rest.len());
        for (k, v) in dedupe(&src.kv.entries) {
            if let Some(i) = rest.iter().position(|(x, _)| *x == k) {
                merged.push(rest.remove(i));
            } else if is_secret_key(k) {
                merged.push((k, v));
            }
        }
        merged.extend(rest);
        w.kv.entries = merged;
    }

    *cp = w;
    Ok(done)
}

/// A model with no secret in it: the keyring's keys emptied (slot, algorithm, id and flags stay), every system's
/// secret cleared, every DMR Basic Privacy key zeroed, and the image and settings area it was decoded from stripped
/// as [`without_secrets`] strips them. It is **never encoded** (`encode`, `encode_in_place` and `encode_checked` refuse
/// it with `EncodeError::Redacted`): its image would lack the secrets. The export of a live model is
/// `without_secrets(&encode(&live), family)`, which the in-crate test `redacted_model_equals_without_secrets_of_the_live_encode`
/// proves equal to what the redacted model would encode to.
///
/// `show --json` and every export go through this.
pub fn redacted(cp: &Codeplug) -> Codeplug {
    let mut r = cp.clone();
    for k in &mut r.keyring.keys {
        k.clear_bytes();
    }
    for s in &mut r.systems {
        s.clear_secret();
        for k in s.traffic_keys_mut() {
            k.set_secret(TrafficSecret::None);
        }
    }
    for e in &mut r.channels {
        if let Some(p) = e.channel.privacy.as_mut()
            && p.kind == PrivacyKind::Basic
        {
            p.key = 0;
        }
    }
    r.base = without_secrets(&cp.base, cp.family);
    r.redacted = true;
    if r.kv.state == AreaState::Valid {
        r.kv.entries.retain(|(k, _)| !is_secret_key(*k));
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{decode, encode};

    const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
    const MODES_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

    /// The first bytes of the fake secrets modes-corpus.mjs writes (key patterns, repeated to length).
    const FAKES: [&[u8]; 9] = [
        &[0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A],
        &[0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5],
        &[0xA5, 0x5A, 0xC3, 0x3C, 0xA5, 0x5A, 0xC3, 0x3C],
        &[0xB1, 0x1B, 0xB1, 0x1B, 0xB1, 0x1B, 0xB1, 0x1B],
        &[0xD3, 0x3D, 0xD3, 0x3D, 0xD3, 0x3D, 0xD3, 0x3D],
        &[0xE7, 0x7E, 0xE7, 0x7E, 0xE7, 0x7E, 0xE7, 0x7E],
        &[0x9C, 0xC9, 0x9C, 0xC9, 0x9C, 0xC9, 0x9C, 0xC9],
        &[0x6F, 0xF6, 0x6F, 0xF6, 0x6F, 0xF6, 0x6F, 0xF6],
        &[0xC4, 0x4C, 0xC4, 0x4C, 0xC4, 0x4C, 0xC4, 0x4C],
    ];

    fn leaked(hay: &[u8]) -> usize {
        FAKES
            .iter()
            .filter(|n| hay.windows(n.len()).any(|w| w == **n))
            .count()
    }

    /// A redacted model is never encoded by the public API, but what it would encode to must be exactly the web
    /// app's `withoutSecrets` of the live encode: the property that makes `redacted` a faithful redaction. The flag
    /// is cleared on a clone, here only (it is `pub(crate)`); no public path encodes a redacted model.
    #[test]
    fn redacted_model_equals_without_secrets_of_the_live_encode() {
        for (name, bytes) in [("corpus", CORPUS), ("modes-corpus", MODES_CORPUS)] {
            let live = decode(&Image::from_bytes(bytes), Family::Fork);
            let want = without_secrets(&encode(&live).expect("live encodes"), Family::Fork);
            let mut clone = redacted(&live);
            assert!(clone.redacted && encode(&clone).is_err());
            clone.redacted = false;
            let got = encode(&clone).expect("the flag-cleared clone encodes");
            assert!(
                got == want,
                "{name}: encode(redacted) differs from without_secrets(encode(live))"
            );
            // the live encode carries the fakes (positive control, modes corpus); the redacted one none
            if name == "modes-corpus" {
                assert!(leaked(encode(&live).unwrap().bytes()) > 0, "no control");
            }
            assert_eq!(
                leaked(got.bytes()),
                0,
                "{name}: a secret survived redaction"
            );
        }
    }
}
