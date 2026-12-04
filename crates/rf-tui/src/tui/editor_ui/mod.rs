//! The Codeplug tab (stage 8a1, spec §5.3): the six tables and Problems on the left with their counts; on the right
//! the selected table as a list, a record's form (every CSV column as `Header: value`) in its place when open, or
//! the Problems list. Below: the message, the input line while a field is edited (`App.input`, only when no
//! operation owns it) or a y/n question, the tab's status line and the help line.
//!
//! Every change goes through [`Editor`] (the cell API); after each one the draft is saved, at most once per
//! [`DRAFT_EVERY`] ([`tick`] saves one held back). A failed draft save is shown in the status line; the model keeps
//! the edit.

//!
//! [`keys`] reads the keys, [`draw`] draws the tab; this module holds the view state and the draft timing.

mod draw;
mod keys;

pub use draw::draw;
pub use keys::key;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use dm32_codeplug::csv::{self, CsvTable};
use dm32_codeplug::validate::ProblemTable;

use crate::app::App;
use crate::flash_cmd::SIM_DIR;
use crate::gates::flash::default_data_dir;
use crate::tui::editor::Draft;

/// The status line's dirty marker.
pub const DIRTY: &str = "modified";
/// Said of a problem in a table 8a1 cannot edit.
pub const LATER_STAGE: &str = "edited in a later stage";
/// The draft is saved at most this often.
pub const DRAFT_EVERY: Duration = Duration::from_secs(1);
/// The left pane's width.
pub const LEFT_WIDTH: u16 = 24;

/// An entry of the left pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Table(CsvTable),
    Problems,
}

/// The left pane, in order: the tables a ham changes most first.
pub const ITEMS: [Item; 7] = [
    Item::Table(CsvTable::Channels),
    Item::Table(CsvTable::Zones),
    Item::Table(CsvTable::Contacts),
    Item::Table(CsvTable::RxLists),
    Item::Table(CsvTable::DtmfContacts),
    Item::Table(CsvTable::Aprs),
    Item::Problems,
];

/// Where the arrows and Enter act.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pane {
    /// The left pane.
    #[default]
    Tables,
    /// The selected table's records, or the Problems list.
    List,
    /// The selected record's form.
    Form,
}

/// A y/n question before a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    /// Remove record `row` of `table`; `text` names what it clears.
    Delete {
        table: CsvTable,
        row: usize,
        text: String,
    },
    Renumber(CsvTable),
}

impl Question {
    fn text(&self) -> String {
        match self {
            Question::Delete { text, .. } => text.clone(),
            Question::Renumber(t) => {
                format!("Renumber {} to 1..n? References move with them.", title(*t))
            }
        }
    }
}

/// The Codeplug tab's view state (the model is `App.editor`).
#[derive(Debug, Default)]
pub struct CodeplugView {
    /// Index into [`ITEMS`].
    pub item: usize,
    pub pane: Pane,
    /// The selected row of each entry of [`ITEMS`] (a record, or a problem).
    pub sel: [usize; ITEMS.len()],
    /// The form's focused column.
    pub field: usize,
    /// The cell being typed into `App.input`: while `Some`, the input line is the editor's.
    pub edit: Option<(CsvTable, usize, usize)>,
    pub question: Option<Question>,
    /// A one-line notice until the next key.
    pub message: Option<String>,
    /// The last draft save's error, until one succeeds.
    pub draft_error: Option<String>,
    draft_due: bool,
    last_draft: Option<Instant>,
}

impl CodeplugView {
    /// The selected row of the current entry.
    pub fn row(&self) -> usize {
        self.sel[self.item]
    }

    /// A field is being typed into the input line.
    pub fn editing(&self) -> bool {
        self.edit.is_some()
    }

    fn table(&self) -> Option<CsvTable> {
        match ITEMS[self.item] {
            Item::Table(t) => Some(t),
            Item::Problems => None,
        }
    }
}

fn title(t: CsvTable) -> &'static str {
    match t {
        CsvTable::Channels => "Channels",
        CsvTable::Zones => "Zones",
        CsvTable::Contacts => "Contacts",
        CsvTable::RxLists => "RX Group Lists",
        CsvTable::DtmfContacts => "DTMF Contacts",
        CsvTable::Aprs => "APRS",
    }
}

