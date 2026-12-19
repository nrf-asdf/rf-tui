//! The settings file (`settings.txt` at the data dir's top): a few remembered choices, in plain `name = value` lines
//! a person can edit by hand (design 2026-12-19). No setting skips a confirmation or a gate.
//!
//! Every line is kept as written: a change rewrites only its setting's line (or appends one), so comments, order, blank
//! lines and lines rf-tui does not use survive byte for byte. A line it cannot use is ignored (that setting keeps its
//! default) and warned about, never refused. The file is not created until a setting is changed.

use std::fmt;
use std::path::{Path, PathBuf};

pub const FILE: &str = "settings.txt";
/// The folder the file picker chose from last: its own file, so `settings.txt` changes only when a setting does.
pub const PICKER_LAST: &str = "picker-last-folder.txt";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Times {
    #[default]
    Local,
    Utc,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum PickerStart {
    #[default]
    Last,
    Folder(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Times,
    SlowCable,
    Port,
    PickerStart,
    Countries,
}

impl Key {
    pub const ALL: [Key; 5] = [
        Key::Times,
        Key::SlowCable,
        Key::Port,
        Key::PickerStart,
        Key::Countries,
    ];

    /// The name in the file.
    pub fn name(self) -> &'static str {
        match self {
            Key::Times => "times",
            Key::SlowCable => "slow_cable",
            Key::Port => "port",
            Key::PickerStart => "picker_start",
            Key::Countries => "countries",
        }
    }

    fn of(name: &str) -> Option<Key> {
        Key::ALL
            .into_iter()
            .find(|k| k.name().eq_ignore_ascii_case(name))
    }
}

/// A line the file holds that rf-tui did not use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    /// 1-based; 0 when the file could not be read at all.
    pub line: usize,
    /// The line as written.
    pub text: String,
    pub why: String,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            return write!(f, "{} not used: {}", FILE, self.why);
        }
        write!(
            f,
            "line {} not used: \"{}\" ({})",
            self.line, self.text, self.why
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub times: Times,
    pub slow_cable: bool,
    pub port: Option<String>,
    pub picker_start: PickerStart,
    pub countries: Vec<String>,
    /// The file's lines as written (line 1 without a byte order mark; see `bom`).
    lines: Vec<String>,
    bom: bool,
    crlf: bool,
    pub warnings: Vec<Warning>,
}

/// A setting's value as read, or why it can't be used.
enum Value {
    Times(Times),
    SlowCable(bool),
    Port(Option<String>),
    PickerStart(PickerStart),
    Countries(Vec<String>),
}

fn value_of(key: Key, v: &str) -> Result<Value, &'static str> {
    let path = |v: &str| (!v.contains('\0')).then(|| v.to_string()).ok_or("a path");
    Ok(match key {
        Key::Times if v.eq_ignore_ascii_case("local") => Value::Times(Times::Local),
        Key::Times if v.eq_ignore_ascii_case("utc") => Value::Times(Times::Utc),
        Key::Times => return Err("local or utc"),
        Key::SlowCable if v.eq_ignore_ascii_case("off") => Value::SlowCable(false),
        Key::SlowCable if v.eq_ignore_ascii_case("on") => Value::SlowCable(true),
        Key::SlowCable => return Err("off or on"),
        Key::Port if v.is_empty() => Value::Port(None),
        Key::Port => Value::Port(Some(path(v)?)),
        Key::PickerStart if v.is_empty() || v.eq_ignore_ascii_case("last") => {
            Value::PickerStart(PickerStart::Last)
        }
        Key::PickerStart => Value::PickerStart(PickerStart::Folder(path(v)?.into())),
        Key::Countries => Value::Countries(
            v.split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(String::from)
                .collect(),
        ),
    })
}

/// A line's name and value, both trimmed; `None` for a comment, a blank line or one with no `=`.
fn split(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') {
        return None;
    }
    t.split_once('=').map(|(n, v)| (n.trim(), v.trim()))
}

/// The settings in `text` (a missing file is `parse("")`).
pub fn parse(text: &str) -> Settings {
    let bom = text.starts_with('\u{feff}');
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let crlf = body.contains("\r\n");
    let mut lines: Vec<String> = body
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect();
    if body.ends_with('\n') || body.is_empty() {
        lines.pop();
    }
    let mut s = Settings {
        lines,
        bom,
        crlf,
        ..Settings::default()
    };
    let mut seen: Vec<(Key, usize)> = Vec::new();
    for (i, line) in s.lines.clone().iter().enumerate() {
        let n = i + 1;
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let warn = |why: String| Warning {
            line: n,
            text: line.clone(),
            why,
        };
        let Some((name, v)) = split(line) else {
            s.warnings.push(warn("no \"=\"".into()));
            continue;
        };
        let Some(key) = Key::of(name) else {
            s.warnings.push(warn("unknown name".into()));
            continue;
        };
        match value_of(key, v) {
            Ok(value) => {
                if let Some(&(_, before)) = seen.iter().find(|(k, _)| *k == key) {
                    s.warnings.push(Warning {
                        line: before,
                        text: s.lines[before - 1].clone(),
                        why: format!("given again on line {n}"),
                    });
                }
                seen.retain(|(k, _)| *k != key);
                seen.push((key, n));
                s.apply(value);
            }
            Err(why) => s.warnings.push(warn(why.into())),
        }
    }
    s.warnings.sort_by_key(|w| w.line);
    s
}

