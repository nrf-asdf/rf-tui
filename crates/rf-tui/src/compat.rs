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

/// Whether `tag` is a release this build was ported and tested against for `family`: a `known` entry of that family
/// whose `release` is the tag. (An upstream entry has none until an upstream release exists: its git is in the
/// manifest, not the tag, so `known_gits` still decides what is writable.)
pub fn known_release(family: RadioFamily, tag: &str) -> bool {
    let doc: toml::Table = COMPAT_TOML.parse().expect("compat.toml is valid TOML");
    doc.get("known")
        .and_then(|k| k.as_array())
        .is_some_and(|a| {
            a.iter().any(|e| {
                e.get("family").and_then(|g| g.as_str()) == Some(family.name())
                    && e.get("release").and_then(|r| r.as_str()) == Some(tag)
            })
        })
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

/// The codeplug family to interpret an image with, from the radio's: fork and upstream map to themselves; `None` for an
/// Unknown radio and for stock firmware (no family), where a read needs `--family` (spec §8.2) and a write never gets
/// this far (`access_for` refuses it).
pub fn codeplug_family(f: Option<RadioFamily>) -> Option<Family> {
    match f {
        Some(RadioFamily::Fork) => Some(Family::Fork),
        Some(RadioFamily::Upstream) => Some(Family::Upstream),
        Some(RadioFamily::Unknown) | None => None,
    }
}

/// The family a firmware image is for (ruling R23): its git in one family's known list, else its manifest's
/// `features` naming one family's switches only (the token sets `family` reads in VERSION). `None`: it cannot be
/// told (an unknown git and no manifest, or one naming both families' switches or neither).
pub fn firmware_family(git: Option<&str>, features: Option<&str>) -> Option<RadioFamily> {
    if let Some(g) = git
        && let Some(f) = [RadioFamily::Fork, RadioFamily::Upstream]
            .into_iter()
            .find(|&f| known_gits(f).iter().any(|k| k == g))
    {
        return Some(f);
    }
    let tokens: Vec<&str> = features?
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    let any_of = |set: &[&str]| tokens.iter().any(|t| set.contains(t));
    match (
        any_of(&dm32_proto::version::FORK_ONLY_TOKENS),
        any_of(&dm32_proto::version::UPSTREAM_ONLY_TOKENS),
    ) {
        (true, false) => Some(RadioFamily::Fork),
        (false, true) => Some(RadioFamily::Upstream),
        _ => None,
    }
}

/// Where ruling R23's warning stands, which decides its advice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FamilyCheck {
    /// In a flash plan whose migration check read the radio's codeplug: the check's line follows.
    Below,
    /// Before a TUI install runs: the install reads the codeplug and runs the check before the loader.
    OnRun,
    /// Where no check runs (the codeplug could not be read): read it and run `codeplug migrate-check` first.
    NotRun,
}

