//! The Settings tab: the settings file's five settings (`crate::settings`), each changed with Enter and saved at once.
//! A two-value setting flips; the preferred port is chosen from the ports found; the picker's folder and the
//! countries are typed. A line the file holds but can't use is shown under them until a change rewrites it.

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};

use crate::app::App;
use crate::settings::{Key, PickerStart, Times};

/// What the first entry of the port list means: no preferred port.
const SEARCH: &str = "(search every time)";

#[derive(Debug, Default)]
pub struct SettingsView {
    /// The row chosen, in [`Key::ALL`]'s order.
    pub selected: usize,
    pub edit: Option<Edit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// The chosen row's value being typed.
    Text(String),
    /// The preferred port being chosen: `""` (search every time) first, then the ports found.
    Ports { list: Vec<String>, selected: usize },
}

fn label(k: Key) -> &'static str {
    match k {
        Key::Times => "Times",
        Key::SlowCable => "Slow cable mode",
        Key::Port => "Preferred radio port",
        Key::PickerStart => "File picker starts in",
        Key::Countries => "ID database countries",
    }
}

/// A setting's value as the tab shows it.
fn shown(app: &App, k: Key) -> String {
    let s = &app.settings;
    match k {
        Key::Times => match s.times {
            Times::Local => "Local".into(),
            Times::Utc => "UTC".into(),
        },
        Key::SlowCable => if s.slow_cable { "On" } else { "Off" }.into(),
        Key::Port => s.port.clone().unwrap_or_else(|| SEARCH.into()),
        Key::PickerStart => match &s.picker_start {
            PickerStart::Last => "last folder used".into(),
            PickerStart::Folder(p) => p.display().to_string(),
        },
        Key::Countries if s.countries.is_empty() => "(all)".into(),
        Key::Countries => s.countries.join(", "),
    }
}

/// What a typed value means, said under the field.
fn typing_hint(k: Key) -> &'static str {
    match k {
        Key::PickerStart => "a folder, or empty for the last folder used",
        Key::Countries => "names as the ID database spells them, commas between; empty for all",
        _ => "",
    }
}

/// A key on the Settings tab: `true` when the tab used it (every key does while a value is typed or a port chosen,
/// but Ctrl-C); `false` sends it on to the app's keys (Tab, q, ...).
pub fn key(app: &mut App, key: KeyEvent) -> bool {
    if key.kind != KeyEventKind::Press {
        return false;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return false;
    }
    let row = Key::ALL[app.settings_view.selected.min(Key::ALL.len() - 1)];
    match app.settings_view.edit.take() {
        Some(Edit::Text(mut text)) => {
            match key.code {
                KeyCode::Enter => {
                    commit(app, row, &text);
                    return true;
                }
                KeyCode::Esc => return true,
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => text.push(c),
                _ => {}
            }
            app.settings_view.edit = Some(Edit::Text(text));
            true
        }
        Some(Edit::Ports { list, mut selected }) => {
            match key.code {
                KeyCode::Enter => {
                    commit(app, Key::Port, &list[selected]);
                    return true;
                }
                KeyCode::Esc => return true,
                KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    selected = (selected + 1).min(list.len() - 1);
                }
                _ => {}
            }
            app.settings_view.edit = Some(Edit::Ports { list, selected });
            true
        }
        None => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                app.settings_view.selected = app.settings_view.selected.saturating_sub(1);
                true
            }
            KeyCode::Down | KeyCode::Char('j') => {
                app.settings_view.selected =
                    (app.settings_view.selected + 1).min(Key::ALL.len() - 1);
                true
            }
            KeyCode::Enter => {
                change(app, row);
                true
            }
            _ => false,
        },
    }
}

/// A paste while a value is typed: its first line, typed. `false` when nothing is being typed.
pub fn paste(app: &mut App, text: &str) -> bool {
    let Some(Edit::Text(t)) = app.settings_view.edit.as_mut() else {
        return false;
    };
    let first = text.split(['\n', '\r']).next().unwrap_or("");
    t.extend(first.chars().filter(|c| !c.is_control()));
    true
}

/// Enter on a row: a two-value setting flips and is saved; the others open their field or list.
fn change(app: &mut App, row: Key) {
    match row {
        Key::Times => {
            let to = match app.settings.times {
                Times::Local => "utc",
                Times::Utc => "local",
            };
            commit(app, row, to);
        }
        Key::SlowCable => {
            let to = if app.settings.slow_cable { "off" } else { "on" };
            commit(app, row, to);
        }
        Key::Port => {
            let mut list = vec![String::new()];
            list.extend((app.port_source)().into_iter().map(|p| p.path));
            // the port set stays choosable while it is unplugged
            if let Some(p) = &app.settings.port
                && !list.contains(p)
            {
                list.push(p.clone());
            }
            let current = app.settings.port.clone().unwrap_or_default();
            let selected = list.iter().position(|p| *p == current).unwrap_or(0);
            app.settings_view.edit = Some(Edit::Ports { list, selected });
        }
        Key::PickerStart | Key::Countries => {
            app.settings_view.edit = Some(Edit::Text(app.settings.value_text(row)));
        }
    }
}

