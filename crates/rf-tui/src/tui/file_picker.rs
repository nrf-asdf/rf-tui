//! A modal file picker (spec G2): a folder's shortcuts, `..`, folders and the files the caller wants, newest
//! first, with a filter and a typed-path mode. It knows nothing of codeplugs, radios or the data dir: the caller
//! passes everything in [`PickerConfig`] and gets a path back in [`FilePick::Chosen`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Wrap};

use super::paths::typed_path_in;

/// How many rows PgUp / PgDn move.
const PAGE: usize = 10;

/// A row that jumps to a folder (the caller's: the codeplugs folder, the backups, the home directory).
pub struct Shortcut {
    pub label: String,
    pub path: PathBuf,
}

/// Tells whether a file is listed, from its path and length.
pub type ShowFn = Box<dyn Fn(&Path, u64) -> bool>;
/// Labels a path, or has nothing to say.
pub type LabelFn = Box<dyn Fn(&Path) -> Option<String>>;

pub struct PickerConfig {
    pub title: String,
    /// The folder to open in.
    pub start: PathBuf,
    /// What the start folder holds, as the note names it when that folder was never made ("codeplugs":
    /// "no codeplugs saved yet; showing ...").
    pub what: String,
    /// Folders tried in order when `start` cannot be opened.
    pub fallback: Vec<PathBuf>,
    pub shortcuts: Vec<Shortcut>,
    /// Which files are listed, from their path and length (`a` lists them all).
    pub show: ShowFn,
    /// A short label for a file, drawn before its name.
    pub label_file: LabelFn,
    /// A label drawn in place of a folder's name (a chip UID folder is drawn as `...ABCD`).
    pub label_dir: LabelFn,
    /// The home directory (`~`): the caller's, so the picker reads no environment.
    pub home: Option<PathBuf>,
    /// Pre-filled path-mode text, whatever it starts with ("" opens in list mode).
    pub typed: String,
    /// Why the picker was opened, shown in its foot until the first key (the caller's: "no DM-32 cable found").
    pub note: Option<String>,
}

/// What a key did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilePick {
    Pending,
    Chosen(PathBuf),
    Cancelled,
}

enum Kind {
    Shortcut(PathBuf),
    Parent,
    Dir(PathBuf),
    File(PathBuf),
}

struct Entry {
    kind: Kind,
    /// What the row shows.
    text: String,
    /// What the filter matches (the real name as well as the label).
    search: String,
}

struct Listed {
    name: OsString,
    path: PathBuf,
    len: u64,
    modified: SystemTime,
    dir: bool,
}

pub struct FilePicker {
    cfg: PickerConfig,
    dir: PathBuf,
    listed: Vec<Listed>,
    filter: String,
    /// The text is a path whatever it starts with (it was pre-filled or pasted); cleared when it is emptied.
    forced_path: bool,
    show_all: bool,
    cursor: usize,
    note: Option<String>,
}

/// The folder's entries, or why it cannot be read (the reason alone: the caller names the folder, masked). A name that is not a file or folder (a broken link) is left out.
fn read(dir: &Path) -> Result<Vec<Listed>, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for e in rd.flatten() {
        let path = e.path();
        let Ok(m) = std::fs::metadata(&path) else {
            continue;
        };
        out.push(Listed {
            name: e.file_name(),
            path,
            len: m.len(),
            modified: m.modified().unwrap_or(UNIX_EPOCH),
            dir: m.is_dir(),
        });
    }
    Ok(out)
}

fn size_text(len: u64) -> String {
    match len {
        0..1024 => format!("{len} B"),
        1024..1_048_576 => format!("{:.1} KiB", len as f64 / 1024.0),
        _ => format!("{:.1} MiB", len as f64 / 1_048_576.0),
    }
}

/// `path` as the screen shows it: the home directory as `~`, and every folder the caller labels (a chip UID
/// folder) by its label. Everything the picker draws or says of a path goes through here, so a masked name cannot
/// be undone by a header line or a note.
fn shown(cfg: &PickerConfig, path: &Path) -> String {
    let (mut out, mut cur, rest) = match cfg
        .home
        .as_deref()
        .and_then(|h| path.strip_prefix(h).ok().map(|r| (h, r)))
    {
        Some((h, r)) => ("~".to_string(), h.to_path_buf(), r.to_path_buf()),
        None => (String::new(), PathBuf::new(), path.to_path_buf()),
    };
    for c in rest.components() {
        cur.push(c);
        let sep = std::path::MAIN_SEPARATOR;
        match c {
            std::path::Component::RootDir => out.push(sep),
            _ => {
                if !out.is_empty() && !out.ends_with(sep) {
                    out.push(sep);
                }
                match (cfg.label_dir)(&cur) {
                    Some(l) => out.push_str(&l),
                    None => out.push_str(&c.as_os_str().to_string_lossy()),
                }
            }
        }
    }
    out
}

