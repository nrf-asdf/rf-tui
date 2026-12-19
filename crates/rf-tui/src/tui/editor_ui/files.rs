//! Open, save and write the codeplug (spec §5.5), the draft offered at start, and the question before quitting with
//! unsaved edits.
//!
//! - **Open**: `o` runs `codeplug read` on the worker into `<codeplugs>/<stamp>-from-radio.bin` and opens that file:
//!   from the port picked on the Radio tab, or with none picked the one radio a search of the DM-32 cable ports finds
//!   (several: "which radio?"; none, or a picked radio that cannot be read: the file picker, saying why). `f` opens the
//!   file picker; the file it chooses is opened. Either way through [`Editor::open_path`] (ruling R19).
//! - **Save**: refused while the model is keys missing (ruling R17) or has errors in the six tables; errors elsewhere
//!   ask first; never over a file without a y/n.
//! - **Write**: refused while the model is keys missing or has errors in the six tables, an operation runs, no port is
//!   picked, or the radio is read-only. The image comes from [`Editor::encode_for_write`] and nothing else (ruling
//!   R18), is saved to `<codeplugs>/<stamp>-to-radio.bin`, and `codeplug write --port P --file <that>` runs on the
//!   worker with every gate: its plan and `write N` question arrive in the log and the input line. Never `--yes`.
//!   `--family` is the model's family (unless the image shows no sign of either, ruling R18), so a codeplug of the
//!   other family than the radio's runs the migration check, whose class (a) hits ask `clear N` first.
//! - **The family** a codeplug is opened as: the radio's for a read from it; for a file the family its signs show, the
//!   radio's when it shows neither; asked ([`Question::OpenFamily`]) when that leaves it open (spec 8.2-8.3).
//!
//! `<codeplugs>` is `<data_dir>/codeplugs`, or `<data_dir>/sim/codeplugs` on a simulated session.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use dm32_codeplug::Family;
use dm32_codeplug::family::{ImageFamily, image_family};
use dm32_codeplug::image::Image;

use crate::app::{App, InputLine, Job, Modal, PickTarget, Tab};
use crate::codeplug_cmd::{
    CodeplugCmd, CodeplugDone, FamilyArg, ReadArgs, WriteArgs, WriteOutcome, classify_file,
    codeplug_readable, codeplug_size_ok, family_title,
};
use crate::compat::{Access, Area, ReadOnlyReason, codeplug_family, describe, radio_family};
use crate::radio_search::Found;
use crate::tui::editor::{
    Draft, Editor, EditorSource, WriteImageError, create_private_dir, file_stamp, save_image,
    utc_stamp,
};
use crate::tui::file_picker::{FilePicker, PickerConfig, Shortcut};
use crate::tui::flasher::{NO_PORT, StepResult, uid_dir_label};
use crate::tui::paths::typed_path;
use crate::tui::radio_choice::RadioChoice;

use super::{CodeplugJob, CodeplugView, Question, Typing, WriteForm, data_base, drafts_dir, flush};

/// Save refused for a keys-missing model (ruling R17).
pub const NO_KEYS_SAVE: &str = "not saved: the draft has no key bytes; open from the radio, then redo your edits (the \
                                draft keeps them meanwhile)";
/// Open refused while the Codeplug tab's read or write runs.
pub const CODEPLUG_BUSY: &str = "the codeplug is being read or written: wait for it to finish";

/// `<data_dir>/codeplugs`, or `<data_dir>/sim/codeplugs` on a simulated session.
pub fn codeplugs_dir(app: &App) -> Option<PathBuf> {
    Some(data_base(app)?.join("codeplugs"))
}

fn say(app: &mut App, m: impl Into<String>) {
    app.codeplug.message = Some(m.into());
}

