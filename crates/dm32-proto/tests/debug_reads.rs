#![cfg(feature = "test-util")]
mod common;
use common::reply;
use dm32_proto::chip::{ChipFamily, parse_info_chip};
use dm32_proto::debuglink::{Status, encode};
use dm32_proto::memory::ReadError;
use dm32_proto::session::{DebugLink, LinkError};
use dm32_proto::storage::Region;
use dm32_proto::testutil::ScriptedTransport;
use dm32_proto::version::ParseError;
use std::time::Duration;

const T: Duration = Duration::from_millis(100);

fn chip_payload(with_family: bool) -> Vec<u8> {
    let mut p = vec![0u8; 6];
    for w in [0x11223344u32, 0x55667788, 0x99AABBCC] {
        p.extend_from_slice(&w.to_le_bytes());
    }
    p.extend_from_slice(&[0; 4]);
    p.extend_from_slice(&[0xFF; 6]);
    if with_family {
        p.push(1);
    }
    p
}

#[test]
fn info_chip_hrc7000() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    let mut body = vec![0];
    body.extend(chip_payload(true));
    t.on(&encode(0x0B, 0x41, &[]).unwrap(), &reply(0x8B, 0x41, &body));
    let c = DebugLink::new(&mut t, T).info_chip().unwrap();
    assert_eq!(c.uid, [0x11223344, 0x55667788, 0x99AABBCC]);
    assert_eq!(c.family, Some(ChipFamily::HrC7000));
}

#[test]
fn info_chip_28_bytes_no_family() {
    let c = parse_info_chip(&chip_payload(false)).unwrap();
    assert_eq!(c.uid, [0x11223344, 0x55667788, 0x99AABBCC]);
    assert_eq!(c.family, None);
}

#[test]
fn info_chip_family_codes_and_short() {
    let mut p = chip_payload(true);
    *p.last_mut().unwrap() = 0;
    assert_eq!(
        parse_info_chip(&p).unwrap().family,
        Some(ChipFamily::Stm32F4)
    );
    *p.last_mut().unwrap() = 9;
    assert_eq!(
        parse_info_chip(&p).unwrap().family,
        Some(ChipFamily::Other(9))
    );
    assert_eq!(parse_info_chip(&p[..17]), Err(ParseError::Short));
    assert!(parse_info_chip(&p[..18]).is_ok());
}

fn mem_req(seq: u8, addr: u32, len: u16) -> Vec<u8> {
    let mut p = addr.to_le_bytes().to_vec();
    p.extend_from_slice(&len.to_le_bytes());
    encode(0x0C, seq, &p).unwrap()
}

fn mem_reply(seq: u8, addr: u32, data: &[u8]) -> Vec<u8> {
    let mut p = vec![0];
    p.extend_from_slice(&addr.to_le_bytes());
    p.extend_from_slice(data);
    reply(0x8C, seq, &p)
}

#[test]
fn read_mem_echo_checked() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    t.on(
        &mem_req(0x41, 0x0300_0000, 4),
        &mem_reply(0x41, 0x0300_0004, &[1, 2, 3, 4]),
    );
    let e = DebugLink::new(&mut t, T)
        .read_mem(0x0300_0000, 4)
        .unwrap_err();
    assert!(matches!(
        e,
        ReadError::Mismatch {
            want: 0x0300_0000,
            got: 0x0300_0004
        }
    ));
}

#[test]
fn read_mem_wrong_length_is_short() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    t.on(
        &mem_req(0x41, 0x0300_0000, 4),
        &mem_reply(0x41, 0x0300_0000, &[1, 2, 3]),
    );
    let e = DebugLink::new(&mut t, T)
        .read_mem(0x0300_0000, 4)
        .unwrap_err();
    assert!(matches!(e, ReadError::Parse(ParseError::Short)));
}

#[test]
fn read_mem_long_reply_is_long() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    t.on(
        &mem_req(0x41, 0x0300_0000, 2),
        &mem_reply(0x41, 0x0300_0000, &[1, 2, 3]),
    );
    let e = DebugLink::new(&mut t, T)
        .read_mem(0x0300_0000, 2)
        .unwrap_err();
    assert!(matches!(e, ReadError::Parse(ParseError::Long)));
}

#[test]
fn read_mem_range_splits_1000() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    let base = 0x0300_0000u32;
    let data: Vec<u8> = (0..2500u32).map(|i| (i % 251) as u8).collect();
    for (i, (off, n)) in [(0usize, 1000usize), (1000, 1000), (2000, 500)]
        .into_iter()
        .enumerate()
    {
        let seq = 0x41 + i as u8;
        t.on(
            &mem_req(seq, base + off as u32, n as u16),
            &mem_reply(seq, base + off as u32, &data[off..off + n]),
        );
    }
    let got = DebugLink::new(&mut t, T)
        .read_mem_range(base, 2500)
        .unwrap();
    assert_eq!(got, data);
    let w = t.written();
    assert_eq!(w.len(), 3);
    assert_eq!(w[0], mem_req(0x41, base, 1000));
    assert_eq!(w[1], mem_req(0x42, base + 1000, 1000));
    assert_eq!(w[2], mem_req(0x43, base + 2000, 500));
}