/// The settings in `dir`'s file: every default when there is none; when it can't be read, every default and one
/// warning saying why.
pub fn load(dir: &Path) -> Settings {
    match std::fs::read_to_string(dir.join(FILE)) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => Settings {
            warnings: vec![Warning {
                line: 0,
                text: String::new(),
                why: format!("it can't be read ({e})"),
            }],
            ..Settings::default()
        },
    }
}

/// `text` written to `path` whole, replacing it: a partial file beside it, synced, then renamed over it.
fn write_replacing(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let partial = crate::safe_write::partial_path(path);
    let mut f = std::fs::File::create(&partial)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&partial, path)
}

impl Settings {
    fn apply(&mut self, v: Value) {
        match v {
            Value::Times(t) => self.times = t,
            Value::SlowCable(b) => self.slow_cable = b,
            Value::Port(p) => self.port = p,
            Value::PickerStart(p) => self.picker_start = p,
            Value::Countries(c) => self.countries = c,
        }
    }

    /// Change `key` to `value` (read as the file would be): the last line naming it is rewritten, or one appended,
    /// and any warning on that line goes. `Err` is why the value can't be used; nothing changes then.
    pub fn set(&mut self, key: Key, value: &str) -> Result<(), String> {
        self.apply(value_of(key, value.trim()).map_err(String::from)?);
        let line = format!("{} = {}", key.name(), self.value_text(key));
        let at = self
            .lines
            .iter()
            .rposition(|l| split(l).is_some_and(|(n, _)| Key::of(n) == Some(key)));
        match at {
            Some(i) => {
                self.lines[i] = line;
                self.warnings.retain(|w| w.line != i + 1);
            }
            None => self.lines.push(line),
        }
        Ok(())
    }

    /// What the file holds for `key`.
    pub fn value_text(&self, key: Key) -> String {
        match key {
            Key::Times => match self.times {
                Times::Local => "local",
                Times::Utc => "utc",
            }
            .into(),
            Key::SlowCable => if self.slow_cable { "on" } else { "off" }.into(),
            Key::Port => self.port.clone().unwrap_or_default(),
            Key::PickerStart => match &self.picker_start {
                PickerStart::Last => "last".into(),
                PickerStart::Folder(p) => p.display().to_string(),
            },
            Key::Countries => self.countries.join(", "),
        }
    }

    /// The file's text: every line as written, with its byte order mark and line endings.
    pub fn render(&self) -> String {
        if self.lines.is_empty() {
            return String::new();
        }
        let eol = if self.crlf { "\r\n" } else { "\n" };
        let mut out = String::new();
        if self.bom {
            out.push('\u{feff}');
        }
        out.push_str(&self.lines.join(eol));
        out.push_str(eol);
        out
    }

    /// Write the file in `dir` (made if missing), replacing it whole.
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        write_replacing(&dir.join(FILE), &self.render())
    }
}

/// The folder the file picker chose from last, when one was kept.
pub fn picker_last(dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dir.join(PICKER_LAST)).ok()?;
    let t = text.trim_end_matches(['\r', '\n']);
    (!t.is_empty()).then(|| PathBuf::from(t))
}

/// Keep `folder` as the one the file picker chose from last.
pub fn set_picker_last(dir: &Path, folder: &Path) -> std::io::Result<()> {
    write_replacing(&dir.join(PICKER_LAST), &format!("{}\n", folder.display()))
}

/// `p` with a leading `~` (alone, or `~/...`) as `home`; any other path as it is.
pub fn expand_home(p: &Path, home: Option<&Path>) -> PathBuf {
    match (p.strip_prefix("~"), home) {
        (Ok(rest), Some(h)) => h.join(rest),
        _ => p.to_path_buf(),
    }
}

impl Settings {
    /// The file could not be read at all (a warning on line 0): saving would replace what it holds.
    pub fn unreadable(&self) -> bool {
        self.warnings.iter().any(|w| w.line == 0)
    }
}

