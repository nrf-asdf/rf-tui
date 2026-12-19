//! TUI state and its synchronous `update`. Connecting is injected so tests
//! need no serial port; the real app runs it on a worker thread (main.rs).

use dm32_proto::identify::{Firmware, Link, Timing, identify};
use dm32_proto::ports::{PortInfo, list_ports};
use dm32_proto::serial::open_readonly;
use dm32_proto::version::RadioFamily;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use crate::codeplug_cmd::CodeplugCmd;
use crate::compat::{Access, Area, List, access_by_area, access_for_area, embedded_list};
use crate::flash_cmd::{FlashCmd, SimSession, sim_session_with_codeplug};
use crate::gates::flash::Flashed;
use crate::radio_search::Found;
use crate::releases::ReleaseSource;
use crate::sim;
use crate::tui::editor::Editor;
use crate::tui::editor_ui::{self, CodeplugJob, CodeplugView};
use crate::tui::file_picker::{FilePick, FilePicker};
use crate::tui::flasher::{self, Field, Flasher, LOG_CAP, LOG_PAGE, RESULT_ERRORS};
use crate::tui::op::{Op, OpCmd, OpDone, OpEvent};
use crate::tui::picker::{self, DOWNLOADING, NetJob, SharedSource};
use crate::tui::radio_choice::{Chose, RadioChoice};
use dm32_flash::handoff::{SWITCH_OFF, SWITCH_ON};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    PortPicker,
    Identifying,
    Identity,
    Error(String),
}

/// The top-level tabs; Tab / Shift-Tab cycle them in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Flasher,
    Codeplug,
    DmrIds,
    Radio,
    Settings,
    About,
}

impl Tab {
    pub const ALL: [Tab; 6] = [
        Tab::Flasher,
        Tab::Codeplug,
        Tab::DmrIds,
        Tab::Radio,
        Tab::Settings,
        Tab::About,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Flasher => "Flasher",
            Tab::Codeplug => "Codeplug",
            Tab::DmrIds => "DMR IDs",
            Tab::Radio => "Radio",
            Tab::Settings => "Settings",
            Tab::About => "About",
        }
    }

    /// The tab `by` places further on, wrapping (`Tab::ALL.len() - 1` is the previous one).
    fn step(self, by: usize) -> Tab {
        let i = Tab::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Tab::ALL[(i + by) % Tab::ALL.len()]
    }
}

pub use crate::tui::flasher::Step;

/// One line of the log pane: stdout plain, stderr (`err`) marked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub text: String,
    pub err: bool,
}

/// The operation in flight: its [`Op`] (kept until its `Done` arrives), what it is for, and its last error lines.
pub struct RunningOp {
    pub op: Op,
    pub job: Job,
    pub errors: Vec<String>,
}

/// What an operation is for.
// one at a time, held by the app: the size difference does not matter
#[allow(clippy::large_enum_variant)]
pub enum Job {
    /// A Flasher step: the step, its command, and the command that runs after it succeeds (an install's write after
    /// its `flash check`).
    Flash {
        step: Step,
        cmd: FlashCmd,
        then: Option<FlashCmd>,
    },
    /// The Codeplug tab's `codeplug read` or `codeplug write`.
    Codeplug(CodeplugJob),
    /// The Codeplug tab's search for a radio to read (`o` with no port picked). `rev`: the open codeplug's
    /// [`Editor::revision`] when it started (`None`: none was open); edited meanwhile, what it found is not opened.
    FindRadio { rev: Option<u64> },
}

/// Where a modal's choice goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickTarget {
    /// The Codeplug tab's open: a file is opened, a radio read.
    EditorOpen,
    /// A Flasher step's path field.
    Flasher(Step, Field),
    /// The DMR IDs tab's list (`f`).
    DmrIdsList,
}

/// A modal drawn over whatever tab is up, which gets every key while it is open ([`on_key`]).
// at most one, held by the app: the size difference does not matter
#[allow(clippy::large_enum_variant)]
pub enum Modal {
    File {
        picker: FilePicker,
        target: PickTarget,
    },
    Radio {
        choice: RadioChoice,
        target: PickTarget,
    },
}

/// The codeplug the TUI's simulated radio starts with (`--sim`): the conformance corpus (its keys are fake), so the
/// Codeplug tab's open from the radio reads a real one.
pub const SIM_CODEPLUG: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");

/// The codeplug the upstream simulated radio starts with: the upstream family's conformance corpus.
pub const SIM_CODEPLUG_UPSTREAM: &[u8] =
    include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");

/// The one-line input for an operation's question. Text is accepted only while `open`, which an
/// [`OpEvent::WantsInput`] sets and an answer or cancel clears. It never holds a newline.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InputLine {
    pub open: bool,
    pub text: String,
}

/// Said when an operation's question takes the input line from a Codeplug field being typed.
pub const FIELD_DROPPED: &str =
    "an operation asked a question: the codeplug field being typed was dropped";
