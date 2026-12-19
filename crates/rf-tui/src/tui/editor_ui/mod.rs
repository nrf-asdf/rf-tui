//! The Codeplug tab (stage 8a1, spec §5.3): the six tables and Problems on the left with their counts; on the right
//! the selected table as a list, a record's form (every CSV column as `Header: value`) in its place when open, or
//! the Problems list. Below: the message, the input line while a field is edited (`App.input`, only when no
//! operation owns it) or a y/n question, the tab's status line and the help line.
//!
//! Every change goes through [`Editor`] (the cell API); after each one the draft is saved, at most once per
//! [`DRAFT_EVERY`] ([`tick`] saves one held back). A failed draft save is shown in the status line; the model keeps
//! the edit.
//!
//! [`keys`] reads the keys, [`draw`] draws the tab, [`files`] opens, saves and writes the codeplug (spec §5.5) and
//! offers the draft at start; this module holds the view state and the draft timing.

mod draw;
mod files;
mod keys;
mod members;

pub use draw::draw;
pub use files::{
    CODEPLUG_BUSY, NO_KEYS_SAVE, OpenFrom, SEARCHING, ask_quit, codeplug_picker, codeplugs_dir,
    file_picked, offer_draft, op_done, radio_found, radio_picked,
};
pub use keys::key;
pub use members::{MemberPicker, Side};

use std::path::PathBuf;
use std::time::{Duration, Instant};

use dm32_codeplug::Family;
use dm32_codeplug::csv::{self, CsvTable};
use dm32_codeplug::validate::ProblemTable;

use crate::app::App;
use crate::gates::flash::default_data_dir;
use crate::tui::editor::{Draft, DraftInfo, EditorSource};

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
    /// Open another codeplug over unsaved edits (`o`: from the radio, `f`: a file).
    OpenDirty(OpenFrom),
    /// Save although there are `n` errors outside the six tables (which 8a1 cannot fix).
    SaveOtherErrors(usize),
    /// Save over the file that is there.
    Overwrite(PathBuf),
    /// Quit with unsaved edits (the draft is on disk).
    Quit,
    /// The draft found at start.
    RestoreDraft(DraftInfo),
    /// Which firmware family to read a codeplug being opened as (spec 8.2-8.3): asked when the file shows neither
    /// family's signs and no radio of a known family is connected, when it shows both, or when a codeplug was read
    /// from a radio whose family cannot be told. `why` says which; f / u answer, n / Esc open nothing.
    OpenFamily {
        source: EditorSource,
        why: String,
    },
}

impl Question {
    /// The question's words; `draft_error`: the last draft save's error, if it failed (the quit question says the
    /// edits are lost then).
    fn text(&self, draft_error: Option<&str>) -> String {
        match self {
            Question::Delete { text, .. } => text.clone(),
            Question::Renumber(t) => {
                format!("Renumber {} to 1..n? References move with them.", title(*t))
            }
            Question::OpenDirty(_) => {
                "The codeplug has unsaved edits (the draft holds them until the next edit). \
                                    Open another codeplug in its place?"
                    .into()
            }
            Question::SaveOtherErrors(n) => format!(
                "{n} error(s) outside the six tables (general settings, systems), which this editor cannot fix. \
                 Save anyway?"
            ),
            Question::Overwrite(p) => format!("{} exists. Overwrite it?", p.display()),
            Question::Quit => match draft_error {
                None => {
                    "Quit with unsaved edits? The draft is saved and offered at the next start."
                        .into()
                }
                Some(e) => format!(
                    "Quit with unsaved edits? The draft could not be saved ({e}), so quitting loses them."
                ),
            },
            Question::OpenFamily { source, why } => format!(
                "{why}. Read {} as which firmware family's codeplug? f fork (the DM32-nxdn-p25 fork), u upstream \
                 (upstream RadioFoundry); n or Esc opens nothing.",
                source.describe()
            ),
            Question::RestoreDraft(DraftInfo {
                at,
                source,
                problem: Some(p),
                ..
            }) => format!(
                "A draft from {at} (of {source}) cannot be restored: {p}. Its files are left on disk; your next edit \
                 replaces them. Try anyway?"
            ),
            Question::RestoreDraft(d) => {
                let keys = if d.keys_ok {
                    "its key bytes come back from the source image"
                } else {
                    "its source image is gone or changed, so it comes back without key bytes: it can be edited, \
                     not saved or written"
                };
                format!(
                    "Restore the draft from {} (of {})? {keys}. n leaves it on disk until your next edit, which \
                     replaces it.",
                    d.at, d.source
                )
            }
        }
    }
}

/// What the input line is typing on the Codeplug tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Typing {
    /// A cell: table, row, column.
    Cell(CsvTable, usize, usize),
    /// Where to save the image.
    Save,
}

/// The write's options, shown before Run (both off by default; `--cps` is not offered).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteForm {
    /// `--keep-identity`: keep the radio's own name, DMR ID and boot text.
    pub keep_identity: bool,
    /// `--replace-keys`: allow the write to delete or replace traffic keys the radio holds.
    pub replace_keys: bool,
}

/// The member picker on zone or RX list `row` of `table` (stage 8a2, spec §5.2).
#[derive(Debug)]
pub struct PickerView {
    pub table: CsvTable,
    pub row: usize,
    pub picker: MemberPicker,
    /// `/` was pressed: keys type into the filter until Enter (keeps it) or Esc (clears it).
    pub filtering: bool,
}

