//! The sealed model (stage 4, task 1): the tables and the records' numbers and references are reached only through
//! the safe API, keys refuse a bad slot at the setter, and `set_key_id` is the editor's key-ID change.
//!
//! That a direct write no longer compiles is proved by the `compile_fail` doc tests on `Codeplug`; these test what the
//! API does instead.
use dm32_codeplug::image::Image;
use dm32_codeplug::keyring::{KEY_MAX, Key, KeyAlg};
use dm32_codeplug::model::{Codeplug, EditError, Table, decode};
use dm32_codeplug::records::{Channel, Contact, Privacy, PrivacyKind, RxList, Zone};
use serde_json::Value;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");
const KEYID: &str = include_str!("../../../conformance/codeplug/keyid-cases.json");

fn corpus() -> Codeplug {
    decode(&Image::from_bytes(CORPUS))
}

fn fake_key(id: u16) -> Key {
    Key::new(KeyAlg::Dmr128, id, 0, &"5A".repeat(16))
}

// --- tables and numbers ---

#[test]
fn add_channel_numbers_it_and_hands_back_the_number() {
    let mut cp = corpus();
    let before = cp.channels().len();
    let mut c = Channel::new_js();
    c.name = "NEW".into();
    let n = cp.add_channel(c).unwrap();
    assert_eq!(cp.channels().len(), before + 1);
    // the corpus has channels 1..=16, 20..=30 and 200: the lowest free number is 17
    assert_eq!(n, 17);
    assert_eq!(cp.channel(n).unwrap().channel.name, "NEW");
    assert_eq!(cp.channel(n).unwrap().channel.number(), n);
}

#[test]
fn add_refuses_a_record_naming_a_record_that_is_not_there() {
    let mut cp = corpus();
    let mut l = RxList::new("L");
    l.name = "List".into();
    let n = cp.add_rx_list(l).unwrap();
    // members only through set_members, which checks each target
    let err = cp.set_members(n as u8, vec![1, 999]).unwrap_err();
    assert_eq!(
        err,
        EditError::NoRecord {
            table: Table::Contacts,
            number: 999
        }
    );
    assert!(cp.set_members(n as u8, vec![1]).is_ok());
    let list = cp
        .rx_lists()
        .iter()
        .find(|l| l.number() == n as u8)
        .unwrap();
    assert_eq!(list.members(), &[1]);
}

#[test]
fn a_channel_edit_cannot_move_its_number_or_references() {
    let mut cp = corpus();
    let other = cp.channel(2).unwrap().channel.clone();
    let contact = cp.channel(7).unwrap().channel.tx_contact();
    // replacing the whole record (the only way to reach a sealed field from outside) keeps them
    cp.edit_channel(7, |c| {
        *c = other.clone();
        c.name = "RENAMED".into();
    })
    .unwrap();
    let c = &cp.channel(7).unwrap().channel;
    assert_eq!(c.name, "RENAMED");
    assert_eq!(c.number(), 7);
    assert_eq!(c.tx_contact(), contact);
    assert_eq!(
        cp.channels()
            .iter()
            .filter(|e| e.channel.number() == 2)
            .count(),
        1
    );
}

#[test]
fn references_change_only_through_checked_setters() {
    let mut cp = corpus();
    assert_eq!(
        cp.set_contact(7, Some(999)).unwrap_err(),
        EditError::NoRecord {
            table: Table::Contacts,
            number: 999
        }
    );
    let c = cp.contacts()[0].number();
    cp.set_contact(7, Some(c)).unwrap();
    assert_eq!(cp.channel(7).unwrap().channel.tx_contact(), c);
    cp.set_contact(7, None).unwrap();
    assert_eq!(cp.channel(7).unwrap().channel.tx_contact(), 0);
    assert!(cp.set_rx_list(7, Some(77)).is_err());
    assert!(cp.set_aprs(7, Some(9)).is_err());
    // a zone's channels: every member must be a channel
    let mut z = Zone::new("Z");
    z.name = "Zone".into();
    let i = cp.add_zone(z).unwrap();
    assert!(cp.set_zone_channels(i, vec![1, 18]).is_err());
    cp.set_zone_channels(i, vec![1, 2]).unwrap();
    assert_eq!(cp.zones()[i].channels(), &[1, 2]);
}

#[test]
fn add_contact_and_the_encode_finds_it() {
    let mut cp = corpus();
    let mut c = Contact::new_js();
    c.name = "Added".into();
    c.id = 3100;
    let n = cp.add_contact(c).unwrap();
    let back = decode(&cp.encode_in_place().unwrap());
    assert!(
        back.contacts()
            .iter()
            .any(|c| c.number() == n && c.name == "Added")
    );
}

#[test]
fn a_full_table_refuses_an_add() {
    let mut cp = corpus();
    loop {
        let mut c = Channel::new_js();
        c.name = "PAD".into();
        match cp.add_channel(c) {
            Ok(_) => continue,
            Err(e) => {
                assert_eq!(
                    e,
                    EditError::NoFreeNumber {
                        table: Table::Channels
                    }
                );
                break;
            }
        }
    }
    assert_eq!(cp.channels().len(), Table::Channels.max() as usize);
}

// --- keys ---

#[test]
fn a_key_refuses_an_out_of_range_slot_at_the_setter() {
    assert!(fake_key(1).with_slot(KEY_MAX - 1).is_ok());
    assert!(matches!(
        fake_key(1).with_slot(KEY_MAX),
        Err(EditError::KeySlot { slot }) if slot == KEY_MAX
    ));
}

