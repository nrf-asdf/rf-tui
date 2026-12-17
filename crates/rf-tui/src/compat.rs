//! The firmware this build may write to, per family and per area (codeplug writes, iddb writes, live control).
//! Unknown firmware, or a family this build cannot tell, means read-only.
//!
//! The fork's access comes from `compat.toml` ([`known_gits`]), the same in every area. An upstream build's comes from
//! the known-good list ([`known_good`]), one area at a time: every caller that decides access is handed the list.

use dm32_codeplug::Family;
use dm32_proto::identify::{Firmware, Link};
use dm32_proto::version::{RadioFamily, family};
pub use known_good::{Area, List};

const COMPAT_TOML: &str = include_str!("../compat.toml");
/// The known-good list as this build was released with it (an offline first run decides from it). build.rs copies
/// either the committed `known-good.toml` or, in a release build, a newer valid file named by `KNOWN_GOOD_FILE`.
const KNOWN_GOOD_TOML: &str = include_str!(concat!(env!("OUT_DIR"), "/known-good.toml"));

/// The known-good epochs this build was ported to: an upstream build is known-good for an area only through one of
/// these.
pub const SUPPORTED_EPOCHS: &[&str] = &["codeplug-0", "codeplug-1", "iddb-1", "live-1"];

/// The three areas, in the order they are shown.
pub const AREAS: [Area; 3] = [Area::Codeplug, Area::Iddb, Area::Live];