/// What the Codeplug tab's running operation will do when it ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodeplugJob {
    /// `codeplug read` into `out` at `at`: opened when it ends, unless the model was edited meanwhile (it was
    /// [`crate::tui::editor::Editor::revision`] `rev` when the read started; `None`: no codeplug was open).
    Read {
        out: PathBuf,
        at: String,
        rev: Option<u64>,
    },
    /// `codeplug write` of `image`, encoded from the model at revision `rev`.
    Write { image: PathBuf, rev: u64 },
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
    /// What is being typed into `App.input`: while `Some`, the input line is the editor's.
    pub edit: Option<Typing>,
    pub question: Option<Question>,
    /// The write's options, while they are shown before Run.
    pub write: Option<WriteForm>,
    /// The member picker, while it is open (it gets every key before the tab's own).
    pub picker: Option<PickerView>,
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
fn column_for(t: CsvTable, field: Option<&str>, f: Family) -> usize {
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
        // upstream's NXDN transmit key (`nxdn_missing_tx_key`): no CSV column holds it; the Mode cell is the kind's
        "txKeyId" => "Mode",
        "id" => "ID",
        "channels" => "Channels",
        "contacts" => "Contacts",
        "code" => "Code",
        "comment" => "Comment",
        _ => "",
    };
    csv::columns(t, f)
        .iter()
        .position(|h| *h == header)
        .unwrap_or(0)
}

/// The members column of `t` (a zone's `Channels`, an RX list's `Contacts`); `None` for the other tables.
fn members_column(t: CsvTable, f: Family) -> Option<usize> {
    let header = match t {
        CsvTable::Zones => "Channels",
        CsvTable::RxLists => "Contacts",
        _ => return None,
    };
    csv::columns(t, f).iter().position(|h| *h == header)
}

/// Where a file picker opens, by the `picker_start` setting (`crate::settings`): its folder; with `last`, the folder
/// chosen from last when it is still there; else `usual`. A set folder that is gone opens `usual`, with the note why.
pub(crate) fn picker_start(app: &App, usual: PathBuf) -> (PathBuf, Option<String>) {
    use crate::settings::PickerStart;
    match &app.settings.picker_start {
        PickerStart::Folder(p) => {
            let folder = crate::settings::expand_home(p, std::env::home_dir().as_deref());
            if folder.is_dir() {
                (folder, None)
            } else {
                let why = if folder.exists() {
                    "is not a folder"
                } else {
                    "is not there"
                };
                (
                    usual,
                    Some(format!("the settings' start folder {} {why}", p.display())),
                )
            }
        }
        PickerStart::Last => {
            let last = app
                .settings_dir()
                .and_then(|d| crate::settings::picker_last(&d))
                .filter(|p| p.is_dir());
            (last.unwrap_or(usual), None)
        }
    }
}

/// Two notes as one: both, `; ` between them.
pub(crate) fn join_notes(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{a}; {b}")),
        (a, b) => a.or(b),
    }
}

/// The data dir the editor's files go under: `<data_dir>`, or `<data_dir>/sim` on a simulated session.
pub(crate) fn data_base(app: &App) -> Option<PathBuf> {
    let base = app.data_dir.clone().or_else(default_data_dir)?;
    Some(if let Some(s) = &app.session {
        base.join(s.dir_name())
    } else {
        base
    })
}

/// `<data_dir>/drafts`, or `<data_dir>/sim/drafts` on a simulated session.
pub fn drafts_dir(app: &App) -> Option<PathBuf> {
    Some(data_base(app)?.join("drafts"))
}

/// Saves the draft when one is due and the last was at least [`DRAFT_EVERY`] ago (the app calls it every tick).
pub fn tick(app: &mut App) {
    let v = &app.codeplug;
    if v.draft_due && !v.last_draft.is_some_and(|t| t.elapsed() < DRAFT_EVERY) {
        save_draft(app);
    }
}

/// Saves a due draft now, whenever the last was: the app is ending (or asks whether to), and a change held back by
/// [`DRAFT_EVERY`] must not be lost with it.
pub fn flush(app: &mut App) {
    if app.codeplug.draft_due {
        save_draft(app);
    }
}

/// Saves the model's draft; a clean model (an undo back to the state saved or written) keeps none, so its draft is
/// cleared instead (nothing in it would be lost).
fn save_draft(app: &mut App) {
    let Some(ed) = &app.editor else {
        app.codeplug.draft_due = false;
        return;
    };
    let result = match drafts_dir(app) {
        Some(dir) if !ed.dirty() => {
            Draft { dir }.clear();
            Ok(())
        }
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

#[cfg(test)]
mod column_tests {
    use super::*;

    /// Upstream's `nxdn_missing_tx_key` (field `txKeyId`) lands on the Mode cell, not on the Number column.
    #[test]
    fn upstream_tx_key_problem_lands_on_mode() {
        let mode = csv::columns(CsvTable::Channels, Family::Upstream)
            .iter()
            .position(|h| *h == "Mode")
            .unwrap();
        assert_eq!(
            column_for(CsvTable::Channels, Some("txKeyId"), Family::Upstream),
            mode
        );
    }
}
