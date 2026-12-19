//! CSV import (stage 3b Task 8), held to the web app's own csv.js `importTable` / `importAll`.
//!
//! Every case of conformance/codeplug/csv-import-cases.json is a base image, the files the web app was given and what
//! it did with them: the result (counts, problems with their `skipped` flag, unknown headers), its `validate()` of the
//! model after the import, the bytes its `encode` then wrote and the files `exportAll` writes for the image read
//! back. The crate must do the same on its own model: the same result, the same problems from `validate`, the same
//! bytes from `encode_in_place` (the save path's encoder) and the same export.
//!
//! No test compares an image with `assert_eq!` (it would print the bytes): offsets only.
use dm32_codeplug::Family;
use dm32_codeplug::csv::{
    CsvTable, detect, export_all, import_all, import_table, parse, parse_freq_in,
};
use dm32_codeplug::image::Image;
use dm32_codeplug::model::{Codeplug, decode};
use dm32_codeplug::raw::{self, Number};
use dm32_codeplug::validate::{ValidateOpts, validate};
use serde_json::Value;
use sha2::{Digest, Sha256};

mod common;
use common::canon;

const CASES: &str = include_str!("../../../conformance/codeplug/csv-import-cases.json");
const VALUES: &str = include_str!("../../../conformance/codeplug/csv-values.json");
const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

fn cases() -> Vec<Value> {
    let all: Value = serde_json::from_str(CASES).unwrap();
    all["cases"].as_array().unwrap().clone()
}

fn case(name: &str) -> Value {
    cases()
        .into_iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no case {name}"))
}

