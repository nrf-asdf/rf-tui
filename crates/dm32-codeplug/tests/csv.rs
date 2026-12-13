//! CSV export against the goldens the web app's `exportAll` produced for the corpus, and `js_number` against
//! Node's `Number()`.
use dm32_codeplug::Family;
use dm32_codeplug::csv::{PARAM_COLUMNS, export_all, js_number};
use dm32_codeplug::image::Image;
use dm32_codeplug::model::{Codeplug, decode};
use serde_json::Value;

mod common;
use common::rows;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const CONTACTS: &[u8] = include_bytes!("../../../conformance/codeplug/csv/contacts.csv");
const RX_LISTS: &[u8] = include_bytes!("../../../conformance/codeplug/csv/rx-group-lists.csv");
const DTMF: &[u8] = include_bytes!("../../../conformance/codeplug/csv/dtmf-contacts.csv");
const APRS: &[u8] = include_bytes!("../../../conformance/codeplug/csv/aprs.csv");
const ZONES: &[u8] = include_bytes!("../../../conformance/codeplug/csv/zones.csv");
const CHANNELS: &[u8] = include_bytes!("../../../conformance/codeplug/csv/channels.csv");
const VALUES: &str = include_str!("../../../conformance/codeplug/csv-values.json");

fn corpus() -> Codeplug {
    decode(&Image::from_bytes(CORPUS), Family::Fork)
}

fn get(cp: &Codeplug, name: &str) -> Vec<u8> {
    export_all(cp)
        .into_iter()
        .find(|f| f.name == name)
        .unwrap()
        .bytes
}

#[test]
fn csv_order_and_names() {
    let names: Vec<_> = export_all(&corpus()).iter().map(|f| f.name).collect();
    assert_eq!(
        names,
        [
            "contacts.csv",
            "rx-group-lists.csv",
            "dtmf-contacts.csv",
            "aprs.csv",
            "channels.csv",
            "zones.csv",
        ]
    );
}

#[test]
fn csv_every_file_identical() {
    let cp = corpus();
    for (name, want) in [
        ("contacts.csv", CONTACTS),
        ("rx-group-lists.csv", RX_LISTS),
        ("dtmf-contacts.csv", DTMF),
        ("aprs.csv", APRS),
        ("zones.csv", ZONES),
        ("channels.csv", CHANNELS),
    ] {
        let got = get(&cp, name);
        assert!(
            got == want,
            "{name}:\n{}\nwant\n{}",
            String::from_utf8_lossy(&got),
            String::from_utf8_lossy(want)
        );
    }
}

/// `js_number` is JS `Number()` on every string of the Node-generated table.
#[test]
fn js_number_is_node_number() {
    let v: Value = serde_json::from_str(VALUES).unwrap();
    let mut n = 0;
    for c in v["js_number"].as_array().unwrap() {
        let s = c["s"].as_str().unwrap();
        let got = js_number(s);
        let ok = match &c["n"] {
            Value::String(w) if w == "NaN" => got.is_none(),
            Value::String(w) if w == "Infinity" => got == Some(f64::INFINITY),
            Value::String(w) if w == "-Infinity" => got == Some(f64::NEG_INFINITY),
            Value::String(w) if w == "-0" => got.is_some_and(|g| g == 0.0 && g.is_sign_negative()),
            w => {
                got.is_some_and(|g| g == w.as_f64().unwrap() && !(g == 0.0 && g.is_sign_negative()))
            }
        };
        assert!(ok, "Number({s:?}) = {}, Rust {got:?}", c["n"]);
        n += 1;
    }
    assert!(n >= 75, "{n} vectors");
}