#[test]
fn the_keyring_refuses_a_slot_another_key_holds() {
    let mut cp = decode(&Image::from_bytes(MODES));
    let held = cp.keyring().keys()[0].slot().unwrap();
    let n = cp.keyring().keys().len();
    let err = cp
        .add_key(fake_key(40).with_slot(held).unwrap())
        .unwrap_err();
    assert_eq!(err, EditError::KeySlotTaken { slot: held });
    assert_eq!(cp.keyring().keys().len(), n);
    let i = cp.add_key(fake_key(41)).unwrap();
    assert_eq!(cp.keyring().keys()[i].slot(), None);
    assert_eq!(
        cp.set_key_slot(i, Some(held)).unwrap_err(),
        EditError::KeySlotTaken { slot: held }
    );
    assert!(matches!(
        cp.set_key_slot(i, Some(KEY_MAX)),
        Err(EditError::KeySlot { .. })
    ));
    cp.set_key_slot(i, Some(KEY_MAX - 1)).unwrap();
    assert_eq!(cp.keyring().keys()[i].slot(), Some(KEY_MAX - 1));
}

#[test]
fn a_key_edit_cannot_move_its_slot_or_id() {
    let mut cp = decode(&Image::from_bytes(MODES));
    let (slot, id) = (cp.keyring().keys()[0].slot(), cp.keyring().keys()[0].id());
    let other = fake_key(99).with_slot(KEY_MAX - 2).unwrap();
    cp.edit_key(0, |k| {
        *k = other.clone();
        k.flags = 1;
    })
    .unwrap();
    let k = &cp.keyring().keys()[0];
    assert_eq!((k.slot(), k.id(), k.flags), (slot, id, 1));
}

// --- set_key_id against the editor (keyid-cases.json, driven through editor/modesview.js keyringPart) ---

fn privacy_kind(token: &str) -> PrivacyKind {
    match token {
        "aes" => PrivacyKind::Aes,
        "aes128" => PrivacyKind::Aes128,
        "enhanced" => PrivacyKind::Enhanced,
        "basic" => PrivacyKind::Basic,
        t => panic!("privacy {t}"),
    }
}

#[test]
fn set_key_id_matches_the_editor() {
    let golden: Value = serde_json::from_str(KEYID).unwrap();
    let cases = golden["cases"].as_array().unwrap();
    assert!(cases.len() >= 10);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let mut cp = decode(&Image::from_bytes(MODES));
        for op in case["ops"].as_array().unwrap() {
            match op[0].as_str().unwrap() {
                "privacy" => {
                    let kind = privacy_kind(op[2].as_str().unwrap());
                    let key = op[3].as_u64().unwrap() as u8;
                    cp.edit_channel(op[1].as_u64().unwrap() as u16, |c| {
                        c.privacy = Some(Privacy { kind, key })
                    })
                    .unwrap();
                }
                "key" => {
                    let alg = KeyAlg::from_token(op[1].as_str().unwrap()).unwrap();
                    cp.add_key(Key::new(
                        alg,
                        op[2].as_u64().unwrap() as u16,
                        0,
                        op[3].as_str().unwrap(),
                    ))
                    .unwrap();
                }
                o => panic!("op {o}"),
            }
        }
        let alg = KeyAlg::from_token(case["key"]["alg"].as_str().unwrap()).unwrap();
        let old = case["key"]["id"].as_u64().unwrap() as u16;
        let typed = case["typed"].as_str().unwrap();
        let new = if matches!(alg, KeyAlg::P25 | KeyAlg::P25Des) {
            u16::from_str_radix(typed, 16).unwrap()
        } else {
            typed.parse().unwrap()
        };
        let r = cp.set_key_id(alg, old, new);
        match case["error"].as_str() {
            None => assert!(r.is_ok(), "{name}: {r:?}"),
            Some("editor.err.range") => {
                assert!(
                    matches!(r, Err(EditError::KeyIdRange { .. })),
                    "{name}: {r:?}"
                )
            }
            Some("editor.problem.key_duplicate") => {
                assert!(
                    matches!(r, Err(EditError::KeyIdTaken { .. })),
                    "{name}: {r:?}"
                )
            }
            Some(e) => panic!("{name}: error {e}"),
        }
        let ring: Vec<(String, u64)> = cp
            .keyring()
            .keys()
            .iter()
            .map(|k| (k.alg.token().to_string(), k.id() as u64))
            .collect();
        let want: Vec<(String, u64)> = case["keyring"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| {
                (
                    k["alg"].as_str().unwrap().to_string(),
                    k["id"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(ring, want, "{name}: keyring");
        // every channel's privacy (kind, and the key unless it is a Basic Privacy key: a secret)
        let privacy: Vec<(u64, u64, Option<u64>)> = cp
            .channels()
            .iter()
            .filter_map(|e| {
                let p = e.channel.privacy?;
                let key = (p.kind != PrivacyKind::Basic).then_some(p.key as u64);
                Some((e.channel.number() as u64, p.kind as u64, key))
            })
            .collect();
        let want: Vec<(u64, u64, Option<u64>)> = case["privacy"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                (
                    p[0].as_u64().unwrap(),
                    p[1].as_u64().unwrap(),
                    p[2].as_u64(),
                )
            })
            .collect();
        assert_eq!(privacy, want, "{name}: channels");
    }
}

#[test]
fn set_key_id_of_a_key_that_is_not_there() {
    let mut cp = decode(&Image::from_bytes(MODES));
    assert_eq!(
        cp.set_key_id(KeyAlg::Dmr, 200, 201).unwrap_err(),
        EditError::NoKey {
            alg: KeyAlg::Dmr,
            id: 200
        }
    );
}
