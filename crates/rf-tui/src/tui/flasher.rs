//! The Flasher tab's state and keys (stage 7b, spec §3.2): the steps, a form per step, the saved backups, and the
//! result line an operation ends with. A form only builds the `FlashCmd` clap would build from the same flags and
//! hands it to [`App::start_chain`]; every check is the flash code's own (`flash check` first for an install, then the
//! gates with their typed words). Rendering is in [`super::flasher_ui`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use dm32_flash::bundle::{Calibration, open_bundle};
use serde_json::Value;

use crate::app::{Action, App, Modal, PickTarget};
use crate::data_dir::{radio_backups, unsorted_backups};
use crate::flash_cmd::{
    BackupArgs, CheckArgs, FlashCmd, RecoverArgs, RestoreArgs, VerifyArgs, WriteArgs,
};
use crate::gates::flash::{EXIT_NOT_CONFIRMED_AFTER, Flashed, default_data_dir};
use crate::gates::{EXIT_NOT_CONFIRMED, EXIT_REFUSED, EXIT_USAGE, EXIT_WRITE_FAILED};
use crate::tui::editor_ui::data_base;
use crate::tui::file_picker::{FilePicker, PickerConfig, Shortcut};
use crate::tui::op::EXIT_PANICKED;
use crate::tui::paths::typed_path;
use crate::tui::picker::{self, Picked, Picker};
use dm32_proto::version::RadioFamily;

/// What every step says, and does instead of running, while no port has been picked.
pub const NO_PORT: &str = "pick a port on the Radio tab first";
/// The log keeps at most this many lines; older ones are dropped and counted.
pub const LOG_CAP: usize = 5000;
/// PgUp / PgDn move the log by this many lines.
pub const LOG_PAGE: usize = 10;
/// How many of an operation's last error lines a failed step's result shows.
pub const RESULT_ERRORS: usize = 3;

/// The Flasher tab's steps, in the order they are listed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Backup,
    Install,
    Restore,
    Recover,
    Verify,
    /// The saved backups (read-only): Enter on one takes it to Restore.
    Backups,
}

impl Step {
    pub const ALL: [Step; 6] = [
        Step::Backup,
        Step::Install,
        Step::Restore,
        Step::Recover,
        Step::Verify,
        Step::Backups,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Step::Backup => "Backup",
            Step::Install => "Install",
            Step::Restore => "Restore",
            Step::Recover => "Recover",
            Step::Verify => "Verify",
            Step::Backups => "Backups",
        }
    }
}

/// Where the keys go on the Flasher tab: the step list, or the selected step's form (the rows, on Backups).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Focus {
    #[default]
    Steps,
    Form,
}

/// One row of a form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    DataFlash,
    ViaRom,
    SlowCable,
    /// Install: where the image comes from.
    Source,
    /// Install from a release: the release and firmware picked (Enter opens the picker).
    Release,
    /// Install, Verify: the `.bin`.
    Image,
    /// Install, Recover, Verify: the release manifest (optional).
    Manifest,
    /// Install, Restore: `new backup` (`--backup`) or an existing bundle (`--use-backup`, which asks `use NAME`).
    Backup,
    /// Restore: the bundle restored.
    Bundle,
    /// Recover: the image or bundle the journal records.
    File,
    /// Recover: `--use-backup`.
    UseBackup,
    Run,
    /// Install with an existing bundle: `--dry-run --use-backup`, the plan and nothing written.
    PlanOnly,
}