/// Said when an operation's question closes the file picker or "which radio?" list.
pub const MODAL_DROPPED: &str = "an operation asked a question: the list that was open was closed";
pub const OP_RUNNING: &str = "an operation is running: wait for it to finish";
/// Said when an operation is asked for while the radio is identified after the last one.
pub const IDENTIFYING: &str = "the radio is being identified after the operation: wait a moment";

pub struct App {
    pub tab: Tab,
    /// The operation in flight; `None` once its `Done` has been drained.
    pub op: Option<RunningOp>,
    /// The lines operations have streamed, in order (answers typed at a question are echoed in): at most
    /// [`LOG_CAP`], the oldest dropped first.
    pub log: Vec<LogLine>,
    /// How many lines were dropped from the start of `log`.
    pub log_dropped: usize,
    /// The Flasher tab: steps, forms, backups, result.
    pub flasher: Flasher,
    /// The codeplug being edited (the Codeplug tab); `None` until one is opened.
    pub editor: Option<Editor>,
    /// The Codeplug tab's selection, question, input ownership and draft timing.
    pub codeplug: CodeplugView,
    /// Where releases come from (`GitHub` in the binary; tests give a fake).
    pub releases: SharedSource,
    /// Where upstream RadioFoundry's releases come from (`GitHub::upstream()` in the binary; see [`App::with_upstream`]).
    pub upstream_releases: SharedSource,
    /// Network work on its worker (the release list, a release's firmwares, a download), while it runs.
    pub fetching: Option<NetJob>,
    /// The known-good list every access shown and decided here uses: the embedded copy or the cache at start, the
    /// download when the background refresh ([`App::start_known_good_refresh`]) brings a newer one.
    pub known_good: List,
    /// The background refresh of the list, while it runs.
    known_good_rx: Option<Receiver<(List, Option<String>)>>,
    /// The identify that refreshes the status bar and Radio tab after an operation, while it runs.
    pub identifying: Option<Receiver<Result<Firmware, String>>>,
    pub input: InputLine,
    /// The last operation's step and outcome.
    pub last_done: Option<(Step, Flashed)>,
    /// Sim mode: the one simulated radio every operation runs on (never `None` there, so no op writes the real
    /// data dir's journal); `None` on a real port.
    pub session: Option<SimSession>,
    /// The data dir operations use; `None` is the default one. Tests set a scratch dir.
    pub data_dir: Option<PathBuf>,
    /// A one-line notice shown in the status bar in place of the fields until the next action.
    pub message: Option<String>,
    /// The settings file (`crate::settings`): defaults until [`App::load_settings`].
    pub settings: crate::settings::Settings,
    /// The Settings tab's place: the row chosen, a value being typed or a port being chosen.
    pub settings_view: crate::tui::settings_ui::SettingsView,
    /// The DMR IDs tab: its radios, list, database and batch.
    pub dmrids: crate::tui::dmrids_ui::DmrIdsView,
    pub screen: Screen,
    pub ports: Vec<PortInfo>,
    pub selected: usize,
    pub port: Option<String>,
    pub firmware: Option<Firmware>,
    /// Codeplug access: what the editor's write decides by.
    pub access: Option<Access>,
    /// Each area's access (codeplug, iddb, live), for the Radio tab and the status bar.
    pub areas: Option<Vec<(Area, Access)>>,
    pub sim: bool,
    pub quit: bool,
    /// The file picker or "which radio?" list, while one is open: drawn over the tab, it takes every key.
    pub modal: Option<Modal>,
    /// The serial ports there are ([`list_ports`]; the simulated one in sim mode). Tests give their own.
    pub port_source: fn() -> Vec<PortInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Up,
    Down,
    Select,
    Refresh,
    Back,
    Quit,
    NextTab,
    PrevTab,
    /// A typed character for the input line (ignored unless it is open).
    Char(char),
    Backspace,
    /// Delete: clears the Flasher's optional path field.
    Delete,
    /// Scroll the log up / down a page.
    PageUp,
    PageDown,
}

/// Maps a terminal key event to an action; `None` for keys we ignore.
pub fn action_for(key: KeyEvent) -> Option<Action> {
    if key.kind != KeyEventKind::Press {
        return None;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return (key.code == KeyCode::Char('c')).then_some(Action::Quit);
    }
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => Some(Action::Up),
        KeyCode::Down | KeyCode::Char('j') => Some(Action::Down),
        KeyCode::Enter => Some(Action::Select),
        KeyCode::Char('r') => Some(Action::Refresh),
        KeyCode::Esc => Some(Action::Back),
        KeyCode::Char('q') => Some(Action::Quit),
        KeyCode::Tab => Some(Action::NextTab),
        KeyCode::BackTab => Some(Action::PrevTab),
        KeyCode::Backspace => Some(Action::Backspace),
        KeyCode::Delete => Some(Action::Delete),
        KeyCode::PageUp => Some(Action::PageUp),
        KeyCode::PageDown => Some(Action::PageDown),
        _ => None,
    }
}