/// `dir`, made if missing (0700): the codeplugs directory before a file is put in it.
fn ensure_dir(dir: Option<PathBuf>) -> Result<PathBuf, String> {
    let dir = dir.ok_or("no data dir (no home directory)")?;
    create_private_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// `<dir>/<stamp><tail>`, or `<dir>/<stamp>-2<tail>` (and on) when that is taken (or its `.partial` is): two reads
/// or writes in one second each get a file.
fn stamped(dir: &Path, now: SystemTime, tail: &str) -> PathBuf {
    let stamp = file_stamp(now);
    (1..)
        .map(|n| match n {
            1 => dir.join(format!("{stamp}{tail}")),
            n => dir.join(format!("{stamp}-{n}{tail}")),
        })
        .find(|p| {
            std::fs::symlink_metadata(p).is_err()
                && std::fs::symlink_metadata(crate::safe_write::partial_path(p)).is_err()
        })
        .expect("an unused name")
}

/// How [`replace_editor`] got its editor.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Replace {
    /// Opened from the radio or a file.
    Opened,
    /// The draft, restored.
    Restored,
}

fn open_line(app: &mut App, typing: Typing, text: String) {
    app.input = InputLine { open: true, text };
    app.codeplug.edit = Some(typing);
}

/// A new editor in place of the old one: the view starts over (a field being typed into the old one is dropped with
/// its input line), no draft is due for it. An opened codeplug (`Opened`) in place of a dirty model clears the draft:
/// the user said yes to dropping those edits (`Question::OpenDirty`), and a draft left behind would be offered at the
/// next start as if they were wanted. A restored draft keeps its files (they are the model until the next edit).
fn replace_editor(app: &mut App, ed: Editor, message: String, how: Replace) {
    if app.codeplug.editing() {
        app.input = InputLine::default();
    }
    let discarded = app.editor.as_ref().is_some_and(Editor::dirty);
    if how == Replace::Opened && discarded {
        clear_draft(app);
    }
    app.editor = Some(ed);
    let draft_error = app.codeplug.draft_error.take();
    app.codeplug = CodeplugView {
        message: Some(message),
        draft_error,
        ..CodeplugView::default()
    };
}

// --- open ---

/// `o` or `f`, after the busy and unsaved-edits checks: what it opens from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenFrom {
    /// `o`: the radio on the picked port, else the one a search finds, else the file picker.
    Radio,
    /// `f`: the file picker.
    File,
}

/// Said while the Codeplug tab's search for a radio runs.
pub const SEARCHING: &str = "looking for a radio: wait for it to finish";

/// `o` or `f`: refused while the tab's read, write or search runs; a question first when the model has unsaved
/// edits; then [`open_from`].
pub(super) fn open(app: &mut App, from: OpenFrom) {
    if let Some(why) = codeplug_busy(app) {
        say(app, why);
    } else if app.editor.as_ref().is_some_and(|e| e.dirty()) {
        app.codeplug.question = Some(Question::OpenDirty(from));
    } else {
        open_from(app, from);
    }
}

/// Why `o` and `f` are refused now: the tab's own read or write ([`CODEPLUG_BUSY`]) or its search ([`SEARCHING`]).
fn codeplug_busy(app: &App) -> Option<&'static str> {
    match app.op.as_ref().map(|r| &r.job) {
        Some(Job::Codeplug(_)) => Some(CODEPLUG_BUSY),
        Some(Job::FindRadio { .. }) => Some(SEARCHING),
        _ => None,
    }
}

/// `o` or `f` with nothing in the way (the unsaved edits answered): `f` the file picker; `o` the picked port's
/// radio when it can be read, the picker saying why when it cannot (no other port is searched: §5.1-4), and a search
/// on the worker when no port is picked.
pub(super) fn open_from(app: &mut App, from: OpenFrom) {
    if from == OpenFrom::File {
        return open_picker(app, None);
    }
    let Some(port) = app.port.clone() else {
        return match app.start_find_radio() {
            Ok(()) => say(app, "looking for a radio on the DM-32 cable"),
            Err(e) => say(app, e),
        };
    };
    let readable = match &app.firmware {
        Some(fw) => codeplug_readable(fw),
        None => Err("it was not identified".to_string()),
    };
    match readable {
        Ok(()) => open_radio(app),
        Err(why) => {
            let m = format!(
                "the radio on {port} can't be read: {why}; press f for a file, or pick another port on the Radio tab"
            );
            say(app, m.clone());
            open_picker(app, Some(m));
        }
    }
}

