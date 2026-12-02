#![cfg(feature = "test-util")]
mod common;
use common::reply;
use dm32_proto::chip::{ChipFamily, parse_info_chip};
use dm32_proto::debuglink::{Status, encode};
use dm32_proto::guard::{ReadOnlyGuard, allowed, stream_hazard};
use dm32_proto::iddb::{
    CMD_CODEPLUG, CMD_IDDB, InfoError, Lookup, LookupError, codeplug_info, iddb_lookup, parse_info,
    parse_lookup,
};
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

// --- IDDB (debuglink.md 3.23): format u8, records u32, found u8, text up to 48 characters ---

fn iddb_body(format: u8, records: u32, found: bool, text: &str) -> Vec<u8> {
    let mut b = vec![0, format];
    b.extend_from_slice(&records.to_le_bytes());
    b.push(u8::from(found));
    b.extend_from_slice(text.as_bytes());
    b
}

#[test]
fn iddb_lookup_frame_and_parse() {
    assert_eq!(CMD_IDDB, 0x1F);
    let id = 3_106_041u32; // synthetic
    let req = encode(0x1F, 0x41, &id.to_le_bytes()).unwrap();
    assert_eq!(&req[..6], &[0xA5, 0x5A, 0x1F, 0x41, 0x04, 0x00]);
    assert_eq!(&req[6..10], &id.to_le_bytes());
    assert!(allowed(&req), "IDDB is on the read-only allowlist");

    let mut t = ScriptedTransport::new();
    t.realtime();
    t.on(
        &req,
        &reply(
            0x9F,
            0x41,
            &iddb_body(b'C', 318_916, true, "N0CALL Test Town"),
        ),
    );
    // through the read-only guard, as every port is opened
    let mut ro = ReadOnlyGuard::new(t);
    let l = iddb_lookup(&mut DebugLink::new(&mut ro, T), id).unwrap();
    assert_eq!(
        l,
        Lookup {
            format: b'C',
            records: 318_916,
            found: true,
            text: "N0CALL Test Town".into()
        }
    );
}

#[test]
fn iddb_parse_not_found_and_no_database() {
    let l = parse_lookup(&iddb_body(b'C', 12, false, "")[1..]).unwrap();
    assert_eq!(
        (l.format, l.records, l.found, l.text.as_str()),
        (b'C', 12, false, "")
    );
    let none = parse_lookup(&iddb_body(0, 0, false, "")[1..]).unwrap();
    assert_eq!((none.format, none.records, none.found), (0, 0, false));
    // 48 characters is the most the radio sends
    let max = "A".repeat(48);
    assert_eq!(
        parse_lookup(&iddb_body(b'N', 1, true, &max)[1..])
            .unwrap()
            .text,
        max
    );
}

#[test]
fn iddb_parse_refuses_malformed_replies() {
    let ok = iddb_body(b'C', 1, true, "AB");
    assert_eq!(parse_lookup(&ok[1..6]), Err(ParseError::Short));
    assert_eq!(
        parse_lookup(&iddb_body(b'C', 1, true, &"A".repeat(49))[1..]),
        Err(ParseError::Long)
    );
    let mut bad = ok[1..].to_vec();
    bad[6] = 0xC3;
    assert_eq!(parse_lookup(&bad), Err(ParseError::NotAscii));
    // found is 0 or 1; not found carries no text
    let mut two = ok[1..].to_vec();
    two[5] = 2;
    assert_eq!(parse_lookup(&two), Err(ParseError::BadFlag(2)));
    assert_eq!(
        parse_lookup(&iddb_body(b'C', 1, false, "AB")[1..]),
        Err(ParseError::Long)
    );
}

#[test]
fn iddb_allowlist_takes_exactly_a_u32_id() {
    for p in [&[][..], &[1, 2, 3], &[1, 2, 3, 4, 5]] {
        assert!(!allowed(&encode(0x1F, 0x41, p).unwrap()), "{p:02X?}");
    }
    assert!(allowed(&encode(0x1F, 0x41, &[1, 2, 3, 4]).unwrap()));
}