/// [`action_for`] for the running app: while the input line is open, every character
/// is text (so `q` and `j` type), otherwise the navigation keys apply. Ctrl-C always means quit.
pub fn action_for_app(app: &App, key: KeyEvent) -> Option<Action> {
    let typing = app.input.open;
    if key.kind == KeyEventKind::Press
        && typing
        && !key.modifiers.contains(KeyModifiers::CONTROL)
        && let KeyCode::Char(c) = key.code
    {
        return Some(Action::Char(c));
    }
    action_for(key)
}

/// One key press from the terminal, routed as the running app routes it: the Codeplug tab reads its own keys
/// ([`editor_ui::key`]); elsewhere the key's [`Action`] goes to [`update`]. While a port is being `identifying` on
/// the caller's worker only quitting counts. Enter on the port picker is not run here: it returns the port to
/// identify, which the caller starts on a worker (the picker then shows "Identifying"). When the key ends the app,
/// a draft held back by the editor's debounce is saved first ([`editor_ui::flush`]).
pub fn on_key(app: &mut App, key: KeyEvent, identifying: bool) -> Option<String> {
    let mut identify = None;
    if app.modal.is_some() && !identifying {
        modal_key(app, key);
    } else if app.tab == Tab::Codeplug && !identifying {
        editor_ui::key(app, key);
    } else if app.tab == Tab::Settings && !identifying && crate::tui::settings_ui::key(app, key) {
        // the Settings tab's own keys (its rows, a field being typed); the rest go on below
    } else if app.tab == Tab::DmrIds && !identifying && crate::tui::dmrids_ui::key(app, key) {
        // the DMR IDs tab's own keys (g c f w r, a field or the prompt being typed, the stop question)
    } else if let Some(action) = action_for_app(app, key) {
        if identifying {
            if action == Action::Quit {
                app.quit = true;
            }
        } else if action == Action::Select
            && app.tab == Tab::Radio
            && app.screen == Screen::PortPicker
            && !app.input.open
            && !app.busy()
        {
            if let Some(p) = app.ports.get(app.selected) {
                let path = p.path.clone();
                app.port = Some(path.clone());
                app.screen = Screen::Identifying;
                identify = Some(path);
            }
        } else {
            update(app, action, &mut |_| {
                Err("the port picker's Enter is run by the caller".into())
            });
        }
    }
    if app.quit {
        editor_ui::flush(app);
    }
    identify
}

/// A key while a modal is open: every key is the modal's (Ctrl-C closes it and quits as anywhere). A choice closes it
/// and goes to its target; Esc closes it.
fn modal_key(app: &mut App, key: KeyEvent) {
    if key.kind != KeyEventKind::Press {
        return;
    }
    app.message = None;
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.modal = None;
        update(app, Action::Quit, &mut |_| {
            Err("no identify from a modal".into())
        });
        return;
    }
    match app.modal.as_mut() {
        Some(Modal::File { picker, target }) => {
            let target = *target;
            match picker.key(key) {
                FilePick::Pending => {}
                FilePick::Cancelled => {
                    app.modal = None;
                    cancelled(app, target);
                }
                FilePick::Chosen(path) => {
                    app.modal = None;
                    // remembered for `picker_start = last`; a folder that can't be kept is not worth a word
                    if let (Some(dir), Some(folder)) = (app.settings_dir(), path.parent()) {
                        let _ = crate::settings::set_picker_last(&dir, folder);
                    }
                    match target {
                        PickTarget::EditorOpen => editor_ui::file_picked(app, &path),
                        PickTarget::Flasher(step, field) => {
                            flasher::picked(app, step, field, &path);
                        }
                        PickTarget::DmrIdsList => crate::tui::dmrids_ui::picked(app, &path),
                    }
                }
            }
        }
        Some(Modal::Radio { choice, target }) => {
            let target = *target;
            match choice.key(key) {
                Chose::Pending => {}
                Chose::Cancelled => {
                    app.modal = None;
                    cancelled(app, target);
                }
                Chose::Picked(c) => {
                    app.modal = None;
                    match target {
                        PickTarget::EditorOpen => {
                            app.take_radio(c.port, c.firmware);
                            editor_ui::radio_picked(app);
                        }
                        PickTarget::Flasher(..) | PickTarget::DmrIdsList => {}
                    }
                }
            }
        }
        None => {}
    }
}

/// A modal closed with Esc.
fn cancelled(app: &mut App, target: PickTarget) {
    if target == PickTarget::EditorOpen {
        app.codeplug.message = Some("nothing opened".into());
    }
}

fn sim_port_info(path: &str, product: &str) -> PortInfo {
    PortInfo {
        path: path.to_string(),
        vid: None,
        pid: None,
        product: Some(product.to_string()),
        likely_cable: false,
    }
}

fn sim_port() -> PortInfo {
    sim_port_info(sim::SIM_PORT, "simulated DM-32UV")
}

fn sim_port_upstream() -> PortInfo {
    sim_port_info(sim::SIM_PORT_UPSTREAM, "simulated DM-32UV (upstream)")
}

/// The upstream release source until [`App::with_upstream`] gives one: never reaches the network.
struct NoUpstream;

