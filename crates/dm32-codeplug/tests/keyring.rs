//! The keyring (channelmodes.js 519-570, 308-327), `withoutSecrets` and `redactDmrBasicKeys`, held to the web app's own
//! output: conformance/modes-corpus.mjs (keys of every algorithm, a key with no slot, keys with invalid hex, records
//! the editor cannot decode, a Basic Privacy key, and the web app's own NXDN-scrambler test), via conformance/regen.sh.
//!
//! Every key here is FAKE. No test compares an image, an area or key bytes with `assert_eq!` (it would print them):
//! `assert!(a == b, ..)` with offsets only.
use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::keyring::{
    KEY_BASE, KEY_MAX, Key, KeyAlg, Keyring, redacted, scrambler_key_hex, scrambler_seed,
    valid_key_hex, without_secrets,
};
use dm32_codeplug::kv::{
    AreaState, KV_ADDR, KV_SIZE, KvArea, crc32, encode_area, get_value, parse_area,
};
use dm32_codeplug::model::{Codeplug, decode, encode};
use dm32_codeplug::raw;
use dm32_codeplug::records::{PrivacyKind, channel_offset};
use serde_json::Value;
use sha2::{Digest, Sha256};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");
const CORPUS_JSON: &str = include_str!("../../../conformance/codeplug/modes-corpus.json");

const P25: &str = "B11BB11BB11BB11BB11BB11BB11BB11BB11BB11BB11BB11BB11BB11BB11BB11B";

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn corpus() -> Image {
    Image::from_bytes(CORPUS)
}

fn golden() -> Value {
    serde_json::from_str(CORPUS_JSON).unwrap()
}

fn area_of(img: &Image) -> KvArea {
    parse_area(img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap())
}

fn value_at(img: &Image, key: u16) -> Option<Vec<u8>> {
    get_value(&area_of(img).entries, key).map(<[u8]>::to_vec)
}

/// An image whose settings area holds exactly these entries.
fn image_with(entries: Vec<(u16, Vec<u8>)>) -> Image {
    let mut img = Image::blank();
    let sector: [u8; KV_SIZE] = img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap();
    let area = KvArea {
        state: AreaState::Valid,
        header: Vec::new(),
        entries,
    };
    let s = encode_area(&area, &sector).unwrap();
    img.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&s);
    img
}

/// An image whose settings area holds these entries as given, duplicates and all (`encode_area` would dedupe them).
fn image_with_raw(entries: &[(u16, Vec<u8>)]) -> Image {
    let mut data = Vec::new();
    for (k, v) in entries {
        data.extend_from_slice(&k.to_le_bytes());
        data.extend_from_slice(&(v.len() as u16).to_le_bytes());
        data.extend_from_slice(v);
    }
    let mut s = [0xFFu8; KV_SIZE];
    s[..4].copy_from_slice(b"RFKV");
    s[4] = 1;
    s[5] = 16;
    s[6..8].copy_from_slice(&(data.len() as u16).to_le_bytes());
    s[8..12].copy_from_slice(&crc32(&data).to_le_bytes());
    s[12..16].fill(0);
    s[16..16 + data.len()].copy_from_slice(&data);
    let mut img = Image::blank();
    img.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&s);
    img
}

fn keys_of(img: &Image) -> Vec<u16> {
    area_of(img).entries.iter().map(|(k, _)| *k).collect()
}

fn ring_key(cp: &Codeplug, alg: KeyAlg) -> &Key {
    cp.keyring().keys().iter().find(|k| k.alg() == alg).unwrap()
}

/// A key record as the radio stores it.
fn record(alg: u8, id: u16, flags: u8, key: &[u8]) -> Vec<u8> {
    let mut v = vec![0xFF, alg, id as u8, (id >> 8) as u8, flags];
    v.extend_from_slice(key);
    v
}

// ---- the algorithm table and the hex rules ----

#[test]
fn the_algorithm_table_is_channelmodes_js() {
    let table = [
        (0x84u8, "p25", 32usize),
        (0x81, "p25des", 8),
        (3, "nxdn", 32),
        (0x25, "dmr", 32),
        (0x24, "dmr128", 16),
        (0x21, "arc4", 5),
        (1, "nxdn_scrambler", 2),
    ];
    for (byte, token, len) in table {
        let a = KeyAlg::from_byte(byte).unwrap_or_else(|| panic!("algorithm {byte:#x}"));
        assert_eq!((a.byte(), a.token(), a.key_len()), (byte, token, len));
        assert_eq!(KeyAlg::from_token(token), Some(a));
        assert_eq!(serde_json::to_value(a).unwrap(), token);
    }
    assert_eq!(KeyAlg::from_byte(0x7E), None);
    assert_eq!(KeyAlg::from_byte(0), None);
    assert_eq!(KeyAlg::from_token("aes"), None);
}

