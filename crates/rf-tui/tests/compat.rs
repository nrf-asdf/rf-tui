use dm32_proto::cps::RadioInfo;
use dm32_proto::identify::{Firmware, Link};
use dm32_proto::version::{RadioFamily, VersionInfo};
use rf_tui::compat::{
    Access, Area, ReadOnlyReason, access_for_area, describe, embedded_list, known_gits,
    radio_family,
};

/// Codeplug access against the embedded list.
fn access_for(fw: &Firmware) -> Access {
    access_for_area(fw, Area::Codeplug, &embedded_list())
}

/// A debug-link answer from the fork (a fork-only token in `features=`, as every fork build sends).
fn openfw(git: &str, locked: bool) -> Firmware {
    Firmware::OpenFw {
        version: VersionInfo {
            git: git.to_string(),
            programming_locked: locked,
            features: vec!["FM".into(), "M17".into()],
            ..VersionInfo::default()
        },
        info: None::<RadioInfo>,
        via: Link::DebugLink,
    }
}

#[test]
fn known_is_rw() {
    assert_eq!(access_for(&openfw("144fc773", false)), Access::ReadWrite);
    assert_eq!(describe(&Access::ReadWrite), "read & write");
}

#[test]
fn unknown_is_ro_with_copy() {
    let a = access_for(&openfw("deadbeef", false));
    assert!(matches!(
        a,
        Access::ReadOnly(ReadOnlyReason::UnknownFirmware { .. })
    ));
    let d = describe(&a);
    assert!(d.contains("deadbeef") && d.contains("144fc773"), "{d}");
    assert_eq!(
        d,
        "read-only: the radio runs firmware deadbeef, which this build does not know (it knows 144fc773); get a newer rf-tui to write to it"
    );
}

#[test]
fn stock_is_ro() {
    let a = access_for(&Firmware::Stock {
        model: "DM-32UV".into(),
    });
    assert_eq!(a, Access::ReadOnly(ReadOnlyReason::StockFirmware));
    assert_eq!(
        describe(&a),
        "read-only: stock Baofeng firmware; install the open firmware with the Flasher to edit the codeplug"
    );
}

#[test]
fn locked_is_ro() {
    let a = access_for(&openfw("144fc773", true));
    assert_eq!(a, Access::ReadOnly(ReadOnlyReason::ProgrammingLocked));
    assert_eq!(
        describe(&a),
        "read-only: programming is locked on the radio (Settings › My radio › Unlock or relock programming)"
    );
}

#[test]
fn shim_is_ro_lock_unknown() {
    let fw = Firmware::OpenFw {
        version: VersionInfo {
            git: "144fc773".to_string(),
            ..VersionInfo::default()
        },
        info: None::<RadioInfo>,
        via: Link::CpsShim,
    };
    let a = access_for(&fw);
    assert_eq!(a, Access::ReadOnly(ReadOnlyReason::LockStateUnknown));
    assert_eq!(
        describe(&a),
        "read-only: the radio answered only through the CPS shim, so this build cannot tell whether programming is locked"
    );
}

#[test]
fn every_locked_git_is_known() {
    let lock = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../UPSTREAM.lock"))
        .expect("read UPSTREAM.lock");
    let doc: toml::Table = lock.parse().expect("UPSTREAM.lock is TOML");
    let git = doc["firmware"]["git"].as_str().expect("[firmware].git");
    assert!(
        known_gits(RadioFamily::Fork).iter().any(|k| k == git),
        "UPSTREAM.lock firmware git {git} is missing from compat.toml"
    );
}

