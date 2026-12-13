use dm32_codeplug::Family;
use dm32_codeplug::fields::Tone;
use dm32_codeplug::raw;
use dm32_codeplug::records::*;

fn h(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn rec(s: &str) -> [u8; CH_SIZE] {
    h(s).try_into().unwrap()
}

// Records built and verified with records.js under Node (encodeChannel on blankChannel, memory = true).
const FM: &str = "464d2053696d706c6578ffffffffffff25066044250660440006000400000000700623800000000016004000010000000000002000000003";
const DMR: &str = "444d522054473931ffffffffffffffff0000854300003543010acb00a1902d88ffffffff4b00cc12d68720020701050009400012a55a0900";
// Every vendor bit set: all flag bytes 0xFF, AES-128 marker, 0x2A = 0xCF
const VENDOR: &str = "4142ffffffffffffffffffffffffffff000085430000854301ffff04ffffffff70062380ffffffffffffcfffffffffffffffffffaa5a0716";

#[test]
fn channel_roundtrip_unedited() {
    for s in [FM, DMR, VENDOR] {
        let r = rec(s);
        let c = decode_channel(1, &r, Family::Fork).unwrap();
        assert_eq!(encode_channel(&c, &r, Family::Fork), r, "{s}");
    }
}

#[test]
fn channel_decode_matches_js() {
    let c = decode_channel(7, &rec(FM), Family::Fork).unwrap();
    assert_eq!(
        (c.name.as_str(), c.rx_hz, c.tx_hz, c.dmr, c.power, c.tot_15s),
        ("FM Simplex", 446_006_250, 446_006_250, false, 6, 4)
    );
    assert_eq!(
        (c.rx_tone, c.tx_tone),
        (
            Tone::Ctcss(670),
            Tone::Dcs {
                code: 0o023,
                inverted: false
            }
        )
    );
    assert!(c.flags.zone_skip && c.flags.tone_burst && !c.flags.wide_25k);
    assert_eq!(
        (c.squelch, c.color_code, c.ts2, c.dmr_id_override, c.privacy),
        (3, 1, false, None, None)
    );

    let c = decode_channel(1, &rec(DMR), Family::Fork).unwrap();
    assert!(
        c.dmr
            && c.ts2
            && c.flags.wide_25k
            && c.flags.all_skip
            && c.flags.accept_bad_crc
            && c.flags.dmo
    );
    assert_eq!(
        (c.color_code, c.tx_contact(), c.rx_list(), c.aprs()),
        (7, 5, 2, 1)
    );
    assert_eq!(c.dmr_id_override, Some(1_234_567));
    assert_eq!(
        c.privacy,
        Some(Privacy {
            kind: PrivacyKind::Aes,
            key: 9
        })
    );
    assert_eq!(
        (
            c.flags.talker_alias_ts1,
            c.flags.talker_alias_ts2,
            c.flags.sfr_b
        ),
        (1, 2, 32)
    );
    assert!((c.lat + 33.8651).abs() < 1e-9 && (c.lon - 151.2093).abs() < 1e-9);

    let c = decode_channel(1, &rec(VENDOR), Family::Fork).unwrap();
    assert_eq!(
        c.privacy,
        Some(Privacy {
            kind: PrivacyKind::Aes128,
            key: 7
        })
    );
    assert!(!c.flags.rx_only, "AES-128 TX marker masks rx_only");
    assert_eq!(
        (c.squelch, c.flags.sfr_b, c.dmr_id_override),
        (22, 143, Some(0xFF_FFFF))
    );
}

#[test]
fn channel_edit_touches_only_name() {
    for s in [FM, DMR, VENDOR] {
        let r = rec(s);
        let mut c = decode_channel(1, &r, Family::Fork).unwrap();
        c.name = "Renamed".into();
        let e = encode_channel(&c, &r, Family::Fork);
        assert_eq!(&e[16..], &r[16..], "{s}");
        assert_eq!(&e[..16], &h("52656e616d6564ffffffffffffffffff")[..]);
    }
}

#[test]
fn channel_encode_rules() {
    let r = rec(FM);
    let mut c = decode_channel(1, &r, Family::Fork).unwrap();
    // tone burst off with sfr_b 0 -> 0x2A == 0 ; on with everything set writes 0xCF, not 0xFF
    c.flags.sfr_b = 0xBF;
    c.flags.tone_burst = true;
    c.flags.accept_bad_crc = false;
    assert_eq!(encode_channel(&c, &r, Family::Fork)[0x2A], 0xCF);
    // unset DMR ID override is 00 16 00
    let d = rec(DMR);
    let mut c = decode_channel(1, &d, Family::Fork).unwrap();
    c.dmr_id_override = None;
    let e = encode_channel(&c, &d, Family::Fork);
    assert_eq!(&e[0x27..0x2A], &[0x00, 0x16, 0x00]);
    assert_eq!(e[0x26] & 0x80, 0);
    // dropping privacy clears the marker
    c.privacy = None;
    assert_eq!(
        &encode_channel(&c, &d, Family::Fork)[0x34..0x37],
        &[0, 0, 0]
    );
    // AES-128 TX marker 0x5AAA unless rx_only
    let mut c = decode_channel(1, &d, Family::Fork).unwrap();
    c.privacy = Some(Privacy {
        kind: PrivacyKind::Aes128,
        key: 3,
    });
    let e = encode_channel(&c, &d, Family::Fork);
    assert_eq!((e[0x34], e[0x35], e[0x36], e[0x33] & 4), (0xAA, 0x5A, 3, 4));
    c.flags.rx_only = true;
    let e = encode_channel(&c, &d, Family::Fork);
    assert_eq!((e[0x34], e[0x35]), (0xA9, 0x5A));
    // Off writes key 0
    c.privacy = Some(Privacy {
        kind: PrivacyKind::Off,
        key: 9,
    });
    assert_eq!(encode_channel(&c, &d, Family::Fork)[0x36], 0);
    // a stored record that does not decode starts from the blank one
    let c = decode_channel(1, &d, Family::Fork).unwrap();
    let e = encode_channel(&c, &[0xFF; CH_SIZE], Family::Fork);
    assert_eq!(&e[0x34..0x38], &[0xA5, 0x5A, 9, 0]);
}

#[test]
fn bad_bcd_is_none() {
    let mut r = rec(FM);
    r[0x11] = 0x0A;
    assert!(decode_channel(1, &r, Family::Fork).is_none());
    let mut r = rec(FM);
    r[0x14..0x18].fill(0);
    assert!(decode_channel(1, &r, Family::Fork).is_none());
}

#[test]
fn channel_offsets() {
    assert_eq!(channel_offset(1), (0x3780, 0, 0x3790));
    assert_eq!(channel_offset(9), (0x3781, 0, 0x3790 + 8 * 56));
    assert_eq!(channel_offset(128), (0x378F, 7, 0x3790 + 127 * 56));
    assert_eq!(channel_offset(129), (0x9B1B0, 0, 0x9B1B0 + 16));
    assert_eq!(
        channel_offset(257),
        (0x9B1B0 + 0x1C10, 0, 0x9B1B0 + 0x1C10 + 16)
    );
    assert_eq!(
        channel_offset(1024),
        (
            0x9B1B0 + 6 * 0x1C10 + 15,
            7,
            0x9B1B0 + 6 * 0x1C10 + 16 + 127 * 56
        )
    );
}

fn zone_rec(len: usize, name: &str, chans: &[u16]) -> Vec<u8> {
    let mut r = vec![0u8; len];
    r[..16].fill(0xFF);
    r[..name.len()].copy_from_slice(name.as_bytes());
    for (i, c) in chans.iter().enumerate() {
        r[16 + 2 * i..18 + 2 * i].copy_from_slice(&c.to_le_bytes());
    }
    r
}

#[test]
fn zone_80_and_16_layout_decode() {
    let z = decode_zone(
        3,
        &zone_rec(0xB0, "Local", &[1, 2, 300]),
        true,
        Family::Fork,
    )
    .unwrap();
    assert_eq!(
        (z.slot(), z.name.as_str(), z.channels(), z.dangling()),
        (Some(3), "Local", &[1u16, 2, 300][..], &[][..])
    );
    // 16-channel record: the list is cut at 16 even with more data after it
    let all: Vec<u16> = (1..=16).collect();
    let z = decode_zone(0, &zone_rec(0x30, "Full", &all), false, Family::Fork).unwrap();
    assert_eq!(z.channels(), all);
    // a 0 ends the list early
    let z = decode_zone(0, &zone_rec(0x30, "Gap", &[5, 0, 6]), false, Family::Fork).unwrap();
    assert_eq!(z.channels(), vec![5]);
    // unused slots
    assert!(decode_zone(0, &[0xFF; 0xB0], true, Family::Fork).is_none());
    assert!(decode_zone(0, &[0; 0xB0], true, Family::Fork).is_none());
    assert!(zone_is_80(0x04) && !zone_is_80(0x05));
    // encode: always the 80-channel layout, zeros after the last
    let mut z = Zone::new("Local");
    raw::set_zone_slot(&mut z, Some(0));
    *raw::zone_channels_mut(&mut z) = vec![1, 2, 300];
    let e = encode_zone(&z, &[0xFF; ZONE_RECORD], Family::Fork);
    assert_eq!(e.to_vec(), zone_rec(0xB0, "Local", &[1, 2, 300]));
}

fn contact_rec(name: &str, id: [u8; 4], ty: u8, ts: u8) -> [u8; CONTACT_SIZE] {
    let mut r = [0u8; CONTACT_SIZE];
    r[..16].fill(0xFF);
    r[..name.len()].copy_from_slice(name.as_bytes());
    r[0x10..0x14].copy_from_slice(&id);
    r[0x14] = ty;
    r[0x15] = 0x12;
    r[0x16] = 0x34;
    r[0x17] = ts;
    r
}

#[test]
fn contact_empty_rules() {
    let ok = contact_rec("TG 91", [0, 0, 0, 0x91], 0, 0x02);
    let c = decode_contact(4, &ok, Family::Fork).unwrap();
    let mut want = raw::numbered(Contact::new_js(), 4);
    want.name = "TG 91".into();
    want.id = 91;
    want.ts = Some(2);
    want.raw_ring = [0x12, 0x34];
    assert_eq!(c, want);
    let mut r = ok;
    r[0] = 0xFF;
    assert!(
        decode_contact(1, &r, Family::Fork).is_none(),
        "first byte 0xFF"
    );
    let mut r = ok;
    r[0x14] = 3;
    assert!(decode_contact(1, &r, Family::Fork).is_none(), "type > 2");
    assert!(
        decode_contact(1, &contact_rec("Z", [0; 4], 0, 0), Family::Fork).is_none(),
        "id 0"
    );
    assert!(
        decode_contact(1, &contact_rec("Z", [0, 0, 0, 0xA0], 0, 0), Family::Fork).is_none(),
        "bad bcd"
    );
    // All Call needs no ID
    let a = decode_contact(1, &contact_rec("All", [0; 4], 2, 0x01), Family::Fork).unwrap();
    assert_eq!((a.call, a.id, a.ts), (CallType::All, 0xFF_FFFF, None));
    // timeslot byte rules
    let ts = |b| {
        decode_contact(1, &contact_rec("T", [0, 0, 0, 1], 1, b), Family::Fork)
            .unwrap()
            .ts
    };
    assert_eq!(
        (ts(0x00), ts(0x02), ts(0x01), ts(0xFF)),
        (Some(1), Some(2), None, None)
    );
}

#[test]
fn contact_encode_is_field_masked() {
    let r = contact_rec("TG 91", [0, 0, 0, 0x91], 0, 0x02);
    let mut c = decode_contact(4, &r, Family::Fork).unwrap();
    assert_eq!(encode_contact(&c, &r, Family::Fork), r, "unedited");
    c.name = "Renamed".into();
    c.ts = Some(1);
    let e = encode_contact(&c, &r, Family::Fork);
    assert_eq!((e[0x15], e[0x16], e[0x17]), (0x12, 0x34, 0x00));
    assert_eq!(&e[0x10..0x15], &r[0x10..0x15]);
    // into an empty slot: ring bytes zeroed, no timeslot = 0x01
    c.ts = None;
    let e = encode_contact(&c, &[0xFF; CONTACT_SIZE], Family::Fork);
    assert_eq!((e[0x15], e[0x16], e[0x17]), (0, 0, 0x01));
}

#[test]
fn rx_list_count_rules() {
    let mut r = [0u8; LIST_SIZE];
    r[..16].fill(0xFF);
    r[..2].copy_from_slice(b"RX");
    for (i, m) in [7u16, 8, 9, 1025, 10].iter().enumerate() {
        r[16 + 2 * i..18 + 2 * i].copy_from_slice(&m.to_le_bytes());
    }
    assert!(decode_rx_list(1, 0, &r, Family::Fork).is_none());
    assert!(decode_rx_list(1, 0xFF, &r, Family::Fork).is_none());
    // count 1 = an empty list
    assert_eq!(
        decode_rx_list(1, 1, &r, Family::Fork).unwrap().members(),
        Vec::<u16>::new()
    );
    // count - 1 members, stopping at a number above 1024
    assert_eq!(
        decode_rx_list(2, 3, &r, Family::Fork).unwrap().members(),
        vec![7, 8]
    );
    let l = decode_rx_list(2, 10, &r, Family::Fork).unwrap();
    assert_eq!(
        (l.number(), l.name.as_str(), l.members()),
        (2, "RX", &[7, 8, 9][..])
    );
    // a 0 ends the list
    r[20..22].copy_from_slice(&0u16.to_le_bytes());
    assert_eq!(
        decode_rx_list(2, 10, &r, Family::Fork).unwrap().members(),
        vec![7, 8]
    );
    // count 33 reads 32 at most
    let mut full = [0u8; LIST_SIZE];
    for i in 0..32 {
        full[16 + 2 * i] = i as u8 + 1;
    }
    assert_eq!(
        decode_rx_list(1, 0xFE, &full, Family::Fork)
            .unwrap()
            .members()
            .len(),
        32
    );
    // encode rewrites the whole record
    let mut l = raw::numbered(RxList::new("RX"), 1);
    *raw::members_mut(&mut l) = vec![7, 8];
    let e = encode_rx_list(&l, &[0xFF; LIST_SIZE], Family::Fork);
    assert_eq!(&e[..4], b"RX\xff\xff");
    assert_eq!(&e[16..20], &[7, 0, 8, 0]);
    assert!(e[20..].iter().all(|&b| b == 0));
}

#[test]
fn rx_only_aes128_marker_roundtrip() {
    // DMR record with the rx-only AES-128 marker 0x5AA9 and rx-only bit 0x04 set
    let mut r = rec(DMR);
    r[0x34] = 0xA9;
    r[0x35] = 0x5A;
    r[0x36] = 3;
    r[0x33] |= 0x04;
    let c = decode_channel(1, &r, Family::Fork).unwrap();
    assert!(c.flags.rx_only);
    assert_eq!(
        c.privacy,
        Some(Privacy {
            kind: PrivacyKind::Aes128,
            key: 3
        })
    );
    assert_eq!(encode_channel(&c, &r, Family::Fork), r);
    // the TX marker 0x5AAA masks rx_only
    r[0x34] = 0xAA;
    assert!(!decode_channel(1, &r, Family::Fork).unwrap().flags.rx_only);
}

#[test]
fn contact_ts_some_zero_is_none() {
    let r = contact_rec("TG", [0, 0, 0, 0x91], 0, 0x01);
    let mut c = decode_contact(1, &r, Family::Fork).unwrap();
    c.ts = Some(0);
    assert_eq!(encode_contact(&c, &r, Family::Fork), r);
}