#[test]
fn hex_validity_and_scrambler_seeds_match_the_web_app() {
    let g = golden();
    let n = &g["nxdn_scrambler"];
    let s = &n["seed_cases"];
    assert_eq!(scrambler_key_hex(4660), s["key_hex_4660"].as_str().unwrap());
    assert_eq!(
        scrambler_seed("FF7F"),
        s["seed_ff7f"].as_u64().unwrap() as u16
    );
    assert_eq!(scrambler_key_hex(0), s["key_hex_0"].as_str().unwrap());
    assert_eq!(
        scrambler_key_hex(32768),
        s["key_hex_32768"].as_str().unwrap()
    );
    let cases = n["valid_cases"].as_array().unwrap();
    assert!(cases.len() >= 8);
    for c in cases {
        let (alg, k) = (c["alg"].as_u64().unwrap() as u8, c["key"].as_str().unwrap());
        let want = c["valid"].as_bool().unwrap();
        // a bool: nothing here prints the key (these are the web test's fakes, but the habit is the point)
        assert!(
            valid_key_hex(alg, k) == want,
            "valid_key_hex case, alg {alg:#x}"
        );
    }
    // lower case hex is valid and parses; a key must be exactly its length, and ASCII hex
    assert!(valid_key_hex(0x21, "a5a5a5a5a5"));
    assert!(!valid_key_hex(0x21, "A5A5A5A5A"));
    assert!(!valid_key_hex(0x21, "A5A5A5A5A5A5"));
    assert!(!valid_key_hex(0x21, "G5A5A5A5A5"));
    assert!(!valid_key_hex(0x21, " 5A5A5A5A5"));
    assert!(!valid_key_hex(0x21, "\u{e9}5A5A5A5"));
    // the seed's range: 1..=32767 (0 and the top bit are refused)
    assert!(valid_key_hex(1, "0100") && valid_key_hex(1, "FF7F"));
    assert!(!valid_key_hex(1, "0000") && !valid_key_hex(1, "0080") && !valid_key_hex(1, "FFFF"));
}

// ---- decode ----

#[test]
fn decode_reads_every_algorithm_and_leaves_what_it_cannot_decode_alone() {
    let cp = decode(&corpus(), Family::Fork);
    let want = [
        (0, KeyAlg::P25, 0x1234, 0, P25),
        (1, KeyAlg::P25Des, 0xAA, 1, "D33DD33DD33DD33D"),
        (
            3,
            KeyAlg::Nxdn,
            5,
            0,
            "E77EE77EE77EE77EE77EE77EE77EE77EE77EE77EE77EE77EE77EE77EE77EE77E",
        ),
        (
            4,
            KeyAlg::Dmr,
            7,
            0,
            "9CC99CC99CC99CC99CC99CC99CC99CC99CC99CC99CC99CC99CC99CC99CC99CC9",
        ),
        (5, KeyAlg::Dmr128, 8, 0, "6FF66FF66FF66FF66FF66FF66FF66FF6"),
        (6, KeyAlg::Arc4, 9, 1, "8BB88BB88B"),
        (2, KeyAlg::NxdnScrambler, 3, 0, "5D6E"),
    ];
    assert_eq!(cp.keyring().keys().len(), want.len());
    for (k, (slot, alg, id, flags, key)) in cp.keyring().keys().iter().zip(want) {
        assert_eq!(
            (k.slot(), k.alg(), k.id(), k.flags),
            (Some(slot), alg, id, flags),
            "key at slot {slot}"
        );
        assert!(k.expose_hex() == key, "key bytes at slot {slot}");
        assert!(k.is_valid());
    }
    // the short known-algorithm record, the unknown algorithm and the other system's key are no model keys
    assert!(
        cp.keyring()
            .keys()
            .iter()
            .all(|k| !matches!(k.slot(), Some(7..=9)))
    );
    for slot in [7u16, 8, 9] {
        assert!(get_value(&cp.kv().entries, KEY_BASE + slot).is_some());
    }
}

#[test]
fn a_blank_image_has_no_keys_and_a_bad_area_has_none() {
    assert!(
        decode(&Image::blank(), Family::Fork)
            .keyring()
            .keys()
            .is_empty()
    );
    let mut b = CORPUS.to_vec();
    b[KV_ADDR] = 0; // the magic broken: the area is not valid, so nothing is read from it
    assert!(
        decode(&Image::from_bytes(&b), Family::Fork)
            .keyring()
            .keys()
            .is_empty()
    );
}