/// The file picker over the tab, for the codeplug to open; `note` says why it opened.
fn open_picker(app: &mut App, note: Option<String>) {
    let picker = FilePicker::open(codeplug_picker(app, note));
    app.modal = Some(Modal::File {
        picker,
        target: PickTarget::EditorOpen,
    });
}

/// The file picker's settings for a codeplug: the codeplugs folder (else the data dir, else home), shortcuts to the
/// backups and home, files of a length the editor opens ([`codeplug_size_ok`]; Ctrl+A shows all), the names rf-tui
/// gives files labelled, and chip-UID folders drawn masked ([`radio_label`]).
pub fn codeplug_picker(app: &App, note: Option<String>) -> PickerConfig {
    let base = data_base(app);
    let home = std::env::home_dir();
    let mut shortcuts = Vec::new();
    if let Some(b) = &base {
        shortcuts.push(Shortcut {
            label: "backups (by radio)".into(),
            path: b.join("radios"),
        });
        shortcuts.push(Shortcut {
            label: "unsorted backups".into(),
            path: b.join("unsorted").join("backups"),
        });
    }
    if let Some(h) = &home {
        shortcuts.push(Shortcut {
            label: "home".into(),
            path: h.clone(),
        });
    }
    let (start, start_note) = super::picker_start(
        app,
        codeplugs_dir(app).unwrap_or_else(|| PathBuf::from(".")),
    );
    PickerConfig {
        title: "Open a codeplug".into(),
        start,
        what: "codeplugs".into(),
        fallback: base.into_iter().chain(home.clone()).collect(),
        shortcuts,
        show: Box::new(|_, len| codeplug_size_ok(len)),
        label_file: Box::new(codeplug_label),
        label_dir: Box::new(uid_dir_label),
        home,
        typed: String::new(),
        note: super::join_notes(note, start_note),
    }
}

/// The kind of file rf-tui saved, by the name it gives it.
fn codeplug_label(p: &Path) -> Option<String> {
    let name = p.file_name()?.to_str()?;
    let label = if name.starts_with("codeplug-before-write-") {
        "backup before write"
    } else if name.ends_with("-from-radio.bin") {
        "from radio"
    } else if name.ends_with("-to-radio.bin") {
        "to radio"
    } else {
        return None;
    };
    Some(label.into())
}

/// The file picker chose `path` for the Codeplug tab: opened as a typed path was.
pub fn file_picked(app: &mut App, path: &Path) {
    if let Some(why) = codeplug_busy(app) {
        return say(app, why);
    }
    open_file(app, path);
}

/// "Which radio?" chose one (the app has made it the picked port): its codeplug is read.
pub fn radio_picked(app: &mut App) {
    open_radio(app);
}

/// The search ended (`errors`: what its worker said on stderr, when it failed): one radio is made the picked port,
/// as the Radio tab would, and read; several ask which; none opens the file picker saying why.
pub fn radio_found(app: &mut App, found: Found, errors: Vec<String>) {
    let Found {
        mut radios,
        refused,
        other_adapters,
    } = found;
    // never in place of a port picked on the Radio tab (§5.1-4; the Radio tab refuses a pick while the search runs)
    if let Some(port) = &app.port {
        return say(
            app,
            format!("the port {port} was picked meanwhile: o reads its radio"),
        );
    }
    // the settings' preferred port, when it is among several: taken without the question
    let preferred = app.settings.port.as_deref();
    if radios.len() > 1
        && let Some(i) = radios
            .iter()
            .position(|c| Some(c.port.as_str()) == preferred)
    {
        let c = radios.swap_remove(i);
        app.take_radio(c.port, c.firmware);
        return open_radio(app);
    }
    if radios.len() == 1 {
        let c = radios.remove(0);
        app.take_radio(c.port, c.firmware);
        return open_radio(app);
    }
    if !radios.is_empty() {
        say(app, format!("{} radios found: which one?", radios.len()));
        app.modal = Some(Modal::Radio {
            choice: RadioChoice::open("Which radio? Its codeplug is read".into(), radios),
            target: PickTarget::EditorOpen,
        });
        return;
    }
    let note = if !errors.is_empty() {
        format!("the search for a radio failed: {}", errors.join("; "))
    } else if !refused.is_empty() {
        refused
            .iter()
            .map(|r| format!("{}: {}", r.port, r.why))
            .collect::<Vec<_>>()
            .join("; ")
    } else if other_adapters.is_empty() {
        "no DM-32 cable found".to_string()
    } else {
        format!(
            "no DM-32 cable found; other serial adapters: {} — pick one on the Radio tab to use it",
            other_adapters.join(", ")
        )
    };
    say(app, note.clone());
    open_picker(app, Some(note));
}

