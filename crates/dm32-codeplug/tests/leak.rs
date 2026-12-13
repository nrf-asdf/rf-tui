//! No key leaves the model. A model holding fake keys in distinctive patterns (a key of every algorithm in the keyring,
//! the two T3 secrets and a raw one, a record the editor cannot decode, a DMR Basic Privacy key) is serialised,
//! `Debug`-printed and exported to CSV, and none of those patterns, as hex, as a list of decimal bytes or as raw
//! bytes, may appear. The patterns are checked to be there first (in the model's own image and keys), so the scan is
//! not looking for something that was never present.
//!
//! The same scan runs over the CLI in crates/rf-tui/tests/leak.rs.
use dm32_codeplug::Family;
use dm32_codeplug::csv::export_all;
use dm32_codeplug::image::Image;
use dm32_codeplug::keyring::{Key, KeyAlg, redacted, without_secrets};
use dm32_codeplug::model::{Codeplug, decode, encode};
use dm32_codeplug::records::PrivacyKind;
use dm32_codeplug::systems::SecretSlot;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

/// The fake secrets modes-corpus.mjs writes, as bytes: each is repeated to its key's length, so the first
/// `pattern_len` bytes name it. (name, bytes)
fn fakes() -> Vec<(&'static str, Vec<u8>)> {
    let rep = |p: &[u8], n: usize| p.iter().cycle().take(n).copied().collect::<Vec<u8>>();
    vec![
        ("t3 key 1", rep(&[0xA5, 0x5A], 16)),
        ("t3 key 2", rep(&[0x5A, 0xA5], 16)),
        (
            "raw secret",
            vec![0xA5, 0x5A, 0xC3, 0x3C, 0xA5, 0x5A, 0xC3, 0x3C],
        ),
        ("p25", rep(&[0xB1, 0x1B], 32)),
        ("p25des", rep(&[0xD3, 0x3D], 8)),
        ("nxdn", rep(&[0xE7, 0x7E], 32)),
        ("dmr", rep(&[0x9C, 0xC9], 32)),
        ("dmr128", rep(&[0x6F, 0xF6], 16)),
        ("arc4", vec![0x8B, 0xB8, 0x8B, 0xB8, 0x8B]),
        ("scrambler", vec![0x5D, 0x6E]),
        // the T3 PSN 0x123456 (hex, and decimal 1193046) and the scrambler seed 0x6E5D in decimal
        ("t3 psn hex", vec![0x12, 0x34, 0x56]),
        ("t3 psn decimal", b"1193046".to_vec()),
        ("scrambler seed decimal", b"28253".to_vec()),
        ("added dmr", rep(&[0x3C, 0xC3], 32)),
        ("undecodable record", rep(&[0xC4, 0x4C], 32)),
    ]
}

/// Every spelling of the first (up to) 8 bytes of a pattern that an output could carry.
/// A bare "123456" is also the front of the corpus' own_id 1234567, so the PSN's hex is looked for only in the
/// spellings that cannot be a decimal number.
fn needles_of(name: &str, b: &[u8]) -> Vec<Vec<u8>> {
    if name == "t3 psn hex" {
        let mut v: Vec<Vec<u8>> = [
            "0x123456",
            "0X123456",
            "12 34 56",
            "12:34:56",
            "18, 52, 86",
            "18,52,86",
        ]
        .iter()
        .map(|s| s.as_bytes().to_vec())
        .collect();
        v.push(b.to_vec());
        return v;
    }
    needles(b)
}

fn needles(b: &[u8]) -> Vec<Vec<u8>> {
    let b = &b[..b.len().min(8)];
    let join =
        |f: &dyn Fn(u8) -> String, sep: &str| b.iter().map(|&x| f(x)).collect::<Vec<_>>().join(sep);
    let mut v: Vec<String> = vec![
        join(&|x| format!("{x:02x}"), ""),
        join(&|x| format!("{x:02X}"), ""),
        join(&|x| format!("{x:02x}"), " "),
        join(&|x| format!("{x:02X}"), " "),
        join(&|x| format!("{x:02x}"), ":"),
        join(&|x| format!("{x:02X}"), ":"),
        join(&|x| format!("{x:02x}"), "-"),
        join(&|x| format!("{x:02x}"), ","),
        join(&|x| format!("{x:#04x}"), ", "),
        join(&|x| format!("{x:#04X}"), ", "),
        join(&|x| x.to_string(), ", "),
        join(&|x| x.to_string(), ","),
        join(&|x| x.to_string(), " "),
    ];
    v.dedup();
    let mut out: Vec<Vec<u8>> = v.into_iter().map(String::into_bytes).collect();
    out.push(b.to_vec());
    out
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// The names of the fake secrets that `hay` carries, in any spelling. (Never the bytes themselves.)
fn leaks(hay: &[u8]) -> Vec<&'static str> {
    fakes()
        .into_iter()
        .filter(|(name, b)| needles_of(name, b).iter().any(|n| contains(hay, n)))
        .map(|(name, _)| name)
        .collect()
}

