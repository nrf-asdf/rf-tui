//! The Codeplug tab (stage 8a1, spec §5.3): the six tables and Problems on the left with their counts; on the right
//! the selected table as a list, a record's form (every CSV column as `Header: value`) in its place when open, or
//! the Problems list. Below: the message, the input line while a field is edited (`App.input`, only when no
//! operation owns it) or a y/n question, the tab's status line and the help line.
//!
//! Every change goes through [`Editor`] (the cell API); after each one the draft is saved, at most once per
//! [`DRAFT_EVERY`] ([`tick`] saves one held back). A failed draft save is shown in the status line; the model keeps
//! the edit.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use dm32_codeplug::csv::{self, Changed, CsvTable};
use dm32_codeplug::validate::{Level, ProblemTable, table_label};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap};

use crate::app::{Action, App, InputLine, action_for, action_for_app, update};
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
/// Rows PgUp / PgDn move.
const PAGE: usize = 10;
/// References a delete question names before "and N more".
const REFS_SHOWN: usize = 6;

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
    if !v.draft_due || v.last_draft.is_some_and(|t| t.elapsed() < DRAFT_EVERY) {
        return;
    }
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

fn delegate(app: &mut App, a: Action) {
    update(app, a, &mut |_| {
        Err("no identify from the Codeplug tab".into())
    });
}

/// A key on the Codeplug tab.
pub fn key(app: &mut App, k: KeyEvent) {
    if k.kind != KeyEventKind::Press {
        return;
    }
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && k.code == KeyCode::Char('c') {
        delegate(app, Action::Quit);
        return;
    }
    // an operation's question owns the input line: its keys are the answer's
    if app.input.open && !app.codeplug.editing() {
        if let Some(a) = action_for_app(app, k) {
            delegate(app, a);
        }
        return;
    }
    // the status bar's notice lasts until the next key, as `update` does it
    app.message = None;
    app.codeplug.message = None;
    if app.codeplug.editing() {
        edit_key(app, k, ctrl);
        return;
    }
    if app.codeplug.question.is_some() {
        question_key(app, k);
        return;
    }
    if matches!(k.code, KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('q')) && !ctrl {
        if let Some(a) = action_for(k) {
            delegate(app, a);
        }
        return;
    }
    if app.editor.is_none() {
        return;
    }
    match k.code {
        KeyCode::Char('r') if ctrl => {
            let done = app.editor.as_mut().is_some_and(|e| e.redo());
            after_history(app, done, "redone", "nothing to redo");
        }
        _ if ctrl => {}
        KeyCode::Up | KeyCode::Char('k') => step(app, -1),
        KeyCode::Down | KeyCode::Char('j') => step(app, 1),
        KeyCode::PageUp => step(app, -(PAGE as isize)),
        KeyCode::PageDown => step(app, PAGE as isize),
        KeyCode::Enter => enter(app),
        KeyCode::Esc => back(app),
        KeyCode::Char('a') => add(app),
        KeyCode::Char('d') => duplicate(app),
        KeyCode::Char('x') | KeyCode::Delete => ask_delete(app),
        KeyCode::Char('R') => {
            if let Some(t) = app.codeplug.table() {
                app.codeplug.question = Some(Question::Renumber(t));
            }
        }
        KeyCode::Char('u') => {
            let done = app.editor.as_mut().is_some_and(|e| e.undo());
            after_history(app, done, "undone", "nothing to undo");
        }
        KeyCode::Char('p') => {
            let v = &mut app.codeplug;
            v.item = ITEMS.len() - 1;
            v.pane = Pane::List;
        }
        _ => {}
    }
}

fn after_history(app: &mut App, done: bool, yes: &str, no: &str) {
    app.codeplug.message = Some(if done { yes } else { no }.into());
    if done {
        changed(app);
    }
}

