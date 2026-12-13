//! The settings area (RFKV, EEPROM 0xE000) as a write sends it: the web app's merge of the file's area with the radio's
//! (kv.js `areaForWrite`, editor/files.js `stockAesAreaForWrite`, and the choice editor/app.js :1149-1157 makes between
//! them), and a model of the firmware's keep rule (`codeplug_kv.c` `codeplug_kv_keep`) so a write the radio would ACK and
//! silently not apply is refused before anything is sent.
//!
//! What the web app does, and this does byte for byte (conformance/codeplug/kvmerge-cases.json is made by its own
//! functions): the JS functions change the file's bytes in place and return nothing (or a problem); here the result is
//! an [`AreaChoice`], which [`apply_area`] puts into the image to plan from.
//!
//! - The radio's area is of a newer version, or the edit left the area as the base had it, or the file's area is not
//!   valid: the radio's, as it is ([`AreaChoice::Radio`]). A file without an area never erases the radio's keys.
//! - The edit changed the area and the radio has a valid one: the radio's with only the keys the edit changed, set or
//!   removed ([`AreaChoice::Merged`]). A key the radio's menu changed since the file was read keeps the radio's value.
//! - The radio has no valid area, or no base is known (a file sent as it is): the file's ([`AreaChoice::File`]).
//!
//! Secrets: the area holds the radio's traffic keys. Nothing here formats an area's bytes: `Debug` and `Display` of
//! every type show states, sizes and IDs only.
use std::collections::HashSet;
use std::fmt;

use crate::family::Family;
use crate::image::Image;
use crate::keyring::{KEY_BASE, KEY_MAX};
use crate::kv::{
    AreaFull, AreaState, KV_ADDR, KV_SIZE, KvArea, dedupe, encode_area, get_value, parse_area,
};
use crate::model::Codeplug;
use crate::tags::TAG_KEY_BASE;

type Sector = [u8; KV_SIZE];
type Entries = Vec<(u16, Vec<u8>)>;

/// The `alg` byte of a DMR AES-256 key record (channelmodes.js `KEY_ALGS`, "dmr").
const ALG_DMR_AES: u8 = 0x25;
/// A key record's header: ring marker, alg, id (2), flags.
const KEY_HDR: usize = 5;

/// Which area a write sends.
#[derive(Clone, PartialEq, Eq)]
pub enum AreaChoice {
    /// The radio's area, as it is.
    Radio,
    /// The file's area, as it is.
    File,
    /// The sector the merge made: the radio's area with the edit's keys (`KV_SIZE` bytes).
    Merged(Vec<u8>),
}

/// The variant only: a merged sector holds the radio's keys.
impl fmt::Debug for AreaChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AreaChoice::Radio => f.write_str("AreaChoice::Radio"),
            AreaChoice::File => f.write_str("AreaChoice::File"),
            AreaChoice::Merged(b) => write!(f, "AreaChoice::Merged({} bytes)", b.len()),
        }
    }
}

/// Why a write's settings area cannot be made. The first two are `stockAesAreaForWrite`'s problems (the web app's
/// `editor.stock_aes.*` messages); the others are the `RangeError`s the web app throws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AreaConflict {
    /// The radio's area is of a newer version and cannot take the file's AES keys (`radio_area`).
    RadioArea,
    /// Writing would replace the radio's AES-256 key with this encryption ID (`radio_conflict`).
    RadioConflict { id: u16 },
    /// The merged entries do not fit the sector ("codeplug settings area full").
    Full,
    /// The file carries channel-mode tags to write and the radio's area is of a newer version ("Newer codeplug settings
    /// area; cannot write channel modes safely").
    NewerWithModes,
}

impl fmt::Display for AreaConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AreaConflict::RadioArea => {
                f.write_str("This radio\u{2019}s keyring cannot accept the imported AES-256 keys.")
            }
            AreaConflict::RadioConflict { id } => write!(
                f,
                "Writing would replace a destination AES-256 key with Encryption ID {id}. Resolve the keyring conflict first."
            ),
            AreaConflict::Full => f.write_str("codeplug settings area full"),
            AreaConflict::NewerWithModes => {
                f.write_str("Newer codeplug settings area; cannot write channel modes safely")
            }
        }
    }
}
impl std::error::Error for AreaConflict {}