/// `row` set to `value`, saved, and its effect on the screen made. A value the setting can't take, or a file that
/// can't be written, is said on the status line (the value stays in use for this run when only the save failed).
fn commit(app: &mut App, row: Key, value: &str) {
    if let Err(why) = app.settings.set(row, value) {
        app.message = Some(format!("{}: {why}", label(row)));
        return;
    }
    let Some(dir) = app.settings_dir() else {
        app.message = Some("settings not saved: no home directory".into());
        return apply(app, row);
    };
    // the file as it is now (it may have been edited by hand since the start), changed in that one line
    let mut fresh = crate::settings::load(&dir);
    if fresh.unreadable() {
        app.message = Some(format!(
            "{} can't be read, so it was not overwritten: the change holds until rf-tui quits",
            crate::settings::FILE
        ));
        return apply(app, row);
    }
    fresh
        .set(row, value)
        .expect("the same value was just accepted");
    match fresh.save(&dir) {
        Ok(()) => app.message = None,
        Err(e) => app.message = Some(format!("settings not saved: {e}")),
    }
    app.settings = fresh;
    apply(app, row);
}

/// What a change to `row` does on the screen now.
fn apply(app: &mut App, row: Key) {
    match row {
        Key::Times => crate::tui::local_time::set_utc(app.settings.times == Times::Utc),
        Key::SlowCable => {
            app.flasher.forms.backup.slow_cable = app.settings.slow_cable;
            app.flasher.forms.recover.slow_cable = app.settings.slow_cable;
        }
        Key::Port => app.apply_settings_port(),
        Key::PickerStart | Key::Countries => {}
    }
}

/// `path` with the home directory shown as `~`.
fn tilde(path: &std::path::Path) -> String {
    match std::env::home_dir() {
        Some(h) if path.starts_with(&h) => {
            format!("~/{}", path.strip_prefix(&h).unwrap_or(path).display())
        }
        _ => path.display().to_string(),
    }
}

pub fn draw(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::bordered().title("Settings");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [body, foot] = Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).areas(inner);
    let view = &app.settings_view;
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let mut lines = Vec::new();
    for (i, k) in Key::ALL.into_iter().enumerate() {
        let here = i == view.selected;
        let value = match (&view.edit, here) {
            (Some(Edit::Text(t)), true) => format!("{t}▏"),
            _ => shown(app, k),
        };
        let row = format!("{} {:<23} {value}", if here { ">" } else { " " }, label(k));
        lines.push(if here {
            Line::styled(row, Style::new().add_modifier(Modifier::REVERSED))
        } else {
            Line::from(row)
        });
    }
    lines.push(Line::from(""));
    let row = Key::ALL[view.selected.min(Key::ALL.len() - 1)];
    match &view.edit {
        Some(Edit::Text(_)) => {
            lines.push(Line::from(format!("  {}", typing_hint(row))));
            lines.push(Line::from("  Enter saves   Esc leaves it as it was"));
        }
        Some(Edit::Ports { list, selected }) => {
            lines.push(Line::styled(
                "  The radio search tries this port first:",
                bold,
            ));
            for (i, p) in list.iter().enumerate() {
                let name = if p.is_empty() { SEARCH } else { p.as_str() };
                let text = format!("  {} {name}", if i == *selected { ">" } else { " " });
                lines.push(if i == *selected {
                    Line::styled(text, Style::new().add_modifier(Modifier::REVERSED))
                } else {
                    Line::from(text)
                });
            }
        }
        None => {
            for w in &app.settings.warnings {
                lines.push(Line::from(vec![
                    Span::styled("  ", Style::new()),
                    Span::raw(w.to_string()),
                ]));
            }
        }
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), body);
    let file = app
        .settings_dir()
        .map(|d| tilde(&d.join(crate::settings::FILE)))
        .unwrap_or_else(|| "nowhere (no home directory)".into());
    // the path on a line of its own, cut from the left when it is too long: its end (the file) stays in sight
    let width = usize::from(foot.width);
    let n = file.chars().count();
    let file = if n > width {
        let tail: String = file.chars().skip(n + 1 - width).collect();
        format!("…{tail}")
    } else {
        file
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::from("↑↓ choose   Enter change   saved in"),
            Line::from(file),
        ]),
        foot,
    );
}
