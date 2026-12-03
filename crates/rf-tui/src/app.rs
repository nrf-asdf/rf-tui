//! TUI state and its synchronous `update`. Connecting is injected so tests
//! need no serial port; the real app runs it on a worker thread (main.rs).

use dm32_proto::identify::{Firmware, Timing, identify};
use dm32_proto::ports::{PortInfo, list_ports};
use dm32_proto::serial::open_readonly;

use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;

use crate::compat::{Access, access_for};
use crate::flash_cmd::{FlashCmd, SimSession, sim_session};
use crate::gates::flash::Flashed;
use crate::sim;
use crate::tui::op::{Op, OpEvent};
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
    Radio,
    About,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Flasher, Tab::Radio, Tab::About];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Flasher => "Flasher",
            Tab::Radio => "Radio",
            Tab::About => "About",
        }
    }

    fn step(self, by: usize) -> Tab {
        let i = Tab::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Tab::ALL[(i + by) % Tab::ALL.len()]
    }
}

/// The flasher step an operation belongs to (Task 5 builds the forms; the step names the result line to show).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Backup,
    Install,
    Restore,
    Recover,
    Verify,
}

/// One line of the log pane: stdout plain, stderr (`err`) marked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub text: String,
    pub err: bool,
}

/// The operation in flight: its [`Op`] (kept until its `Done` arrives) and the step it belongs to.
pub struct RunningOp {
    pub op: Op,
    pub step: Step,
}

/// The one-line input for an operation's question. Text is accepted only while `open`, which an
/// [`OpEvent::WantsInput`] sets and an answer or cancel clears. It never holds a newline.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InputLine {
    pub open: bool,
    pub text: String,
}

pub const OP_RUNNING: &str = "an operation is running: wait for it to finish";

pub struct App {
    pub tab: Tab,
    /// The operation in flight; `None` once its `Done` has been drained.
    pub op: Option<RunningOp>,
    /// Every line every operation has streamed, in order (answers typed at a question are echoed in).
    pub log: Vec<LogLine>,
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
    pub screen: Screen,
    pub ports: Vec<PortInfo>,
    pub selected: usize,
    pub port: Option<String>,
    pub firmware: Option<Firmware>,
    pub access: Option<Access>,
    pub sim: bool,
    pub quit: bool,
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
        _ => None,
    }
}

/// [`action_for`] for the running app: while the input line is open every character is text (so `q` and `j` type),
/// otherwise the navigation keys apply. Ctrl-C always means quit.
pub fn action_for_app(app: &App, key: KeyEvent) -> Option<Action> {
    if key.kind == KeyEventKind::Press
        && app.input.open
        && !key.modifiers.contains(KeyModifiers::CONTROL)
        && let KeyCode::Char(c) = key.code
    {
        return Some(Action::Char(c));
    }
    action_for(key)
}

fn sim_port() -> PortInfo {
    PortInfo {
        path: sim::SIM_PORT.to_string(),
        vid: None,
        pid: None,
        product: Some("simulated DM-32UV".to_string()),
        likely_cable: false,
    }
}

impl App {
    pub fn new(sim: bool) -> Self {
        let mut app = App {
            tab: Tab::Radio,
            op: None,
            log: Vec::new(),
            input: InputLine::default(),
            last_done: None,
            session: sim.then(|| sim_session("sim").expect("`sim` is a simulator port")),
            data_dir: None,
            message: None,
            screen: Screen::PortPicker,
            ports: Vec::new(),
            selected: 0,
            port: None,
            firmware: None,
            access: None,
            sim,
            quit: false,
        };
        app.refresh_ports();
        app
    }

    /// Start `cmd` on a worker. In sim mode on the app's one session. Refused (`Err`, and the status message) while
    /// another operation runs. The log gets the equivalent command line first.
    pub fn start_op(&mut self, step: Step, cmd: FlashCmd) -> Result<(), String> {
        if self.op.is_some() {
            self.message = Some(OP_RUNNING.into());
            return Err(OP_RUNNING.into());
        }
        self.log.push(LogLine {
            text: format!("$ rf-tui flash {}", cmd.command_line()),
            err: false,
        });
        self.input = InputLine::default();
        let op = Op::start_in(cmd, self.session.clone(), self.data_dir.clone());
        self.op = Some(RunningOp { op, step });
        Ok(())
    }

    /// Move everything the operation has sent so far into the log (never blocks; main calls it every tick, also
    /// while the terminal is too small to draw the log). `WantsInput` opens the input line and brings the Flasher
    /// tab up so the question is seen; `Done` ends the operation.
    pub fn drain_events(&mut self) {
        loop {
            let Some(run) = &self.op else { return };
            let ev = match run.op.events.try_recv() {
                Ok(ev) => ev,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.log.push(LogLine {
                        text: "the operation's worker went away without a result".into(),
                        err: true,
                    });
                    self.op = None;
                    self.input = InputLine::default();
                    return;
                }
            };
            match ev {
                OpEvent::Out(text) => self.log.push(LogLine { text, err: false }),
                OpEvent::Err(text) => self.log.push(LogLine { text, err: true }),
                OpEvent::WantsInput => {
                    self.input = InputLine {
                        open: true,
                        text: String::new(),
                    };
                    self.tab = Tab::Flasher;
                }
                OpEvent::Done(f) => {
                    let step = run.step;
                    self.op = None;
                    self.input = InputLine::default();
                    self.last_done = Some((step, f));
                    return;
                }
            }
        }
    }

    /// Pasted text for the input line: only up to the first newline is kept (a paste must never submit or hold a
    /// second line); ignored unless the line is open.
    pub fn paste(&mut self, text: &str) {
        if !self.input.open {
            return;
        }
        let first = text.split(['\n', '\r']).next().unwrap_or("");
        self.input
            .text
            .extend(first.chars().filter(|c| !c.is_control()));
    }

    fn refresh_ports(&mut self) {
        self.ports = if self.sim {
            vec![sim_port()]
        } else {
            list_ports()
        };
        self.selected = self.selected.min(self.ports.len().saturating_sub(1));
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
            } else {
                app.quit = true;
            }
        }
        Action::NextTab | Action::PrevTab => {
            if app.input.open {
                app.message = Some("answer the question or press Esc first".into());
            } else {
                app.tab = app.tab.step(if action == Action::NextTab { 1 } else { 2 });
            }
        }
        Action::Char(c) => {
            if app.input.open && !c.is_control() {
                app.input.text.push(c);
            }
        }
        Action::Backspace => {
            if app.input.open {
                app.input.text.pop();
            }
        }
        Action::Back if app.input.open => {
            // end of input: the gate takes it as no answer
            if let Some(run) = &app.op {
                run.op.cancel_input();
            }
            app.log.push(LogLine {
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
            app.log.push(LogLine {
                text: line,
                err: false,
            });
        }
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
            app.screen = Screen::PortPicker;
            app.port = None;
            app.firmware = None;
            app.access = None;
        }
        Action::Select => {
            if !radio || app.screen != Screen::PortPicker {
                return;
            }
            if app.op.is_some() {
                app.message = Some(OP_RUNNING.into());
                return;
            }
            let Some(p) = app.ports.get(app.selected) else {
                return;
            };
            let path = p.path.clone();
            app.port = Some(path.clone());
            match connect(&path) {
                Ok(fw) => {
                    app.access = Some(access_for(&fw));
                    app.firmware = Some(fw);
                    app.screen = Screen::Identity;
                }
                Err(msg) => app.screen = Screen::Error(msg),
            }
        }
    }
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
