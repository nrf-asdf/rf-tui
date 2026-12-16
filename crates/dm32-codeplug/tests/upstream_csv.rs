//! CSV on an upstream model, held to upstream RadioFoundry's own csv.js (codeplug-upstream/csv-export and
//! csv-import-cases.json): the corpus's export file by file, `parse` and `detect`, and every import case (its result,
//! upstream's `validate()` after it, the bytes upstream's `encode` writes, and the export of the image read back).
//!
//! No test compares an image with `assert_eq!` (it would print the bytes): offsets only.
use dm32_codeplug::csv::{CsvTable, detect, export_all, import_all, import_table, parse};
use dm32_codeplug::image::Image;
use dm32_codeplug::model::{Codeplug, decode};
use dm32_codeplug::validate::{ValidateOpts, validate};
use serde_json::Value;
use sha2::{Digest, Sha256};

mod common;
use common::canon;
use common::upstream::{CORPUS, UP, base_image, differ_at, patched};

const CASES: &str = include_str!("../../../conformance/codeplug-upstream/csv-import-cases.json");

fn all() -> Value {
    serde_json::from_str(CASES).unwrap()
}

#[test]
fn upstream_csv_export_matches() {
    let cp = decode(&Image::from_bytes(CORPUS), UP);
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../conformance/codeplug-upstream/csv-export"
    );
    let files = export_all(&cp);
    assert_eq!(files.len(), 6);
    for f in files {
        let want = std::fs::read(format!("{dir}/{}", f.name)).unwrap();
        assert!(
            f.bytes == want,
            "{} differs from upstream's export:\n  ours\n{}\n  theirs\n{}",
            f.name,
            String::from_utf8_lossy(&f.bytes),
            String::from_utf8_lossy(&want)
        );
    }
}

#[test]
fn upstream_parse_and_detect() {
    let v = all();
    for c in v["parse"].as_array().unwrap() {
        let text = c["text"].as_str().unwrap();
        assert_eq!(
            serde_json::to_value(parse(text)).unwrap(),
            c["rows"],
            "parse({text:?})"
        );
    }
    for c in v["detect"].as_array().unwrap() {
        let text = c["text"].as_str().unwrap();
        assert_eq!(
            detect(text, UP).map(|t| t.js_name()),
            c["table"].as_str(),
            "detect({text:?})"
        );
    }
}

fn table_of(name: &str) -> CsvTable {
    match name {
        "contacts" => CsvTable::Contacts,
        "rxLists" => CsvTable::RxLists,
        "dtmfContacts" => CsvTable::DtmfContacts,
        "aprs" => CsvTable::Aprs,
        "channels" => CsvTable::Channels,
        "zones" => CsvTable::Zones,
        t => panic!("unknown table {t}"),
    }
}

