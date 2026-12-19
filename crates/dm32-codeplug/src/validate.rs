//! `validate`: model.js `validate` (:312-390), channelmodes.js `validateModes` (:440-515) and every kind's and
//! system type's `validate`, ported check for check, in the web app's order, with its level, table, item, field, code
//! and params. `encode_checked` is the save path: it refuses on errors, as the editor's Save and Write do
//! (app.js:720-724, :1116-1120); warnings never block.
//!
//! # Never validate a redacted model
//!
//! **`validate(&redacted(cp), ..)` is wrong, always.** A redacted keyring holds no key bytes, so it raises `key_bad`
//! for every key, and `nxdn_scrambler_key_missing` for every transmitting scrambler channel, by construction. Validate
//! the live model; apply `without_secrets` / `redacted` only to what leaves the process (exports, `show`). The test
//! `redacted_model_raises_key_errors` pins the hazard.
//!
//! # What the model does not hold
//!
//! The web app's `validate` also reads parts of the model this crate does not carry as editable fields: the general
//! settings area's scalar and signaling-record keys and the startup image. [`Extras`] is that part, read from the
//! settings area ([`Extras::of`], which is exactly what the web app's decode puts in `m.general`). [`validate_with`]
//! takes it explicitly so a caller (or a test) can hold edited values. The DTMF contacts and APRS configurations are
//! the model's own (`Codeplug::dtmf_contacts`, `Codeplug::aprs`), which CSV import edits.
//!
//! # Names
//!
//! [`Problem`] and [`Level`] here are the web app's problem object. They are not [`crate::modes::Problem`], which is
//! what a kind's or system type's own `validate` reports (no table, no item); [`validate`] converts those.
//!
//! # `item`
//!
//! JS puts the record **object** in `item` (the Problems tab reads `item.number` and `item.name`). Here `item` is the
//! record's number (a zone has none: its `slot`), `None` when the problem has no record or the record has no number.
//! `index` (not serialised) is the record's position in its table, which tells apart records that share a number or
//! have none.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::family::Family;
use crate::fields::{Tone, name_bytes};
use crate::image::Image;
use crate::integrity::IntegrityProblem;
use crate::keyring::KeyAlg;
use crate::kv::{AreaState, get_value};
use crate::messages::{field_text, problem_text};
use crate::model::{Codeplug, EncodeError, mode_area_use};
use crate::modes::{EntryRef, KindCtx, kind_codec, system_type};
use crate::records::valid_dtmf;
use crate::systems::{FallbackRef, System, identity_key};
use crate::tags::Kind;

/// A problem's level: JS `"error"` or `"warning"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Error,
    Warning,
}

/// A problem's table, as the JS names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ProblemTable {
    #[serde(rename = "general")]
    General,
    #[serde(rename = "channels")]
    Channels,
    #[serde(rename = "zones")]
    Zones,
    #[serde(rename = "contacts")]
    Contacts,
    #[serde(rename = "rxLists")]
    RxLists,
    #[serde(rename = "dtmfContacts")]
    DtmfContacts,
    #[serde(rename = "aprs")]
    Aprs,
    #[serde(rename = "systems")]
    Systems,
}

impl ProblemTable {
    /// The JS table name (also the key of `editor.tab.<table>`).
    pub fn name(self) -> &'static str {
        match self {
            ProblemTable::General => "general",
            ProblemTable::Channels => "channels",
            ProblemTable::Zones => "zones",
            ProblemTable::Contacts => "contacts",
            ProblemTable::RxLists => "rxLists",
            ProblemTable::DtmfContacts => "dtmfContacts",
            ProblemTable::Aprs => "aprs",
            ProblemTable::Systems => "systems",
        }
    }
}

/// One problem, serialised as the JS problem object `{level, table, item, field, code, params}`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Problem {
    pub level: Level,
    pub table: ProblemTable,
    /// The record's number (a zone's slot); `None` when there is no record or it has no number.
    pub item: Option<u16>,
    pub field: Option<String>,
    pub code: String,
    /// Always an object (JS `{}` when there are no extras).
    pub params: Value,
    /// The record's position in its table; not part of the JS object.
    #[serde(skip)]
    pub index: Option<usize>,
    /// The family whose editor's words [`message`] uses (the model's); not part of the JS object.
    #[serde(skip)]
    pub family: Family,
}

/// What `validate` is told about the radio (JS `{bands, features}`): the connected radio's bands (inclusive
/// `[lo, hi]` Hz ranges; `None`: no out-of-band check) and firmware features (a comma list; `None`: no radio, so no
/// mode is "not in the radio").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ValidateOpts {
    pub bands: Option<Vec<(u32, u32)>>,
    pub features: Option<String>,
}

impl ValidateOpts {
    /// What the editor passes for a DM-32 with no radio connected, which is every Save of a file and every offline
    /// session: app.js:123 `validate(S.model, { bands: S.conn?.radio?.bands_hz || null, features: features() })`.
    /// `features()` (app.js:127-129) is `S.conn ? S.conn.probe?.features ?? "" : null`, so `null` without a
    /// connection. `bands_hz` exists nowhere in the web app's data (`radios.json` and `flash-boards.json` carry the
    /// DM-32's bands only as the text `"136-174 / 400-480 MHz"`), so `bands` is `null` even with a radio connected: the
    /// editor never warns `out_of_band` for a DM-32.
    pub fn dm32_default() -> Self {
        Self::default()
    }

    /// The same with a radio connected: its probe's features (a comma list, `""` when the probe reports none, which
    /// warns `mode_not_in_radio` for every channel of a kind).
    pub fn connected(features: &str) -> Self {
        Self {
            bands: None,
            features: Some(features.to_string()),
        }
    }
}