fn step(app: &mut App, by: isize) {
    let Some(ed) = &app.editor else { return };
    let v = &mut app.codeplug;
    let (at, n) = match v.pane {
        Pane::Tables => (&mut v.item, ITEMS.len()),
        Pane::Form => {
            let n = v.table().map_or(0, |t| csv::columns(t).len());
            (&mut v.field, n)
        }
        Pane::List => {
            let n = match ITEMS[v.item] {
                Item::Table(t) => csv::rows(ed.cp(), t),
                Item::Problems => ed.problems().len(),
            };
            (&mut v.sel[v.item], n)
        }
    };
    let to = (*at as isize + by).clamp(0, n.saturating_sub(1) as isize);
    *at = to as usize;
}

fn enter(app: &mut App) {
    let Some(ed) = &app.editor else { return };
    let v = &mut app.codeplug;
    match (v.pane, ITEMS[v.item]) {
        (Pane::Tables, _) => v.pane = Pane::List,
        (Pane::List, Item::Problems) => jump(app),
        (Pane::List, Item::Table(t)) => {
            if csv::rows(ed.cp(), t) > 0 {
                v.pane = Pane::Form;
                v.field = 0;
            }
        }
        (Pane::Form, Item::Table(t)) => {
            let (row, col) = (v.row(), v.field);
            if csv::is_read_only(t, col) {
                v.message = Some(format!(
                    "{} cannot be typed; R renumbers the table.",
                    csv::columns(t)[col]
                ));
            } else if let Some(why) = csv::is_locked(ed.cp(), t, row, col) {
                v.message = Some(why);
            } else {
                app.input = InputLine {
                    open: true,
                    text: csv::cell(ed.cp(), t, row, col),
                };
                v.edit = Some((t, row, col));
            }
        }
        (Pane::Form, Item::Problems) => {}
    }
}

fn back(app: &mut App) {
    let v = &mut app.codeplug;
    v.pane = match v.pane {
        Pane::Form => Pane::List,
        Pane::List | Pane::Tables => Pane::Tables,
    };
}

/// Enter on a problem: its record's form on its field, or (a table 8a1 cannot edit, or no record) its message.
fn jump(app: &mut App) {
    let Some(ed) = &app.editor else { return };
    let v = &mut app.codeplug;
    let Some(p) = ed.problems().get(v.row()) else {
        return;
    };
    let Some(t) = csv_table(p.table) else {
        v.message = Some(format!(
            "{}: {} This is {LATER_STAGE}.",
            table_label(p.table),
            p.message()
        ));
        return;
    };
    match p.index.filter(|&i| i < csv::rows(ed.cp(), t)) {
        Some(row) => {
            v.item = ITEMS
                .iter()
                .position(|i| *i == Item::Table(t))
                .expect("every table is listed");
            v.sel[v.item] = row;
            v.pane = Pane::Form;
            v.field = column_for(t, p.field.as_deref());
        }
        None => v.message = Some(format!("{}: {}", table_label(p.table), p.message())),
    }
}

fn edit_key(app: &mut App, k: KeyEvent, ctrl: bool) {
    match k.code {
        KeyCode::Char('u') if ctrl => app.input.text.clear(),
        _ if ctrl => {}
        KeyCode::Char(c) if !c.is_control() => app.input.text.push(c),
        KeyCode::Backspace => {
            app.input.text.pop();
        }
        KeyCode::Esc => {
            app.codeplug.edit = None;
            app.input = InputLine::default();
        }
        KeyCode::Enter => accept(app),
        KeyCode::Tab | KeyCode::BackTab => {
            app.codeplug.message = Some("Enter accepts the value, Esc drops it".into());
        }
        _ => {}
    }
}

/// Enter in the input line: the importer's setter on the cell; a refused value keeps the line open with its message.
fn accept(app: &mut App) {
    let (Some((t, row, col)), Some(ed)) = (app.codeplug.edit, app.editor.as_mut()) else {
        return;
    };
    match ed.set_cell(t, row, col, &app.input.text) {
        Ok(c) => {
            app.codeplug.edit = None;
            app.input = InputLine::default();
            if c == Changed::Yes {
                changed(app);
            }
        }
        Err(e) => app.codeplug.message = Some(e.text),
    }
}

