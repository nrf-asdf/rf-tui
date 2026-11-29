use dm32_proto::cps::{R9_REQUEST, parse_r9_reply};
use dm32_proto::debuglink::{Decoder, Frame};
use dm32_proto::stock::{PSEARCH, parse_psearch};
use dm32_proto::version::{ParseError, VersionInfo, parse, version_from_frame};

const FIXTURE: &[u8] = include_bytes!("fixtures/version-144fc773.bin");
const R9_HEX: &str = "52002e03000000060000003134346663373733000000000000000032303236313132393230353432390000184000000000";

fn fixture_frame() -> Frame {
    let mut d = Decoder::new();
    d.feed(FIXTURE);
    d.next_frame().expect("a frame").expect("valid frame")
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn version_real() {
    let v = version_from_frame(&fixture_frame()).unwrap();
    assert_eq!(v.git, "144fc773");
    assert_eq!(v.git_time, Some(1795985618));
    assert_eq!(v.board, "DM-32UV");
    assert_eq!(v.codec.as_deref(), Some("dm32-048"));
    assert_eq!(v.preset.as_deref(), Some("full"));
    assert!(v.features.iter().any(|f| f == "CPS_FAST"));
    assert!(v.features.iter().any(|f| f == "P25"));
    assert!(!v.programming_locked);
    assert!(!v.cps_read_pin);
    assert_eq!(v.raw["display"], "240x320x4");
}

#[test]
fn version_unknown_keys_kept() {
    let v = parse("git=a\nboard=b\nnewkey=1\n").unwrap();
    assert_eq!(v.raw["newkey"], "1");
}

#[test]
fn version_missing_git_and_board() {
    assert_eq!(parse("board=b\n").unwrap_err(), ParseError::Missing("git"));
    assert_eq!(parse("git=a\n").unwrap_err(), ParseError::Missing("board"));
}

#[test]
fn version_flags_only_for_one() {
    let v = parse("git=a\nboard=b\nprogramming_locked=1\ncps_read_pin=0\n").unwrap();
    assert!(v.programming_locked);
    assert!(!v.cps_read_pin);
}

#[test]
fn version_frame_rejections() {
    let mut f = fixture_frame();
    f.payload[0] = 7;
    assert!(matches!(version_from_frame(&f), Err(ParseError::Status(7))));
    let mut f = fixture_frame();
    f.cmd = 0x02;
    assert!(matches!(
        version_from_frame(&f),
        Err(ParseError::WrongCommand(0x02))
    ));
    let mut f = fixture_frame();
    f.payload = vec![];
    assert_eq!(version_from_frame(&f).unwrap_err(), ParseError::Short);
    let mut f = fixture_frame();
    f.payload = vec![0, 0xC3, 0x28];
    assert_eq!(version_from_frame(&f).unwrap_err(), ParseError::NotAscii);
}

#[test]
fn version_default_is_empty() {
    let v = VersionInfo::default();
    assert_eq!(v.proto, 0);
    assert!(v.git.is_empty() && v.board.is_empty() && v.raw.is_empty());
    assert!(v.git_time.is_none() && !v.programming_locked);
}

#[test]
fn r9_real() {
    assert_eq!(R9_REQUEST, [0x52, 0x09, 0, 0, 0, 0, 0, 0x20]);
    let r = parse_r9_reply(&unhex(R9_HEX)).unwrap();
    assert_eq!(r.struct_version, 3);
    assert_eq!(r.radio_type, 6);
    assert_eq!(r.git, "144fc773");
    assert_eq!(r.build, "20261129205429");
    assert_eq!(r.flash_id, 0x4018);
    assert_eq!(r.features, Some(0));
}

#[test]
fn r9_refused() {
    assert_eq!(parse_r9_reply(b"-").unwrap_err(), ParseError::Refused);
}

#[test]
fn r9_truncated_never_panics() {
    let full = unhex(R9_HEX);
    for n in 0..full.len() {
        assert!(parse_r9_reply(&full[..n]).is_err(), "prefix {n} must fail");
    }
    // Declared length shorter than the 44 bytes needed.
    let mut short = full.clone();
    short[2] = 40;
    assert!(parse_r9_reply(&short).is_err());
    // Wrong lead byte.
    let mut bad = full.clone();
    bad[0] = b'X';
    assert!(parse_r9_reply(&bad).is_err());
}

#[test]
fn r9_without_features_field() {
    let mut b = unhex(R9_HEX);
    b[2] = 44;
    b.truncate(3 + 44);
    assert_eq!(parse_r9_reply(&b).unwrap().features, None);
}

#[test]
fn psearch() {
    assert_eq!(PSEARCH, b"PSEARCH");
    assert_eq!(parse_psearch(b"\x06DP570UV").as_deref(), Some("DP570UV"));
    assert_eq!(parse_psearch(b"-"), None);
    assert_eq!(parse_psearch(b"\x06DP570U"), None);
    assert_eq!(parse_psearch(b"\x06DP570UVX"), None);
    assert_eq!(parse_psearch(b""), None);
}