fn model() -> Codeplug {
    let mut cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    // a key with no slot (it has not met the radio): its bytes are in the model too
    cp.add_key(Key::new(KeyAlg::Dmr, 20, 0, &"3CC3".repeat(16)))
        .unwrap();
    cp
}

#[test]
fn the_scan_finds_a_pattern_where_it_is() {
    let cp = model();
    // the patterns are in the image the model came from, and in the model's keys (positive control)
    let found = leaks(cp.base().bytes());
    for (name, _) in fakes() {
        // "added dmr" is a key only the model holds; the decimal spellings are not in an image
        if name != "added dmr" && !name.ends_with("decimal") {
            assert!(found.contains(&name), "{name} is not in the corpus image");
        }
    }
    let exposed: String = cp
        .keyring()
        .keys()
        .iter()
        .map(|k| k.expose_hex().to_string())
        .collect();
    for name in [
        "p25",
        "p25des",
        "nxdn",
        "dmr",
        "dmr128",
        "arc4",
        "scrambler",
        "added dmr",
    ] {
        assert!(
            leaks(exposed.as_bytes()).contains(&name),
            "{name} is not in the keyring"
        );
    }
    // the Basic Privacy key is a byte: the model holds it
    let basic = cp
        .channels()
        .iter()
        .find_map(|e| e.channel.privacy.filter(|p| p.kind == PrivacyKind::Basic))
        .expect("a Basic Privacy channel");
    assert!(basic.key == 0xA7);
    assert!(
        cp.systems()
            .iter()
            .any(|s| matches!(s.secret(), SecretSlot::Decoded(_)))
    );
    assert!(
        cp.systems()
            .iter()
            .any(|s| matches!(s.secret(), SecretSlot::Raw(_)))
    );
    // the scan sees a spelling it is told about
    assert!(leaks(b"x [177, 27, 177, 27, 177, 27, 177, 27] y").contains(&"p25"));
    assert!(leaks(b"0xB1, 0x1B, 0xB1, 0x1B, 0xB1, 0x1B, 0xB1, 0x1B").contains(&"p25"));
    assert!(leaks(b"b11b b11b").is_empty());
    assert!(leaks(b"b1 1b b1 1b b1 1b b1 1b").contains(&"p25"));
    assert!(leaks(&[0xB1, 0x1B, 0xB1, 0x1B, 0xB1, 0x1B, 0xB1, 0x1B]).contains(&"p25"));
}