#[test]
fn the_keyring_serialises_without_its_bytes_and_matches_the_web_apps_redacted_json() {
    let cp = decode(&corpus(), Family::Fork);
    let ours = serde_json::to_value(cp.keyring()).unwrap();
    assert_eq!(ours, golden()["codeplug"]["keyring"]);
    let text = serde_json::to_string(&cp.keyring()).unwrap();
    assert!(text.contains("\"slot\"") && !text.contains("\"key\"") && !text.contains("bytes"));
    assert!(!text.to_lowercase().contains("b11b"));
}

// ---- encode: the model's keys at their records ----

#[test]
fn an_unedited_keyring_encodes_to_the_same_image() {
    let img = corpus();
    assert!(
        encode(&decode(&img, Family::Fork)).unwrap() == img,
        "round trip differs"
    );
}

#[test]
fn a_key_with_no_slot_takes_the_first_free_slot_and_encode_stays_pure() {
    let img = corpus();
    let mut cp = decode(&img, Family::Fork);
    // slots 0..6 are the model's, 7..9 are records the editor cannot decode: the first free is 10
    cp.add_key(Key::new(KeyAlg::Dmr, 20, 0, &"3CC3".repeat(16)))
        .unwrap();
    let before = cp.keyring().clone();
    let out = encode(&cp).unwrap();
    assert!(
        *cp.keyring() == before,
        "encode took &Codeplug and must not change the model"
    );
    assert!(value_at(&out, KEY_BASE + 10).unwrap()[..5] == [0xFF, 0x25, 20, 0, 0]);
    assert!(value_at(&out, KEY_BASE + 10).unwrap().len() == 37);
    // assign_key_slots writes the slot encode used back (JS `k.slot = n`) and encode then gives the same bytes
    cp.assign_key_slots().unwrap();
    assert_eq!(cp.keyring().keys().last().unwrap().slot(), Some(10));
    assert!(
        encode(&cp).unwrap() == out,
        "an assigned key encodes like a new one"
    );
}

#[test]
fn the_first_free_slot_is_the_lowest_one_and_skips_every_record_there() {
    // slots 0, 1 and 3 hold a record (one of them one the editor cannot decode); 2 is free
    let img = image_with(vec![
        (KEY_BASE, record(0x84, 1, 0, &[1; 32])),
        (KEY_BASE + 1, vec![0xFF, 0x7E, 1, 0, 0, 9]),
        (KEY_BASE + 3, record(0x21, 1, 0, &[2; 5])),
    ]);
    let mut cp = decode(&img, Family::Fork);
    assert_eq!(cp.keyring().keys().len(), 2);
    cp.add_key(Key::new(KeyAlg::Arc4, 4, 0, "0102030405"))
        .unwrap();
    cp.add_key(Key::new(KeyAlg::Arc4, 5, 0, "0102030406"))
        .unwrap();
    cp.assign_key_slots().unwrap();
    let slots: Vec<_> = cp.keyring().keys().iter().map(|k| k.slot()).collect();
    assert_eq!(slots, [Some(0), Some(3), Some(2), Some(4)]);
    let out = encode(&cp).unwrap();
    assert!(value_at(&out, KEY_BASE + 2).unwrap()[2] == 4);
    assert!(value_at(&out, KEY_BASE + 4).unwrap()[2] == 5);
    // the record of an unknown algorithm in between stays
    assert!(value_at(&out, KEY_BASE + 1).unwrap() == [0xFF, 0x7E, 1, 0, 0, 9]);
}

#[test]
fn a_record_of_a_known_algorithm_the_model_no_longer_has_goes() {
    let img = corpus();
    let mut cp = decode(&img, Family::Fork);
    let i = ring_index(&cp, KeyAlg::P25Des);
    cp.remove_key(i).unwrap();
    let out = encode(&cp).unwrap();
    assert!(value_at(&out, KEY_BASE + 1).is_none());
    // the others, and the three records the editor cannot decode, stay
    for slot in [0u16, 2, 3, 4, 5, 6, 7, 8, 9] {
        assert!(value_at(&out, KEY_BASE + slot) == value_at(&img, KEY_BASE + slot));
        assert!(value_at(&out, KEY_BASE + slot).is_some());
    }
}

