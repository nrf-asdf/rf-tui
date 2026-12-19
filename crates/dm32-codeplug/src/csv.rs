//! CSV export and import, byte-identical to the web app's csv.js: `exportAll` (contacts, RX group lists, DTMF
//! contacts, APRS configurations, channels, zones: RFC 4180, CRLF, a UTF-8 BOM, `Yes`/`No`, references by name
//! with `#n` when a name is shared or holds the `|` list separator) and `importTable` / `importAll`.

use crate::family::Family;
use crate::fields::mhz;
use crate::model::{ChannelEntry, Codeplug};
use crate::modes::Params;
use crate::records::{
    AprsConfig, CallType, Contact, DtmfContact, MAX_APRS, MAX_CHANNELS, MAX_CONTACTS, MAX_DTMF,
    MAX_RX_LISTS, RxList, Zone, member_dangling,
};
use crate::tags::Kind;

mod cells;
mod import;
pub use cells::{
    CellError, Changed, UPSTREAM_KINDS_READ_ONLY, add_row, cell, columns, duplicate_row, is_locked,
    is_read_only, references, remove_row, renumber_table, rows, set_cell,
};
pub use import::{
    CsvTable, ImportAll, ImportError, ImportProblem, ImportResult, NamedResult, ORDER, detect,
    import_all, import_table, parse, parse_freq, parse_freq_in, parse_tone, problem_text,
};

/// One exported file.
pub struct CsvFile {
    pub name: &'static str,
    pub bytes: Vec<u8>,
}

/// The channel columns csv.js fills from a kind's parameters (blank on a plain channel and on a kind they do not
/// belong to).
///
/// - RX RAN, TX RAN: NXDN RANs (params).
/// - M17 CAN, M17 Destination: M17 params.
/// - YSF DT, Deviation, RX DG-ID, TX DG-ID, Destination: YSF params.
/// - D-STAR URCALL, RPT1, RPT2: D-STAR params.
/// - NXDN Scrambler Key ID: scrambler params. (NXDN Scrambler TX is the tag's TX flag, not a
///   parameter, so it is emitted.)
///
/// The fork's columns: upstream's export has none of them.
pub const PARAM_COLUMNS: &[&str] = &[
    "RX RAN",
    "TX RAN",
    "M17 CAN",
    "M17 Destination",
    "YSF DT",
    "Deviation",
    "RX DG-ID",
    "TX DG-ID",
    "Destination",
    "D-STAR URCALL",
    "D-STAR RPT1",
    "D-STAR RPT2",
    "NXDN Scrambler Key ID",
];

const SEP: &str = "|";

/// csv.js `exportAll`: the six files, in its `ORDER`.
pub fn export_all(cp: &Codeplug) -> Vec<CsvFile> {
    ORDER
        .into_iter()
        .map(|t| file(file_name(t), table(cp, t)))
        .collect()
}

fn file_name(t: CsvTable) -> &'static str {
    match t {
        CsvTable::Contacts => "contacts.csv",
        CsvTable::RxLists => "rx-group-lists.csv",
        CsvTable::DtmfContacts => "dtmf-contacts.csv",
        CsvTable::Aprs => "aprs.csv",
        CsvTable::Channels => "channels.csv",
        CsvTable::Zones => "zones.csv",
    }
}

/// The exported headers of table `t` for family `f`, in the file's order (only the channels' differ).
pub(crate) fn headers(t: CsvTable, f: Family) -> &'static [&'static str] {
    match t {
        CsvTable::Contacts => &CONTACT_HEADERS,
        CsvTable::RxLists => &RX_LIST_HEADERS,
        CsvTable::DtmfContacts => &DTMF_HEADERS,
        CsvTable::Aprs => &APRS_HEADERS,
        CsvTable::Channels => match f {
            Family::Fork => &CHANNEL_HEADERS,
            Family::Upstream => &UPSTREAM_CHANNEL_HEADERS,
        },
        CsvTable::Zones => &ZONE_HEADERS,
    }
}