/// Ruling R23: a firmware for one family going to a radio that runs the other (both known), in one line: the
/// radio's codeplug will be read with the other family's meanings once it runs it. `check`: whether the migration
/// check reads the codeplug itself (then the line says so) or the operator should (`codeplug migrate-check`). `None`:
/// the same family, or either not known.
pub fn cross_family_warning(
    firmware: Option<RadioFamily>,
    radio: Option<RadioFamily>,
    check: FamilyCheck,
) -> Option<String> {
    let fw = codeplug_family(firmware)?;
    let r = codeplug_family(radio)?;
    (fw != r).then(|| {
        let advice = match check {
            FamilyCheck::Below => "the migration check below reads it first".to_string(),
            FamilyCheck::OnRun => {
                "the install reads it and runs the migration check before the loader is sent".to_string()
            }
            FamilyCheck::NotRun => format!(
                "read it (codeplug read) and run `codeplug migrate-check --file FILE --family {} --to {}` first",
                r.name(),
                fw.name()
            ),
        };
        format!(
            "warning: this firmware is for {}, the radio runs {}: once installed, its codeplug will be read with the \
             other family's meanings; {advice}",
            crate::codeplug_cmd::family_title(fw),
            crate::codeplug_cmd::family_title(r),
        )
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_release_is_by_family_and_tag() {
        assert!(known_release(RadioFamily::Fork, "v2026.11.29-144fc773"));
        assert!(!known_release(
            RadioFamily::Upstream,
            "v2026.11.29-144fc773"
        ));
        assert!(!known_release(RadioFamily::Fork, "v2026.11.30-aaaaaaaa"));
        assert!(!known_release(RadioFamily::Upstream, "v26.11"));
        assert!(!known_release(RadioFamily::Unknown, "v26.11"));
    }

    /// Ruling R23: a firmware's family from its git (the known lists) or its manifest's switches.
    #[test]
    fn firmware_family_from_git_or_features() {
        assert_eq!(
            firmware_family(Some("144fc773"), None),
            Some(RadioFamily::Fork)
        );
        assert_eq!(
            firmware_family(Some("dd35ee19"), None),
            Some(RadioFamily::Upstream)
        );
        assert_eq!(firmware_family(Some("deadbee1"), None), None);
        assert_eq!(
            firmware_family(Some("deadbee1"), Some("FM,DMR,YSF,M17")),
            Some(RadioFamily::Fork)
        );
        assert_eq!(
            firmware_family(None, Some("FM DMR_AES SUPPORT_INFO")),
            Some(RadioFamily::Upstream)
        );
        assert_eq!(firmware_family(None, Some("FM,DMR")), None);
        assert_eq!(firmware_family(None, Some("M17,DMR_AES")), None);
        // YSF is in both trees since upstream 7cdaf075: alone it names neither, beside one tree's token that tree
        assert_eq!(firmware_family(None, Some("FM,YSF")), None);
        assert_eq!(firmware_family(None, Some("YSF")), None);
        assert_eq!(
            firmware_family(None, Some("YSF,DMR_AES")),
            Some(RadioFamily::Upstream)
        );
    }

    /// Ruling R23: warned only when both families are known and differ; the advice names `codeplug migrate-check`
    /// only where no check runs (R3 final review).
    #[test]
    fn cross_family_warning_only_across_known_families() {
        let (f, u) = (Some(RadioFamily::Fork), Some(RadioFamily::Upstream));
        assert_eq!(
            cross_family_warning(f, u, FamilyCheck::NotRun).unwrap(),
            "warning: this firmware is for the DM32-nxdn-p25 fork, the radio runs upstream RadioFoundry: once \
             installed, its codeplug will be read with the other family's meanings; read it (codeplug read) and run \
             `codeplug migrate-check --file FILE --family upstream --to fork` first"
        );
        assert_eq!(
            cross_family_warning(f, u, FamilyCheck::Below).unwrap(),
            "warning: this firmware is for the DM32-nxdn-p25 fork, the radio runs upstream RadioFoundry: once \
             installed, its codeplug will be read with the other family's meanings; the migration check below reads \
             it first"
        );
        let on_run = cross_family_warning(f, u, FamilyCheck::OnRun).unwrap();
        assert!(
            on_run.ends_with(
                "the install reads it and runs the migration check before the loader is sent"
            ),
            "{on_run}"
        );
        for check in [FamilyCheck::Below, FamilyCheck::OnRun] {
            assert!(
                !cross_family_warning(f, u, check)
                    .unwrap()
                    .contains("migrate-check")
            );
        }
        assert!(
            cross_family_warning(u, f, FamilyCheck::NotRun)
                .unwrap()
                .contains("--family fork --to upstream")
        );
        for (fw, r) in [
            (Some(RadioFamily::Fork), Some(RadioFamily::Fork)),
            (Some(RadioFamily::Upstream), Some(RadioFamily::Upstream)),
            (Some(RadioFamily::Fork), Some(RadioFamily::Unknown)),
            (Some(RadioFamily::Fork), None),
            (None, Some(RadioFamily::Upstream)),
        ] {
            assert_eq!(
                cross_family_warning(fw, r, FamilyCheck::Below),
                None,
                "{fw:?} on {r:?}"
            );
        }
    }
}