fn run_import(cp: &mut Codeplug, c: &Value) -> Result<Value, String> {
    let fs: Vec<(String, String)> = c["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["name"].as_str().unwrap().to_string(),
                f["text"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    if c["all"].as_bool().unwrap() {
        return Ok(serde_json::to_value(import_all(cp, &fs)).unwrap());
    }
    import_table(cp, &fs[0].1, c["table"].as_str().map(table_of))
        .map(|r| serde_json::to_value(r).unwrap())
        .map_err(|e| e.to_string())
}

fn sha(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}

fn check(c: &Value) -> Vec<String> {
    let name = c["name"].as_str().unwrap();
    let base = base_image(&c["base"]);
    let mut cp = decode(&base, UP);
    let r = run_import(&mut cp, c);
    if let Some(e) = c["error"].as_str() {
        return if r == Err(e.to_string()) {
            vec![]
        } else {
            vec![format!("{name}: want error {e}, got {r:?}")]
        };
    }
    let got = match r {
        Ok(v) => v,
        Err(e) => return vec![format!("{name}: error {e}")],
    };
    let mut out = vec![];
    if canon(got.clone()) != canon(c["result"].clone()) {
        out.push(format!(
            "{name}: result\n  ours   {got}\n  theirs {}",
            c["result"]
        ));
    }
    for (k, step) in c["then"].as_array().into_iter().flatten().enumerate() {
        match run_import(&mut cp, step) {
            Ok(v) if canon(v.clone()) == canon(step["result"].clone()) => {}
            r => out.push(format!(
                "{name}: step {}: ours {r:?}, theirs {}",
                k + 2,
                step["result"]
            )),
        }
    }
    for f in export_all(&cp) {
        if c["model_export_sha256"][f.name] != sha(&f.bytes).as_str() {
            out.push(format!(
                "{name}: model export {}\n{}",
                f.name,
                String::from_utf8_lossy(&f.bytes)
            ));
        }
    }
    let want = c["validate"].as_array().unwrap();
    let probs = validate(&cp, &ValidateOpts::dm32_default());
    for (i, (g, w)) in probs.iter().zip(want).enumerate() {
        let gv = canon(serde_json::to_value(g).unwrap());
        let mut wv = w.clone();
        wv.as_object_mut().unwrap().remove("item_index");
        if gv != canon(wv) {
            out.push(format!("{name}: validate {i}: ours {gv}, theirs {w}"));
        }
    }
    if probs.len() != want.len() {
        out.push(format!(
            "{name}: validate gives {} problems, upstream {}: {:?}",
            probs.len(),
            want.len(),
            probs.iter().map(|p| p.code.as_str()).collect::<Vec<_>>()
        ));
    }
    let img = cp.encode_in_place();
    let Some(patch) = c.get("expect_patch").filter(|p| p.is_array()) else {
        if img.is_ok() {
            out.push(format!(
                "{name}: upstream's encode refused, ours wrote an image"
            ));
        }
        return out;
    };
    let img = match img {
        Ok(i) => i,
        Err(e) => return [out, vec![format!("{name}: encode {e}")]].concat(),
    };
    let want_img = patched(base.clone(), patch);
    let at = differ_at(want_img.bytes(), img.bytes());
    if !at.is_empty() {
        out.push(format!("{name}: image differs at {at:x?}"));
    }
    for f in export_all(&decode(&img, UP)) {
        if c["export_sha256"][f.name] != sha(&f.bytes).as_str() {
            let theirs = c["export"][f.name].as_str().unwrap_or("(not carried)");
            out.push(format!(
                "{name}: export {}\n  ours\n{}\n  theirs\n{}",
                f.name,
                String::from_utf8_lossy(&f.bytes),
                theirs
            ));
        }
    }
    out
}

#[test]
fn upstream_csv_import_matches() {
    let v = all();
    let cases = v["cases"].as_array().unwrap();
    assert!(cases.len() >= 40, "only {} cases", cases.len());
    let bad: Vec<String> = cases.iter().flat_map(check).collect();
    assert!(
        bad.is_empty(),
        "{} problems:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// R2 (spec 8.5): on upstream a channel's kind is shown, never edited. The cell API refuses a kind name in Mode, and
/// the Mode and RX Only cells of a channel of a kind (its record is the stand-in), with a message; the model is
/// unchanged. The fork's Mode cell still sets a kind.
#[test]
fn upstream_kinds_not_editable() {
    use dm32_codeplug::csv::{UPSTREAM_KINDS_READ_ONLY, cell, columns, is_locked, set_cell};
    use dm32_codeplug::model::encode;
    let img = Image::from_bytes(CORPUS);
    let mut cp = decode(&img, UP);
    let t = CsvTable::Channels;
    let col = |h: &str| columns(t, UP).iter().position(|c| *c == h).unwrap();
    let row_of = |cp: &Codeplug, n: u16| {
        cp.channels()
            .iter()
            .position(|e| e.channel.number() == n)
            .unwrap()
    };
    // a plain FM channel: AES, NXDN, P25 typed into Mode are refused
    let plain = row_of(&cp, 1);
    for word in ["AES", "NXDN", "nxdn 9600", "P25", "P25T", "T3"] {
        let e = set_cell(&mut cp, t, plain, col("Mode"), word).unwrap_err();
        assert_eq!(e.key, "read_only", "{word}");
        assert_eq!(e.text, UPSTREAM_KINDS_READ_ONLY, "{word}");
    }
    // a channel of each upstream kind: Mode and RX Only are locked, naming the kind
    for (n, kind) in [(48u16, "AES"), (45, "NXDN"), (42, "P25")] {
        let row = row_of(&cp, n);
        for h in ["Mode", "RX Only"] {
            let why =
                is_locked(&cp, t, row, col(h)).unwrap_or_else(|| panic!("{n} {h} not locked"));
            assert!(
                why.contains(kind) && why.contains(UPSTREAM_KINDS_READ_ONLY),
                "{why}"
            );
            let other = if cell(&cp, t, row, col(h)) == "DMR" {
                "FM"
            } else {
                "No"
            };
            assert_eq!(
                set_cell(&mut cp, t, row, col(h), other).unwrap_err().key,
                "read_only"
            );
        }
    }
    assert!(
        encode(&cp).unwrap() == img,
        "the refused edits changed nothing"
    );
    // the fork's Mode cell still makes a kind
    let mut fork = decode(
        &Image::from_bytes(common::upstream::FORK_CORPUS),
        dm32_codeplug::Family::Fork,
    );
    let fcol = columns(t, dm32_codeplug::Family::Fork)
        .iter()
        .position(|c| *c == "Mode")
        .unwrap();
    set_cell(&mut fork, t, 0, fcol, "P25").unwrap();
    assert_eq!(fork.channels()[0].kind_label(), "P25");
}

/// Upstream at 7cdaf075 (mode_ysf.js) knows kind 103, YSF: a channel whose tag names it decodes as `Kind::Ysf` with
/// upstream's three-byte block (TX DG-ID, RX DG-ID, the VW flag), validates without `mode_kind_unknown`, and is read-only
/// here: YSF typed into Mode is refused with the kinds' text, its own Mode cell is locked, and encoding with no edit
/// writes the image back byte for byte. The fork's id 6 stays no kind upstream knows.
#[test]
fn upstream_ysf_kind_read_only() {
    use dm32_codeplug::csv::{UPSTREAM_KINDS_READ_ONLY, columns, is_locked, set_cell};
    use dm32_codeplug::kv::{KV_ADDR, KV_SIZE, encode_area, parse_area};
    use dm32_codeplug::model::encode;
    use dm32_codeplug::modes::Params;
    use dm32_codeplug::records::channel_offset;
    use dm32_codeplug::tags::{Kind, TAG_KEY_BASE, TAG_TX, name_check};

    // channel 45 of the corpus is an upstream NXDN channel on its stand-in record: retag it as YSF (no system, TX on)
    let n: u16 = 45;
    let mut img = Image::from_bytes(CORPUS);
    let off = channel_offset(n).2;
    let name: [u8; 16] = img.bytes()[off..off + 16].try_into().unwrap();
    let check = name_check(&name).to_le_bytes();
    let tag = vec![103, 0xFF, check[0], check[1], TAG_TX, 10, 20, 0x01];
    let stored: [u8; KV_SIZE] = img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap();
    let mut area = parse_area(&stored);
    let key = TAG_KEY_BASE + n - 1;
    let slot = area
        .entries
        .iter_mut()
        .find(|(k, _)| *k == key)
        .expect("channel 45 has a tag");
    slot.1 = tag;
    let sector = encode_area(&area, &stored).unwrap();
    img.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&sector);

    let mut cp = decode(&img, UP);
    let e = cp.channel(n).unwrap();
    assert_eq!(e.kind(), Some(Kind::Ysf));
    assert_eq!(e.kind_label(), "YSF");
    assert_eq!(
        e.params(),
        Some(&Params::UpstreamYsf {
            tx_dgid: 10,
            rx_dgid: 20,
            tx_vw: true
        })
    );
    let unknown = validate(&cp, &ValidateOpts::connected("YSF"))
        .into_iter()
        .filter(|p| p.item == Some(n) && p.code.starts_with("mode_"))
        .map(|p| p.code)
        .collect::<Vec<_>>();
    assert!(unknown.is_empty(), "{unknown:?}");
    assert!(
        encode(&cp).unwrap() == img,
        "an unedited YSF channel encodes byte for byte"
    );

    // read-only: YSF typed into a plain channel's Mode, and the YSF channel's own Mode cell
    let t = CsvTable::Channels;
    let mode = columns(t, UP).iter().position(|c| *c == "Mode").unwrap();
    let row_of = |cp: &Codeplug, n: u16| {
        cp.channels()
            .iter()
            .position(|e| e.channel.number() == n)
            .unwrap()
    };
    assert!(UPSTREAM_KINDS_READ_ONLY.contains("YSF"));
    let plain = row_of(&cp, 1);
    for word in ["YSF", "ysf"] {
        let e = set_cell(&mut cp, t, plain, mode, word).unwrap_err();
        assert_eq!(
            (e.key, e.text.as_str()),
            ("read_only", UPSTREAM_KINDS_READ_ONLY)
        );
    }
    let row = row_of(&cp, n);
    let why = is_locked(&cp, t, row, mode).expect("the YSF channel's Mode is locked");
    assert!(
        why.contains("YSF") && why.contains(UPSTREAM_KINDS_READ_ONLY),
        "{why}"
    );
    assert_eq!(
        set_cell(&mut cp, t, row, mode, "FM").unwrap_err().key,
        "read_only"
    );
    assert!(
        encode(&cp).unwrap() == img,
        "the refused edits changed nothing"
    );

    // the fork's YSF id is not upstream's
    assert_eq!(Kind::from_id(6, UP), Kind::Unknown(6));
    assert_eq!(
        Kind::from_id(103, dm32_codeplug::Family::Fork),
        Kind::Unknown(103)
    );
}