impl From<AreaFull> for AreaConflict {
    fn from(_: AreaFull) -> Self {
        AreaConflict::Full
    }
}

fn sector_of(img: &Image) -> Sector {
    img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE]
        .try_into()
        .expect("an image holds the settings sector")
}

/// The sector the choice leaves in the image (`file` is the image's own sector, `radio` the radio's).
fn resolve(choice: &AreaChoice, file: &Sector, radio: &Sector) -> Sector {
    match choice {
        AreaChoice::Radio => *radio,
        AreaChoice::File => *file,
        AreaChoice::Merged(b) => b[..].try_into().expect("a merged area is one sector"),
    }
}

/// kv.js `putArea`: the entries written as the sector's area (its header kept when valid); a `Newer` area is left alone.
fn put_area(sector: &mut Sector, entries: &[(u16, Vec<u8>)]) -> Result<(), AreaFull> {
    if parse_area(sector).state == AreaState::Newer {
        return Ok(());
    }
    let area = KvArea {
        state: AreaState::Valid,
        header: Vec::new(),
        entries: entries.to_vec(),
    };
    *sector = encode_area(&area, sector)?;
    Ok(())
}

/// kv.js `areaForWrite` on the settings sectors. `base` is the sector of the image the editor opened, if any.
fn choose_sector(
    file: &Sector,
    radio: &Sector,
    base: Option<&Sector>,
    force_keys: &[u16],
) -> Result<AreaChoice, AreaConflict> {
    let (f, r) = (parse_area(file), parse_area(radio));
    let forced: HashSet<u16> = force_keys
        .iter()
        .copied()
        .filter(|k| get_value(&f.entries, *k).is_some())
        .collect();
    if r.state == AreaState::Newer && !forced.is_empty() {
        return Err(AreaConflict::NewerWithModes);
    }
    let edited = !forced.is_empty() || base.is_none_or(|b| file != b);
    if r.state == AreaState::Newer || !edited || f.state != AreaState::Valid {
        return Ok(AreaChoice::Radio);
    }
    let Some(base) = base else {
        return Ok(AreaChoice::File);
    };
    if r.state != AreaState::Valid {
        return Ok(AreaChoice::File);
    }
    let was = parse_area(base).entries;
    let mut entries = dedupe(&r.entries);
    // the keys of the base's area, then of the file's, each once, in that order
    let mut seen = HashSet::new();
    let keys: Vec<u16> = was
        .iter()
        .chain(f.entries.iter())
        .map(|(k, _)| *k)
        .filter(|k| seen.insert(*k))
        .collect();
    for key in keys {
        let now = get_value(&f.entries, key);
        if !forced.contains(&key) && get_value(&was, key) == now {
            continue;
        }
        entries = match now {
            None => entries.into_iter().filter(|(k, _)| *k != key).collect(),
            Some(v) => set_value(entries, key, v),
        };
    }
    let area = KvArea {
        state: AreaState::Valid,
        header: Vec::new(),
        entries,
    };
    Ok(AreaChoice::Merged(encode_area(&area, radio)?.to_vec()))
}

/// kv.js `setValue`: replaced in place, appended when new, later entries of the key dropped.
fn set_value(entries: Entries, key: u16, value: &[u8]) -> Entries {
    let mut out = Vec::with_capacity(entries.len() + 1);
    let mut done = false;
    for (k, v) in entries {
        if k != key {
            out.push((k, v));
        } else if !done {
            out.push((key, value.to_vec()));
            done = true;
        }
    }
    if !done {
        out.push((key, value.to_vec()));
    }
    out
}