#[test]
fn a_record_the_editor_cannot_decode_is_never_deleted() {
    let img = corpus();
    let mut cp = decode(&img, Family::Fork);
    clear_ring(&mut cp);
    let out = encode(&cp).unwrap();
    assert_eq!(
        keys_of(&out)
            .iter()
            .filter(|k| (KEY_BASE..KEY_BASE + KEY_MAX).contains(k))
            .count(),
        3
    );
    for slot in [7u16, 8, 9] {
        assert!(value_at(&out, KEY_BASE + slot) == value_at(&img, KEY_BASE + slot));
    }
}

#[test]
fn a_key_with_invalid_hex_is_skipped_and_its_old_record_kept() {
    let img = corpus();
    for (alg, bad) in [
        (KeyAlg::Arc4, "A5A5"),
        (KeyAlg::P25, &"G".repeat(64)),
        (KeyAlg::NxdnScrambler, "0000"),
        (KeyAlg::NxdnScrambler, "0080"),
        (KeyAlg::Dmr, ""),
    ] {
        let mut cp = decode(&img, Family::Fork);
        let i = ring_index(&cp, alg);
        cp.edit_key(i, |k| k.set_hex(bad)).unwrap();
        assert!(!cp.keyring().keys()[i].is_valid());
        let out = encode(&cp).unwrap();
        // the record is not deleted although its key is "wrong", and not rewritten
        assert!(out == img, "an invalid key must leave its record as it was");
    }
    // a key that is invalid and has no slot takes none
    let mut cp = decode(&img, Family::Fork);
    cp.add_key(Key::new(KeyAlg::Dmr128, 30, 0, "00")).unwrap();
    assert!(encode(&cp).unwrap() == img);
    cp.assign_key_slots().unwrap();
    assert_eq!(cp.keyring().keys().last().unwrap().slot(), None);
}

#[test]
fn trailing_bytes_are_kept_while_the_algorithm_is_the_same() {
    let img = corpus();
    // the NXDN key at slot 3 carries three trailing bytes (C0 DE 77)
    assert!(value_at(&img, KEY_BASE + 3).unwrap()[37..] == [0xC0, 0xDE, 0x77]);
    let mut cp = decode(&img, Family::Fork);
    cp.set_key_id(KeyAlg::Nxdn, 5, 6).unwrap();
    let i = ring_index(&cp, KeyAlg::Nxdn);
    cp.edit_key(i, |k| {
        k.flags = 2;
        k.set_hex(&"7AA7".repeat(16));
    })
    .unwrap();
    let out = encode(&cp).unwrap();
    let v = value_at(&out, KEY_BASE + 3).unwrap();
    assert!(v.len() == 40 && v[37..] == [0xC0, 0xDE, 0x77] && v[..5] == [0xFF, 3, 6, 0, 2]);
    // another algorithm drops them
    let mut cp = decode(&img, Family::Fork);
    let i = ring_index(&cp, KeyAlg::Nxdn);
    // the editor never changes a key's algorithm (edit_key restores it): a direct write, `raw` (tests only)
    raw::set_key_alg(&mut raw::tables(&mut cp).keys[i], KeyAlg::Dmr);
    let v = value_at(&encode(&cp).unwrap(), KEY_BASE + 3).unwrap();
    assert!(v.len() == 37, "the algorithm changed: no trailing bytes");
    // a record shorter than the new one has nothing to keep
    let img = image_with(vec![(KEY_BASE, record(0x21, 1, 0, &[1; 5]))]);
    let mut cp = decode(&img, Family::Fork);
    raw::set_key_alg(&mut raw::tables(&mut cp).keys[0], KeyAlg::P25);
    cp.edit_key(0, |k| k.set_hex(P25)).unwrap();
    assert!(value_at(&encode(&cp).unwrap(), KEY_BASE).unwrap().len() == 37);
}

#[test]
fn the_slot_of_a_key_is_where_its_record_is_written() {
    let img = corpus();
    let mut cp = decode(&img, Family::Fork);
    let i = ring_index(&cp, KeyAlg::Dmr128);
    cp.set_key_slot(i, Some(12)).unwrap();
    let out = encode(&cp).unwrap();
    assert!(
        value_at(&out, KEY_BASE + 5).is_none(),
        "its old record is no longer the model's"
    );
    assert!(value_at(&out, KEY_BASE + 12).unwrap().len() == 21);
    // a slot past the family's 0x400 is written nowhere (JS would write a key outside the family). The setter
    // refuses it; only a direct write (raw, tests only) makes one, and the encoder still skips it
    let mut cp = decode(&img, Family::Fork);
    let i = ring_index(&cp, KeyAlg::Dmr128);
    assert!(cp.set_key_slot(i, Some(KEY_MAX)).is_err());
    raw::set_key_slot(&mut raw::tables(&mut cp).keys[i], Some(KEY_MAX));
    let out = encode(&cp).unwrap();
    assert!(!keys_of(&out).iter().any(|k| *k >= KEY_BASE + KEY_MAX));
}