/// How a codeplug being opened is read: as a family, or the user is asked which (why).
enum OpenAs {
    Family(Family),
    Ask(String),
}

/// The family a codeplug is opened as (spec 8.2-8.3). Read from the radio (`from_radio`): the radio's family, which
/// one of an unknown family does not give (asked). A file: the family its signs show; with no sign of either (a plain
/// FM/DMR codeplug), the connected radio's when it has a known family, else asked; with signs of both, asked. Never
/// the fork's by default: a codeplug read with the wrong family's meanings shows wrong kinds, keys and power.
fn open_as(app: &App, image: &Image, from_radio: bool) -> OpenAs {
    let radio = codeplug_family(app.firmware.as_ref().and_then(radio_family));
    if from_radio {
        return match radio {
            Some(f) => OpenAs::Family(f),
            None => OpenAs::Ask(
                "this build cannot tell which firmware family the radio runs (the DM32-nxdn-p25 fork or upstream \
                 RadioFoundry)"
                    .into(),
            ),
        };
    }
    match (image_family(image), radio) {
        (ImageFamily::Fork { .. }, _) => OpenAs::Family(Family::Fork),
        (ImageFamily::Upstream { .. }, _) => OpenAs::Family(Family::Upstream),
        (ImageFamily::Neutral, Some(f)) => OpenAs::Family(f),
        (ImageFamily::Neutral, None) => OpenAs::Ask(
            "the file shows no sign of either firmware family (a plain FM/DMR codeplug reads the same in both but for \
             a few record bytes), and no radio of a known family is connected"
                .into(),
        ),
        (ImageFamily::Mixed { fork, upstream }, _) => OpenAs::Ask(format!(
            "the file holds signs of both firmware families ({fork} of the fork's, {upstream} of upstream's)"
        )),
    }
}

/// Opens `source` read as `open_as` says, or asks which family ([`Question::OpenFamily`]). `Ok` the message (opened,
/// or asked), `Err` why it was not opened.
fn open_source(app: &mut App, source: EditorSource, from_radio: bool) -> Result<String, String> {
    let (image, _) = load_source(&source)?;
    match open_as(app, &image, from_radio) {
        OpenAs::Family(f) => open_with(app, source, f),
        OpenAs::Ask(why) => {
            app.codeplug.question = Some(Question::OpenFamily {
                source: source.clone(),
                why,
            });
            Ok(format!(
                "{}: which firmware family? (the Codeplug tab asks)",
                source.describe()
            ))
        }
    }
}

/// The image `source` names, loaded as `codeplug --file` loads it.
fn load_source(source: &EditorSource) -> Result<(Image, Option<String>), String> {
    let p = source.image_path();
    let bytes = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    classify_file(&bytes).map_err(|e| format!("{}: {e}", p.display()))
}

