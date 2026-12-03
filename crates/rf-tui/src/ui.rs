//! Rendering: every screen plus the always-present status bar.

use dm32_proto::identify::{Firmware, Link};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Tabs, Wrap};

use crate::app::{App, Screen, Tab};
use crate::compat::{Access, describe, known_gits};
use crate::gates::flash::default_data_dir;

/// The smallest terminal the layout is drawn for.
pub const MIN_WIDTH: u16 = 80;
pub const MIN_HEIGHT: u16 = 24;

pub fn render(app: &App, frame: &mut Frame) {
    let area = frame.area();
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        frame.render_widget(
            Paragraph::new(format!(
                "make the window bigger (needs {MIN_WIDTH}x{MIN_HEIGHT})"
            ))
            .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }
    let [tabs, body, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let selected = Tab::ALL.iter().position(|t| *t == app.tab).unwrap_or(0);
    frame.render_widget(
        Tabs::new(Tab::ALL.iter().map(|t| t.title()))
            .select(selected)
            .highlight_style(Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)),
        tabs,
    );
    match app.tab {
        Tab::Flasher => flasher(app, frame, body),
        Tab::Radio => radio(app, frame, body),
        Tab::About => about(frame, body),
    }
    frame.render_widget(
        Paragraph::new(match &app.message {
            Some(m) => format!(" {m}"),
            None => status_text(app),
        })
        .style(Style::new().add_modifier(Modifier::REVERSED)),
        status,
    );
}

fn radio(app: &App, frame: &mut Frame, body: Rect) {
    match &app.screen {
        Screen::PortPicker => picker(app, frame, body),
        Screen::Identifying => {
            let port = app.port.as_deref().unwrap_or("");
            frame.render_widget(
                Paragraph::new(format!("Identifying…\n\n{port}\n\nq: quit"))
                    .block(Block::bordered().title("rf-tui")),
                body,
            );
        }
        Screen::Identity => identity(app, frame, body),
        Screen::Error(msg) => frame.render_widget(
            Paragraph::new(format!("{msg}\n\nEsc: back   q: quit"))
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title("Error")),
            body,
        ),
    }
}

/// Placeholder until the step forms: the log (its tail) and, while a question is open, the input line.
fn flasher(app: &App, frame: &mut Frame, body: Rect) {
    let input_h = if app.input.open { 3 } else { 0 };
    let [log, input] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(input_h)]).areas(body);
    let rows = log.height.saturating_sub(2) as usize;
    let lines: Vec<Line> = if app.log.is_empty() {
        vec![Line::from("no operation has run yet")]
    } else {
        let from = app.log.len().saturating_sub(rows);
        app.log[from..]
            .iter()
            .map(|l| {
                if l.err {
                    Line::styled(l.text.clone(), Style::new().add_modifier(Modifier::BOLD))
                } else {
                    Line::from(l.text.clone())
                }
            })
            .collect()
    };
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title("Flasher")),
        log,
    );
    if app.input.open {
        frame.render_widget(
            Paragraph::new(format!("> {}_", app.input.text))
                .block(Block::bordered().title("Enter: answer   Esc: no answer")),
            input,
        );
    }
}

fn about(frame: &mut Frame, body: Rect) {
    let data = default_data_dir()
        .map(|d| d.display().to_string())
        .unwrap_or_else(|| "unknown (no home directory)".into());
    let lines = vec![
        Line::from(format!("rf-tui {}", env!("CARGO_PKG_VERSION"))),
        Line::from(format!("firmware it knows: {}", known_gits().join(", "))),
        Line::from(format!("release repo: {}", env!("DM32_FW_REPO"))),
        Line::from(format!("data dir: {data}")),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title("About")),
        body,
    );
}

fn picker(app: &App, frame: &mut Frame, area: Rect) {
    let items: Vec<ListItem> = if app.ports.is_empty() {
        vec![ListItem::new(
            "no serial ports found; plug in the cable and press r",
        )]
    } else {
        app.ports
            .iter()
            .map(|p| {
                let mut s = p.path.clone();
                if p.likely_cable {
                    s.push_str("  [cable]");
                }
                if let Some(prod) = &p.product {
                    s.push_str(&format!("  {prod}"));
                }
                ListItem::new(s)
            })
            .collect()
    };
    let mut state = ListState::default();
    if !app.ports.is_empty() {
        state.select(Some(app.selected));
    }
    let list = List::new(items)
        .block(
            Block::bordered()
                .title("Pick a serial port  (↑/↓ move, Enter select, r refresh, q quit)"),
        )
        .highlight_symbol("> ")
        .highlight_style(Style::new().add_modifier(Modifier::BOLD));
    frame.render_stateful_widget(list, area, &mut state);
}

fn identity(app: &App, frame: &mut Frame, area: Rect) {
    let mut lines: Vec<Line> = Vec::new();
    match &app.firmware {
        Some(Firmware::OpenFw { version, info, .. }) => {
            lines.push(Line::from("firmware: open"));
            lines.push(Line::from(format!("board:    {}", version.board)));
            lines.push(Line::from(format!("git:      {}", version.git)));
            if let Some(i) = info {
                lines.push(Line::from(format!("build:    {}", i.build)));
            }
            if let Some(c) = &version.codec {
                lines.push(Line::from(format!("codec:    {c}")));
            }
            if let Some(p) = &version.preset {
                lines.push(Line::from(format!("preset:   {p}")));
            }
        }
        Some(Firmware::Stock { model }) => {
            lines.push(Line::from("firmware: stock"));
            lines.push(Line::from(format!("model:    {model}")));
        }
        None => {}
    }
    if let Some(a) = &app.access {
        lines.push(Line::from(""));
        lines.push(Line::from(format!("access: {}", describe(a))));
    }
    lines.push(Line::from(""));
    lines.push(Line::from("Esc: back   q: quit"));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title("Radio")),
        area,
    );
}

/// `port <path|none> · <link> · fw <git> <preset> · <read & write|read-only> · sim`; unknown fields are left out.
pub fn status_text(app: &App) -> String {
    let mut f = vec![format!("port {}", app.port.as_deref().unwrap_or("none"))];
    match &app.firmware {
        Some(Firmware::OpenFw { version, via, .. }) => {
            f.push(
                match via {
                    Link::DebugLink => "debug link",
                    Link::CpsShim => "CPS shim",
                }
                .into(),
            );
            let fw = format!(
                "{} {}",
                version.git,
                version.preset.as_deref().unwrap_or("")
            );
            f.push(format!("fw {}", fw.trim()));
        }
        Some(Firmware::Stock { .. }) => f.push("stock".into()),
        None => {}
    }
    match &app.access {
        Some(Access::ReadWrite) => f.push("read & write".into()),
        Some(Access::ReadOnly(_)) => f.push("read-only".into()),
        None => {}
    }
    if app.sim {
        f.push("sim".into());
    }
    format!(" {}", f.join(" · "))
}
