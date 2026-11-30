use clap::Parser;
use rf_tui::cli::{self, Command};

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
}

fn main() {
    match Cli::parse().command {
        Some(cmd) => std::process::exit(cli::run(cmd)),
        None => {
            println!("TUI not built yet; try `rf-tui ports` or `rf-tui identify --port PATH`")
        }
    }
}