/// Opens `source` read as `family`, in place of the open codeplug: `Ok` the message, `Err` the loader's.
fn open_with(app: &mut App, source: EditorSource, family: Family) -> Result<String, String> {
    let (ed, warning) = Editor::open_path(source.clone(), family)?;
    let mut m = match &source {
        EditorSource::Radio { .. } => "opened the codeplug read from the radio".to_string(),
        _ => format!("opened {}", source.image_path().display()),
    };
    if family != open_default(app) {
        m.push_str(&format!(" as {}'s", family_title(family)));
    }
    if let Some(w) = warning {
        m.push_str(&format!(" (warning: {w})"));
    }
    replace_editor(app, ed, m.clone(), Replace::Opened);
    Ok(m)
}

/// The family a codeplug opened goes without saying: the connected radio's, else the fork's.
fn open_default(app: &App) -> Family {
    codeplug_family(app.firmware.as_ref().and_then(radio_family)).unwrap_or(Family::Fork)
}

/// f or u at [`Question::OpenFamily`]: `source` opened as `family`.
pub(super) fn open_family_answered(app: &mut App, source: EditorSource, family: Family) {
    if matches!(source, EditorSource::Draft { .. }) {
        return restore_draft_as(app, family);
    }
    match open_with(app, source, family) {
        Ok(m) => say(app, m),
        Err(e) => say(app, format!("not opened: {e}; the codeplug is unchanged")),
    }
}

fn open_file(app: &mut App, path: &Path) {
    // a full path, so a draft of it finds it again whatever the directory the next start runs in
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    // the draft is a model without its key bytes: opened as a file it would be a normal codeplug (ruling R17)
    if is_a_draft(app, &path) {
        say(
            app,
            "that is the draft, which has no key bytes: it is offered at start, not opened as a file",
        );
        return;
    }
    match open_source(app, EditorSource::File(path), false) {
        Ok(m) => say(app, m),
        Err(e) => say(app, format!("not opened: {e}; the codeplug is unchanged")),
    }
}

/// `path` (canonical) is in a drafts directory, the real session's or the simulated one's (either can be reached from
/// the other), or holds the same bytes as one of their `current.bin` (a copy).
fn is_a_draft(app: &App, path: &Path) -> bool {
    let Some(base) = app
        .data_dir
        .clone()
        .or_else(crate::gates::flash::default_data_dir)
    else {
        return false;
    };
    let bytes = std::fs::read(path).ok();
    [
        base.join("drafts"),
        base.join(crate::flash_cmd::SIM_DIR).join("drafts"),
        base.join(crate::flash_cmd::SIM_DIR_UPSTREAM).join("drafts"),
    ]
    .iter()
    .any(|d| {
        let canon = std::fs::canonicalize(d).unwrap_or_else(|_| d.clone());
        let draft = std::fs::read(canon.join("current.bin")).ok();
        path.starts_with(&canon) || path.starts_with(d) || (bytes.is_some() && bytes == draft)
    })
}

fn open_radio(app: &mut App) {
    let Some(port) = app.port.clone() else {
        say(app, NO_PORT);
        return;
    };
    if let Err(e) = app.not_busy() {
        say(app, e);
        return;
    }
    let dir = match ensure_dir(codeplugs_dir(app)) {
        Ok(d) => d,
        Err(e) => return say(app, format!("not read: {e}")),
    };
    let now = SystemTime::now();
    let out = stamped(&dir, now, "-from-radio.bin");
    let job = CodeplugJob::Read {
        out: out.clone(),
        at: utc_stamp(now),
        rev: app.editor.as_ref().map(Editor::revision),
    };
    let cmd = CodeplugCmd::Read(ReadArgs {
        port,
        out,
        cps: false,
    });
    match app.start_codeplug(cmd, job) {
        Ok(()) => say(
            app,
            "reading the codeplug from the radio (the Flasher tab's log shows it)",
        ),
        Err(e) => say(app, e),
    }
}

// --- save ---

/// Why the model cannot be saved, if it cannot.
fn save_refusal(ed: &Editor) -> Option<String> {
    if ed.keys_missing() {
        return Some(NO_KEYS_SAVE.into());
    }
    let n = ed.editable_errors();
    (n > 0).then(|| format!("not saved: {n} error(s) in the tables; p lists them"))
}

