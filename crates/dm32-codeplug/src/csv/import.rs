//! CSV import: csv.js `parse` (:22-68), the header map and `detect` (:599-630), `importTable` (:634-699) and
//! `importAll` (:702-708), with the value parsers and column setters of :80-563, in the web app's order.
//!
//! References are numbers in this crate, where the web app holds objects. Import keeps the web app's object
//! semantics by working on copies: the rows are matched and set against the model as it was, and only then is the
//! table replaced. The records missing from the file have their references cleared (model.js `remove`) by the
//! number they had; every reference to a kept record moves from the number it had to the number it ends with
//! (after `assignNumbers`), all at once. So a row matched by name with a blank Number, or two rows giving the same
//! Number, move every reference with their record, and a record removed while a kept one takes its number takes
//! none of its references. A reference to a number no record held (dangling) stays that number, as JS writes it.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::{Value, json};

use super::{POWER_WORDS, js_number, js_space, tx_ran_default};
use crate::family::Family;
use crate::fields::Tone;
use crate::model::{ChannelEntry, Codeplug, Table};
use crate::modes::{Params, kind_codec};
use crate::modes::{dstar, m17};
use crate::records::{
    AprsConfig, CallType, Channel, Contact, DtmfContact, MAX_APRS, MAX_CHANNELS, MAX_CONTACTS,
    MAX_DTMF, MAX_RX_LISTS, MAX_ZONES, RxList, Zone, valid_dtmf,
};
use crate::systems::System;

// --- tables and columns ---

/// A table csv.js reads and writes, by its JS name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum CsvTable {
    #[serde(rename = "contacts")]
    Contacts,
    #[serde(rename = "rxLists")]
    RxLists,
    #[serde(rename = "dtmfContacts")]
    DtmfContacts,
    #[serde(rename = "aprs")]
    Aprs,
    #[serde(rename = "channels")]
    Channels,
    #[serde(rename = "zones")]
    Zones,
}

/// csv.js `ORDER` (what a table refers to comes first), which is also `TABLES`' own order (`detect` breaks a tie
/// by it).
pub const ORDER: [CsvTable; 6] = [
    CsvTable::Contacts,
    CsvTable::RxLists,
    CsvTable::DtmfContacts,
    CsvTable::Aprs,
    CsvTable::Channels,
    CsvTable::Zones,
];

impl CsvTable {
    /// The JS name (`m[table]`).
    pub fn js_name(self) -> &'static str {
        match self {
            CsvTable::Contacts => "contacts",
            CsvTable::RxLists => "rxLists",
            CsvTable::DtmfContacts => "dtmfContacts",
            CsvTable::Aprs => "aprs",
            CsvTable::Channels => "channels",
            CsvTable::Zones => "zones",
        }
    }

    /// records.js `LIMITS[table]`.
    pub fn limit(self) -> usize {
        match self {
            CsvTable::Contacts => MAX_CONTACTS as usize,
            CsvTable::RxLists => MAX_RX_LISTS as usize,
            CsvTable::DtmfContacts => MAX_DTMF as usize,
            CsvTable::Aprs => MAX_APRS as usize,
            CsvTable::Channels => MAX_CHANNELS as usize,
            CsvTable::Zones => MAX_ZONES,
        }
    }

    fn required(self) -> &'static [&'static str] {
        match self {
            CsvTable::Contacts => &["name", "id"],
            CsvTable::RxLists => &["name", "contacts"],
            CsvTable::DtmfContacts => &["name", "code"],
            CsvTable::Aprs => &["name"],
            CsvTable::Channels => &["name", "rxHz"],
            CsvTable::Zones => &["name", "channels"],
        }
    }

    fn columns(self, f: Family) -> &'static [Spec] {
        match self {
            CsvTable::Contacts => CONTACT_COLS,
            CsvTable::RxLists => RX_LIST_COLS,
            CsvTable::DtmfContacts => DTMF_COLS,
            CsvTable::Aprs => APRS_COLS,
            CsvTable::Channels => match f {
                Family::Fork => CHANNEL_COLS,
                Family::Upstream => UPSTREAM_CHANNEL_COLS,
            },
            CsvTable::Zones => ZONE_COLS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Col {
    Number,
    Name,
    // contacts
    ContactId,
    CallType,
    ContactTs,
    // rx lists, zones
    Members,
    // DTMF
    Code,
    // APRS
    Ssid,
    Path1,
    Path2,
    SymTable,
    SymCode,
    Comment,
    AprsTx,
    Baud300,
    UseFixed,
    AprsLat,
    AprsLon,
    Qsy,
    Silent,
    Ambiguity,
    // channels
    Mode,
    RxHz,
    TxHz,
    Power,
    Tot,
    Bw,
    RxTone,
    TxTone,
    Squelch,
    ColorCode,
    Timeslot,
    RxRan,
    TxRan,
    M17Can,
    M17Dest,
    AcceptBadCrc,
    YsfDt,
    YsfDev,
    RxDgid,
    TxDgid,
    YsfDest,
    Ur,
    Rpt1,
    Rpt2,
    Contact,
    RxList,
    AprsRef,
    DmrId,
    RxOnly,
    ScramblerKeyId,
    ScramblerTx,
    AllSkip,
    ZoneSkip,
    Vox,
    ToneBurst,
    NoBeep,
    NoEco,
    Dmo,
    Roam,
    AliasTs1,
    AliasTs2,
    UseLocation,
    Lat,
    Lon,
    Sfr,
    SfrA,
    SfrB,
}

/// A csv.js column: its header, the other names a file may use, and its JS `key`.
pub(super) struct Spec {
    pub(super) header: &'static str,
    aliases: &'static [&'static str],
    key: &'static str,
    pub(super) col: Col,
}

/// The column of table `t` whose header is `header` (the exporter's name for it).
pub(super) fn spec(t: CsvTable, header: &str, f: Family) -> Option<&'static Spec> {
    t.columns(f).iter().find(|c| c.header == header)
}

const fn sp(
    header: &'static str,
    key: &'static str,
    col: Col,
    aliases: &'static [&'static str],
) -> Spec {
    Spec {
        header,
        aliases,
        key,
        col,
    }
}

const NUMBER: Spec = sp("Number", "number", Col::Number, &["No", "#", "Index"]);

const CONTACT_COLS: &[Spec] = &[
    NUMBER,
    sp("Name", "name", Col::Name, &["Contact Name", "Contact"]),
    sp(
        "ID",
        "id",
        Col::ContactId,
        &["DMR ID", "Call ID", "Radio ID", "TG", "Talkgroup"],
    ),
    sp("Call Type", "type", Col::CallType, &["Type"]),
    sp(
        "Timeslot",
        "timeslot",
        Col::ContactTs,
        &["TS", "Timeslot Override"],
    ),
];

const RX_LIST_COLS: &[Spec] = &[
    NUMBER,
    sp("Name", "name", Col::Name, &["Group List", "RX Group List"]),
    sp(
        "Contacts",
        "contacts",
        Col::Members,
        &["Members", "Talkgroups"],
    ),
];

const DTMF_COLS: &[Spec] = &[
    NUMBER,
    sp("Name", "name", Col::Name, &[]),
    sp(
        "Code",
        "code",
        Col::Code,
        &["DTMF", "DTMF Code", "Number String"],
    ),
];

const APRS_COLS: &[Spec] = &[
    NUMBER,
    sp("Name", "name", Col::Name, &[]),
    sp("SSID", "ssid", Col::Ssid, &[]),
    sp("Path 1", "path1", Col::Path1, &["Path1"]),
    sp("Path 2", "path2", Col::Path2, &["Path2"]),
    sp("Symbol Table", "symTable", Col::SymTable, &[]),
    sp("Symbol", "symCode", Col::SymCode, &["Symbol Code"]),
    sp("Comment", "comment", Col::Comment, &[]),
    sp(
        "TX Frequency (MHz)",
        "txHz",
        Col::AprsTx,
        &["TX Frequency", "Frequency"],
    ),
    sp("300 Baud", "baud300", Col::Baud300, &[]),
    sp(
        "Fixed Position",
        "useFixed",
        Col::UseFixed,
        &["Use Fixed Position"],
    ),
    sp("Latitude", "lat", Col::AprsLat, &[]),
    sp("Longitude", "lon", Col::AprsLon, &[]),
    sp("QSY", "qsy", Col::Qsy, &[]),
    sp("Silent", "silent", Col::Silent, &[]),
    sp(
        "Ambiguity",
        "ambiguity",
        Col::Ambiguity,
        &["Position Ambiguity"],
    ),
];

