use dm32_codeplug::Family;
use dm32_codeplug::kv::*;
use dm32_codeplug::records::*;
use dm32_codeplug::tags::*;

fn h(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn sector(prefix: &str) -> [u8; KV_SIZE] {
    let mut s = [0xFFu8; KV_SIZE];
    let p = h(prefix);
    s[..p.len()].copy_from_slice(&p);
    s
}

// kv.js encodeArea under Node: entries 0x0001 (01020304), 0x0400 (04ff341202), 0x9999 (09).
const AREA3: &str = "52464b5601101600ce30c6a90000000001000400010203040004050004ff3412029999010009";
// Same via encodeArea with a prev header of length 20 whose bytes 12.. are aabbccddeeff1122,
// entries [1:01, 1:02, 2:03]: the duplicate is dropped.
const AREA_H20: &str = "52464b5601140a009eb8b5e9aabbccddeeff112201000100010200010003";

fn entries3() -> Vec<(u16, Vec<u8>)> {
    vec![
        (0x0001, vec![1, 2, 3, 4]),
        (0x0400, vec![4, 0xFF, 0x34, 0x12, 2]),
        (0x9999, vec![9]),
    ]
}

#[test]
fn crc32_check_value() {
    // Node: crc32("123456789") = cbf43926
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}

#[test]
fn area_valid_roundtrip() {
    let s = sector(AREA3);
    let a = parse_area(&s);
    assert_eq!(a.state, AreaState::Valid);
    assert_eq!(a.entries, entries3());
    assert_eq!(a.header, h("52464b5601101600ce30c6a900000000"));
    assert_eq!(encode_area(&a, &s).unwrap(), s);
}

#[test]
fn encode_new_area_matches_js() {
    let a = KvArea {
        state: AreaState::Valid,
        header: vec![],
        entries: entries3(),
    };
    assert_eq!(
        encode_area(&a, &[0xFF; KV_SIZE]).unwrap(),
        sector(AREA3),
        "stored sector erased: a new header"
    );
}

#[test]
fn encode_keeps_header_dedupes_first_wins() {
    let mut stored = [0xFFu8; KV_SIZE];
    stored[..4].copy_from_slice(b"RFKV");
    stored[4] = 1;
    stored[5] = 20;
    stored[12..20].copy_from_slice(&h("aabbccddeeff1122"));
    // the stored area must itself be valid for its header to be kept: make it so
    let blank = KvArea {
        state: AreaState::Valid,
        header: vec![],
        entries: vec![],
    };
    let crc = crc32(&[]);
    stored[6..8].copy_from_slice(&[0, 0]);
    stored[8..12].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(parse_area(&stored).state, AreaState::Valid);
    let a = KvArea {
        entries: vec![(1, vec![1]), (1, vec![2]), (2, vec![3])],
        ..blank
    };
    let out = encode_area(&a, &stored).unwrap();
    assert_eq!(&out[..h(AREA_H20).len()], &h(AREA_H20)[..]);
    assert!(out[h(AREA_H20).len()..].iter().all(|&b| b == 0xFF));
}

#[test]
fn area_newer_kept() {
    let mut s = sector(AREA3);
    s[4] = 2;
    let a = parse_area(&s);
    assert_eq!(a.state, AreaState::Newer);
    assert!(a.entries.is_empty());
    let want = KvArea {
        state: AreaState::Valid,
        header: vec![],
        entries: entries3(),
    };
    // never re-encoded, whatever the caller holds
    assert_eq!(encode_area(&a, &s).unwrap(), s);
    assert_eq!(encode_area(&want, &s).unwrap(), s);
}

#[test]
fn area_version_zero_is_bad() {
    let mut s = sector(AREA3);
    s[4] = 0;
    assert_eq!(parse_area(&s).state, AreaState::Bad);
}

#[test]
fn area_bad_crc() {
    let mut s = sector(AREA3);
    s[20] ^= 1;
    let a = parse_area(&s);
    assert_eq!(a.state, AreaState::Bad);
    assert!(a.entries.is_empty());
}

#[test]
fn area_bad_cases() {
    let mut s = sector(AREA3);
    s[5] = 15; // header length below 16
    assert_eq!(parse_area(&s).state, AreaState::Bad);
    let mut s = sector(AREA3);
    s[6] = 0xFF;
    s[7] = 0x0F; // data past the sector
    assert_eq!(parse_area(&s).state, AreaState::Bad);
    let mut s = [0u8; KV_SIZE];
    s[0] = 1;
    assert_eq!(parse_area(&s).state, AreaState::Bad); // wrong magic, not erased
}

#[test]
fn area_empty_sector_ff() {
    let a = parse_area(&[0xFF; KV_SIZE]);
    assert_eq!(a.state, AreaState::Empty);
    assert!(a.entries.is_empty());
}

#[test]
fn area_full() {
    let a = KvArea {
        state: AreaState::Valid,
        header: vec![],
        entries: vec![(1, vec![0; 4090])],
    };
    assert_eq!(encode_area(&a, &[0xFF; KV_SIZE]), Err(AreaFull));
}

fn pad16(s: &str) -> [u8; 16] {
    let mut b = [0xFFu8; 16];
    b[..s.len()].copy_from_slice(s.as_bytes());
    b
}

#[test]
fn name_check_known_value() {
    // Node: nameCheck("NXDN TEST") = 0x5133, nameCheck("") = 0x706c, "ABCDEFGHIJKLMNOP" = 0x923e,
    // "Aé" = 0x598b
    assert_eq!(name_check(&pad16("NXDN TEST")), 0x5133);
    assert_eq!(name_check(&[0xFF; 16]), 0x706C);
    assert_eq!(name_check(&pad16("ABCDEFGHIJKLMNOP")), 0x923E);
    let mut b = [0xFFu8; 16];
    b[0] = 0x41;
    b[1] = 0xE9;
    assert_eq!(name_check(&b), 0x598B);
}

#[test]
fn name_check_ignores_bytes_after_terminator() {
    let mut a = pad16("AB");
    let want = name_check(&a);
    a[2] = 0x00;
    a[5] = b'z';
    assert_eq!(name_check(&a), want);
}

#[test]
fn tag_parse() {
    // Node decodeTag(04 ff 3412 06 1000 2000 07)
    let t = parse_tag(&h("04ff3412061000200007"), Family::Fork).unwrap();
    assert_eq!(t.kind, Kind::Nxdn);
    assert_eq!(t.system, None);
    assert_eq!(t.check, 0x1234);
    assert_eq!(t.flags, 6);
    assert_eq!(t.fallback, Some((0x10, 0x20)));
    assert_eq!(t.params, vec![7]);
    // fallback flag with a short value is no tag; kind 0 / 0xFF are no tag
    assert_eq!(parse_tag(&[4, 1, 0, 0, 4, 1, 2], Family::Fork), None);
    assert_eq!(parse_tag(&[0, 1, 0, 0, 0], Family::Fork), None);
    assert_eq!(parse_tag(&[0xFF, 1, 0, 0, 0], Family::Fork), None);
    assert_eq!(parse_tag(&[4, 1, 0, 0], Family::Fork), None);
    let t = parse_tag(&[0x63, 3, 1, 0, 0, 9, 9], Family::Fork).unwrap();
    assert_eq!(t.kind, Kind::Unknown(0x63));
    assert_eq!(t.system, Some(3));
    assert_eq!(t.params, vec![9, 9]);
}

#[test]
fn kind_names() {
    assert_eq!(Kind::from_id(1, Family::Fork).short_name(), "T3");
    assert_eq!(Kind::from_id(9, Family::Fork).short_name(), "D-STAR");
    assert_eq!(Kind::Unknown(77).short_name(), "?");
    for id in 1..=9 {
        assert_eq!(Kind::from_id(id, Family::Fork).id(Family::Fork), id);
    }
    // YSF is 6 on the fork, 103 upstream (mode_ysf.js at 7cdaf075c)
    for id in [1, 2, 3, 4, 5, 103] {
        assert_eq!(Kind::from_id(id, Family::Upstream).id(Family::Upstream), id);
    }
    assert_eq!(Kind::from_id(103, Family::Upstream), Kind::Ysf);
    assert_eq!(Kind::Ysf.id(Family::Fork), 6);
    // the rate from the decoded parameters (csv.js: `params.rate9600 === false` is 4800)
    let name = |k: Kind, b: &[u8]| {
        let p =
            dm32_codeplug::modes::kind_codec(k.id(Family::Fork), Family::Fork).map(|c| c.decode(b));
        k.display_name(p.as_ref())
    };
    assert_eq!(name(Kind::Nxdn, &[0]), "NXDN 9600");
    assert_eq!(name(Kind::Nxdn, &[]), "NXDN 9600");
    assert_eq!(name(Kind::Nxdn, &[0x04]), "NXDN 4800");
    assert_eq!(name(Kind::NxdnS, &[0x04]), "NXDN 4800 Scrambler");
    assert_eq!(name(Kind::NxdnS, &[0x01]), "NXDN 9600 Scrambler");
    assert_eq!(name(Kind::Ysf, &[0x04]), "YSF");
    assert_eq!(Kind::Nxdn.display_name(None), "NXDN 9600");
}

const DMR: &str = "444d522054473931ffffffffffffffff0000854300003543010acb00a1902d88ffffffff4b00cc12d68720020701050009400012a55a0900";

fn channel(dmr: bool, rx_only: bool) -> Channel {
    let r: [u8; CH_SIZE] = h(DMR).try_into().unwrap();
    let mut c = decode_channel(1, &r, Family::Fork).unwrap();
    c.dmr = dmr;
    c.flags.rx_only = rx_only;
    c
}

fn tag(name: &[u8; 16], flags: u8) -> ChannelTag {
    ChannelTag {
        kind: Kind::Nxdn,
        system: None,
        check: name_check(name),
        flags,
        fallback: None,
        params: vec![],
    }
}

#[test]
fn stale_tag_not_live() {
    let n = pad16("NXDN TEST");
    let mut t = tag(&n, 0x02);
    t.check ^= 1;
    assert!(!tag_is_live(&t, &channel(true, true), &n));
    // the name changed since the tag was written
    let t = tag(&n, 0x02);
    assert!(!tag_is_live(&t, &channel(true, true), &pad16("RENAMED")));
}

#[test]
fn live_tag_flag_b1() {
    let n = pad16("NXDN TEST");
    // base stands on its own: live whatever the base record is
    assert!(tag_is_live(&tag(&n, 0x02), &channel(false, false), &n));
    assert!(tag_is_live(&tag(&n, 0x03), &channel(true, false), &n));
}

#[test]
fn live_tag_dmr_rx_only_standin() {
    let n = pad16("NXDN TEST");
    let t = tag(&n, 0x01);
    assert!(tag_is_live(&t, &channel(true, true), &n));
    assert!(!tag_is_live(&t, &channel(true, false), &n));
    assert!(!tag_is_live(&t, &channel(false, true), &n));
}

#[test]
fn tag_key_base() {
    assert_eq!(TAG_KEY_BASE, 0x0400);
}
