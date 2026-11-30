//! CSV export, byte-identical to the web app's csv.js `exportAll` (contacts, RX group lists, zones,
//! channels): RFC 4180, CRLF, a UTF-8 BOM, `Yes`/`No`, references by name with `#n` when a name is
//! shared or holds the `|` list separator.
//!
//! Stage 3a does not model channel-tag parameter blocks, so a tagged channel (one with a live tag)
//! leaves the columns in [`PARAM_COLUMNS`] blank; csv.js fills them from the parameters.

use crate::fields::mhz;
use crate::model::{ChannelEntry, Codeplug};
use crate::records::CallType;
use crate::tags::{Kind, TAG_TX, parse_tag};

/// One exported file.
pub struct CsvFile {
    pub name: &'static str,
    pub bytes: Vec<u8>,
}

/// The channel columns csv.js fills from a tag's parameter block, which 3a does not decode
/// (stage 3b). They stay blank on a tagged row; on an untagged row csv.js leaves them blank too.
///
/// - RX RAN, TX RAN: NXDN RANs (params).
/// - M17 CAN, M17 Destination: M17 params.
/// - YSF DT, Deviation, RX DG-ID, TX DG-ID, Destination: YSF params.
/// - D-STAR URCALL, RPT1, RPT2: D-STAR params.
/// - NXDN Scrambler Key ID: scrambler params; NXDN Scrambler TX: the scrambler's tag TX flag, a
///   scrambler-only column that the ruling keeps with the rest of the scrambler parameters.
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
    "NXDN Scrambler TX",
];

const SEP: &str = "|";

/// csv.js `export_all` restricted to the four files, in its `ORDER`.
pub fn export_all(cp: &Codeplug) -> Vec<CsvFile> {
    vec![
        file("contacts.csv", contacts(cp)),
        file("rx-group-lists.csv", rx_lists(cp)),
        file("zones.csv", zones(cp)),
        file("channels.csv", channels(cp)),
    ]
}

fn file(name: &'static str, rows: Vec<Vec<String>>) -> CsvFile {
    let mut text = String::from('\u{FEFF}');
    text.push_str(&stringify(&rows));
    CsvFile {
        name,
        bytes: text.into_bytes(),
    }
}

/// JS `\s` (not Rust's `is_whitespace`: U+0085 is not JS whitespace, U+FEFF is).
fn js_space(c: char) -> bool {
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

/// csv.js `refText` for a record found by number: its name, or `#n` when the name is shared, holds
/// `|` or reads like `#n`. `names` are every name in the pool.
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

/// A reference by number: blank for 0, the name when found, `#n` for a dangling number.
fn ref_by_number<'a>(n: u32, pool: impl Iterator<Item = (u32, &'a str)> + Clone) -> String {
    if n == 0 {
        return String::new();
    }
    let names: Vec<&str> = pool.clone().map(|(_, s)| s).collect();
    match pool.clone().find(|(k, _)| *k == n) {
        Some((k, name)) => ref_text(name, k, &names),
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
            c.number.to_string(),
            c.name.clone(),
            c.id.to_string(),
            match c.call {
                CallType::Group => "Group",
                CallType::Private => "Private",
                CallType::All => "All",
            }
            .to_string(),
            c.ts.filter(|&t| t != 0)
                .map(|t| t.to_string())
                .unwrap_or_default(),
        ]);
    }
    rows
}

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

fn rx_lists(cp: &Codeplug) -> Vec<Vec<String>> {
    let mut rows = vec![["Number", "Name", "Contacts"].map(String::from).to_vec()];
    for l in &cp.rx_lists {
        let members: Vec<String> = l
            .members
            .iter()
            .map(|&m| ref_member(m as u32, contact_pool(cp)))
            .collect();
        rows.push(vec![
            l.number.to_string(),
            l.name.clone(),
            members.join(SEP),
        ]);
    }
    rows
}

/// A list member: like [`ref_by_number`], but member 0 is a dangling `#0` as JS `find` leaves it.
fn ref_member<'a>(n: u32, pool: impl Iterator<Item = (u32, &'a str)> + Clone) -> String {
    if n == 0 {
        return "#0".to_string();
    }
    ref_by_number(n, pool)
}

fn zones(cp: &Codeplug) -> Vec<Vec<String>> {
    let mut rows = vec![["Name", "Channels"].map(String::from).to_vec()];
    for z in &cp.zones {
        let members: Vec<String> = z
            .channels
            .iter()
            .map(|&m| ref_member(m as u32, channel_pool(cp)))
            .collect();
        rows.push(vec![z.name.clone(), members.join(SEP)]);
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

fn power_text(p: u8) -> String {
    match p {
        0 => "Default".to_string(),
        1 => "Min".to_string(),
        3 => "Low".to_string(),
        6 => "Mid".to_string(),
        9 => "High".to_string(),
        10 => "Max".to_string(),
        n => n.to_string(),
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
    match e.kind {
        Some(k) => k.display_name(&e.params()),
        None => if e.channel.dmr { "DMR" } else { "FM" }.to_string(),
    }
}

/// The tag's TX-allowed flag (JS `tagTx`).
fn tag_tx(e: &ChannelEntry) -> bool {
    e.tag
        .as_deref()
        .and_then(parse_tag)
        .is_some_and(|t| t.flags & TAG_TX != 0)
}

fn rx_only(e: &ChannelEntry) -> bool {
    match e.kind {
        Some(Kind::NxdnS) => true,
        Some(Kind::T3 | Kind::Ysf | Kind::M17 | Kind::Dstar) => !tag_tx(e),
        _ => e.channel.flags.rx_only,
    }
}

fn channels(cp: &Codeplug) -> Vec<Vec<String>> {
    let mut rows = vec![CHANNEL_HEADERS.map(String::from).to_vec()];
    for e in &cp.channels {
        let c = &e.channel;
        let f = &c.flags;
        let blank = String::new;
        rows.push(vec![
            c.number.to_string(),
            c.name.clone(),
            mode_text(e),
            mhz(c.rx_hz),
            mhz(c.tx_hz),
            power_text(c.power),
            (c.tot_15s as u32 * 15).to_string(),
            if f.wide_25k { "25" } else { "12.5" }.to_string(),
            c.rx_tone.to_string(),
            c.tx_tone.to_string(),
            c.squelch.to_string(),
            c.color_code.to_string(),
            if c.ts2 { "2" } else { "1" }.to_string(),
            blank(), // RX RAN
            blank(), // TX RAN
            blank(), // M17 CAN
            blank(), // M17 Destination
            if e.kind == Some(Kind::T3) {
                yes_no(f.accept_bad_crc)
            } else {
                blank()
            },
            blank(), // YSF DT
            blank(), // Deviation
            blank(), // RX DG-ID
            blank(), // TX DG-ID
            blank(), // Destination
            blank(), // D-STAR URCALL
            blank(), // D-STAR RPT1
            blank(), // D-STAR RPT2
            ref_by_number(c.tx_contact as u32, contact_pool(cp)),
            ref_by_number(
                c.rx_list as u32,
                cp.rx_lists
                    .iter()
                    .map(|l| (l.number as u32, l.name.as_str())),
            ),
            // APRS configurations are not modelled in 3a: a set reference shows as `#n`
            if c.aprs == 0 {
                blank()
            } else {
                format!("#{}", c.aprs)
            },
            c.dmr_id_override.map(|v| v.to_string()).unwrap_or_default(),
            yes_no(rx_only(e)),
            blank(), // NXDN Scrambler Key ID
            blank(), // NXDN Scrambler TX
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
