//! Systems, their entries and secrets, orphan entries and the kinds' radio-wide settings, held to the modes corpus
//! the web app's own model built (conformance/modes-corpus.mjs, via conformance/regen.sh): decode to the same JSON,
//! encode back to the same bytes, and each scripted edit to the same byte patch. Never edit a golden.
//!
//! The corpus holds FAKE secrets. Nothing here prints one: comparisons that could involve key bytes use `assert!`.
use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::keyring::{Key, KeyAlg};
use dm32_codeplug::kv::get_value;
use dm32_codeplug::model::{Codeplug, Table, decode, encode};
use dm32_codeplug::modes::{EntryFields, Secret, SysFields};
use dm32_codeplug::raw::{self, Number};
use dm32_codeplug::systems::{Entry, FallbackRef, SecretSlot, System, identity_key};
use dm32_codeplug::tags::Kind;
use serde_json::Value;
use sha2::{Digest, Sha256};

mod common;
use common::canon;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");
const CORPUS_JSON: &str = include_str!("../../../conformance/codeplug/modes-corpus.json");
const EDITS: &str = include_str!("../../../conformance/codeplug/modes-edits.json");

/// The fake keys modes-corpus.mjs writes (FAKE_KEY_1, FAKE_KEY_2, FAKE_RAW_SECRET).
const KEY_1: [u8; 16] = [
    0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A, 0xA5, 0x5A,
];
const RAW_SECRET: [u8; 8] = [0xA5, 0x5A, 0xC3, 0x3C, 0xA5, 0x5A, 0xC3, 0x3C];

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn corpus() -> Image {
    assert_eq!(CORPUS.len(), 0x120000);
    Image::from_bytes(CORPUS)
}

fn runs(a: &Image, b: &Image) -> Vec<(usize, String)> {
    let (a, b) = (a.bytes(), b.bytes());
    assert_eq!(a.len(), b.len());
    let mut out = Vec::new();
    let mut i = 0;
    while i < a.len() {
        if a[i] == b[i] {
            i += 1;
            continue;
        }
        let j = (i..a.len()).find(|&j| a[j] == b[j]).unwrap_or(a.len());
        out.push((i, hex(&b[i..j])));
        i = j;
    }
    out
}

/// Edit system `n` through the safe API.
fn sys<R>(cp: &mut Codeplug, n: u8, f: impl FnOnce(&mut System) -> R) -> R {
    cp.edit_system(n, f).unwrap()
}

/// The index of the first key of `alg`.
fn key_of(cp: &Codeplug, alg: KeyAlg) -> usize {
    cp.keyring()
        .keys()
        .iter()
        .position(|k| k.alg() == alg)
        .unwrap()
}

/// Every key of `alg` removed (JS `m.keyring.filter`).
fn remove_keys(cp: &mut Codeplug, alg: KeyAlg) {
    while let Some(i) = cp.keyring().keys().iter().position(|k| k.alg() == alg) {
        cp.remove_key(i).unwrap();
    }
}

#[test]
fn modes_corpus_is_the_pinned_image() {
    let golden: Value = serde_json::from_str(CORPUS_JSON).unwrap();
    assert_eq!(
        hex(&Sha256::digest(CORPUS)),
        golden["corpus_sha256"].as_str().unwrap()
    );
}

#[test]
fn decode_matches_js_json() {
    let golden: Value = serde_json::from_str(CORPUS_JSON).unwrap();
    let ours = canon(serde_json::to_value(decode(&corpus(), Family::Fork)).unwrap());
    let want = canon(golden["codeplug"].clone());
    // no key bytes in this corpus' JSON on either side, so a diff may be shown
    assert_eq!(ours["systems"], want["systems"]);
    assert_eq!(ours["orphan_entries"], want["orphan_entries"]);
    assert_eq!(ours["kind_settings"], want["kind_settings"]);
    assert_eq!(ours, want);
}

#[test]
fn roundtrip_byte_identical() {
    let img = corpus();
    let out = encode(&decode(&img, Family::Fork)).unwrap();
    assert!(out == img, "encode(decode(modes corpus)) differs");
}

