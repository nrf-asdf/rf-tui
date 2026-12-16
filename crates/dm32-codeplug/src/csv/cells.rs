//! The CSV tables one cell at a time: the editor's only field model. A cell shows exactly the exporter's text and
//! is set by the importer's setter for its column, on a copy of the one record that is committed only when the
//! setter accepts the text, so a refused edit leaves the codeplug as it was. Rows are added, duplicated, removed
//! and renumbered as the web app's editor (`editor/app.js`) does, through the model's own cascading edits.
//!
//! Where an edit departs from `import-csv`, it is because an edit is interactive: a reference or member-list cell
//! with any part that does not resolve (or more parts than the list holds) is refused whole, naming the part, where
//! import drops the part with a side problem; a channel's RX frequency follows the editor's form (views.js `rxFreq`
//! and the RX column's simplex rule), not import's row-level low FM rule; and a cell the form locks for its record
//! ([`is_locked`]) is refused, where the form silently ignores the edit.

use super::import::{
    Bad, Col, Cx, apply_low_fm, as_name, new_contact, set_aprs, set_channel, set_contact, set_dtmf,
    spec,
};
use std::collections::HashSet;

use super::{CsvTable, headers, js_num, problem_text, record_count, row_cells};
use crate::family::Family;
use crate::model::{ChannelEntry, Codeplug, EditError, Table};
use crate::records::{AprsConfig, Channel, DtmfContact, MAX_ZONES, RxList, Zone, member_dangling};
use crate::systems::FallbackRef;
use crate::validate::listen_band;

/// Whether [`set_cell`] changed the codeplug.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changed {
    /// The text was the cell's own: the setter did not run.
    No,
    Yes,
}

/// A cell edit the importer's setter refused (the codeplug is unchanged): the importer's message key (`bad_freq`,
/// `unknown_ref`, ...; `read_only` for the Number column) and its English text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellError {
    pub key: &'static str,
    pub text: String,
}

impl std::fmt::Display for CellError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for CellError {}

impl From<EditError> for CellError {
    fn from(e: EditError) -> CellError {
        let key = match e {
            EditError::SettingsAreaUnreadable => "area_unreadable",
            EditError::SettingsAreaNewer => "area_newer",
            _ => "refused",
        };
        CellError {
            key,
            text: e.to_string(),
        }
    }
}

impl From<Bad> for CellError {
    fn from(b: Bad) -> CellError {
        // import's text for too_many says the rest were dropped; here nothing is
        let text = if b.code == "too_many" {
            problem_text("too_many", &b.params).replace(" The rest were dropped.", "")
        } else {
            problem_text(b.code, &b.params)
        };
        CellError { key: b.code, text }
    }
}

/// The exporter's headers of table `t` for family `f`, in its order.
pub fn columns(t: CsvTable, f: Family) -> &'static [&'static str] {
    headers(t, f)
}

/// The number of rows (records) of table `t`.
pub fn rows(cp: &Codeplug, t: CsvTable) -> usize {
    record_count(cp, t)
}

/// The exporter's text for one cell (row `row` below the header, column `col` of [`columns`]). Panics when either
/// is out of range.
pub fn cell(cp: &Codeplug, t: CsvTable, row: usize, col: usize) -> String {
    row_cells(cp, t, row).swap_remove(col)
}

/// Whether column `col` of table `t` cannot be typed into: `Number` (views.js: a record's number changes only by
/// renumbering).
pub fn is_read_only(t: CsvTable, col: usize, f: Family) -> bool {
    columns(t, f)[col] == "Number"
}

/// Set one cell from `text` with the importer's setter for its column. Text equal to the cell's own changes
/// nothing (`Changed::No`, the setter is not run, so a dangling `#n` stays as it is). A reference resolves as import
/// resolves it (`#n`, an exact name, else a case-insensitive one); a member list resolves every `|` part and is
/// refused whole on the first that does not. Setting a channel's RX frequency in a receive-only band makes the
/// channel receive only with TX on RX, and in the low FM band plain FM (views.js `rxFreq`); a simplex channel stays
/// simplex (TX follows RX when they were the same). A cell [`is_locked`] for its record is refused with key
/// `read_only` and the reason. On error the codeplug is unchanged. Panics when `row` or `col` is out of range.
///
/// An edit that would make the encoder rewrite a settings area that cannot be read (a channel's mode stored there)
/// is refused with key `area_unreadable`, one newer firmware wrote with key `area_newer` ([`Codeplug::guard_area`]).
pub fn set_cell(
    cp: &mut Codeplug,
    t: CsvTable,
    row: usize,
    col: usize,
    text: &str,
) -> Result<Changed, CellError> {
    cp.guard_area(|cp| put_cell(cp, t, row, col, text))
}

