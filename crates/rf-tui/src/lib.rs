//! rf-tui library surface: the compat table, the CLI commands and the TUI.

// `dm32_proto::guard::GatesPassed` is an `unsafe trait`: only a file that allows unsafe code back in can mint a
// write permit (the gate module; and safe_write.rs, for its OS calls). tests/permit_callers.rs in dm32-proto checks.
#![deny(unsafe_code)]

pub mod app;
pub mod awake;
pub mod bench;
pub mod cli;
pub mod codeplug_cmd;
pub mod compat;
pub mod confirm;
pub mod control;
pub mod data_dir;
pub mod dump;
pub mod fast_path;
pub mod flash_cmd;
pub mod gates;
pub mod iddb_batch;
pub mod iddb_cmd;
pub mod iddb_files;
pub mod iddb_scan;
pub mod key;
pub mod known_good_fetch;
pub mod live_cmd;
pub mod onair;
pub mod parrot;
pub mod radio_search;
pub mod releases;
pub mod safe_write;
pub mod settings;
pub mod sim;
pub mod term;
pub mod test_cmd;
pub mod timers;
pub mod tui;
pub mod ui;
pub mod write;