/// kv.js `areaForWrite` (:244-271): which settings area a write sends.
///
/// - `file` is the image to write; `radio` a fresh read of the radio; `base` the image the editor opened, or `None`
///   when none is known (a file sent as it is);
/// - `force_keys` are the keys that travel even when the edit left the area as the base had it (the channel-mode tags of
///   a file that is not a snapshot of the target radio, see [`choose_area`]). A key the file's area does not hold is not
///   forced.
///
/// Errors where the web app throws a `RangeError`: forced keys with a radio area of a newer version
/// ([`AreaConflict::NewerWithModes`]), and a merge that does not fit ([`AreaConflict::Full`]).
///
/// The ruling gave `base: &Image` and no error; the web app passes `undefined` for a base it does not have and throws,
/// and the result must match what it sends, so both are modelled.
///
/// `family` is the merge policy: the fork's forces keys; upstream's `areaForWrite` (kv.js at dd35ee19e) has no forced
/// keys at all (`force_keys` is ignored), and instead its editor clears the baseline (`base` `None`) when a file is
/// opened or the destination radio changes, so the file's whole valid area goes ([`choose_area`]).
pub fn area_for_write(
    file: &Image,
    radio: &Image,
    base: Option<&Image>,
    force_keys: &[u16],
    family: Family,
) -> Result<AreaChoice, AreaConflict> {
    let force: &[u16] = match family {
        Family::Fork => force_keys,
        Family::Upstream => &[],
    };
    choose_sector(
        &sector_of(file),
        &sector_of(radio),
        base.map(sector_of).as_ref(),
        force,
    )
}

/// Put the choice into `want`, the image the plan compares with the radio's (`radio` is the radio's read).
pub fn apply_area(want: &mut Image, choice: &AreaChoice, radio: &Image) {
    let sector = resolve(choice, &sector_of(want), &sector_of(radio));
    want.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&sector);
}

/// A DMR AES-256 traffic key record of the keyring (files.js `isAes`).
fn is_aes((key, value): &(u16, Vec<u8>)) -> bool {
    (KEY_BASE..KEY_BASE + KEY_MAX).contains(key)
        && value.len() >= KEY_HDR
        && value[0] == 0xFF
        && value[1] == ALG_DMR_AES
}

fn id_of(e: &(u16, Vec<u8>)) -> u16 {
    u16::from(e.1[2]) | u16::from(e.1[3]) << 8
}

