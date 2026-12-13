//! The settings-area merge for a write to an upstream radio, held to upstream RadioFoundry's own kv.js `areaForWrite`
//! (codeplug-upstream/kvmerge-cases.json): no forced keys, a write with no base sends the file's whole valid area.
//!
//! Every key here is FAKE: areas are compared by offset only.
use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::kv::{KV_ADDR, KV_SIZE};
use dm32_codeplug::kvmerge::{
    AreaChoice, AreaOrigin, apply_area, area_for_write, choose_area, forced_tags,
};
use dm32_codeplug::model::decode;
use serde_json::Value;

mod common;
use common::upstream::{CORPUS, h, patched};

const CASES: &str = include_str!("../../../conformance/codeplug-upstream/kvmerge-cases.json");

fn variant(c: &AreaChoice) -> &'static str {
    match c {
        AreaChoice::Radio => "radio",
        AreaChoice::File => "file",
        AreaChoice::Merged(_) => "merged",
    }
}

#[test]
fn upstream_kvmerge_matches() {
    let all: Value = serde_json::from_str(CASES).unwrap();
    let cases = all["cases"].as_array().unwrap();
    assert!(cases.len() >= 20, "{} cases", cases.len());
    let base = Image::from_bytes(CORPUS);
    let mut bad = Vec::new();
    for g in cases {
        let name = g["name"].as_str().unwrap();
        let file = patched(base.clone(), &g["file_patch"]);
        let radio = patched(base.clone(), &g["radio_patch"]);
        let edit =
            (!g["edit_base_patch"].is_null()).then(|| patched(base.clone(), &g["edit_base_patch"]));
        // a forced key, as the fork would pass, changes nothing on upstream
        let got = area_for_write(
            &file,
            &radio,
            edit.as_ref(),
            &[0x0400, 0x0401],
            Family::Upstream,
        );
        match (g["outcome"].as_str().unwrap(), got) {
            ("ok", Ok(choice)) => {
                if variant(&choice) != g["expect"].as_str().unwrap() {
                    bad.push(format!("{name}: chose {}", variant(&choice)));
                    continue;
                }
                let mut want = file.clone();
                apply_area(&mut want, &choice, &radio);
                let area = h(g["area"].as_str().unwrap());
                let ours = &want.bytes()[KV_ADDR..KV_ADDR + KV_SIZE];
                if let Some(d) = ours.iter().zip(&area).position(|(a, b)| a != b) {
                    bad.push(format!("{name}: area differs at offset {d}"));
                }
            }
            ("throws", Err(e)) if e.to_string() == g["message"].as_str().unwrap() => {}
            (o, r) => bad.push(format!(
                "{name}: outcome {o}, got {:?}",
                r.map(|c| variant(&c))
            )),
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// An upstream model forces no tag, and an opened file (not a radio read) is written with no baseline: its whole area.
#[test]
fn upstream_choose_area_clears_the_baseline_for_a_file() {
    let img = Image::from_bytes(CORPUS);
    let cp = decode(&img, Family::Upstream);
    assert!(forced_tags(&cp).is_empty());
    // the radio's area differs from the file's in a key the edit did not touch
    let mut radio = img.clone();
    let all: Value = serde_json::from_str(CASES).unwrap();
    let edit = all["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "edit_unchanged")
        .unwrap();
    radio = patched(radio, &edit["radio_patch"]);
    let file = img.clone();
    let opened = AreaOrigin {
        from_radio: false,
        stock_aes: false,
    };
    let read = AreaOrigin {
        from_radio: true,
        stock_aes: false,
    };
    assert_eq!(
        variant(&choose_area(&cp, &file, &radio, opened).unwrap()),
        "file"
    );
    assert_eq!(
        variant(&choose_area(&cp, &file, &radio, read).unwrap()),
        "radio"
    );
}