/// `text` cut from the left to fit `width` columns, with `…` for what was dropped.
fn tail(text: &str, width: usize) -> String {
    let n = text.chars().count();
    if n <= width {
        return text.to_string();
    }
    let keep = width.saturating_sub(1);
    let rest: String = text.chars().skip(n - keep).collect();
    format!("…{rest}")
}

/// Text that starts a typed path: `/`, `\` (also a Windows `\\server` share), `~`, or a drive (`C:`).
fn looks_like_path(text: &str) -> bool {
    let mut cs = text.chars();
    match (cs.next(), cs.next()) {
        (Some('/' | '\\' | '~'), _) => true,
        (Some(d), Some(':')) => d.is_ascii_alphabetic(),
        _ => false,
    }
}

/// A pasted (or dropped) path: its first line, trimmed, without the quotes a terminal may put around it.
fn pasted_path(text: &str) -> &str {
    let t = text.split(['\n', '\r']).next().unwrap_or("").trim();
    for q in ['"', '\''] {
        if let Some(inner) = t.strip_prefix(q).and_then(|r| r.strip_suffix(q)) {
            return inner.trim();
        }
    }
    t
}

impl FilePicker {
    pub fn open(cfg: PickerConfig) -> FilePicker {
        let mut candidates = vec![cfg.start.clone()];
        candidates.extend(cfg.fallback.iter().cloned());
        let mut failed = Vec::new();
        let mut found = None;
        for c in candidates {
            match read(&c) {
                Ok(l) => {
                    found = Some((c, l));
                    break;
                }
                Err(e) => failed.push(e),
            }
        }
        // Nothing opens: an empty list of the start folder, with the reason.
        let (dir, listed) = found.unwrap_or_else(|| (cfg.start.clone(), Vec::new()));
        let missing = !cfg.start.exists();
        let fell_back = (dir != cfg.start || !failed.is_empty()).then(|| {
            if missing && dir != cfg.start {
                // A folder that was never made (a fresh install) is not an error.
                format!("no {} saved yet; showing {}", cfg.what, shown(&cfg, &dir))
            } else {
                format!(
                    "{} can't be opened ({}); showing {}",
                    shown(&cfg, &cfg.start),
                    failed.first().map_or("", String::as_str),
                    shown(&cfg, &dir)
                )
            }
        });
        let note = match (cfg.note.clone(), fell_back) {
            (Some(n), Some(f)) => Some(format!("{n}; {f}")),
            (n, f) => n.or(f),
        };
        let filter = cfg.typed.clone();
        FilePicker {
            forced_path: !filter.is_empty(),
            cfg,
            dir,
            listed,
            filter,
            show_all: false,
            cursor: 0,
            note,
        }
    }

    /// The typed text is a path (so no list and no filter).
    fn path_mode(&self) -> bool {
        self.forced_path || looks_like_path(&self.filter)
    }

    /// Pasted text (a path, or a file dragged into the terminal): its first line goes in as the typed path.
    pub fn paste(&mut self, text: &str) {
        let t = pasted_path(text);
        if t.is_empty() {
            return;
        }
        self.filter = t.to_string();
        self.forced_path = true;
        self.cursor = 0;
        self.note = None;
    }