#[test]
fn decoded_shape() {
    let cp = decode(&corpus(), Family::Fork);
    let nums: Vec<u8> = cp.systems().iter().map(|s| s.number()).collect();
    assert_eq!(nums, [1, 2, 3, 5]);
    let s1 = &cp.systems()[0];
    assert!(s1.tx() && s1.needs_key());
    assert_eq!(s1.fallback(), Some(FallbackRef::Channel(1)));
    assert_eq!(cp.systems()[1].fallback(), Some(FallbackRef::Number(77)));
    assert!(matches!(
        s1.fields,
        Some(SysFields::T3 { color_code: 3, .. })
    ));
    assert_eq!(s1.entries.len(), 3);
    assert_eq!(
        s1.entries[1].fields,
        Some(EntryFields::T3Channel { cc: Some(5) })
    );
    let unk = &cp.systems()[3];
    assert_eq!((unk.type_id, unk.fields.is_none()), (0x42, true));
    assert_eq!(unk.entries.len(), 1);
    assert_eq!(unk.entries[0].fields, None);
    assert_eq!(cp.orphan_entries().len(), 2);
    assert_eq!(cp.kind_settings.nxdn.unit_id, 4321);
    assert_eq!(cp.kind_settings.m17.src, "ZL0MDS");
}

#[test]
fn secrets_are_held_but_never_shown() {
    let cp = decode(&corpus(), Family::Fork);
    let has: Vec<(u8, bool)> = cp
        .systems()
        .iter()
        .map(|s| (s.number(), s.has_secret()))
        .collect();
    assert_eq!(has, [(1, true), (2, true), (3, false), (5, true)]);
    let secret = |n: u8| {
        cp.systems()
            .iter()
            .find(|s| s.number() == n)
            .unwrap()
            .secret()
    };
    match secret(1) {
        SecretSlot::Decoded(k) => {
            assert!(k.expose_key() == &KEY_1);
            assert_eq!(k.psn(), 0x123456);
        }
        _ => panic!("system 1 has a T3 key"),
    }
    match secret(5) {
        SecretSlot::Raw(r) => assert!(r.expose() == RAW_SECRET),
        _ => panic!("system 5's secret is raw"),
    }
    // the golden itself: the decoded model, redacted
    assert!(!CORPUS_JSON.to_lowercase().contains("a55aa55a"));
    assert!(!CORPUS_JSON.to_lowercase().contains("5aa55aa5"));
    let shown = [
        serde_json::to_string(&cp).unwrap(),
        format!("{cp:?}"),
        format!("{:?}", cp.systems()),
        format!("{:?}", secret(1)),
        format!("{:?}", secret(5)),
    ];
    let patterns = ["a55aa55a", "5aa55aa5", "a55ac33c", "165, 90", "90, 165"];
    for (i, text) in shown.iter().enumerate() {
        let low = text.to_lowercase().replace(['[', ']', ' '], "");
        let low_spaced = text.to_lowercase();
        let leaked = patterns
            .iter()
            .any(|p| low.contains(p) || low_spaced.contains(p));
        assert!(!leaked, "output {i} carries secret bytes");
    }
}

#[test]
fn identity_key_matches_js() {
    // channelmodes.js identityKey of each system, from modes-corpus.mjs
    let golden: Value = serde_json::from_str(CORPUS_JSON).unwrap();
    let want = golden["identity_keys"].as_array().unwrap();
    let cp = decode(&corpus(), Family::Fork);
    assert_eq!(want.len(), cp.systems().len());
    for (s, w) in cp.systems().iter().zip(want) {
        assert_eq!(u64::from(s.number()), w["number"].as_u64().unwrap());
        assert_eq!(
            identity_key(s).as_deref(),
            w["key"].as_str(),
            "system {}",
            s.number()
        );
    }
    assert!(want.iter().any(|w| w["key"].is_null()));
    let mut twin = cp.systems()[0].clone();
    twin.name = "Other".into();
    assert_eq!(identity_key(&twin), identity_key(&cp.systems()[0]));
}