/// Upstream's channel columns (csv.js at dd35ee19e): FM or DMR, the base record's fields, no kind parameters.
const UPSTREAM_CHANNEL_COLS: &[Spec] = &[
    NUMBER,
    sp("Name", "name", Col::Name, &["Channel Name", "Channel"]),
    sp(
        "Mode",
        "mode",
        Col::Mode,
        &["Channel Mode", "Channel Type", "Type"],
    ),
    sp(
        "RX Frequency (MHz)",
        "rxHz",
        Col::RxHz,
        &["RX Frequency", "RX Freq", "Receive Frequency", "RX"],
    ),
    sp(
        "TX Frequency (MHz)",
        "txHz",
        Col::TxHz,
        &["TX Frequency", "TX Freq", "Transmit Frequency", "TX"],
    ),
    sp("Power", "power", Col::Power, &["TX Power"]),
    sp("Timeout (s)", "tot", Col::Tot, &["Timeout", "TOT"]),
    sp("Bandwidth (kHz)", "bw", Col::Bw, &["Bandwidth", "BW"]),
    sp(
        "RX Tone",
        "rxTone",
        Col::RxTone,
        &["RX CTCSS/DCS", "Decode", "RX CTCSS"],
    ),
    sp(
        "TX Tone",
        "txTone",
        Col::TxTone,
        &["TX CTCSS/DCS", "Encode", "TX CTCSS"],
    ),
    sp("Squelch", "squelch", Col::Squelch, &[]),
    sp(
        "Color Code",
        "colorCode",
        Col::ColorCode,
        &["CC", "Colour Code"],
    ),
    sp(
        "Timeslot",
        "timeslot",
        Col::Timeslot,
        &["TS", "Time Slot", "Slot"],
    ),
    sp("TX Contact", "contact", Col::Contact, &["Contact"]),
    sp(
        "RX Group List",
        "rxList",
        Col::RxList,
        &["Group List", "RX List"],
    ),
    sp("APRS", "aprs", Col::AprsRef, &["APRS Configuration"]),
    sp("DMR ID", "dmrId", Col::DmrId, &["Channel DMR ID"]),
    sp("RX Only", "rxOnly", Col::RxOnly, &[]),
    sp("All Skip", "allSkip", Col::AllSkip, &["Scan Skip"]),
    sp("Zone Skip", "zoneSkip", Col::ZoneSkip, &[]),
    sp("VOX", "vox", Col::Vox, &[]),
    sp("Tone Burst", "toneBurst", Col::ToneBurst, &["1750 Hz"]),
    sp("No Beep", "noBeep", Col::NoBeep, &[]),
    sp("No Eco", "noEco", Col::NoEco, &[]),
    sp("DMO", "dmo", Col::Dmo, &[]),
    sp("Accept Invalid CRC", "acceptBadCrc", Col::AcceptBadCrc, &[]),
    sp("Roaming", "roam", Col::Roam, &[]),
    sp("Talker Alias TS1", "aliasTs1", Col::AliasTs1, &[]),
    sp("Talker Alias TS2", "aliasTs2", Col::AliasTs2, &[]),
    sp("Use Location", "useLocation", Col::UseLocation, &[]),
    sp("Latitude", "lat", Col::Lat, &[]),
    sp("Longitude", "lon", Col::Lon, &[]),
    sp("SFR", "sfr", Col::Sfr, &[]),
    sp("SFR A", "sfrA", Col::SfrA, &[]),
    sp("SFR B", "sfrB", Col::SfrB, &[]),
];

/// The fork's channel columns (csv.js at c33a716).
const CHANNEL_COLS: &[Spec] = &[
    NUMBER,
    sp("Name", "name", Col::Name, &["Channel Name", "Channel"]),
    sp(
        "Mode",
        "mode",
        Col::Mode,
        &["Channel Mode", "Channel Type", "Type"],
    ),
    sp(
        "RX Frequency (MHz)",
        "rxHz",
        Col::RxHz,
        &[
            "RX Frequency",
            "RX Freq",
            "Receive Frequency",
            "RX",
            "RX Frequency[MHz]",
        ],
    ),
    sp(
        "TX Frequency (MHz)",
        "txHz",
        Col::TxHz,
        &[
            "TX Frequency",
            "TX Freq",
            "Transmit Frequency",
            "TX",
            "TX Frequency[MHz]",
        ],
    ),
    sp("Power", "power", Col::Power, &["TX Power"]),
    sp("Timeout (s)", "tot", Col::Tot, &["Timeout", "TOT"]),
    sp("Bandwidth (kHz)", "bw", Col::Bw, &["Bandwidth", "BW"]),
    sp(
        "RX Tone",
        "rxTone",
        Col::RxTone,
        &["RX CTCSS/DCS", "Decode", "RX CTCSS", "CTC/DCS Decode"],
    ),
    sp(
        "TX Tone",
        "txTone",
        Col::TxTone,
        &["TX CTCSS/DCS", "Encode", "TX CTCSS", "CTC/DCS Encode"],
    ),
    sp("Squelch", "squelch", Col::Squelch, &["Squelch Level"]),
    sp(
        "Color Code",
        "colorCode",
        Col::ColorCode,
        &["CC", "Colour Code"],
    ),
    sp(
        "Timeslot",
        "timeslot",
        Col::Timeslot,
        &["TS", "Time Slot", "Slot"],
    ),
    sp("RX RAN", "rxRan", Col::RxRan, &["Receive RAN"]),
    sp("TX RAN", "txRan", Col::TxRan, &["Transmit RAN"]),
    sp("M17 CAN", "can", Col::M17Can, &[]),
    sp("M17 Destination", "dest", Col::M17Dest, &[]),
    sp("Accept Invalid CRC", "acceptBadCrc", Col::AcceptBadCrc, &[]),
    sp("YSF DT", "dt", Col::YsfDt, &["YSF Data Type", "Data Type"]),
    sp("Deviation", "narrow", Col::YsfDev, &["YSF Deviation"]),
    sp("RX DG-ID", "rxDgid", Col::RxDgid, &["Receive DG-ID"]),
    sp("TX DG-ID", "txDgid", Col::TxDgid, &["Transmit DG-ID"]),
    sp(
        "Destination",
        "dest",
        Col::YsfDest,
        &["YSF Destination", "Callsign"],
    ),
    sp("D-STAR URCALL", "ur", Col::Ur, &["URCALL"]),
    sp("D-STAR RPT1", "rpt1", Col::Rpt1, &["RPT1"]),
    sp("D-STAR RPT2", "rpt2", Col::Rpt2, &["RPT2"]),
    sp("TX Contact", "contact", Col::Contact, &["Contact"]),
    sp(
        "RX Group List",
        "rxList",
        Col::RxList,
        &["Group List", "RX List"],
    ),
    sp("APRS", "aprs", Col::AprsRef, &["APRS Configuration"]),
    sp("DMR ID", "dmrId", Col::DmrId, &["Channel DMR ID"]),
    sp("RX Only", "rxOnly", Col::RxOnly, &["Forbid TX"]),
    sp(
        "NXDN Scrambler Key ID",
        "scramblerKeyId",
        Col::ScramblerKeyId,
        &[],
    ),
    sp("NXDN Scrambler TX", "scramblerTx", Col::ScramblerTx, &[]),
    sp("All Skip", "allSkip", Col::AllSkip, &["Scan Skip"]),
    sp("Zone Skip", "zoneSkip", Col::ZoneSkip, &[]),
    sp("VOX", "vox", Col::Vox, &["VOX Function"]),
    sp("Tone Burst", "toneBurst", Col::ToneBurst, &["1750 Hz"]),
    sp("No Beep", "noBeep", Col::NoBeep, &[]),
    sp("No Eco", "noEco", Col::NoEco, &[]),
    sp("DMO", "dmo", Col::Dmo, &[]),
    sp("Roaming", "roam", Col::Roam, &[]),
    sp("Talker Alias TS1", "aliasTs1", Col::AliasTs1, &[]),
    sp("Talker Alias TS2", "aliasTs2", Col::AliasTs2, &[]),
    sp("Use Location", "useLocation", Col::UseLocation, &[]),
    sp("Latitude", "lat", Col::Lat, &[]),
    sp("Longitude", "lon", Col::Lon, &[]),
    sp("SFR", "sfr", Col::Sfr, &[]),
    sp("SFR A", "sfrA", Col::SfrA, &[]),
    sp("SFR B", "sfrB", Col::SfrB, &[]),
];

const ZONE_COLS: &[Spec] = &[
    sp("Name", "name", Col::Name, &["Zone Name", "Zone"]),
    sp(
        "Channels",
        "channels",
        Col::Members,
        &["Members", "Channel Members"],
    ),
];

// --- results ---

/// A problem with a cell, a row or the file (csv.js `{row, column, code, params}`, `skipped` when the row was
/// dropped for it). Not [`crate::validate::Problem`]: the editor's Import dialog words these, not its Problems tab.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ImportProblem {
    /// The row in the file, 1-based with the header as row 1 (0: the table as a whole).
    pub row: usize,
    /// The column's header (its English name, not the file's).
    pub column: String,
    pub code: String,
    pub params: Value,
    /// Present (true or false) for a value a setter threw on; absent for a member-list part and `too_many`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<bool>,
}

/// What `importTable` returns.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ImportResult {
    pub table: CsvTable,
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    pub problems: Vec<ImportProblem>,
    /// Headers no column took (trimmed), in file order.
    pub unknown: Vec<String>,
    /// The channels (by the number they end with) that had a mode the editor does not know and are now plain: the
    /// CSV has no word for such a mode, so the row's Mode cell made the channel plain and its mode tag is dropped,
    /// as in the web app. Not in csv.js's result (which says nothing of it), so not serialised.
    #[serde(skip)]
    pub unknown_mode_plain: Vec<u16>,
}

/// One file's result in [`ImportAll`] (JS `{name, ...importTable()}`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NamedResult {
    pub name: String,
    #[serde(flatten)]
    pub result: ImportResult,
}

/// What `importAll` returns: a result per file it imported, in `ORDER`, and the files that matched no table.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ImportAll {
    pub results: Vec<NamedResult>,
    pub skipped: Vec<String>,
}

/// csv.js `Bad("not_a_table")`: no table's columns match (or a channels file lacks Name or RX Frequency).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportError {
    NotATable,
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("not_a_table")
    }
}

impl std::error::Error for ImportError {}

/// csv.js `Bad`: a code and its params.
#[derive(Debug)]
pub(super) struct Bad {
    pub(super) code: &'static str,
    pub(super) params: Value,
}

fn bad(code: &'static str) -> Bad {
    Bad {
        code,
        params: json!({}),
    }
}

fn bad_with(code: &'static str, params: Value) -> Bad {
    Bad { code, params }
}

fn range(lo: i64, hi: i64) -> Bad {
    bad_with("range", json!({"min": lo, "max": hi}))
}

