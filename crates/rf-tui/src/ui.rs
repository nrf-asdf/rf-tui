//! Rendering: every screen plus the always-present status bar.

use dm32_proto::identify::{Firmware, Link};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};

use crate::app::{App, Screen};
use crate::compat::{Access, describe};

pub fn render(app: &App, frame: &mut Frame) {
    let [body, status] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(frame.area());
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
    frame.render_widget(
        Paragraph::new(status_text(app)).style(Style::new().add_modifier(Modifier::REVERSED)),
        status,
    );
}

fn picker(app: &App, frame: &mut Frame, area: ratatui::layout::Rect) {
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

fn identity(app: &App, frame: &mut Frame, area: ratatui::layout::Rect) {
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

pub fn status_text(app: &App) -> String {
    let port = app.port.as_deref().unwrap_or("no port");
    let (link, board_git) = match &app.firmware {
        Some(Firmware::OpenFw { version, via, .. }) => (
            match via {
                Link::DebugLink => "debug link",
                Link::CpsShim => "CPS shim",
            },
            format!("{} {}", version.board, version.git)
                .trim()
                .to_string(),
        ),
        Some(Firmware::Stock { model }) => ("stock", model.clone()),
        None => ("—", "—".to_string()),
    };
    let access = match &app.access {
        Some(Access::ReadWrite) => "RW",
        Some(Access::ReadOnly(_)) => "RO",
        None => "—",
    };
    let sim = if app.sim { " | SIM" } else { "" };
    format!(" {port} | {link} | {board_git} | {access}{sim}")
}