    /// The folder being listed.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// What the last key could not do (a folder that cannot be read, a typed path that is not there).
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    fn entries(&self) -> Vec<Entry> {
        if self.path_mode() {
            return Vec::new();
        }
        let f = self.filter.to_lowercase();
        let matches = |e: &Entry| f.is_empty() || e.search.to_lowercase().contains(&f);
        let mut out = Vec::new();
        if f.is_empty() {
            for s in &self.cfg.shortcuts {
                out.push(Entry {
                    kind: Kind::Shortcut(s.path.clone()),
                    text: s.label.clone(),
                    search: s.label.clone(),
                });
            }
            if self.dir.parent().is_some() {
                out.push(Entry {
                    kind: Kind::Parent,
                    text: "..".into(),
                    search: "..".into(),
                });
            }
        }
        let mut dirs: Vec<&Listed> = self.listed.iter().filter(|l| l.dir).collect();
        dirs.sort_by(|a, b| a.name.cmp(&b.name));
        for d in dirs {
            let name = d.name.to_string_lossy();
            let (text, search) = match (self.cfg.label_dir)(&d.path) {
                Some(l) => (format!("{l}/"), format!("{l} {name}")),
                None => (format!("{name}/"), name.to_string()),
            };
            let e = Entry {
                kind: Kind::Dir(d.path.clone()),
                text,
                search,
            };
            if matches(&e) {
                out.push(e);
            }
        }
        let mut files: Vec<&Listed> = self
            .listed
            .iter()
            .filter(|l| !l.dir && (self.show_all || (self.cfg.show)(&l.path, l.len)))
            .collect();
        files.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.name.cmp(&b.name)));
        for l in files {
            let name = l.name.to_string_lossy();
            let label = (self.cfg.label_file)(&l.path);
            let mut text = format!("{}  ", super::local_time::minutes(l.modified));
            if let Some(label) = &label {
                text.push_str(&format!("{label}  "));
            }
            text.push_str(&format!("{name}  {}", size_text(l.len)));
            let e = Entry {
                kind: Kind::File(l.path.clone()),
                text,
                search: format!("{name} {}", label.unwrap_or_default()),
            };
            if matches(&e) {
                out.push(e);
            }
        }
        out
    }

    /// The display text of each visible row, shortcuts first.
    pub fn rows(&self) -> Vec<String> {
        self.entries().into_iter().map(|e| e.text).collect()
    }

    /// Lists `dir` and makes it the folder; a folder that cannot be read leaves the picker where it was.
    fn enter(&mut self, dir: PathBuf) {
        match read(&dir) {
            Ok(listed) => {
                self.dir = dir;
                self.listed = listed;
                self.filter.clear();
                self.forced_path = false;
                self.cursor = 0;
                self.note = None;
            }
            Err(e) => self.note = Some(format!("can't read {}: {e}", shown(&self.cfg, &dir))),
        }
    }

    fn parent(&mut self) {
        if let Some(p) = self.dir.parent().map(Path::to_path_buf) {
            let came_from = self.dir.clone();
            self.enter(p);
            // The cursor lands on the folder just left.
            let at = self
                .entries()
                .iter()
                .position(|e| matches!(&e.kind, Kind::Dir(p) if *p == came_from));
            if let Some(at) = at {
                self.cursor = at;
            }
        }
    }

    /// Tab in path mode: completes the last component when exactly one name in its folder starts with it.
    fn complete(&mut self) {
        // The last component is taken from the text as typed (a trailing space is part of it); only the folder
        // before it goes through `typed_path`.
        let cut = self
            .filter
            .rfind(std::path::is_separator)
            .map_or(0, |i| i + 1);
        let home = self.cfg.home.as_deref();
        let dir = typed_path_in(&self.filter[..cut], home).unwrap_or_else(|| PathBuf::from("."));
        let prefix = self.filter[cut..].to_string();
        let Ok(list) = read(&dir) else {
            return;
        };
        let mut hits = list
            .iter()
            .filter(|l| l.name.to_str().is_some_and(|n| n.starts_with(&prefix)));
        if let (Some(hit), None) = (hits.next(), hits.next()) {
            self.filter.truncate(cut);
            self.filter.push_str(&hit.name.to_string_lossy());
            if hit.dir {
                self.filter.push(std::path::MAIN_SEPARATOR);
            }
        }
    }

    fn accept(&mut self) -> FilePick {
        if self.path_mode() {
            let Some(p) = typed_path_in(&self.filter, self.cfg.home.as_deref()) else {
                return FilePick::Pending;
            };
            match std::fs::metadata(&p) {
                Ok(m) if m.is_dir() => self.enter(p),
                Ok(_) => return FilePick::Chosen(p),
                Err(e) => self.note = Some(format!("{}: {e}", shown(&self.cfg, &p))),
            }
            return FilePick::Pending;
        }
        let Some(e) = self.entries().into_iter().nth(self.cursor) else {
            return FilePick::Pending;
        };
        match e.kind {
            Kind::File(p) => return FilePick::Chosen(p),
            Kind::Dir(p) | Kind::Shortcut(p) => self.enter(p),
            Kind::Parent => self.parent(),
        }
        FilePick::Pending
    }

    fn step(&mut self, delta: isize) {
        let last = self.entries().len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
    }

    /// Handles one key.
    pub fn key(&mut self, k: KeyEvent) -> FilePick {
        if k.kind != KeyEventKind::Press {
            return FilePick::Pending;
        }
        self.note = None;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Esc => return FilePick::Cancelled,
            KeyCode::Enter => return self.accept(),
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::PageUp => self.step(-(PAGE as isize)),
            KeyCode::PageDown => self.step(PAGE as isize),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.entries().len().saturating_sub(1),
            KeyCode::Left | KeyCode::Backspace if self.filter.is_empty() => self.parent(),
            KeyCode::Backspace => {
                self.filter.pop();
                self.forced_path &= !self.filter.is_empty();
                self.cursor = 0;
            }
            KeyCode::Tab if self.path_mode() => self.complete(),
            KeyCode::Char('a') if ctrl => {
                self.show_all = !self.show_all;
                self.cursor = 0;
            }
            KeyCode::Char(c) if !ctrl => {
                self.filter.push(c);
                self.cursor = 0;
            }
            _ => {}
        }
        FilePick::Pending
    }

    /// The typed text as drawn: in path mode, a folder the caller labels (Tab can complete a chip UID folder's
    /// name) is drawn by its label.
    fn typed_shown(&self) -> String {
        if !self.path_mode() {
            return self.filter.clone();
        }
        let home = self.cfg.home.as_deref();
        let mut out = String::new();
        let mut start = 0;
        for seg in self.filter.split_inclusive(std::path::is_separator) {
            let end = start + seg.len();
            let name = seg.trim_end_matches(std::path::is_separator);
            let label = (!name.is_empty())
                .then(|| typed_path_in(&self.filter[..start + name.len()], home))
                .flatten()
                .and_then(|p| (self.cfg.label_dir)(&p));
            match label {
                Some(l) => {
                    out.push_str(&l);
                    out.push_str(&seg[name.len()..]);
                }
                None => out.push_str(seg),
            }
            start = end;
        }
        out
    }

    pub fn draw(&self, f: &mut Frame, area: Rect) {
        let help = "Enter open, <- up, type to filter (/ or ~ for a path, Tab completes, a pasted path works), Ctrl+A all files, Esc cancel";
        let block = Block::bordered().title(self.cfg.title.as_str());
        let inner = block.inner(area);
        f.render_widget(Clear, area);
        f.render_widget(block, area);
        if inner.height == 0 || inner.width == 0 {
            return;
        }
        let head = tail(&shown(&self.cfg, &self.dir), inner.width as usize);
        // The typed text is on its own line, and its tail is what shows when it is wider than the box.
        let typed = if self.filter.is_empty() {
            String::new()
        } else {
            let t = format!("filter: {}_", self.typed_shown());
            let skip = t.chars().count().saturating_sub(inner.width as usize);
            t.chars().skip(skip).collect()
        };
        // A note (why the picker opened, what a key could not do) wraps onto up to three lines; the help is one.
        let foot = Paragraph::new(self.note.as_deref().unwrap_or(help)).wrap(Wrap { trim: false });
        let foot_h = foot.line_count(inner.width).clamp(1, 3) as u16;
        let [top, typed_area, mid, bottom] = ratatui::layout::Layout::vertical([
            ratatui::layout::Constraint::Length(1),
            ratatui::layout::Constraint::Length(1),
            ratatui::layout::Constraint::Min(0),
            ratatui::layout::Constraint::Length(foot_h),
        ])
        .areas(inner);
        f.render_widget(Paragraph::new(head), top);
        f.render_widget(Paragraph::new(typed), typed_area);
        f.render_widget(foot, bottom);
        let rows = self.rows();
        let mut state = ListState::default();
        if !rows.is_empty() {
            state.select(Some(self.cursor.min(rows.len() - 1)));
        }
        let list = List::new(rows.into_iter().map(|r| ListItem::new(Line::from(r))))
            .highlight_symbol("> ")
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        f.render_stateful_widget(list, mid, &mut state);
    }
}