/// The number of records (rows below the header) table `t` exports.
pub(crate) fn record_count(cp: &Codeplug, t: CsvTable) -> usize {
    match t {
        CsvTable::Contacts => cp.contacts.len(),
        CsvTable::RxLists => cp.rx_lists.len(),
        CsvTable::DtmfContacts => cp.dtmf_contacts.len(),
        CsvTable::Aprs => cp.aprs.len(),
        CsvTable::Channels => cp.channels.len(),
        CsvTable::Zones => cp.zones.len(),
    }
}

/// The exported cells of record `i` of table `t` (the file's row `i + 1`), in [`headers`] order.
pub(crate) fn row_cells(cp: &Codeplug, t: CsvTable, i: usize) -> Vec<String> {
    match t {
        CsvTable::Contacts => contact_row(&cp.contacts[i]),
        CsvTable::RxLists => rx_list_row(cp, &cp.rx_lists[i]),
        CsvTable::DtmfContacts => dtmf_row(&cp.dtmf_contacts[i]),
        CsvTable::Aprs => aprs_row(&cp.aprs[i]),
        CsvTable::Channels => match cp.family {
            Family::Fork => channel_row(cp, &cp.channels[i]),
            Family::Upstream => upstream_channel_row(cp, &cp.channels[i]),
        },
        CsvTable::Zones => zone_row(cp, &cp.zones[i]),
    }
}

/// A table's rows: the headers, then a row per record.
fn table(cp: &Codeplug, t: CsvTable) -> Vec<Vec<String>> {
    let mut rows = vec![
        headers(t, cp.family)
            .iter()
            .map(|h| h.to_string())
            .collect(),
    ];
    rows.extend((0..record_count(cp, t)).map(|i| row_cells(cp, t, i)));
    rows
}