fn question_key(app: &mut App, k: KeyEvent) {
    let yes = match k.code {
        KeyCode::Char('y') | KeyCode::Char('Y') => true,
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => false,
        _ => {
            app.codeplug.message = Some("y or n".into());
            return;
        }
    };
    let q = app.codeplug.question.take().expect("a question");
    if !yes {
        app.codeplug.message = Some("nothing changed".into());
        return;
    }
    let Some(ed) = app.editor.as_mut() else {
        return;
    };
    let removing = matches!(q, Question::Delete { .. });
    let r = match q {
        Question::Delete { table, row, .. } => ed.remove_row(table, row),
        Question::Renumber(t) => ed.renumber_table(t),
    };
    match r {
        Ok(()) => {
            // a removed record's form is gone: back to the list, not to the record that took its place
            if removing && app.codeplug.pane == Pane::Form {
                app.codeplug.pane = Pane::List;
            }
            changed(app);
        }
        Err(e) => app.codeplug.message = Some(e.to_string()),
    }
}

/// The current table and row, when a record is selected (the list or the form).
fn selected_record(app: &App) -> Option<(CsvTable, usize)> {
    let ed = app.editor.as_ref()?;
    let v = &app.codeplug;
    let t = v.table()?;
    (v.pane != Pane::Tables && v.row() < csv::rows(ed.cp(), t)).then(|| (t, v.row()))
}

fn add(app: &mut App) {
    let (Some(t), Some(ed)) = (app.codeplug.table(), app.editor.as_mut()) else {
        return;
    };
    let r = ed.add_row(t);
    show_new(app, r);
}

fn duplicate(app: &mut App) {
    let Some((t, row)) = selected_record(app) else {
        return;
    };
    let r = app
        .editor
        .as_mut()
        .expect("a record is selected")
        .duplicate_row(t, row);
    show_new(app, r);
}

/// A new record's form, or the reason there is none.
fn show_new(app: &mut App, r: Result<usize, impl std::fmt::Display>) {
    match r {
        Ok(row) => {
            let v = &mut app.codeplug;
            v.sel[v.item] = row;
            v.pane = Pane::Form;
            v.field = 0;
            changed(app);
        }
        Err(e) => app.codeplug.message = Some(e.to_string()),
    }
}

fn ask_delete(app: &mut App) {
    let Some((t, row)) = selected_record(app) else {
        return;
    };
    let cp = app.editor.as_ref().expect("a record is selected").cp();
    let name = csv::columns(t)
        .iter()
        .position(|h| *h == "Name")
        .map(|c| csv::cell(cp, t, row, c))
        .unwrap_or_default();
    let refs = csv::references(cp, t, row);
    let clears = if refs.is_empty() {
        "Nothing refers to it.".to_string()
    } else {
        let mut s = refs[..refs.len().min(REFS_SHOWN)].join(", ");
        if refs.len() > REFS_SHOWN {
            s.push_str(&format!(" and {} more", refs.len() - REFS_SHOWN));
        }
        format!("It clears: {s}.")
    };
    let text = format!("Delete {} \"{name}\"? {clears}", record_word(t));
    app.codeplug.question = Some(Question::Delete {
        table: t,
        row,
        text,
    });
}

// --- drawing ---

fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

fn selected_style(focused: bool) -> Style {
    if focused {
        Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else {
        bold()
    }
}

/// How many rows `p` takes at `width`.
fn height(p: &Paragraph, width: u16) -> u16 {
    p.line_count(width.max(1)).try_into().unwrap_or(u16::MAX)
}

fn wrapped(text: String) -> Paragraph<'static> {
    Paragraph::new(text).wrap(Wrap { trim: false })
}