/// Install's source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Source {
    /// A `.bin` (and optionally its manifest) typed in as paths.
    #[default]
    CustomFile,
    /// A firmware of one of the fork's GitHub releases, downloaded and checked into the cache.
    ForkRelease,
    /// A firmware of one of upstream RadioFoundry's GitHub releases, downloaded and checked into the cache.
    UpstreamRelease,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::CustomFile => "custom file",
            Source::ForkRelease => "release (the fork's GitHub releases)",
            Source::UpstreamRelease => "release (upstream RadioFoundry's GitHub releases)",
        }
    }

    /// The release sources are the fork's and upstream's; a custom file has none.
    pub fn is_release(self) -> bool {
        self != Source::CustomFile
    }

    /// The source Enter on `source` goes to: the radio's family's release first, then the custom file, then the other
    /// family's release (the first Enter, from the untouched form, lands on the radio's own). A radio whose family
    /// is not known goes as an upstream one does: upstream is not second to the fork.
    fn next(self, radio: Option<RadioFamily>, touched: bool) -> Source {
        let own = match radio {
            Some(RadioFamily::Fork) => Source::ForkRelease,
            _ => Source::UpstreamRelease,
        };
        let other = if own == Source::ForkRelease {
            Source::UpstreamRelease
        } else {
            Source::ForkRelease
        };
        // fork radio: fork, upstream, custom; upstream radio: upstream, custom, fork
        let order = if own == Source::ForkRelease {
            [own, other, Source::CustomFile]
        } else {
            [own, Source::CustomFile, other]
        };
        if !touched {
            return own;
        }
        let i = order.iter().position(|s| *s == self).unwrap_or(0);
        order[(i + 1) % 3]
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupForm {
    pub data_flash: bool,
    pub via_rom: bool,
    pub slow_cable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallForm {
    pub source: Source,
    /// The `.bin`'s path as typed (`~/` is the home directory); empty: none yet.
    pub image: String,
    /// The manifest's path as typed; empty: none (`flash check` labels it "no manifest").
    pub manifest: String,
    /// `None`: a new backup (`--backup`, the default); `Some(bundle)`: `--use-backup bundle`.
    pub backup: Option<PathBuf>,
    /// Source `release`: the firmware downloaded into `image` / `manifest`.
    pub release: Option<Picked>,
    /// Enter on `source` has been pressed: the next press cycles on from `source` rather than starting at the radio's.
    pub source_chosen: bool,
}

impl InstallForm {
    /// Set the files the install writes (what a release download fills in).
    pub fn set_files(&mut self, image: &Path, manifest: Option<&Path>) {
        self.image = image.display().to_string();
        self.manifest = manifest
            .map(|m| m.display().to_string())
            .unwrap_or_default();
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreForm {
    pub bundle: Option<PathBuf>,
    /// As [`InstallForm::backup`].
    pub backup: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoverForm {
    pub file: String,
    pub manifest: String,
    pub use_backup: Option<PathBuf>,
    pub slow_cable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerifyForm {
    /// Filled with the last installed image when an install writes.
    pub image: String,
    pub manifest: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Forms {
    pub backup: BackupForm,
    pub install: InstallForm,
    pub restore: RestoreForm,
    pub recover: RecoverForm,
    pub verify: VerifyForm,
}

impl Forms {
    /// The rows of `step`'s form, top to bottom.
    pub fn fields(&self, step: Step) -> Vec<Field> {
        use Field::*;
        match step {
            Step::Backup => vec![DataFlash, ViaRom, SlowCable, Run],
            Step::Install => {
                // `Source` here is the field; the install's source is `self::Source`
                let mut f = match self.install.source {
                    self::Source::CustomFile => vec![Source, Image, Manifest, Backup, Run],
                    self::Source::ForkRelease | self::Source::UpstreamRelease => {
                        vec![Source, Release, Backup, Run]
                    }
                };
                if self.install.backup.is_some() {
                    f.push(PlanOnly);
                }
                f
            }
            Step::Restore => vec![Bundle, Backup, Run],
            Step::Recover => vec![File, Manifest, UseBackup, SlowCable, Run],
            Step::Verify => vec![Image, Manifest, Run],
            Step::Backups => vec![],
        }
    }

    /// The command `step`'s Run (or, with `plan_only`, its Plan only) runs on `port`: the value clap builds from the
    /// same flags. `Err`: what the form still lacks.
    pub fn command(&self, step: Step, port: &str, plan_only: bool) -> Result<FlashCmd, String> {
        let port = port.to_string();
        match step {
            Step::Backup => {
                let b = &self.backup;
                Ok(FlashCmd::Backup(BackupArgs {
                    port,
                    any_cable: false,
                    data_flash: b.data_flash,
                    via_rom: b.via_rom,
                    slow_cable: b.slow_cable,
                    out: None,
                }))
            }
            Step::Install => {
                let i = &self.install;
                let image = typed_path(&i.image).ok_or(match i.source {
                    Source::CustomFile => "pick the image first (Enter on `file`)",
                    Source::ForkRelease | Source::UpstreamRelease => {
                        "pick a release first (Enter on `release`)"
                    }
                })?;
                if plan_only && i.backup.is_none() {
                    return Err("Plan only needs an existing backup (Enter on `backup`)".into());
                }
                Ok(FlashCmd::Write(WriteArgs {
                    port,
                    any_cable: false,
                    image,
                    slow_cable: false,
                    manifest: typed_path(&i.manifest),
                    backup: i.backup.is_none(),
                    use_backup: i.backup.clone(),
                    data_flash: false,
                    dry_run: plan_only,
                    yes: false,
                    expect_plan: None,
                    // the TUI accepts class (a) hits by the typed `clear N` (flash_cmd::run_with), never the flag
                    accept_clear_transmit: false,
                }))
            }
            Step::Restore => {
                let r = &self.restore;
                let bundle = r
                    .bundle
                    .clone()
                    .ok_or("pick a backup to restore (Enter on `bundle`, or on one in Backups)")?;
                Ok(FlashCmd::Restore(RestoreArgs {
                    port,
                    any_cable: false,
                    bundle,
                    slow_cable: false,
                    backup: r.backup.is_none(),
                    use_backup: r.backup.clone(),
                    dry_run: false,
                    yes: false,
                    expect_plan: None,
                    accept_unproven: false,
                    accept_clear_transmit: false,
                }))
            }
            Step::Recover => {
                let r = &self.recover;
                let file = typed_path(&r.file).ok_or(
                    "pick the image or bundle the write or restore used (Enter on `file`)",
                )?;
                Ok(FlashCmd::Recover(RecoverArgs {
                    port,
                    any_cable: false,
                    file,
                    slow_cable: r.slow_cable,
                    manifest: typed_path(&r.manifest),
                    use_backup: r.use_backup.clone(),
                    dry_run: false,
                    yes: false,
                    expect_plan: None,
                    accept_unproven: false,
                    // class (a) hits are accepted by the typed `clear N` (the TUI runs with clear_by_typing)
                    accept_clear_transmit: false,
                }))
            }
            Step::Verify => {
                let v = &self.verify;
                let image = typed_path(&v.image).ok_or("pick the image first (Enter on `file`)")?;
                Ok(FlashCmd::Verify(VerifyArgs {
                    port,
                    any_cable: false,
                    image,
                    manifest: typed_path(&v.manifest),
                }))
            }
            Step::Backups => {
                Err("Backups lists the saved backups: Enter on one restores it".into())
            }
        }
    }

    /// What runs before `step`'s command: `flash check` of the image for an install (its refusal stops the step).
    pub fn check_first(&self, step: Step) -> Option<FlashCmd> {
        let i = &self.install;
        match step {
            Step::Install => Some(FlashCmd::Check(CheckArgs {
                image: typed_path(&i.image)?,
                manifest: typed_path(&i.manifest),
            })),
            _ => None,
        }
    }

    /// The text of a path field of `step`.
    fn text(&self, step: Step, field: Field) -> Option<&str> {
        match (step, field) {
            (Step::Install, Field::Image) => Some(&self.install.image),
            (Step::Install, Field::Manifest) => Some(&self.install.manifest),
            (Step::Recover, Field::File) => Some(&self.recover.file),
            (Step::Recover, Field::Manifest) => Some(&self.recover.manifest),
            (Step::Verify, Field::Image) => Some(&self.verify.image),
            (Step::Verify, Field::Manifest) => Some(&self.verify.manifest),
            _ => None,
        }
    }

    /// The text of a path field of `step`, to write.
    fn text_mut(&mut self, step: Step, field: Field) -> Option<&mut String> {
        match (step, field) {
            (Step::Install, Field::Image) => Some(&mut self.install.image),
            (Step::Install, Field::Manifest) => Some(&mut self.install.manifest),
            (Step::Recover, Field::File) => Some(&mut self.recover.file),
            (Step::Recover, Field::Manifest) => Some(&mut self.recover.manifest),
            (Step::Verify, Field::Image) => Some(&mut self.verify.image),
            (Step::Verify, Field::Manifest) => Some(&mut self.verify.manifest),
            _ => None,
        }
    }
}

/// One saved backup, as the Backups step lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupRow {
    pub path: PathBuf,
    /// The radio it is filed under: `...` and the last 4 hex digits of its folder's chip UID ([`radio_label`]), or
    /// `unsorted`.
    pub radio: String,
    /// When it was taken (`backup.json`'s `created`); empty when unreadable.
    pub created: String,
    pub size: u64,
    /// The firmware it holds (`firmware_now`): its git string, `stock`, or `unknown`.
    pub git: String,
    /// Taken during a recovery (never satisfies the backup gate).
    pub recovery: bool,
    pub calibration: &'static str,
    /// Why it could not be read (it is still listed).
    pub error: Option<String>,
}

impl BackupRow {
    pub fn name(&self) -> String {
        file_name(&self.path)
    }

    fn read(path: &Path, size: u64, radio: &str) -> BackupRow {
        let mut row = BackupRow {
            path: path.to_path_buf(),
            radio: radio.to_string(),
            created: String::new(),
            size,
            git: String::new(),
            recovery: false,
            calibration: "",
            error: None,
        };
        match open_bundle(path) {
            Ok(b) => {
                row.created = b.meta.created.clone();
                row.git = firmware_label(&b.meta.firmware_now);
                row.recovery = b.meta.taken_during_recovery
                    || b.meta
                        .notes
                        .iter()
                        .any(|n| n.contains("taken during a recovery"));
                row.calibration = match b.calibration() {
                    Calibration::Found { .. } => "calibration found",
                    Calibration::Fallback(_) => "calibration: fallback only",
                    Calibration::Missing => "calibration missing",
                };
            }
            Err(e) => row.error = Some(e.to_string()),
        }
        row
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// `firmware_now`: the git string of a RadioFoundry firmware, `stock`, or `unknown`.
fn firmware_label(v: &Value) -> String {
    let s = |k: &str| v.get(k).and_then(Value::as_str);
    match s("kind") {
        Some("rfoundry") | Some("odr") => s("git").unwrap_or("unknown").to_string(),
        Some("stock") => "stock".into(),
        _ => "unknown".into(),
    }
}

/// How a step ended, shown above its log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepResult {
    pub text: String,
    /// The operation's last error lines, shown highlighted (exit 2, 3, 5, 6 and the like).
    pub errors: Vec<String>,
    pub ok: bool,
}

/// The Flasher tab's state.
#[derive(Debug, Clone, Default)]
pub struct Flasher {
    pub step: Step,
    pub focus: Focus,
    /// The selected row of the form (an index into [`Forms::fields`]).
    pub field: usize,
    pub forms: Forms,
    /// The saved backups, newest first.
    pub backups: Vec<BackupRow>,
    /// The selected backup on the Backups step.
    pub row: usize,
    /// How many lines the log is scrolled up from its end (0: it follows the end).
    pub scroll: usize,
    pub result: Option<StepResult>,
    /// The latest `(n/N)` the running operation printed.
    pub progress: Option<(usize, usize)>,
    /// The boot ROM instruction to show highlighted (and the time left), while the operation waits for it.
    pub rom_box: Vec<String>,
    /// Install from a release: the list, the open release's firmwares.
    pub picker: Picker,
    /// Backups already read, by path, with the size and modification time they were read at.
    cache: HashMap<PathBuf, (u64, Option<SystemTime>, BackupRow)>,
}

impl Flasher {
    /// The selected form row.
    pub fn current_field(&self) -> Option<Field> {
        self.forms.fields(self.step).get(self.field).copied()
    }

    /// Select `field` on the current step's form, if it has it.
    pub fn select_field(&mut self, field: Field) -> bool {
        match self
            .forms
            .fields(self.step)
            .iter()
            .position(|f| *f == field)
        {
            Some(i) => {
                self.field = i;
                true
            }
            None => false,
        }
    }

    /// Read the `*.zip` of every radio's folder under the data dir `base` (`radios/*/backups/`) and of
    /// `unsorted/backups/` again, newest first, each row labelled with its folder's radio (spec §8.1). A file
    /// unchanged since it was last read is not opened again.
    pub fn refresh_backups(&mut self, base: Option<&Path>) {
        let mut dirs: Vec<(PathBuf, String)> = Vec::new();
        if let Some(base) = base {
            let radios = std::fs::read_dir(base.join("radios")).ok();
            for e in radios.into_iter().flatten().flatten() {
                let uid = e.file_name().to_string_lossy().into_owned();
                dirs.push((radio_backups(base, &uid), radio_label(&uid)));
            }
            dirs.push((unsorted_backups(base), UNSORTED.to_string()));
        }
        let mut rows = Vec::new();
        for (dir, radio) in dirs {
            let entries = std::fs::read_dir(&dir).ok();
            for e in entries.into_iter().flatten().flatten() {
                let path = e.path();
                let zip = path
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("zip"));
                let Ok(meta) = e.metadata() else { continue };
                if !zip || !meta.is_file() {
                    continue;
                }
                let (size, modified) = (meta.len(), meta.modified().ok());
                let row = match self.cache.get(&path) {
                    Some((s, m, row)) if *s == size && *m == modified => row.clone(),
                    _ => {
                        let row = BackupRow::read(&path, size, &radio);
                        self.cache
                            .insert(path.clone(), (size, modified, row.clone()));
                        row
                    }
                };
                rows.push(row);
            }
        }
        rows.sort_by(|a, b| {
            b.created
                .cmp(&a.created)
                .then_with(|| b.name().cmp(&a.name()))
        });
        self.backups = rows;
        self.row = self.row.min(self.backups.len().saturating_sub(1));
    }

    /// The next choice after `cur` among `None` (when `none` is allowed) and the readable backups.
    fn next_backup(&self, cur: &Option<PathBuf>, none: bool) -> Option<PathBuf> {
        let mut choices: Vec<Option<PathBuf>> = Vec::new();
        if none {
            choices.push(None);
        }
        choices.extend(
            self.backups
                .iter()
                .filter(|r| r.error.is_none())
                .map(|r| Some(r.path.clone())),
        );
        let i = choices.iter().position(|c| c == cur);
        match i {
            Some(i) => choices[(i + 1) % choices.len()].clone(),
            None => choices.first().cloned().flatten(),
        }
    }
}

/// The row label for backups filed under `radios/<uid>/`: `...` and the UID's last 4 characters (its last 4 hex
/// digits), as `...XXXX`; the whole name when it is shorter.
pub fn radio_label(uid: &str) -> String {
    let chars: Vec<char> = uid.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(4)..].iter().collect();
    format!("...{}", tail.to_ascii_uppercase())
}

/// `name` is a chip UID as the backups folder names it: three groups of 8 hex digits, `-` between.
fn is_chip_uid(name: &str) -> bool {
    let groups: Vec<&str> = name.split('-').collect();
    groups.len() == 3
        && groups
            .iter()
            .all(|g| g.len() == 8 && g.chars().all(|c| c.is_ascii_hexdigit()))
}

/// What a file picker draws in place of a chip UID folder's name (`...ABCD`); `None` for any other folder. Both
/// pickers use it as their `label_dir`, so no full UID reaches the screen.
pub fn uid_dir_label(p: &Path) -> Option<String> {
    let name = p.file_name()?.to_str()?;
    is_chip_uid(name).then(|| radio_label(name))
}

/// The row label for `unsorted/backups/` (no chip UID known when the backup was taken).
pub const UNSORTED: &str = "unsorted";

/// The data dir whose backups operations save and the list shows: the app's, or `<data_dir>/sim` on a simulated
/// session.
pub fn backups_base(app: &App) -> Option<PathBuf> {
    let base = app.data_dir.clone().or_else(default_data_dir)?;
    Some(if let Some(s) = &app.session {
        base.join(s.dir_name())
    } else {
        base
    })
}

/// Re-read the backups list: every radio's folder and `unsorted`, under [`backups_base`].
pub fn refresh_backups(app: &mut App) {
    let base = backups_base(app);
    app.flasher.refresh_backups(base.as_deref());
}

/// The Flasher tab's keys (the input line's are the app's; it is closed here).
pub fn update(app: &mut App, action: Action) {
    if app.flasher.step == Step::Install
        && app.flasher.focus == Focus::Form
        && app.flasher.picker.open
    {
        picker::update(app, action);
        return;
    }
    let f = &mut app.flasher;
    match (f.focus, action) {
        (Focus::Steps, Action::Up | Action::Down) => {
            let i = Step::ALL.iter().position(|s| *s == f.step).unwrap_or(0);
            let i = if action == Action::Up {
                i.saturating_sub(1)
            } else {
                (i + 1).min(Step::ALL.len() - 1)
            };
            f.step = Step::ALL[i];
            f.field = 0;
            refresh_backups(app);
        }
        (Focus::Steps, Action::Select) => {
            f.focus = Focus::Form;
            f.field = 0;
            refresh_backups(app);
        }
        (_, Action::Refresh) => refresh_backups(app),
        (Focus::Form, Action::Back) => f.focus = Focus::Steps,
        (Focus::Form, Action::Up) if f.step == Step::Backups => f.row = f.row.saturating_sub(1),
        (Focus::Form, Action::Down) if f.step == Step::Backups => {
            f.row = (f.row + 1).min(f.backups.len().saturating_sub(1));
        }
        (Focus::Form, Action::Select) if f.step == Step::Backups => restore_row(app),
        (Focus::Form, Action::Up) => f.field = f.field.saturating_sub(1),
        (Focus::Form, Action::Down) => {
            let n = f.forms.fields(f.step).len();
            f.field = (f.field + 1).min(n.saturating_sub(1));
        }
        (Focus::Form, Action::Select) => {
            if let Some(field) = f.current_field() {
                activate(app, field);
            }
        }
        // an optional path (a manifest) is cleared; the required ones are only replaced
        (Focus::Form, Action::Backspace | Action::Delete) => {
            if let Some(Field::Manifest) = f.current_field() {
                let step = f.step;
                if let Some(t) = f.forms.text_mut(step, Field::Manifest) {
                    t.clear();
                }
            }
        }
        _ => {}
    }
}

/// The file picker for a path field of `step`: the Flasher's own folders (`images`, `firmware`, the backups by
/// radio) under the data dir, the files the field takes, and the field's current text typed in.
pub fn flasher_picker(app: &App, step: Step, field: Field) -> PickerConfig {
    let base = data_base(app);
    let home = std::env::home_dir();
    let manifest = field == Field::Manifest;
    let (title, start, what) = match (step, field) {
        (_, Field::Manifest) => (
            "Choose a manifest (.json)",
            "firmware",
            "downloaded releases",
        ),
        (Step::Recover, _) => (
            "Choose a file to recover from (.bin or .zip)",
            "images",
            "firmware images",
        ),
        _ => (
            "Choose a firmware image (.bin)",
            "images",
            "firmware images",
        ),
    };
    let mut shortcuts = Vec::new();
    if let Some(b) = &base {
        shortcuts.push(Shortcut {
            label: "images".into(),
            path: b.join("images"),
        });
        shortcuts.push(Shortcut {
            label: "downloaded releases".into(),
            path: b.join("firmware"),
        });
        if step == Step::Recover && field == Field::File {
            shortcuts.push(Shortcut {
                label: "backups (by radio)".into(),
                path: b.join("radios"),
            });
        }
    }
    if let Some(h) = &home {
        shortcuts.push(Shortcut {
            label: "home".into(),
            path: h.clone(),
        });
    }
    let has_ext = |p: &Path, ext: &str| p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext));
    let accepts_zip = field == Field::File;
    let typed = app
        .flasher
        .forms
        .text(step, field)
        .map(str::to_string)
        .unwrap_or_default();
    let (start, start_note) = crate::tui::editor_ui::picker_start(
        app,
        base.as_ref()
            .map_or_else(|| PathBuf::from("."), |b| b.join(start)),
    );
    PickerConfig {
        title: title.into(),
        start,
        what: what.into(),
        fallback: base.into_iter().chain(home.clone()).collect(),
        shortcuts,
        show: Box::new(move |p, _| {
            if manifest {
                has_ext(p, "json")
            } else {
                has_ext(p, "bin") || (accepts_zip && has_ext(p, "zip"))
            }
        }),
        label_file: Box::new(|_| None),
        label_dir: Box::new(uid_dir_label),
        home,
        typed,
        note: start_note,
    }
}

/// The file picker chose `path` for a path field of `step`: the field holds its text.
pub fn picked(app: &mut App, step: Step, field: Field, path: &Path) {
    if let Some(t) = app.flasher.forms.text_mut(step, field) {
        *t = path.display().to_string();
    }
}

fn activate(app: &mut App, field: Field) {
    let step = app.flasher.step;
    let f = &mut app.flasher;
    match field {
        Field::DataFlash => f.forms.backup.data_flash ^= true,
        Field::ViaRom => f.forms.backup.via_rom ^= true,
        Field::SlowCable if step == Step::Recover => f.forms.recover.slow_cable ^= true,
        Field::SlowCable => f.forms.backup.slow_cable ^= true,
        Field::Source => {
            // a download in flight keeps its source; a list load still pending is dropped with the old source
            if app.fetching.as_ref().is_some_and(|j| j.is_download()) {
                app.message = Some(picker::DOWNLOADING.into());
                return;
            }
            app.fetching = None;
            let radio = app.firmware.as_ref().and_then(crate::compat::radio_family);
            // the files belong to the source: switching drops them, and the list is the new source's
            let i = &mut f.forms.install;
            i.source = i.source.next(radio, i.source_chosen);
            i.source_chosen = true;
            i.image.clear();
            i.manifest.clear();
            i.release = None;
            f.picker = Picker::default();
            if i.source.is_release() {
                picker::open(app);
            }
        }
        Field::Release => picker::open(app),
        Field::Image | Field::Manifest | Field::File => {
            let picker = FilePicker::open(flasher_picker(app, step, field));
            app.modal = Some(Modal::File {
                picker,
                target: PickTarget::Flasher(step, field),
            });
        }
        Field::Backup | Field::Bundle | Field::UseBackup => {
            refresh_backups(app);
            let f = &mut app.flasher;
            if !f.backups.iter().any(|r| r.error.is_none()) {
                app.message = Some("no backups saved yet: run Backup first".into());
                return;
            }
            match (step, field) {
                (Step::Install, Field::Backup) => {
                    f.forms.install.backup = f.next_backup(&f.forms.install.backup, true);
                }
                (Step::Restore, Field::Backup) => {
                    f.forms.restore.backup = f.next_backup(&f.forms.restore.backup, true);
                }
                (Step::Restore, Field::Bundle) => {
                    f.forms.restore.bundle = f.next_backup(&f.forms.restore.bundle, false);
                }
                (Step::Recover, Field::UseBackup) => {
                    f.forms.recover.use_backup = f.next_backup(&f.forms.recover.use_backup, true);
                }
                _ => {}
            }
        }
        Field::Run => run(app, false),
        Field::PlanOnly => run(app, true),
    }
}

/// Enter on a backup in the list: Restore, with that bundle.
fn restore_row(app: &mut App) {
    let f = &mut app.flasher;
    let Some(row) = f.backups.get(f.row) else {
        return;
    };
    if let Some(e) = &row.error {
        app.message = Some(format!("{}: {e}", row.name()));
        return;
    }
    f.forms.restore.bundle = Some(row.path.clone());
    f.step = Step::Restore;
    f.focus = Focus::Form;
    f.select_field(Field::Run);
}

/// Run the step's command (an install's `flash check` first). Nothing runs without a port.
fn run(app: &mut App, plan_only: bool) {
    let step = app.flasher.step;
    let Some(port) = app.port.clone() else {
        app.message = Some(NO_PORT.into());
        return;
    };
    let cmd = match app.flasher.forms.command(step, &port, plan_only) {
        Ok(c) => c,
        Err(why) => {
            app.message = Some(why);
            return;
        }
    };
    let _ = match app.flasher.forms.check_first(step) {
        Some(check) => app.start_chain(step, check, Some(cmd)),
        None => app.start_chain(step, cmd, None),
    };
}

/// `(n/N)` in a line: the latest progress count the flash code printed (`write: sector 0x… (3/5)`).
pub fn progress_of(line: &str) -> Option<(usize, usize)> {
    line.match_indices('(').rev().find_map(|(i, _)| {
        let rest = &line[i + 1..];
        let (inner, _) = rest.split_once(')')?;
        let (n, total) = inner.split_once('/')?;
        let (n, total) = (n.parse().ok()?, total.parse().ok()?);
        (total > 0 && n <= total).then_some((n, total))
    })
}

/// The result line of a write, restore or recovery that found the radio already holding what it would write (a
/// 0-sector plan: the gate wrote nothing, restarted the radio and read its answer).
pub const ALREADY_HELD: &str = "the radio already holds this image: nothing written";
/// What a writing step's result adds when its worker panicked.
pub const RUN_RECOVER: &str = "if a write was under way: run Recover";

/// The gate found nothing to write (its plan had 0 sectors), restarted the radio and read its answer: not a dry run,
/// no write report, an answer after the restart.
pub fn already_held(cmd: &FlashCmd, f: &Flashed) -> bool {
    !is_dry_run(cmd)
        && f.report.is_none()
        && f.after.is_some()
        && f.plan.as_ref().is_none_or(|p| p.sectors == 0)
}

fn is_dry_run(cmd: &FlashCmd) -> bool {
    match cmd {
        FlashCmd::Write(a) => a.dry_run,
        FlashCmd::Restore(a) => a.dry_run,
        FlashCmd::Recover(a) => a.dry_run,
        _ => false,
    }
}

/// The result line of `step` from the gate's outcome and exit code (spec §3.1): the codes mean different things per
/// step (7 after a write is "power-cycle it, then Verify"; after a verify "not matched or no codec").
pub fn result_for(step: Step, cmd: &FlashCmd, f: &Flashed, errors: Vec<String>) -> StepResult {
    let ok = |text: String| StepResult {
        text,
        errors: Vec::new(),
        ok: true,
    };
    let failed = |text: String| StepResult {
        text,
        errors: errors.clone(),
        ok: false,
    };
    let code = f.code;
    let generic = |code: i32| match code {
        EXIT_USAGE => "usage error (exit 2): nothing was sent".to_string(),
        EXIT_REFUSED => "refused (exit 3)".to_string(),
        EXIT_NOT_CONFIRMED => "not confirmed: nothing written".to_string(),
        EXIT_WRITE_FAILED => "the write failed (exit 6): see the advice below".to_string(),
        EXIT_PANICKED => "the operation stopped on an internal error".to_string(),
        c => format!("ended with exit {c}"),
    };
    match step {
        Step::Backup => match (code, &f.bundle) {
            (0, Some(b)) => ok(format!("backup saved: {}", b.display())),
            (0, None) => ok("backup done".into()),
            (c, _) => failed(generic(c)),
        },
        Step::Install | Step::Restore | Step::Recover => {
            let verb = match step {
                Step::Install => "written",
                Step::Restore => "restored",
                _ => "recovered",
            };
            match code {
                0 if f.report.is_some() => ok(format!("{verb} and confirmed after the restart")),
                0 if is_dry_run(cmd) => ok("plan only: nothing written".into()),
                0 if already_held(cmd, f) => ok(ALREADY_HELD.into()),
                0 => ok("not confirmed: nothing written".into()),
                EXIT_NOT_CONFIRMED_AFTER if already_held(cmd, f) => StepResult {
                    text: format!(
                        "{ALREADY_HELD}; the radio's answer after the restart was not a success: power-cycle it, \
                         then Verify"
                    ),
                    errors: Vec::new(),
                    ok: false,
                },
                EXIT_NOT_CONFIRMED_AFTER => StepResult {
                    text: format!(
                        "{verb}, but the radio's answer after the restart was not a success: power-cycle it, then \
                         Verify"
                    ),
                    errors: Vec::new(),
                    ok: false,
                },
                EXIT_PANICKED => failed(format!("{}; {RUN_RECOVER}", generic(EXIT_PANICKED))),
                c => failed(generic(c)),
            }
        }
        Step::Verify => match code {
            0 => ok("verified: the radio runs this image".into()),
            EXIT_NOT_CONFIRMED_AFTER => failed("not matched or no codec".into()),
            c => failed(generic(c)),
        },
        Step::Backups => failed(generic(code)),
    }
}

/// The result of an install whose `flash check` refused the image: nothing was sent.
pub fn check_refused(f: &Flashed, errors: Vec<String>) -> StepResult {
    StepResult {
        text: format!("flash check refused it (exit {}): nothing was sent", f.code),
        errors,
        ok: false,
    }
}

#[cfg(test)]
mod source_order_tests {
    use super::*;

    /// No radio identified (family unknown): the first Enter lands on upstream's releases, then custom, then the fork's.
    #[test]
    fn flasher_no_radio_upstream_first() {
        assert_eq!(
            Source::CustomFile.next(None, false),
            Source::UpstreamRelease
        );
        let mut s = Source::UpstreamRelease;
        let mut seen = vec![];
        for _ in 0..3 {
            s = s.next(None, true);
            seen.push(s);
        }
        assert_eq!(
            seen,
            [
                Source::CustomFile,
                Source::ForkRelease,
                Source::UpstreamRelease
            ]
        );
    }
}