fn bad_value(value: &str, allowed: &str) -> Bad {
    bad_with("bad_value", json!({"value": value, "allowed": allowed}))
}

// --- RFC 4180 ---

/// JS `String.prototype.trim`.
fn trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

/// csv.js `parse`: rows of fields. A leading byte order mark is dropped; the delimiter is the first `,` `;` or tab
/// outside quotes on the first line; a quote opens a quoted field only at the start of a field; blank lines are
/// skipped (a line holding only `""` is kept).
pub fn parse(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let delim = sniff(text);
    let chars: Vec<char> = text.chars().collect();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let (mut quoted, mut any) = (false, false);
    let end_row = |row: &mut Vec<String>, field: &mut String, any: &mut bool, rows: &mut Vec<_>| {
        row.push(std::mem::take(field));
        if row.len() > 1 || !row[0].is_empty() || *any {
            rows.push(std::mem::take(row));
        } else {
            row.clear();
        }
        *any = false;
    };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if quoted {
            if c == '"' {
                if chars.get(i + 1) == Some(&'"') {
                    field.push('"');
                    i += 1;
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.is_empty() {
            quoted = true;
            any = true;
        } else if c == delim {
            row.push(std::mem::take(&mut field));
        } else if c == '\r' || c == '\n' {
            if c == '\r' && chars.get(i + 1) == Some(&'\n') {
                i += 1;
            }
            end_row(&mut row, &mut field, &mut any, &mut rows);
        } else {
            field.push(c);
        }
        i += 1;
    }
    if !field.is_empty() || !row.is_empty() || any {
        end_row(&mut row, &mut field, &mut any, &mut rows);
    }
    rows
}

fn sniff(text: &str) -> char {
    let mut quoted = false;
    for c in text.chars() {
        if c == '"' {
            quoted = !quoted;
        } else if !quoted && (c == ',' || c == ';' || c == '\t') {
            return c;
        } else if !quoted && (c == '\n' || c == '\r') {
            break;
        }
    }
    ','
}

// --- headers ---

/// JS `/[\n\r  ]/`, which `.` does not match.
fn line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// csv.js `norm`: lower case, `(...)` dropped (no line break inside), then only `a-z`, `0-9` and `#` kept.
fn norm(s: &str) -> String {
    let low: Vec<char> = s.to_lowercase().chars().collect();
    let mut kept = Vec::with_capacity(low.len());
    let mut i = 0;
    while i < low.len() {
        if low[i] == '(' {
            // /\(.*?\)/: the nearest ')' with no line terminator before it
            let close = low[i + 1..]
                .iter()
                .take_while(|c| !line_terminator(**c))
                .position(|&c| c == ')');
            if let Some(j) = close {
                i += j + 2;
                continue;
            }
        }
        kept.push(low[i]);
        i += 1;
    }
    kept.into_iter()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '#')
        .collect()
}

/// csv.js `mapHeader`: the columns a header row names, as (column, cell index), and the headers no column took.
fn map_header(
    t: CsvTable,
    head: &[String],
    f: Family,
) -> (Vec<(&'static Spec, usize)>, Vec<String>) {
    let cols = t.columns(f);
    let mut found: Vec<(&'static Spec, usize)> = Vec::new();
    let mut unknown = Vec::new();
    let mut used = vec![false; cols.len()];
    for (index, hname) in head.iter().enumerate() {
        let n = norm(hname);
        let hit = cols.iter().enumerate().find(|(k, x)| {
            !used[*k]
                && std::iter::once(x.header)
                    .chain(x.aliases.iter().copied())
                    .any(|a| norm(a) == n)
        });
        if let Some((k, col)) = hit {
            used[k] = true;
            found.push((col, index));
        } else if !n.is_empty() {
            unknown.push(trim(hname).to_string());
        }
    }
    (found, unknown)
}

/// csv.js `detect` with family `f`'s columns: the table whose columns the header row names most, among those whose
/// required columns it has; a tie goes to the first in `ORDER`.
pub fn detect(text: &str, f: Family) -> Option<CsvTable> {
    let rows = parse(text);
    let head: &[String] = rows.first().map_or(&[], |r| r.as_slice());
    let (mut best, mut score) = (None, 0);
    for t in ORDER {
        let (found, _) = map_header(t, head, f);
        let keys: HashSet<&str> = found.iter().map(|(c, _)| c.key).collect();
        if !t.required().iter().all(|k| keys.contains(k)) {
            continue;
        }
        if found.len() > score {
            best = Some(t);
            score = found.len();
        }
    }
    best
}

// --- values ---

const YES: [&str; 6] = ["yes", "y", "true", "1", "on", "x"];
const NO: [&str; 6] = ["no", "n", "false", "0", "off", ""];

fn as_bool(s: &str) -> Result<bool, Bad> {
    let v = trim(s).to_lowercase();
    if YES.contains(&v.as_str()) {
        Ok(true)
    } else if NO.contains(&v.as_str()) {
        Ok(false)
    } else {
        Err(bad("bad_bool"))
    }
}

/// A JS integer in `lo..=hi`, from `Number()`: checked before it is narrowed to any field.
fn js_int(s: &str, lo: i64, hi: i64) -> Result<i64, Bad> {
    match js_number(s) {
        Some(n) if n.fract() == 0.0 && n >= lo as f64 && n <= hi as f64 => Ok(n as i64),
        _ => Err(range(lo, hi)),
    }
}

/// csv.js `asInt(lo, hi, blank)`: `blank` is what a blank cell gives (`None`: no such value, so a blank cell is
/// `Number("")`, 0, and must be in range).
fn as_int(s: &str, lo: i64, hi: i64, blank: Option<i64>) -> Result<i64, Bad> {
    let s = trim(s);
    if s.is_empty()
        && let Some(b) = blank
    {
        return Ok(b);
    }
    js_int(s, lo, hi)
}

/// JS `s.replace(",", ".")`: the first comma only.
fn comma(s: &str) -> String {
    s.replacen(',', ".", 1)
}

/// csv.js `asNum(lo, hi)`: blank is 0.
fn as_num(s: &str, lo: f64, hi: f64) -> Result<f64, Bad> {
    let s = comma(trim(s));
    if s.is_empty() {
        return Ok(0.0);
    }
    match js_number(&s) {
        Some(n) if n.is_finite() && n >= lo && n <= hi => Ok(n),
        _ => Err(bad_with(
            "range",
            json!({"min": lo as i64, "max": hi as i64}),
        )),
    }
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// csv.js `asName(max, required)`.
pub(super) fn as_name(s: &str, max: usize, required: bool) -> Result<String, Bad> {
    let s = trim(s);
    if required && s.is_empty() {
        return Err(bad("no_name"));
    }
    if utf16_len(s) > max {
        return Err(bad_with("too_long", json!({"max": max})));
    }
    Ok(s.to_string())
}

/// JS `Math.round`: halves toward +infinity.
fn js_round(x: f64) -> f64 {
    let r = x.round();
    if r - x == -0.5 { r + 1.0 } else { r }
}

/// fields.js `parseFreq`: MHz below 1e4 or Hz, on the 10 Hz grid; `None` unless 0 < hz < 1 GHz.
pub fn parse_freq(text: &str) -> Option<u32> {
    parse_freq_upto(text, 999_999_990)
}

/// [`parse_freq`] up to family `f`'s highest channel frequency (the fork's site `fields.js` `parseFreq`: up to
/// 1199.99999 MHz, its GHz marker).
pub fn parse_freq_in(text: &str, f: Family) -> Option<u32> {
    parse_freq_upto(text, crate::fields::freq_max(f))
}

fn parse_freq_upto(text: &str, max: u32) -> Option<u32> {
    let s = trim(text);
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s, None),
    };
    let digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
    if !digits(int) || frac.is_some_and(|f| !digits(f)) {
        return None;
    }
    let n = js_number(s)?;
    let hz = if n < 1e4 {
        js_round(n * 1e5) * 10.0
    } else {
        js_round(n / 10.0) * 10.0
    };
    (hz > 0.0 && hz <= max as f64).then_some(hz as u32)
}

/// csv.js `asFreq(blank)`.
fn as_freq(s: &str, blank: Option<u32>) -> Result<u32, Bad> {
    if let Some(b) = blank
        && trim(s).is_empty()
    {
        return Ok(b);
    }
    parse_freq(&comma(trim(s))).ok_or_else(|| bad("bad_freq"))
}

/// A channel's frequency: [`as_freq`] up to family `f`'s highest ([`parse_freq_in`]).
fn as_channel_freq(s: &str, f: Family) -> Result<u32, Bad> {
    parse_freq_in(&comma(trim(s)), f).ok_or_else(|| bad("bad_freq"))
}

/// fields.js `parseTone`: `None` when the text cannot be a tone.
pub fn parse_tone(text: &str) -> Option<Tone> {
    let s = trim(text).to_uppercase();
    if s.is_empty() || s == "NONE" || s == "OFF" {
        return Some(Tone::None);
    }
    let octal =
        |d: &str| (1..=3).contains(&d.len()) && d.bytes().all(|b| (b'0'..=b'7').contains(&b));
    // /^D?([0-7]{1,3})([NI])$/ or /^D([0-7]{1,3})$/
    let body = s.strip_prefix('D').unwrap_or(&s);
    if let Some(last) = body.chars().last() {
        let (digits, inv) = match last {
            'N' => (&body[..body.len() - 1], Some(false)),
            'I' => (&body[..body.len() - 1], Some(true)),
            _ if s.starts_with('D') => (body, None),
            _ => ("", None),
        };
        if octal(digits) {
            return Some(Tone::Dcs {
                code: u16::from_str_radix(digits, 8).unwrap(),
                inverted: inv.unwrap_or(false),
            });
        }
    }
    // /^(\d{2,3})(?:\.(\d))?$/
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s.as_str(), None),
    };
    if (2..=3).contains(&int.len())
        && int.bytes().all(|b| b.is_ascii_digit())
        && frac.is_none_or(|f| f.len() == 1 && f.as_bytes()[0].is_ascii_digit())
    {
        let tenths =
            int.parse::<u16>().unwrap() * 10 + frac.map_or(0, |f| (f.as_bytes()[0] - b'0') as u16);
        if (300..=3000).contains(&tenths) {
            return Some(Tone::Ctcss(tenths));
        }
    }
    None
}