fn apply(cp: &mut Codeplug, op: &Value) {
    let n = || op["number"].as_u64().unwrap() as u8;
    let idx = || op["index"].as_u64().unwrap() as usize;
    match op["type"].as_str().unwrap() {
        "none" => {}
        // the JS case filters the array (its channels keep their link): a direct write, `raw` (tests only)
        "delete_system" => {
            let n = n();
            raw::tables(cp).systems.retain(|s| s.number() != n);
        }
        "rename_system" => sys(cp, n(), |s| s.name = op["name"].as_str().unwrap().into()),
        "set_entry_rx_hz" => {
            let hz = op["hz"].as_u64().unwrap() as u32;
            sys(cp, n(), |s| {
                s.entries[idx()].freq.as_mut().unwrap().rx_hz = hz
            });
        }
        "set_p25_plan_spacing" => {
            let hz = op["hz"].as_u64().unwrap() as u32;
            sys(cp, n(), |s| match &mut s.entries[idx()].fields {
                Some(EntryFields::P25Plan { spacing_hz, .. }) => *spacing_hz = hz,
                _ => panic!("not a plan row"),
            });
        }
        "add_p25_site" => sys(cp, n(), |s| {
            s.entries.push(Entry {
                cls: 1,
                group: op["group"].as_u64().unwrap() as u8,
                control: false,
                flags: 0,
                freq: None,
                fields: Some(EntryFields::P25Site {
                    rfss: Some(op["rfss"].as_u64().unwrap() as u8),
                    site: Some(op["site"].as_u64().unwrap() as u8),
                }),
                raw: None,
            })
        }),
        "set_t3_color_code_and_site" => sys(cp, n(), |s| match &mut s.fields {
            Some(SysFields::T3 {
                color_code, sites, ..
            }) => {
                *color_code = op["color_code"].as_u64().unwrap() as u8;
                sites.push(op["site"].as_u64().unwrap() as u16);
            }
            _ => panic!("not T3"),
        }),
        "set_t3_net" => sys(cp, n(), |s| match &mut s.fields {
            Some(SysFields::T3 { net, .. }) => *net = op["net"].as_u64().unwrap() as u16,
            _ => panic!("not T3"),
        }),
        "set_system_header" => sys(cp, n(), |s| {
            s.set_tx(op["tx"].as_bool().unwrap());
            s.own_id = op["own_id"].as_u64().unwrap() as u32;
            s.sharing = op["sharing"].as_u64().unwrap() as u8;
        }),
        "set_secret_psn" => sys(cp, n(), |s| {
            let key = match s.secret() {
                SecretSlot::Decoded(k) => *k.expose_key(),
                _ => panic!("no T3 key"),
            };
            let psn = op["psn"].as_u64().unwrap() as u32;
            s.set_secret(SecretSlot::Decoded(Secret::new(key, psn).unwrap()));
        }),
        "clear_secret" => sys(cp, n(), |s| s.clear_secret()),
        // JS replaces the array element at a number: direct writes, `raw` (tests only)
        "replace_system" => {
            let n = n();
            let t = raw::tables(cp);
            t.systems.retain(|s| s.number() != n);
            let s = System::new(1, op["name"].as_str().unwrap(), Family::Fork).unwrap();
            t.systems.push(raw::numbered(s, n.into()));
        }
        "add_t3_system" => {
            let s = System::new(1, op["name"].as_str().unwrap(), Family::Fork).unwrap();
            raw::tables(cp).systems.push(raw::numbered(s, n().into()));
        }
        "renumber_system" => {
            // plain mutation: the secret is the system's and goes with it (JS sets `.number`; `raw`, tests only)
            let to = op["to"].as_u64().unwrap() as u16;
            let n = n();
            let t = raw::tables(cp);
            t.systems
                .iter_mut()
                .find(|s| s.number() == n)
                .unwrap()
                .set_number(to);
        }
        "clear_orphans" => raw::orphan_entries_mut(cp).clear(),
        "renumber" => {
            let (from, to) = (
                op["number"].as_u64().unwrap() as u16,
                op["to"].as_u64().unwrap() as u16,
            );
            cp.renumber(table(op), from, to).unwrap();
        }
        "remove" => {
            let n = op["number"].as_u64().unwrap() as u16;
            match table(op) {
                Table::Channels => cp.remove_channel(n),
                Table::Contacts => cp.remove_contact(n),
                Table::RxLists => cp.remove_rx_list(n as u8),
                Table::Systems => cp.remove_system(n as u8),
                Table::Aprs => cp.remove_aprs(n as u8),
                Table::Dtmf => cp.remove_dtmf(n as u8),
            }
            .unwrap();
        }
        "set_kind" => {
            let n = op["number"].as_u64().unwrap() as u16;
            let kind = match op["kind"].as_u64().unwrap() as u8 {
                0 => None,
                k => Some(Kind::from_id(k, Family::Fork)),
            };
            cp.set_kind(n, kind).unwrap();
        }
        "set_kind_settings" => {
            cp.kind_settings.nxdn.unit_id = op["nxdn_unit_id"].as_u64().unwrap() as u16;
            cp.kind_settings.p25.unit_id = op["p25_unit_id"].as_u64().unwrap() as u32;
            cp.kind_settings.m17.src = op["m17_src"].as_str().unwrap().into();
        }
        // the keyring: key bytes are FAKE fills ("7AA7" repeated to the algorithm's length) or an explicit bad hex
        "set_key" => {
            let alg = alg_of(op, "alg");
            let i = key_of(cp, alg);
            let to = op.get("to_alg").map_or(alg, |_| alg_of(op, "to_alg"));
            raw::set_key_alg(&mut raw::tables(cp).keys[i], to);
            cp.edit_key(i, |k| {
                k.flags = op["flags"].as_u64().unwrap() as u8;
                k.set_hex(&key_hex(op, to));
            })
            .unwrap();
            // JS sets `k.id` on the object: no channel follows (set_key_id would move them; `raw`, tests only)
            raw::set_key_id(
                &mut raw::tables(cp).keys[i],
                op["id"].as_u64().unwrap() as u16,
            );
        }
        "delete_key" => remove_keys(cp, alg_of(op, "alg")),
        "clear_keyring" => {
            while !cp.keyring().keys().is_empty() {
                cp.remove_key(0).unwrap();
            }
        }
        "add_key" => {
            let alg = alg_of(op, "alg");
            let k = Key::new(
                alg,
                op["id"].as_u64().unwrap() as u16,
                op["flags"].as_u64().unwrap() as u8,
                &key_hex(op, alg),
            );
            cp.add_key(k).unwrap();
        }
        "delete_and_add_key" => {
            remove_keys(cp, alg_of(op, "delete_alg"));
            let alg = alg_of(op, "alg");
            let k = Key::new(
                alg,
                op["id"].as_u64().unwrap() as u16,
                op["flags"].as_u64().unwrap() as u8,
                &key_hex(op, alg),
            );
            cp.add_key(k).unwrap();
        }
        "add_slot_quirk_keys" => {
            let first = Key::new(
                KeyAlg::Dmr,
                op["first_id"].as_u64().unwrap() as u16,
                0,
                &key_hex(op, KeyAlg::Dmr),
            );
            let second = Key::new(
                KeyAlg::Dmr,
                op["second_id"].as_u64().unwrap() as u16,
                0,
                &key_hex(op, KeyAlg::Dmr),
            )
            .with_slot(op["slot"].as_u64().unwrap() as u16)
            .unwrap();
            cp.add_key(first).unwrap();
            cp.add_key(second).unwrap();
        }
        "clear_slot" => {
            let i = key_of(cp, alg_of(op, "alg"));
            cp.set_key_slot(i, None).unwrap();
        }
        "set_slot" => {
            let i = key_of(cp, alg_of(op, "alg"));
            cp.set_key_slot(i, Some(op["slot"].as_u64().unwrap() as u16))
                .unwrap();
        }
        "set_key_hex" => {
            let i = key_of(cp, alg_of(op, "alg"));
            cp.edit_key(i, |k| k.set_hex(op["hex"].as_str().unwrap()))
                .unwrap();
        }
        "set_dmr_privacy_key" => {
            let key = op["key"].as_u64().unwrap() as u8;
            cp.edit_channel(n().into(), |c| c.privacy.as_mut().unwrap().key = key)
                .unwrap();
        }
        other => panic!("unknown op {other}"),
    }
}