fn h(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// A case's base: a file, or a patch over one (`{from, patch}`).
fn base_image(base: &Value) -> Image {
    match base.as_str() {
        Some("blank") => Image::blank(),
        Some("corpus") => Image::from_bytes(CORPUS),
        Some("modes-corpus") => Image::from_bytes(MODES_CORPUS),
        Some(b) => panic!("unknown base {b}"),
        None => {
            let mut img = base_image(&base["from"]);
            apply(&mut img, &base["patch"]);
            img
        }
    }
}

/// A patch (`[[offset, hex], ...]`) written over an image.
fn apply(img: &mut Image, patch: &Value) {
    for r in patch.as_array().expect("a patch") {
        let (off, v) = (r[0].as_u64().unwrap() as usize, h(r[1].as_str().unwrap()));
        img.bytes_mut()[off..off + v.len()].copy_from_slice(&v);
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

fn files(c: &Value) -> Vec<(String, String)> {
    c["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["name"].as_str().unwrap().to_string(),
                f["text"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// The case's import on `cp`: the result as JSON, or the error's code.
fn run_import(cp: &mut Codeplug, c: &Value) -> Result<Value, String> {
    let fs = files(c);
    if c["all"].as_bool().unwrap() {
        return Ok(serde_json::to_value(import_all(cp, &fs)).unwrap());
    }
    let table = c["table"].as_str().map(table_of);
    import_table(cp, &fs[0].1, table)
        .map(|r| serde_json::to_value(r).unwrap())
        .map_err(|e| e.to_string())
}

/// The differences between the case and the crate, by what differs: result, validate, bytes, export.
fn check(c: &Value) -> Vec<String> {
    let name = c["name"].as_str().unwrap();
    let base = base_image(&c["base"]);
    let mut cp = decode(&base, Family::Fork);
    let mut out = vec![];
    common::assert_integrity_silent(&cp, name);
    let r = run_import(&mut cp, c);
    if r.is_ok() {
        common::assert_integrity_silent(&cp, name);
    }
    if let Some(e) = c["error"].as_str() {
        if r != Err(e.to_string()) {
            out.push(format!("{name}: want error {e}, got {r:?}"));
        }
        return out;
    }
    let got = match r {
        Ok(v) => v,
        Err(e) => return vec![format!("{name}: error {e}")],
    };
    if canon(got.clone()) != canon(c["result"].clone()) {
        out.push(format!(
            "{name}: result\n  ours   {}\n  theirs {}",
            got, c["result"]
        ));
    }
    // later imports into the same model
    for (k, step) in c["then"].as_array().into_iter().flatten().enumerate() {
        let r = run_import(&mut cp, step);
        if r.is_ok() {
            common::assert_integrity_silent(&cp, name);
        }
        match r {
            Ok(v) if canon(v.clone()) == canon(step["result"].clone()) => {}
            r => out.push(format!(
                "{name}: step {}: ours {r:?}, theirs {}",
                k + 2,
                step["result"]
            )),
        }
    }
    // the export of the model as the import left it
    for f in export_all(&cp) {
        let sha = format!("{:x}", Sha256::digest(&f.bytes));
        if c["model_export_sha256"][f.name] != sha.as_str() {
            out.push(format!(
                "{name}: model export {}\n{}",
                f.name,
                String::from_utf8_lossy(&f.bytes)
            ));
        }
    }
    // validate of the model after the import, problem by problem
    let want = c["validate"].as_array().unwrap();
    let probs = validate(&cp, &ValidateOpts::dm32_default());
    for (i, (g, w)) in probs.iter().zip(want).enumerate() {
        let gv = canon(serde_json::to_value(g).unwrap());
        let mut wv = w.clone();
        wv.as_object_mut().unwrap().remove("item_index");
        if gv != canon(wv) {
            out.push(format!("{name}: validate {i}: ours {gv}, theirs {w}"));
        } else if g.index != w["item_index"].as_u64().map(|n| n as usize) {
            out.push(format!(
                "{name}: validate {i} ({}): the item's position",
                g.code
            ));
        }
    }
    if probs.len() != want.len() {
        out.push(format!(
            "{name}: validate gives {} problems, the web app {}: {:?}",
            probs.len(),
            want.len(),
            probs.iter().map(|p| p.code.as_str()).collect::<Vec<_>>()
        ));
    }
    // the image the save path writes
    let img = cp.encode_in_place();
    let Some(patch) = c["expect_patch"].as_array() else {
        if img.is_ok() {
            out.push(format!(
                "{name}: the web app's encode refused, ours wrote an image"
            ));
        }
        return out;
    };
    let img = match img {
        Ok(i) => i,
        Err(e) => return [out, vec![format!("{name}: encode {e}")]].concat(),
    };
    let mut want_img = base.clone();
    for r in patch {
        let (off, v) = (r[0].as_u64().unwrap() as usize, h(r[1].as_str().unwrap()));
        want_img.bytes_mut()[off..off + v.len()].copy_from_slice(&v);
    }
    let bad: Vec<usize> = img
        .bytes()
        .iter()
        .zip(want_img.bytes())
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| i)
        .collect();
    if !bad.is_empty() {
        out.push(format!(
            "{name}: image differs at {} offsets, first {:x?}",
            bad.len(),
            &bad[..bad.len().min(12)]
        ));
    }
    // the export of the image read back
    let back = decode(&img, Family::Fork);
    for f in export_all(&back) {
        let sha = format!("{:x}", Sha256::digest(&f.bytes));
        if c["export_sha256"][f.name] != sha.as_str() {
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

/// Cases where rf-tui follows the fork firmware over the web app (c33a716): a channel frequency of 1000-1199.99999 MHz
/// is the fork's GHz marker (its firmware's `codeplug.c` `freq`, its site's `fields.js` `parseFreq`), which the web app
/// refuses. Checked by rule ([`check_fork_ghz`]).
const FORK_GHZ: &[&str] = &["channels_bad_values"];

/// A [`FORK_GHZ`] case: the import's problems are the web app's, in order, less each `bad_freq` on a cell of
/// 1000-1199.99999 MHz, and at least one such cell is in the case.
fn check_fork_ghz(c: &Value) -> Vec<String> {
    let name = c["name"].as_str().unwrap();
    let mut cp = decode(&base_image(&c["base"]), Family::Fork);
    let got = match run_import(&mut cp, c) {
        Ok(v) => v,
        Err(e) => return vec![format!("{name}: error {e}")],
    };
    common::assert_integrity_silent(&cp, name);
    let text = files(c)[0].1.clone();
    let lines: Vec<Vec<&str>> = text.lines().map(|l| l.split(',').collect()).collect();
    let ghz_cell = |p: &Value| {
        let row = p["row"].as_u64().unwrap() as usize;
        let col = lines[0]
            .iter()
            .position(|h| *h == p["column"].as_str().unwrap())
            .expect("the problem's column");
        parse_freq_in(lines[row - 1][col], Family::Fork).is_some_and(|hz| hz >= 1_000_000_000)
    };
    let theirs = c["result"]["problems"].as_array().unwrap();
    let want: Vec<Value> = theirs
        .iter()
        .filter(|p| !(p["code"] == "bad_freq" && ghz_cell(p)))
        .map(|p| canon(p.clone()))
        .collect();
    let ours: Vec<Value> = got["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| canon(p.clone()))
        .collect();
    let mut out = vec![];
    if want.len() == theirs.len() {
        out.push(format!("{name}: no GHz cell: drop it from FORK_GHZ"));
    }
    if ours != want {
        out.push(format!(
            "{name}: problems\n  ours {ours:?}\n  want {want:?}"
        ));
    }
    out
}

#[test]
fn every_case_matches_the_web_app() {
    let mut bad = vec![];
    let all = cases();
    for c in &all {
        if FORK_GHZ.contains(&c["name"].as_str().unwrap()) {
            bad.extend(check_fork_ghz(c));
        } else {
            bad.extend(check(c));
        }
    }
    assert!(
        bad.is_empty(),
        "{} problems:\n{}",
        bad.len(),
        bad.join("\n")
    );
    assert!(all.len() >= 40, "only {} cases", all.len());
}

/// The cases cover what the brief asks of them: every table imported, both delimiters besides the comma, BOM and
/// no BOM, unknown headers, and each problem code the import raises.
#[test]
fn the_cases_cover_the_import() {
    let all = cases();
    let mut tables = std::collections::BTreeSet::new();
    let mut codes = std::collections::BTreeSet::new();
    let mut skipped_true = 0;
    let mut unknown = 0;
    for c in &all {
        let rs: Vec<Value> = if c["all"].as_bool().unwrap() {
            c["result"]["results"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        } else if c["result"].is_object() {
            vec![c["result"].clone()]
        } else {
            vec![]
        };
        for r in rs {
            tables.insert(r["table"].as_str().unwrap().to_string());
            unknown += r["unknown"].as_array().unwrap().len();
            for p in r["problems"].as_array().unwrap() {
                codes.insert(p["code"].as_str().unwrap().to_string());
                if p["skipped"] == true {
                    skipped_true += 1;
                }
            }
        }
    }
    assert_eq!(tables.len(), 6, "{tables:?}");
    for code in [
        "range",
        "bad_value",
        "bad_bool",
        "bad_freq",
        "bad_tone",
        "id_range",
        "no_name",
        "too_long",
        "bad_dtmf",
        "bad_path",
        "unknown_ref",
        "ambiguous_ref",
        "too_many",
    ] {
        assert!(codes.contains(code), "no case raises {code}: {codes:?}");
    }
    assert!(skipped_true >= 3 && unknown >= 3);
    let texts: Vec<String> = all
        .iter()
        .flat_map(|c| files(c).into_iter().map(|f| f.1))
        .collect();
    assert!(texts.iter().any(|t| t.starts_with('\u{FEFF}')));
    assert!(texts.iter().any(|t| !t.starts_with('\u{FEFF}')));
    assert!(
        texts
            .iter()
            .any(|t| t.lines().next().unwrap_or("").contains(';'))
    );
    assert!(
        texts
            .iter()
            .any(|t| t.lines().next().unwrap_or("").contains('\t'))
    );
}

/// The two corpora's own export imported back changes nothing (the corpus's dangling APRS `#2` cannot resolve and
/// stays as it was, with the web app's one problem).
#[test]
fn export_then_import_changes_nothing() {
    for (name, img) in [("corpus", CORPUS), ("modes-corpus", MODES_CORPUS)] {
        let mut cp = decode(&Image::from_bytes(img), Family::Fork);
        let fs: Vec<(String, String)> = export_all(&cp)
            .into_iter()
            .map(|f| (f.name.to_string(), String::from_utf8(f.bytes).unwrap()))
            .collect();
        let r = import_all(&mut cp, &fs);
        assert!(r.skipped.is_empty());
        let out = cp.encode_in_place().unwrap();
        let c = case(if name == "corpus" {
            "rt_corpus"
        } else {
            "rt_modes_corpus"
        });
        assert_eq!(
            canon(serde_json::to_value(&r).unwrap()),
            canon(c["result"].clone()),
            "{name}"
        );
        let mut want = Image::from_bytes(img);
        apply(&mut want, &c["expect_patch"]);
        if out.bytes() != want.bytes() {
            let bad: Vec<usize> = out
                .bytes()
                .iter()
                .zip(want.bytes())
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .map(|(i, _)| i)
                .collect();
            panic!(
                "{name}: the image differs at offsets {:x?}",
                &bad[..bad.len().min(12)]
            );
        }
    }
}

#[test]
fn parse_and_detect_are_the_web_apps() {
    let v: Value = serde_json::from_str(VALUES).unwrap();
    for c in v["parse"].as_array().unwrap() {
        let text = c["text"].as_str().unwrap();
        let got = serde_json::to_value(parse(text)).unwrap();
        assert_eq!(got, c["rows"], "parse({text:?})");
    }
    for c in v["detect"].as_array().unwrap() {
        let text = c["text"].as_str().unwrap();
        let got = detect(text, Family::Fork).map(|t| t.js_name());
        assert_eq!(got, c["table"].as_str(), "detect({text:?})");
    }
}

/// Carry-over (c): removing a channel whose number another channel also holds (only a direct write to the sealed fields
/// can make that) leaves the references to the number, which now name the other channel.
#[test]
fn removing_a_channel_with_a_shared_number_keeps_the_others_references() {
    let mut cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    let five = cp.zones()[0].channels().iter().filter(|&&c| c == 5).count();
    assert_eq!(five, 1);
    let i = cp
        .channels()
        .iter()
        .position(|e| e.channel.number() == 1)
        .unwrap();
    // two channels sharing a number: only a direct write makes that (raw, tests only)
    raw::tables(&mut cp).channels[i].set_number(5);
    cp.remove_channel(5).unwrap();
    assert_eq!(
        cp.zones()[0].channels().iter().filter(|&&c| c == 5).count(),
        1
    );
    assert!(cp.channel(5).is_some());
    // and with the number no longer shared, its references go
    cp.remove_channel(5).unwrap();
    assert!(!cp.zones().iter().any(|z| z.channels().contains(&5)));
}

/// A blank Number on a row matched by name renumbers the record to the lowest free number, and every reference
/// follows it (the contact's channels and lists; the channel's zones and tag).
#[test]
fn a_blank_number_renumbers_and_references_follow() {
    let c = case("contacts_blank_number");
    let mut cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    run_import(&mut cp, &c).unwrap();
    let n = |name: &str| {
        cp.contacts()
            .iter()
            .find(|k| k.name == name)
            .unwrap()
            .number()
    };
    assert_eq!((n("TG91 World"), n("TG9 Local")), (2, 1));
    // channel 7 sent to TG91 World and list 2 held it: both now name 2; list 1 held TG9 Local (2): now 1
    assert_eq!(cp.channel(7).unwrap().channel.tx_contact(), 2);
    assert_eq!(cp.rx_lists()[1].members(), [2, 5]);
    assert_eq!(cp.rx_lists()[0].members(), [1, 5, 6]);

    let c = case("channels_blank_number");
    let mut cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    run_import(&mut cp, &c).unwrap();
    let bank = cp
        .channels()
        .iter()
        .find(|e| e.channel.name == "Bank One")
        .unwrap();
    assert_eq!(bank.channel.number(), 17);
    assert!(cp.zones()[2].channels().contains(&17) && !cp.zones()[2].channels().contains(&200));
}

/// Carry-over (a): a reference that is a number as read (the corpus's channel 28 names APRS 2, which no configuration
/// holds) stays that number when a configuration later takes 2 (`assign_numbers`, as JS's `assignNumbers` gives it):
/// it is written as 2 (JS writes the number), validate still calls it dangling and the export still writes `#2`, and
/// a later renumber of that configuration leaves it behind, as JS's number does. Channel 27's reference, a record's,
/// follows its configuration.
#[test]
fn a_dangling_reference_stays_a_number_when_a_record_takes_it() {
    use dm32_codeplug::model::Table;
    let mut cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    let ch = |cp: &Codeplug, n: u16| cp.channel(n).unwrap().channel.aprs();
    assert_eq!((ch(&cp, 27), ch(&cp, 28)), (3, 2));
    cp.unnumber(Table::Aprs, 3).unwrap();
    cp.assign_numbers();
    assert_eq!(
        cp.aprs().iter().map(|a| a.number()).collect::<Vec<_>>(),
        [1, 2, 4]
    );
    assert_eq!((ch(&cp, 27), ch(&cp, 28)), (2, 2));
    let dangling: Vec<u16> = validate(&cp, &ValidateOpts::dm32_default())
        .iter()
        .filter(|p| p.code == "dangling")
        .filter_map(|p| p.item)
        .collect();
    assert_eq!(dangling, [28]);
    let text = String::from_utf8(
        export_all(&cp)
            .into_iter()
            .find(|f| f.name == "channels.csv")
            .unwrap()
            .bytes,
    )
    .unwrap();
    let aprs_of = |n: &str| {
        let rows = parse(&text);
        let col = rows[0].iter().position(|h| h == "APRS").unwrap();
        rows.iter().find(|r| r[0] == n).unwrap()[col].clone()
    };
    assert_eq!(
        (aprs_of("27"), aprs_of("28")),
        ("APRS Thr".into(), "#2".into())
    );
    cp.renumber(Table::Aprs, 2, 5).unwrap();
    assert_eq!((ch(&cp, 27), ch(&cp, 28)), (5, 2));
    // a removal of the configuration at 5 clears channel 27's reference only
    cp.remove_aprs(5).unwrap();
    assert_eq!((ch(&cp, 27), ch(&cp, 28)), (0, 2));
}

/// The same for a channel's system link (channelmodes.js `decodeModes` :143 keeps a system no record answers as a
/// number; `standIn` :172 takes a control channel from an object only; `removeModes` :430 matches by identity;
/// validate :479 reports a number as `mode_system_missing`). CSV import cannot reach it (no systems table); a system
/// numbered by `assign_numbers` can.
#[test]
fn a_dangling_system_link_stays_a_number_when_a_system_takes_it() {
    use dm32_codeplug::model::Table;
    use dm32_codeplug::systems::System;
    let mut cp = decode(&Image::from_bytes(MODES_CORPUS), Family::Fork);
    let n = cp
        .channels()
        .iter()
        .find(|e| e.channel.name == "T3 Chan")
        .unwrap()
        .channel
        .number();
    assert!(!cp.systems().iter().any(|s| s.number() == 4));
    // a link to a number no system holds is what `decode` makes of one; the API refuses it (`raw`, tests only)
    raw::set_system(&mut cp, n, Some(4)).unwrap();
    let missing = |cp: &Codeplug| {
        validate(cp, &ValidateOpts::dm32_default())
            .iter()
            .any(|p| p.code == "mode_system_missing" && p.item == Some(n))
    };
    assert!(cp.channel(n).unwrap().system_dangling() && missing(&cp));
    // a new T3 system, numbered by assign_numbers, takes 4: the link stays a number
    let s = System::new(1, "LATE", Family::Fork).expect("T3 is a known type");
    assert_eq!(cp.add_system(s).unwrap(), 4);
    cp.assign_numbers();
    assert!(
        cp.systems()
            .iter()
            .any(|s| s.number() == 4 && s.name == "LATE")
    );
    assert!(missing(&cp));
    cp.renumber(Table::Systems, 4, 6).unwrap();
    assert_eq!(cp.channel(n).unwrap().system(), Some(4));
    cp.remove_system(6).unwrap();
    assert!(
        cp.channel(n).unwrap().kind().is_some(),
        "a number is never removed"
    );
}