/// editor/files.js `stockAesAreaForWrite` (:131-173): the settings area of a write whose file brought AES-256 keys
/// (a stock DM-32UV codeplug). The keys follow their on-air IDs, not the ring slots a fresh file happened to use; the
/// radio's other keys are kept, and an ID that clashes is refused before any write.
///
/// - No AES key in the file: [`area_for_write`]'s choice, with no forced keys.
/// - The radio's area is of a newer version: [`AreaConflict::RadioArea`].
/// - A file key whose ID the radio holds twice, or once with another key (the bytes after the 5-byte record header):
///   [`AreaConflict::RadioConflict`] with the ID. A key the radio holds already is not added.
/// - The merge (with the AES keys taken out of the file's and the base's areas) changing or dropping one of the radio's
///   AES records: [`AreaConflict::RadioConflict`] with that record's ID.
/// - The new keys go to the first free slots from the ring's start; none free: [`AreaConflict::RadioArea`]. (The ring
///   is `KEY_MAX` = 0x400 slots, not 16: a 4 KB area cannot hold that many records, so the merged area is full first
///   and [`AreaConflict::Full`] is what a fuller ring gives.)
///
/// The result is always [`AreaChoice::Merged`] when a key came with the file.
///
/// The path is the fork editor's (its keyring of system 0xFF); upstream's editor has no stock-AES migration, so for
/// `Family::Upstream` this is upstream's plain [`area_for_write`].
pub fn stock_aes_area_for_write(
    file: &Image,
    radio: &Image,
    base: Option<&Image>,
    family: Family,
) -> Result<AreaChoice, AreaConflict> {
    if family == Family::Upstream {
        return area_for_write(file, radio, base, &[], family);
    }
    let file_sector = sector_of(file);
    let radio_sector = sector_of(radio);
    let f = parse_area(&file_sector);
    let incoming: Vec<&(u16, Vec<u8>)> = f.entries.iter().filter(|e| is_aes(e)).collect();
    if incoming.is_empty() {
        return choose_sector(
            &file_sector,
            &radio_sector,
            base.map(sector_of).as_ref(),
            &[],
        );
    }
    let existing = parse_area(&radio_sector);
    if existing.state == AreaState::Newer {
        return Err(AreaConflict::RadioArea);
    }
    let current: Vec<&(u16, Vec<u8>)> = existing.entries.iter().filter(|e| is_aes(e)).collect();
    let mut add = Vec::new();
    for e in &incoming {
        let id = id_of(e);
        let matches: Vec<_> = current.iter().filter(|k| id_of(k) == id).collect();
        if matches.len() > 1 || (matches.len() == 1 && matches[0].1[KEY_HDR..] != e.1[KEY_HDR..]) {
            return Err(AreaConflict::RadioConflict { id });
        }
        if matches.is_empty() {
            add.push(*e);
        }
    }
    let not_aes =
        |es: &[(u16, Vec<u8>)]| -> Entries { es.iter().filter(|e| !is_aes(e)).cloned().collect() };
    let mut staged = file_sector;
    put_area(&mut staged, &not_aes(&f.entries))?;
    let mut prior = base.map(sector_of);
    if let Some(p) = prior.as_mut() {
        let a = parse_area(p);
        if a.state == AreaState::Valid {
            put_area(p, &not_aes(&a.entries))?;
        }
    }
    let choice = choose_sector(&staged, &radio_sector, prior.as_ref(), &[])?;
    staged = resolve(&choice, &staged, &radio_sector);
    let mut merged = parse_area(&staged).entries;
    for e in &current {
        match merged.iter().find(|(k, _)| *k == e.0) {
            Some((_, v)) if *v == e.1 => {}
            _ => return Err(AreaConflict::RadioConflict { id: id_of(e) }),
        }
    }
    let used: HashSet<u16> = merged.iter().map(|(k, _)| *k).collect();
    let mut slot = KEY_BASE;
    for e in add {
        while used.contains(&slot) {
            // unreachable in practice: a 4 KB area holds fewer than KEY_MAX entries, so a free slot is found first
            slot = slot.checked_add(1).ok_or(AreaConflict::RadioArea)?;
        }
        if slot >= KEY_BASE + KEY_MAX {
            return Err(AreaConflict::RadioArea);
        }
        merged.push((slot, e.1.clone()));
        slot = slot.checked_add(1).ok_or(AreaConflict::RadioArea)?; // as above, unreachable
    }
    put_area(&mut staged, &merged)?;
    Ok(AreaChoice::Merged(staged.to_vec()))
}

/// Where a model came from, for [`choose_area`]: editor/app.js `S.fromRadio` and `S.stockAes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AreaOrigin {
    /// The model was read from the radio (`S.fromRadio`): a snapshot of the target, so no tag is forced.
    pub from_radio: bool,
    /// The model came from a stock DM-32UV codeplug whose AES keys were migrated (`S.stockAes`, set when the editor
    /// opens a stock `.data` file with AES keys and the user chose to bring them): the keys follow their IDs.
    pub stock_aes: bool,
}

/// The channel-mode tag keys a write forces (editor/app.js :1155): every numbered channel of a kind with no system
/// link of its own, tag key `0x0400 + number - 1`.
///
/// The fork's policy only: an upstream model forces nothing.
pub fn forced_tags(model: &Codeplug) -> Vec<u16> {
    if model.family() == Family::Upstream {
        return Vec::new();
    }
    model
        .channels()
        .iter()
        .filter(|c| {
            c.kind_id().is_some_and(|k| k != 0) && c.channel.number() != 0 && c.system().is_none()
        })
        .map(|c| TAG_KEY_BASE + c.channel.number() - 1)
        .collect()
}

