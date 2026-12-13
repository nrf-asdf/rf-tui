//! `restore_secrets`, the inverse of `without_secrets`: a model decoded from a stripped image (what the editor's
//! draft is) gets its secrets back from the source image. Every key here is FAKE; nothing compares key bytes with
//! `assert_eq!` (it would print them).
use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::keyring::{Key, NotRestored, is_secret_key, restore_secrets, without_secrets};
use dm32_codeplug::kv::{KV_ADDR, KV_SIZE, dedupe, parse_area};
use dm32_codeplug::model::{Codeplug, decode, encode};
use dm32_codeplug::records::channel_offset;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

fn source() -> Image {
    Image::from_bytes(CORPUS)
}

/// The model the editor's draft restores to: decoded from the stripped image.
fn stripped() -> Codeplug {
    decode(&without_secrets(&source(), Family::Fork), Family::Fork)
}

fn secret_entries(img: &Image) -> Vec<(u16, Vec<u8>)> {
    let area = parse_area(img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap());
    let mut v: Vec<_> = dedupe(&area.entries)
        .into_iter()
        .filter(|(k, _)| is_secret_key(*k))
        .collect();
    v.sort();
    v
}

fn basic_key_bytes(img: &Image) -> Vec<u8> {
    (1..=dm32_codeplug::records::MAX_CHANNELS)
        .map(|n| img.bytes()[channel_offset(n).2 + 0x36])
        .collect()
}

#[test]
fn strip_then_restore_round_trips() {
    let src = source();
    let mut cp = stripped();
    assert!(
        secret_entries(&encode(&cp).unwrap()).is_empty(),
        "the stripped model still carries secrets"
    );
    let got = restore_secrets(&mut cp, &src).expect("restores");
    assert!(got.traffic_keys > 0, "no traffic keys restored");
    assert!(got.system_secrets > 0, "no system secrets restored");
    assert!(got.privacy_keys > 0, "no privacy keys restored");

    let want = encode(&decode(&src, Family::Fork)).unwrap();
    let have = encode(&cp).unwrap();
    assert!(
        secret_entries(&have) == secret_entries(&want),
        "the settings area's secrets differ from the source's"
    );
    assert!(
        basic_key_bytes(&have) == basic_key_bytes(&want),
        "a channel's Basic Privacy key differs from the source's"
    );
}

#[test]
fn restore_after_edit() {
    let src = source();
    let mut cp = stripped();
    let n = cp.channels()[0].channel.number();
    cp.edit_channel(n, |c| c.name = "Renamed".to_string())
        .expect("edits");
    restore_secrets(&mut cp, &src).expect("restores");
    assert_eq!(cp.channels()[0].channel.name, "Renamed");
    let want = encode(&decode(&src, Family::Fork)).unwrap();
    let have = encode(&cp).unwrap();
    assert!(secret_entries(&have) == secret_entries(&want));
    assert!(basic_key_bytes(&have) == basic_key_bytes(&want));
}

/// Restore changes nothing outside the secret locations: after an edit, the restored model encodes to exactly what
/// the source, decoded and given the same edit, encodes to.
#[test]
fn restore_changes_nothing_but_secrets() {
    let src = source();
    let edit = |cp: &mut Codeplug| {
        let n = cp.channels()[0].channel.number();
        cp.edit_channel(n, |c| c.name = "Renamed".to_string())
            .expect("edits");
    };
    let mut cp = stripped();
    edit(&mut cp);
    restore_secrets(&mut cp, &src).expect("restores");
    let mut want = decode(&src, Family::Fork);
    edit(&mut want);
    assert!(
        encode(&cp).unwrap().bytes() == encode(&want).unwrap().bytes(),
        "the restored model's image differs from the edited source's"
    );
}

#[test]
fn missing_match_is_mismatch() {
    let src = decode(&source(), Family::Fork);
    let k = src.keyring().keys()[0].clone();
    // an image whose keyring lacks that key
    let mut without = src.clone();
    without.remove_key(0).unwrap();
    let other = encode(&without).unwrap();

    // a stripped model that still names the key (shell, no bytes)
    let mut cp = stripped();
    cp.add_key(Key::new(k.alg(), k.id(), k.flags, "")).unwrap();
    let before = cp.clone();
    let err = restore_secrets(&mut cp, &other).expect_err("no match");
    let NotRestored::Mismatch(what) = err;
    assert!(
        what.contains(k.alg().token()) && what.contains(&k.id().to_string()),
        "the message names the key: {what}"
    );
    assert!(
        encode(&cp).unwrap().bytes() == encode(&before).unwrap().bytes()
            && cp.keyring().keys().len() == before.keyring().keys().len(),
        "the model changed on a failed restore"
    );
}