// --- the parts of the model the crate does not carry as fields ---

/// A value of a settings-area scalar key (JS `g[row.name]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AreaValue {
    Int(i64),
    Bool(bool),
}

/// A signaling-tone record (JS `{dmr, fm, hz: [10], ms: [10]}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigRecord {
    pub dmr: i64,
    pub fm: i64,
    pub hz: Vec<i64>,
    pub ms: Vec<i64>,
}

/// The settings-area keys of `m.general` and the startup image.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Extras {
    /// The scalar keys that are set (JS `g[row.name] != null`), by name.
    pub area_keys: Vec<(String, AreaValue)>,
    /// The record keys that are set, by name.
    pub record_keys: Vec<(String, SigRecord)>,
    /// The startup image (JS `m.general.bootImage`), when set.
    pub boot_image: Option<Vec<u8>>,
}

struct ScalarRow {
    name: &'static str,
    key: u16,
    bool_type: bool,
    size: usize,
    max: i64,
}

/// kv.js `KEYS`.
const KEYS: [ScalarRow; 6] = [
    ScalarRow {
        name: "arsServer",
        key: 0x0001,
        bool_type: false,
        size: 4,
        max: 16_776_415,
    },
    ScalarRow {
        name: "ipGateway",
        key: 0x0002,
        bool_type: false,
        size: 4,
        max: 16_776_415,
    },
    ScalarRow {
        name: "callEndTone",
        key: 0x0003,
        bool_type: true,
        size: 1,
        max: 1,
    },
    ScalarRow {
        name: "totWarnTone",
        key: 0x0004,
        bool_type: true,
        size: 1,
        max: 1,
    },
    ScalarRow {
        name: "batteryTone",
        key: 0x0005,
        bool_type: true,
        size: 1,
        max: 1,
    },
    ScalarRow {
        name: "txDenyTone",
        key: 0x0006,
        bool_type: true,
        size: 1,
        max: 1,
    },
];

struct RecordRow {
    name: &'static str,
    key: u16,
    air: bool,
    fm_air: bool,
}

/// kv.js `RECORD_KEYS`.
const RECORD_KEYS: [RecordRow; 3] = [
    RecordRow {
        name: "sigBegin",
        key: 0x0007,
        air: true,
        fm_air: true,
    },
    RecordRow {
        name: "sigEnd",
        key: 0x0008,
        air: true,
        fm_air: true,
    },
    RecordRow {
        name: "sigIdle",
        key: 0x0009,
        air: false,
        fm_air: false,
    },
];

const SIG_STEPS: usize = 10;
const SIG_BASE: usize = 5;
const SIG_HZ_MAX: i64 = 3400;
const SIG_MS_MAX: i64 = 900;
const SIG_REC_LEN: usize = 2 + 3 * SIG_STEPS;
/// The fork's startup image (kv extras are the fork's: 0x2000 here; 0x1E00 zone priority and the 0xB000 splash are
/// kept as stored, not modelled). Upstream has none: on an upstream model the key is an unknown key, kept raw.
const BOOT_IMAGE_KEY: u16 = 0x2000;
const BOOT_IMAGE_BYTES: usize = 1024;

/// kv.js `keyValid`: a bool is true or false, the others an integer in the row's range.
fn key_valid(row: &ScalarRow, v: AreaValue) -> bool {
    match (row.bool_type, v) {
        (true, AreaValue::Bool(_)) => true,
        (false, AreaValue::Int(n)) => (0..=row.max).contains(&n),
        _ => false,
    }
}

/// kv.js `recordValid`.
fn record_valid(row: &RecordRow, r: &SigRecord) -> bool {
    if r.hz.len() != SIG_STEPS || r.ms.len() != SIG_STEPS {
        return false;
    }
    let out = |v: i64, air: bool| (0..=4).contains(&v) && (air || (v != 3 && v != 4));
    out(r.dmr, row.air)
        && out(r.fm, row.fm_air)
        && r.hz
            .iter()
            .all(|&x| (0..=SIG_HZ_MAX).contains(&x) && x % 10 == 0)
        && r.ms
            .iter()
            .all(|&x| (0..=SIG_MS_MAX).contains(&x) && x % 10 == 0)
}

/// kv.js `getKey` for the id and bool rows: the first entry's value; absent, empty, wider than 8 octets, past 32
/// bits or out of range reads as absent.
fn get_key(entries: &[(u16, Vec<u8>)], row: &ScalarRow) -> Option<AreaValue> {
    let v = get_value(entries, row.key)?;
    if v.is_empty() || v.len() > 8 {
        return None;
    }
    if row.bool_type {
        return Some(AreaValue::Bool(v.iter().any(|&x| x != 0)));
    }
    if v.iter().skip(4).any(|&x| x != 0) {
        return None;
    }
    let n = (0..4).fold(0i64, |n, i| {
        n + (i64::from(*v.get(i).unwrap_or(&0)) << (8 * i))
    });
    let val = AreaValue::Int(n);
    key_valid(row, val).then_some(val)
}

