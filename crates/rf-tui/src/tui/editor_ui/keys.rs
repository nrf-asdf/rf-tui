//! The Codeplug tab's keys: moving, opening and editing records, the y/n questions, undo/redo and Problems; open,
//! save and write ([`files`]).

use dm32_codeplug::Family;
use dm32_codeplug::csv::{self, Changed, CsvTable};
use dm32_codeplug::validate::table_label;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::{
    ITEMS, Item, LATER_STAGE, MemberPicker, Pane, PickerView, Question, Side, Typing, changed,
    column_for, csv_table, files, members_column, record_word,
};
use crate::app::{Action, App, InputLine, action_for, action_for_app, update};

/// Rows PgUp / PgDn move.
const PAGE: usize = 10;
/// References a delete question names before "and N more".
const REFS_SHOWN: usize = 6;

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
    // the picker's keys come before the tab's own: Tab, q and o mean picker things while it is open
    if app.codeplug.picker.is_some() {
        picker_key(app, k, ctrl);
        return;
    }
    if app.codeplug.editing() {
        edit_key(app, k, ctrl);
        return;
    }
    if app.codeplug.question.is_some() {
        question_key(app, k);
        return;
    }
    if app.codeplug.write.is_some() {
        write_form_key(app, k, ctrl);
        return;
    }
    if matches!(k.code, KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('q')) && !ctrl {
        if let Some(a) = action_for(k) {
            delegate(app, a);
        }
        return;
    }
    if k.code == KeyCode::Char('o') && !ctrl {
        files::open(app, files::OpenFrom::Radio);
        return;
    }
    if k.code == KeyCode::Char('f') && !ctrl {
        files::open(app, files::OpenFrom::File);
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
        KeyCode::Char('e') if app.codeplug.pane == Pane::Form => edit_as_text(app),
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
        KeyCode::Char('s') => files::save(app),
        KeyCode::Char('w') => files::write(app),
        _ => {}
    }
}

/// The write's options: `k` and `r` toggle them, Enter runs, Esc drops the write.
fn write_form_key(app: &mut App, k: KeyEvent, ctrl: bool) {
    let Some(form) = app.codeplug.write.as_mut() else {
        return;
    };
    match k.code {
        _ if ctrl => {}
        KeyCode::Char('k') => form.keep_identity = !form.keep_identity,
        KeyCode::Char('r') => form.replace_keys = !form.replace_keys,
        KeyCode::Enter => files::run_write(app),
        KeyCode::Esc => {
            app.codeplug.write = None;
            app.codeplug.message = Some("not written".into());
        }
        _ => app.codeplug.message = Some("k, r, Enter or Esc".into()),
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
            let n = v
                .table()
                .map_or(0, |t| csv::columns(t, ed.cp().family()).len());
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
            if members_column(t, ed.cp().family()) == Some(v.field) {
                open_picker(app);
            } else {
                edit_as_text(app);
            }
        }
        (Pane::Form, Item::Problems) => {}
    }
}

/// Opens the focused field in the input line, its value pre-filled (Enter on most fields, `e` on any); a read-only
/// or locked field says why instead.
fn edit_as_text(app: &mut App) {
    let Some(ed) = &app.editor else { return };
    let v = &mut app.codeplug;
    let (Some(t), Pane::Form) = (v.table(), v.pane) else {
        return;
    };
    let (row, col) = (v.row(), v.field);
    if let Some(why) = refusal(app, t, row, col) {
        app.codeplug.message = Some(why);
        return;
    }
    app.input = InputLine {
        open: true,
        text: csv::cell(ed.cp(), t, row, col),
    };
    app.codeplug.edit = Some(Typing::Cell(t, row, col));
}

/// Why cell `col` of `t`'s record `row` cannot be changed, if it cannot.
fn refusal(app: &App, t: CsvTable, row: usize, col: usize) -> Option<String> {
    let cp = app.editor.as_ref()?.cp();
    if csv::is_read_only(t, col, cp.family()) {
        Some(format!(
            "{} cannot be typed; R renumbers the table.",
            csv::columns(t, cp.family())[col]
        ))
    } else {
        csv::is_locked(cp, t, row, col)
    }
}

/// Enter on a zone's or RX list's members field: the member picker on that record.
fn open_picker(app: &mut App) {
    let Some(ed) = &app.editor else { return };
    let v = &app.codeplug;
    let (Some(t), row, col) = (v.table(), v.row(), v.field) else {
        return;
    };
    if let Some(why) = refusal(app, t, row, col) {
        app.codeplug.message = Some(why);
        return;
    }
    let picker = MemberPicker::open(ed.cp(), t, row);
    app.codeplug.picker = Some(PickerView {
        table: t,
        row,
        picker,
        filtering: false,
    });
}

