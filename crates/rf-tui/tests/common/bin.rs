//! The only way a test runs the rf-tui binary: `HOME` and `LOCALAPPDATA` always point into a temp dir, so
//! the start-up data dir migration (and anything else that reads the data dir) never sees the user's real
//! `~/.local/share`, and `RF_TUI_OFFLINE` is set, so the binary never reaches the network (tests/data_dir.rs `binary_spawns_go_through_the_isolated_helper` holds every test file to this).

#![allow(dead_code)] // each test file that includes this uses some of it

use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::process::Command;

/// The binary with `HOME` at `home` and `LOCALAPPDATA` at `home/.local/share`, so its data dir is
/// `home/.local/share/rf-tui` on every platform.
pub fn bin_at(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_rf-tui"));
    c.env("HOME", home)
        .env("LOCALAPPDATA", home.join(".local").join("share"))
        // tests never reach the network: no known-good refresh, no release list
        .env("RF_TUI_OFFLINE", "1");
    c
}

/// The binary with a fresh, empty temp dir as `HOME` (and `LOCALAPPDATA`), removed when this is dropped: use it as a
/// temporary, `bin().args(..).output()`, and the dir lives until the statement ends.
pub fn bin() -> Bin {
    let home = tempfile::Builder::new()
        .prefix("rftui-test-home")
        .tempdir()
        .expect("a temp HOME");
    Bin {
        cmd: bin_at(home.path()),
        _home: home,
    }
}

pub struct Bin {
    cmd: Command,
    _home: tempfile::TempDir,
}

impl Deref for Bin {
    type Target = Command;
    fn deref(&self) -> &Command {
        &self.cmd
    }
}

impl DerefMut for Bin {
    fn deref_mut(&mut self) -> &mut Command {
        &mut self.cmd
    }
}