/// kv.js `getRecord`: a shorter value reads with the missing fields zero, a longer one from the front.
fn get_record(entries: &[(u16, Vec<u8>)], row: &RecordRow) -> Option<SigRecord> {
    let v = get_value(entries, row.key)?;
    if v.is_empty() {
        return None;
    }
    let mut b = [0u8; SIG_REC_LEN];
    let n = v.len().min(SIG_REC_LEN);
    b[..n].copy_from_slice(&v[..n]);
    let hz_at = |i: usize| {
        if i < SIG_BASE {
            2 + 2 * i
        } else {
            2 + 3 * SIG_BASE + 2 * (i - SIG_BASE)
        }
    };
    let ms_at = |i: usize| {
        if i < SIG_BASE {
            2 + 2 * SIG_BASE + i
        } else {
            2 + 3 * SIG_BASE + 2 * (SIG_STEPS - SIG_BASE) + (i - SIG_BASE)
        }
    };
    let rec = SigRecord {
        dmr: i64::from(b[0]),
        fm: i64::from(b[1]),
        hz: (0..SIG_STEPS)
            .map(|i| i64::from(u16::from_le_bytes([b[hz_at(i)], b[hz_at(i) + 1]])))
            .collect(),
        ms: (0..SIG_STEPS)
            .map(|i| i64::from(b[ms_at(i)]) * 10)
            .collect(),
    };
    record_valid(row, &rec).then_some(rec)
}

impl Extras {
    /// What the web app's `decode` puts in `m.general` for the settings area the model holds: the keys that read as
    /// present and the startup image.
    pub fn of(cp: &Codeplug) -> Extras {
        let entries = &cp.kv.entries;
        let area_keys = KEYS
            .iter()
            .filter_map(|r| get_key(entries, r).map(|v| (r.name.to_string(), v)))
            .collect();
        let record_keys = RECORD_KEYS
            .iter()
            .filter_map(|r| get_record(entries, r).map(|v| (r.name.to_string(), v)))
            .collect();
        let boot_image = get_value(entries, BOOT_IMAGE_KEY)
            .filter(|_| cp.family == Family::Fork)
            .filter(|v| v.len() == BOOT_IMAGE_BYTES)
            .map(<[u8]>::to_vec);
        Extras {
            area_keys,
            record_keys,
            boot_image,
        }
    }
}

// --- the validator ---

/// Where a problem is: the record's number and its position in its table.
#[derive(Clone, Copy)]
struct Item {
    number: Option<u16>,
    index: usize,
}

fn num(n: u16) -> Option<u16> {
    (n != 0).then_some(n)
}

struct Sink {
    out: Vec<Problem>,
    family: Family,
}

impl Sink {
    fn add(
        &mut self,
        level: Level,
        table: ProblemTable,
        item: Option<Item>,
        field: Option<&str>,
        code: &str,
        params: Value,
    ) {
        self.out.push(Problem {
            level,
            table,
            item: item.and_then(|i| i.number),
            field: field.map(str::to_string),
            code: code.to_string(),
            params,
            index: item.map(|i| i.index),
            family: self.family,
        });
    }

    fn err(&mut self, t: ProblemTable, i: Option<Item>, f: Option<&str>, code: &str, p: Value) {
        self.add(Level::Error, t, i, f, code, p);
    }

    fn warn(&mut self, t: ProblemTable, i: Option<Item>, f: Option<&str>, code: &str, p: Value) {
        self.add(Level::Warning, t, i, f, code, p);
    }

    /// A kind's or system type's own problems, as the JS `problem.err(field, code, extra)` objects land in `validate`.
    fn modes(&mut self, t: ProblemTable, item: Option<Item>, from: Vec<crate::modes::Problem>) {
        for p in from {
            let mut params = Map::new();
            for (k, v) in p.extra {
                params.insert(k.to_string(), json!(v));
            }
            let level = match p.level {
                crate::modes::Level::Error => Level::Error,
                crate::modes::Level::Warn => Level::Warning,
            };
            self.add(level, t, item, Some(p.field), p.code, Value::Object(params));
        }
    }
}

/// JS `String.length`: UTF-16 code units.
fn jslen(s: &str) -> usize {
    s.encode_utf16().count()
}

/// model.js `listenBand` for the family: the fork's low FM (66-88 MHz), air (108-137) and broadcast (88-108, ends
/// open); upstream's (dd35ee19e) air (108-137) and broadcast (65-108), no low FM.
pub(crate) fn listen_band(hz: u32, f: Family) -> Option<&'static str> {
    if f == Family::Upstream {
        return if (108_000_000..137_000_000).contains(&hz) {
            Some("air")
        } else if (65_000_000..108_000_000).contains(&hz) {
            Some("bcast")
        } else {
            None
        };
    }
    if (66_000_000..=88_000_000).contains(&hz) {
        Some("low_fm")
    } else if (108_000_000..137_000_000).contains(&hz) {
        Some("air")
    } else if hz > 88_000_000 && hz < 108_000_000 {
        Some("bcast")
    } else {
        None
    }
}

/// fields.js `parseTone` is not null: a CTCSS of 30.0..=300.0 Hz or a DCS code of up to three octal digits.
fn tone_ok(t: &Tone) -> bool {
    match *t {
        Tone::None => true,
        Tone::Ctcss(tenths) => (300..=3000).contains(&tenths),
        Tone::Dcs { code, .. } => code <= 0o777,
    }
}

/// modes.js `radioRuns`: the kind's feature is in the radio's comma list.
fn radio_runs(features: &str, kind: Kind) -> bool {
    let token = match kind {
        Kind::T3 => "DMR_TRUNK",
        Kind::P25 => "P25",
        Kind::P25T => "P25_TRUNK",
        Kind::Nxdn => "NXDN",
        Kind::Am => "AM_RX",
        Kind::Ysf => "YSF",
        Kind::M17 => "M17",
        Kind::NxdnS => "NXDN_SCRAMBLER",
        Kind::Dstar => "DSTAR",
        Kind::Aes => "DMR_AES",
        Kind::Unknown(_) => return false,
    };
    features.split(',').any(|f| f == token)
}