/// One record's word in a question: "channel", "zone", ...
fn record_word(t: CsvTable) -> &'static str {
    match t {
        CsvTable::Channels => "channel",
        CsvTable::Zones => "zone",
        CsvTable::Contacts => "contact",
        CsvTable::RxLists => "RX list",
        CsvTable::DtmfContacts => "DTMF contact",
        CsvTable::Aprs => "APRS configuration",
    }
}

/// The CSV table a problem's table is, when 8a1 edits it.
fn csv_table(t: ProblemTable) -> Option<CsvTable> {
    Some(match t {
        ProblemTable::Channels => CsvTable::Channels,
        ProblemTable::Zones => CsvTable::Zones,
        ProblemTable::Contacts => CsvTable::Contacts,
        ProblemTable::RxLists => CsvTable::RxLists,
        ProblemTable::DtmfContacts => CsvTable::DtmfContacts,
        ProblemTable::Aprs => CsvTable::Aprs,
        ProblemTable::General | ProblemTable::Systems => return None,
    })
}

/// The column a problem's field (the validator's JS name) is shown in; the first column when none matches.
fn column_for(t: CsvTable, field: Option<&str>) -> usize {
    let header = match field.unwrap_or("") {
        "name" => "Name",
        "mode" => "Mode",
        "rxHz" => "RX Frequency (MHz)",
        "txHz" => "TX Frequency (MHz)",
        "rxTone" => "RX Tone",
        "txTone" => "TX Tone",
        "colorCode" => "Color Code",
        "contact" => "TX Contact",
        "rxList" => "RX Group List",
        "aprs" => "APRS",
        "dmrId" => "DMR ID",
        "rxOnly" => "RX Only",
        "keyId" => "NXDN Scrambler Key ID",
        "id" => "ID",
        "channels" => "Channels",
        "contacts" => "Contacts",
        "code" => "Code",
        "comment" => "Comment",
        _ => "",
    };
    csv::columns(t)
        .iter()
        .position(|h| *h == header)
        .unwrap_or(0)
}

/// `<data_dir>/drafts`, or `<data_dir>/sim/drafts` on a simulated session.
pub fn drafts_dir(app: &App) -> Option<PathBuf> {
    let base = app.data_dir.clone().or_else(default_data_dir)?;
    let base = if app.session.is_some() {
        base.join(SIM_DIR)
    } else {
        base
    };
    Some(base.join("drafts"))
}

/// Saves the draft when one is due and the last was at least [`DRAFT_EVERY`] ago (the app calls it every tick).
pub fn tick(app: &mut App) {
    let v = &app.codeplug;
    if v.draft_due && !v.last_draft.is_some_and(|t| t.elapsed() < DRAFT_EVERY) {
        save_draft(app);
    }
}

/// Saves a due draft now, whenever the last was: the app is ending, and a change held back by [`DRAFT_EVERY`] must
/// not be lost with it.
pub fn flush(app: &mut App) {
    if app.codeplug.draft_due {
        save_draft(app);
    }
}

fn save_draft(app: &mut App) {
    let Some(ed) = &app.editor else {
        app.codeplug.draft_due = false;
        return;
    };
    let result = match drafts_dir(app) {
        Some(dir) => Draft { dir }.save(ed).map_err(|e| e.to_string()),
        None => Err("no data dir (no home directory)".into()),
    };
    let v = &mut app.codeplug;
    v.draft_due = false;
    v.last_draft = Some(Instant::now());
    v.draft_error = result.err().map(|e| format!("draft not saved: {e}"));
}

/// The model changed: selections kept in range, and a draft save due.
fn changed(app: &mut App) {
    clamp(app);
    app.codeplug.draft_due = true;
    tick(app);
}

fn clamp(app: &mut App) {
    let Some(ed) = &app.editor else { return };
    let v = &mut app.codeplug;
    for (i, item) in ITEMS.iter().enumerate() {
        let n = match item {
            Item::Table(t) => csv::rows(ed.cp(), *t),
            Item::Problems => ed.problems().len(),
        };
        v.sel[i] = v.sel[i].min(n.saturating_sub(1));
        if i == v.item && n == 0 && v.pane == Pane::Form {
            v.pane = Pane::List;
        }
    }
}