fn alg_of(op: &Value, field: &str) -> KeyAlg {
    KeyAlg::from_token(op[field].as_str().unwrap()).unwrap()
}

fn table(op: &Value) -> Table {
    match op["table"].as_str().unwrap() {
        "channels" => Table::Channels,
        "contacts" => Table::Contacts,
        "systems" => Table::Systems,
        t => panic!("table {t}"),
    }
}

/// The explicit `hex` of an op, else its `key_fill` repeated to the algorithm's key length.
fn key_hex(op: &Value, alg: KeyAlg) -> String {
    match op.get("hex").and_then(Value::as_str) {
        Some(h) => h.to_string(),
        None => op["key_fill"]
            .as_str()
            .unwrap()
            .repeat(alg.key_len() * 2)
            .chars()
            .take(alg.key_len() * 2)
            .collect(),
    }
}

/// The edits where a T3 system's own records (0x0800 + n, 0x0900 + n) move with it, or a new system at a removed one's
/// number has none. These goldens come from the fork web app ([web_app] in UPSTREAM.lock, via conformance/regen.sh),
/// which leaves them at the number they were read at. rf-tui moves them, as upstream RadioFoundry's editor does since
/// aa447f57 (PR #1998); upstream's oracle has no T3 renumber case, so that half is not pinned by a golden.
const OWNED_RECORDS_MOVE: [&str; 3] = [
    "delete T3 system 2 and add a fresh T3 system 2",
    "renumber T3 system 2 to 4",
    "renumber T3 system 1 to 6",
];