fn ring_index(cp: &Codeplug, alg: KeyAlg) -> usize {
    cp.keyring()
        .keys()
        .iter()
        .position(|k| k.alg() == alg)
        .unwrap()
}

fn clear_ring(cp: &mut Codeplug) {
    while !cp.keyring().keys().is_empty() {
        cp.remove_key(0).unwrap();
    }
}

#[test]
fn keys_do_not_touch_the_rest_of_the_area_and_a_newer_area_is_never_rewritten() {
    // a newer area: the model's keys change nothing
    let mut b = CORPUS.to_vec();
    b[KV_ADDR + 4] = 9;
    let img = Image::from_bytes(&b);
    let mut cp = decode(&img, Family::Fork);
    cp.add_key(Key::new(KeyAlg::Arc4, 1, 0, "0102030405"))
        .unwrap();
    assert!(encode(&cp).unwrap() == img);
    cp.assign_key_slots().unwrap();
    assert_eq!(
        cp.keyring().keys()[0].slot(),
        None,
        "no key was written, so none has a slot"
    );
}

// ---- the web app's own NXDN-scrambler test ----

fn patch(img: &mut Image, runs: &Value) {
    for r in runs.as_array().unwrap() {
        let at = r[0].as_u64().unwrap() as usize;
        let b: Vec<u8> = (0..r[1].as_str().unwrap().len() / 2)
            .map(|i| u8::from_str_radix(&r[1].as_str().unwrap()[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        img.bytes_mut()[at..at + b.len()].copy_from_slice(&b);
    }
}

#[test]
fn the_web_apps_nxdn_scrambler_case() {
    let g = golden();
    let n = &g["nxdn_scrambler"];
    let mut a = Image::blank();
    patch(&mut a, &n["base_patch"]);
    let mut b = a.clone();
    patch(&mut b, &n["keyed_patch"]);
    // A: two kinded channels, no keys. Their tag params are the web app's: [4, 0, 0, 2, 0] for the scrambler
    let cp = decode(&a, Family::Fork);
    assert!(cp.keyring().keys().is_empty());
    let want_params: Vec<u8> = n["tag_params5"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as u8)
        .collect();
    assert_eq!(want_params, [4, 0, 0, 2, 0]);
    assert!(tag_params(&cp.channels()[0])[..5] == want_params[..]);
    assert_eq!(n["tag_flags_low2"], 1);
    // the three keys of the test, none with a slot, go in at slots 0, 1, 2
    let mut cp = decode(&a, Family::Fork);
    clear_ring(&mut cp);
    for k in [
        Key::new(KeyAlg::NxdnScrambler, 0, 0, &scrambler_key_hex(4660)),
        Key::new(KeyAlg::NxdnScrambler, 63, 0, &scrambler_key_hex(32767)),
        Key::new(KeyAlg::Nxdn, 0, 0, &"AB".repeat(32)),
    ] {
        cp.add_key(k).unwrap();
    }
    let out = encode(&cp).unwrap();
    if out != b {
        let diffs: Vec<usize> = (0..out.bytes().len())
            .filter(|&i| out.bytes()[i] != b.bytes()[i])
            .take(20)
            .collect();
        panic!("the keyed image differs from the web app's at {diffs:x?}");
    }
    let rec = value_at(&out, KEY_BASE).unwrap();
    assert!(hex(&rec) == n["slot0_hex"].as_str().unwrap());
    assert!(rec == [0xFF, 1, 0, 0, 0, 0x34, 0x12]);
    // and back: the keys decode, the scrambler channel reads receive-only and TX on
    let back = decode(&out, Family::Fork);
    assert_eq!(back.keyring().keys().len(), 3);
    assert!(
        back.keyring().keys()[0].expose_hex() == "3412"
            && back.keyring().keys()[1].expose_hex() == "FF7F"
    );
    assert!(encode(&back).unwrap() == out);
    // withoutSecrets takes the keys; the channel's key id (a parameter, not a secret) stays
    let clean = decode(&without_secrets(&out, Family::Fork), Family::Fork);
    assert!(clean.keyring().keys().is_empty());
    assert!(tag_params(&clean.channels()[0])[..5] == want_params[..]);
}

/// The parameter bytes of a channel's tag as stored.
fn tag_params(e: &dm32_codeplug::model::ChannelEntry) -> Vec<u8> {
    dm32_codeplug::tags::parse_tag(e.tag().unwrap(), Family::Fork)
        .unwrap()
        .params
}

// ---- withoutSecrets and redactDmrBasicKeys ----

fn patch_over(base: &Image, p: &Value) -> Image {
    let mut img = base.clone();
    patch(&mut img, p);
    img
}

#[test]
fn without_secrets_equals_the_web_apps_bytes() {
    let g = golden();
    let want = &g["without_secrets"];
    let img = corpus();
    let out = without_secrets(&img, Family::Fork);
    let digest = hex(&Sha256::digest(out.bytes()));
    assert!(
        digest == want["sha256"].as_str().unwrap(),
        "withoutSecrets differs from the web app's"
    );
    let expect = patch_over(&img, &want["patch"]);
    assert!(
        out == expect,
        "the web app's patch applied to the corpus differs"
    );
    // the input is untouched (JS works in place; this returns a copy)
    assert!(img == corpus());
}

#[test]
fn no_secret_family_record_survives_without_secrets() {
    let out = without_secrets(&corpus(), Family::Fork);
    let area = area_of(&out);
    assert_eq!(area.state, AreaState::Valid);
    assert!(
        area.entries
            .iter()
            .all(|(k, _)| !(0x0300..0x0400).contains(k) && !(0x1900..0x1D00).contains(k))
    );
    // the rest is kept: systems, entries, tags, settings, orphan entries
    let before = area_of(&corpus());
    let kept = before
        .entries
        .iter()
        .filter(|(k, _)| !(0x0300..0x0400).contains(k) && !(0x1900..0x1D00).contains(k))
        .count();
    assert_eq!(area.entries.len(), kept);
    assert!(kept > 20);
}

#[test]
fn the_secret_families_are_exactly_0300_x_100_and_1900_x_400() {
    // the edges of both families, and the keys just outside
    let probe = [
        0x02FFu16, 0x0300, 0x03FF, 0x0400, 0x18FF, 0x1900, 0x1CFF, 0x1D00, 0x0100, 0x0A00,
    ];
    let entries: Vec<_> = probe.iter().map(|&k| (k, vec![k as u8, 1, 2])).collect();
    let out = without_secrets(&image_with(entries), Family::Fork);
    let left = keys_of(&out);
    assert_eq!(left, [0x02FF, 0x0400, 0x18FF, 0x1D00, 0x0100, 0x0A00]);
    // an area without a secret in it is left byte for byte as it was, duplicates and all (JS rewrites only when
    // something went)
    let img = image_with_raw(&[(0x0100, vec![1]), (0x0100, vec![2]), (0x0A02, vec![3])]);
    assert_eq!(
        area_of(&img).entries.len(),
        3,
        "the fixture holds a duplicate"
    );
    assert!(without_secrets(&img, Family::Fork) == img);
    // ... and once a secret goes the rest is rewritten deduped (the first of each key)
    let img = image_with_raw(&[(0x0100, vec![1]), (0x0100, vec![2]), (0x0300, vec![3])]);
    let out = area_of(&without_secrets(&img, Family::Fork));
    assert!(
        out.entries == [(0x0100, vec![1])],
        "entries after the rewrite differ"
    );
    // a secret that is only a duplicate of another secret still counts: both go
    let img = image_with_raw(&[(0x1900, vec![1]), (0x1900, vec![2]), (0x0100, vec![9])]);
    assert!(
        area_of(&without_secrets(&img, Family::Fork)).entries == [(0x0100, vec![9])],
        "entries after dropping a duplicated secret differ"
    );
}

#[test]
fn an_area_that_is_not_valid_or_is_newer_is_left_alone() {
    let mut b = CORPUS.to_vec();
    b[KV_ADDR + 4] = 9; // newer
    let img = Image::from_bytes(&b);
    let out = without_secrets(&img, Family::Fork);
    assert!(out.bytes()[KV_ADDR..KV_ADDR + KV_SIZE] == img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE]);
    assert!(key_byte(&out, 13) == 0, "the Basic keys go even then");
    let mut b = CORPUS.to_vec();
    b[KV_ADDR] = 0; // bad
    let img = Image::from_bytes(&b);
    // the Basic keys still go, the area is not touched
    let out = without_secrets(&img, Family::Fork);
    assert!(out.bytes()[KV_ADDR..KV_ADDR + KV_SIZE] == img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE]);
    assert!(out != img);
}

fn key_byte(img: &Image, n: u16) -> u8 {
    img.bytes()[channel_offset(n).2 + 0x36]
}

#[test]
fn basic_privacy_keys_are_zeroed_and_only_those() {
    let img = corpus();
    let out = without_secrets(&img, Family::Fork);
    // channel 13: a digital channel with a Basic key. 14: an AES key id, not a secret
    assert!(key_byte(&img, 13) != 0);
    assert!(key_byte(&out, 13) == 0);
    assert!(key_byte(&out, 14) == 7);
    // 100: a deleted channel's record (no bitmap bit) still holds a Basic key, and it goes too
    assert!(key_byte(&img, 100) != 0);
    assert!(key_byte(&out, 100) == 0);
    // 101: an analog record whose bytes read as a Basic marker is not a DMR channel: untouched
    assert!(key_byte(&img, 101) == 0x55 && key_byte(&out, 101) == 0x55);
    // nothing else of the channel changed
    let at = channel_offset(13).2;
    for i in 0..56 {
        if i != 0x36 {
            assert!(
                img.bytes()[at + i] == out.bytes()[at + i],
                "channel 13 byte {i:#x}"
            );
        }
    }
}

#[test]
fn every_privacy_marker_but_basic_keeps_its_key() {
    // marker = 0x5AA4 + kind; the AES-128 TX marker is 0x5AAA
    for (marker, zeroed) in [
        (0x5AA5u16, false),
        (0x5AA6, true),
        (0x5AA7, false),
        (0x5AA8, false),
        (0x5AA9, false),
        (0x5AAA, false),
        (0x5AA4, false),
        (0x5AAB, false),
        (0x0000, false),
    ] {
        let mut img = Image::blank();
        let at = channel_offset(1).2;
        let r = &mut img.bytes_mut()[at..at + 56];
        r[0x18] = 1;
        r[0x34] = marker as u8;
        r[0x35] = (marker >> 8) as u8;
        r[0x36] = 0x99;
        let out = without_secrets(&img, Family::Fork);
        assert!(
            (key_byte(&out, 1) == 0) == zeroed,
            "marker {marker:#06x}: key byte {}",
            if key_byte(&out, 1) == 0 {
                "zeroed"
            } else {
                "kept"
            }
        );
    }
    // r[0x18] must be 1 (digital)
    let mut img = Image::blank();
    let at = channel_offset(1).2;
    img.bytes_mut()[at + 0x18] = 0;
    img.bytes_mut()[at + 0x34] = 0xA6;
    img.bytes_mut()[at + 0x35] = 0x5A;
    img.bytes_mut()[at + 0x36] = 0x99;
    assert!(key_byte(&without_secrets(&img, Family::Fork), 1) == 0x99);
}

// ---- redacted(model) ----

#[test]
fn the_redacted_model_has_no_secret_and_refuses_to_encode() {
    let img = corpus();
    let cp = decode(&img, Family::Fork);
    assert!(cp.systems().iter().any(|s| s.has_secret()));
    assert!(cp.keyring().keys().iter().all(Key::is_valid));
    let r = redacted(&cp);
    // the keys stay (slot, algorithm, id, flags) with their bytes gone
    assert_eq!(r.keyring().keys().len(), cp.keyring().keys().len());
    for (a, b) in r.keyring().keys().iter().zip(cp.keyring().keys()) {
        assert_eq!(
            (a.slot(), a.alg(), a.id(), a.flags),
            (b.slot(), b.alg(), b.id(), b.flags)
        );
        assert!(!a.is_valid() && a.expose_hex().is_empty());
    }
    assert!(r.systems().iter().all(|s| !s.has_secret()));
    assert!(
        r.systems()
            .iter()
            .map(|s| (s.number(), &s.name))
            .eq(cp.systems().iter().map(|s| (s.number(), &s.name)))
    );
    let basic: Vec<_> = r
        .channels()
        .iter()
        .filter_map(|e| e.channel.privacy)
        .filter(|p| p.kind == PrivacyKind::Basic)
        .collect();
    assert!(!basic.is_empty() && basic.iter().all(|p| p.key == 0));
    let aes = r
        .channels()
        .iter()
        .find_map(|e| e.channel.privacy.filter(|p| p.kind == PrivacyKind::Aes));
    assert_eq!(aes.unwrap().key, 7);
    // a redacted model is never encoded; the web app's withoutSecrets of the live encode is the export
    assert!(encode(&r).is_err(), "a redacted model must not encode");
    let out = without_secrets(&encode(&cp).unwrap(), Family::Fork);
    assert!(
        out == without_secrets(&img, Family::Fork),
        "withoutSecrets(encode(live)) differs from withoutSecrets(image)"
    );
    // the original model is untouched
    assert!(cp.keyring().keys().iter().all(Key::is_valid));
    assert!(cp.systems().iter().any(|s| s.has_secret()));
    // idempotent
    assert!(redacted(&r).base() == r.base());
}

#[test]
fn the_redacted_model_carries_no_secret_in_its_base_or_settings_area() {
    let r = redacted(&decode(&corpus(), Family::Fork));
    let base = r.base();
    assert!(base == &without_secrets(&corpus(), Family::Fork));
    for k in r.kv().entries.iter().map(|(k, _)| *k) {
        assert!(!(0x0300..0x0400).contains(&k) && !(0x1900..0x1D00).contains(&k));
    }
    assert!(r.kv_state() == AreaState::Valid);
    // a model the radio never had a keyring in
    let blank = redacted(&decode(&Image::blank(), Family::Fork));
    assert!(*blank.keyring() == Keyring::default());
}

// ---- Debug summarises, Key hides ----

#[test]
fn debug_of_an_image_and_an_area_is_a_summary_not_the_bytes() {
    let img = corpus();
    let d = format!("{img:?}");
    assert!(d.len() < 200, "image Debug is {} bytes", d.len());
    assert!(d.contains(&img.bytes().len().to_string()));
    let area = area_of(&img);
    let d = format!("{area:?}");
    assert!(d.len() < 200, "area Debug is {} bytes", d.len());
    assert!(d.contains("Valid") && d.contains(&area.entries.len().to_string()));
    for t in [
        format!("{:?}", Image::blank()),
        format!(
            "{:?}",
            KvArea {
                state: AreaState::Empty,
                header: vec![],
                entries: vec![]
            }
        ),
    ] {
        assert!(t.len() < 200);
    }
}

#[test]
fn a_key_never_shows_its_bytes() {
    let cp = decode(&corpus(), Family::Fork);
    let k = ring_key(&cp, KeyAlg::P25);
    let d = format!("{k:?}");
    assert!(d.contains("<redacted>"), "Key Debug lacks <redacted>");
    for needle in ["B11B", "b11b", "[177, 27"] {
        assert!(!d.contains(needle), "Debug carries a key pattern");
    }
    let j = serde_json::to_string(k).unwrap();
    assert_eq!(j, r#"{"slot":0,"alg":"p25","id":4660,"flags":0}"#);
    let ring = format!("{:?}", cp.keyring());
    assert!(!ring.to_lowercase().contains("b11b") && !ring.contains("[177, 27"));
    // Key and KeyBytes implement no Display, so `{}` cannot print a key: that is a compile-time fact, not a test
}

#[test]
fn a_keyless_key_before_an_explicit_slot_is_overwritten_as_in_js() {
    // Node (the edit "a key with no slot before a key whose slot is the first free one" in modes-edits.json): the
    // first key picks slot 10 and is written back as 10, then the second, explicitly at 10, overwrites it
    let img = corpus();
    let mut cp = decode(&img, Family::Fork);
    cp.add_key(Key::new(KeyAlg::Dmr, 50, 0, &"3CC3".repeat(16)))
        .unwrap();
    cp.add_key(
        Key::new(KeyAlg::Dmr, 51, 0, &"3CC3".repeat(16))
            .with_slot(10)
            .unwrap(),
    )
    .unwrap();
    cp.assign_key_slots().unwrap();
    let n = cp.keyring().keys().len();
    assert_eq!(cp.keyring().keys()[n - 2].slot(), Some(10));
    let out = encode(&cp).unwrap();
    assert!(value_at(&out, KEY_BASE + 10).unwrap()[2] == 51);
}

/// Upstream firmware keeps no keyring (its traffic keys are its systems' own): adding a key to an upstream model is
/// refused, not accepted and then dropped on encode.
#[test]
fn add_key_refused_on_upstream() {
    let img = Image::from_bytes(include_bytes!(
        "../../../conformance/codeplug-upstream/corpus.bin"
    ));
    let mut cp = decode(&img, Family::Upstream);
    let e = cp
        .add_key(Key::new(KeyAlg::Arc4, 4, 0, "0102030405"))
        .unwrap_err();
    assert_eq!(e.to_string(), "upstream firmware has no key storage");
    assert!(cp.keyring().keys().is_empty());
    assert!(encode(&cp).unwrap() == img, "nothing changed");
}