/// A key while the picker is open: `/` filters, Tab switches side, the arrows move, Space adds (left) or removes
/// (right), `[` / `]` move the chosen member, Enter saves (one undo step), Esc cancels. Every other key is the
/// picker's too: none reaches the tab.
fn picker_key(app: &mut App, k: KeyEvent, ctrl: bool) {
    let Some(pv) = app.codeplug.picker.as_mut() else {
        return;
    };
    if ctrl {
        return;
    }
    let p = &mut pv.picker;
    if pv.filtering {
        match k.code {
            KeyCode::Char(c) if !c.is_control() => {
                let f = format!("{}{c}", p.filter());
                p.set_filter(&f);
            }
            KeyCode::Backspace => {
                let mut f = p.filter().to_string();
                f.pop();
                p.set_filter(&f);
            }
            KeyCode::Enter => pv.filtering = false,
            KeyCode::Esc => {
                p.set_filter("");
                pv.filtering = false;
            }
            _ => {}
        }
        return;
    }
    match k.code {
        KeyCode::Tab | KeyCode::BackTab => p.toggle_side(),
        KeyCode::Char('/') => {
            if p.side() == Side::Chosen {
                p.toggle_side();
            }
            pv.filtering = true;
        }
        KeyCode::Up | KeyCode::Char('k') => p.move_cursor(-1),
        KeyCode::Down | KeyCode::Char('j') => p.move_cursor(1),
        KeyCode::PageUp => p.move_cursor(-(PAGE as isize)),
        KeyCode::PageDown => p.move_cursor(PAGE as isize),
        KeyCode::Char(' ') => match p.side() {
            Side::Available => {
                if let Err(e) = p.add() {
                    app.codeplug.message = Some(e);
                }
            }
            Side::Chosen => p.remove(),
        },
        KeyCode::Char('[') | KeyCode::Char(']') if p.side() == Side::Available => {
            app.codeplug.message = Some("[ and ] move a chosen member: Tab to the right".into());
        }
        KeyCode::Char('[') => p.move_up(),
        KeyCode::Char(']') => p.move_down(),
        KeyCode::Enter => save_picker(app),
        KeyCode::Esc => {
            app.codeplug.picker = None;
            app.codeplug.message = Some("members unchanged".into());
        }
        _ => {}
    }
}

/// Enter in the picker: its members through `Editor::set_members` (one undo step; none when nothing changed), then
/// the Problems list and the draft as after any edit. A refusal keeps the picker open with its message.
fn save_picker(app: &mut App) {
    let (Some(pv), Some(ed)) = (app.codeplug.picker.as_ref(), app.editor.as_mut()) else {
        return;
    };
    let rev = ed.revision();
    match ed.set_members(pv.table, pv.row, pv.picker.result()) {
        Ok(()) => {
            let moved = ed.revision() != rev;
            app.codeplug.picker = None;
            if moved {
                app.codeplug.message = Some("members saved".into());
                changed(app);
            } else {
                app.codeplug.message = Some("members unchanged".into());
            }
        }
        Err(e) => app.codeplug.message = Some(e.to_string()),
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
            v.field = column_for(t, p.field.as_deref(), ed.cp().family());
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
        KeyCode::Enter => match app.codeplug.edit {
            Some(Typing::Cell(..)) => accept(app),
            Some(Typing::Save) => files::save_entered(app),
            None => {}
        },
        KeyCode::Tab | KeyCode::BackTab => {
            app.codeplug.message = Some("Enter accepts the value, Esc drops it".into());
        }
        _ => {}
    }
}

/// Enter in the input line: the importer's setter on the cell; a refused value keeps the line open with its message.
fn accept(app: &mut App) {
    let (Some(Typing::Cell(t, row, col)), Some(ed)) =
        (app.codeplug.edit.clone(), app.editor.as_mut())
    else {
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
    if let Some(Question::OpenFamily { source, .. }) = &app.codeplug.question {
        let family = match k.code {
            KeyCode::Char('f') | KeyCode::Char('F') => Family::Fork,
            KeyCode::Char('u') | KeyCode::Char('U') => Family::Upstream,
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                let what = source.describe();
                app.codeplug.question = None;
                app.codeplug.message =
                    Some(format!("{what} not opened; the codeplug is unchanged"));
                return;
            }
            _ => {
                app.codeplug.message = Some("f (fork), u (upstream), or n".into());
                return;
            }
        };
        let source = source.clone();
        app.codeplug.question = None;
        return files::open_family_answered(app, source, family);
    }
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
        app.codeplug.message = Some(
            match q {
                Question::RestoreDraft(_) => {
                    "the draft is left on disk; your next edit replaces it"
                }
                Question::Quit => "not quitting",
                _ => "nothing changed",
            }
            .into(),
        );
        return;
    }
    let edit = match q {
        Question::OpenDirty(from) => return files::open_from(app, from),
        Question::SaveOtherErrors(_) => return files::save_prompt(app),
        Question::Overwrite(p) => return files::save_to(app, &p, true),
        Question::Quit => {
            app.quit = true;
            return;
        }
        Question::RestoreDraft(_) => return files::restore_draft(app),
        // answered above, with its own keys
        Question::OpenFamily { .. } => return,
        q @ (Question::Delete { .. } | Question::Renumber(_)) => q,
    };
    let Some(ed) = app.editor.as_mut() else {
        return;
    };
    let removing = matches!(edit, Question::Delete { .. });
    let r = match edit {
        Question::Delete { table, row, .. } => ed.remove_row(table, row),
        Question::Renumber(t) => ed.renumber_table(t),
        _ => unreachable!("the other questions returned above"),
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
    let name = csv::columns(t, cp.family())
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