#[test]
fn firmware_pin_is_known_upstream() {
    let lock = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../UPSTREAM.lock"))
        .expect("read UPSTREAM.lock");
    let doc: toml::Table = lock.parse().expect("UPSTREAM.lock is TOML");
    let commit = doc["radiofoundry_firmware"]["commit"]
        .as_str()
        .expect("[radiofoundry_firmware].commit");
    assert_eq!(commit.len(), 40, "a full commit id");
    assert!(commit.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(
        known_gits(RadioFamily::Upstream)
            .iter()
            .any(|k| k == &commit[..8]),
        "UPSTREAM.lock radiofoundry_firmware commit {} is missing from compat.toml",
        &commit[..8]
    );
}

/// A debug-link answer with the given VERSION text after `git=`/`board=`.
fn openfw_text(git: &str, extra: &str) -> Firmware {
    Firmware::OpenFw {
        version: dm32_proto::version::parse(&format!("proto=1\ngit={git}\nboard=DM-32UV\n{extra}"))
            .unwrap(),
        info: None::<RadioInfo>,
        via: Link::DebugLink,
    }
}

const UPSTREAM: &str =
    "source=local\nrepo=RadioFoundry/RadioFoundry\nview=7\nfeatures=FM,DMR,DMR_AES\n";

#[test]
fn known_lists_per_family() {
    assert_eq!(known_gits(RadioFamily::Fork), ["144fc773"]);
    assert_eq!(known_gits(RadioFamily::Upstream), ["dd35ee19", "7cdaf075"]);
    assert!(known_gits(RadioFamily::Unknown).is_empty());
}

#[test]
fn upstream_known_build() {
    // the old pin (dd35ee19), still run on radios, and the pin since the catch-up
    for git in ["dd35ee19", "7cdaf075"] {
        let fw = openfw_text(git, UPSTREAM);
        assert_eq!(radio_family(&fw), Some(RadioFamily::Upstream));
        assert_eq!(access_for(&fw), Access::ReadWrite, "{git}");
    }
}

#[test]
fn upstream_unknown_build_read_only() {
    // an upstream build's access comes from the known-good list (the embedded one here), not compat.toml
    let a = access_for(&openfw_text("5277f73a", UPSTREAM));
    assert_eq!(
        a,
        Access::ReadOnly(ReadOnlyReason::NotKnownGood {
            area: rf_tui::compat::Area::Codeplug,
            radio_git: "5277f73a".into(),
            list_updated: rf_tui::compat::embedded_list().updated,
        })
    );
    // the fork's build reported by an upstream radio is not known either: the lists are per family
    let a = access_for(&openfw_text("144fc773", UPSTREAM));
    assert!(
        matches!(&a, Access::ReadOnly(ReadOnlyReason::NotKnownGood { radio_git, .. }) if radio_git == "144fc773"),
        "{a:?}"
    );
    // and the upstream build reported with fork tokens is unknown to the fork list
    let a = access_for(&openfw_text("dd35ee19", "features=FM,M17\n"));
    assert!(
        matches!(&a, Access::ReadOnly(ReadOnlyReason::UnknownFirmware { known, .. }) if known == &["144fc773"]),
        "{a:?}"
    );
}

#[test]
fn unknown_family_read_only_and_no_live() {
    // a known git does not make up for a family this build cannot tell
    for git in ["144fc773", "dd35ee19"] {
        let fw = openfw_text(git, "features=FM,DMR\n");
        assert_eq!(radio_family(&fw), Some(RadioFamily::Unknown));
        let a = access_for(&fw);
        assert_eq!(
            a,
            Access::ReadOnly(ReadOnlyReason::UnknownFamily {
                radio_git: git.into()
            })
        );
        assert_eq!(
            describe(&a),
            format!(
                "read-only: this build cannot tell whether the radio's firmware {git} is the DM32-nxdn-p25 fork or upstream RadioFoundry; codeplug writes, database writes and live control stay off"
            )
        );
    }
    // live control refuses it before any control frame: identify alone is sent
    let mut cfg = dm32_sim::SimConfig::firmware_dm32();
    cfg.version_text =
        "proto=1\ngit=144fc773\nboard=DM-32UV\nfeatures=FM,DMR,CPS_FAST,DEBUGLINK\n".into();
    let mut t = dm32_proto::guard::ReadOnlyGuard::new(dm32_sim::SimRadio::new(cfg));
    let Err(e) = rf_tui::control::identify_live(
        &mut t,
        &dm32_proto::identify::Timing::default(),
        &rf_tui::compat::embedded_list(),
    ) else {
        panic!("live control identified a radio of an unknown family");
    };
    assert!(
        matches!(&e, rf_tui::control::SessionError::Refused(m) if m.contains("live control stay off")),
        "{e:?}"
    );
}

#[test]
fn shim_family_from_git() {
    let shim = |git: &str| Firmware::OpenFw {
        version: VersionInfo {
            git: git.to_string(),
            ..VersionInfo::default()
        },
        info: None::<RadioInfo>,
        via: Link::CpsShim,
    };
    assert_eq!(radio_family(&shim("144fc773")), Some(RadioFamily::Fork));
    assert_eq!(radio_family(&shim("dd35ee19")), Some(RadioFamily::Upstream));
    assert_eq!(radio_family(&shim("deadbeef")), Some(RadioFamily::Unknown));
    // access on the shim path is unchanged: the lock state is unknown whatever the family
    assert_eq!(
        access_for(&shim("dd35ee19")),
        Access::ReadOnly(ReadOnlyReason::LockStateUnknown)
    );
    assert_eq!(
        radio_family(&Firmware::Stock {
            model: "DM-32UV".into()
        }),
        None
    );
}

#[test]
fn fork_picker_ignores_upstream_git() {
    use rf_tui::releases::Known;
    use rf_tui::tui::picker::warning_for;
    let w = warning_for(dm32_proto::version::RadioFamily::Fork, &[Known::Newer]).unwrap();
    assert!(w.contains("144fc773") && !w.contains("dd35ee19"), "{w}");
}