/// One of those edits: every byte as JS writes it (`want`, patches on `img`) but the T3 records, and those at each T3
/// system's number are the ones it was read with (a system matched by name; a new one has none), none where no system
/// is now, and as stored where another type's system is.
fn matches_js_but_for_owned_records(
    img: &Image,
    cp: &Codeplug,
    out: &Image,
    want: &[(usize, String)],
) {
    use dm32_codeplug::kv::{KV_ADDR, KV_SIZE, dedupe};
    let mut js = img.bytes().to_vec();
    for (at, h) in want {
        for (i, b) in (0..h.len() / 2)
            .map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap())
            .enumerate()
        {
            js[at + i] = b;
        }
    }
    let js = Image::from_bytes(&js);
    let (o, j) = (out.bytes(), js.bytes());
    assert_eq!(&o[..KV_ADDR], &j[..KV_ADDR]);
    assert_eq!(&o[KV_ADDR + KV_SIZE..], &j[KV_ADDR + KV_SIZE..]);
    let owned = |k: u16| (0x0800..0x0A00).contains(&k);
    let area = |i: &Image| dedupe(&decode(i, Family::Fork).kv().entries);
    let (got, js_area, read) = (area(out), area(&js), area(img));
    let mut a: Vec<_> = got.iter().filter(|(k, _)| !owned(*k)).collect();
    let mut b: Vec<_> = js_area.iter().filter(|(k, _)| !owned(*k)).collect();
    a.sort();
    b.sort();
    assert!(a == b, "the settings area but the T3 records is JS's");
    let before = decode(img, Family::Fork);
    for i in 0..255u16 {
        let now = cp.systems().iter().find(|s| u16::from(s.number()) == i + 1);
        for base in [0x0800, 0x0900] {
            let want = match now {
                None => None,
                Some(s) if s.type_id == 1 => before
                    .systems()
                    .iter()
                    .find(|b| b.name == s.name)
                    .and_then(|b| get_value(&read, base + u16::from(b.number()) - 1)),
                Some(_) => get_value(&read, base + i),
            };
            assert_eq!(get_value(&got, base + i), want, "record {:#06x}", base + i);
        }
    }
}

#[test]
fn edits_match_js_patches() {
    let golden: Value = serde_json::from_str(EDITS).unwrap();
    let edits = golden["edits"].as_array().unwrap();
    assert_eq!(edits.len(), 42);
    let mut failed = Vec::new();
    for e in edits {
        let img = corpus();
        let mut cp = decode(&img, Family::Fork);
        apply(&mut cp, &e["op"]);
        common::assert_integrity_silent(&cp, e["name"].as_str().unwrap());
        let out = encode(&cp).unwrap();
        let want: Vec<(usize, String)> = e["expect_patch"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r[0].as_u64().unwrap() as usize,
                    r[1].as_str().unwrap().to_string(),
                )
            })
            .collect();
        if OWNED_RECORDS_MOVE
            .iter()
            .any(|n| e["name"].as_str().unwrap().starts_with(n))
        {
            matches_js_but_for_owned_records(&img, &cp, &out, &want);
            continue;
        }
        // the patches can span the (fake) secret records: report offsets only
        let got = runs(&img, &out);
        if got != want {
            let first = got
                .iter()
                .zip(&want)
                .position(|(a, b)| a != b)
                .unwrap_or(got.len().min(want.len()));
            failed.push(format!(
                "{} (got {} runs, want {}; first differing run #{first} at {:#x})",
                e["name"].as_str().unwrap(),
                got.len(),
                want.len(),
                want.get(first).or(got.get(first)).map_or(0, |r| r.0)
            ));
        }
    }
    assert!(failed.is_empty(), "edits differ: {failed:#?}");
}