/// The tab's status line: source, dirty marker, problem counts, keys missing, a failed draft save.
fn status_text(app: &App) -> String {
    let Some(ed) = &app.editor else {
        return "no codeplug".into();
    };
    let errors = ed
        .problems()
        .iter()
        .filter(|p| p.level == Level::Error)
        .count();
    let warnings = ed.problems().len() - errors;
    let mut f = vec![
        ed.source().describe(),
        if ed.dirty() { DIRTY } else { "unchanged" }.to_string(),
        format!("{errors} errors, {warnings} warnings"),
    ];
    if ed.keys_missing() {
        f.push("keys missing".into());
    }
    if let Some(e) = &app.codeplug.draft_error {
        f.push(e.clone());
    }
    f.join(" · ")
}

fn help_text(app: &App) -> &'static str {
    let v = &app.codeplug;
    if app.editor.is_none() {
        "Tab next tab   q quit"
    } else if v.editing() {
        "Enter accept   Esc cancel   Ctrl-U clear"
    } else if v.question.is_some() {
        "y yes   n no"
    } else {
        match (v.pane, ITEMS[v.item]) {
            (_, Item::Problems) => {
                "↑/↓ move   Enter go to the record   Esc back   u undo   Ctrl-R redo   Tab next tab   q quit"
            }
            (Pane::Form, _) => {
                "↑/↓ move   Enter edit   Esc list   a add   d duplicate   x/Del delete   R renumber   u undo   \
                 Ctrl-R redo   p problems"
            }
            _ => {
                "↑/↓ PgUp/PgDn move   Enter open   Esc back   a add   d duplicate   x/Del delete   R renumber   \
                 u undo   Ctrl-R redo   p problems   Tab next tab   q quit"
            }
        }
    }
}

pub fn draw(f: &mut Frame, area: Rect, app: &App) {
    let v = &app.codeplug;
    let w = area.width;
    let message = v.message.clone().map(|m| wrapped(m).style(bold()));
    let message_h = message.as_ref().map_or(0, |p| height(p, w));
    let prompt = if v.editing() {
        let header = v.edit.map_or("", |(t, _, c)| csv::columns(t)[c]);
        Some(
            wrapped(format!("> {}_", app.input.text))
                .block(Block::bordered().title(format!("{header}  (Enter accept, Esc cancel)"))),
        )
    } else {
        v.question.as_ref().map(|q| {
            wrapped(format!("{} (y/n)", q.text()))
                .style(bold())
                .block(Block::bordered().title("Question"))
        })
    };
    // a paragraph's line count includes its block's borders
    let prompt_h = prompt.as_ref().map_or(0, |p| height(p, w));
    let status = wrapped(status_text(app)).style(Style::new().add_modifier(Modifier::REVERSED));
    let status_h = height(&status, w);
    let help = wrapped(help_text(app).to_string());
    let help_h = height(&help, w);
    let [main, msg_a, prompt_a, status_a, help_a] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(message_h),
        Constraint::Length(prompt_h),
        Constraint::Length(status_h),
        Constraint::Length(help_h),
    ])
    .areas(area);
    if let Some(p) = message {
        f.render_widget(p, msg_a);
    }
    if let Some(p) = prompt {
        f.render_widget(p, prompt_a);
    }
    f.render_widget(status, status_a);
    f.render_widget(help, help_a);

    let Some(ed) = &app.editor else {
        f.render_widget(
            wrapped("No codeplug is open.".into()).block(Block::bordered().title("Codeplug")),
            main,
        );
        return;
    };
    let [left, right] =
        Layout::horizontal([Constraint::Length(LEFT_WIDTH), Constraint::Min(1)]).areas(main);
    left_pane(f, left, app);
    match ITEMS[v.item] {
        Item::Problems => problems(f, right, app),
        Item::Table(t) if v.pane == Pane::Form && v.row() < csv::rows(ed.cp(), t) => {
            form(f, right, app, t)
        }
        Item::Table(t) => records(f, right, app, t),
    }
}

