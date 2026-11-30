use std::io;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use clap::Parser;
use dm32_proto::identify::Firmware;
use rf_tui::app::{Action, App, Screen, connect_port, update};
use rf_tui::cli::{self, Command};
use rf_tui::ui;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};

/// Terminal programmer and flasher for the Baofeng DM-32UV.
#[derive(Parser)]
#[command(
    name = "rf-tui",
    version = concat!(
        env!("CARGO_PKG_VERSION"),
        " (web app ", env!("DM32_WEBAPP_COMMIT"),
        ", firmware ", env!("DM32_FW_GIT"), ")"
    )
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Run the TUI against a simulated radio instead of a serial port.
    #[arg(long)]
    sim: bool,
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        Some(cmd) => std::process::exit(cli::run(cmd)),
        None => {
            if let Err(e) = run_tui(cli.sim) {
                eprintln!("rf-tui: {e}");
                std::process::exit(1);
            }
        }
    }
}

fn action_for(key: KeyEvent) -> Option<Action> {
    if key.kind != KeyEventKind::Press {
        return None;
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

type Pending = Receiver<Result<Firmware, String>>;

fn run_tui(sim: bool) -> io::Result<()> {
    // `init` enters raw mode and the alternate screen, and installs a panic
    // hook that restores the terminal before the default hook prints.
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, App::new(sim));
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut DefaultTerminal, mut app: App) -> io::Result<()> {
    let mut pending: Option<Pending> = None;
    while !app.quit {
        terminal.draw(|f| ui::render(&app, f))?;

        if let Some(rx) = &pending {
            match rx.try_recv() {
                Ok(result) => {
                    pending = None;
                    app.screen = Screen::PortPicker;
                    update(&mut app, Action::Select, &mut |_| result.clone());
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    pending = None;
                    app.screen = Screen::Error("identify worker stopped unexpectedly".into());
                }
            }
        }

        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        let Some(action) = action_for(key) else {
            continue;
        };
        if pending.is_some() {
            // While identifying only quitting is honoured.
            if action == Action::Quit {
                app.quit = true;
            }
            continue;
        }
        if action == Action::Select && app.screen == Screen::PortPicker {
            if let Some(p) = app.ports.get(app.selected) {
                let path = p.path.clone();
                let (tx, rx) = mpsc::channel();
                std::thread::spawn(move || {
                    let _ = tx.send(connect_port(&path));
                });
                app.port = Some(p.path.clone());
                app.screen = Screen::Identifying;
                pending = Some(rx);
            }
            continue;
        }
        update(&mut app, action, &mut |_| {
            unreachable!("Select is handled above")
        });
    }
    Ok(())
}