fn put_cell(
    cp: &mut Codeplug,
    t: CsvTable,
    row: usize,
    col: usize,
    text: &str,
) -> Result<Changed, CellError> {
    if is_read_only(t, col, cp.family) {
        return Err(CellError {
            key: "read_only",
            text: format!(
                "{} cannot be typed; use Renumber.",
                columns(t, cp.family)[col]
            ),
        });
    }
    if text == cell(cp, t, row, col) {
        return Ok(Changed::No);
    }
    if let Some(why) = is_locked(cp, t, row, col) {
        return Err(CellError {
            key: "read_only",
            text: why,
        });
    }
    if cp.family == Family::Upstream
        && t == CsvTable::Channels
        && columns(t, cp.family)[col] == "Mode"
        && names_a_kind(text)
    {
        return Err(CellError {
            key: "read_only",
            text: UPSTREAM_KINDS_READ_ONLY.to_string(),
        });
    }
    let spec =
        spec(t, columns(t, cp.family)[col], cp.family).expect("every exported column is imported");
    match t {
        CsvTable::Contacts => {
            let mut c = cp.contacts[row].clone();
            set_contact(&mut c, spec.col, text)?;
            cp.contacts[row] = c;
        }
        CsvTable::DtmfContacts => {
            let mut d = cp.dtmf_contacts[row].clone();
            set_dtmf(&mut d, spec.col, text)?;
            cp.dtmf_contacts[row] = d;
        }
        CsvTable::Aprs => {
            let mut a = cp.aprs[row].clone();
            set_aprs(&mut a, spec.col, text)?;
            cp.aprs[row] = a;
        }
        CsvTable::RxLists => match spec.col {
            Col::Name => cp.rx_lists[row].name = as_name(text, 16, true)?,
            Col::Members => {
                let members = Cx::of(cp).contacts.find_all(text, 32)?;
                let l = &mut cp.rx_lists[row];
                l.members = members;
                l.dangling = Vec::new();
            }
            c => unreachable!("not an rx list column: {c:?}"),
        },
        CsvTable::Zones => match spec.col {
            Col::Name => cp.zones[row].name = as_name(text, 16, true)?,
            Col::Members => {
                let channels = Cx::of(cp).channels.find_all(text, 80)?;
                let z = &mut cp.zones[row];
                z.channels = channels;
                z.dangling = Vec::new();
            }
            c => unreachable!("not a zone column: {c:?}"),
        },
        CsvTable::Channels => {
            let mut e = cp.channels[row].clone();
            let was = e.channel.rx_hz;
            set_channel(&mut e, spec, text, &Cx::of(cp))?;
            if spec.col == Col::RxHz {
                listen_rule(&mut e, cp.family);
                // a simplex channel stays simplex: TX follows RX when they were the same
                if e.channel.tx_hz == was {
                    e.channel.tx_hz = e.channel.rx_hz;
                }
            }
            cp.channels[row] = e;
        }
    }
    Ok(Changed::Yes)
}

/// views.js `ownFreqs`: a channel with frequencies of its own (plain, or a kind whose module does not take them from
/// its system).
fn own_freqs(e: &ChannelEntry) -> bool {
    e.codec().is_none_or(|c| c.own_freqs())
}

/// views.js `isLowFm`: a channel with its own frequencies receiving in the low FM band.
fn is_low_fm(e: &ChannelEntry, f: Family) -> bool {
    own_freqs(e) && listen_band(e.channel.rx_hz, f) == Some("low_fm")
}