#[test]
fn csv_channels_kind_columns_filled() {
    // the corpus's tagged rows carry their kinds' parameters (NXDN RANs, YSF DT and deviation)
    let cp = corpus();
    let (got, want) = (rows(&get(&cp, "channels.csv")), rows(CHANNELS));
    let head = &want[0];
    for h in PARAM_COLUMNS {
        assert!(head.iter().any(|x| x == h), "{h} is a real column");
    }
    let col = |h: &str| head.iter().position(|x| x == h).unwrap();
    let mut tagged = 0;
    for (e, (g, w)) in cp.channels().iter().zip(got[1..].iter().zip(&want[1..])) {
        assert_eq!(g, w, "channel {}", e.channel.number());
        if e.kind().is_some() {
            tagged += 1;
        }
    }
    assert!(tagged > 0);
    let row = |n: &str| got.iter().find(|r| r[0] == n).unwrap();
    assert_eq!(row("20")[col("RX RAN")], "0");
    assert_eq!(row("25")[col("YSF DT")], "V/D-1");
    assert_eq!(row("25")[col("Deviation")], "Narrow");
}

#[test]
fn csv_latin1_name() {
    let mut cp = corpus();
    {
        let n = cp.contacts()[0].number();
        cp.edit_contact(n, |c| c.name = "Caf\u{e9} \u{a0}".to_string())
            .unwrap();
    }
    let bytes = get(&cp, "contacts.csv");
    // U+00E9 is two UTF-8 bytes; a trailing NBSP is JS whitespace, so the cell is quoted
    let want = "\u{FEFF}Number,Name,ID,Call Type,Timeslot\r\n1,\"Caf\u{e9} \u{a0}\",91,Group,\r\n";
    assert!(bytes.starts_with(want.as_bytes()));
    assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
}

#[test]
fn csv_duplicate_name_uses_hash_n() {
    let mut cp = corpus();
    let dup = cp.contacts()[1].name.clone();
    {
        let n = cp.contacts()[0].number();
        cp.edit_contact(n, |c| c.name = dup).unwrap();
    }
    {
        let n = cp.contacts()[2].number();
        cp.edit_contact(n, |c| c.name = "A|B".to_string()).unwrap();
    }
    let text = String::from_utf8(get(&cp, "rx-group-lists.csv")).unwrap();
    // list 1 holds contacts 2, 5, 6 (TG9 Local, now shared by 1 and 2)
    assert!(
        text.contains("\r\n1,Local Net,#2|TG530 NZ|TG5300\r\n"),
        "{text}"
    );
    let text = String::from_utf8(get(&cp, "channels.csv")).unwrap();
    let row = text.lines().find(|l| l.starts_with("7,DMR TS1,")).unwrap();
    // channel 7's TX contact is contact 1, whose name is now shared with contact 2
    assert_eq!(row.split(',').nth(26), Some("#1"));
    let row = text.lines().find(|l| l.starts_with("8,DMR TS2,")).unwrap();
    assert_eq!(row.split(',').nth(26), Some("#3"), "name with | uses #n");
    // a leading space is quoted too
    {
        let n = cp.contacts()[0].number();
        cp.edit_contact(n, |c| c.name = " x".to_string()).unwrap();
    }
    let text = String::from_utf8(get(&cp, "contacts.csv")).unwrap();
    assert!(text.lines().any(|l| l == "1,\" x\",91,Group,"), "{text}");
    // quotes and commas
    {
        let n = cp.contacts()[0].number();
        cp.edit_contact(n, |c| c.name = "a,\"b\"".to_string())
            .unwrap();
    }
    let text = String::from_utf8(get(&cp, "contacts.csv")).unwrap();
    assert!(text.contains("\r\n1,\"a,\"\"b\"\"\",91,"));
}

#[test]
fn csv_aprs_names_and_scrambler_tx() {
    let cp = corpus();
    let text = String::from_utf8(get(&cp, "channels.csv")).unwrap();
    let col = |n: &str, i: usize| {
        let l = text.lines().find(|l| l.starts_with(n)).unwrap();
        l.split(',').nth(i).unwrap().to_string()
    };
    assert_eq!(col("1,Simplex 1,", 28), "APRS One");
    assert_eq!(col("24,NXDN Scr TX,", 32), "Yes");
    assert_eq!(col("23,NXDN Scr RX,", 32), "No");
    assert_eq!(col("1,Simplex 1,", 32), "");
}