impl ReleaseSource for NoUpstream {
    fn family(&self) -> RadioFamily {
        RadioFamily::Upstream
    }
    fn list(&self) -> Result<Vec<crate::releases::Release>, String> {
        Err("no upstream release source".into())
    }
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        Err(format!("no upstream release source: {url}"))
    }
}

impl App {
    /// The upstream RadioFoundry release source the Install form's second release source reads.
    pub fn with_upstream(mut self, upstream: Box<dyn ReleaseSource + Send + Sync>) -> Self {
        self.upstream_releases = upstream.into();
        self
    }

    /// A `--sim` app whose simulated radio is the upstream RadioFoundry one (`--sim --upstream`): its port, its
    /// session (and so its data under `<data_dir>/sim-upstream`). Call it on an app made with `sim` true.
    pub fn with_sim_upstream(mut self) -> Self {
        self.session = Some(
            sim_session_with_codeplug(sim::SIM_PORT_UPSTREAM, SIM_CODEPLUG_UPSTREAM)
                .expect("`sim:upstream` is a simulator port"),
        );
        self.port_source = || vec![sim_port_upstream()];
        self.refresh_ports();
        self
    }

    /// The release source the Install form's source selects (the fork's for a custom file, which has none).
    pub fn release_source(&self) -> &SharedSource {
        match self.flasher.forms.install.source {
            crate::tui::flasher::Source::UpstreamRelease => &self.upstream_releases,
            _ => &self.releases,
        }
    }

    /// `releases` is the release source the Install step's picker reads (`releases::GitHub` in the binary).
    pub fn new(sim: bool, releases: Box<dyn ReleaseSource + Send + Sync>) -> Self {
        let mut app = App {
            tab: Tab::Radio,
            releases: releases.into(),
            upstream_releases: Arc::new(NoUpstream),
            fetching: None,
            known_good: embedded_list(),
            known_good_rx: None,
            op: None,
            log: Vec::new(),
            log_dropped: 0,
            flasher: Flasher::default(),
            editor: None,
            codeplug: CodeplugView::default(),
            identifying: None,
            input: InputLine::default(),
            last_done: None,
            session: sim.then(|| {
                sim_session_with_codeplug("sim", SIM_CODEPLUG).expect("`sim` is a simulator port")
            }),
            data_dir: None,
            message: None,
            settings: crate::settings::Settings::default(),
            settings_view: crate::tui::settings_ui::SettingsView::default(),
            dmrids: crate::tui::dmrids_ui::DmrIdsView::default(),
            screen: Screen::PortPicker,
            ports: Vec::new(),
            selected: 0,
            port: None,
            firmware: None,
            access: None,
            areas: None,
            sim,
            quit: false,
            modal: None,
            port_source: if sim { || vec![sim_port()] } else { list_ports },
        };
        app.refresh_ports();
        app
    }

    /// An operation runs, the radio is being identified after one, a download runs, or the DMR IDs tab is looking at
    /// or writing its radios: nothing else may use the port, and no operation starts.
    pub fn busy(&self) -> bool {
        self.op.is_some()
            || self.identifying.is_some()
            || self.fetching.is_some()
            || self.dmrids.busy()
    }

    /// Start `cmd` on a worker. In sim mode on the app's one session. Refused (`Err`, and the status message) while
    /// another operation runs. The log gets the equivalent command line first.
    pub fn start_op(&mut self, step: Step, cmd: FlashCmd) -> Result<(), String> {
        self.start_chain(step, cmd, None)
    }

    /// [`App::start_op`], with `then` started when `cmd` ends with exit 0 (an install: `flash check`, then the write).
    pub fn start_chain(
        &mut self,
        step: Step,
        cmd: FlashCmd,
        then: Option<FlashCmd>,
    ) -> Result<(), String> {
        self.not_busy()?;
        self.flasher.result = None;
        self.flasher.scroll = 0;
        self.launch(step, cmd, then);
        Ok(())
    }

    /// `Err` (and the status message) while an operation runs, the radio is identified after one, or a download
    /// runs: [`App::busy`], with the reason.
    pub fn not_busy(&mut self) -> Result<(), String> {
        let refused = if self.op.is_some() {
            OP_RUNNING
        } else if self.identifying.is_some() {
            IDENTIFYING
        } else if self.fetching.is_some() {
            DOWNLOADING
        } else if self.dmrids.busy() {
            crate::tui::dmrids_ui::RADIOS_IN_USE
        } else {
            return Ok(());
        };
        self.message = Some(refused.into());
        Err(refused.into())
    }

    /// Start the Codeplug tab's `codeplug read` or `write` on a worker, as [`App::start_op`] starts a flash command
    /// (refused the same way while busy). The Flasher tab's result line is cleared: its log is where the write's
    /// plan and question arrive.
    pub fn start_codeplug(&mut self, cmd: CodeplugCmd, job: CodeplugJob) -> Result<(), String> {
        self.not_busy()?;
        self.flasher.result = None;
        self.flasher.scroll = 0;
        let line = crate::codeplug_cmd::command_line(&cmd).unwrap_or_default();
        self.start_job(line, OpCmd::Codeplug(cmd), Job::Codeplug(job));
        Ok(())
    }