/// Why cell `col` of row `row` cannot be set now, or `None`: the cells views.js makes read-only for this record
/// (where the web app ignores the edit, [`set_cell`] refuses it with key `read_only` and this text). A trunked
/// channel's RX and TX are its system's; a low-FM channel's TX is its RX, its mode FM and it is receive only. The
/// Number column is always read-only ([`is_read_only`]). Panics when `row` or `col` is out of range.
pub fn is_locked(cp: &Codeplug, t: CsvTable, row: usize, col: usize) -> Option<String> {
    if t != CsvTable::Channels {
        return None;
    }
    let e = &cp.channels[row];
    let why = match columns(t, cp.family)[col] {
        "RX Frequency (MHz)" | "TX Frequency (MHz)" if !own_freqs(e) => {
            "A trunked channel uses its system's frequencies."
        }
        "TX Frequency (MHz)" if is_low_fm(e, cp.family) => "TX follows RX on a low-FM channel.",
        "Mode" if is_low_fm(e, cp.family) => "A low-FM channel is always FM.",
        // upstream (R2): a channel's kind is shown, never edited; its record is the kind's stand-in
        "Mode" | "RX Only"
            if cp.family == Family::Upstream && e.kind_id().is_some() && !e.base_own() =>
        {
            return Some(format!(
                "This is a {} channel: its record is the kind's stand-in. {UPSTREAM_KINDS_READ_ONLY}",
                e.kind_label()
            ));
        }
        "RX Only" if is_low_fm(e, cp.family) => "A low-FM channel is always receive only.",
        _ => return None,
    };
    Some(why.to_string())
}

/// Why a kind edit is refused on an upstream model.
pub const UPSTREAM_KINDS_READ_ONLY: &str = "Channel kinds (T3, P25, P25T, NXDN, AES, YSF) are not editable on upstream RadioFoundry in this version.";

/// A Mode cell's text that names a channel kind (the fork's words, upstream's kind names): upstream's Mode column is
/// FM or DMR only, and a kind is never set through it.
fn names_a_kind(text: &str) -> bool {
    let v = text.trim().to_lowercase();
    !v.is_empty()
        && v != "fm"
        && v != "dmr"
        && ([
            "t3", "p25", "p25t", "nxdn", "aes", "dmr aes", "dmr_aes", "ysf",
        ]
        .contains(&v.as_str())
            || v.starts_with("nxdn"))
}

/// views.js `rxFreq`: a channel with frequencies of its own receiving in a receive-only band (model.js
/// `listenBand`) is receive only, TX on RX; in the low FM band it is plain FM too (model.js `applyLowFm`).
fn listen_rule(e: &mut ChannelEntry, f: Family) {
    if own_freqs(e) && listen_band(e.channel.rx_hz, f).is_some() {
        e.channel.flags.rx_only = true;
        e.channel.tx_hz = e.channel.rx_hz;
        if f == Family::Fork {
            apply_low_fm(e);
        }
    }
}

/// The model's numbered table behind a CSV table (`None`: zones, which are not numbered).
fn numbered(t: CsvTable) -> Option<Table> {
    match t {
        CsvTable::Contacts => Some(Table::Contacts),
        CsvTable::RxLists => Some(Table::RxLists),
        CsvTable::DtmfContacts => Some(Table::Dtmf),
        CsvTable::Aprs => Some(Table::Aprs),
        CsvTable::Channels => Some(Table::Channels),
        CsvTable::Zones => None,
    }
}

/// The numbers the records of `t` hold (references hold them); zones none.
fn raw_numbers(cp: &Codeplug, t: CsvTable) -> Vec<u16> {
    match t {
        CsvTable::Contacts => cp.contacts.iter().map(|c| c.number).collect(),
        CsvTable::RxLists => cp.rx_lists.iter().map(|l| l.number as u16).collect(),
        CsvTable::DtmfContacts => cp.dtmf_contacts.iter().map(|d| d.number as u16).collect(),
        CsvTable::Aprs => cp.aprs.iter().map(|a| a.number as u16).collect(),
        CsvTable::Channels => cp.channels.iter().map(|e| e.channel.number).collect(),
        CsvTable::Zones => Vec::new(),
    }
}