/// Every output of a model that carries no secret: serde (compact, pretty, as a Value), Debug (plain and pretty) of
/// the model and of each part, and the six CSV files.
fn outputs(cp: &Codeplug) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = vec![
        (
            "json".into(),
            serde_json::to_string(cp).unwrap().into_bytes(),
        ),
        (
            "json pretty".into(),
            serde_json::to_string_pretty(cp).unwrap().into_bytes(),
        ),
        (
            "json value".into(),
            serde_json::to_value(cp).unwrap().to_string().into_bytes(),
        ),
        (
            "json keyring".into(),
            serde_json::to_string(&cp.keyring()).unwrap().into_bytes(),
        ),
        (
            "json systems".into(),
            serde_json::to_string(&cp.systems()).unwrap().into_bytes(),
        ),
        (
            "json channels".into(),
            serde_json::to_string(&cp.channels()).unwrap().into_bytes(),
        ),
        ("debug".into(), format!("{cp:?}").into_bytes()),
        ("debug pretty".into(), format!("{cp:#?}").into_bytes()),
        (
            "debug image".into(),
            format!("{:?}", cp.base()).into_bytes(),
        ),
        (
            "debug image pretty".into(),
            format!("{:#?}", cp.base()).into_bytes(),
        ),
        ("debug area".into(), format!("{:?}", cp.kv()).into_bytes()),
        (
            "debug area pretty".into(),
            format!("{:#?}", cp.kv()).into_bytes(),
        ),
        (
            "debug keyring".into(),
            format!("{:?}", cp.keyring()).into_bytes(),
        ),
        (
            "debug keyring pretty".into(),
            format!("{:#?}", cp.keyring()).into_bytes(),
        ),
        (
            "debug systems".into(),
            format!("{:#?}", cp.systems()).into_bytes(),
        ),
        (
            "debug channels".into(),
            format!("{:#?}", cp.channels()).into_bytes(),
        ),
        (
            "debug kind settings".into(),
            format!("{:?}", cp.kind_settings).into_bytes(),
        ),
        (
            "debug encode result".into(),
            format!("{:?}", encode(cp)).into_bytes(),
        ),
    ];
    for (i, k) in cp.keyring().keys().iter().enumerate() {
        v.push((
            format!("debug key {i}"),
            format!("{k:?}{k:#?}").into_bytes(),
        ));
        v.push((
            format!("json key {i}"),
            serde_json::to_string(k).unwrap().into_bytes(),
        ));
    }
    for s in cp.systems() {
        v.push((
            format!("debug system {}", s.number()),
            format!("{s:?}{:?}", s.secret()).into_bytes(),
        ));
    }
    for e in cp.channels() {
        v.push((
            format!("debug channel {}", e.channel.number()),
            format!("{e:?}").into_bytes(),
        ));
    }
    for f in export_all(cp) {
        v.push((format!("csv {}", f.name), f.bytes));
    }
    v
}

#[test]
fn nothing_the_redacted_model_prints_carries_a_secret() {
    let cp = redacted(&model());
    for (what, out) in outputs(&cp) {
        assert!(leaks(&out).is_empty(), "{what} carries {:?}", leaks(&out));
    }
}

#[test]
fn nothing_the_model_prints_carries_a_secret_even_unredacted() {
    // serde and Debug hide the keys on their own: the redacted form is for the bytes `encode` writes
    let cp = model();
    for (what, out) in outputs(&cp) {
        // the CSV of an unredacted model holds no key column, so it is clean too
        assert!(leaks(&out).is_empty(), "{what} carries {:?}", leaks(&out));
    }
}

#[test]
fn the_basic_privacy_key_is_never_shown() {
    let cp = model();
    let n = cp
        .channels()
        .iter()
        .find(|e| {
            e.channel
                .privacy
                .is_some_and(|p| p.kind == PrivacyKind::Basic)
        })
        .unwrap()
        .channel
        .number();
    for m in [cp.clone(), redacted(&cp)] {
        let j = serde_json::to_value(&m).unwrap();
        let ch = j["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["number"] == n)
            .unwrap();
        assert!(ch["privacy"]["kind"] == "basic" && ch["privacy"]["key"] == 0);
        let e = m
            .channels()
            .iter()
            .find(|e| e.channel.number() == n)
            .unwrap();
        let d = format!("{e:?}{:?}", e.channel.privacy);
        assert!(d.contains("key: <redacted>"));
        assert!(!d.contains("key: 167") && !d.contains("167"));
    }
    // an AES kind's key is an id, not a secret: it shows
    let j = serde_json::to_value(&cp).unwrap();
    assert!(
        j["channels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["privacy"]["kind"] == "aes" && c["privacy"]["key"] == 7)
    );
    // only the redacted model's image has lost it
    assert!(redacted(&cp).base().bytes() == without_secrets(cp.base(), Family::Fork).bytes());
}

#[test]
fn the_redacted_image_the_model_encodes_carries_no_secret() {
    // a redacted model is never encoded; an export is the live encode through without_secrets
    assert!(encode(&redacted(&model())).is_err());
    let img = without_secrets(&encode(&model()).unwrap(), Family::Fork);
    assert!(leaks(img.bytes()).is_empty(), "{:?}", leaks(img.bytes()));
    // while the plain model's image, of course, does (this is why the exports are redacted)
    let plain = encode(&model()).unwrap();
    assert!(!leaks(plain.bytes()).is_empty());
}