#[test]
fn a_none_settings_record_is_deleted_and_an_unchanged_one_kept() {
    let img = corpus();
    let mut cp = decode(&img, Family::Fork);
    cp.kind_settings.ysf.src.clear();
    cp.kind_settings.ysf.down.clear();
    cp.kind_settings.ysf.up.clear();
    let out = decode(&encode(&cp).unwrap(), Family::Fork);
    assert!(dm32_codeplug::kv::get_value(&out.kv().entries, 0x0A06).is_none());
    assert!(dm32_codeplug::kv::get_value(&out.kv().entries, 0x0A07).is_some());
}

#[test]
fn a_new_system_gets_the_lowest_free_number_and_its_entries() {
    let img = corpus();
    let mut cp = decode(&img, Family::Fork);
    let mut s = System::new(3, "New P25", Family::Fork).unwrap();
    s.entries.push(Entry {
        cls: 1,
        group: 0,
        control: false,
        flags: 0,
        freq: None,
        fields: Some(EntryFields::P25Site {
            rfss: None,
            site: None,
        }),
        raw: None,
    });
    assert_eq!(cp.add_system(s).unwrap(), 4);
    let back = decode(&encode(&cp).unwrap(), Family::Fork);
    let s = back.systems().iter().find(|s| s.name == "New P25").unwrap();
    assert_eq!(s.number(), 4);
    assert!(!s.tx());
    assert_eq!(s.entries.len(), 1);
    assert_eq!(
        s.entries[0].fields,
        Some(EntryFields::P25Site {
            rfss: None,
            site: None
        })
    );
}

#[test]
fn only_the_tx_and_needs_key_bits_are_written_from_the_model() {
    // JS models a system's flags as `tx` and `needsKey`; every other bit is the stored record's
    let img = corpus();
    let mut cp = decode(&img, Family::Fork);
    assert_eq!(sys(&mut cp, 2, |s| s.flags), 0x42);
    sys(&mut cp, 1, |s| s.flags |= 0x40);
    let mut s = System::new(1, "Fresh", Family::Fork).unwrap();
    s.flags = 0xF0 | 0x01;
    cp.add_system(s).unwrap();
    let back = decode(&encode(&cp).unwrap(), Family::Fork);
    let flags = |n: u8| {
        back.systems()
            .iter()
            .find(|s| s.number() == n)
            .unwrap()
            .flags
    };
    assert_eq!(flags(1), 0x03);
    assert_eq!(flags(2), 0x42);
    assert_eq!(flags(4), 0x01);
}

/// A key in the encoded settings area (the image's own sector).
fn area_value(img: &Image, key: u16) -> Option<Vec<u8>> {
    let cp = decode(img, Family::Fork);
    get_value(&cp.kv().entries, key).map(<[u8]>::to_vec)
}

#[test]
fn a_fresh_system_at_a_deleted_systems_number_has_no_secret() {
    let img = corpus();
    assert!(area_value(&img, 0x0301).is_some());
    let mut cp = decode(&img, Family::Fork);
    cp.remove_system(2).unwrap();
    let s = System::new(1, "T3 Fresh", Family::Fork).unwrap();
    assert!(!s.has_secret());
    assert_eq!(cp.add_system(s).unwrap(), 2);
    let out = encode(&cp).unwrap();
    assert!(area_value(&out, 0x0101).is_some());
    assert!(area_value(&out, 0x0301).is_none());
    let back = decode(&out, Family::Fork);
    assert!(
        !back
            .systems()
            .iter()
            .find(|s| s.number() == 2)
            .unwrap()
            .has_secret()
    );
}

#[test]
fn a_renumbered_system_takes_its_secret_and_leaves_its_own_records() {
    let img = corpus();
    let was = area_value(&img, 0x0301).unwrap();
    assert!(area_value(&img, 0x0801).is_some() && area_value(&img, 0x0901).is_some());
    let mut cp = decode(&img, Family::Fork);
    cp.renumber(Table::Systems, 2, 4).unwrap();
    let out = encode(&cp).unwrap();
    // compared without printing: the record holds a (fake) key
    assert!(
        area_value(&out, 0x0303) == Some(was),
        "secret moved to 0x0303"
    );
    assert!(area_value(&out, 0x0301).is_none());
    assert!(area_value(&out, 0x0801).is_none() && area_value(&out, 0x0901).is_none());
    assert!(area_value(&out, 0x0101).is_none() && area_value(&out, 0x0103).is_some());
}