fn left_pane(f: &mut Frame, area: Rect, app: &App) {
    let ed = app.editor.as_ref().expect("drawn with an editor");
    let v = &app.codeplug;
    let items: Vec<ListItem> = ITEMS
        .iter()
        .map(|i| {
            let (label, n) = match i {
                Item::Table(t) => (title(*t), csv::rows(ed.cp(), *t)),
                Item::Problems => ("Problems", ed.problems().len()),
            };
            ListItem::new(format!("{label:<15}{n:>4}"))
        })
        .collect();
    let mut state = ListState::default();
    state.select(Some(v.item));
    f.render_stateful_widget(
        List::new(items)
            .block(Block::bordered().title("Codeplug"))
            .highlight_symbol("> ")
            .highlight_style(selected_style(v.pane == Pane::Tables)),
        area,
        &mut state,
    );
}

/// The list's columns per table: (header shown, CSV column or `None` for the zone's member count, width).
fn list_columns(t: CsvTable) -> &'static [(&'static str, Option<&'static str>, u16)] {
    match t {
        CsvTable::Channels => &[
            ("No.", Some("Number"), 4),
            ("Name", Some("Name"), 16),
            ("Mode", Some("Mode"), 5),
            ("RX MHz", Some("RX Frequency (MHz)"), 9),
            ("TX MHz", Some("TX Frequency (MHz)"), 9),
            ("Power", Some("Power"), 8),
        ],
        CsvTable::Zones => &[
            ("Name", Some("Name"), 16),
            ("Members", None, 7),
            ("Channels", Some("Channels"), 60),
        ],
        CsvTable::Contacts => &[
            ("No.", Some("Number"), 4),
            ("Name", Some("Name"), 16),
            ("ID", Some("ID"), 9),
            ("Call", Some("Call Type"), 7),
            ("TS", Some("Timeslot"), 3),
        ],
        CsvTable::RxLists => &[
            ("No.", Some("Number"), 4),
            ("Name", Some("Name"), 16),
            ("Contacts", Some("Contacts"), 60),
        ],
        CsvTable::DtmfContacts => &[
            ("No.", Some("Number"), 4),
            ("Name", Some("Name"), 16),
            ("Code", Some("Code"), 16),
        ],
        CsvTable::Aprs => &[
            ("No.", Some("Number"), 4),
            ("Name", Some("Name"), 8),
            ("SSID", Some("SSID"), 4),
            ("TX MHz", Some("TX Frequency (MHz)"), 9),
            ("Comment", Some("Comment"), 40),
        ],
    }
}

fn records(f: &mut Frame, area: Rect, app: &App, t: CsvTable) {
    let ed = app.editor.as_ref().expect("drawn with an editor");
    let cp = ed.cp();
    let v = &app.codeplug;
    let cols = list_columns(t);
    let index = |h: &str| csv::columns(t).iter().position(|c| *c == h);
    let rows: Vec<Row> = (0..csv::rows(cp, t))
        .map(|r| {
            Row::new(cols.iter().map(|(_, c, _)| match c {
                Some(h) => index(h).map(|i| csv::cell(cp, t, r, i)).unwrap_or_default(),
                None => {
                    let members = index("Channels").map(|i| csv::cell(cp, t, r, i));
                    let n = members.map_or(0, |m| m.split('|').filter(|s| !s.is_empty()).count());
                    n.to_string()
                }
            }))
        })
        .collect();
    let empty = rows.is_empty();
    let header = Row::new(cols.iter().map(|(h, _, _)| *h)).style(bold());
    // the last column takes what is left (and is cut first)
    let widths: Vec<Constraint> = cols
        .iter()
        .enumerate()
        .map(|(i, (_, _, w))| {
            if i + 1 == cols.len() {
                Constraint::Fill(1)
            } else {
                Constraint::Length(*w)
            }
        })
        .collect();
    let mut state = TableState::default();
    if !empty {
        state.select(Some(v.row()));
    }
    let hint = if v.pane == Pane::List {
        "Enter opens"
    } else {
        "Enter to pick"
    };
    let block_title = format!("{} ({})  {hint}", title(t), csv::rows(cp, t));
    let table = Table::new(rows, widths)
        .header(header)
        .block(Block::bordered().title(block_title))
        .highlight_symbol("> ")
        .row_highlight_style(selected_style(v.pane == Pane::List));
    f.render_stateful_widget(table, area, &mut state);
    if empty {
        let inner = Block::bordered().inner(area);
        if inner.height > 1 {
            let [_, line] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
            f.render_widget(Paragraph::new("  none: a adds one"), line);
        }
    }
}

