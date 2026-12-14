//! The Flasher tab's rendering: the step list on the left; on the right the selected step's form (with the command
//! line it runs) or the backups list, the boot ROM instruction box, the result line, the progress gauge, the log and
//! the input line for a question.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Gauge, List, ListItem, ListState, Paragraph, Wrap};

use crate::app::App;
use crate::releases::label;
use crate::tui::flasher::{BackupRow, Field, Focus, NO_PORT, Source, Step};
use crate::tui::picker;

pub fn render(app: &App, frame: &mut Frame, body: Rect) {
    let [steps, right] =
        Layout::horizontal([Constraint::Length(14), Constraint::Min(1)]).areas(body);
    step_list(app, frame, steps);
    let f = &app.flasher;
    let running = app.op.is_some();
    // the form until a step runs, then the log has the room
    let (form, form_h) = if running {
        (Vec::new(), 0)
    } else {
        let lines = form_lines(app);
        let h = wrapped_height(&lines, right.width.saturating_sub(2)) + 2;
        (lines, h)
    };
    let rom_h = if f.rom_box.is_empty() {
        0
    } else {
        f.rom_box.len() as u16 + 2
    };
    let result_h = f
        .result
        .as_ref()
        .map_or(0, |r| 1 + r.errors.len() as u16 + 2);
    let gauge_h = u16::from(f.progress.is_some());
    let input_h = if app.input.open { 3 } else { 0 };
    let [form_a, rom_a, result_a, gauge_a, log_a, input_a] = Layout::vertical([
        Constraint::Length(form_h),
        Constraint::Length(rom_h),
        Constraint::Length(result_h),
        Constraint::Length(gauge_h),
        Constraint::Min(3),
        Constraint::Length(input_h),
    ])
    .areas(right);

    if form_h > 0 {
        let picking = picking(app);
        let title = match (f.step, f.focus) {
            _ if picking && f.picker.variants.is_some() => {
                "Install: firmwares  (↑/↓ move, Enter download and check, r refresh, Esc releases)"
            }
            _ if picking => {
                "Install: releases  (↑/↓ move, Enter its firmwares, r refresh, Esc form)"
            }
            (Step::Backups, Focus::Form) => {
                "Backups  (↑/↓ move, Enter restore it, r refresh, Esc steps)"
            }
            (Step::Backups, Focus::Steps) => "Backups  (Enter to pick one)",
            (_, Focus::Form) => " (↑/↓ move, Enter change or run, Esc steps)",
            (_, Focus::Steps) => " (Enter to fill in)",
        };
        let title = if f.step == Step::Backups || picking {
            title.to_string()
        } else {
            format!("{}{title}", f.step.title())
        };
        frame.render_widget(
            form_paragraph(form).block(Block::bordered().title(title)),
            form_a,
        );
    }
    if rom_h > 0 {
        let lines: Vec<Line> = f.rom_box.iter().map(|l| Line::from(l.clone())).collect();
        frame.render_widget(
            Paragraph::new(lines)
                .style(Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED))
                .block(Block::bordered().title("Boot ROM")),
            rom_a,
        );
    }
    if let Some(r) = &f.result {
        let mut lines = vec![Line::styled(
            r.text.clone(),
            Style::new().add_modifier(Modifier::BOLD),
        )];
        lines.extend(r.errors.iter().map(|e| {
            Line::styled(
                e.clone(),
                Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED),
            )
        }));
        frame.render_widget(
            Paragraph::new(lines).block(Block::bordered().title("Result")),
            result_a,
        );
    }
    if let Some((n, total)) = f.progress {
        frame.render_widget(
            Gauge::default()
                .ratio(n as f64 / total as f64)
                .label(format!("{n}/{total}")),
            gauge_a,
        );
    }
    log(app, frame, log_a);
    if app.input.open {
        frame.render_widget(
            Paragraph::new(format!("> {}_", app.input.text))
                .block(Block::bordered().title("Enter: answer   Esc: no answer")),
            input_a,
        );
    }
}