    fn launch(&mut self, step: Step, cmd: FlashCmd, then: Option<FlashCmd>) {
        let line = cmd.command_line();
        let job = Job::Flash {
            step,
            cmd: cmd.clone(),
            then,
        };
        self.start_job(line, OpCmd::Flash(cmd), job);
    }

    fn start_job(&mut self, line: String, cmd: OpCmd, job: Job) {
        self.push_log(LogLine {
            text: format!("$ {line}"),
            err: false,
        });
        self.run_job(cmd, job);
    }

    /// Start the Codeplug tab's search for a readable radio on a worker, over the ports [`App::port_source`] gives
    /// now (the Radio tab's list is read again with them). Refused as [`App::start_op`] is while busy.
    pub fn start_find_radio(&mut self) -> Result<(), String> {
        self.not_busy()?;
        self.refresh_ports();
        let rev = self.editor.as_ref().map(Editor::revision);
        self.run_job(OpCmd::FindRadio(self.ports.clone()), Job::FindRadio { rev });
        Ok(())
    }

    /// Read the settings file from the data dir (`settings.txt` at its top, for sim and real alike) and apply it.
    pub fn load_settings(&mut self) {
        let Some(dir) = self.settings_dir() else {
            return;
        };
        self.settings = crate::settings::load(&dir);
        self.apply_settings();
        if let Some(w) = self.settings.warnings.first() {
            let more = self.settings.warnings.len() - 1;
            let more = if more > 0 {
                format!(" (and {more} more: see Settings)")
            } else {
                String::new()
            };
            self.message = Some(format!("settings: {w}{more}"));
        }
    }

    /// Where `settings.txt` is: the top of the data dir (not a sim session's folder: one file for sim and real).
    pub fn settings_dir(&self) -> Option<PathBuf> {
        self.data_dir
            .clone()
            .or_else(crate::gates::flash::default_data_dir)
    }

    /// The settings' effects on the screen as it is: times, the flasher forms' slow cable mode, the Radio tab's
    /// preselected port.
    pub fn apply_settings(&mut self) {
        crate::tui::local_time::set_utc(self.settings.times == crate::settings::Times::Utc);
        self.flasher.forms.backup.slow_cable = self.settings.slow_cable;
        self.flasher.forms.recover.slow_cable = self.settings.slow_cable;
        self.apply_settings_port();
    }

    /// The Radio tab's list starts on the preferred port, when it is listed.
    pub fn apply_settings_port(&mut self) {
        if let Some(i) = self.preferred_port_index() {
            self.selected = i;
        }
    }

    /// The preferred port's place in the Radio tab's list, when it is listed.
    fn preferred_port_index(&self) -> Option<usize> {
        let want = self.settings.port.as_deref()?;
        self.ports.iter().position(|p| p.path == want)
    }

    /// The search ended with `found` (the worker's result; tests call it with their own): the Codeplug tab reads
    /// the one radio, asks which of several, or opens the file picker saying why there is none.
    pub fn finish_find_radio(&mut self, found: Found) {
        editor_ui::radio_found(self, found, Vec::new());
    }

    /// `fw` was identified on `port`: the picked port, its firmware and access, as the Radio tab's Enter sets them.
    pub fn take_radio(&mut self, port: String, fw: Firmware) {
        self.port = Some(port);
        self.set_firmware(fw);
    }

    /// `fw` identified: its access, each area's, and the Radio tab.
    fn set_firmware(&mut self, fw: Firmware) {
        self.access = Some(access_for_area(&fw, Area::Codeplug, &self.known_good));
        self.areas = Some(access_by_area(&fw, &self.known_good));
        self.firmware = Some(fw);
        self.screen = Screen::Identity;
    }

    fn run_job(&mut self, cmd: OpCmd, job: Job) {
        self.close_op_input();
        self.flasher.progress = None;
        self.flasher.rom_box.clear();
        let op = Op::start_with(
            cmd,
            self.session.clone(),
            self.data_dir.clone(),
            self.known_good.clone(),
        );
        self.op = Some(RunningOp {
            op,
            job,
            errors: Vec::new(),
        });
    }

    /// Close the input line an operation asked on. A line the Codeplug tab is typing a field into is not the
    /// operation's and is left alone.
    fn close_op_input(&mut self) {
        if !self.codeplug.editing() {
            self.input = InputLine::default();
        }
    }

    /// Append a line to the log, dropping the oldest past [`LOG_CAP`].
    pub fn push_log(&mut self, line: LogLine) {
        self.log.push(line);
        if self.log.len() > LOG_CAP {
            let extra = self.log.len() - LOG_CAP;
            self.log.drain(..extra);
            self.log_dropped += extra;
        }
    }

