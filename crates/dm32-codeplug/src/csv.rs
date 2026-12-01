//! CSV export and import, byte-identical to the web app's csv.js: `exportAll` (contacts, RX group lists, DTMF
//! contacts, APRS configurations, channels, zones: RFC 4180, CRLF, a UTF-8 BOM, `Yes`/`No`, references by name
//! with `#n` when a name is shared or holds the `|` list separator) and `importTable` / `importAll`.

use crate::fields::mhz;
use crate::model::{ChannelEntry, Codeplug};
use crate::modes::Params;
use crate::records::{
    CallType, MAX_APRS, MAX_CHANNELS, MAX_CONTACTS, MAX_DTMF, MAX_RX_LISTS, member_dangling,
};
use crate::tags::Kind;

mod import;
pub use import::{
    CsvTable, ImportAll, ImportError, ImportProblem, ImportResult, NamedResult, ORDER, detect,
    import_all, import_table, parse, parse_freq, parse_tone,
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
    vec![
        file("contacts.csv", contacts(cp)),
        file("rx-group-lists.csv", rx_lists(cp)),
        file("dtmf-contacts.csv", dtmf_contacts(cp)),
        file("aprs.csv", aprs(cp)),
        file("channels.csv", channels(cp)),
        file("zones.csv", zones(cp)),
    ]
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

fn cell(s: &str) -> String {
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
        out.push_str(&r.iter().map(|v| cell(v)).collect::<Vec<_>>().join(","));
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

fn contacts(cp: &Codeplug) -> Vec<Vec<String>> {
    let mut rows = vec![
        ["Number", "Name", "ID", "Call Type", "Timeslot"]
            .map(String::from)
            .to_vec(),
    ];
    for c in &cp.contacts {
        rows.push(vec![
            number_text(c.number, MAX_CONTACTS),
            c.name.clone(),
            c.id.to_string(),
            call_text(c.call).to_string(),
            c.ts.filter(|&t| t != 0)
                .map(|t| t.to_string())
                .unwrap_or_default(),
        ]);
    }
    rows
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

fn rx_lists(cp: &Codeplug) -> Vec<Vec<String>> {
    let mut rows = vec![["Number", "Name", "Contacts"].map(String::from).to_vec()];
    for l in &cp.rx_lists {
        let members: Vec<String> = l
            .members
            .iter()
            .enumerate()
            .map(|(i, &m)| {
                loose_ref(member_dangling(&l.dangling, i), m as u32)
                    .unwrap_or_else(|| ref_member(m as u32, MAX_CONTACTS, contact_pool(cp)))
            })
            .collect();
        rows.push(vec![
            number_text(l.number as u16, MAX_RX_LISTS as u16),
            l.name.clone(),
            members.join(SEP),
        ]);
    }
    rows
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

fn zones(cp: &Codeplug) -> Vec<Vec<String>> {
    let mut rows = vec![["Name", "Channels"].map(String::from).to_vec()];
    for z in &cp.zones {
        let members: Vec<String> = z
            .channels
            .iter()
            .enumerate()
            .map(|(i, &m)| {
                loose_ref(member_dangling(&z.dangling, i), m as u32)
                    .unwrap_or_else(|| ref_member(m as u32, MAX_CHANNELS, channel_pool(cp)))
            })
            .collect();
        rows.push(vec![z.name.clone(), members.join(SEP)]);
    }
    rows
}

fn dtmf_contacts(cp: &Codeplug) -> Vec<Vec<String>> {
    let mut rows = vec![["Number", "Name", "Code"].map(String::from).to_vec()];
    for d in &cp.dtmf_contacts {
        rows.push(vec![
            number_text(d.number as u16, MAX_DTMF as u16),
            d.name.clone(),
            d.code.clone(),
        ]);
    }
    rows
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

fn aprs(cp: &Codeplug) -> Vec<Vec<String>> {
    let mut rows = vec![APRS_HEADERS.map(String::from).to_vec()];
    for a in &cp.aprs {
        rows.push(vec![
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
        ]);
    }
    rows
}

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

fn channels(cp: &Codeplug) -> Vec<Vec<String>> {
    let mut rows = vec![CHANNEL_HEADERS.map(String::from).to_vec()];
    for e in &cp.channels {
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
        rows.push(vec![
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
            loose_ref(c.dangling.contact, c.tx_contact as u32).unwrap_or_else(|| {
                ref_by_number(c.tx_contact as u32, MAX_CONTACTS, contact_pool(cp))
            }),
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
        ]);
    }
    rows
}