/// How many rows `lines` take wrapped at `width`.
fn wrapped_height(lines: &[Line], width: u16) -> u16 {
    // ask the Paragraph itself, so a word longer than the width (a long path) is counted as it is broken
    let n = form_paragraph(lines.to_vec()).line_count(width.max(1));
    n.try_into().unwrap_or(u16::MAX)
}

/// The form's text, wrapped the way [`render`] draws it (the box around it is not counted here).
fn form_paragraph(lines: Vec<Line<'_>>) -> Paragraph<'_> {
    Paragraph::new(lines).wrap(Wrap { trim: false })
}

fn step_list(app: &App, frame: &mut Frame, area: Rect) {
    let f = &app.flasher;
    let items: Vec<ListItem> = Step::ALL.iter().map(|s| ListItem::new(s.title())).collect();
    let mut state = ListState::default();
    state.select(Step::ALL.iter().position(|s| *s == f.step));
    let highlight = if f.focus == Focus::Steps {
        Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else {
        Style::new().add_modifier(Modifier::BOLD)
    };
    frame.render_stateful_widget(
        List::new(items)
            .block(Block::bordered().title("Steps"))
            .highlight_symbol("> ")
            .highlight_style(highlight),
        area,
        &mut state,
    );
}

fn name(p: &std::path::Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

fn or_hint(text: &str, hint: &str) -> String {
    if text.trim().is_empty() {
        hint.to_string()
    } else {
        text.to_string()
    }
}

/// The release picker is shown in place of the Install form.
fn picking(app: &App) -> bool {
    let f = &app.flasher;
    f.step == Step::Install && f.focus == Focus::Form && f.picker.open
}

fn selectable(text: String, selected: bool) -> Line<'static> {
    if selected {
        Line::styled(
            format!("> {text}"),
            Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED),
        )
    } else {
        Line::from(format!("  {text}"))
    }
}

/// The release list (tag, date, git, labels; an unusable one with its reason), or the open release's firmwares (the
/// radio's preset first; an unusable one with its reason).
fn picker_lines(app: &App) -> Vec<Line<'static>> {
    let p = &app.flasher.picker;
    let bold = |t: String| Line::styled(t, Style::new().add_modifier(Modifier::BOLD));
    let mut lines = Vec::new();
    if app.fetching.is_some() {
        lines.push(bold("working: see the log".into()));
    }
    if let Some(v) = &p.variants {
        lines.push(Line::from(format!(
            "{}: the build for preset {} first",
            v.release.tag, v.preset
        )));
        if let Some(m) = &v.missing {
            lines.push(bold(m.clone()));
        }
        if v.rows.is_empty() {
            lines.push(Line::from(
                "no firmware (.bin with its .json) in this release",
            ));
        }
        for (i, r) in v.rows.iter().enumerate() {
            let text = match &r.unusable {
                Some(u) => format!("{}  unusable: {u}", r.fw.stem),
                None => format!(
                    "{}  variant {}",
                    r.fw.stem,
                    r.variant.as_deref().unwrap_or("unknown")
                ),
            };
            lines.push(selectable(text, i == v.row));
        }
        return lines;
    }
    if let Some(o) = &p.offline {
        lines.push(bold(o.clone()));
    }
    if let Some(e) = &p.error {
        lines.push(bold(e.clone()));
    }
    if p.releases.is_empty() && p.error.is_none() && app.fetching.is_none() {
        lines.push(Line::from(match app.flasher.forms.install.source {
            Source::UpstreamRelease => "no upstream RadioFoundry release yet (custom file works)",
            _ => "no releases listed",
        }));
    }
    let radio_git = match &app.firmware {
        Some(dm32_proto::identify::Firmware::OpenFw { version, .. }) => Some(version.git.as_str()),
        _ => None,
    };
    let known = crate::compat::known_gits(app.release_source().family());
    let family = picker::family_label(app);
    for (i, r) in p.releases.iter().enumerate() {
        let date: String = r.published.chars().take(10).collect();
        let text = match &r.unusable {
            Some(u) => format!("{}  unusable: {u}", r.tag),
            None => {
                let mut labels: Vec<&str> = label(r, radio_git, &known, &p.releases)
                    .into_iter()
                    .map(picker::label_text)
                    .collect();
                labels.extend(family.as_deref());
                format!(
                    "{}  {date}  {}  {}",
                    r.tag,
                    r.git.as_deref().unwrap_or("-"),
                    labels.join(", ")
                )
            }
        };
        lines.push(selectable(text, i == p.row));
    }
    lines
}

