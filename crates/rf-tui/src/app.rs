//! TUI state and its synchronous `update`. Connecting is injected so tests
//! need no serial port; the real app runs it on a worker thread (main.rs).

use dm32_proto::identify::{Firmware, Timing, identify};
use dm32_proto::ports::{PortInfo, list_ports};
use dm32_proto::serial::open_readonly;

use crate::compat::{Access, access_for};
use crate::sim;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    PortPicker,
    Identifying,
    Identity,
    Error(String),
}

pub struct App {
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
        _ => None,
    }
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
    match action {
        Action::Quit => app.quit = true,
        Action::Up => {
            if app.screen == Screen::PortPicker {
                app.selected = app.selected.saturating_sub(1);
            }
        }
        Action::Down => {
            if app.screen == Screen::PortPicker && app.selected + 1 < app.ports.len() {
                app.selected += 1;
            }
        }
        Action::Refresh => {
            if app.screen == Screen::PortPicker {
                app.refresh_ports();
            }
        }
        Action::Back => {
            app.screen = Screen::PortPicker;
            app.port = None;
            app.firmware = None;
            app.access = None;
        }
        Action::Select => {
            if app.screen != Screen::PortPicker {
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