/// KEY_ALGS' `idMin` / `idMax`.
fn key_id_bounds(a: KeyAlg) -> (u32, u32) {
    let (lo, hi) = a.id_bounds();
    (lo.into(), hi.into())
}

/// Validate the **live** model as the web app's `validate` does, with what the model came from for the parts it does
/// not carry ([`Extras::of`]). Never pass a redacted model: see the module docs.
pub fn validate(cp: &Codeplug, opts: &ValidateOpts) -> Vec<Problem> {
    validate_with(cp, opts, &Extras::of(cp))
}

/// [`validate`] with the general settings keys, startup image, DTMF contacts and APRS configurations given.
///
/// The table is the model's family's: the fork's (the web app at c33a716) or upstream's (site/static/js at dd35ee19e:
/// names measured in bytes, no listen-band TX warnings, a newer settings area only ever a warning, an optional NXDN
/// system, per-system traffic keys, `crypto_amateur`, `ownIdMax`; no keyring or startup image).
pub fn validate_with(cp: &Codeplug, opts: &ValidateOpts, x: &Extras) -> Vec<Problem> {
    use ProblemTable as T;
    let mut s = Sink {
        out: Vec::new(),
        family: cp.family,
    };
    let newer = cp.kv.state == AreaState::Newer;
    let f = cp.family;
    let up = f == Family::Upstream;
    // a record name's length: upstream counts the bytes the radio stores (fields.js `nameBytes`), the fork characters
    let name_len = |t: &str| if up { name_bytes(t) } else { jslen(t) };

    // --- model.js validate :312-390 ---
    let g = &cp.general;
    match g.dmr_id {
        None | Some(0) => s.warn(T::General, None, Some("dmrId"), "no_dmr_id", json!({})),
        Some(id) if id > 0xFF_FFFF => s.err(T::General, None, Some("dmrId"), "id_range", json!({})),
        Some(_) => {}
    }
    if jslen(&g.callsign) > 8 {
        s.err(
            T::General,
            None,
            Some("radioName"),
            "too_long",
            json!({"max": 8}),
        );
    }
    let area_keys: Vec<&(String, AreaValue)> = KEYS
        .iter()
        .filter_map(|r| x.area_keys.iter().find(|(n, _)| n == r.name))
        .collect();
    for (name, v) in &area_keys {
        let row = KEYS.iter().find(|r| r.name == name).expect("a known key");
        if !key_valid(row, *v) {
            let (min, max) = (0, row.max);
            s.err(
                T::General,
                None,
                Some(name),
                "range",
                json!({"min": min, "max": max}),
            );
        }
    }
    let rec_keys: Vec<&(String, SigRecord)> = RECORD_KEYS
        .iter()
        .filter_map(|r| x.record_keys.iter().find(|(n, _)| n == r.name))
        .collect();
    for (name, rec) in &rec_keys {
        let row = RECORD_KEYS
            .iter()
            .find(|r| r.name == name)
            .expect("a known key");
        if !record_valid(row, rec) {
            s.err(
                T::General,
                None,
                Some(name),
                "sig_range",
                json!({"hz": 3400, "ms": 900}),
            );
        }
    }
    // an area of a version the editor doesn't know reads as empty and is never written: a value set here is lost
    // (upstream: one warning, on the first key set; the fork: an error for a record key, a warning for a scalar)
    if up {
        let first = area_keys
            .first()
            .map(|(n, _)| n)
            .or(rec_keys.first().map(|(n, _)| n));
        if let Some(name) = first
            && newer
        {
            s.warn(
                T::General,
                None,
                Some(name),
                "settings_area_newer",
                json!({}),
            );
        }
    } else if let Some((name, _)) = rec_keys.first()
        && newer
    {
        s.err(
            T::General,
            None,
            Some(name),
            "settings_area_newer",
            json!({}),
        );
    }
    if let Some((name, _)) = area_keys.first()
        && newer
        && !up
    {
        s.warn(
            T::General,
            None,
            Some(name),
            "settings_area_newer",
            json!({}),
        );
    }

    let counts: [(T, usize, usize); 6] = [
        (T::Channels, cp.channels.len(), 1024),
        (T::Contacts, cp.contacts.len(), 1024),
        (T::RxLists, cp.rx_lists.len(), 76),
        (T::Zones, cp.zones.len(), 68),
        (T::DtmfContacts, cp.dtmf_contacts.len(), 63),
        (T::Aprs, cp.aprs.len(), 8),
    ];
    for (t, len, max) in counts {
        if len > max {
            s.err(t, None, None, "too_many", json!({"max": max, "count": len}));
        }
    }

    for (i, e) in cp.channels.iter().enumerate() {
        let c = &e.channel;
        let it = Some(Item {
            number: num(c.number),
            index: i,
        });
        let ch = |s: &mut Sink, level: Level, field: &str, code: &str, p: Value| {
            s.add(level, T::Channels, it, Some(field), code, p);
        };
        let kind = e.kind_id();
        if c.name.is_empty() {
            ch(&mut s, Level::Error, "name", "no_name", json!({}));
        }
        if name_len(&c.name) > 16 {
            ch(&mut s, Level::Error, "name", "too_long", json!({"max": 16}));
        }
        for (fld, hz) in [("rxHz", c.rx_hz), ("txHz", c.tx_hz)] {
            if !(hz > 0 && hz <= crate::fields::freq_max(f)) {
                ch(&mut s, Level::Error, fld, "bad_freq", json!({}));
            } else if let Some(bands) = &opts.bands
                && listen_band(hz, f) != Some("low_fm")
                && !bands.iter().any(|&(lo, hi)| hz >= lo && hz <= hi)
            {
                ch(&mut s, Level::Warning, fld, "out_of_band", json!({}));
            }
        }
        for (fld, t) in [("rxTone", &c.rx_tone), ("txTone", &c.tx_tone)] {
            if !tone_ok(t) {
                ch(&mut s, Level::Error, fld, "bad_tone", json!({}));
            }
        }
        if c.color_code > 15 {
            ch(
                &mut s,
                Level::Error,
                "colorCode",
                "range",
                json!({"min": 0, "max": 15}),
            );
        }
        if c.dmr && kind.is_none() && c.tx_contact == 0 && !c.flags.rx_only {
            ch(&mut s, Level::Warning, "contact", "no_contact", json!({}));
        }
        let band = listen_band(c.rx_hz, f);
        // A channel of a kind keeps a safe stand-in record: only a plain DMR channel warns here (the fork; upstream
        // warns on any DMR record)
        if let Some(b) = band
            && c.dmr
            && (kind.is_none() || up)
        {
            ch(
                &mut s,
                Level::Warning,
                "mode",
                &format!("listen_dmr_{b}"),
                json!({}),
            );
        }
        let tx_band = listen_band(c.tx_hz, f);
        if up {
            // upstream warns on no listen-band TX (its decode makes such a channel receive only)
        } else if (band == Some("low_fm") || tx_band == Some("low_fm")) && !c.flags.rx_only {
            ch(
                &mut s,
                Level::Warning,
                "rxOnly",
                "listen_tx_low_fm",
                json!({}),
            );
        } else if let Some(b) = tx_band
            && !c.flags.rx_only
        {
            ch(
                &mut s,
                Level::Warning,
                "rxOnly",
                &format!("listen_tx_{b}"),
                json!({}),
            );
        }
        // a reference to a record the model does not hold stays a number (JS `typeof c[k] === "number"`)
        if c.tx_contact != 0
            && (c.dangling.contact || !cp.contacts.iter().any(|k| k.number == c.tx_contact))
        {
            ch(
                &mut s,
                Level::Warning,
                "contact",
                "dangling",
                json!({"number": c.tx_contact}),
            );
        }
        if c.rx_list != 0
            && (c.dangling.rx_list || !cp.rx_lists.iter().any(|l| l.number == c.rx_list))
        {
            ch(
                &mut s,
                Level::Warning,
                "rxList",
                "dangling",
                json!({"number": c.rx_list}),
            );
        }
        if c.aprs != 0 && (c.dangling.aprs || !cp.aprs.iter().any(|a| a.number == c.aprs)) {
            ch(
                &mut s,
                Level::Warning,
                "aprs",
                "dangling",
                json!({"number": c.aprs}),
            );
        }
        if c.dmr_id_override.is_some_and(|id| id > 0xFF_FFFF) {
            ch(&mut s, Level::Error, "dmrId", "id_range", json!({}));
        }
    }
    let mut names: HashMap<&str, usize> = HashMap::new();
    for e in &cp.channels {
        *names.entry(e.channel.name.as_str()).or_insert(0) += 1;
    }
    for (i, e) in cp.channels.iter().enumerate() {
        let c = &e.channel;
        if !c.name.is_empty() && names[c.name.as_str()] > 1 {
            let it = Some(Item {
                number: num(c.number),
                index: i,
            });
            s.warn(T::Channels, it, Some("name"), "duplicate", json!({}));
        }
    }

    for (i, z) in cp.zones.iter().enumerate() {
        let it = Some(Item {
            number: z.slot.map(u16::from),
            index: i,
        });
        if z.name.is_empty() {
            s.err(T::Zones, it, Some("name"), "no_name", json!({}));
        }
        if name_len(&z.name) > 16 {
            s.err(T::Zones, it, Some("name"), "too_long", json!({"max": 16}));
        }
        if z.channels.len() > 80 {
            s.err(
                T::Zones,
                it,
                Some("channels"),
                "too_many",
                json!({"max": 80, "count": z.channels.len()}),
            );
        }
        if z.channels.is_empty() {
            s.warn(T::Zones, it, Some("channels"), "empty", json!({}));
        }
    }
    for (i, c) in cp.contacts.iter().enumerate() {
        let it = Some(Item {
            number: num(c.number),
            index: i,
        });
        if c.name.is_empty() {
            s.err(T::Contacts, it, Some("name"), "no_name", json!({}));
        }
        if name_len(&c.name) > 16 {
            s.err(
                T::Contacts,
                it,
                Some("name"),
                "too_long",
                json!({"max": 16}),
            );
        }
        if c.call != crate::records::CallType::All && !(1..=0xFF_FFFF).contains(&c.id) {
            s.err(T::Contacts, it, Some("id"), "id_range", json!({}));
        }
    }
    for (i, l) in cp.rx_lists.iter().enumerate() {
        let it = Some(Item {
            number: num(u16::from(l.number)),
            index: i,
        });
        if l.name.is_empty() {
            s.err(T::RxLists, it, Some("name"), "no_name", json!({}));
        }
        if l.members.len() > 32 {
            s.err(
                T::RxLists,
                it,
                Some("contacts"),
                "too_many",
                json!({"max": 32, "count": l.members.len()}),
            );
        }
    }
    for (i, d) in cp.dtmf_contacts.iter().enumerate() {
        let it = Some(Item {
            number: num(u16::from(d.number)),
            index: i,
        });
        if d.name.is_empty() {
            s.err(T::DtmfContacts, it, Some("name"), "no_name", json!({}));
        }
        if !valid_dtmf(&d.code) {
            s.err(T::DtmfContacts, it, Some("code"), "bad_dtmf", json!({}));
        }
    }
    for (i, a) in cp.aprs.iter().enumerate() {
        let it = Some(Item {
            number: num(u16::from(a.number)),
            index: i,
        });
        if a.name.is_empty() {
            s.err(T::Aprs, it, Some("name"), "no_name", json!({}));
        }
        if name_len(&a.name) > 8 {
            s.err(T::Aprs, it, Some("name"), "too_long", json!({"max": 8}));
        }
        if name_len(&a.comment) > 23 {
            s.err(T::Aprs, it, Some("comment"), "too_long", json!({"max": 23}));
        }
    }

    validate_modes(cp, opts, x, newer, &mut s);
    s.out
}

