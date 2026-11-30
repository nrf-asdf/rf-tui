use dm32_proto::cps::RadioInfo;
use dm32_proto::identify::{Firmware, Link};
use dm32_proto::version::VersionInfo;
use rf_tui::compat::{Access, ReadOnlyReason, access_for, describe};

fn openfw(git: &str, locked: bool) -> Firmware {
    Firmware::OpenFw {
        version: VersionInfo {
            git: git.to_string(),
            programming_locked: locked,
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