/// The embedded known-good list (`known-good.toml`, compiled in).
pub fn embedded_list() -> List {
    static PARSED: std::sync::OnceLock<List> = std::sync::OnceLock::new();
    PARSED
        .get_or_init(|| {
            known_good::parse(KNOWN_GOOD_TOML).expect("the embedded known-good.toml is valid")
        })
        .clone()
}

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
    /// An upstream build whose git is not in a supported epoch of `area` on the known-good list (updated
    /// `list_updated`).
    NotKnownGood {
        area: Area,
        radio_git: String,
        list_updated: String,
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
/// this far ([`access_for_area`] refuses it).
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

/// Each area's access, in [`AREAS`] order.
pub fn access_by_area(fw: &Firmware, list: &List) -> Vec<(Area, Access)> {
    AREAS
        .iter()
        .map(|&a| (a, access_for_area(fw, a, list)))
        .collect()
}

/// What may be done in `area`: stock, the CPS shim, a locked radio and an unknown family are read-only in every area;
/// the fork by `compat.toml` ([`known_gits`]); an upstream build by `list` ([`known_good::is_known_good`] with
/// [`SUPPORTED_EPOCHS`]).
pub fn access_for_area(fw: &Firmware, area: Area, list: &List) -> Access {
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
            if fam == RadioFamily::Upstream {
                return if known_good::is_known_good(list, area, &version.git, SUPPORTED_EPOCHS) {
                    Access::ReadWrite
                } else {
                    Access::ReadOnly(ReadOnlyReason::NotKnownGood {
                        area,
                        radio_git: version.git.clone(),
                        list_updated: list.updated.clone(),
                    })
                };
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
        Access::ReadOnly(ReadOnlyReason::NotKnownGood {
            area,
            radio_git,
            list_updated,
        }) => format!(
            "read-only for {}: upstream build {radio_git} is not on rf-tui's known-good list (list {})",
            area.name(),
            list_updated.get(..10).unwrap_or(list_updated)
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

/// Each area's access in one line: `read & write` or `read-only` when every area agrees, else
/// `read & write: codeplug · read-only: iddb, live`. A codeplug that is read-only only because the build is not on
/// the known-good list says it is writable after a round-trip check (spec 4.2).
pub fn describe_areas(areas: &[(Area, Access)]) -> String {
    describe_areas_as(areas, ROUND_TRIP_NOTE, ALL_ROUND_TRIP)
}

/// [`describe_areas`] in the status bar's short form, where the round-trip wording must fit 80 columns beside the
/// port, firmware and family: `read-only, round-trip` when no area is writable, `codeplug (round-trip)` among others.
pub fn describe_areas_short(areas: &[(Area, Access)]) -> String {
    describe_areas_as(areas, "(round-trip)", "read-only, round-trip")
}

/// [`describe_areas`] with the codeplug's round-trip note and the all-read-only wording given.
fn describe_areas_as(areas: &[(Area, Access)], note: &str, all: &str) -> String {
    let fallback = |a: &Access| {
        matches!(
            a,
            Access::ReadOnly(ReadOnlyReason::NotKnownGood {
                area: Area::Codeplug,
                ..
            })
        )
    };
    let rw: Vec<&str> = areas
        .iter()
        .filter(|(_, a)| *a == Access::ReadWrite)
        .map(|(area, _)| area.name())
        .collect();
    let ro: Vec<String> = areas
        .iter()
        .filter(|(_, a)| *a != Access::ReadWrite)
        .map(|(area, a)| {
            if fallback(a) {
                format!("{} {note}", area.name())
            } else {
                area.name().to_string()
            }
        })
        .collect();
    let any_fallback = areas.iter().any(|(_, a)| fallback(a));
    match (rw.is_empty(), ro.is_empty()) {
        (_, true) => "read & write".into(),
        (true, _) if any_fallback => all.into(),
        (true, _) => "read-only".into(),
        _ => format!(
            "read & write: {} · read-only: {}",
            rw.join(", "),
            ro.join(", ")
        ),
    }
}

/// What a codeplug read-only only for want of a list entry is: writable once the round trip passes.
const ROUND_TRIP_NOTE: &str = "(writable after a round-trip check)";
/// [`describe_areas`] when no area is writable and the codeplug is only for want of a list entry.
const ALL_ROUND_TRIP: &str = "read-only (codeplug writable after a round-trip check)";

/// An upstream build's standing on the known-good list, as identify and the Radio tab show it (spec 4.1):
/// `upstream <git>, known-good (list <date>)` when every area is on it, `upstream <git>, known-good for codeplug (list
/// <date>)` when some are, `upstream <git>, not on the known-good list` when none is. `None` for the fork, stock
/// firmware, and an upstream build read-only for another reason (programming locked, the CPS shim).
pub fn known_good_line(fw: &Firmware, list: &List) -> Option<String> {
    let rw = known_good_areas(fw, list)?;
    let Firmware::OpenFw { version, .. } = fw else {
        return None;
    };
    let date = list.updated.get(..10).unwrap_or(&list.updated);
    let git = &version.git;
    Some(if rw.len() == AREAS.len() {
        format!("upstream {git}, known-good (list {date})")
    } else if rw.is_empty() {
        format!("upstream {git}, not on the known-good list")
    } else {
        let names: Vec<&str> = rw.iter().map(|a| a.name()).collect();
        format!(
            "upstream {git}, known-good for {} (list {date})",
            names.join(", ")
        )
    })
}

/// The areas an upstream build is known-good for, when the list alone decides its access (every area read & write or
/// not on the list); `None` otherwise.
pub fn known_good_areas(fw: &Firmware, list: &List) -> Option<Vec<Area>> {
    let Firmware::OpenFw { version, .. } = fw else {
        return None;
    };
    if family(version) != RadioFamily::Upstream {
        return None;
    }
    let areas = access_by_area(fw, list);
    let by_list = areas.iter().all(|(_, a)| {
        matches!(
            a,
            Access::ReadWrite | Access::ReadOnly(ReadOnlyReason::NotKnownGood { .. })
        )
    });
    by_list.then(|| {
        areas
            .iter()
            .filter(|(_, a)| *a == Access::ReadWrite)
            .map(|(area, _)| *area)
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With KNOWN_GOOD_FILE unset (build.rs sets RF_KNOWN_GOOD_OVERRIDE only when it used one) the build embeds the
    /// committed seed byte for byte.
    #[test]
    fn default_build_embeds_the_committed_seed() {
        if option_env!("RF_KNOWN_GOOD_OVERRIDE").is_some() {
            return; // a release build with a newer list: not the default path
        }
        let committed =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/known-good.toml"))
                .expect("read the committed seed");
        assert_eq!(KNOWN_GOOD_TOML, committed);
    }

    #[test]
    fn describe_areas_says_which() {
        let ro = || {
            Access::ReadOnly(ReadOnlyReason::NotKnownGood {
                area: Area::Iddb,
                radio_git: "7cdaf075".into(),
                list_updated: "2026-12-17T00:00:00Z".into(),
            })
        };
        let rw = Access::ReadWrite;
        assert_eq!(
            describe_areas(&[
                (Area::Codeplug, rw.clone()),
                (Area::Iddb, rw.clone()),
                (Area::Live, rw.clone())
            ]),
            "read & write"
        );
        assert_eq!(
            describe_areas(&[
                (Area::Codeplug, ro()),
                (Area::Iddb, ro()),
                (Area::Live, ro())
            ]),
            "read-only"
        );
        assert_eq!(
            describe_areas(&[
                (Area::Codeplug, rw.clone()),
                (Area::Iddb, ro()),
                (Area::Live, ro())
            ]),
            "read & write: codeplug · read-only: iddb, live"
        );
        // a build not on the list keeps codeplug writes behind the round-trip check: said, not a bare read-only
        let cp = || {
            Access::ReadOnly(ReadOnlyReason::NotKnownGood {
                area: Area::Codeplug,
                radio_git: "0badc0de".into(),
                list_updated: "2026-12-17T00:00:00Z".into(),
            })
        };
        assert_eq!(
            describe_areas(&[
                (Area::Codeplug, cp()),
                (Area::Iddb, ro()),
                (Area::Live, ro())
            ]),
            "read-only (codeplug writable after a round-trip check)"
        );
        assert_eq!(
            describe_areas(&[
                (Area::Codeplug, cp()),
                (Area::Iddb, rw.clone()),
                (Area::Live, rw.clone())
            ]),
            "read & write: iddb, live · read-only: codeplug (writable after a round-trip check)"
        );
        // the status bar's short form
        assert_eq!(
            describe_areas_short(&[
                (Area::Codeplug, cp()),
                (Area::Iddb, ro()),
                (Area::Live, ro())
            ]),
            "read-only, round-trip"
        );
        assert_eq!(
            describe_areas_short(&[
                (Area::Codeplug, cp()),
                (Area::Iddb, rw.clone()),
                (Area::Live, rw.clone())
            ]),
            "read & write: iddb, live · read-only: codeplug (round-trip)"
        );
        assert_eq!(
            describe_areas_short(&[(Area::Codeplug, ro()), (Area::Iddb, ro()), (Area::Live, rw)]),
            "read & write: live · read-only: codeplug, iddb"
        );
    }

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