fn names(cp: &Codeplug, t: CsvTable) -> Vec<&str> {
    match t {
        CsvTable::Contacts => cp.contacts.iter().map(|c| c.name.as_str()).collect(),
        CsvTable::RxLists => cp.rx_lists.iter().map(|l| l.name.as_str()).collect(),
        CsvTable::DtmfContacts => cp.dtmf_contacts.iter().map(|d| d.name.as_str()).collect(),
        CsvTable::Aprs => cp.aprs.iter().map(|a| a.name.as_str()).collect(),
        CsvTable::Channels => cp
            .channels
            .iter()
            .map(|e| e.channel.name.as_str())
            .collect(),
        CsvTable::Zones => cp.zones.iter().map(|z| z.name.as_str()).collect(),
    }
}

/// editor/app.js `blank(tab)`'s name: `<base> <i>`, `i` from the table's length + 1 up to the first name not taken.
fn new_name(cp: &Codeplug, t: CsvTable, base: &str) -> String {
    let taken = names(cp, t);
    let mut i = taken.len() + 1;
    while taken.contains(&format!("{base} {i}").as_str()) {
        i += 1;
    }
    format!("{base} {i}")
}

/// Refused when the table holds as many records as the radio does (the web app's add and duplicate are then
/// disabled).
fn room(cp: &Codeplug, t: CsvTable) -> Result<(), EditError> {
    if record_count(cp, t) < t.limit() {
        return Ok(());
    }
    Err(match numbered(t) {
        Some(table) => EditError::NoFreeNumber { table },
        None => EditError::Full {
            what: "zones",
            max: MAX_ZONES,
        },
    })
}

/// Append a record (number 0 for a numbered table), then editor/app.js `assignNumbers` over the table; returns its
/// row.
fn push(cp: &mut Codeplug, t: CsvTable, rec: Record) -> usize {
    match rec {
        Record::Contact(c) => cp.contacts.push(c),
        Record::RxList(l) => cp.rx_lists.push(l),
        Record::Dtmf(d) => cp.dtmf_contacts.push(d),
        Record::Aprs(a) => cp.aprs.push(a),
        Record::Channel(e) => cp.channels.push(*e),
        Record::Zone(z) => cp.zones.push(z),
    }
    if let Some(table) = numbered(t) {
        cp.assign_numbers_of(table);
    }
    record_count(cp, t) - 1
}

enum Record {
    Contact(crate::records::Contact),
    RxList(RxList),
    Dtmf(DtmfContact),
    Aprs(AprsConfig),
    Channel(Box<ChannelEntry>),
    Zone(Zone),
}

/// Add a record as the web app's editor makes one (editor/app.js `blank`): a channel `Channel <i>` (model.js
/// `newChannel`), a contact `Contact <i>` with ID 9, a zone `Zone <i>`, an RX list `RX List <i>`, a DTMF contact
/// `DTMF <i>` with code 0, an APRS configuration `APRS` (SSID 7, path WIDE1-1). It is the last row, numbered as
/// `assignNumbers` numbers it; returns its row.
pub fn add_row(cp: &mut Codeplug, t: CsvTable) -> Result<usize, EditError> {
    cp.guard_area(|cp| put_row(cp, t))
}

fn put_row(cp: &mut Codeplug, t: CsvTable) -> Result<usize, EditError> {
    room(cp, t)?;
    let rec = match t {
        CsvTable::Channels => {
            let mut c = Channel::new_js();
            c.name = new_name(cp, t, "Channel");
            Record::Channel(Box::new(ChannelEntry::plain(c)))
        }
        CsvTable::Contacts => {
            let mut c = new_contact();
            c.name = new_name(cp, t, "Contact");
            c.id = 9;
            Record::Contact(c)
        }
        CsvTable::Zones => Record::Zone(Zone {
            slot: None,
            name: new_name(cp, t, "Zone"),
            channels: Vec::new(),
            dangling: Vec::new(),
        }),
        CsvTable::RxLists => Record::RxList(RxList {
            number: 0,
            name: new_name(cp, t, "RX List"),
            members: Vec::new(),
            dangling: Vec::new(),
        }),
        CsvTable::DtmfContacts => Record::Dtmf(DtmfContact {
            number: 0,
            name: new_name(cp, t, "DTMF"),
            code: "0".to_string(),
        }),
        CsvTable::Aprs => Record::Aprs(AprsConfig {
            name: "APRS".to_string(),
            ssid: 7,
            path1: "WIDE1-1".to_string(),
            ..AprsConfig::new_config()
        }),
    };
    Ok(push(cp, t, rec))
}