    /// An operation's output line: logged, and read for the progress count and the boot ROM's instructions (and,
    /// on stderr, kept for the result's error lines).
    pub fn push_op_line(&mut self, text: String, err: bool) {
        let f = &mut self.flasher;
        if let Some(p) = flasher::progress_of(&text) {
            f.progress = Some(p);
            // the radio answered: the switch-off / switch-on instruction is done with
            f.rom_box.clear();
        }
        if text.contains(SWITCH_OFF) || text.contains(SWITCH_ON) {
            f.rom_box = vec![text.trim().to_string()];
        } else if !f.rom_box.is_empty() && text.contains("waiting for the radio's boot ROM") {
            f.rom_box.truncate(1);
            f.rom_box.push(text.trim().to_string());
        }
        if err
            && !text.trim().is_empty()
            && let Some(run) = &mut self.op
        {
            run.errors.push(text.clone());
            if run.errors.len() > RESULT_ERRORS {
                run.errors.remove(0);
            }
        }
        self.push_log(LogLine { text, err });
    }

    /// The operation ended: the next command of its chain, or its result line, the backups list read again, and the
    /// radio identified again (the status bar and Radio tab).
    fn finish(
        &mut self,
        step: Step,
        cmd: FlashCmd,
        then: Option<FlashCmd>,
        errors: Vec<String>,
        f: Flashed,
    ) {
        if let Some(next) = then {
            if f.code == 0 {
                self.launch(step, next, None);
                return;
            }
            // `flash check` refused the image: the radio was not touched
            self.flasher.result = Some(flasher::check_refused(&f, errors));
            self.last_done = Some((step, f));
            return;
        }
        self.flasher.result = Some(flasher::result_for(step, &cmd, &f, errors));
        if let (Step::Install, FlashCmd::Write(w)) = (step, &cmd)
            && (f.report.is_some() || flasher::already_held(&cmd, &f))
        {
            // Verify's default: the image just written (or found already on the radio)
            let v = &mut self.flasher.forms.verify;
            v.image = w.image.display().to_string();
            v.manifest = w
                .manifest
                .as_ref()
                .map(|m| m.display().to_string())
                .unwrap_or_default();
        }
        self.last_done = Some((step, f));
        flasher::refresh_backups(self);
        self.refresh_identity();
    }

    /// Identify the radio again on a worker (the session's radio in sim mode, else the port): the status bar and the
    /// Radio tab then show what it runs now. Only between operations.
    fn refresh_identity(&mut self) {
        let Some(port) = self.port.clone() else {
            return;
        };
        if self.op.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let session = self.session.clone();
        // a thread that cannot be started drops `tx`: `poll_identity` reports it as the identify stopping
        let _ = std::thread::Builder::new()
            .name(crate::tui::op::IDENTIFY_THREAD.into())
            .spawn(move || {
                let _ = tx.send(match session {
                    Some(s) => s.identify(),
                    None => identify_settled(
                        || connect_port(&port),
                        SETTLE_TRIES,
                        Duration::from_secs(2),
                    ),
                });
            });
        self.identifying = Some(rx);
    }

