#![deny(unsafe_code)]

use std::io;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};
use dm32_proto::identify::Firmware;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event};
use ratatui::crossterm::execute;
use rf_tui::app::{Action, App, Screen, connect_port, on_key, update};
use rf_tui::cli::{self, Command};
use rf_tui::releases::GitHub;
use rf_tui::tui::editor_ui;
use rf_tui::tui::op::quiet_worker_panics;
use rf_tui::ui;

/// rf-tui: terminal programmer and flasher for the Baofeng DM-32UV (unofficial; not part of RadioFoundry).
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
    /// With `--sim`: the simulated radio runs an upstream RadioFoundry build instead of the fork's.
    #[arg(long, requires = "sim")]
    upstream: bool,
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
    // once, before anything reads the data dir (CLI and TUI alike), and the data dir fixed for the process; a failure
    // has moved nothing, keeps the old dir as the data dir, and does not stop the tool
    match rf_tui::data_dir::migrate_at_start() {
        Ok(m) => m.notices.iter().for_each(|n| eprintln!("rf-tui: {n}")),
        Err(e) => eprintln!("rf-tui: {e}; the old data dir stays in use for now"),
    }
    match cli.command {
        Some(cmd) => std::process::exit(cli::run(cmd)),
        None => {
            if let Err(e) = run_tui(cli.sim, cli.upstream) {
                eprintln!("rf-tui: {e}");
                std::process::exit(1);
            }
        }
    }
}

type Pending = Receiver<Result<Firmware, String>>;

fn run_tui(sim: bool, sim_upstream: bool) -> io::Result<()> {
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
    let mut app =
        App::new(sim, Box::new(GitHub::fork())).with_upstream(Box::new(GitHub::upstream()));
    if sim_upstream {
        app = app.with_sim_upstream();
    }
    // settings.txt (the times, slow cable mode, the preferred port, where the file picker opens); a line it can't use is
    // said on the status line
    app.load_settings();
    // the known-good list: the cache now, the download when it arrives; never in the way of the first frame
    // (none with RF_TUI_OFFLINE set)
    if let Some(dir) = rf_tui::data_dir::data_dir().filter(|_| !rf_tui::known_good_fetch::offline())
    {
        app.start_known_good_refresh(dir, Box::new(rf_tui::known_good_fetch::Https));
    }
    // a draft left by a crash or a quit asks whether to restore it
    editor_ui::offer_draft(&mut app);
    let result = event_loop(&mut terminal, &mut app);
    // every way out, a terminal error included: a draft change held back by the debounce is saved
    editor_ui::flush(&mut app);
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

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> io::Result<()> {
    let mut pending: Option<Pending> = None;
    while !app.quit {
        app.drain_events();
        terminal.draw(|f| ui::render(app, f))?;

        if let Some(rx) = &pending {
            match rx.try_recv() {
                Ok(result) => {
                    pending = None;
                    app.screen = Screen::PortPicker;
                    update(app, Action::Select, &mut |_| result.clone());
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
        if let Some(path) = on_key(app, key, pending.is_some()) {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(connect_port(&path));
            });
            pending = Some(rx);
        }
    }
    Ok(())
}