/// channelmodes.js `validateModes` :440-515.
fn validate_modes(cp: &Codeplug, opts: &ValidateOpts, x: &Extras, newer: bool, s: &mut Sink) {
    use ProblemTable as T;
    let systems = &cp.systems;
    let f = cp.family;
    let up = f == Family::Upstream;
    if systems.len() > 255 {
        s.err(
            T::Systems,
            None,
            None,
            "too_many",
            json!({"max": 255, "count": systems.len()}),
        );
    }
    let n_entries: usize = systems.iter().map(|sy| sy.entries.len()).sum();
    if n_entries > 256 {
        s.err(
            T::Systems,
            None,
            None,
            "mode_entries_too_many",
            json!({"max": 256, "count": n_entries}),
        );
    }
    let mut ids: HashMap<String, &System> = HashMap::new();
    for (i, sy) in systems.iter().enumerate() {
        let it = Some(Item {
            number: num(u16::from(sy.number)),
            index: i,
        });
        let Some(t) = system_type(sy.type_id, f) else {
            s.warn(
                T::Systems,
                it,
                Some("type"),
                "mode_type_unknown",
                json!({"type": sy.type_id}),
            );
            continue;
        };
        if sy.name.is_empty() {
            s.err(T::Systems, it, Some("name"), "no_name", json!({}));
        }
        if jslen(&sy.name) > 16 {
            s.err(T::Systems, it, Some("name"), "too_long", json!({"max": 16}));
        }
        // `ownId` is an integer of 0..=0xFFFFFFFF in JS; a u32 always is. A type with `ownIdMax` (upstream NXDN) is
        // checked against it
        if let Some(max) = t.own_id_max()
            && sy.own_id > max
        {
            s.err(
                T::Systems,
                it,
                Some("ownId"),
                "range",
                json!({"min": 1, "max": max}),
            );
        }
        let entries: Vec<EntryRef> = sy
            .entries
            .iter()
            .map(|e| EntryRef {
                cls: e.cls,
                group: e.group,
                control: e.control,
            })
            .collect();
        if let Some(f) = &sy.fields {
            let mut own = Vec::new();
            t.validate(f, sy.own_id, &entries, &mut own);
            s.modes(T::Systems, it, own);
        }
        if t.classes().iter().any(|c| c.control)
            && !sy.entries.iter().any(|e| e.cls == 0 && e.control)
        {
            s.warn(
                T::Systems,
                it,
                Some("entries"),
                "mode_no_control",
                json!({}),
            );
        }
        if sy.needs_key() && !sy.has_secret() {
            s.warn(T::Systems, it, Some("secret"), "mode_no_secret", json!({}));
        }
        // JS `s.secret && !s.secret.raw && mod.secret && !mod.secret.valid(s.secret)` (mode_secret_bad): a decoded
        // `Secret` is valid by construction here (`Secret::new` refuses a PSN past 24 bits), so it cannot fire.
        match sy.fallback {
            Some(FallbackRef::Number(n)) => {
                s.warn(
                    T::Systems,
                    it,
                    Some("fallback"),
                    "mode_fallback_stale",
                    json!({"number": n}),
                );
            }
            Some(FallbackRef::Channel(n))
                if cp.channel(n).is_some_and(|c| c.kind_id().is_some()) =>
            {
                s.warn(
                    T::Systems,
                    it,
                    Some("fallback"),
                    "mode_fallback_kind",
                    json!({}),
                );
            }
            _ => {}
        }
        if let Some(id) = identity_key(sy) {
            if let Some(first) = ids.get(&id) {
                s.warn(
                    T::Systems,
                    it,
                    Some("fields"),
                    "mode_same_identity",
                    json!({"other": first.name}),
                );
            } else {
                ids.insert(id, sy);
            }
        }
    }

    for (i, e) in cp.channels.iter().enumerate() {
        let Some(kind_id) = e.kind_id() else { continue };
        let it = Some(Item {
            number: num(e.channel.number),
            index: i,
        });
        let ch = |s: &mut Sink, level: Level, field: &str, code: &str, p: Value| {
            s.add(level, T::Channels, it, Some(field), code, p);
        };
        let Some(codec) = kind_codec(kind_id, f) else {
            ch(
                s,
                Level::Warning,
                "mode",
                "mode_kind_unknown",
                json!({"kind": kind_id}),
            );
            continue;
        };
        let kind = Kind::from_id(kind_id, f);
        if let Some(features) = &opts.features
            && !radio_runs(features, kind)
        {
            ch(
                s,
                Level::Warning,
                "mode",
                "mode_not_in_radio",
                json!({"mode": kind.short_name()}),
            );
        }
        if let Some(want) = codec.system_type() {
            match e.system() {
                None if codec.optional_system() => {}
                None => ch(s, Level::Error, "system", "mode_no_system", json!({})),
                Some(n) => match systems
                    .iter()
                    .find(|sy| sy.number == n)
                    .filter(|_| !e.system_dangling())
                {
                    None => ch(
                        s,
                        Level::Warning,
                        "system",
                        "mode_system_missing",
                        json!({"number": n}),
                    ),
                    Some(sy) if sy.type_id != want => {
                        ch(s, Level::Error, "system", "mode_system_type", json!({}));
                    }
                    Some(_) => {}
                },
            }
        }
        match e.fallback() {
            Some(FallbackRef::Number(n)) => {
                ch(
                    s,
                    Level::Warning,
                    "fallback",
                    "mode_fallback_stale",
                    json!({"number": n}),
                );
            }
            Some(FallbackRef::Channel(n))
                if cp.channel(n).is_some_and(|c| c.kind_id().is_some()) =>
            {
                ch(
                    s,
                    Level::Warning,
                    "fallback",
                    "mode_fallback_kind",
                    json!({}),
                );
            }
            _ => {}
        }
        // `mod.requiredKeyAlg`: only the NXDN scrambler kind names one
        if kind == Kind::NxdnS
            && e.tag_tx()
            && !cp.keyring.keys.iter().any(|k| {
                k.alg == KeyAlg::NxdnScrambler
                    && matches!(e.params(), Some(crate::modes::Params::NxdnS { key_id: Some(id), .. }) if u16::from(*id) == k.id)
                    && k.is_valid()
            })
        {
            ch(s, Level::Warning, "keyId", "nxdn_scrambler_key_missing", json!({}));
        }
        if let Some(p) = e.params() {
            let contact = (e.channel.tx_contact != 0 && !e.channel.dangling.contact)
                .then(|| {
                    cp.contacts
                        .iter()
                        .find(|k| k.number == e.channel.tx_contact)
                })
                .flatten();
            let system = e
                .system()
                .filter(|_| !e.system_dangling())
                .and_then(|n| systems.iter().find(|sy| sy.number == n));
            let mut own = Vec::new();
            codec.validate(&e.channel, p, &KindCtx { contact, system }, &mut own);
            s.modes(T::Channels, it, own);
            // upstream: a channel that transmits encrypted or scrambled on an amateur allocation
            let kind_tx = e.tag_tx() && !system.is_some_and(|sy| !sy.tx());
            if codec.encrypts_tx(p) && kind_tx && amateur_freq(e.channel.tx_hz) {
                ch(s, Level::Warning, "txHz", "crypto_amateur", json!({}));
            }
        }
    }

    // the kinds' radio-wide settings, in kind order (P25 2, NXDN 4, YSF 6, M17 7; only P25 and M17 check anything)
    let mut own = Vec::new();
    cp.kind_settings.p25.validate(&mut own);
    if !up {
        cp.kind_settings.m17.validate(&mut own);
    }
    s.modes(T::General, None, own);

    // The keyring validates the size and ID for each algorithm. No two keys share one algorithm and ID.
    let mut seen: Vec<(KeyAlg, u16)> = Vec::new();
    for k in &cp.keyring.keys {
        if !k.is_valid() {
            s.err(T::General, None, Some("key"), "key_bad", json!({}));
        }
        let (lo, hi) = key_id_bounds(k.alg);
        if !(lo..=hi).contains(&u32::from(k.id)) {
            s.err(
                T::General,
                None,
                Some("id"),
                "key_id_range",
                json!({"max": hi}),
            );
        }
        if seen.contains(&(k.alg, k.id)) {
            s.err(T::General, None, Some("id"), "key_duplicate", json!({}));
        }
        seen.push((k.alg, k.id));
    }

    let any = !cp.systems.is_empty() || cp.channels.iter().any(|c| c.kind_id().is_some());
    if newer {
        if any {
            s.warn(T::Systems, None, None, "mode_area_newer", json!({}));
        }
        if !up
            && x.boot_image
                .as_ref()
                .is_some_and(|b| b.len() == BOOT_IMAGE_BYTES)
        {
            s.err(
                T::General,
                None,
                Some("bootImage"),
                "mode_area_newer",
                json!({}),
            );
        }
        return;
    }
    let boot = !up
        && x.boot_image
            .as_ref()
            .is_some_and(|b| b.len() == BOOT_IMAGE_BYTES);
    if !any && !boot {
        return;
    }
    let general = |out: &mut crate::systems::Entries| match f {
        Family::Fork => general_entries(x, out),
        Family::Upstream => general_entries_upstream(x, out),
    };
    if let Some((used, max)) = mode_area_use(cp, general)
        && used > max
    {
        s.err(
            T::Systems,
            None,
            None,
            "settings_area_full",
            json!({"used": used, "max": max}),
        );
    }
}

