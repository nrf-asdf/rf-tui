use dm32_proto::cps::R9_REQUEST;
use dm32_proto::crc::crc16_ccitt_false;
use dm32_proto::debuglink::{CMD_VERSION, encode};
use dm32_proto::identify::{Firmware, IdentifyError, Link, Timing, identify};
use dm32_proto::stock::PSEARCH;
use dm32_proto::testutil::ScriptedTransport;
use std::time::{Duration, Instant};

const R9_HEX: &str = "52002e03000000060000003134346663373733000000000000000032303236313132393230353432390000184000000000";

fn timing() -> Timing {
    Timing {
        reply: Duration::from_millis(50),
        stock_gap: Duration::from_millis(60),
    }
}

fn r9() -> Vec<u8> {
    (0..R9_HEX.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&R9_HEX[i..i + 2], 16).unwrap())
        .collect()
}

fn version_request() -> Vec<u8> {
    encode(CMD_VERSION, 1, &[]).unwrap()
}

/// The real captured reply, rewritten to seq 1 with its CRC recomputed.
fn version_reply() -> Vec<u8> {
    let mut f = include_bytes!("fixtures/version-144fc773.bin").to_vec();
    assert_eq!(f[3], 0x07);
    f[3] = 1;
    let n = f.len();
    let crc = crc16_ccitt_false(&f[2..n - 2]);
    f[n - 2..].copy_from_slice(&crc.to_le_bytes());
    f
}

fn with_noise(reply: Vec<u8>) -> Vec<u8> {
    let mut v = vec![0xFC, 0xFE];
    v.extend(reply);
    v
}

fn assert_openfw_full(r: Result<Firmware, IdentifyError>) {
    match r.unwrap() {
        Firmware::OpenFw { version, info, via } => {
            assert_eq!(version.git, "144fc773");
            assert!(info.is_some());
            assert_eq!(via, Link::DebugLink);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn openfw_full() {
    let mut t = ScriptedTransport::new();
    t.on(&version_request(), &version_reply())
        .on(&R9_REQUEST, &r9());
    assert_openfw_full(identify(&mut t, &timing()));
    assert_eq!(t.written(), &[version_request(), R9_REQUEST.to_vec()]);
}

#[test]
fn openfw_without_debuglink() {
    let mut t = ScriptedTransport::new();
    t.on(&R9_REQUEST, &r9());
    match identify(&mut t, &timing()).unwrap() {
        Firmware::OpenFw { version, via, info } => {
            assert_eq!(version.board, "DM-32UV");
            assert_eq!(version.git, "144fc773");
            assert_eq!(via, Link::CpsShim);
            assert!(info.is_some());
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn stock() {
    let mut t = ScriptedTransport::new();
    t.on(PSEARCH, &[0x06, b'D', b'P', b'5', b'7', b'0', b'U', b'V']);
    match identify(&mut t, &timing()).unwrap() {
        Firmware::Stock { model } => assert_eq!(model, "DP570UV"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn noise_before_reply() {
    let mut t = ScriptedTransport::new();
    t.on(&version_request(), &with_noise(version_reply()))
        .on(&R9_REQUEST, &with_noise(r9()));
    assert_openfw_full(identify(&mut t, &timing()));
}

#[test]
fn wrong_seq_reply_is_ignored() {
    let mut other = version_reply();
    other[3] = 9;
    let n = other.len();
    let crc = crc16_ccitt_false(&other[2..n - 2]);
    other[n - 2..].copy_from_slice(&crc.to_le_bytes());
    let mut t = ScriptedTransport::new();
    t.on(&version_request(), &other);
    assert!(matches!(
        identify(&mut t, &timing()),
        Err(IdentifyError::NoAnswer)
    ));
}

#[test]
fn dead_radio_times_out() {
    let mut t = ScriptedTransport::new();
    let tm = timing();
    let start = Instant::now();
    let r = identify(&mut t, &tm);
    assert!(matches!(r, Err(IdentifyError::NoAnswer)));
    assert!(start.elapsed() < tm.reply * 3 + tm.stock_gap + Duration::from_millis(200));
    assert_eq!(
        IdentifyError::NoAnswer.to_string(),
        "no answer: is the radio on, the cable seated, and the port right?"
    );
}
