#![cfg(feature = "test-util")]
use dm32_proto::crc::crc16_ccitt_false;
use dm32_proto::debuglink::{Status, encode};
use dm32_proto::session::{DebugLink, LinkError};
use dm32_proto::testutil::ScriptedTransport;
use std::time::{Duration, Instant};

const T: Duration = Duration::from_millis(100);

/// Frame a reply (`encode` only builds requests, capped at 64 payload bytes).
fn reply(cmd: u8, seq: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![0xA5, 0x5A, cmd, seq];
    v.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    v.extend_from_slice(payload);
    let crc = crc16_ccitt_false(&v[2..]);
    v.extend_from_slice(&crc.to_le_bytes());
    v
}

fn req(cmd: u8, seq: u8) -> Vec<u8> {
    encode(cmd, seq, &[]).unwrap()
}

#[test]
fn seq_starts_0x41_and_increments() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    t.on(&req(0x02, 0x41), &reply(0x82, 0x41, &[0]));
    t.on(&req(0x02, 0x42), &reply(0x82, 0x42, &[0]));
    {
        let mut link = DebugLink::new(&mut t, T);
        link.request(0x02, &[]).unwrap();
        link.request(0x02, &[]).unwrap();
    }
    let w = t.written();
    assert_eq!(w.len(), 2);
    assert_eq!(w[0][3], 0x41);
    assert_eq!(w[1][3], 0x42);
}

#[test]
fn returns_payload_after_status() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    t.on(&req(0x02, 0x41), &reply(0x82, 0x41, &[0, b'o', b'k']));
    let mut link = DebugLink::new(&mut t, T);
    assert_eq!(link.request(0x02, &[]).unwrap(), b"ok");
}

#[test]
fn skips_other_seq() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    let mut r = reply(0x82, 0x40, &[0, b'x']);
    r.extend(reply(0x82, 0x41, &[0, b'y']));
    t.on(&req(0x02, 0x41), &r);
    let mut link = DebugLink::new(&mut t, T);
    assert_eq!(link.request(0x02, &[]).unwrap(), b"y");
}

#[test]
fn status_nonzero_is_error() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    t.on(&req(0x0B, 0x41), &reply(0x8B, 0x41, &[4]));
    let mut link = DebugLink::new(&mut t, T);
    let e = link.request(0x0B, &[]).unwrap_err();
    assert!(matches!(
        e,
        LinkError::Status {
            cmd: 0x0B,
            status: Status::Unavailable
        }
    ));
    assert_eq!(
        e.to_string(),
        "debug link: command 0x0B answered Unavailable"
    );
}

#[test]
fn error_frame() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    t.on(&req(0x0B, 0x41), &reply(0xFF, 0x41, &[5, 0x0B]));
    let mut link = DebugLink::new(&mut t, T);
    let e = link.request(0x0B, &[]).unwrap_err();
    assert!(matches!(
        e,
        LinkError::ErrorFrame {
            status: Status::BadCrc,
            cmd: 0x0B
        }
    ));
    assert_eq!(
        e.to_string(),
        "debug link: radio rejected command 0x0B (BadCrc)"
    );
}

#[test]
fn timeout() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    let mut link = DebugLink::new(&mut t, T);
    let start = Instant::now();
    let e = link.request(0x02, &[]).unwrap_err();
    assert!(matches!(e, LinkError::Timeout { cmd: 0x02 }));
    assert_eq!(e.to_string(), "debug link: no reply to command 0x02");
    assert!(start.elapsed() < Duration::from_millis(300));
}