#[test]
fn storage_info_layout() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    let mut body = vec![0, 1, 0];
    for (a, s) in [
        (0x0071_1000u32, 0x8000u32),
        (0x0071_9000, 0x2000),
        (0x0071_0000, 0x1000),
    ] {
        body.extend_from_slice(&a.to_le_bytes());
        body.extend_from_slice(&s.to_le_bytes());
    }
    t.on(
        &encode(0x0F, 0x41, &[0]).unwrap(),
        &reply(0x8F, 0x41, &body),
    );
    let s = DebugLink::new(&mut t, T).storage_info().unwrap();
    assert_eq!(s.region, Region::Ours);
    assert!(!s.claim_pending);
    assert_eq!((s.settings.addr, s.settings.size), (0x711000, 0x8000));
    assert_eq!((s.journal.addr, s.journal.size), (0x719000, 0x2000));
    assert_eq!((s.calibration.addr, s.calibration.size), (0x710000, 0x1000));
}

#[test]
fn storage_read_request_and_echo() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    let mut p = vec![1];
    p.extend_from_slice(&0x0071_1000u32.to_le_bytes());
    p.extend_from_slice(&2u16.to_le_bytes());
    let mut body = vec![0];
    body.extend_from_slice(&0x0071_1000u32.to_le_bytes());
    body.extend_from_slice(&[7, 8]);
    t.on(&encode(0x0F, 0x41, &p).unwrap(), &reply(0x8F, 0x41, &body));
    let d = DebugLink::new(&mut t, T)
        .storage_read(0x0071_1000, 2)
        .unwrap();
    assert_eq!(d, [7, 8]);
}

#[test]
fn storage_unavailable_maps_status() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    t.on(&encode(0x0F, 0x41, &[0]).unwrap(), &reply(0x8F, 0x41, &[4]));
    let e = DebugLink::new(&mut t, T).storage_info().unwrap_err();
    assert!(matches!(
        e,
        ReadError::Link(LinkError::Status {
            cmd: 0x0F,
            status: Status::Unavailable
        })
    ));
}

#[test]
fn read_mem_range_past_4g_writes_nothing() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    let e = DebugLink::new(&mut t, T)
        .read_mem_range(0xFFFF_FF00, 0x200)
        .unwrap_err();
    assert!(matches!(
        e,
        ReadError::OutOfRange {
            addr: 0xFFFF_FF00,
            len: 0x200
        }
    ));
    assert_eq!(
        e.to_string(),
        "range 0xFFFFFF00+0x200 runs past the 32-bit address space"
    );
    assert!(t.written().is_empty());
}

#[test]
fn read_mem_range_ends_exactly_at_4g() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    t.on(
        &mem_req(0x41, 0xFFFF_FFFC, 4),
        &mem_reply(0x41, 0xFFFF_FFFC, &[1, 2, 3, 4]),
    );
    let d = DebugLink::new(&mut t, T)
        .read_mem_range(0xFFFF_FFFC, 4)
        .unwrap();
    assert_eq!(d, [1, 2, 3, 4]);
}

#[test]
fn read_mem_range_zero_len_no_traffic() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    assert_eq!(
        DebugLink::new(&mut t, T)
            .read_mem_range(0x0300_0000, 0)
            .unwrap(),
        Vec::<u8>::new()
    );
    assert!(t.written().is_empty());
}

#[test]
fn bad_length_rejected_locally() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    let mut link = DebugLink::new(&mut t, T);
    for len in [0u16, 1001] {
        assert!(matches!(
            link.read_mem(0x0300_0000, len),
            Err(ReadError::BadLength { .. })
        ));
        assert!(matches!(
            link.storage_read(0x0071_1000, len),
            Err(ReadError::BadLength { .. })
        ));
    }
    assert!(t.written().is_empty());
}

#[test]
fn storage_read_echo_mismatch() {
    let mut t = ScriptedTransport::new();
    t.realtime();
    let mut p = vec![1];
    p.extend_from_slice(&0x0071_1000u32.to_le_bytes());
    p.extend_from_slice(&2u16.to_le_bytes());
    let mut body = vec![0];
    body.extend_from_slice(&0x0071_1004u32.to_le_bytes());
    body.extend_from_slice(&[7, 8]);
    t.on(&encode(0x0F, 0x41, &p).unwrap(), &reply(0x8F, 0x41, &body));
    let e = DebugLink::new(&mut t, T)
        .storage_read(0x0071_1000, 2)
        .unwrap_err();
    assert!(matches!(
        e,
        ReadError::Mismatch {
            want: 0x0071_1000,
            got: 0x0071_1004
        }
    ));
}
