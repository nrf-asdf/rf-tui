//! Which RadioFoundry family a radio runs, from its VERSION reply (reference §1.2 with the spec's §8.1 token sets).
use dm32_proto::debuglink::Decoder;
use dm32_proto::version::{RadioFamily, VersionInfo, family, parse, version_from_frame};

const FIXTURE: &[u8] = include_bytes!("fixtures/version-144fc773.bin");

/// A VERSION text with `extra` lines after the always-present keys.
fn v(extra: &str) -> VersionInfo {
    parse(&format!("proto=1\ngit=0123abcd\nboard=DM-32UV\n{extra}")).unwrap()
}

#[test]
fn real_radio_reply_is_fork() {
    let mut d = Decoder::new();
    d.feed(FIXTURE);
    let f = d.next_frame().expect("a frame").expect("valid frame");
    let info = version_from_frame(&f).unwrap();
    assert!(info.off.is_empty() && info.source.is_none() && info.repo.is_none());
    assert_eq!(info.view, Some(5));
    assert_eq!(family(&info), RadioFamily::Fork);
}

#[test]
fn new_keys_parsed() {
    let i = v("view=7\nsource=official\nrepo=RadioFoundry/RadioFoundry\noff=AUDIO_PROBE,FONT_AA\n");
    assert_eq!(i.view, Some(7));
    assert_eq!(i.source.as_deref(), Some("official"));
    assert_eq!(i.repo.as_deref(), Some("RadioFoundry/RadioFoundry"));
    assert_eq!(i.off, ["AUDIO_PROBE", "FONT_AA"]);
    // present but empty: the build is known in full and left nothing off
    assert!(v("off=\n").off.is_empty());
}

#[test]
fn repo_official_is_upstream() {
    for src in ["official", "local", "service", "pr", "unknown"] {
        let i = v(&format!("source={src}\nrepo=RadioFoundry/RadioFoundry\n"));
        assert_eq!(family(&i), RadioFamily::Upstream, "{src}");
    }
    // case is ignored, and a fork-only token does not outvote rule 1
    let i = v("source=local\nrepo=radiofoundry/radiofoundry\nfeatures=FM,M17\n");
    assert_eq!(family(&i), RadioFamily::Upstream);
    // `source=fork` naming upstream's repository is neither
    let i = v("source=fork\nrepo=RadioFoundry/RadioFoundry\n");
    assert_eq!(family(&i), RadioFamily::Unknown);
}

#[test]
fn source_fork_repo_is_fork() {
    let i = v("source=fork\nrepo=donttellmeimcute/DM32-nxdn-p25\nfeatures=FM,DMR_AES\n");
    assert_eq!(family(&i), RadioFamily::Fork);
    let i = v("source=fork\nrepo=DONTTELLMEIMCUTE/dm32-NXDN-p25\n");
    assert_eq!(family(&i), RadioFamily::Fork);
    // the fork's repository without `source=fork` is not rule 1's fork case
    let i = v("source=local\nrepo=donttellmeimcute/DM32-nxdn-p25\n");
    assert_eq!(family(&i), RadioFamily::Unknown);
}

#[test]
fn other_repo_unknown() {
    for extra in [
        "source=fork\nrepo=someone/RadioFoundry\n",
        "source=official\nrepo=someone/else\n",
        "repo=someone/else\nfeatures=FM,YSF,M17\n",
    ] {
        assert_eq!(family(&v(extra)), RadioFamily::Unknown, "{extra}");
    }
}

#[test]
fn source_only_upstream() {
    for src in ["official", "local", "unknown", "OFFICIAL"] {
        let i = v(&format!("source={src}\nfeatures=FM\n"));
        assert_eq!(family(&i), RadioFamily::Upstream, "{src}");
    }
    // an empty `repo=` is no repository
    assert_eq!(family(&v("source=local\nrepo=\n")), RadioFamily::Upstream);
    // a fork of unknown origin never gets upstream meanings, whatever its tokens say
    for extra in [
        "source=fork\nfeatures=FM\n",
        "source=FORK\nfeatures=FM,DMR_AES\n",
        "source=fork\nrepo=\nfeatures=FM,YSF\n",
    ] {
        assert_eq!(family(&v(extra)), RadioFamily::Unknown, "{extra}");
    }
}

#[test]
fn empty_source_is_absent() {
    // an empty `source=` decides nothing: the later rules do
    assert_eq!(family(&v("source=\nfeatures=FM,M17\n")), RadioFamily::Fork);
    assert_eq!(
        family(&v("source=\nfeatures=FM,SUPPORT_INFO\n")),
        RadioFamily::Upstream
    );
    assert_eq!(family(&v("source=\nfeatures=FM\n")), RadioFamily::Unknown);
    assert_eq!(
        family(&v("source=\nrepo=\nprogramming_locked=1\n")),
        RadioFamily::Fork
    );
}