/// JS `(name + " +").slice(0, max)`: `max` UTF-16 units (a pair the cut would split is dropped whole).
fn copy_name(name: &str, max: usize) -> String {
    let mut out = String::new();
    let mut units = 0;
    for ch in format!("{name} +").chars() {
        units += ch.len_utf16();
        if units > max {
            break;
        }
        out.push(ch);
    }
    out
}

/// editor/app.js `duplicate`: a copy of row `row` appended, every column but Number the same except the name, which
/// gains ` +` (cut to the name's limit); numbered as `assignNumbers` numbers it. Returns its row.
pub fn duplicate_row(cp: &mut Codeplug, t: CsvTable, row: usize) -> Result<usize, EditError> {
    cp.guard_area(|cp| put_duplicate(cp, t, row))
}

fn put_duplicate(cp: &mut Codeplug, t: CsvTable, row: usize) -> Result<usize, EditError> {
    if row >= record_count(cp, t) {
        return Err(EditError::NoIndex {
            what: t.js_name(),
            index: row,
        });
    }
    room(cp, t)?;
    let rec = match t {
        CsvTable::Contacts => {
            let mut c = cp.contacts[row].clone();
            c.number = 0;
            c.name = copy_name(&c.name, 16);
            Record::Contact(c)
        }
        CsvTable::RxLists => {
            let mut l = cp.rx_lists[row].clone();
            l.number = 0;
            l.name = copy_name(&l.name, 16);
            Record::RxList(l)
        }
        CsvTable::DtmfContacts => {
            let mut d = cp.dtmf_contacts[row].clone();
            d.number = 0;
            d.name = copy_name(&d.name, 16);
            Record::Dtmf(d)
        }
        CsvTable::Aprs => {
            let mut a = cp.aprs[row].clone();
            a.number = 0;
            a.name = copy_name(&a.name, 8);
            Record::Aprs(a)
        }
        CsvTable::Channels => {
            let mut e = cp.channels[row].clone();
            e.channel.number = 0;
            e.channel.name = copy_name(&e.channel.name, 16);
            Record::Channel(Box::new(e))
        }
        CsvTable::Zones => {
            let mut z = cp.zones[row].clone();
            z.slot = None;
            z.name = copy_name(&z.name, 16);
            Record::Zone(z)
        }
    };
    Ok(push(cp, t, rec))
}

/// The number by which references mean row `row`, which removing it clears: `None` for a zone, a record with no
/// number (nothing can refer to it), or one an earlier record shares its number with (a number two records share
/// means the first, as decode and the exporter resolve it, so its references are that record's and stay).
fn cleared_number(cp: &Codeplug, t: CsvTable, row: usize) -> Option<u16> {
    let nums = raw_numbers(cp, t);
    let n = *nums.get(row)?;
    (n != 0 && nums.iter().position(|&x| x == n) == Some(row)).then_some(n)
}

/// `channel 12`, or `channel "Name"` for a channel without a number yet.
fn channel_label(c: &Channel) -> String {
    match js_num(c.number, Table::Channels.max()) {
        Some(n) => format!("channel {n}"),
        None => format!("channel \"{}\"", c.name),
    }
}