/// csv.js `asTone`.
fn as_tone(s: &str) -> Result<Tone, Bad> {
    let v = comma(trim(s));
    if v == "-" || v.eq_ignore_ascii_case("none") {
        return Ok(Tone::None);
    }
    parse_tone(&v).ok_or_else(|| bad("bad_tone"))
}

/// csv.js `asId`: blank or "0" is none; else a 24-bit ID.
fn as_id(s: &str) -> Result<u32, Bad> {
    let s = trim(s);
    if s.is_empty() || s == "0" {
        return Ok(0);
    }
    match js_number(s) {
        Some(n) if n.fract() == 0.0 && (1.0..=16_777_215.0).contains(&n) => Ok(n as u32),
        _ => Err(bad("id_range")),
    }
}

fn as_power(s: &str) -> Result<u8, Bad> {
    let v = trim(s).to_lowercase();
    if v.is_empty() {
        return Ok(0);
    }
    if let Some((k, _)) = POWER_WORDS.iter().find(|(_, w)| w.to_lowercase() == v) {
        return Ok(*k);
    }
    if v == "middle" {
        return Ok(6);
    }
    if v.bytes().all(|b| b.is_ascii_digit())
        && let Some(n) = js_number(&v)
        && (0.0..=10.0).contains(&n)
    {
        return Ok(n as u8);
    }
    Err(bad_value(trim(s), "Default, Min, Low, Mid, High, Max"))
}

/// csv.js `asWord(TYPES, "group")`: words only.
fn as_call(s: &str) -> Result<CallType, Bad> {
    match trim(s).to_lowercase().as_str() {
        "" | "group" => Ok(CallType::Group),
        "private" => Ok(CallType::Private),
        "all" => Ok(CallType::All),
        _ => Err(bad_value(trim(s), "Group, Private, All")),
    }
}

/// csv.js `path`: a digipeater path, upper case.
fn as_path(s: &str) -> Result<String, Bad> {
    let s = trim(s).to_uppercase();
    if s.is_empty() {
        return Ok(s);
    }
    // /^[A-Z0-9]{1,6}(-([0-9]|1[0-5]))?$/
    let (call, ssid) = match s.split_once('-') {
        Some((c, n)) => (c, Some(n)),
        None => (s.as_str(), None),
    };
    let call_ok = (1..=6).contains(&call.len())
        && call
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    let ssid_ok = ssid.is_none_or(|n| {
        matches!(n.as_bytes(), [d] if d.is_ascii_digit())
            || matches!(n.as_bytes(), [b'1', d] if (b'0'..=b'5').contains(d))
    });
    if call_ok && ssid_ok {
        Ok(s)
    } else {
        Err(bad("bad_path"))
    }
}

/// csv.js `char(s, dflt)`: one printable ASCII character.
fn as_char(s: &str, dflt: &str) -> Result<String, Bad> {
    let v = trim(s);
    if v.is_empty() {
        return Ok(dflt.to_string());
    }
    let units: Vec<u16> = v.encode_utf16().collect();
    if units.len() != 1 || units[0] > 0x7E {
        return Err(bad_value(v, "one character"));
    }
    Ok(v.to_string())
}

// --- references by name ---

const SEP: char = '|';

/// A table's records as references see them: (the number a reference holds, its JS number, its name).
pub(super) struct Pool {
    recs: Vec<(u16, Option<u16>, String)>,
}

impl Pool {
    fn new(recs: impl Iterator<Item = (u16, String)>, max: u16) -> Pool {
        Pool {
            recs: recs
                .map(|(raw, name)| (raw, super::js_num(raw, max), name))
                .collect(),
        }
    }

    /// csv.js `findRef`: `#n` by number, else the exact name, else a case-insensitive name matching exactly one
    /// record. Returns the number the reference holds.
    fn find(&self, text: &str) -> Result<Option<u16>, Bad> {
        let s = trim(text);
        if s.is_empty() {
            return Ok(None);
        }
        if let Some(d) = s.strip_prefix('#')
            && !d.is_empty()
            && d.bytes().all(|b| b.is_ascii_digit())
        {
            let n = js_number(d).unwrap();
            return match self
                .recs
                .iter()
                .find(|(_, js, _)| js.is_some_and(|j| j as f64 == n))
            {
                Some((raw, _, _)) => Ok(Some(*raw)),
                None => Err(bad_with("unknown_ref", json!({"name": s}))),
            };
        }
        let hits: Vec<&(u16, Option<u16>, String)> =
            self.recs.iter().filter(|(_, _, name)| name == s).collect();
        if hits.len() == 1 {
            return Ok(Some(hits[0].0));
        }
        let loose: Vec<&(u16, Option<u16>, String)> = if hits.is_empty() {
            let low = s.to_lowercase();
            self.recs
                .iter()
                .filter(|(_, _, name)| name.to_lowercase() == low)
                .collect()
        } else {
            hits
        };
        if loose.len() == 1 {
            return Ok(Some(loose[0].0));
        }
        Err(bad_with(
            if loose.is_empty() {
                "unknown_ref"
            } else {
                "ambiguous_ref"
            },
            json!({"name": s}),
        ))
    }

    /// csv.js `ref` setter: blank, `0`, `none` or `-` is no reference.
    fn find_ref(&self, s: &str) -> Result<u16, Bad> {
        let v = trim(s);
        if v.is_empty() || v == "0" || v == "-" || v.eq_ignore_ascii_case("none") {
            return Ok(0);
        }
        Ok(self.find(v)?.unwrap_or(0))
    }

    /// csv.js `findRefs`: the parts that resolve, a problem for each that does not, then `too_many`.
    fn find_refs(&self, text: &str, max: usize, bads: &mut Vec<Bad>) -> Vec<u16> {
        let mut out = Vec::new();
        for part in text.split(SEP) {
            if trim(part).is_empty() {
                continue;
            }
            match self.find(part) {
                Ok(n) => out.push(n.unwrap_or(0)),
                Err(e) => bads.push(e),
            }
        }
        if out.len() > max {
            bads.push(bad_with(
                "too_many",
                json!({"max": max, "count": out.len()}),
            ));
            out.truncate(max);
        }
        out
    }

    /// [`Pool::find_refs`] for an edit, which refuses rather than drops: the parts in order, or the first part that
    /// does not resolve (`unknown_ref`, `ambiguous_ref`), or `too_many` past `max`.
    pub(super) fn find_all(&self, text: &str, max: usize) -> Result<Vec<u16>, Bad> {
        let mut out = Vec::new();
        for part in text.split(SEP) {
            if trim(part).is_empty() {
                continue;
            }
            out.push(self.find(part)?.unwrap_or(0));
        }
        if out.len() > max {
            return Err(bad_with(
                "too_many",
                json!({"max": max, "count": out.len()}),
            ));
        }
        Ok(out)
    }
}

/// What a row's setters read besides the cell: the other tables, by name.
pub(super) struct Cx<'a> {
    pub(super) contacts: Pool,
    rx_lists: Pool,
    aprs: Pool,
    pub(super) channels: Pool,
    systems: &'a [System],
    pub(super) family: Family,
}