/// The form's rows, then the command line Run starts (or why it can't).
fn form_lines(app: &App) -> Vec<Line<'static>> {
    let f = &app.flasher;
    if picking(app) {
        return picker_lines(app);
    }
    if f.step == Step::Backups {
        return backup_lines(&f.backups, (f.focus == Focus::Form).then_some(f.row));
    }
    let forms = &f.forms;
    let check = |b: bool| if b { "[x]" } else { "[ ]" };
    let choice = |c: &Option<std::path::PathBuf>, none: &str| match c {
        None => none.to_string(),
        Some(p) => format!("existing {} (the write asks `use NAME`)", name(p)),
    };
    let mut lines = Vec::new();
    for (i, field) in forms.fields(f.step).into_iter().enumerate() {
        let editing = f.edit.as_ref().filter(|e| e.field == field);
        let text = |value: &str, hint: &str| match editing {
            Some(e) => format!("{}_", e.text),
            None => or_hint(value, hint),
        };
        let row = match (f.step, field) {
            (_, Field::DataFlash) => format!(
                "{} --data-flash  also read the 16 MB data flash",
                check(forms.backup.data_flash)
            ),
            (_, Field::ViaRom) => format!(
                "{} --via-rom  through the boot ROM (switch the radio off, then on)",
                check(forms.backup.via_rom)
            ),
            (Step::Recover, Field::SlowCable) => {
                format!("{} --slow-cable", check(forms.recover.slow_cable))
            }
            (_, Field::SlowCable) => format!("{} --slow-cable", check(forms.backup.slow_cable)),
            (_, Field::Source) => format!("source:   {}", forms.install.source.label()),
            (_, Field::Release) => match &forms.install.release {
                // the cached `.bin` and `.json` are in the command line below
                Some(p) => format!("release:  {}  {}", p.tag, p.stem),
                None => match forms.install.source {
                    Source::UpstreamRelease => {
                        "release:  (Enter to pick from upstream RadioFoundry's releases)".into()
                    }
                    _ => "release:  (Enter to pick from the fork's releases)".into(),
                },
            },
            (Step::Install, Field::Image) => format!(
                "file:     {}",
                text(&forms.install.image, "(Enter, then type the .bin's path)")
            ),
            (Step::Install, Field::Manifest) => format!(
                "manifest: {}",
                text(&forms.install.manifest, "none (optional)")
            ),
            (Step::Install, Field::Backup) => {
                format!("backup:   {}", choice(&forms.install.backup, "new backup"))
            }
            (Step::Restore, Field::Bundle) => format!(
                "bundle:   {}",
                forms
                    .restore
                    .bundle
                    .as_deref()
                    .map(name)
                    .unwrap_or_else(|| "(Enter to pick, or pick one in Backups)".into())
            ),
            (Step::Restore, Field::Backup) => {
                format!("backup:   {}", choice(&forms.restore.backup, "new backup"))
            }
            (Step::Recover, Field::File) => format!(
                "file:     {}",
                text(
                    &forms.recover.file,
                    "(Enter, then type the image's or bundle's path)"
                )
            ),
            (Step::Recover, Field::Manifest) => format!(
                "manifest: {}",
                text(&forms.recover.manifest, "none (optional)")
            ),
            (Step::Recover, Field::UseBackup) => format!(
                "--use-backup: {}",
                choice(&forms.recover.use_backup, "none")
            ),
            (Step::Verify, Field::Image) => format!(
                "file:     {}",
                text(&forms.verify.image, "(Enter, then type the .bin's path)")
            ),
            (Step::Verify, Field::Manifest) => format!(
                "manifest: {}",
                text(&forms.verify.manifest, "none (optional)")
            ),
            (_, Field::Run) => "[ Run ]".into(),
            (_, Field::PlanOnly) => {
                "[ Plan only ]  shows the plan and stops: asks nothing, writes nothing".into()
            }
            _ => String::new(),
        };
        if field == Field::Run
            && f.step == Step::Install
            && let Some(p) = forms.install.release.as_ref()
        {
            // before the Run that would install it
            for w in picker::warning_for(app.release_source().family(), &p.labels)
                .into_iter()
                .chain(picker::family_warning(app))
            {
                lines.push(Line::styled(
                    format!("  {w}"),
                    Style::new().add_modifier(Modifier::BOLD),
                ));
            }
        }
        let selected = f.focus == Focus::Form && f.field == i;
        let row = format!("{}{row}", if selected { "> " } else { "  " });
        lines.push(if selected {
            Line::styled(row, Style::new().add_modifier(Modifier::BOLD))
        } else {
            Line::from(row)
        });
    }
    lines.push(Line::from(""));
    match &app.port {
        None => lines.push(Line::from(NO_PORT)),
        // the command of the action selected: Plan only's own `--dry-run --use-backup` when it is the one
        Some(port) => match forms.command(
            f.step,
            port,
            f.focus == Focus::Form && f.current_field() == Some(Field::PlanOnly),
        ) {
            Ok(cmd) => {
                if f.step == Step::Install {
                    lines.push(Line::from("flash check runs first; then:"));
                }
                lines.push(Line::from(format!("$ {}", cmd.command_line())));
            }
            Err(why) => lines.push(Line::from(why)),
        },
    }
    lines
}

