//! The firmware this build may write to. Unknown firmware means read-only.

use dm32_proto::identify::{Firmware, Link};

const COMPAT_TOML: &str = include_str!("../compat.toml");

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    ReadWrite,
    ReadOnly(ReadOnlyReason),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOnlyReason {
    UnknownFirmware {
        radio_git: String,
        known: Vec<String>,
    },
    StockFirmware,
    ProgrammingLocked,
    LockStateUnknown,
}

/// Git hashes this build was ported and tested against.
pub fn known_gits() -> Vec<String> {
    let doc: toml::Table = COMPAT_TOML.parse().expect("compat.toml is valid TOML");
    doc.get("known")
        .and_then(|k| k.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|e| e.get("git").and_then(|g| g.as_str()).map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

pub fn access_for(fw: &Firmware) -> Access {
    match fw {
        Firmware::Stock { .. } => Access::ReadOnly(ReadOnlyReason::StockFirmware),
        // The shim path never reads the lock flag (VersionInfo is defaulted), so
        // "not locked" there means "unknown", not "unlocked".
        Firmware::OpenFw {
            via: Link::CpsShim, ..
        } => Access::ReadOnly(ReadOnlyReason::LockStateUnknown),
        Firmware::OpenFw { version, .. } => {
            if version.programming_locked {
                return Access::ReadOnly(ReadOnlyReason::ProgrammingLocked);
            }
            let known = known_gits();
            if known.contains(&version.git) {
                Access::ReadWrite
            } else {
                Access::ReadOnly(ReadOnlyReason::UnknownFirmware {
                    radio_git: version.git.clone(),
                    known,
                })
            }
        }
    }
}

pub fn describe(a: &Access) -> String {
    match a {
        Access::ReadWrite => "read & write".to_string(),
        Access::ReadOnly(ReadOnlyReason::UnknownFirmware { radio_git, known }) => format!(
            "read-only: the radio runs firmware {radio_git}, which this build does not know (it knows {}); get a newer rf-tui to write to it",
            known.join(", ")
        ),
        Access::ReadOnly(ReadOnlyReason::StockFirmware) => {
            "read-only: stock Baofeng firmware; install the open firmware with the Flasher to edit the codeplug".to_string()
        }
        Access::ReadOnly(ReadOnlyReason::LockStateUnknown) => {
            "read-only: the radio answered only through the CPS shim, so this build cannot tell whether programming is locked".to_string()
        }
        Access::ReadOnly(ReadOnlyReason::ProgrammingLocked) => {
            "read-only: programming is locked on the radio (Settings › My radio › Unlock or relock programming)".to_string()
        }
    }
}