impl<'a> Cx<'a> {
    pub(super) fn of(cp: &'a Codeplug) -> Cx<'a> {
        Cx {
            contacts: Pool::new(
                cp.contacts.iter().map(|c| (c.number, c.name.clone())),
                MAX_CONTACTS,
            ),
            rx_lists: Pool::new(
                cp.rx_lists
                    .iter()
                    .map(|l| (l.number as u16, l.name.clone())),
                MAX_RX_LISTS as u16,
            ),
            aprs: Pool::new(
                cp.aprs.iter().map(|a| (a.number as u16, a.name.clone())),
                MAX_APRS as u16,
            ),
            channels: Pool::new(
                cp.channels
                    .iter()
                    .map(|e| (e.channel.number, e.channel.name.clone())),
                MAX_CHANNELS,
            ),
            systems: &cp.systems,
            family: cp.family,
        }
    }
}

// --- the setters ---

/// The Number column: `asInt(1, max, null)`.
fn set_number(num: &mut Option<u16>, s: &str, max: u16) -> Result<(), Bad> {
    let blank = trim(s).is_empty();
    let n = as_int(s, 1, max as i64, Some(0))?;
    *num = if blank { None } else { Some(n as u16) };
    Ok(())
}

pub(super) fn set_contact(c: &mut Contact, col: Col, s: &str) -> Result<(), Bad> {
    match col {
        Col::Name => c.name = as_name(s, 16, true)?,
        Col::ContactId => c.id = as_int(s, 1, 0xFF_FFFF, None)? as u32,
        Col::CallType => c.call = as_call(s)?,
        Col::ContactTs => {
            let ts = as_int(s, 0, 2, Some(0))? as u8;
            c.ts = (ts != 0).then_some(ts);
        }
        _ => unreachable!("not a contact column: {col:?}"),
    }
    Ok(())
}

pub(super) fn set_dtmf(d: &mut DtmfContact, col: Col, s: &str) -> Result<(), Bad> {
    match col {
        Col::Name => d.name = as_name(s, 16, true)?,
        Col::Code => {
            let v = trim(s).to_uppercase();
            if !valid_dtmf(&v) {
                return Err(bad("bad_dtmf"));
            }
            d.code = v;
        }
        _ => unreachable!("not a DTMF column: {col:?}"),
    }
    Ok(())
}

/// csv.js `coordText`'s inverse for APRS and channels: `asNum(-90, 90)` / `asNum(-180, 180)`.
pub(super) fn set_aprs(a: &mut AprsConfig, col: Col, s: &str) -> Result<(), Bad> {
    match col {
        Col::Name => a.name = as_name(s, 8, true)?,
        Col::Ssid => a.ssid = as_int(s, 0, 15, Some(0))? as u8,
        Col::Path1 => a.path1 = as_path(s)?,
        Col::Path2 => a.path2 = as_path(s)?,
        Col::SymTable => a.sym_table = as_char(s, "/")?,
        Col::SymCode => a.sym_code = as_char(s, ">")?,
        Col::Comment => a.comment = as_name(s, 23, false)?,
        Col::AprsTx => a.tx_hz = as_freq(s, Some(0))?,
        Col::Baud300 => a.baud300 = as_bool(s)?,
        Col::UseFixed => a.use_fixed = as_bool(s)?,
        Col::AprsLat => a.lat = as_num(s, -90.0, 90.0)?,
        Col::AprsLon => a.lon = as_num(s, -180.0, 180.0)?,
        Col::Qsy => a.qsy = as_bool(s)?,
        Col::Silent => a.silent = as_bool(s)?,
        Col::Ambiguity => a.ambiguity = as_int(s, 0, 4, Some(0))? as u8,
        _ => unreachable!("not an APRS column: {col:?}"),
    }
    Ok(())
}

const NXDN: u8 = 4;
const SCRAMBLER: u8 = 8;
const T3: u8 = 1;
const YSF: u8 = 6;
const M17: u8 = 7;
const DSTAR: u8 = 9;
const RAN_MAX: i64 = 63;
const DGID_MAX: i64 = 127;
/// The kinds whose RX Only column is the tag's TX flag (csv.js `[1, YSF, M17, SCRAMBLER, DSTAR]`).
const TAG_TX_KINDS: [u8; 5] = [T3, YSF, M17, SCRAMBLER, DSTAR];

/// csv.js `MODE_WORDS`: a word a file may use for the mode, and the kind it means (0: plain).
const MODE_WORDS: [(&str, u8); 17] = [
    ("fm", 0),
    ("dmr", 0),
    ("analog", 0),
    ("digital", 0),
    ("nxdn", 4),
    ("ysf", 6),
    ("c4fm", 6),
    ("fusion", 6),
    ("system fusion", 6),
    ("yaesu system fusion", 6),
    ("p25", 2),
    ("p25t", 3),
    ("t3", 1),
    ("am", 5),
    ("m17", 7),
    ("d-star", 9),
    ("dstar", 9),
];
const MODE_ALLOWED: &str = "FM, DMR, NXDN, NXDN Scrambler, YSF, P25, P25T, T3, AM, M17, D-STAR";

fn set_rate(e: &mut ChannelEntry, rate: bool) {
    if let Some(Params::Nxdn { rate9600, .. } | Params::NxdnS { rate9600, .. }) = e.params_mut() {
        *rate9600 = rate;
    }
}

/// csv.js `modeCol.set`.
/// The fork's Mode column (csv.js `modeCol.set`): a kind's name makes the channel that kind.
fn set_mode(e: &mut ChannelEntry, s: &str, systems: &[System], f: Family) -> Result<(), Bad> {
    let v = trim(s).to_lowercase();
    if v.is_empty() {
        return Ok(());
    }
    let kind = |e: &mut ChannelEntry, id: u8| {
        e.js_set_kind(id, systems, f)
            .expect("every kind csv.js names has a codec")
    };
    if matches!(
        v.as_str(),
        "nxdn scrambler" | "nxdn-s" | "nxdn 9600 scrambler" | "nxdn 4800 scrambler"
    ) {
        kind(e, SCRAMBLER);
        set_rate(e, v != "nxdn 4800 scrambler");
        return Ok(());
    }
    if matches!(v.as_str(), "nxdn48" | "nxdn96" | "nxdn 4800" | "nxdn 9600") {
        kind(e, NXDN);
        set_rate(e, v == "nxdn96" || v == "nxdn 9600");
        return Ok(());
    }
    // JS looks the word up on a plain object, so `constructor` (any case: the cell is lowered first) and `__proto__`
    // find Object.prototype's and the web app throws a TypeError out of importTable (checked in Node at c33a716;
    // `toString` lowers to `tostring` and is a bad_value there too). Here every unknown word is a bad_value.
    let Some(&(_, id)) = MODE_WORDS.iter().find(|(w, _)| *w == v) else {
        return Err(bad_value(trim(s), MODE_ALLOWED));
    };
    if id != 0 {
        kind(e, id);
    } else {
        // MODES' key for the word, else the stock CPS's Analog / Digital, else DMR
        e.js_set_plain(!(v == "fm" || v == "analog"));
    }
    Ok(())
}

fn is_nxdn(e: &ChannelEntry) -> bool {
    matches!(e.kind_id(), Some(NXDN | SCRAMBLER)) && e.params().is_some()
}

/// csv.js `ranCol.set`.
fn set_ran(e: &mut ChannelEntry, s: &str, tx: bool) -> Result<(), Bad> {
    let s = trim(s);
    if !is_nxdn(e) {
        if s.is_empty() {
            return Ok(());
        }
        return Err(bad_value(s, "NXDN channels"));
    }
    let Some(Params::Nxdn { rx_ran, tx_ran, .. } | Params::NxdnS { rx_ran, tx_ran, .. }) =
        e.params_mut()
    else {
        return Ok(());
    };
    if s.is_empty() {
        if tx {
            *tx_ran = tx_ran_default(*rx_ran);
        }
        return Ok(());
    }
    let n = js_int(s, 0, RAN_MAX)? as u8;
    if tx {
        *tx_ran = n;
    } else {
        *rx_ran = n;
    }
    Ok(())
}

/// The YSF data type's words (csv.js `DT_WORDS`).
const DT_WORDS: [(&str, u8); 12] = [
    ("v/d-1", 0),
    ("vd1", 0),
    ("v/d mode 1", 0),
    ("data fr", 1),
    ("data", 1),
    ("dn", 2),
    ("v/d-2", 2),
    ("vd2", 2),
    ("v/d mode 2", 2),
    ("vw", 3),
    ("voice fr", 3),
    ("voice", 3),
];

/// csv.js `ysfCol(...).set` for the YSF columns.
fn set_ysf(e: &mut ChannelEntry, col: Col, s: &str) -> Result<(), Bad> {
    let s = trim(s);
    if e.kind_id() != Some(YSF) || e.params().is_none() {
        if s.is_empty() {
            return Ok(());
        }
        return Err(bad_value(s, "YSF channels"));
    }
    let Some(Params::Ysf {
        dt,
        narrow,
        rx_dgid,
        tx_dgid,
        dest,
    }) = e.params_mut()
    else {
        return Ok(());
    };
    match col {
        Col::YsfDt => {
            if s.is_empty() {
                return Ok(());
            }
            let v = s.to_lowercase();
            let n = match DT_WORDS.iter().find(|(w, _)| *w == v) {
                Some(&(_, n)) => Some(n as f64),
                None if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => js_number(&v),
                None => None,
            };
            match n {
                Some(n) if (0.0..=3.0).contains(&n) => *dt = n as u8,
                _ => return Err(bad_value(s, "V/D-1, Data FR, DN, VW")),
            }
        }
        Col::YsfDev => {
            if s.is_empty() {
                return Ok(());
            }
            let v = s.to_lowercase();
            if v != "wide" && v != "narrow" {
                return Err(bad_value(s, "Wide, Narrow"));
            }
            *narrow = v == "narrow";
        }
        Col::RxDgid | Col::TxDgid => {
            if s.is_empty() {
                if col == Col::TxDgid {
                    *tx_dgid = *rx_dgid;
                }
                return Ok(());
            }
            let n = js_int(s, 0, DGID_MAX)? as u8;
            if col == Col::TxDgid {
                *tx_dgid = n;
            } else {
                *rx_dgid = n;
            }
        }
        Col::YsfDest => {
            if s.is_empty() {
                *dest = "ALL".to_string();
                return Ok(());
            }
            if utf16_len(s) > 10 || s.chars().any(|c| !(' '..='~').contains(&c)) {
                return Err(bad_value(s, "up to 10 printable ASCII characters"));
            }
            *dest = s.to_string();
        }
        _ => unreachable!(),
    }
    Ok(())
}

/// csv.js `dstarCol(...).set`.
fn set_dstar(e: &mut ChannelEntry, col: Col, s: &str, header: &str) -> Result<(), Bad> {
    let value = trim(s);
    if e.kind_id() != Some(DSTAR) {
        if value.is_empty() {
            return Ok(());
        }
        return Err(bad_value(value, "D-STAR"));
    }
    if !dstar::call_valid(col == Col::Ur, value) {
        return Err(bad_value(value, header));
    }
    if let Some(Params::Dstar { ur, rpt1, rpt2 }) = e.params_mut() {
        let f = match col {
            Col::Ur => ur,
            Col::Rpt1 => rpt1,
            _ => rpt2,
        };
        *f = value.to_string();
    }
    Ok(())
}

/// csv.js `m17Col(...).set`.
fn set_m17(e: &mut ChannelEntry, col: Col, s: &str) -> Result<(), Bad> {
    if trim(s).is_empty() {
        return Ok(());
    }
    if e.kind_id() != Some(M17) {
        return Err(bad_value(s, "M17"));
    }
    let v = trim(s);
    let Some(Params::M17 { can, dest }) = e.params_mut() else {
        return Ok(());
    };
    if col == Col::M17Can {
        *can = as_int(v, 0, 15, None)? as u8;
    } else {
        if !m17::call_ok(v) {
            return Err(bad_value(v, "A\u{2013}Z, 0\u{2013}9, / . - (1\u{2013}9)"));
        }
        *dest = v.to_uppercase();
    }
    Ok(())
}

pub(super) fn set_channel(e: &mut ChannelEntry, spec: &Spec, s: &str, cx: &Cx) -> Result<(), Bad> {
    let col = spec.col;
    let c = &mut e.channel;
    match col {
        Col::Name => c.name = as_name(s, 16, true)?,
        _ if cx.family == Family::Upstream && upstream_col(col) => {
            return set_upstream(e, col, s, cx);
        }
        Col::Mode => return set_mode(e, s, cx.systems, cx.family),
        Col::RxHz => c.rx_hz = as_channel_freq(s, cx.family)?,
        Col::TxHz => c.tx_hz = as_channel_freq(s, cx.family)?,
        Col::Power => c.power = as_power(s)?,
        Col::Tot => {
            let t = as_int(s, 0, 3825, Some(0))? as u16;
            c.tot_15s = t.div_ceil(15) as u8;
            c.tot_s = (!t.is_multiple_of(15)).then_some(t);
        }
        Col::Bw => {
            let v = comma(trim(s));
            let v = strip_khz(&v);
            c.flags.wide_25k = match v {
                "" | "12.5" => false,
                "25" => true,
                _ => return Err(bad_value(trim(s), "12.5, 25")),
            };
        }
        Col::RxTone => c.rx_tone = as_tone(s)?,
        Col::TxTone => c.tx_tone = as_tone(s)?,
        Col::Squelch => c.squelch = as_int(s, 0, 22, Some(0))? as u8,
        Col::ColorCode => c.color_code = as_int(s, 0, 15, Some(1))? as u8,
        Col::Timeslot => {
            let n = match slot_word(trim(s)) {
                Some(n) => n,
                None => as_int(s, 1, 2, Some(1))?,
            };
            c.ts2 = n == 2;
        }
        Col::RxRan => return set_ran(e, s, false),
        Col::TxRan => return set_ran(e, s, true),
        Col::M17Can | Col::M17Dest => return set_m17(e, col, s),
        Col::AcceptBadCrc => {
            if trim(s).is_empty() {
                return Ok(());
            }
            if e.kind_id() != Some(T3) {
                return Err(bad_value(s, "T3"));
            }
            e.channel.flags.accept_bad_crc = as_bool(s)?;
        }
        Col::YsfDt | Col::YsfDev | Col::RxDgid | Col::TxDgid | Col::YsfDest => {
            return set_ysf(e, col, s);
        }
        Col::Ur | Col::Rpt1 | Col::Rpt2 => return set_dstar(e, col, s, spec.header),
        Col::Contact => {
            c.tx_contact = cx.contacts.find_ref(s)?;
            c.dangling.contact = false;
        }
        Col::RxList => {
            c.rx_list = cx.rx_lists.find_ref(s)? as u8;
            c.dangling.rx_list = false;
        }
        Col::AprsRef => {
            c.aprs = cx.aprs.find_ref(s)? as u8;
            c.dangling.aprs = false;
        }
        Col::DmrId => {
            let id = as_id(s)?;
            c.dmr_id_override = (id != 0).then_some(id);
        }
        Col::RxOnly => {
            let tag_tx = e.kind_id().is_some_and(|k| TAG_TX_KINDS.contains(&k));
            if tag_tx && trim(s).is_empty() {
                return Ok(());
            }
            let rx_only = as_bool(s)?;
            if tag_tx {
                e.set_tag_tx(!rx_only);
            } else {
                e.channel.flags.rx_only = rx_only;
            }
        }
        Col::ScramblerKeyId => {
            if trim(s).is_empty() {
                return Ok(());
            }
            if e.kind_id() != Some(SCRAMBLER) {
                return Err(bad_value(trim(s), "an NXDN Scrambler channel"));
            }
            let k = as_int(s, 0, RAN_MAX, None)? as u8;
            if let Some(Params::NxdnS { key_id, .. }) = e.params_mut() {
                *key_id = Some(k);
            }
        }
        Col::ScramblerTx => {
            if trim(s).is_empty() {
                return Ok(());
            }
            if e.kind_id() != Some(SCRAMBLER) {
                return Err(bad_value(trim(s), "an NXDN Scrambler channel"));
            }
            let tx = as_bool(s)?;
            e.set_tag_tx(tx);
        }
        Col::AllSkip => c.flags.all_skip = as_bool(s)?,
        Col::ZoneSkip => c.flags.zone_skip = as_bool(s)?,
        Col::Vox => c.flags.vox = as_bool(s)?,
        Col::ToneBurst => c.flags.tone_burst = as_bool(s)?,
        Col::NoBeep => c.flags.no_beep = as_bool(s)?,
        Col::NoEco => c.flags.no_eco = as_bool(s)?,
        Col::Dmo => c.flags.dmo = as_bool(s)?,
        Col::Roam => c.flags.roam = as_bool(s)?,
        Col::AliasTs1 => c.flags.talker_alias_ts1 = as_int(s, 0, 3, Some(0))? as u8,
        Col::AliasTs2 => c.flags.talker_alias_ts2 = as_int(s, 0, 3, Some(0))? as u8,
        Col::UseLocation => c.flags.use_location = as_bool(s)?,
        Col::Lat => c.lat = as_num(s, -90.0, 90.0)?,
        Col::Lon => c.lon = as_num(s, -180.0, 180.0)?,
        Col::Sfr => c.flags.sfr = as_bool(s)?,
        Col::SfrA => c.flags.sfr_a = as_int(s, 0, 255, Some(0))? as u8,
        Col::SfrB => c.flags.sfr_b = as_int(s, 0, 255, Some(0))? as u8,
        _ => unreachable!("not a channel column: {col:?}"),
    }
    Ok(())
}

/// The channel columns whose setter upstream's csv.js (dd35ee19e) spells differently from the fork's.
fn upstream_col(col: Col) -> bool {
    matches!(
        col,
        Col::Mode
            | Col::Tot
            | Col::RxTone
            | Col::TxTone
            | Col::Power
            | Col::Squelch
            | Col::Timeslot
            | Col::AcceptBadCrc
            | Col::RxOnly
            | Col::Contact
            | Col::RxList
            | Col::AprsRef
    )
}

/// Upstream csv.js's setters for [`upstream_col`]: Mode is the base record's FM or DMR (a channel of a kind keeps its
/// kind), the timeout rounds up to its 15 s steps, a tone has no `none` word, power no `Middle`, squelch 0-21, the
/// time slot a number, accept-invalid-CRC and RX Only plain flags, and a reference cell has no `0`/`none` word.
fn set_upstream(e: &mut ChannelEntry, col: Col, s: &str, cx: &Cx) -> Result<(), Bad> {
    let c = &mut e.channel;
    match col {
        Col::Mode => {
            let v = trim(s).to_lowercase();
            c.dmr = match v.as_str() {
                "" | "fm" => false,
                "dmr" => true,
                _ => return Err(bad_value(trim(s), "FM, DMR")),
            };
        }
        Col::Tot => {
            let t = as_int(s, 0, 3825, Some(0))? as u16;
            c.tot_15s = t.div_ceil(15) as u8;
            c.tot_s = None;
        }
        Col::RxTone => c.rx_tone = parse_tone(&comma(trim(s))).ok_or_else(|| bad("bad_tone"))?,
        Col::TxTone => c.tx_tone = parse_tone(&comma(trim(s))).ok_or_else(|| bad("bad_tone"))?,
        Col::Power => {
            if trim(s).eq_ignore_ascii_case("middle") {
                return Err(bad_value(trim(s), "Default, Min, Low, Mid, High, Max"));
            }
            c.power = as_power(s)?;
        }
        Col::Squelch => c.squelch = as_int(s, 0, 21, Some(0))? as u8,
        Col::Timeslot => c.ts2 = as_int(s, 1, 2, Some(1))? == 2,
        Col::AcceptBadCrc => c.flags.accept_bad_crc = as_bool(s)?,
        Col::RxOnly => c.flags.rx_only = as_bool(s)?,
        Col::Contact => {
            c.tx_contact = cx.contacts.find(trim(s))?.unwrap_or(0);
            c.dangling.contact = false;
        }
        Col::RxList => {
            c.rx_list = cx.rx_lists.find(trim(s))?.unwrap_or(0) as u8;
            c.dangling.rx_list = false;
        }
        Col::AprsRef => {
            c.aprs = cx.aprs.find(trim(s))?.unwrap_or(0) as u8;
            c.dangling.aprs = false;
        }
        _ => unreachable!("not an upstream column: {col:?}"),
    }
    Ok(())
}

/// JS `.replace(/\s*khz$/i, "")`.
fn strip_khz(v: &str) -> &str {
    let n = v.len();
    if n >= 3 && v.is_char_boundary(n - 3) && v[n - 3..].eq_ignore_ascii_case("khz") {
        v[..n - 3].trim_end_matches(js_space)
    } else {
        v
    }
}

/// JS `/^slot\s*([12])$/i`.
fn slot_word(v: &str) -> Option<i64> {
    if v.len() < 5 || !v.is_char_boundary(4) || !v[..4].eq_ignore_ascii_case("slot") {
        return None;
    }
    let rest = v[4..].trim_start_matches(js_space);
    match rest {
        "1" => Some(1),
        "2" => Some(2),
        _ => None,
    }
}

/// model.js `applyLowFm`: a plain channel receiving in the low FM band (66-88 MHz) is FM, receive only, its
/// TX frequency its RX.
pub(super) fn apply_low_fm(e: &mut ChannelEntry) {
    let hz = e.channel.rx_hz;
    if !(66_000_000..=88_000_000).contains(&hz) {
        return;
    }
    e.js_set_plain(false);
    e.channel.flags.rx_only = true;
    e.channel.tx_hz = e.channel.rx_hz;
}

// --- the import ---

/// The rows of one table, set against the model as it was: each record with the record it was (its index in the
/// old table, or `None` for a new one) and its JS number (`None`: null).
struct Outcome<R> {
    out: Vec<(Option<usize>, Option<u16>, R)>,
    taken: Vec<bool>,
    added: usize,
    updated: usize,
    problems: Vec<ImportProblem>,
}

/// csv.js `importTable`'s row loop. `raw` is the number a record holds now (references hold it); `set` sets one
/// cell on a record (Number excluded), pushing member-list problems to its `Vec`.
#[allow(clippy::too_many_arguments)]
fn rows_of<R: Clone>(
    t: CsvTable,
    f: Family,
    rows: &[Vec<String>],
    found: &[(&'static Spec, usize)],
    old: &[R],
    raw: impl Fn(&R) -> u16,
    name: impl Fn(&R) -> &str,
    create: impl Fn() -> R,
    mut set: impl FnMut(&mut R, &Spec, &str, &mut Vec<Bad>) -> Result<(), Bad>,
    mut post: impl FnMut(&mut R, &Row),
) -> Outcome<R> {
    let max = t.limit() as u16;
    let has_number = found.iter().any(|(c, _)| c.key == "number");
    let required = t.required();
    let mut taken = vec![false; old.len()];
    let mut o = Outcome {
        out: Vec::new(),
        taken: Vec::new(),
        added: 0,
        updated: 0,
        problems: Vec::new(),
    };
    for (i, row) in rows.iter().enumerate().skip(1) {
        if row.iter().all(|v| trim(v).is_empty()) {
            continue;
        }
        let cell = |key: &str| {
            found
                .iter()
                .find(|(c, _)| c.key == key)
                .map(|(_, idx)| row.get(*idx).map_or("", String::as_str))
        };
        // the record this row stands for: same number, else same name, else a new one
        let mut rec: Option<usize> = None;
        let n_text = if has_number {
            trim(cell("number").unwrap_or(""))
        } else {
            ""
        };
        if !n_text.is_empty() {
            // JS String(x.number): "null" for a record with none
            rec = (0..old.len()).find(|&k| {
                !taken[k]
                    && super::js_num(raw(&old[k]), max)
                        .map_or_else(|| "null".to_string(), |n| n.to_string())
                        == n_text
            });
        }
        let name_text = trim(cell("name").unwrap_or(""));
        if rec.is_none() && !name_text.is_empty() {
            rec = (0..old.len()).find(|&k| !taken[k] && name(&old[k]) == name_text);
        }
        let fresh = rec.is_none();
        let (mut work, mut num) = match rec {
            Some(k) => {
                taken[k] = true;
                (old[k].clone(), super::js_num(raw(&old[k]), max))
            }
            None => (create(), None),
        };
        let mut skip = false;
        let mut seen = Row {
            fresh,
            set: HashSet::new(),
            bad: HashSet::new(),
        };
        for (spec, index) in found {
            let s = row.get(*index).map_or("", String::as_str);
            let mut bads = Vec::new();
            let r = if spec.col == Col::Number {
                set_number(&mut num, s, max)
            } else {
                set(&mut work, spec, s, &mut bads)
            };
            for b in bads {
                o.problems.push(ImportProblem {
                    row: i + 1,
                    column: spec.header.to_string(),
                    code: b.code.to_string(),
                    params: b.params,
                    skipped: None,
                });
            }
            match &r {
                Ok(()) => {
                    seen.set.insert(spec.key);
                }
                Err(_) => {
                    seen.bad.insert(spec.key);
                }
            }
            if let Err(e) = r {
                // a new record must not be saved without a required value (a fork channel: nor as default FM when
                // its explicit mode is invalid)
                let lost = fresh
                    && (required.contains(&spec.key)
                        || (t == CsvTable::Channels && f == Family::Fork && spec.key == "mode"));
                o.problems.push(ImportProblem {
                    row: i + 1,
                    column: spec.header.to_string(),
                    code: e.code.to_string(),
                    params: e.params,
                    skipped: Some(lost),
                });
                skip |= lost;
            }
        }
        if !skip && name(&work).is_empty() {
            o.problems.push(ImportProblem {
                row: i + 1,
                column: "Name".to_string(),
                code: "no_name".to_string(),
                params: json!({}),
                skipped: Some(true),
            });
            skip = true;
        }
        if skip {
            continue;
        }
        post(&mut work, &seen);
        if fresh {
            o.added += 1;
        } else {
            o.updated += 1;
        }
        o.out.push((rec, num, work));
    }
    o.taken = taken;
    o
}

/// What a row did, for the table's `post` step: whether it made a new record, and the columns it gave a value and a
/// bad value (csv.js `set`, `bad`).
struct Row {
    fresh: bool,
    set: HashSet<&'static str>,
    bad: HashSet<&'static str>,
}

/// The numbers the records end with (model.js `assignNumbers` over the JS numbers; 0 for none), and the references
/// to remap: the number each kept record held to the one it ends with. `gone` are the numbers of the records
/// removed (a number a kept record also holds is not one: its references stay with that record).
fn renumber<R>(
    o: &Outcome<R>,
    old_raw: &[u16],
    max: u16,
) -> (Vec<u16>, HashMap<u16, u16>, HashSet<u16>) {
    let mut taken = HashSet::new();
    let mut finals = vec![0u16; o.out.len()];
    let mut todo = Vec::new();
    for (i, (_, n, _)) in o.out.iter().enumerate() {
        match *n {
            Some(n) if (1..=max).contains(&n) && !taken.contains(&n) => {
                taken.insert(n);
                finals[i] = n;
            }
            _ => todo.push(i),
        }
    }
    let mut next = 1u32;
    for i in todo {
        while next <= max as u32 && taken.contains(&(next as u16)) {
            next += 1;
        }
        finals[i] = if next <= max as u32 { next as u16 } else { 0 };
        if next <= max as u32 {
            taken.insert(next as u16);
        }
        next += 1;
    }
    let kept: HashSet<u16> = o
        .out
        .iter()
        .filter_map(|(k, _, _)| k.map(|k| old_raw[k]))
        .filter(|&r| r != 0)
        .collect();
    let mut map = HashMap::new();
    for ((k, _, _), &f) in o.out.iter().zip(&finals) {
        if let Some(k) = k {
            let r = old_raw[*k];
            if r != 0 && r != f {
                map.entry(r).or_insert(f);
            }
        }
    }
    let gone = old_raw
        .iter()
        .zip(&o.taken)
        .filter(|(r, t)| !**t && **r != 0 && !kept.contains(r))
        .map(|(r, _)| *r)
        .collect();
    (finals, map, gone)
}

/// The number of records missing from the file.
fn removed<R>(o: &Outcome<R>) -> usize {
    o.taken.iter().filter(|t| !**t).count()
}

/// csv.js `importTable(m, text, table = detect(text))`: imports one table's CSV into `cp` and returns what changed.
/// `cp` is changed in place. `NotATable` when `table` is `None` and no table's columns match, or a channels file
/// lacks a Name or RX Frequency column.
pub fn import_table(
    cp: &mut Codeplug,
    text: &str,
    table: Option<CsvTable>,
) -> Result<ImportResult, ImportError> {
    let f = cp.family;
    let t = match table {
        Some(t) => t,
        None => detect(text, f).ok_or(ImportError::NotATable)?,
    };
    let rows = parse(text);
    let head: &[String] = rows.first().map_or(&[], |r| r.as_slice());
    let (mut found, unknown) = map_header(t, head, f);
    // the fork's channels: the required columns and the column order (upstream's importTable has neither)
    if t == CsvTable::Channels && f == Family::Fork {
        let keys: HashSet<&str> = found.iter().map(|(c, _)| c.key).collect();
        if !t.required().iter().all(|k| keys.contains(k)) {
            return Err(ImportError::NotATable);
        }
        // the mode and RX DG-ID first; Scrambler TX last (it overrides the receive-only stand-in)
        let rank = |k: &str| match k {
            "mode" => 0,
            "rxDgid" => 1,
            "scramblerTx" => 3,
            _ => 2,
        };
        found.sort_by_key(|(c, _)| rank(c.key));
    }
    let limit = t.limit();
    let mut unknown_mode_plain = Vec::new();
    let (added, updated, removed_n, mut problems, count) = match t {
        CsvTable::Contacts => {
            let o = {
                let old = cp.contacts.clone();
                rows_of(
                    t,
                    f,
                    &rows,
                    &found,
                    &old,
                    |c| c.number,
                    |c| &c.name,
                    new_contact,
                    |c, spec, s, _| set_contact(c, spec.col, s),
                    |_, _| {},
                )
            };
            let old_raw: Vec<u16> = cp.contacts.iter().map(|c| c.number).collect();
            let (finals, map, gone) = renumber(&o, &old_raw, MAX_CONTACTS);
            cp.contacts = o
                .out
                .iter()
                .zip(&finals)
                .map(|((_, _, c), &f)| Contact {
                    number: f,
                    ..c.clone()
                })
                .collect();
            cp.clear_refs(Table::Contacts, &gone);
            cp.remap(Table::Contacts, &map);
            (o.added, o.updated, removed(&o), o.problems, o.out.len())
        }
        CsvTable::RxLists => {
            let o = {
                let cx = Cx::of(cp);
                let old = cp.rx_lists.clone();
                rows_of(
                    t,
                    f,
                    &rows,
                    &found,
                    &old,
                    |l| l.number as u16,
                    |l| &l.name,
                    || RxList {
                        number: 0,
                        name: String::new(),
                        members: Vec::new(),
                        dangling: Vec::new(),
                    },
                    |l, spec, s, bads| {
                        match spec.col {
                            Col::Name => l.name = as_name(s, 16, true)?,
                            Col::Members => {
                                l.members = cx.contacts.find_refs(s, 32, bads);
                                l.dangling = Vec::new();
                            }
                            c => unreachable!("not an rx list column: {c:?}"),
                        }
                        Ok(())
                    },
                    |_, _| {},
                )
            };
            let old_raw: Vec<u16> = cp.rx_lists.iter().map(|l| l.number as u16).collect();
            let (finals, map, gone) = renumber(&o, &old_raw, MAX_RX_LISTS as u16);
            cp.rx_lists = o
                .out
                .iter()
                .zip(&finals)
                .map(|((_, _, l), &f)| RxList {
                    number: f as u8,
                    ..l.clone()
                })
                .collect();
            cp.clear_refs(Table::RxLists, &gone);
            cp.remap(Table::RxLists, &map);
            (o.added, o.updated, removed(&o), o.problems, o.out.len())
        }
        CsvTable::DtmfContacts => {
            let o = {
                let old = cp.dtmf_contacts.clone();
                rows_of(
                    t,
                    f,
                    &rows,
                    &found,
                    &old,
                    |d| d.number as u16,
                    |d| &d.name,
                    || DtmfContact {
                        number: 0,
                        name: String::new(),
                        code: String::new(),
                    },
                    |d, spec, s, _| set_dtmf(d, spec.col, s),
                    |_, _| {},
                )
            };
            let old_raw: Vec<u16> = cp.dtmf_contacts.iter().map(|d| d.number as u16).collect();
            let (finals, map, gone) = renumber(&o, &old_raw, MAX_DTMF as u16);
            cp.dtmf_contacts = o
                .out
                .iter()
                .zip(&finals)
                .map(|((_, _, d), &f)| DtmfContact {
                    number: f as u8,
                    ..d.clone()
                })
                .collect();
            cp.clear_refs(Table::Dtmf, &gone);
            cp.remap(Table::Dtmf, &map);
            (o.added, o.updated, removed(&o), o.problems, o.out.len())
        }
        CsvTable::Aprs => {
            let o = {
                let old = cp.aprs.clone();
                rows_of(
                    t,
                    f,
                    &rows,
                    &found,
                    &old,
                    |a| a.number as u16,
                    |a| &a.name,
                    AprsConfig::new_config,
                    |a, spec, s, _| set_aprs(a, spec.col, s),
                    |_, _| {},
                )
            };
            let old_raw: Vec<u16> = cp.aprs.iter().map(|a| a.number as u16).collect();
            let (finals, map, gone) = renumber(&o, &old_raw, MAX_APRS as u16);
            cp.aprs = o
                .out
                .iter()
                .zip(&finals)
                .map(|((_, _, a), &f)| AprsConfig {
                    number: f as u8,
                    ..a.clone()
                })
                .collect();
            cp.clear_refs(Table::Aprs, &gone);
            cp.remap(Table::Aprs, &map);
            (o.added, o.updated, removed(&o), o.problems, o.out.len())
        }
        CsvTable::Channels => {
            let o = {
                let cx = Cx::of(cp);
                let old = cp.channels.clone();
                rows_of(
                    t,
                    f,
                    &rows,
                    &found,
                    &old,
                    |e| e.channel.number,
                    |e| &e.channel.name,
                    || ChannelEntry::plain(Channel::new_js()),
                    |e, spec, s, _| set_channel(e, spec, s, &cx),
                    |e, row| match f {
                        Family::Fork => {
                            if e.kind_id().is_none() {
                                apply_low_fm(e);
                            }
                        }
                        // upstream csv.js `fresh`: a new channel the file gave no TX frequency transmits where it
                        // listens; with a TX cell that cannot be read it is receive only
                        Family::Upstream => {
                            if row.fresh && !row.set.contains("txHz") {
                                e.channel.tx_hz = e.channel.rx_hz;
                                if row.bad.contains("txHz") {
                                    e.channel.flags.rx_only = true;
                                }
                            }
                        }
                    },
                )
            };
            let old_raw: Vec<u16> = cp.channels.iter().map(|e| e.channel.number).collect();
            let (finals, map, gone) = renumber(&o, &old_raw, MAX_CHANNELS);
            // an unknown kind (a live tag with no codec) that the row made plain
            let unknown_kind = |e: &ChannelEntry| {
                e.kind_id()
                    .is_some_and(|k| kind_codec(k, cp.family).is_none())
            };
            unknown_mode_plain = o
                .out
                .iter()
                .zip(&finals)
                .filter(|((k, _, e), _)| {
                    k.is_some_and(|k| unknown_kind(&cp.channels[k])) && e.kind_id().is_none()
                })
                .map(|(_, &f)| f)
                .collect();
            cp.channels = o
                .out
                .iter()
                .zip(&finals)
                .map(|((_, _, e), &f)| {
                    let mut e = e.clone();
                    e.channel.number = f;
                    e
                })
                .collect();
            cp.clear_refs(Table::Channels, &gone);
            cp.remap(Table::Channels, &map);
            (o.added, o.updated, removed(&o), o.problems, o.out.len())
        }
        CsvTable::Zones => {
            let o = {
                let cx = Cx::of(cp);
                let old = cp.zones.clone();
                rows_of(
                    t,
                    f,
                    &rows,
                    &found,
                    &old,
                    |_| 0,
                    |z| &z.name,
                    || Zone {
                        slot: None,
                        name: String::new(),
                        channels: Vec::new(),
                        dangling: Vec::new(),
                    },
                    |z, spec, s, bads| {
                        match spec.col {
                            Col::Name => z.name = as_name(s, 16, true)?,
                            Col::Members => {
                                z.channels = cx.channels.find_refs(s, 80, bads);
                                z.dangling = Vec::new();
                            }
                            c => unreachable!("not a zone column: {c:?}"),
                        }
                        Ok(())
                    },
                    |_, _| {},
                )
            };
            // zones are not numbered: the file's order is the zones' order
            cp.zones = o.out.iter().map(|(_, _, z)| z.clone()).collect();
            (o.added, o.updated, removed(&o), o.problems, o.out.len())
        }
    };
    if count > limit {
        problems.push(ImportProblem {
            row: 0,
            column: String::new(),
            code: "too_many".to_string(),
            params: json!({"max": limit, "count": count}),
            skipped: None,
        });
    }
    Ok(ImportResult {
        table: t,
        added,
        updated,
        removed: removed_n,
        problems,
        unknown,
        unknown_mode_plain,
    })
}

/// model.js `newContact()`.
pub(super) fn new_contact() -> Contact {
    Contact {
        number: 0,
        name: String::new(),
        id: 0,
        call: CallType::Group,
        ts: None,
        raw_ring: [0, 0],
    }
}

/// The English text of an import problem (the web app's `editor.csv.err.<code>`) with its `{placeholders}` filled
/// from `params`; a code with no text is its key, `editor.csv.err.<code>`.
pub fn problem_text(code: &str, params: &Value) -> String {
    let t = match code {
        "bad_bool" => "Use Yes or No.",
        "range" => "Use a number from {min} to {max}.",
        "no_name" => "The name is empty.",
        "too_long" => "Longer than {max} characters.",
        "bad_freq" => "Not a frequency. Use MHz, for example 446.00625.",
        "bad_tone" => {
            "Not a tone. Use a CTCSS frequency such as 88.5, a DCS code such as D023N, or leave it empty."
        }
        "id_range" => "Not a DMR ID (1 to 16777215).",
        "bad_value" => "\"{value}\" is not one of: {allowed}.",
        "bad_dtmf" => "Use 1 to 16 of 0-9, A-D, * and #.",
        "bad_path" => "Not a path. Use a call sign with an optional SSID, such as WIDE1-1.",
        "unknown_ref" => "No record named \"{name}\".",
        "ambiguous_ref" => "More than one record is named \"{name}\". Use #number instead.",
        "too_many" => "{count} entries; the most is {max}. The rest were dropped.",
        other => return format!("editor.csv.err.{other}"),
    };
    let mut s = t.to_string();
    if let Some(o) = params.as_object() {
        for (k, v) in o {
            let v = match v {
                Value::String(x) => x.clone(),
                x => x.to_string(),
            };
            s = s.replace(&format!("{{{k}}}"), &v);
        }
    }
    s
}

/// csv.js `importAll(m, files)`: each file's table detected, the files imported table by table in `ORDER` (a
/// table's files in file order), and the files no table matches listed.
pub fn import_all(cp: &mut Codeplug, files: &[(String, String)]) -> ImportAll {
    let tagged: Vec<(&(String, String), Option<CsvTable>)> =
        files.iter().map(|f| (f, detect(&f.1, cp.family))).collect();
    let mut results = Vec::new();
    for t in ORDER {
        for ((name, text), _) in tagged.iter().filter(|(_, x)| *x == Some(t)) {
            let result = import_table(cp, text, Some(t)).expect("a detected table imports");
            results.push(NamedResult {
                name: name.clone(),
                result,
            });
        }
    }
    let skipped = tagged
        .iter()
        .filter(|(_, x)| x.is_none())
        .map(|((name, _), _)| name.clone())
        .collect();
    ImportAll { results, skipped }
}