/// editor/app.js :1149-1157: the settings area a write sends, for the model being written.
///
/// - `origin.stock_aes`: [`stock_aes_area_for_write`] (the file's AES keys follow their IDs);
/// - otherwise [`area_for_write`], forcing the channel-mode tags of a file that is not a snapshot of the radio
///   (`!origin.from_radio`): "an opened file is not a snapshot of the target radio", so its live standalone mode tags
///   travel with its channel records.
///
/// `file` is the image to write (the model encoded), `base` the model's own base. The caller applies the choice with
/// [`apply_area`] before planning.
pub fn choose_area(
    model: &Codeplug,
    file: &Image,
    radio: &Image,
    origin: AreaOrigin,
) -> Result<AreaChoice, AreaConflict> {
    // upstream's editor clears its baseline when it opens a file (or a draft, or the radio changes): the file's whole
    // valid area goes; a radio read keeps its baseline
    let base = match model.family() {
        Family::Upstream if !origin.from_radio => None,
        _ => Some(model.base()),
    };
    if origin.stock_aes {
        stock_aes_area_for_write(file, radio, base, model.family())
    } else {
        let force = if origin.from_radio {
            Vec::new()
        } else {
            forced_tags(model)
        };
        area_for_write(file, radio, base, &force, model.family())
    }
}

// ---- the firmware's keep rule ----

/// The state of a sector as the firmware's `header()` and `codeplug_kv_check()` see it (codeplug_kv.c :33-51, :54-66,
/// :107-117). Only `Valid` and `Newer` decide the keep rule; `Empty` and `Bad` are told apart as the firmware does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FwState {
    Empty,
    Bad,
    Valid,
    Newer,
}

fn le16(b: &[u8], o: usize) -> usize {
    usize::from(b[o]) | usize::from(b[o + 1]) << 8
}

fn fw_check(s: &[u8]) -> FwState {
    const HDR: usize = 16; // CODEPLUG_KV_HDR
    // header() :35-42: not the magic: erased header bytes are empty, anything else bad
    if s[..4] != *b"RFKV" {
        return if s[..HDR].iter().all(|&x| x == 0xFF) {
            FwState::Empty
        } else {
            FwState::Bad
        };
    }
    // :43-46
    if s[4] != 1 {
        return if s[4] > 1 {
            FwState::Newer
        } else {
            FwState::Bad
        };
    }
    // :47-50
    let (hdr, len) = (usize::from(s[5]), le16(s, 6));
    if hdr < HDR || hdr + len > KV_SIZE {
        return FwState::Bad;
    }
    // codeplug_kv_check :115: the CRC, then walk_ok :54-66
    let data = &s[hdr..hdr + len];
    let crc = u32::from_le_bytes([s[8], s[9], s[10], s[11]]);
    if crate::kv::crc32(data) != crc {
        return FwState::Bad;
    }
    let mut at = 0;
    while at < len {
        if len - at < 4 || le16(data, at + 2) > len - at - 4 {
            return FwState::Bad;
        }
        at += 4 + le16(data, at + 2);
    }
    FwState::Valid
}

/// Whether the firmware would ACK a commit of `new_area` over `radio_area` and not write it (`codeplug_kv_keep`,
/// codeplug_kv.c :229-240, used by `codeplug_kv_commit` :242-245: `keep || storage_sector_write`):
///
/// - the radio's area is of a newer version (`CODEPLUG_KV_NEWER`): kept, whatever the new one is; or
/// - the radio's area is valid and the new sector is not (`codeplug_kv_check(sector) != CODEPLUG_KV_VALID`): kept, so
///   a commit never makes a valid area invalid.
///
/// Anything else is written: over an empty or bad area, or a valid one with a valid one. Both are the 4 KB sector at
/// 0xE000 (`KV_SIZE` bytes). The firmware's other early return (`area_addr` fails: another sector, or a foreign
/// codeplug in the open-firmware area, "written as they come") is not modelled: the caller asks only about the
/// settings sector, and a foreign codeplug is a stage-4 gate elsewhere.
///
/// A slice that is not a whole sector is answered `true` (kept): the question is whether to refuse, and a sector the
/// firmware could not read cannot be committed.
pub fn firmware_would_keep(radio_area: &[u8], new_area: &[u8]) -> bool {
    if radio_area.len() != KV_SIZE || new_area.len() != KV_SIZE {
        return true;
    }
    let radio = fw_check(radio_area);
    radio == FwState::Newer || (radio == FwState::Valid && fw_check(new_area) != FwState::Valid)
}