/// channelmodes.js `modeEntries`' last block: the general settings' keys written onto the entries.
fn general_entries(x: &Extras, out: &mut crate::systems::Entries) {
    for row in &KEYS {
        let Some((_, v)) = x.area_keys.iter().find(|(n, _)| n == row.name) else {
            continue;
        };
        if !key_valid(row, *v) {
            continue;
        }
        let n = match *v {
            AreaValue::Bool(b) => i64::from(b),
            AreaValue::Int(n) => n,
        };
        // channelmodes.js:381 `getKey(out, row) === value`: a key that reads as it is stored is left as stored
        if get_key(&out.list, row) == Some(*v) {
            continue;
        }
        let bytes = (0..row.size)
            .map(|i| ((n >> (8 * i)) & 0xFF) as u8)
            .collect();
        out.set(row.key, bytes);
    }
    for row in &RECORD_KEYS {
        let Some((_, r)) = x.record_keys.iter().find(|(n, _)| n == row.name) else {
            continue;
        };
        if !record_valid(row, r) {
            continue;
        }
        // channelmodes.js:388 `sameRecord(getRecord(out, row), value)`: unchanged, so left as stored (a short value
        // keeps its length)
        if get_record(&out.list, row).as_ref() == Some(r) {
            continue;
        }
        // `recordValue(value, old)`: the record's 32 octets, longer when the stored value was
        let len = out
            .get(row.key)
            .map_or(SIG_REC_LEN, |old| old.len().max(SIG_REC_LEN));
        let mut v = out.get(row.key).map_or_else(Vec::new, <[u8]>::to_vec);
        v.resize(len, 0);
        out.set(row.key, v);
    }
    if let Some(img) = x
        .boot_image
        .as_ref()
        .filter(|b| b.len() == BOOT_IMAGE_BYTES)
    {
        out.set(BOOT_IMAGE_KEY, img.clone());
    }
}

