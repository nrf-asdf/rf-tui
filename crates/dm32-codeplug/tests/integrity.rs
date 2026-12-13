//! The integrity pass of `encode_checked` and the redacted-model refusal (stage 3b final review).
//!
//! These are Rust-only safety refusals: `validate()` stays at parity with the web app, and the pass never fires on a
//! model the web app could have produced. Every key here is FAKE; no test compares images or keys with `assert_eq!`.
use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::integrity::{IntegrityProblem, check};
use dm32_codeplug::keyring::{Key, KeyAlg, redacted};
use dm32_codeplug::model::{Codeplug, EncodeError, decode, encode};
use dm32_codeplug::raw::{self, Number};
use dm32_codeplug::records::Dangling;
use dm32_codeplug::validate::{EncodeRefused, ValidateOpts, encode_checked};

mod common;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

fn live(bytes: &[u8]) -> Codeplug {
    decode(&Image::from_bytes(bytes), Family::Fork)
}

fn opts() -> ValidateOpts {
    ValidateOpts::dm32_default()
}

// --- finding 1: a redacted model is never encoded ---

#[test]
fn every_encode_path_refuses_a_redacted_model() {
    for bytes in [CORPUS, MODES_CORPUS] {
        let cp = live(bytes);
        let mut red = redacted(&cp);
        assert_eq!(encode(&red).err(), Some(EncodeError::Redacted));
        assert_eq!(red.encode_in_place().err(), Some(EncodeError::Redacted));
        assert_eq!(red.assign_key_slots().err(), Some(EncodeError::Redacted));
        match encode_checked(&mut red, &opts()) {
            Err(EncodeRefused::Encode(EncodeError::Redacted)) => {}
            other => panic!(
                "encode_checked on a redacted model: {:?}",
                other.map(|_| ())
            ),
        }
        // a clone of a redacted model is still redacted
        assert_eq!(encode(&red.clone()).err(), Some(EncodeError::Redacted));
        // the live model still encodes
        let mut l = live(bytes);
        assert!(encode(&l).is_ok());
        assert!(encode_checked(&mut l, &opts()).is_ok());
    }
}

fn refused(cp: &mut Codeplug) -> Vec<IntegrityProblem> {
    match encode_checked(cp, &opts()) {
        Err(EncodeRefused::Integrity(p)) => p,
        Err(EncodeRefused::Problems(p)) => panic!("validate refused first: {p:?}"),
        other => panic!("expected an integrity refusal, got {:?}", other.map(|_| ())),
    }
}

fn has(p: &[IntegrityProblem], table: &str, field: &str) -> bool {
    p.iter().any(|x| x.table == table && x.field == field)
}

// --- finding 2: direct writes to the number and table fields (sealed since stage 4: only `raw`, a tests-only
// feature, can make them; the pass stays as the backstop) ---

#[test]
fn the_corpora_decode_to_models_the_pass_accepts() {
    for bytes in [CORPUS, MODES_CORPUS] {
        let mut cp = live(bytes);
        common::assert_integrity_silent(&cp, "decoded corpus");
        assert!(encode_checked(&mut cp, &opts()).is_ok());
    }
}

/// The reviewer's probe: channel 1's number written directly; zone 0 still pointed at 1.
#[test]
fn a_direct_channel_number_write_is_refused() {
    let mut cp = live(CORPUS);
    assert!(cp.zones().iter().any(|z| z.channels().contains(&1)));
    let i = cp
        .channels()
        .iter()
        .position(|e| e.channel.number() == 1)
        .unwrap();
    raw::tables(&mut cp).channels[i].set_number(1000);
    let p = refused(&mut cp);
    assert!(has(&p, "zones", "channels"), "{p:?}");
    // the safe API moves the references with the record
    let mut ok = live(CORPUS);
    ok.renumber(dm32_codeplug::model::Table::Channels, 1, 1000)
        .unwrap();
    assert!(encode_checked(&mut ok, &opts()).is_ok());
}