/// What [`remove_row`] will clear, for the question before it: each reference to row `row`, as
/// `channel 12 TX Contact`, `VFO A RX Group List`, `RX list Local member`, `zone Home member`,
/// `channel 3 fallback`, `system 2 fallback`. Empty when nothing refers to it.
pub fn references(cp: &Codeplug, t: CsvTable, row: usize) -> Vec<String> {
    let Some(n) = cleared_number(cp, t, row) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let holders = cp
        .channels
        .iter()
        .map(|e| (channel_label(&e.channel), &e.channel))
        .chain(
            cp.vfo()
                .iter()
                .zip(["VFO A", "VFO B"])
                .filter_map(|(v, l)| v.as_ref().map(|v| (l.to_string(), v))),
        );
    match t {
        CsvTable::Contacts => {
            for (label, c) in holders {
                if !c.dangling.contact && c.tx_contact == n {
                    out.push(format!("{label} TX Contact"));
                }
            }
            for l in &cp.rx_lists {
                if (0..l.members.len())
                    .any(|i| !member_dangling(&l.dangling, i) && l.members[i] == n)
                {
                    out.push(format!("RX list {} member", l.name));
                }
            }
        }
        CsvTable::RxLists => {
            for (label, c) in holders {
                if !c.dangling.rx_list && c.rx_list as u16 == n {
                    out.push(format!("{label} RX Group List"));
                }
            }
        }
        CsvTable::Aprs => {
            for (label, c) in holders {
                if !c.dangling.aprs && c.aprs as u16 == n {
                    out.push(format!("{label} APRS"));
                }
            }
        }
        CsvTable::Channels => {
            for z in &cp.zones {
                if (0..z.channels.len())
                    .any(|i| !member_dangling(&z.dangling, i) && z.channels[i] == n)
                {
                    out.push(format!("zone {} member", z.name));
                }
            }
            let to_n = |f: Option<FallbackRef>| f == Some(FallbackRef::Channel(n));
            for e in &cp.channels {
                if to_n(e.fallback()) {
                    out.push(format!("{} fallback", channel_label(&e.channel)));
                }
            }
            for s in cp.systems() {
                if to_n(s.fallback()) {
                    out.push(format!("system {} fallback", s.number()));
                }
            }
        }
        CsvTable::DtmfContacts | CsvTable::Zones => {}
    }
    out
}

/// Remove row `row` with the model's cascading `remove_*` (zones: `remove_zone`): every reference to it is
/// cleared (model.js `remove`), as [`references`] lists. A number two records share means the first: removing that
/// one clears the references to the number, removing a later one clears nothing. A record with no number is removed
/// alone (nothing refers to it).
pub fn remove_row(cp: &mut Codeplug, t: CsvTable, row: usize) -> Result<(), EditError> {
    cp.guard_area(|cp| take_row(cp, t, row))
}

fn take_row(cp: &mut Codeplug, t: CsvTable, row: usize) -> Result<(), EditError> {
    if row >= record_count(cp, t) {
        return Err(EditError::NoIndex {
            what: t.js_name(),
            index: row,
        });
    }
    let n = cleared_number(cp, t, row);
    let shared = n.is_some_and(|n| raw_numbers(cp, t).iter().filter(|&&x| x == n).count() > 1);
    match (n, numbered(t)) {
        (Some(n), Some(table)) if shared => {
            // remove_* would take the first holder and, the number still held, clear nothing
            remove_at(cp, t, row)?;
            cp.clear_refs(table, &HashSet::from([n]));
            Ok(())
        }
        (Some(n), _) => match t {
            CsvTable::Contacts => cp.remove_contact(n),
            CsvTable::RxLists => cp.remove_rx_list(n as u8),
            CsvTable::DtmfContacts => cp.remove_dtmf(n as u8),
            CsvTable::Aprs => cp.remove_aprs(n as u8),
            CsvTable::Channels => cp.remove_channel(n),
            CsvTable::Zones => unreachable!("zones have no numbers"),
        },
        (None, _) => remove_at(cp, t, row),
    }
}

/// Take row `row` out of its table, nothing else changed.
fn remove_at(cp: &mut Codeplug, t: CsvTable, row: usize) -> Result<(), EditError> {
    match t {
        CsvTable::Contacts => {
            cp.contacts.remove(row);
        }
        CsvTable::RxLists => {
            cp.rx_lists.remove(row);
        }
        CsvTable::DtmfContacts => {
            cp.dtmf_contacts.remove(row);
        }
        CsvTable::Aprs => {
            cp.aprs.remove(row);
        }
        CsvTable::Channels => {
            cp.channels.remove(row);
        }
        CsvTable::Zones => {
            cp.remove_zone(row)?;
        }
    }
    Ok(())
}

/// editor/app.js `renumber(tab)`: the table's records in number order, numbered 1..n, every reference following
/// its record. Zones have no numbers: nothing changes.
pub fn renumber_table(cp: &mut Codeplug, t: CsvTable) -> Result<(), EditError> {
    cp.guard_area(|cp| match numbered(t) {
        Some(table) => cp.compact_numbers(table),
        None => Ok(()),
    })
}