/// A T3 system's own records (0x0800 + n, the short data poll setting, and 0x0900 + n, the supplementary data) are
/// keyed by its number, as the firmware reads them (dmr-trunking-codeplug.md 5): `corpus` plus T3 systems at 4 and 6,
/// each with both records, read back.
fn with_t3_records() -> Codeplug {
    let mut cp = decode(&corpus(), Family::Fork);
    for name in ["T3 A", "T3 B"] {
        cp.add_system(System::new(1, name, Family::Fork).unwrap())
            .unwrap();
    }
    use dm32_codeplug::kv::{KV_ADDR, KV_SIZE, encode_area, parse_area};
    let img = encode(&cp).unwrap();
    let mut bytes = img.bytes().to_vec();
    let stored: [u8; KV_SIZE] = bytes[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap();
    let mut area = parse_area(&stored);
    for (name, tag) in [("T3 A", 0xA0), ("T3 B", 0xB0)] {
        let i = u16::from(number_of(&cp, name)) - 1;
        area.entries.push((0x0800 + i, vec![tag, 1]));
        area.entries.push((0x0900 + i, vec![tag | 1]));
    }
    bytes[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&encode_area(&area, &stored).unwrap());
    decode(&Image::from_bytes(&bytes), Family::Fork)
}

fn t3_records(cp: &Codeplug, number: u8) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let back = decode(&encode(cp).unwrap(), Family::Fork);
    let i = u16::from(number) - 1;
    let at = |k| get_value(&back.kv().entries, k).map(<[u8]>::to_vec);
    (at(0x0800 + i), at(0x0900 + i))
}

fn number_of(cp: &Codeplug, name: &str) -> u8 {
    cp.systems()
        .iter()
        .find(|s| s.name == name)
        .unwrap()
        .number()
}

#[test]
fn a_renumbered_t3_system_keeps_its_own_records() {
    let mut cp = with_t3_records();
    let a = number_of(&cp, "T3 A");
    assert_eq!(t3_records(&cp, a), (Some(vec![0xA0, 1]), Some(vec![0xA1])));
    cp.renumber(Table::Systems, a.into(), 9).unwrap();
    assert_eq!(t3_records(&cp, 9), (Some(vec![0xA0, 1]), Some(vec![0xA1])));
    // nothing is left at the number it had
    assert_eq!(t3_records(&cp, a), (None, None));
}

#[test]
fn swapping_two_t3_systems_numbers_swaps_their_own_records() {
    let mut cp = with_t3_records();
    let (a, b) = (number_of(&cp, "T3 A"), number_of(&cp, "T3 B"));
    cp.renumber(Table::Systems, a.into(), 9).unwrap();
    cp.renumber(Table::Systems, b.into(), a.into()).unwrap();
    cp.renumber(Table::Systems, 9, b.into()).unwrap();
    assert_eq!(number_of(&cp, "T3 A"), b);
    assert_eq!(t3_records(&cp, b), (Some(vec![0xA0, 1]), Some(vec![0xA1])));
    assert_eq!(t3_records(&cp, a), (Some(vec![0xB0, 1]), Some(vec![0xB1])));
}

#[test]
fn a_new_system_at_a_removed_t3_systems_number_has_none_of_its_records() {
    let mut cp = with_t3_records();
    let a = number_of(&cp, "T3 A");
    cp.remove_system(a).unwrap();
    assert_eq!(
        cp.add_system(System::new(1, "T3 New", Family::Fork).unwrap())
            .unwrap(),
        u16::from(a)
    );
    assert_eq!(t3_records(&cp, a), (None, None));
    // the other system's records stay where they are
    let b = number_of(&cp, "T3 B");
    assert_eq!(t3_records(&cp, b), (Some(vec![0xB0, 1]), Some(vec![0xB1])));
}

#[test]
fn t3_records_unedited_are_written_back_byte_for_byte() {
    let cp = with_t3_records();
    let img = encode(&cp).unwrap();
    assert_eq!(
        encode(&decode(&img, Family::Fork)).unwrap().bytes(),
        img.bytes()
    );
}
