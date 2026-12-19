//! Rendering: every screen plus the always-present status bar.

use dm32_proto::identify::{Firmware, Link};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Tabs, Wrap};

use crate::app::{App, Modal, Screen, Tab};
use dm32_proto::version::RadioFamily;

use crate::compat::{
    Access, describe, describe_areas, describe_areas_short, known_gits, radio_family,
};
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
        Tab::Flasher => crate::tui::flasher_ui::render(app, frame, body),
        Tab::Codeplug => crate::tui::editor_ui::draw(frame, body, app),
        Tab::DmrIds => crate::tui::dmrids_ui::draw(frame, body, app),
        Tab::Radio => radio(app, frame, body),
        Tab::Settings => crate::tui::settings_ui::draw(frame, body, app),
        Tab::About => about(app, frame, body),
    }
    modal(app, frame, body);
    frame.render_widget(
        Paragraph::new(match &app.message {
            Some(m) => format!(" {m}"),
            None => status_text_fit(app, status.width),
        })
        .style(Style::new().add_modifier(Modifier::REVERSED)),
        status,
    );
}

/// The open modal (file picker, "which radio?"), centred over the tab: all of its width but two columns each side,
/// all of its height but a row above and below.
fn modal(app: &App, frame: &mut Frame, body: Rect) {
    let Some(m) = &app.modal else { return };
    let area = body.inner(Margin {
        horizontal: 2,
        vertical: 1,
    });
    match m {
        Modal::File { picker, .. } => picker.draw(frame, area),
        Modal::Radio { choice, .. } => choice.draw(frame, area),
    }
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

fn about(app: &App, frame: &mut Frame, body: Rect) {
    let data = default_data_dir()
        .map(|d| d.display().to_string())
        .unwrap_or_else(|| "unknown (no home directory)".into());
    let lines = vec![
        Line::from(format!("rf-tui {}", env!("CARGO_PKG_VERSION"))),
        Line::from(format!(
            "firmware it knows: {} (fork), {} (upstream)",
            known_gits(RadioFamily::Fork).join(", "),
            known_gits(RadioFamily::Upstream).join(", ")
        )),
        Line::from(format!("release repo: {}", env!("DM32_FW_REPO"))),
        Line::from(format!("upstream repo: {}", crate::releases::UPSTREAM_REPO)),
        Line::from(format!(
            "known-good list: {} {}, upstream head {}, {} builds",
            if crate::known_good_fetch::is_embedded(&app.known_good) {
                "embedded"
            } else {
                "downloaded"
            },
            app.known_good.updated,
            crate::known_good_fetch::head8(&app.known_good),
            crate::known_good_fetch::builds(&app.known_good)
        )),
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
            if let Some(f) = app.firmware.as_ref().and_then(radio_family) {
                lines.push(Line::from(format!("family:   {}", f.title())));
            }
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
    if let Some(areas) = &app.areas {
        lines.push(Line::from(format!("areas:  {}", describe_areas(areas))));
    }
    if let Some(line) = app
        .firmware
        .as_ref()
        .and_then(|fw| crate::compat::known_good_line(fw, &app.known_good))
    {
        lines.push(Line::from(line));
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

/// [`status_text`] for a bar `width` cells wide. When it is longer, the port path gives up its front first (`…` and
/// its tail, at least 6 characters), so the firmware, family and access fields stay visible; anything still too long
/// is cut at the end by the bar.
pub fn status_text_fit(app: &App, width: u16) -> String {
    let full = status_text(app);
    let over = full.chars().count().saturating_sub(usize::from(width));
    let Some(port) = app.port.as_deref().filter(|_| over > 0) else {
        return full;
    };
    let n = port.chars().count();
    let keep = n.saturating_sub(over + 1).max(6);
    if keep + 1 >= n {
        return full;
    }
    let tail: String = port.chars().skip(n - keep).collect();
    full.replacen(&format!("port {port}"), &format!("port …{tail}"), 1)
}

/// `port <path|none> · <link> · fw <git> <preset> · <fork|upstream|unknown family> · <access> · sim`, the access per
/// area when the areas differ ([`describe_areas_short`]);
/// unknown fields are left out.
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
            if let Some(fam) = app.firmware.as_ref().and_then(radio_family) {
                f.push(match fam {
                    RadioFamily::Unknown => "unknown family".into(),
                    known => known.name().into(),
                });
            }
        }
        Some(Firmware::Stock { .. }) => f.push("stock".into()),
        None => {}
    }
    // an upstream build on the list in every area: the list's date stands for `read & write` (spec 4.1)
    let known_good = app.firmware.as_ref().and_then(|fw| {
        crate::compat::known_good_areas(fw, &app.known_good)
            .filter(|rw| rw.len() == crate::compat::AREAS.len())
    });
    match (&app.areas, &app.access) {
        (Some(_), _) if known_good.is_some() => f.push(format!(
            "known-good {}",
            app.known_good
                .updated
                .get(..10)
                .unwrap_or(&app.known_good.updated)
        )),
        (Some(areas), _) => f.push(describe_areas_short(areas)),
        (None, Some(Access::ReadWrite)) => f.push("read & write".into()),
        (None, Some(Access::ReadOnly(_))) => f.push("read-only".into()),
        (None, None) => {}
    }
    if app.sim {
        let upstream = app
            .session
            .as_ref()
            .is_some_and(|s| s.dir_name() == crate::flash_cmd::SIM_DIR_UPSTREAM);
        f.push(if upstream { "sim upstream" } else { "sim" }.into());
    }
    format!(" {}", f.join(" · "))
}