/// Whether a write that sends `want` over `radio` would have the firmware ACK its settings-sector commit and not write
/// it. The firmware only judges a sector that is committed (`codeplug_kv_commit`), so a sector `want` holds as the radio
/// does is not sent, and nothing is predicted for it: `false`. Otherwise [`firmware_would_keep`].
///
/// Call it with the image the plan is made from, after [`apply_area`]. Then the plan includes the 0xE000 sector exactly
/// when its bytes differ (the whole sector is an editor region, outside `KEEP_OUT`), which is what this tests. No
/// output of the merge can be kept: `Radio` leaves the sector as the radio's (not sent), `File` is chosen only over a
/// radio area that is not valid, and `Merged` is a valid area; so this is a backstop for a want that did not go through
/// the merge.
pub fn image_would_keep(radio: &Image, want: &Image) -> bool {
    let (r, w) = (
        &radio.bytes()[KV_ADDR..KV_ADDR + KV_SIZE],
        &want.bytes()[KV_ADDR..KV_ADDR + KV_SIZE],
    );
    r != w && firmware_would_keep(r, w)
}

/// How a write changes one of the radio's traffic keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyChangeKind {
    /// The radio holds the key and the merged area does not.
    Deleted,
    /// The record at the slot is different in the merged area (another key, ID, algorithm or flags).
    Replaced,
    /// The merged area holds a key record where the radio had none.
    Added,
}

/// A traffic key a write adds, deletes or replaces, named by its algorithm byte and encryption ID. No key bytes.
/// `Deleted` and `Replaced` name the radio's key; `Added` the new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyChange {
    /// The record's algorithm byte (0x25 DMR AES-256, 0x84 P25 AES, ...; see [`crate::keyring::KeyAlg`]).
    pub alg: u8,
    pub id: u16,
    pub kind: KeyChangeKind,
}

/// The keyring records of the radio's area that `merged_area` (a settings sector) deletes or replaces, and the ones it
/// adds, by slot. Records are the keyring family (`KEY_BASE..+KEY_MAX`) with a 5-byte header (`FF alg id flags`); the
/// first entry of a key counts, as everywhere. A radio area that is not valid has no records; a `merged_area` that is
/// not one sector or not valid reads as none, so every radio key is `Deleted`.
///
/// The traffic-key family and the record header are the same in both families (the fork's keyring: system 0xFF;
/// upstream's per-system keys: the system's index in byte 0), so `_family` changes nothing; it names whose keys these
/// are.
pub fn key_changes(radio: &Image, merged_area: &[u8], _family: Family) -> Vec<KeyChange> {
    let ring = |a: KvArea| -> Entries {
        dedupe(&a.entries)
            .into_iter()
            .filter(|(k, v)| (KEY_BASE..KEY_BASE + KEY_MAX).contains(k) && v.len() >= KEY_HDR)
            .collect()
    };
    let before = ring(parse_area(&sector_of(radio)));
    let after = match <&Sector>::try_from(merged_area) {
        Ok(s) => ring(parse_area(s)),
        Err(_) => Vec::new(),
    };
    let named = |v: &[u8], kind| KeyChange {
        alg: v[1],
        id: u16::from(v[2]) | u16::from(v[3]) << 8,
        kind,
    };
    let mut out: Vec<(u16, KeyChange)> = Vec::new();
    for (k, v) in &before {
        match after.iter().find(|(a, _)| a == k) {
            None => out.push((*k, named(v, KeyChangeKind::Deleted))),
            Some((_, w)) if w != v => out.push((*k, named(v, KeyChangeKind::Replaced))),
            Some(_) => {}
        }
    }
    for (k, w) in &after {
        if !before.iter().any(|(b, _)| b == k) {
            out.push((*k, named(w, KeyChangeKind::Added)));
        }
    }
    out.sort_by_key(|(k, _)| *k);
    out.into_iter().map(|(_, c)| c).collect()
}
