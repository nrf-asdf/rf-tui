use clap::Parser;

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
struct Cli {}

fn main() {
    let _cli = Cli::parse();
}