fn size(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / f64::from(1u32 << 20))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// The Backups step: time, radio (`...<last 4 hex>` or `unsorted`), size, firmware, recovery flag, calibration, name;
/// newest first.
fn backup_lines(rows: &[BackupRow], selected: Option<usize>) -> Vec<Line<'static>> {
    if rows.is_empty() {
        return vec![Line::from("no backups saved yet")];
    }
    rows.iter()
        .enumerate()
        .map(|(i, r)| {
            let text = match &r.error {
                Some(e) => format!("{:<8}  {}: unreadable: {e}", r.radio, r.name()),
                None => {
                    let when: String = r.created.replace('T', " ").chars().take(19).collect();
                    format!(
                        "{when}  {:<8}  {:>7}  {}  {}{}  {}",
                        r.radio,
                        size(r.size),
                        r.git,
                        if r.recovery { "recovery  " } else { "" },
                        r.calibration,
                        r.name()
                    )
                }
            };
            if selected == Some(i) {
                Line::styled(
                    format!("> {text}"),
                    Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED),
                )
            } else {
                Line::from(format!("  {text}"))
            }
        })
        .collect()
}

/// The log: its end, or `scroll` lines above it; `… N earlier lines` first when lines were dropped.
fn log(app: &App, frame: &mut Frame, area: Rect) {
    let rows = usize::from(area.height.saturating_sub(2));
    let marker = usize::from(app.log_dropped > 0);
    let total = app.log.len() + marker;
    let scroll = app.flasher.scroll.min(total.saturating_sub(rows));
    let end = total - scroll;
    let start = end.saturating_sub(rows);
    let lines: Vec<Line> = if total == 0 {
        vec![Line::from("no operation has run yet")]
    } else {
        (start..end)
            .map(|i| {
                if marker == 1 && i == 0 {
                    return Line::from(format!("… {} earlier lines", app.log_dropped));
                }
                let l = &app.log[i - marker];
                if l.err {
                    Line::styled(l.text.clone(), Style::new().add_modifier(Modifier::BOLD))
                } else {
                    Line::from(l.text.clone())
                }
            })
            .collect()
    };
    let title = if scroll > 0 {
        format!("Log  (scrolled up {scroll} lines; PgDn to follow)")
    } else {
        "Log  (PgUp/PgDn scroll)".to_string()
    };
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(title)),
        area,
    );
}
