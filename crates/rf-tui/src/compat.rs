//! The firmware this build may write to, per family. Unknown firmware, or a family this build cannot tell, means
//! read-only.

use dm32_codeplug::Family;
use dm32_proto::identify::{Firmware, Link};
use dm32_proto::version::{RadioFamily, family};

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
    /// The VERSION reply does not say which family the radio runs (spec §8.2): codeplug writes, iddb writes and live
    /// control are blocked; identify, flash commands and codeplug reads are not.
    UnknownFamily {
        radio_git: String,
    },
    StockFirmware,
    ProgrammingLocked,
    LockStateUnknown,
}

/// Git hashes this build was ported and tested against for `f` (none for [`RadioFamily::Unknown`]).
pub fn known_gits(f: RadioFamily) -> Vec<String> {
    let doc: toml::Table = COMPAT_TOML.parse().expect("compat.toml is valid TOML");
    doc.get("known")
        .and_then(|k| k.as_array())
        .map(|a| {
            a.iter()
                .filter(|e| e.get("family").and_then(|g| g.as_str()) == Some(f.name()))
                .filter_map(|e| e.get("git").and_then(|g| g.as_str()).map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// The family the radio runs: from the VERSION reply over the debug link; on the CPS-shim path (no VERSION) from the
/// `R 9` git matched against the per-family known lists, else unknown (spec §8.2). `None` for stock firmware.
pub fn radio_family(fw: &Firmware) -> Option<RadioFamily> {
    match fw {
        Firmware::Stock { .. } => None,
        Firmware::OpenFw {
            version,
            via: Link::CpsShim,
            ..
        } => Some(
            [RadioFamily::Fork, RadioFamily::Upstream]
                .into_iter()
                .find(|&f| known_gits(f).contains(&version.git))
                .unwrap_or(RadioFamily::Unknown),
        ),
        Firmware::OpenFw { version, .. } => Some(family(version)),
    }
}

/// The codeplug family to interpret an image with, from the radio's: fork and upstream map to themselves.
///
/// Unknown never reaches a decode for a write (`access_for` blocks it), and stock firmware has no family. A read of
/// either keeps today's behaviour (the fork's reading).
// R2e: `--family` and the image heuristic decide for an Unknown or stock radio.
pub fn codeplug_family(f: Option<RadioFamily>) -> Family {
    match f {
        Some(RadioFamily::Upstream) => Family::Upstream,
        Some(RadioFamily::Fork) | Some(RadioFamily::Unknown) | None => Family::Fork,
    }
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
            let fam = family(version);
            if fam == RadioFamily::Unknown {
                return Access::ReadOnly(ReadOnlyReason::UnknownFamily {
                    radio_git: version.git.clone(),
                });
            }
            let known = known_gits(fam);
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
        Access::ReadOnly(ReadOnlyReason::UnknownFamily { radio_git }) => format!(
            "read-only: this build cannot tell whether the radio's firmware {radio_git} is the DM32-nxdn-p25 fork or upstream RadioFoundry; codeplug writes, database writes and live control stay off"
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