#[test]
fn source_case_ignored() {
    assert_eq!(
        family(&v("source=Fork\nrepo=donttellmeimcute/DM32-nxdn-p25\n")),
        RadioFamily::Fork
    );
    assert_eq!(
        family(&v("source=FORK\nrepo=RadioFoundry/RadioFoundry\n")),
        RadioFamily::Unknown
    );
    assert_eq!(
        family(&v("source=Local\nrepo=RadioFoundry/RadioFoundry\n")),
        RadioFamily::Upstream
    );
}

#[test]
fn lock_or_pin_is_fork() {
    // present at all, whatever the value, and before any token
    for extra in [
        "programming_locked=1\n",
        "programming_locked=0\n",
        "cps_read_pin=1\n",
        "cps_read_pin=1\nfeatures=FM,DMR_AES\n",
    ] {
        assert_eq!(family(&v(extra)), RadioFamily::Fork, "{extra}");
    }
    // the parsed flags count too, for a VersionInfo built without the raw keys
    for (locked, pin) in [(true, false), (false, true)] {
        let i = VersionInfo {
            programming_locked: locked,
            cps_read_pin: pin,
            features: vec!["FM".into(), "DMR_AES".into()],
            ..VersionInfo::default()
        };
        assert_eq!(family(&i), RadioFamily::Fork, "{locked} {pin}");
    }
}

const FORK_ONLY: [&str; 16] = [
    "AIR_AES",
    "CW",
    "DIGITAL_RX_TRIM",
    "DMR_REPLAY",
    "DSTAR",
    "GPS_UTM",
    "M17",
    "MDC1200",
    "MONITOR_SCAN",
    "P25_DES",
    "RSSI_GRAPH",
    "RX_EXT_ON",
    "SPLASH_IMAGE",
    "STARTUP_PIN",
    "TONE_SCAN",
    "UI_KAWAII",
];

const UPSTREAM_ONLY: [&str; 8] = [
    "BT_PTT",
    "CJK_GLYPHS",
    "DEBUG_MEM",
    "DEBUGLINK_DMRIP",
    "DMR_AES",
    "P25_PHASE2",
    "SPEAKER_SELECT",
    "SUPPORT_INFO",
];

#[test]
fn fork_token_is_fork() {
    for t in FORK_ONLY {
        assert_eq!(
            family(&v(&format!("features=FM,DMR,{t}\n"))),
            RadioFamily::Fork,
            "features {t}"
        );
        assert_eq!(
            family(&v(&format!("features=FM,DMR\noff={t}\n"))),
            RadioFamily::Fork,
            "off {t}"
        );
    }
}

#[test]
fn upstream_token_is_upstream() {
    for t in UPSTREAM_ONLY {
        assert_eq!(
            family(&v(&format!("features=FM,DMR,{t}\n"))),
            RadioFamily::Upstream,
            "features {t}"
        );
        // upstream's amateur variant: DMR_AES off
        assert_eq!(
            family(&v(&format!("features=FM,DMR\noff={t}\n"))),
            RadioFamily::Upstream,
            "off {t}"
        );
    }
}

#[test]
fn both_tokens_unknown() {
    assert_eq!(
        family(&v("features=FM,M17\noff=DMR_AES\n")),
        RadioFamily::Unknown
    );
    assert_eq!(
        family(&v("features=FM,SUPPORT_INFO,M17\n")),
        RadioFamily::Unknown
    );
}

#[test]
fn no_tokens_unknown() {
    // the web app's fake radio, and a minimal build whose `off=` was dropped
    assert_eq!(family(&v("features=FM,DMR\n")), RadioFamily::Unknown);
    assert_eq!(family(&v("")), RadioFamily::Unknown);
    // `view=` and `release=` are corroboration only
    assert_eq!(
        family(&v("view=7\nrelease=v26.11\nfeatures=FM,DMR\n")),
        RadioFamily::Unknown
    );
    assert_eq!(family(&VersionInfo::default()), RadioFamily::Unknown);
}

#[test]
fn satellite_and_sig_tones_not_upstream_only() {
    // both trees carry them (the fork as `FEATURES +=`): neither decides
    for t in ["SATELLITE_TLE", "SIG_TONES", "SPLASH_COLOR"] {
        assert_eq!(
            family(&v(&format!("features=FM,DMR,{t}\n"))),
            RadioFamily::Unknown,
            "{t}"
        );
        assert_eq!(
            family(&v(&format!("features=FM,DMR,M17,{t}\n"))),
            RadioFamily::Fork,
            "{t} with a fork token"
        );
    }
}

/// YSF is in both trees since upstream 7cdaf075 (CONFIG_YSF; build_info.c names it in `features=`): it decides no
/// family on its own, and with a token of one tree that tree decides.
#[test]
fn ysf_is_in_both_trees() {
    for extra in [
        "features=FM,YSF\n",
        "features=FM,DMR\noff=YSF\n",
        "features=YSF\n",
    ] {
        assert_eq!(family(&v(extra)), RadioFamily::Unknown, "{extra}");
    }
    assert_eq!(family(&v("features=FM,YSF,M17\n")), RadioFamily::Fork);
    assert_eq!(
        family(&v("features=FM,YSF,DMR_AES\n")),
        RadioFamily::Upstream
    );
}