/// Upstream channelmodes.js `modeAreaUse`'s count of the general keys: each scalar key set that the entries lack counts
/// as its size (zeros); record keys are not counted.
fn general_entries_upstream(x: &Extras, out: &mut crate::systems::Entries) {
    for row in &KEYS {
        if x.area_keys.iter().any(|(n, _)| n == row.name) && out.get(row.key).is_none() {
            out.list.push((row.key, vec![0; row.size]));
        }
    }
}

/// Upstream channelmodes.js `AMATEUR_HZ`: the 2 m, 1.25 m and 70 cm allocations, edges included.
fn amateur_freq(hz: u32) -> bool {
    [
        (144_000_000, 148_000_000),
        (222_000_000, 225_000_000),
        (420_000_000, 450_000_000),
    ]
    .iter()
    .any(|&(lo, hi)| (lo..=hi).contains(&hz))
}

// --- encode_checked ---

/// Why [`encode_checked`] gave no image.
#[derive(Clone, Debug, PartialEq)]
pub enum EncodeRefused {
    /// The model has error-level problems (only those, in `validate`'s order); the web app's Save and Write stop here.
    Problems(Vec<Problem>),
    /// Validation passed, but the model is in a state only a direct write to its sealed fields makes (see
    /// [`crate::integrity`]); a Rust-only refusal, which no model the web app could produce raises.
    Integrity(Vec<IntegrityProblem>),
    /// Validation passed, the encoder refused (settings area full, or fields of another kind).
    Encode(EncodeError),
}

