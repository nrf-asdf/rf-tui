//! The codeplug corpus the web app's own model built (conformance/codeplug, see conformance/regen.sh):
//! `dm32-codeplug` must decode it to the same JSON, encode it back to the same bytes, and turn each
//! scripted edit into the same byte patch. Never edit a golden; if Rust disagrees, fix Rust.
use dm32_codeplug::fields::Tone;
use dm32_codeplug::image::Image;
use dm32_codeplug::kv::get_value;
use dm32_codeplug::model::ChannelEntry;
use dm32_codeplug::model::{Codeplug, decode, encode};
use dm32_codeplug::records::{CallType, Channel, ChannelFlags};
use serde_json::Value;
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

/// serde_json tells 0 from 0.0; JS does not. Integral floats become integers on both sides.
fn canon(v: Value) -> Value {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e15 => Value::from(f as i64),
            _ => Value::Number(n),
        },
        Value::Array(a) => Value::Array(a.into_iter().map(canon).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, canon(v))).collect()),
        v => v,
    }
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
    let ours = serde_json::to_value(decode(&corpus())).unwrap();
    assert_eq!(canon(ours), canon(golden["codeplug"].clone()));
}

#[test]
fn corpus_keeps_the_unknown_settings_key() {
    let cp = decode(&corpus());
    assert_eq!(get_value(&cp.kv.entries, 0x7777), Some(&[1u8, 2, 3][..]));
}

#[test]
fn roundtrip_byte_identical() {
    let img = corpus();
    let out = encode(&decode(&img)).unwrap();
    assert!(out == img, "encode(decode(corpus)) differs from corpus");
}

fn chan(cp: &mut Codeplug, n: u16) -> &mut ChannelEntry {
    cp.channels
        .iter_mut()
        .find(|e| e.channel.number == n)
        .unwrap()
}

/// model.js `newChannel` defaults.
fn new_channel(number: u16, name: &str, rx_hz: u32, tx_hz: u32) -> ChannelEntry {
    ChannelEntry::plain(Channel {
        number,
        name: name.to_string(),
        rx_hz,
        tx_hz,
        dmr: false,
        power: 0,
        tot_15s: 0,
        rx_tone: Tone::None,
        tx_tone: Tone::None,
        color_code: 1,
        ts2: false,
        rx_list: 0,
        tx_contact: 0,
        aprs: 0,
        squelch: 0,
        flags: ChannelFlags {
            no_beep: false,
            no_eco: false,
            use_location: false,
            dmo: false,
            sfr: false,
            roam: false,
            vox: false,
            zone_skip: false,
            all_skip: false,
            rx_only: false,
            wide_25k: false,
            tone_burst: false,
            accept_bad_crc: false,
            talker_alias_ts1: 0,
            talker_alias_ts2: 0,
            sfr_a: 0,
            sfr_b: 0,
        },
        lat: 0.0,
        lon: 0.0,
        dmr_id_override: None,
        privacy: None,
    })
}

fn apply(cp: &mut Codeplug, op: &Value) {
    let n = || op["number"].as_u64().unwrap() as u16;
    match op["type"].as_str().unwrap() {
        "rename_channel" => chan(cp, n()).channel.name = op["name"].as_str().unwrap().to_string(),
        "set_rx_hz" => chan(cp, n()).channel.rx_hz = op["hz"].as_u64().unwrap() as u32,
        "toggle_ts" => {
            let c = &mut chan(cp, n()).channel;
            c.ts2 = !c.ts2;
        }
        "delete_contact" => {
            // model.js remove(m, "contacts", ..): references to it are dropped too
            let gone = n();
            cp.contacts.retain(|c| c.number != gone);
            for e in &mut cp.channels {
                if e.channel.tx_contact == gone {
                    e.channel.tx_contact = 0;
                }
            }
            for l in &mut cp.rx_lists {
                l.members.retain(|&m| m != gone);
            }
        }
        "add_channel" => cp.channels.push(new_channel(
            n(),
            op["name"].as_str().unwrap(),
            op["rx_hz"].as_u64().unwrap() as u32,
            op["tx_hz"].as_u64().unwrap() as u32,
        )),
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
        let mut cp = decode(&img);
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
    let cp = decode(&corpus());
    let kinds: Vec<_> = cp.channels.iter().filter_map(|c| c.kind).collect();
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
    assert!(cp.channels.iter().any(|c| c.channel.number == 200));
    assert!(cp.contacts.iter().any(|c| c.call == CallType::All));
    assert!(cp.zones.iter().any(|z| z.channels.len() == 20));
}