/// `what: value (from settings)`: the line a command prints when a setting changed what it does.
pub fn note(what: &str, value: &str) -> String {
    format!("{what}: {value} (from settings)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_when_empty() {
        let s = parse("");
        assert_eq!(
            (
                s.times,
                s.slow_cable,
                s.port.clone(),
                s.picker_start.clone(),
                s.countries.len(),
                s.warnings.len()
            ),
            (Times::Local, false, None, PickerStart::Last, 0, 0)
        );
    }

    #[test]
    fn reads_every_setting() {
        let s = parse(
            "# mine\ntimes = utc\nslow_cable = on\nport = /dev/cu.usbserial-10\npicker_start = /tmp/x\ncountries = New Zealand, Australia\n",
        );
        assert_eq!(s.times, Times::Utc);
        assert!(s.slow_cable);
        assert_eq!(s.port.as_deref(), Some("/dev/cu.usbserial-10"));
        assert_eq!(s.picker_start, PickerStart::Folder("/tmp/x".into()));
        assert_eq!(s.countries, ["New Zealand", "Australia"]);
        assert!(s.warnings.is_empty());
    }

    #[test]
    fn case_and_spaces() {
        let s = parse("  Times =  UTC  \nSLOW_CABLE=On");
        assert_eq!(s.times, Times::Utc);
        assert!(s.slow_cable);
        assert!(s.warnings.is_empty());
    }

    #[test]
    fn bad_lines_warn_and_keep_defaults() {
        let s = parse("tiems = utc\ntimes = sometimes\nno equals here\nslow_cable = maybe\n");
        assert_eq!(s.times, Times::Local);
        assert!(!s.slow_cable);
        let w: Vec<String> = s.warnings.iter().map(|w| w.to_string()).collect();
        assert_eq!(
            w,
            [
                r#"line 1 not used: "tiems = utc" (unknown name)"#,
                r#"line 2 not used: "times = sometimes" (local or utc)"#,
                r#"line 3 not used: "no equals here" (no "=")"#,
                r#"line 4 not used: "slow_cable = maybe" (off or on)"#,
            ]
        );
    }

    #[test]
    fn twice_the_last_counts_with_a_warning() {
        let s = parse("times = utc\ntimes = local\n");
        assert_eq!(s.times, Times::Local);
        assert_eq!(s.warnings.len(), 1);
        assert_eq!(s.warnings[0].line, 1);
        assert_eq!(s.warnings[0].why, "given again on line 2");
    }

    #[test]
    fn set_rewrites_only_that_line() {
        let mut s = parse("# keep me\nzzz = 1\ntimes = local\n\nslow_cable = off\n");
        s.set(Key::Times, "utc").unwrap();
        assert_eq!(
            s.render(),
            "# keep me\nzzz = 1\ntimes = utc\n\nslow_cable = off\n"
        );
        s.set(Key::Countries, "NZ, Australia").unwrap();
        assert!(
            s.render()
                .ends_with("slow_cable = off\ncountries = NZ, Australia\n")
        );
        assert_eq!(s.set(Key::SlowCable, "maybe"), Err("off or on".into()));
        assert_eq!(s.value_text(Key::Times), "utc");
        assert_eq!(s.value_text(Key::Countries), "NZ, Australia");
    }

    #[test]
    fn set_clears_the_warning_on_its_line() {
        let mut s = parse("slow_cable = maybe\n");
        assert_eq!(s.warnings.len(), 1);
        s.set(Key::SlowCable, "on").unwrap();
        assert!(s.warnings.is_empty());
        assert_eq!(s.render(), "slow_cable = on\n");
    }

    #[test]
    fn crlf_and_bom_are_read_and_kept() {
        let mut s = parse("\u{feff}times = utc\r\nslow_cable = on\r\n");
        assert_eq!(s.times, Times::Utc);
        assert!(s.slow_cable);
        s.set(Key::SlowCable, "off").unwrap();
        assert_eq!(s.render(), "\u{feff}times = utc\r\nslow_cable = off\r\n");
    }

    #[test]
    fn empty_values_are_the_defaults() {
        let s = parse("port =\ncountries =\npicker_start = last\n");
        assert_eq!(
            (s.port.clone(), s.countries.len(), s.picker_start.clone()),
            (None, 0, PickerStart::Last)
        );
        assert!(s.warnings.is_empty());
        assert_eq!(s.value_text(Key::PickerStart), "last");
        assert_eq!(s.value_text(Key::Port), "");
    }

    #[test]
    fn a_leading_tilde_is_the_home_dir() {
        let home = Path::new("/home/op");
        assert_eq!(
            expand_home(Path::new("~/radio"), Some(home)),
            PathBuf::from("/home/op/radio")
        );
        assert_eq!(
            expand_home(Path::new("~"), Some(home)),
            PathBuf::from("/home/op")
        );
        assert_eq!(
            expand_home(Path::new("/abs/~x"), Some(home)),
            PathBuf::from("/abs/~x")
        );
        assert_eq!(
            expand_home(Path::new("~other/x"), Some(home)),
            PathBuf::from("~other/x")
        );
        assert_eq!(
            expand_home(Path::new("~/radio"), None),
            PathBuf::from("~/radio")
        );
    }

    #[test]
    fn comments_and_blank_lines_are_not_warned() {
        let s = parse("# a comment\n\n   \n  # indented\n");
        assert!(s.warnings.is_empty());
    }
}