/// `s`: where to save (a question first when there are errors 8a1 cannot fix).
pub(super) fn save(app: &mut App) {
    let Some(ed) = &app.editor else { return };
    if let Some(why) = save_refusal(ed) {
        return say(app, why);
    }
    match ed.other_errors() {
        0 => save_prompt(app),
        n => app.codeplug.question = Some(Question::SaveOtherErrors(n)),
    }
}

pub(super) fn save_prompt(app: &mut App) {
    let default = codeplugs_dir(app)
        .map(|d| {
            d.join(format!("{}.bin", file_stamp(SystemTime::now())))
                .display()
                .to_string()
        })
        .unwrap_or_default();
    open_line(app, Typing::Save, default);
}

/// Enter on the Save line: a file that is there asks first.
pub(super) fn save_entered(app: &mut App) {
    let text = std::mem::take(&mut app.input.text);
    if text.trim().is_empty() {
        say(app, "type the path to save the image to");
        return;
    }
    app.input = InputLine::default();
    app.codeplug.edit = None;
    let path = typed_path(&text).unwrap_or_default();
    if std::fs::symlink_metadata(&path).is_ok() {
        app.codeplug.question = Some(Question::Overwrite(path));
    } else {
        save_to(app, &path, false);
    }
}

/// Encode and save to `path` (over a file there only when `replace`): the model is then saved, the draft cleared.
pub(super) fn save_to(app: &mut App, path: &Path, replace: bool) {
    let in_codeplugs = codeplugs_dir(app).is_some_and(|d| path.parent() == Some(d.as_path()));
    let Some(ed) = &app.editor else { return };
    if let Some(why) = save_refusal(ed) {
        return say(app, why);
    }
    let image = match ed.encode() {
        Ok(i) => i,
        Err(e) => return say(app, format!("not saved: {e}; the edits are kept")),
    };
    if in_codeplugs && let Err(e) = ensure_dir(codeplugs_dir(app)) {
        return say(app, format!("not saved: {e}"));
    }
    if let Err(e) = save_image(path, &image, replace) {
        return say(app, format!("not saved: {e}"));
    }
    if let Some(ed) = &mut app.editor {
        ed.mark_saved();
    }
    clear_draft(app);
    say(app, format!("saved to {}", path.display()));
}

/// The model is saved or written: no draft is kept or due.
fn clear_draft(app: &mut App) {
    if let Some(dir) = drafts_dir(app) {
        Draft { dir }.clear();
    }
    app.codeplug.draft_due = false;
}

// --- write ---

/// Why the model cannot be written to the radio now, if it cannot. Keys missing first: nothing makes such a model
/// writable but reading the radio again.
fn write_refusal(app: &App) -> Option<String> {
    let ed = app.editor.as_ref()?;
    if ed.keys_missing() {
        return Some(format!("not written: {}", WriteImageError::KeysMissing));
    }
    let n = ed.editable_errors();
    if n > 0 {
        return Some(format!(
            "not written: {n} error(s) in the tables; p lists them"
        ));
    }
    if app.op.is_some() {
        return Some(crate::app::OP_RUNNING.into());
    }
    if app.identifying.is_some() {
        return Some(crate::app::IDENTIFYING.into());
    }
    if app.fetching.is_some() {
        return Some(crate::tui::picker::DOWNLOADING.into());
    }
    if app.port.is_none() {
        return Some(NO_PORT.into());
    }
    match &app.access {
        None => {
            Some("not written: the radio is not identified; pick the port on the Radio tab".into())
        }
        Some(Access::ReadWrite) => None,
        // an upstream build not on the known-good list: the write's gates run the round-trip fallback and ask for
        // the word `unknown` on the input line (the other areas keep refusing; this is the codeplug's)
        Some(Access::ReadOnly(ReadOnlyReason::NotKnownGood {
            area: Area::Codeplug,
            ..
        })) => None,
        Some(a) => Some(format!("not written: {}", describe(a))),
    }
}

/// `w`: the write's options, then Run.
pub(super) fn write(app: &mut App) {
    match write_refusal(app) {
        Some(why) => say(app, why),
        None => app.codeplug.write = Some(WriteForm::default()),
    }
}

