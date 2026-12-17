//! The sub-audio tone: the standard lists (firmware core/radio/tones.c), RADIO op 10's bytes, and the `channel`
//! view's `ch.rx_tone` / `ch.tx_tone` (debuglink_view.c `tone()`: `<type>:<value>`).

use dm32_codeplug::fields::Tone;
use dm32_proto::live::RadioOp;
use dm32_proto::subtone::{self, Which};
use dm32_proto::view::{self, ViewError};

#[test]
fn the_standard_lists_are_the_firmwares() {
    assert_eq!(subtone::CTCSS.len(), 50);
    assert_eq!(subtone::DCS.len(), 104);
    assert_eq!((subtone::CTCSS[0], subtone::CTCSS[49]), (670, 2541));
    assert_eq!((subtone::DCS[0], subtone::DCS[103]), (0o023, 0o754));
    assert!(subtone::CTCSS.windows(2).all(|w| w[0] < w[1]));
    assert!(subtone::DCS.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn standard_tones() {
    assert!(subtone::is_standard(&Tone::None));
    assert!(subtone::is_standard(&Tone::Ctcss(885)));
    assert!(subtone::is_standard(&Tone::Ctcss(2541)));
    assert!(
        !subtone::is_standard(&Tone::Ctcss(886)),
        "88.6 is not a standard tone"
    );
    // in the radio's own 60.0-260.0 Hz range, but not on the list
    assert!(!subtone::is_standard(&Tone::Ctcss(600)));
    let dcs = |code, inverted| Tone::Dcs { code, inverted };
    assert!(subtone::is_standard(&dcs(0o023, false)));
    assert!(subtone::is_standard(&dcs(0o754, true)));
    assert!(
        !subtone::is_standard(&dcs(0o024, false)),
        "D024 is not a standard code"
    );
    assert!(!subtone::is_standard(&dcs(0o777, false)));
}

#[test]
fn op_10_bytes_for_each_kind() {
    let enc = |w, t| RadioOp::tone(w, t).encode();
    assert_eq!(enc(Which::Tx, Tone::Ctcss(885)), [10, 1, 1, 0x75, 0x03]);
    assert_eq!(enc(Which::Rx, Tone::None), [10, 2, 0, 0, 0]);
    assert_eq!(
        enc(
            Which::Both,
            Tone::Dcs {
                code: 0o023,
                inverted: false
            }
        ),
        [10, 3, 2, 19, 0]
    );
    assert_eq!(
        enc(
            Which::Both,
            Tone::Dcs {
                code: 0o754,
                inverted: true
            }
        ),
        [10, 3, 3, 0xEC, 0x01]
    );
}

#[test]
fn view_tone_values() {
    assert_eq!(view::parse_tone("none:0"), Some(Tone::None));
    assert_eq!(view::parse_tone("ctcss:885"), Some(Tone::Ctcss(885)));
    assert_eq!(
        view::parse_tone("dcs:19"),
        Some(Tone::Dcs {
            code: 0o023,
            inverted: false
        })
    );
    assert_eq!(
        view::parse_tone("dcs_inv:492"),
        Some(Tone::Dcs {
            code: 0o754,
            inverted: true
        })
    );
    for bad in [
        "",
        "ctcss",
        "ctcss:",
        "ctcss:x",
        "?:3",
        "dcs:512",
        "ctcss:70000",
    ] {
        assert_eq!(view::parse_tone(bad), None, "{bad:?}");
    }
}

fn channel(extra: &str) -> Result<view::Channel, ViewError> {
    view::parse_channel(
        &view::parse_section(&format!(
            "section=channel\nch.name=A\nch.rx_hz=146520000\nch.tx_hz=146520000\nch.mode=fm\n{extra}ch.rx_only=0\n"
        ))
        .unwrap(),
    )
}

#[test]
fn the_channel_view_gives_both_tones() {
    let c = channel("ch.rx_tone=dcs_inv:19\nch.tx_tone=ctcss:1000\n").unwrap();
    assert_eq!(
        c.rx_tone,
        Tone::Dcs {
            code: 0o023,
            inverted: true
        }
    );
    assert_eq!(c.tx_tone, Tone::Ctcss(1000));
}

#[test]
fn a_missing_or_garbled_tone_is_an_error() {
    assert!(matches!(
        channel("ch.tx_tone=none:0\n"),
        Err(ViewError::Missing {
            key: "ch.rx_tone",
            ..
        })
    ));
    assert!(matches!(
        channel("ch.rx_tone=none:0\nch.tx_tone=ctcss\n"),
        Err(ViewError::BadValue {
            key: "ch.tx_tone",
            ..
        })
    ));
}