fn form(f: &mut Frame, area: Rect, app: &App, t: CsvTable) {
    let ed = app.editor.as_ref().expect("drawn with an editor");
    let cp = ed.cp();
    let v = &app.codeplug;
    let row = v.row();
    let heads = csv::columns(t);
    let pad = heads.iter().map(|h| h.chars().count()).max().unwrap_or(0);
    let lock_of = |c: usize| {
        if csv::is_read_only(t, c) {
            Some("R renumbers the table".to_string())
        } else {
            csv::is_locked(cp, t, row, c)
        }
    };
    let items: Vec<ListItem> = heads
        .iter()
        .enumerate()
        .map(|(c, h)| {
            let mut s = format!("{h:>pad$}: {}", csv::cell(cp, t, row, c));
            if lock_of(c).is_some() {
                s.push_str("  (locked)");
            }
            ListItem::new(s)
        })
        .collect();
    let why = lock_of(v.field).map(|w| wrapped(format!("locked: {w}")).style(bold()));
    let inner_w = area.width.saturating_sub(2);
    let why_h = why.as_ref().map_or(0, |p| height(p, inner_w));
    let name = heads
        .iter()
        .position(|h| *h == "Name")
        .map(|c| csv::cell(cp, t, row, c))
        .unwrap_or_default();
    // a record's number, or a zone's place in its table
    let no = heads
        .iter()
        .position(|h| *h == "Number")
        .map_or_else(|| (row + 1).to_string(), |c| csv::cell(cp, t, row, c));
    let block = Block::bordered().title(format!(
        "{} {no} \"{name}\"  Esc back to the list",
        record_word(t)
    ));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [list_a, why_a] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(why_h)]).areas(inner);
    let mut state = ListState::default();
    state.select(Some(v.field));
    f.render_stateful_widget(
        List::new(items)
            .highlight_symbol("> ")
            .highlight_style(selected_style(true)),
        list_a,
        &mut state,
    );
    if let Some(p) = why {
        f.render_widget(p, why_a);
    }
}

fn problems(f: &mut Frame, area: Rect, app: &App) {
    let ed = app.editor.as_ref().expect("drawn with an editor");
    let v = &app.codeplug;
    let ps = ed.problems();
    let errors = ps.iter().filter(|p| p.level == Level::Error).count();
    let items: Vec<ListItem> = ps
        .iter()
        .map(|p| {
            let level = match p.level {
                Level::Error => "error",
                Level::Warning => "warn ",
            };
            let item = p.item.map(|n| format!(" {n}")).unwrap_or_default();
            ListItem::new(Line::from(format!(
                "{level} {}{item}: {}",
                table_label(p.table),
                p.message()
            )))
        })
        .collect();
    let mut state = ListState::default();
    if !ps.is_empty() {
        state.select(Some(v.row()));
    }
    let block = Block::bordered().title(format!(
        "Problems ({errors} errors, {} warnings)  Enter goes to the record",
        ps.len() - errors
    ));
    let Some(p) = ps.get(v.row()) else {
        f.render_widget(wrapped("No problems.".into()).block(block), area);
        return;
    };
    let inner = block.inner(area);
    f.render_widget(block, area);
    // the selected problem's whole message, which the list cuts to the width
    let detail = wrapped(p.message()).style(bold());
    let detail_h = height(&detail, inner.width).min(inner.height / 2);
    let [list_a, detail_a] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(detail_h)]).areas(inner);
    f.render_stateful_widget(
        List::new(items)
            .highlight_symbol("> ")
            .highlight_style(selected_style(v.pane == Pane::List)),
        list_a,
        &mut state,
    );
    f.render_widget(detail, detail_a);
}