/// Run on the write's options: the image from [`Editor::encode_for_write`], saved, then `codeplug write` on the
/// worker. Everything is checked again: the state may have changed while the options were shown.
pub(super) fn run_write(app: &mut App) {
    let Some(form) = app.codeplug.write.take() else {
        return;
    };
    if let Some(why) = write_refusal(app) {
        return say(app, why);
    }
    let (Some(ed), Some(port)) = (&app.editor, app.port.clone()) else {
        return;
    };
    let rev = ed.revision();
    // the one encode that reaches a write (ruling R18)
    let image = match ed.encode_for_write() {
        Ok(i) => i,
        Err(e) => return say(app, format!("not written: {e}; the edits are kept")),
    };
    let dir = match ensure_dir(codeplugs_dir(app)) {
        Ok(d) => d,
        Err(e) => return say(app, format!("not written: {e}")),
    };
    // the family the model is read as goes with it, unless the image shows no sign of either: then its provenance is
    // unknown and the gate checks it as if made for the other family than the radio's (ruling R18)
    let family =
        (image_family(&image) != ImageFamily::Neutral).then(|| FamilyArg::from(ed.cp().family()));
    let file = stamped(&dir, SystemTime::now(), "-to-radio.bin");
    if let Err(e) = save_image(&file, &image, false) {
        return say(app, format!("not written: {e}"));
    }
    let cmd = CodeplugCmd::Write(WriteArgs {
        port,
        file: Some(file.clone()),
        keep_identity: form.keep_identity,
        backup: None,
        dry_run: false,
        yes: false,
        expect_plan: None,
        replace_keys: form.replace_keys,
        touch: None,
        cps: false,
        family,
        accept_clear_transmit: false,
        accept_unknown_build: false,
    });
    match app.start_codeplug(cmd, CodeplugJob::Write { image: file, rev }) {
        Ok(()) => say(
            app,
            "writing: a fresh backup, then the plan and its `write N` question on the Flasher tab",
        ),
        Err(e) => say(app, e),
    }
}

// --- the operation's end ---

/// The Codeplug tab's read or write ended (called by [`App::drain_events`]): open what was read; after a write the
/// radio holds (`Written`, `AlreadyHeld`) the model saved, its source is that image, the draft is cleared. The
/// result is said on this tab and above the Flasher tab's log (where the write's question was answered).
pub fn op_done(app: &mut App, job: CodeplugJob, done: CodeplugDone, errors: Vec<String>) {
    let (text, ok) = match job {
        CodeplugJob::Read { out, at, rev } => read_done(app, out, at, rev, done.code),
        CodeplugJob::Write { image, rev } => write_done(app, image, rev, done),
    };
    app.flasher.result = Some(StepResult {
        text: text.clone(),
        errors: if ok { Vec::new() } else { errors },
        ok,
    });
    say(app, text);
}

fn read_done(
    app: &mut App,
    out: PathBuf,
    at: String,
    rev: Option<u64>,
    code: i32,
) -> (String, bool) {
    if code != 0 {
        return (
            format!(
                "the read failed (exit {code}): the Flasher tab's log says why; the codeplug is unchanged"
            ),
            false,
        );
    }
    // a question the user has not answered yet (a delete, the draft, quit) is never replaced by the read's
    if app.codeplug.question.is_some() {
        return (
            format!(
                "read into {}, not opened: answer the question on the Codeplug tab first (f opens it)",
                out.display()
            ),
            true,
        );
    }
    if app.editor.as_ref().map(Editor::revision) != rev {
        return (
            format!(
                "read into {}, not opened: the codeplug was edited while it was read (f opens it)",
                out.display()
            ),
            true,
        );
    }
    match open_source(app, EditorSource::Radio { at, image: out }, true) {
        Ok(m) => (m, true),
        Err(e) => (format!("read, but not opened: {e}"), false),
    }
}