    /// Fetch the known-good list on its own thread, so the first frame never waits for the network: the data dir's
    /// cache (a read of one small file) is what the app starts with ([`crate::known_good_fetch::current`]); when
    /// the download answers, [`App::drain_events`] takes it, and the access shown is decided again.
    pub fn start_known_good_refresh(
        &mut self,
        data_dir: PathBuf,
        fetch: Box<dyn crate::known_good_fetch::Fetch + Send>,
    ) {
        self.known_good = crate::known_good_fetch::current(&data_dir);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // a failed refresh's one `note:` line goes to the status line, not to the terminal the UI owns
            let mut note = Vec::new();
            let list = crate::known_good_fetch::ensure_fresh(
                &data_dir,
                &*fetch,
                std::time::SystemTime::now(),
                &mut note,
            );
            let note = String::from_utf8_lossy(&note).trim().to_string();
            let _ = tx.send((list, (!note.is_empty()).then_some(note)));
        });
        self.known_good_rx = Some(rx);
    }

    /// Take the background refresh's list when it has answered, and decide the access of the identified radio again
    /// by it.
    fn poll_known_good(&mut self) {
        let Some(rx) = &self.known_good_rx else {
            return;
        };
        let (list, note) = match rx.try_recv() {
            Ok(l) => l,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.known_good_rx = None;
                return;
            }
        };
        self.known_good_rx = None;
        if let Some(note) = note
            && self.message.is_none()
        {
            self.message = Some(note);
        }
        if list != self.known_good {
            self.known_good = list;
            if let Some(fw) = self.firmware.clone() {
                self.access = Some(access_for_area(&fw, Area::Codeplug, &self.known_good));
                self.areas = Some(access_by_area(&fw, &self.known_good));
            }
        }
    }

    fn poll_identity(&mut self) {
        let Some(rx) = &self.identifying else { return };
        let got = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("the identify stopped unexpectedly".into()),
        };
        self.identifying = None;
        match got {
            Ok(fw) => self.set_firmware(fw),
            Err(msg) => {
                self.access = None;
                self.areas = None;
                self.firmware = None;
                self.screen = Screen::Error(format!(
                    "after the operation the radio did not identify: {msg}. Switch it off and on, then press Esc \
                     and pick the port again"
                ));
            }
        }
    }

    /// Move everything the operation has sent so far into the log (never blocks; main calls it every tick, also
    /// while the terminal is too small to draw the log). `WantsInput` opens the input line and brings the Flasher
    /// tab up so the question is seen; `Done` ends the operation. Also saves the editor's draft when one is due
    /// ([`editor_ui::tick`]).
    pub fn drain_events(&mut self) {
        editor_ui::tick(self);
        crate::tui::dmrids_ui::tick(self);
        self.poll_identity();
        picker::poll(self);
        self.poll_known_good();
        loop {
            let Some(run) = &self.op else { return };
            let ev = match run.op.events.try_recv() {
                Ok(ev) => ev,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.push_log(LogLine {
                        text: "the operation's worker went away without a result".into(),
                        err: true,
                    });
                    self.op = None;
                    self.close_op_input();
                    self.flasher.progress = None;
                    self.flasher.rom_box.clear();
                    return;
                }
            };
            match ev {
                OpEvent::Out(text) => {
                    if matches!(run.job, Job::FindRadio { .. }) {
                        // the port being tried, in the status bar
                        self.message = Some(text.clone());
                    }
                    self.push_op_line(text, false)
                }
                OpEvent::Err(text) => self.push_op_line(text, true),
                OpEvent::WantsInput => {
                    // the question takes the line: a field being typed on the Codeplug tab is dropped (the model
                    // never had it)
                    // (said on both tabs: the question brings the Flasher tab up)
                    if self.codeplug.edit.take().is_some() {
                        self.codeplug.message = Some(FIELD_DROPPED.into());
                        self.message = Some(FIELD_DROPPED.into());
                    }
                    // and a modal is closed: it would take the answer's keys and hide the question
                    if self.modal.take().is_some() {
                        self.message = Some(MODAL_DROPPED.into());
                    }
                    self.input = InputLine {
                        open: true,
                        text: String::new(),
                    };
                    self.tab = Tab::Flasher;
                }
                OpEvent::Done(done) => {
                    let RunningOp { job, errors, .. } =
                        self.op.take().expect("an operation was running");
                    self.close_op_input();
                    self.flasher.progress = None;
                    self.flasher.rom_box.clear();
                    match (job, done) {
                        (Job::Flash { step, cmd, then }, OpDone::Flash(f)) => {
                            self.finish(step, cmd, then, errors, *f)
                        }
                        (Job::Codeplug(job), OpDone::Codeplug(c)) => {
                            let wrote = matches!(job, CodeplugJob::Write { .. });
                            editor_ui::op_done(self, job, c, errors);
                            if wrote {
                                // the radio restarts after a write's session closes: the status bar follows it
                                self.refresh_identity();
                            }
                        }
                        // a job's `Op` runs the command the job was started with: never here
                        (Job::Flash { step, .. }, OpDone::Codeplug(c)) => {
                            self.last_done = Some((step, Flashed::code(c.code)))
                        }
                        (Job::FindRadio { rev }, OpDone::FindRadio(found)) => {
                            self.message = None;
                            if self.editor.as_ref().map(Editor::revision) == rev {
                                editor_ui::radio_found(self, found, errors);
                            } else {
                                self.codeplug.message = Some(
                                    "the codeplug was edited while a radio was looked for: nothing opened"
                                        .into(),
                                );
                            }
                        }
                        (Job::FindRadio { .. }, _) | (_, OpDone::FindRadio(_)) => {}
                        (Job::Codeplug(_), OpDone::Flash(_)) => {}
                    }
                    if self.op.is_none() {
                        return;
                    }
                }
            }
        }
    }

    /// Pasted text for the input line: only up to the first newline is kept (a paste must never submit or hold a
    /// second line); ignored unless the line is open.
    pub fn paste(&mut self, text: &str) {
        // a modal takes only keys, except that a file picker takes a pasted path (a file dragged into the terminal
        // arrives as one); nothing reaches what is under a modal
        if let Some(modal) = self.modal.as_mut() {
            if let Modal::File { picker, .. } = modal {
                picker.paste(text);
            }
            return;
        }
        if self.tab == Tab::Settings && crate::tui::settings_ui::paste(self, text) {
            return;
        }
        if self.tab == Tab::DmrIds && crate::tui::dmrids_ui::paste(self, text) {
            return;
        }
        if !self.input.open {
            return;
        }
        let first = text.split(['\n', '\r']).next().unwrap_or("");
        self.input
            .text
            .extend(first.chars().filter(|c| !c.is_control()));
    }

    fn refresh_ports(&mut self) {
        self.ports = (self.port_source)();
        self.selected = self.selected.min(self.ports.len().saturating_sub(1));
    }
}

/// What the Radio tab says while the port is in use: an operation, or the identify after it.
fn busy_message(app: &App) -> &'static str {
    if app.op.is_some() {
        OP_RUNNING
    } else if app.fetching.is_some() {
        DOWNLOADING
    } else if app.dmrids.busy() {
        crate::tui::dmrids_ui::RADIOS_IN_USE
    } else {
        IDENTIFYING
    }
}