/// An ID whose own bytes hold a hazard pair (low 16 bits 0x0158: `58 01`) cannot be asked safely with any seq: the
/// allowlist refuses its frame and the lookup fails before anything is written.
#[test]
fn iddb_lookup_of_a_hazard_id_sends_nothing() {
    let id = 0x0031_0158u32;
    for seq in 0..=255u8 {
        assert!(!allowed(&encode(0x1F, seq, &id.to_le_bytes()).unwrap()));
    }
    let mut t = ScriptedTransport::new();
    let e = iddb_lookup(&mut DebugLink::new(&mut t, T), id).unwrap_err();
    assert!(
        matches!(e, LookupError::StreamHazard { id: i, .. } if i == id),
        "{e}"
    );
    assert!(t.written().is_empty());
}

/// Every seq's frame has a hazard, and the error names all of them, not only the first one met: this ID's bytes hold
/// two pairs (`58 01` and `43 06`), each at its own place in every frame.
#[test]
fn iddb_lookup_of_a_hazard_id_names_every_hazard() {
    let id = 0x0643_0158u32;
    let mut all: Vec<(usize, &str)> = Vec::new();
    for seq in 0..=255u8 {
        for h in dm32_proto::cps::stream_hazards(&encode(0x1F, seq, &id.to_le_bytes()).unwrap()) {
            if !all.contains(&h) {
                all.push(h);
            }
        }
    }
    assert!(
        all.len() > 1,
        "the case needs more than one hazard: {all:?}"
    );
    let mut t = ScriptedTransport::new();
    let e = iddb_lookup(&mut DebugLink::new(&mut t, T), id).unwrap_err();
    let LookupError::StreamHazard { hazards, .. } = &e else {
        panic!("{e}")
    };
    assert_eq!(hazards, &all);
    let m = e.to_string();
    for (offset, what) in &all {
        assert!(
            m.contains(&format!("byte {offset}")) && m.contains(what),
            "{m}"
        );
    }
}

/// When only the CRC of the next seq makes a hazard, the lookup moves on to a seq whose frame is clean.
#[test]
fn iddb_lookup_skips_a_seq_whose_crc_is_a_hazard() {
    let id = (1_000_000u32..)
        .find(|id| {
            let f = encode(0x1F, 0x41, &id.to_le_bytes()).unwrap();
            stream_hazard(&f[..10]).is_none() && stream_hazard(&f).is_some()
        })
        .unwrap();
    let mut t = ScriptedTransport::new();
    t.realtime();
    let mut seq = 0x42u8;
    let req = loop {
        let f = encode(0x1F, seq, &id.to_le_bytes()).unwrap();
        if stream_hazard(&f).is_none() {
            break f;
        }
        seq += 1;
    };
    t.on(&req, &reply(0x9F, seq, &iddb_body(b'C', 1, false, "")));
    let mut ro = ReadOnlyGuard::new(t);
    let l = iddb_lookup(&mut DebugLink::new(&mut ro, T), id).unwrap();
    assert!(!l.found);
}

// --- CODEPLUG op 0 INFO (debuglink.md 3.20, cps-fast.md 3.1): the radio's openfw_end ---

/// The reply after the status byte, as cps_fast.c `op_info` builds it for a DM-32 (no staging area).
fn info_body(end_off: u32, eeprom: u32) -> Vec<u8> {
    let mut b = vec![1, 2];
    b.extend_from_slice(&4096u16.to_le_bytes());
    b.extend_from_slice(&[16, 61]);
    b.extend_from_slice(&1000u16.to_le_bytes());
    for v in [0x1_0000u32, 0x2_0000, end_off, eeprom] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&0u16.to_le_bytes());
    b
}