#[test]
fn a_direct_remove_of_a_referenced_record_is_refused() {
    // a channel a zone lists
    let mut cp = live(CORPUS);
    let n = cp
        .zones()
        .iter()
        .find_map(|z| z.channels().first().copied())
        .unwrap();
    raw::tables(&mut cp)
        .channels
        .retain(|e| e.channel.number() != n);
    assert!(has(&refused(&mut cp), "zones", "channels"));
    // a contact a channel or a list uses
    let mut cp = live(CORPUS);
    let n = cp
        .channels()
        .iter()
        .map(|e| e.channel.tx_contact())
        .find(|&c| c != 0)
        .unwrap();
    raw::tables(&mut cp).contacts.retain(|c| c.number() != n);
    assert!(has(&refused(&mut cp), "channels", "contact"));
    // an rx list and an APRS configuration a channel uses
    let mut cp = live(CORPUS);
    let n = cp
        .channels()
        .iter()
        .map(|e| e.channel.rx_list())
        .find(|&c| c != 0)
        .unwrap();
    raw::tables(&mut cp).rx_lists.retain(|l| l.number() != n);
    assert!(has(&refused(&mut cp), "channels", "rx_list"));
    let mut cp = live(CORPUS);
    let n = cp
        .channels()
        .iter()
        .map(|e| e.channel.aprs())
        .find(|&c| c != 0)
        .unwrap();
    raw::tables(&mut cp).aprs.retain(|a| a.number() != n);
    assert!(has(&refused(&mut cp), "channels", "aprs"));
    // a system a channel is on
    let mut cp = live(MODES_CORPUS);
    let n = cp.channels().iter().find_map(|e| e.system()).unwrap();
    raw::tables(&mut cp).systems.retain(|s| s.number() != n);
    assert!(has(&refused(&mut cp), "channels", "system"));
    // the safe removals are accepted
    let mut cp = live(CORPUS);
    let n = cp
        .zones()
        .iter()
        .find_map(|z| z.channels().first().copied())
        .unwrap();
    cp.remove_channel(n).unwrap();
    assert!(encode_checked(&mut cp, &opts()).is_ok());
}

#[test]
fn a_number_two_records_share_is_refused() {
    let mut cp = live(CORPUS);
    let n = cp.channels()[0].channel.number();
    raw::tables(&mut cp).channels[1].set_number(n);
    let p = refused(&mut cp);
    assert!(
        p.iter()
            .any(|x| x.table == "channels" && x.field == "number" && x.number == n as u32)
    );
}

#[test]
fn a_provisional_or_blank_number_is_not_a_problem() {
    // `unnumber` and a record with no number yet are numbered by the encode that follows
    let mut cp = live(CORPUS);
    cp.unnumber(dm32_codeplug::model::Table::Channels, 2)
        .unwrap();
    assert!(check(&cp).is_empty());
    assert!(encode_checked(&mut cp, &opts()).is_ok());
}

#[test]
fn a_number_as_read_is_not_a_problem_and_findings_name_table_record_and_field() {
    let mut cp = live(CORPUS);
    let i = cp
        .channels()
        .iter()
        .position(|e| e.channel.tx_contact() != 0)
        .unwrap();
    // a reference to no record, unmarked: refused, and the problem names where
    {
        let c = &mut raw::tables(&mut cp).channels[i].channel;
        let (rx, aprs) = (c.rx_list(), c.aprs());
        raw::set_refs(c, 999, rx, aprs);
    }
    let n = cp.channels()[i].channel.number() as u32;
    let p = check(&cp);
    assert!(
        p.iter()
            .any(|x| x.table == "channels" && x.number == n && x.field == "contact"),
        "{p:?}"
    );
    assert!(p[0].to_string().contains("contact"));
    // the same reference marked as a number as read is the web app's own state
    {
        let c = &mut raw::tables(&mut cp).channels[i].channel;
        let d = Dangling {
            contact: true,
            ..c.dangling()
        };
        raw::set_dangling(c, d);
    }
    assert!(check(&cp).is_empty());
}

// --- finding 4: key slots ---

fn fake_key(id: u16) -> Key {
    Key::new(KeyAlg::Dmr128, id, 0, "A55AA55AA55AA55AA55AA55AA55AA55A")
}

#[test]
fn a_key_slot_out_of_range_or_shared_is_refused() {
    let mut cp = live(CORPUS);
    // the setter refuses this slot; only a direct write (raw, tests only) makes it
    assert!(fake_key(1).with_slot(0x400).is_err());
    let keys = raw::tables(&mut cp).keys;
    keys.clear();
    let mut k = fake_key(1);
    raw::set_key_slot(&mut k, Some(0x400));
    keys.push(k);
    let p = refused(&mut cp);
    assert!(has(&p, "keyring", "slot"));

    let mut cp = live(CORPUS);
    let keys = raw::tables(&mut cp).keys;
    keys.clear();
    keys.push(fake_key(1).with_slot(5).unwrap());
    keys.push(fake_key(2).with_slot(5).unwrap());
    let p = refused(&mut cp);
    assert!(has(&p, "keyring", "slot"));

    // distinct in-range explicit slots, and slotless keys, are fine
    let mut cp = live(CORPUS);
    while !cp.keyring().keys().is_empty() {
        cp.remove_key(0).unwrap();
    }
    cp.add_key(fake_key(1).with_slot(5).unwrap()).unwrap();
    cp.add_key(fake_key(2).with_slot(0x3FF).unwrap()).unwrap();
    cp.add_key(fake_key(3)).unwrap();
    cp.add_key(fake_key(4)).unwrap();
    assert!(encode_checked(&mut cp, &opts()).is_ok());
}