pub fn update(
    app: &mut App,
    action: Action,
    connect: &mut dyn FnMut(&str) -> Result<Firmware, String>,
) {
    app.message = None;
    let radio = app.tab == Tab::Radio;
    match action {
        Action::Quit => {
            if app.op.is_some() {
                app.message = Some(OP_RUNNING.into());
            } else if app.fetching.is_some() {
                app.message = Some(DOWNLOADING.into());
            } else if crate::tui::dmrids_ui::ask_quit(app) {
                // radios are being written: `y` stops them, and the app quits when every one has stopped
            } else if !editor_ui::ask_quit(app) {
                app.quit = true;
            }
        }
        Action::NextTab | Action::PrevTab => {
            if app.input.open {
                app.message = Some("answer the question or press Esc first".into());
            } else {
                let by = if action == Action::NextTab {
                    1
                } else {
                    Tab::ALL.len() - 1
                };
                app.tab = app.tab.step(by);
            }
        }
        Action::PageUp | Action::PageDown => {
            if app.tab == Tab::Flasher {
                let total = app.log.len() + usize::from(app.log_dropped > 0);
                let s = &mut app.flasher.scroll;
                *s = if action == Action::PageUp {
                    (*s + LOG_PAGE).min(total)
                } else {
                    s.saturating_sub(LOG_PAGE)
                };
            }
        }
        Action::Char(c) if app.input.open => {
            if !c.is_control() {
                app.input.text.push(c);
            }
        }
        Action::Backspace if app.input.open => {
            app.input.text.pop();
        }
        Action::Back if app.input.open => {
            // end of input: the gate takes it as no answer
            if let Some(run) = &app.op {
                run.op.cancel_input();
            }
            app.push_log(LogLine {
                text: "(no answer)".into(),
                err: false,
            });
            app.input = InputLine::default();
        }
        Action::Select if app.input.open => {
            let line = std::mem::take(&mut app.input.text);
            app.input.open = false;
            if let Some(run) = &app.op {
                run.op.answer(line.clone());
            }
            app.push_log(LogLine {
                text: line,
                err: false,
            });
        }
        // while an operation runs the form is hidden: it takes no keys (PgUp/PgDn and the input line are above)
        _ if app.tab == Tab::Flasher && app.op.is_some() => {}
        _ if app.tab == Tab::Flasher => flasher::update(app, action),
        Action::Char(_) | Action::Backspace | Action::Delete => {}
        Action::Up => {
            if radio && app.screen == Screen::PortPicker {
                app.selected = app.selected.saturating_sub(1);
            }
        }
        Action::Down => {
            if radio && app.screen == Screen::PortPicker && app.selected + 1 < app.ports.len() {
                app.selected += 1;
            }
        }
        Action::Refresh => {
            if radio && app.screen == Screen::PortPicker {
                app.refresh_ports();
            }
        }
        Action::Back => {
            if !radio {
                return;
            }
            // the port stays the one an operation (or the identify after it) runs on
            if app.busy() {
                app.message = Some(busy_message(app).into());
                return;
            }
            app.screen = Screen::PortPicker;
            app.port = None;
            app.firmware = None;
            app.access = None;
            app.areas = None;
        }
        Action::Select => {
            if !radio || app.screen != Screen::PortPicker {
                return;
            }
            if app.busy() {
                app.message = Some(busy_message(app).into());
                return;
            }
            let Some(p) = app.ports.get(app.selected) else {
                return;
            };
            let path = p.path.clone();
            app.port = Some(path.clone());
            match connect(&path) {
                Ok(fw) => app.take_radio(path, fw),
                Err(msg) => app.screen = Screen::Error(msg),
            }
        }
    }
}

/// Identifies a real port gets after an operation: the radio restarts (about 10 s), and until its debug link is up
/// it answers nothing or only through the CPS shim, which would show it read-only.
const SETTLE_TRIES: u32 = 8;

/// `probe` until the radio answers on its debug link (or as stock firmware), at most `tries` times `pause` apart;
/// else the last answer. After an operation the radio is restarting, and an early answer is not what it runs.
pub fn identify_settled(
    mut probe: impl FnMut() -> Result<Firmware, String>,
    tries: u32,
    pause: Duration,
) -> Result<Firmware, String> {
    let mut last = Err("the radio was not identified".to_string());
    for i in 0..tries.max(1) {
        if i > 0 {
            std::thread::sleep(pause);
        }
        last = probe();
        if matches!(
            last,
            Ok(Firmware::OpenFw {
                via: Link::DebugLink,
                ..
            } | Firmware::Stock { .. })
        ) {
            break;
        }
    }
    last
}

/// The real connect: open the port behind the read-only guard and identify.
/// A `sim:` path answers from the simulated radio instead.
pub fn connect_port(path: &str) -> Result<Firmware, String> {
    if path.starts_with("sim:") {
        return sim::connect(path);
    }
    let mut t = open_readonly(path).map_err(|e| e.to_string())?;
    identify(&mut t, &Timing::default()).map_err(|e| e.to_string())
}
