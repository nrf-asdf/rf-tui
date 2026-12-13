//! The codeplug corpus the web app's own model built (conformance/codeplug, see conformance/regen.sh):
//! `dm32-codeplug` must decode it to the same JSON, encode it back to the same bytes, and turn each
//! scripted edit into the same byte patch. Never edit a golden; if Rust disagrees, fix Rust.
use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::kv::get_value;
use dm32_codeplug::model::{Codeplug, Table, decode, encode};
use dm32_codeplug::records::{CallType, Channel};
use serde_json::Value;

mod common;
use common::canon;
use sha2::{Digest, Sha256};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const CORPUS_JSON: &str = include_str!("../../../conformance/codeplug/corpus.json");
const EDITS: &str = include_str!("../../../conformance/codeplug/edits.json");

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn corpus() -> Image {
    assert_eq!(CORPUS.len(), 0x120000);
    Image::from_bytes(CORPUS)
}

#[test]
fn corpus_is_the_pinned_image() {
    let golden: Value = serde_json::from_str(CORPUS_JSON).unwrap();
    assert_eq!(
        hex(&Sha256::digest(CORPUS)),
        golden["corpus_sha256"].as_str().unwrap()
    );
}

#[test]
fn decode_matches_js_json() {
    let golden: Value = serde_json::from_str(CORPUS_JSON).unwrap();
    let ours = serde_json::to_value(decode(&corpus(), Family::Fork)).unwrap();
    assert_eq!(canon(ours), canon(golden["codeplug"].clone()));
}

#[test]
fn corpus_keeps_the_unknown_settings_key() {
    let cp = decode(&corpus(), Family::Fork);
    assert_eq!(get_value(&cp.kv().entries, 0x7777), Some(&[1u8, 2, 3][..]));
}

#[test]
fn roundtrip_byte_identical() {
    let img = corpus();
    let out = encode(&decode(&img, Family::Fork)).unwrap();
    assert!(out == img, "encode(decode(corpus)) differs from corpus");
}

/// model.js `newChannel` defaults, with a name and frequencies.
fn new_channel(name: &str, rx_hz: u32, tx_hz: u32) -> Channel {
    let mut c = Channel::new_js();
    c.name = name.to_string();
    c.rx_hz = rx_hz;
    c.tx_hz = tx_hz;
    c
}

fn apply(cp: &mut Codeplug, op: &Value) {
    let n = || op["number"].as_u64().unwrap() as u16;
    match op["type"].as_str().unwrap() {
        "rename_channel" => cp
            .edit_channel(n(), |c| c.name = op["name"].as_str().unwrap().to_string())
            .unwrap(),
        "set_rx_hz" => cp
            .edit_channel(n(), |c| c.rx_hz = op["hz"].as_u64().unwrap() as u32)
            .unwrap(),
        "toggle_ts" => cp.edit_channel(n(), |c| c.ts2 = !c.ts2).unwrap(),
        // model.js remove(m, "contacts", ..): references to it are dropped too
        "delete_contact" => cp.remove_contact(n()).unwrap(),
        "add_channel" => {
            let at = cp
                .add_channel(new_channel(
                    op["name"].as_str().unwrap(),
                    op["rx_hz"].as_u64().unwrap() as u32,
                    op["tx_hz"].as_u64().unwrap() as u32,
                ))
                .unwrap();
            cp.renumber(Table::Channels, at, n()).unwrap();
        }
        other => panic!("unknown edit op {other}"),
    }
}

#[test]
fn edits_match_js_patches() {
    let edits: Vec<Value> = serde_json::from_str(EDITS).unwrap();
    assert!(edits.len() >= 5);
    let img = corpus();
    for e in &edits {
        let name = e["name"].as_str().unwrap();
        let mut cp = decode(&img, Family::Fork);
        apply(&mut cp, &e["op"]);
        let out = encode(&cp).unwrap();
        let (a, b) = (img.bytes(), out.bytes());
        assert_eq!(a.len(), b.len(), "{name}");
        let mut got: Vec<(u64, String)> = Vec::new();
        let mut i = 0;
        while i < a.len() {
            if a[i] == b[i] {
                i += 1;
                continue;
            }
            let j = (i..a.len()).find(|&j| a[j] == b[j]).unwrap_or(a.len());
            got.push((i as u64, hex(&b[i..j])));
            i = j;
        }
        let want: Vec<(u64, String)> = e["expect_patch"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r[0].as_u64().unwrap(), r[1].as_str().unwrap().to_string()))
            .collect();
        assert!(!want.is_empty(), "edit {name} is a no-op in JS");
        assert_eq!(got, want, "edit {name}");
    }
}

#[test]
fn corpus_covers_the_brief() {
    let cp = decode(&corpus(), Family::Fork);
    let kinds: Vec<_> = cp.channels().iter().filter_map(|c| c.kind()).collect();
    use dm32_codeplug::tags::Kind;
    assert_eq!(
        kinds,
        vec![
            Kind::Nxdn,
            Kind::Am,
            Kind::NxdnS,
            Kind::NxdnS,
            Kind::Ysf,
            Kind::Ysf
        ],
        "NXDN, AM, two scramblers and two YSF live; the stale YSF shows as base"
    );
    assert!(cp.channels().iter().any(|c| c.channel.number() == 200));
    assert!(cp.contacts().iter().any(|c| c.call == CallType::All));
    assert!(cp.zones().iter().any(|z| z.channels().len() == 20));
}
