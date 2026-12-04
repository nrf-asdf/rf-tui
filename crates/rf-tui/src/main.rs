#![deny(unsafe_code)]

use std::io;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};
use dm32_proto::identify::Firmware;
use rf_tui::app::{Action, App, Screen, Tab, action_for_app, connect_port, update};
use rf_tui::cli::{self, Command};
use rf_tui::releases::GitHub;
use rf_tui::tui::editor_ui;
use rf_tui::tui::op::quiet_worker_panics;
use rf_tui::ui;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event};
use ratatui::crossterm::execute;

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
    if cli.sim && cli.command.is_some() {
        Cli::command()
            .error(
                ErrorKind::ArgumentConflict,
                "--sim only applies to the TUI and cannot be combined with a subcommand",
            )
            .exit();
    }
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

type Pending = Receiver<Result<Firmware, String>>;

fn run_tui(sim: bool) -> io::Result<()> {
    // `init` enters raw mode and the alternate screen, and installs a panic
    // hook that restores the terminal before the default hook prints.
    let mut terminal = ratatui::init();
    // a panic here leaves no bracketed paste behind either: wraps ratatui's hook (which restores the rest)
    disable_paste_on_panic();
    // after both, so it wraps them: a panic on the flash worker is caught there and shown in the log, and must not
    // print over the alternate screen (nor touch the terminal's modes)
    quiet_worker_panics();
    // a paste arrives as one `Event::Paste` (the input line keeps its first line) instead of key presses
    let _ = execute!(io::stdout(), EnableBracketedPaste);
    let result = event_loop(&mut terminal, App::new(sim, Box::new(GitHub)));
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}

/// Wrap the current panic hook so a panic turns bracketed paste off before the hook restores the terminal.
fn disable_paste_on_panic() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        prev(info);
    }));
}

fn event_loop(terminal: &mut DefaultTerminal, mut app: App) -> io::Result<()> {
    let mut pending: Option<Pending> = None;
    while !app.quit {
        app.drain_events();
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
        let key = match event::read()? {
            Event::Key(key) => key,
            Event::Paste(text) => {
                app.paste(&text);
                continue;
            }
            _ => continue,
        };
        // the Codeplug tab reads its own keys (a, d, x, R, u, Ctrl-R, p ...); while identifying only quit counts
        if app.tab == Tab::Codeplug && pending.is_none() {
            editor_ui::key(&mut app, key);
            continue;
        }
        let Some(action) = action_for_app(&app, key) else {
            continue;
        };
        if pending.is_some() {
            // While identifying only quitting is honoured.
            if action == Action::Quit {
                app.quit = true;
            }
            continue;
        }
        if action == Action::Select
            && app.tab == Tab::Radio
            && app.screen == Screen::PortPicker
            && !app.input.open
            && !app.busy()
        {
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
