use dm32_proto::crc::crc16_ccitt_false;
use dm32_proto::debuglink::{Decoder, Frame, FrameError, Status, encode};

const FIXTURE: &[u8] = include_bytes!("fixtures/version-144fc773.bin");

fn check(frame: &Frame) {
    assert_eq!(frame.cmd, 0x82);
    assert_eq!(frame.seq, 0x07);
    assert_eq!(frame.payload.len(), 740);
    assert_eq!(frame.payload[0], 0);
    assert!(frame.payload[1..].starts_with(b"proto=1\n"));
    assert!(frame.payload[1..].is_ascii());
}

fn only_frame(d: &mut Decoder) -> Frame {
    let f = d.next_frame().expect("a frame").expect("valid frame");
    assert!(d.next_frame().is_none());
    f
}

#[test]
fn crc_check_value() {
    assert_eq!(crc16_ccitt_false(b"123456789"), 0x29B1);
}

#[test]
fn encode_version_request() {
    assert_eq!(
        encode(0x02, 0x07, &[]).unwrap(),
        [0xa5, 0x5a, 0x02, 0x07, 0x00, 0x00, 0x38, 0xec]
    );
}

#[test]
fn decode_real_version_reply() {
    let mut d = Decoder::new();
    d.feed(FIXTURE);
    check(&only_frame(&mut d));
    assert_eq!(d.junk(), 0);
}

#[test]
fn decode_skips_noise() {
    let mut d = Decoder::new();
    d.feed(&[0xFC, 0xFE, 0xFC]);
    d.feed(FIXTURE);
    d.feed(&[0xFE]);
    check(&only_frame(&mut d));
    assert_eq!(d.junk(), 3);
}

#[test]
fn decode_split_feeds() {
    let mut d = Decoder::new();
    for b in FIXTURE {
        assert!(d.next_frame().is_none());
        d.feed(&[*b]);
    }
    check(&only_frame(&mut d));
}

#[test]
fn decode_bad_crc_then_good() {
    let mut bad = FIXTURE.to_vec();
    *bad.last_mut().unwrap() ^= 0xFF;
    let mut d = Decoder::new();
    d.feed(&bad);
    d.feed(FIXTURE);
    assert_eq!(d.next_frame(), Some(Err(FrameError::BadCrc)));
    check(&d.next_frame().unwrap().unwrap());
    assert!(d.next_frame().is_none());
}

#[test]
fn encode_rejects_65_bytes() {
    assert_eq!(encode(2, 0, &[0; 65]), Err(FrameError::TooLong));
}

#[test]
fn decode_rejects_oversize_reply_length() {
    let mut d = Decoder::new();
    d.feed(&[0xA5, 0x5A, 0x82, 0x01, 0x01, 0x04]); // len 1025
    assert_eq!(d.next_frame(), Some(Err(FrameError::TooLong)));
}

#[test]
fn status_from_byte() {
    assert_eq!(Status::from_byte(0), Status::Ok);
    assert_eq!(Status::from_byte(7), Status::Refused);
    assert_eq!(Status::from_byte(9), Status::Other(9));
}

#[test]
fn decode_oversize_then_good() {
    let mut d = Decoder::new();
    d.feed(&[0xA5, 0x5A, 0x82, 0x01, 0x01, 0x04]);
    d.feed(FIXTURE);
    assert_eq!(d.next_frame(), Some(Err(FrameError::TooLong)));
    check(&only_frame(&mut d));
}

#[test]
fn decode_bad_crc_hides_frame() {
    let mut d = Decoder::new();
    d.feed(&[0xA5, 0x5A, 0x82, 0x01, 0x0A, 0x00]);
    d.feed(FIXTURE);
    assert_eq!(d.next_frame(), Some(Err(FrameError::BadCrc)));
    let f = only_frame(&mut d);
    assert_eq!(f.seq, 0x07);
    assert_eq!(f.payload.len(), 740);
}

#[test]
fn reset_discards_partial() {
    let mut d = Decoder::new();
    d.feed(&FIXTURE[..10]);
    assert!(d.next_frame().is_none());
    d.reset();
    d.feed(FIXTURE);
    check(&only_frame(&mut d));
}

#[test]
fn decode_skips_lone_sync_byte() {
    let mut d = Decoder::new();
    d.feed(&[0xA5, 0xFC]);
    d.feed(FIXTURE);
    check(&only_frame(&mut d));
}