#[test]
fn codeplug_info_frame_parse_and_openfw_end() {
    assert_eq!(CMD_CODEPLUG, 0x1C);
    let req = encode(0x1C, 0x41, &[0]).unwrap();
    assert!(stream_hazard(&req).is_none());
    assert!(allowed(&req), "CODEPLUG INFO is on the read-only allowlist");
    let mut t = ScriptedTransport::new();
    t.realtime();
    let mut body = vec![0];
    body.extend(info_body(0x80_0000, 0x70_0000));
    t.on(&req, &reply(0x9C, 0x41, &body));
    let mut ro = ReadOnlyGuard::new(t);
    let i = codeplug_info(&mut DebugLink::new(&mut ro, T)).unwrap();
    assert_eq!(i.openfw_eeprom, 0x70_0000);
    assert_eq!(i.openfw_end_phys(), 0xF0_0000);
    assert_eq!(
        i.flash_offset, 0x2_0000,
        "openfw_flash - openfw_eeprom, bytes 12..16"
    );
    assert!(i.flash_writable);
}

/// CODEPLUG's write ops (and malformed reads) are never on the allowlist; the reads' shapes are in `tests/fast.rs`.
#[test]
fn codeplug_allowlist_refuses_the_write_ops() {
    for p in [&[][..], &[1], &[3, 0], &[0, 0], &[6], &[9], &[7]] {
        assert!(!allowed(&encode(0x1C, 0x41, p).unwrap()), "{p:02X?}");
    }
    // seq 0x58 then the length's `01`: X 1 past the first byte. Never on the allowlist, whatever the command
    assert!(!allowed(&encode(0x1C, 0x58, &[0]).unwrap()));
}

#[test]
fn codeplug_info_parse_refuses_what_it_does_not_know() {
    assert!(matches!(
        parse_info(&info_body(0x80_0000, 0x70_0000)[..25]),
        Err(InfoError::Malformed(_))
    ));
    let mut v2 = info_body(0x80_0000, 0x70_0000);
    v2[0] = 2;
    assert!(matches!(parse_info(&v2), Err(InfoError::Malformed(_))));
    let mut block = info_body(0x80_0000, 0x70_0000);
    block[3] = 0x20; // 8192
    assert!(matches!(parse_info(&block), Err(InfoError::Malformed(_))));
    // an end that overflows the address space
    assert!(matches!(
        parse_info(&info_body(0xFFFF_0000, 0x70_0000)),
        Err(InfoError::Malformed(_))
    ));
}

/// A radio built without the fast protocol answers status 4: INFO unavailable, said as such.
#[test]
fn codeplug_info_unavailable() {
    let req = encode(0x1C, 0x41, &[0]).unwrap();
    let mut t = ScriptedTransport::new();
    t.realtime();
    t.on(&req, &reply(0x9C, 0x41, &[4]));
    let mut ro = ReadOnlyGuard::new(t);
    let e = codeplug_info(&mut DebugLink::new(&mut ro, T)).unwrap_err();
    assert!(matches!(e, InfoError::Read(_)), "{e}");
}

/// The seq is chosen as for IDDB: the next one whose frame holds no hazard.
#[test]
fn codeplug_info_skips_a_hazard_seq() {
    // seq 0x58 is followed by the length's low byte 01: `58 01`
    let mut t = ScriptedTransport::new();
    t.realtime();
    let req = encode(0x1C, 0x59, &[0]).unwrap();
    assert!(stream_hazard(&req).is_none());
    let mut body = vec![0];
    body.extend(info_body(0x80_0000, 0x70_0000));
    t.on(&req, &reply(0x9C, 0x59, &body));
    let mut ro = ReadOnlyGuard::new(t);
    let i = codeplug_info(&mut DebugLink::new(&mut ro, T).with_seq(0x58)).unwrap();
    assert_eq!(i.openfw_end_phys(), 0xF0_0000);
}