impl std::fmt::Display for EncodeRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EncodeRefused::Problems(p) => write!(f, "{} problems to fix first", p.len()),
            EncodeRefused::Integrity(p) => {
                write!(f, "{} integrity problems to fix first", p.len())
            }
            EncodeRefused::Encode(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for EncodeRefused {}

/// The save path (app.js:720-724): validate the **live, unredacted** model, refuse on any error-level problem
/// (warnings never block), else the mutating encode ([`Codeplug::encode_in_place`]). Apply `without_secrets` to the
/// returned image only for an export.
pub fn encode_checked(cp: &mut Codeplug, opts: &ValidateOpts) -> Result<Image, EncodeRefused> {
    if cp.redacted {
        return Err(EncodeRefused::Encode(EncodeError::Redacted));
    }
    let errors: Vec<Problem> = validate(cp, opts)
        .into_iter()
        .filter(|p| p.level == Level::Error)
        .collect();
    if !errors.is_empty() {
        return Err(EncodeRefused::Problems(errors));
    }
    let integrity = crate::integrity::check(cp);
    if !integrity.is_empty() {
        return Err(EncodeRefused::Integrity(integrity));
    }
    cp.encode_in_place().map_err(EncodeRefused::Encode)
}

// --- messages ---

/// The web app's English text for a problem (the Problems tab's third column): `editor.problem.<code>` with
/// `{placeholders}` filled from the params and `{field}` from `editor.field.<field>` (empty with no field). A code
/// with no text shows its key, as the web app does.
pub fn message(p: &Problem) -> String {
    let template = problem_text(p.family, &p.code)
        .map_or_else(|| format!("editor.problem.{}", p.code), str::to_string);
    let field = match &p.field {
        None => String::new(),
        Some(f) => {
            field_text(p.family, f).map_or_else(|| format!("editor.field.{f}"), str::to_string)
        }
    };
    let lookup = |k: &str| -> Option<String> {
        if k == "field" {
            return Some(field.clone());
        }
        p.params.get(k).map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    };
    // i18n.js `t`: /\{(\w+)\}(\.?)/g; a value that ends its own sentence does not get a second period
    let mut out = String::new();
    let b = template.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{'
            && let Some(close) = template[i..].find('}')
            && template[i + 1..i + close]
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
            && close > 1
        {
            let key = &template[i + 1..i + close];
            let mut end = i + close + 1;
            let dot = template[end..].starts_with('.');
            if dot {
                end += 1;
            }
            match lookup(key) {
                None => out.push_str(&template[i..end]),
                Some(v) => {
                    out.push_str(&v);
                    if dot && !v.ends_with(['.', '!', '?']) {
                        out.push('.');
                    }
                }
            }
            i = end;
        } else {
            let ch = template[i..].chars().next().expect("in bounds");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

impl Problem {
    /// [`message`].
    pub fn message(&self) -> String {
        message(self)
    }
}

/// Shown beside a code in the CLI: the tab the JS would show the problem under.
pub fn table_label(t: ProblemTable) -> &'static str {
    match t {
        ProblemTable::General => "Radio",
        ProblemTable::Channels => "Channels",
        ProblemTable::Zones => "Zones",
        ProblemTable::Contacts => "Contacts",
        ProblemTable::RxLists => "RX Group Lists",
        ProblemTable::DtmfContacts => "DTMF Contacts",
        ProblemTable::Aprs => "APRS",
        ProblemTable::Systems => "Systems",
    }
}