/// JS `Number(s)` on a string: `None` for NaN. Leading and trailing JS whitespace is dropped, a blank string is 0,
/// `0x`/`0o`/`0b` integers (no sign), `Infinity` with a sign, and decimal literals with an optional sign, fraction
/// and exponent; nothing else (no `inf`, `nan`, `_` or a sign on a hex literal).
pub fn js_number(s: &str) -> Option<f64> {
    let t = s.trim_matches(js_space);
    if t.is_empty() {
        return Some(0.0);
    }
    let b = t.as_bytes();
    if b.len() > 2 && b[0] == b'0' {
        let radix = match b[1] {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => 0,
        };
        if radix != 0 {
            let digits = &t[2..];
            if !digits.chars().all(|c| c.is_digit(radix)) {
                return None;
            }
            return Some(match u128::from_str_radix(digits, radix) {
                Ok(v) => v as f64,
                Err(_) => digits.chars().fold(0.0, |acc, c| {
                    acc * radix as f64 + c.to_digit(radix).unwrap() as f64
                }),
            });
        }
    }
    let (neg, rest) = match b[0] {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    let v = if rest == "Infinity" {
        f64::INFINITY
    } else {
        // DecimalDigits [. DecimalDigits] [ExponentPart] | . DecimalDigits [ExponentPart]
        let rb = rest.as_bytes();
        let mut i = 0;
        let int = rb.iter().take_while(|c| c.is_ascii_digit()).count();
        i += int;
        let mut frac = 0;
        if rb.get(i) == Some(&b'.') {
            i += 1;
            frac = rb[i..].iter().take_while(|c| c.is_ascii_digit()).count();
            i += frac;
        }
        if int + frac == 0 {
            return None;
        }
        if matches!(rb.get(i), Some(b'e' | b'E')) {
            i += 1;
            if matches!(rb.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            let exp = rb[i..].iter().take_while(|c| c.is_ascii_digit()).count();
            if exp == 0 {
                return None;
            }
            i += exp;
        }
        if i != rb.len() {
            return None;
        }
        rest.parse::<f64>().ok()?
    };
    Some(if neg { -v } else { v })
}

fn file(name: &'static str, rows: Vec<Vec<String>>) -> CsvFile {
    let mut text = String::from('\u{FEFF}');
    text.push_str(&stringify(&rows));
    CsvFile {
        name,
        bytes: text.into_bytes(),
    }
}

/// JS `\s` and `String.prototype.trim`'s whitespace (not Rust's `is_whitespace`: U+0085 is not JS whitespace,
/// U+FEFF is).
pub fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn quote(s: &str) -> String {
    let quote = s.contains(['"', ',', '\r', '\n'])
        || s.chars().next().is_some_and(js_space)
        || s.chars().next_back().is_some_and(js_space);
    if quote {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// csv.js `stringify`: rows joined by CRLF, with a CRLF after the last.
fn stringify(rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    for r in rows {
        out.push_str(&r.iter().map(|v| quote(v)).collect::<Vec<_>>().join(","));
        out.push_str("\r\n");
    }
    out
}

fn yes_no(v: bool) -> String {
    if v { "Yes" } else { "No" }.to_string()
}

/// A record's number as JS holds it: `None` (null) outside `1..=max` (0, or a provisional number).
pub(crate) fn js_num(n: u16, max: u16) -> Option<u16> {
    (1..=max).contains(&n).then_some(n)
}

/// JS `r.number ?? ""`.
fn number_text(n: u16, max: u16) -> String {
    js_num(n, max).map(|n| n.to_string()).unwrap_or_default()
}

/// csv.js `refText` for a record found by number: its name, or `#n` when the name is shared, holds
/// `|` or reads like `#n`. `names` are every name in the pool; `number` 0 is a record with none.
fn ref_text(name: &str, number: u32, names: &[&str]) -> String {
    let like_ref = {
        let t = name.trim_matches(js_space);
        t.strip_prefix('#')
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
    };
    let plain =
        !name.contains(SEP) && !like_ref && names.iter().filter(|n| **n == name).count() == 1;
    if plain || number == 0 {
        name.to_string()
    } else {
        format!("#{number}")
    }
}

/// A reference by number: blank for 0, the name when found, `#n` for a dangling number. The pool is the
/// records' (number as held, name); `max` is the table's highest real number (a record above it has none in JS).
fn ref_by_number<'a>(
    n: u32,
    max: u16,
    pool: impl Iterator<Item = (u32, &'a str)> + Clone,
) -> String {
    if n == 0 {
        return String::new();
    }
    let names: Vec<&str> = pool.clone().map(|(_, s)| s).collect();
    match pool.clone().find(|(k, _)| *k == n) {
        Some((k, name)) => ref_text(name, js_num(k as u16, max).unwrap_or(0) as u32, &names),
        None => format!("#{n}"),
    }
}

const CONTACT_HEADERS: [&str; 5] = ["Number", "Name", "ID", "Call Type", "Timeslot"];

fn contact_row(c: &Contact) -> Vec<String> {
    vec![
        number_text(c.number, MAX_CONTACTS),
        c.name.clone(),
        c.id.to_string(),
        call_text(c.call).to_string(),
        c.ts.filter(|&t| t != 0)
            .map(|t| t.to_string())
            .unwrap_or_default(),
    ]
}

fn call_text(c: CallType) -> &'static str {
    match c {
        CallType::Group => "Group",
        CallType::Private => "Private",
        CallType::All => "All",
    }
}

/// A table's records as (number as held, name).
fn contact_pool(cp: &Codeplug) -> impl Iterator<Item = (u32, &str)> + Clone {
    cp.contacts
        .iter()
        .map(|c| (c.number as u32, c.name.as_str()))
}

fn channel_pool(cp: &Codeplug) -> impl Iterator<Item = (u32, &str)> + Clone {
    cp.channels
        .iter()
        .map(|e| (e.channel.number as u32, e.channel.name.as_str()))
}

fn rx_list_pool(cp: &Codeplug) -> impl Iterator<Item = (u32, &str)> + Clone {
    cp.rx_lists
        .iter()
        .map(|l| (l.number as u32, l.name.as_str()))
}

fn aprs_pool(cp: &Codeplug) -> impl Iterator<Item = (u32, &str)> + Clone {
    cp.aprs.iter().map(|a| (a.number as u32, a.name.as_str()))
}

const RX_LIST_HEADERS: [&str; 3] = ["Number", "Name", "Contacts"];

fn rx_list_row(cp: &Codeplug, l: &RxList) -> Vec<String> {
    let members: Vec<String> = l
        .members
        .iter()
        .enumerate()
        .map(|(i, &m)| {
            loose_ref(member_dangling(&l.dangling, i), m as u32)
                .unwrap_or_else(|| ref_member(m as u32, MAX_CONTACTS, contact_pool(cp)))
        })
        .collect();
    vec![
        number_text(l.number as u16, MAX_RX_LISTS as u16),
        l.name.clone(),
        members.join(SEP),
    ]
}

/// csv.js `refText` of a reference that is a number (JS `typeof x === "number"`): `#n`.
fn loose_ref(dangling: bool, n: u32) -> Option<String> {
    (dangling && n != 0).then(|| format!("#{n}"))
}

/// A list member: like [`ref_by_number`], but member 0 is a dangling `#0` as JS `find` leaves it.
fn ref_member<'a>(n: u32, max: u16, pool: impl Iterator<Item = (u32, &'a str)> + Clone) -> String {
    if n == 0 {
        return "#0".to_string();
    }
    ref_by_number(n, max, pool)
}

const ZONE_HEADERS: [&str; 2] = ["Name", "Channels"];

fn zone_row(cp: &Codeplug, z: &Zone) -> Vec<String> {
    let members: Vec<String> = z
        .channels
        .iter()
        .enumerate()
        .map(|(i, &m)| {
            loose_ref(member_dangling(&z.dangling, i), m as u32)
                .unwrap_or_else(|| ref_member(m as u32, MAX_CHANNELS, channel_pool(cp)))
        })
        .collect();
    vec![z.name.clone(), members.join(SEP)]
}

const DTMF_HEADERS: [&str; 3] = ["Number", "Name", "Code"];

fn dtmf_row(d: &DtmfContact) -> Vec<String> {
    vec![
        number_text(d.number as u16, MAX_DTMF as u16),
        d.name.clone(),
        d.code.clone(),
    ]
}

const APRS_HEADERS: [&str; 16] = [
    "Number",
    "Name",
    "SSID",
    "Path 1",
    "Path 2",
    "Symbol Table",
    "Symbol",
    "Comment",
    "TX Frequency (MHz)",
    "300 Baud",
    "Fixed Position",
    "Latitude",
    "Longitude",
    "QSY",
    "Silent",
    "Ambiguity",
];

fn aprs_row(a: &AprsConfig) -> Vec<String> {
    vec![
        number_text(a.number as u16, MAX_APRS as u16),
        a.name.clone(),
        a.ssid.to_string(),
        a.path1.clone(),
        a.path2.clone(),
        a.sym_table.clone(),
        a.sym_code.clone(),
        a.comment.clone(),
        if a.tx_hz != 0 {
            mhz(a.tx_hz)
        } else {
            String::new()
        },
        yes_no(a.baud300),
        yes_no(a.use_fixed),
        coord_text(a.lat),
        coord_text(a.lon),
        yes_no(a.qsy),
        yes_no(a.silent),
        a.ambiguity.to_string(),
    ]
}

/// The fork's channel columns (csv.js at c33a716).
const CHANNEL_HEADERS: [&str; 49] = [
    "Number",
    "Name",
    "Mode",
    "RX Frequency (MHz)",
    "TX Frequency (MHz)",
    "Power",
    "Timeout (s)",
    "Bandwidth (kHz)",
    "RX Tone",
    "TX Tone",
    "Squelch",
    "Color Code",
    "Timeslot",
    "RX RAN",
    "TX RAN",
    "M17 CAN",
    "M17 Destination",
    "Accept Invalid CRC",
    "YSF DT",
    "Deviation",
    "RX DG-ID",
    "TX DG-ID",
    "Destination",
    "D-STAR URCALL",
    "D-STAR RPT1",
    "D-STAR RPT2",
    "TX Contact",
    "RX Group List",
    "APRS",
    "DMR ID",
    "RX Only",
    "NXDN Scrambler Key ID",
    "NXDN Scrambler TX",
    "All Skip",
    "Zone Skip",
    "VOX",
    "Tone Burst",
    "No Beep",
    "No Eco",
    "DMO",
    "Roaming",
    "Talker Alias TS1",
    "Talker Alias TS2",
    "Use Location",
    "Latitude",
    "Longitude",
    "SFR",
    "SFR A",
    "SFR B",
];

/// Upstream's channel columns (csv.js at dd35ee19e): no kind parameters, Mode FM or DMR only.
const UPSTREAM_CHANNEL_HEADERS: [&str; 35] = [
    "Number",
    "Name",
    "Mode",
    "RX Frequency (MHz)",
    "TX Frequency (MHz)",
    "Power",
    "Timeout (s)",
    "Bandwidth (kHz)",
    "RX Tone",
    "TX Tone",
    "Squelch",
    "Color Code",
    "Timeslot",
    "TX Contact",
    "RX Group List",
    "APRS",
    "DMR ID",
    "RX Only",
    "All Skip",
    "Zone Skip",
    "VOX",
    "Tone Burst",
    "No Beep",
    "No Eco",
    "DMO",
    "Accept Invalid CRC",
    "Roaming",
    "Talker Alias TS1",
    "Talker Alias TS2",
    "Use Location",
    "Latitude",
    "Longitude",
    "SFR",
    "SFR A",
    "SFR B",
];

/// records.js `POWER_NAMES` (csv.js `asWord(POWER, 0, 0, 10, { middle: 6 })`): the one table the CSV
/// exporter, the CSV importer and `codeplug show` all read power words from.
pub const POWER_WORDS: [(u8, &str); 6] = [
    (0, "Default"),
    (1, "Min"),
    (3, "Low"),
    (6, "Mid"),
    (9, "High"),
    (10, "Max"),
];

/// A raw power byte as its word; a value outside [`POWER_WORDS`] prints as its number.
pub fn power_text(p: u8) -> String {
    match POWER_WORDS.iter().find(|(k, _)| *k == p) {
        Some((_, w)) => (*w).to_string(),
        None => p.to_string(),
    }
}

/// csv.js `coordText`: blank for zero, else `toFixed(4)` without trailing zeros.
fn coord_text(x: f64) -> String {
    if x == 0.0 || x.is_nan() {
        return String::new();
    }
    let s = format!("{x:.4}");
    // /\.?0+$/ : the first (leftmost) match is a run of zeros at the end, with the dot before it
    // when the whole fraction is zeros.
    let trimmed = s.trim_end_matches('0');
    let trimmed = if trimmed.ends_with('.') && trimmed.len() < s.len() {
        &trimmed[..trimmed.len() - 1]
    } else {
        trimmed
    };
    trimmed.to_string()
}

/// The fork's Mode cell: a channel of a kind its kind's name (upstream's is the base record's mode, FM or DMR).
fn mode_text(e: &ChannelEntry) -> String {
    match e.kind() {
        Some(k) => k.display_name(e.params()),
        None => if e.channel.dmr { "DMR" } else { "FM" }.to_string(),
    }
}

fn rx_only(e: &ChannelEntry) -> bool {
    match e.kind() {
        Some(Kind::NxdnS) => true,
        Some(Kind::T3 | Kind::Ysf | Kind::M17 | Kind::Dstar) => !e.tag_tx(),
        _ => e.channel.flags.rx_only,
    }
}

/// csv.js `txRanDefault`: the RX RAN, RAN 1 when that is every RAN (0).
pub(crate) fn tx_ran_default(rx: u8) -> u8 {
    if rx != 0 { rx } else { 1 }
}

/// The YSF data type's names (mode_ysf.js `DT_*`).
const DT_TEXT: [&str; 4] = ["V/D-1", "Data FR", "DN", "VW"];

/// The kind-parameter columns of a channel row, in [`PARAM_COLUMNS`] order (csv.js `ranCol`, `m17Col`, `ysfCol`,
/// `dstarCol`, and the scrambler key ID).
fn param_cells(e: &ChannelEntry) -> [String; 13] {
    let mut out: [String; 13] = Default::default();
    match e.params() {
        Some(Params::Nxdn { rx_ran, tx_ran, .. } | Params::NxdnS { rx_ran, tx_ran, .. })
            if matches!(e.kind(), Some(Kind::Nxdn | Kind::NxdnS)) =>
        {
            out[0] = rx_ran.to_string();
            if *tx_ran != tx_ran_default(*rx_ran) {
                out[1] = tx_ran.to_string();
            }
        }
        Some(Params::M17 { can, dest }) if e.kind() == Some(Kind::M17) => {
            out[2] = can.to_string();
            out[3] = dest.clone();
        }
        Some(Params::Ysf {
            dt,
            narrow,
            rx_dgid,
            tx_dgid,
            dest,
        }) if e.kind() == Some(Kind::Ysf) => {
            out[4] = DT_TEXT.get(*dt as usize).copied().unwrap_or("").to_string();
            out[5] = if *narrow { "Narrow" } else { "Wide" }.to_string();
            out[6] = rx_dgid.to_string();
            if tx_dgid != rx_dgid {
                out[7] = tx_dgid.to_string();
            }
            if dest != "ALL" {
                out[8] = dest.clone();
            }
        }
        Some(Params::Dstar { ur, rpt1, rpt2 }) if e.kind() == Some(Kind::Dstar) => {
            out[9] = ur.clone();
            out[10] = rpt1.clone();
            out[11] = rpt2.clone();
        }
        _ => {}
    }
    if let Some(Params::NxdnS {
        key_id: Some(k), ..
    }) = e.params()
        && e.kind() == Some(Kind::NxdnS)
    {
        out[12] = k.to_string();
    }
    out
}

/// Upstream csv.js's channel row: the base record's fields (a channel of a kind shows its stand-in record, as upstream's
/// export does).
fn upstream_channel_row(cp: &Codeplug, e: &ChannelEntry) -> Vec<String> {
    let c = &e.channel;
    let f = &c.flags;
    vec![
        number_text(c.number, MAX_CHANNELS),
        c.name.clone(),
        if c.dmr { "DMR" } else { "FM" }.to_string(),
        mhz(c.rx_hz),
        mhz(c.tx_hz),
        power_text(c.power),
        c.tot_seconds().to_string(),
        if f.wide_25k { "25" } else { "12.5" }.to_string(),
        c.rx_tone.to_string(),
        c.tx_tone.to_string(),
        c.squelch.to_string(),
        c.color_code.to_string(),
        if c.ts2 { "2" } else { "1" }.to_string(),
        loose_ref(c.dangling.contact, c.tx_contact as u32)
            .unwrap_or_else(|| ref_by_number(c.tx_contact as u32, MAX_CONTACTS, contact_pool(cp))),
        loose_ref(c.dangling.rx_list, c.rx_list as u32).unwrap_or_else(|| {
            ref_by_number(c.rx_list as u32, MAX_RX_LISTS as u16, rx_list_pool(cp))
        }),
        loose_ref(c.dangling.aprs, c.aprs as u32)
            .unwrap_or_else(|| ref_by_number(c.aprs as u32, MAX_APRS as u16, aprs_pool(cp))),
        c.dmr_id_override.map(|v| v.to_string()).unwrap_or_default(),
        yes_no(f.rx_only),
        yes_no(f.all_skip),
        yes_no(f.zone_skip),
        yes_no(f.vox),
        yes_no(f.tone_burst),
        yes_no(f.no_beep),
        yes_no(f.no_eco),
        yes_no(f.dmo),
        yes_no(f.accept_bad_crc),
        yes_no(f.roam),
        f.talker_alias_ts1.to_string(),
        f.talker_alias_ts2.to_string(),
        yes_no(f.use_location),
        coord_text(c.lat),
        coord_text(c.lon),
        yes_no(f.sfr),
        f.sfr_a.to_string(),
        f.sfr_b.to_string(),
    ]
}

fn channel_row(cp: &Codeplug, e: &ChannelEntry) -> Vec<String> {
    let c = &e.channel;
    let f = &c.flags;
    let [
        rx_ran,
        tx_ran,
        m17_can,
        m17_dest,
        ysf_dt,
        ysf_dev,
        rx_dgid,
        tx_dgid,
        ysf_dest,
        ur,
        rpt1,
        rpt2,
        key_id,
    ] = param_cells(e);
    vec![
        number_text(c.number, MAX_CHANNELS),
        c.name.clone(),
        mode_text(e),
        mhz(c.rx_hz),
        mhz(c.tx_hz),
        power_text(c.power),
        c.tot_seconds().to_string(),
        if f.wide_25k { "25" } else { "12.5" }.to_string(),
        c.rx_tone.to_string(),
        c.tx_tone.to_string(),
        c.squelch.to_string(),
        c.color_code.to_string(),
        if c.ts2 { "2" } else { "1" }.to_string(),
        rx_ran,
        tx_ran,
        m17_can,
        m17_dest,
        if e.kind() == Some(Kind::T3) {
            yes_no(f.accept_bad_crc)
        } else {
            String::new()
        },
        ysf_dt,
        ysf_dev,
        rx_dgid,
        tx_dgid,
        ysf_dest,
        ur,
        rpt1,
        rpt2,
        loose_ref(c.dangling.contact, c.tx_contact as u32)
            .unwrap_or_else(|| ref_by_number(c.tx_contact as u32, MAX_CONTACTS, contact_pool(cp))),
        loose_ref(c.dangling.rx_list, c.rx_list as u32).unwrap_or_else(|| {
            ref_by_number(c.rx_list as u32, MAX_RX_LISTS as u16, rx_list_pool(cp))
        }),
        loose_ref(c.dangling.aprs, c.aprs as u32)
            .unwrap_or_else(|| ref_by_number(c.aprs as u32, MAX_APRS as u16, aprs_pool(cp))),
        c.dmr_id_override.map(|v| v.to_string()).unwrap_or_default(),
        yes_no(rx_only(e)),
        key_id,
        if e.kind() == Some(Kind::NxdnS) {
            yes_no(e.tag_tx())
        } else {
            String::new()
        },
        yes_no(f.all_skip),
        yes_no(f.zone_skip),
        yes_no(f.vox),
        yes_no(f.tone_burst),
        yes_no(f.no_beep),
        yes_no(f.no_eco),
        yes_no(f.dmo),
        yes_no(f.roam),
        f.talker_alias_ts1.to_string(),
        f.talker_alias_ts2.to_string(),
        yes_no(f.use_location),
        coord_text(c.lat),
        coord_text(c.lon),
        yes_no(f.sfr),
        f.sfr_a.to_string(),
        f.sfr_b.to_string(),
    ]
}
