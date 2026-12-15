//! The Codeplug tab's drawing: the left pane, the table list, the record form, Problems, and the lines below.

use dm32_codeplug::Family;
use dm32_codeplug::csv::{self, CsvTable};
use dm32_codeplug::validate::{Level, table_label};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{
    Block, Borders, Clear, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap,
};

use super::{
    DIRTY, ITEMS, Item, LEFT_WIDTH, Pane, PickerView, Question, Side, Typing, WriteForm,
    members_column, record_word, title,
};
use crate::app::App;
use crate::codeplug_cmd::family_title;
use crate::compat::{codeplug_family, radio_family};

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

/// The tab's status line: source, the family the codeplug is read as, dirty marker, problem counts, keys missing, a
/// failed draft save.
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
        format!("{} codeplug", ed.cp().family().name()),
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
    if let Some(pv) = &v.picker {
        if pv.filtering {
            "type to filter   Backspace delete   Enter keep the filter   Esc clear it"
        } else {
            "Tab side   / filter   ↑/↓ j/k PgUp/PgDn move   Space add/remove   [ ] move   Enter save   Esc cancel"
        }
    } else if v.editing() {
        "Enter accept   Esc cancel   Ctrl-U clear"
    } else if matches!(v.question, Some(Question::OpenFamily { .. })) {
        "f fork   u upstream   n/Esc open nothing"
    } else if v.question.is_some() {
        "y yes   n no"
    } else if v.write.is_some() {
        "k keep identity   r replace keys   Enter run   Esc cancel"
    } else if app.editor.is_none() {
        "o open radio (or a file)   f open a file   Tab next tab   q quit"
    } else {
        match (v.pane, ITEMS[v.item]) {
            (_, Item::Problems) => {
                "↑/↓ move   Enter go to the record   Esc back   u undo   Ctrl-R redo   o open radio (or a file)   f open a file   s save   w write   \
                 Tab next tab   q quit"
            }
            (Pane::Form, Item::Table(t)) if members_column(t, family(app)) == Some(v.field) => {
                "↑/↓ move   Enter pick members   e edit as text   Esc list   a add   d duplicate   x/Del delete   \
                 R renumber   u undo   Ctrl-R redo   p problems   o open radio (or a file)   f open a file   s save   w write"
            }
            (Pane::Form, _) => {
                "↑/↓ move   Enter edit   Esc list   a add   d duplicate   x/Del delete   R renumber   u undo   \
                 Ctrl-R redo   p problems   o open radio (or a file)   f open a file   s save   w write"
            }
            _ => {
                "↑/↓ PgUp/PgDn move   Enter open   Esc back   a add   d duplicate   x/Del delete   R renumber   \
                 u undo   Ctrl-R redo   p problems   o open radio (or a file)   f open a file   s save   w write   Tab next tab   q quit"
            }
        }
    }
}

/// The write's options before Run; `cross`: the line saying the codeplug is the other family's, when it is.
fn write_form_text(f: &WriteForm, cross: Option<String>) -> String {
    let mark = |on: bool| if on { "[x]" } else { "[ ]" };
    let mut text = format!(
        "{} k  keep the radio's own name, DMR ID and boot text (--keep-identity)\n\
         {} r  allow deleting or replacing traffic keys the radio holds (--replace-keys)\n\
         Enter runs codeplug write: a fresh backup, the plan, then you type `write N`. Esc cancels.",
        mark(f.keep_identity),
        mark(f.replace_keys)
    );
    if let Some(c) = cross {
        text.push('\n');
        text.push_str(&c);
    }
    text
}

/// When the open codeplug is the other family's than the connected radio's: the write runs the migration check first.
fn cross_line(app: &App) -> Option<String> {
    let ed = app.editor.as_ref()?;
    let radio = codeplug_family(app.firmware.as_ref().and_then(radio_family))?;
    (ed.cp().family() != radio).then(|| {
        format!(
            "This is {}'s codeplug and the radio runs {}: the write lists what reads differently, and channels that \
             would transmit in the clear (class (a)) ask you to type `clear N` first.",
            family_title(ed.cp().family()),
            family_title(radio)
        )
    })
}