fn write_done(app: &mut App, image: PathBuf, rev: u64, done: CodeplugDone) -> (String, bool) {
    let what = match done.outcome {
        Some(WriteOutcome::Written { sectors }) => {
            format!("written: {sectors} sector(s), verified; the radio holds the codeplug")
        }
        Some(WriteOutcome::AlreadyHeld) => {
            "the radio already holds this codeplug: nothing written".into()
        }
        Some(WriteOutcome::DryRun) => {
            return (
                "dry run: nothing was written; the edits are kept".into(),
                true,
            );
        }
        Some(WriteOutcome::Refused) | None => {
            return (
                format!(
                    "not written (exit {}): the Flasher tab's log says why; the edits are kept",
                    done.code
                ),
                false,
            );
        }
    };
    let Some(ed) = &mut app.editor else {
        return (what, true);
    };
    let source = EditorSource::Radio {
        at: utc_stamp(SystemTime::now()),
        image,
    };
    let mut text = what;
    if let Err(e) = ed.set_source(source) {
        text.push_str(&format!(
            " (its image could not be read back as the source: {e})"
        ));
    }
    ed.mark_saved_at(rev);
    if ed.dirty() {
        // edited while it was written: the draft keeps those edits, now against the image written
        app.codeplug.draft_due = true;
        text.push_str("; the edits made meanwhile are not on the radio");
    } else {
        clear_draft(app);
    }
    (text, true)
}

// --- start and quit ---

/// At start: a draft on disk asks whether to restore it (on the Codeplug tab).
pub fn offer_draft(app: &mut App) {
    let Some(info) = drafts_dir(app).and_then(|dir| Draft { dir }.offer()) else {
        return;
    };
    app.tab = Tab::Codeplug;
    app.codeplug.question = Some(Question::RestoreDraft(info));
}

/// `y` to the draft: the editor it holds (secrets back from the source image when it can).
pub(super) fn restore_draft(app: &mut App) {
    let Some(dir) = drafts_dir(app) else { return };
    let draft = Draft { dir };
    // a draft that records no family is not read as the fork's: the editor's own f / u question asks
    if draft.offer().is_some_and(|i| i.needs_family)
        && let Some(from) = draft.source()
    {
        app.codeplug.question = Some(Question::OpenFamily {
            source: EditorSource::Draft {
                from: Box::new(from),
            },
            why: "the draft records no firmware family (it was saved by an older rf-tui)".into(),
        });
        return;
    }
    restored(app, draft.restore());
}

/// f or u to a draft that records no family.
fn restore_draft_as(app: &mut App, family: Family) {
    let Some(dir) = drafts_dir(app) else { return };
    restored(app, (Draft { dir }).restore_as(family));
}

fn restored(app: &mut App, r: Result<Editor, String>) {
    match r {
        Ok(ed) => {
            let m = if ed.keys_missing() {
                "draft restored without key bytes: it can be edited, not saved or written; open from the radio, then \
                 redo the edits"
            } else {
                "draft restored with its key bytes"
            };
            replace_editor(app, ed, m.into(), Replace::Restored);
        }
        Err(e) => say(app, format!("the draft could not be restored: {e}")),
    }
}

/// Quitting with unsaved edits asks first (on the Codeplug tab), after saving the draft (again, when the last save
/// failed): it is on disk whatever the answer, or the question says it is not. A second quit at that question quits.
/// `true`: asked (the app does not quit yet).
pub fn ask_quit(app: &mut App) -> bool {
    if !app.editor.as_ref().is_some_and(|e| e.dirty())
        || app.codeplug.question == Some(Question::Quit)
    {
        return false;
    }
    if app.codeplug.draft_error.is_some() {
        app.codeplug.draft_due = true;
    }
    flush(app);
    if app.codeplug.editing() {
        app.codeplug.edit = None;
        app.input = InputLine::default();
    }
    app.codeplug.write = None;
    // the picker would take the answer's keys; its unsaved choice is dropped as a field being typed is
    app.codeplug.picker = None;
    app.tab = Tab::Codeplug;
    app.codeplug.question = Some(Question::Quit);
    true
}