pub fn draw(f: &mut Frame, area: Rect, app: &App) {
    let v = &app.codeplug;
    let w = area.width;
    let message = v.message.clone().map(|m| wrapped(m).style(bold()));
    let message_h = message.as_ref().map_or(0, |p| height(p, w));
    let prompt = if let Some(typing) = &v.edit {
        let title = match typing {
            Typing::Cell(t, _, c) => {
                format!(
                    "{}  (Enter accept, Esc cancel)",
                    csv::columns(*t, family(app))[*c]
                )
            }
            Typing::Save => "Save the image to  (Enter save, Esc cancel)".into(),
        };
        Some(wrapped(format!("> {}_", app.input.text)).block(Block::bordered().title(title)))
    } else if let Some(q) = &v.question {
        let yn = if matches!(q, Question::OpenFamily { .. }) {
            ""
        } else {
            " (y/n)"
        };
        Some(
            wrapped(format!("{}{yn}", q.text(v.draft_error.as_deref())))
                .style(bold())
                .block(Block::bordered().title("Question")),
        )
    } else {
        v.write.as_ref().map(|f| {
            wrapped(write_form_text(f, cross_line(app)))
                .block(Block::bordered().title("Write to the radio"))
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
            wrapped("No codeplug is open. o opens the radio's (or a file), f a file.".into())
                .block(Block::bordered().title("Codeplug")),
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
    if let Some(pv) = &v.picker {
        picker(f, main, app, pv);
    }
}

/// The member picker, over the tables and the record (spec §5.2): the pool still available on the left, the chosen
/// members in order on the right.
fn picker(f: &mut Frame, area: Rect, app: &App, pv: &PickerView) {
    let ed = app.editor.as_ref().expect("drawn with an editor");
    let cp = ed.cp();
    let t = pv.table;
    let p = &pv.picker;
    let name = csv::columns(t, cp.family())
        .iter()
        .position(|h| *h == "Name")
        .filter(|_| pv.row < csv::rows(cp, t))
        .map(|c| csv::cell(cp, t, pv.row, c))
        .unwrap_or_default();
    let (what, holder) = if t == CsvTable::RxLists {
        ("RX list", "In the list")
    } else {
        ("Zone", "In the zone")
    };
    let block = Block::bordered().title(format!(
        "{what} \"{name}\" members (Tab side, / filter, Space add/remove, [ ] move, Enter save, Esc cancel)"
    ));
    let inner = block.inner(area);
    f.render_widget(Clear, area);
    f.render_widget(block, area);
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(inner);
    let mut left_title = "Available".to_string();
    if !p.filter().is_empty() || pv.filtering {
        let cursor = if pv.filtering { "_" } else { "" };
        left_title.push_str(&format!(" (filter: {}{cursor})", p.filter()));
    }
    let (n, max) = p.count();
    let columns = [
        (
            left,
            Side::Available,
            left_title,
            p.available()
                .into_iter()
                .map(|(_, l)| l)
                .collect::<Vec<_>>(),
            Borders::RIGHT,
        ),
        (
            right,
            Side::Chosen,
            format!("{holder}  {n}/{max}"),
            p.chosen(),
            Borders::NONE,
        ),
    ];
    for (a, side, head, labels, borders) in columns {
        let empty = labels.is_empty();
        let mut state = ListState::default();
        if !empty {
            state.select(Some(p.cursor(side)));
        }
        let focused = p.side() == side && !pv.filtering;
        let list = List::new(labels.into_iter().map(ListItem::new).collect::<Vec<_>>())
            .block(
                Block::new()
                    .borders(borders)
                    .title(Line::from(head).style(bold())),
            )
            .highlight_symbol("> ")
            .highlight_style(selected_style(focused));
        f.render_stateful_widget(list, a, &mut state);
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

/// The channel list's Kind column: not a CSV column; the channel's kind from its tag (`ChannelEntry::kind_label`).
const KIND: &str = "\0kind";

/// The family of the open editor (the fork's with none open, as before).
fn family(app: &App) -> Family {
    app.editor
        .as_ref()
        .map_or(Family::Fork, |e| e.cp().family())
}

/// The list's columns per table: (header shown, CSV column, [`KIND`], or `None` for the zone's member count, width).
fn list_columns(t: CsvTable) -> &'static [(&'static str, Option<&'static str>, u16)] {
    match t {
        CsvTable::Channels => &[
            ("No.", Some("Number"), 4),
            ("Name", Some("Name"), 16),
            ("Mode", Some("Mode"), 5),
            ("Kind", Some(KIND), 6),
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
    let index = |h: &str| csv::columns(t, cp.family()).iter().position(|c| *c == h);
    let rows: Vec<Row> = (0..csv::rows(cp, t))
        .map(|r| {
            Row::new(cols.iter().map(|(_, c, _)| match c {
                // the channel's kind: read-only, from its tag (no CSV column carries it on upstream)
                Some(h) if *h == KIND => cp.channels()[r].kind_label(),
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
    let heads = csv::columns(t, cp.family());
    let pad = heads.iter().map(|h| h.chars().count()).max().unwrap_or(0);
    let lock_of = |c: usize| {
        if csv::is_read_only(t, c, cp.family()) {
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
