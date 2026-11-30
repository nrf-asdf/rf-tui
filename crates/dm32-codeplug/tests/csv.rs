//! CSV export against the goldens the web app's `exportAll` produced for the corpus.
use dm32_codeplug::csv::{PARAM_COLUMNS, export_all};
use dm32_codeplug::image::Image;
use dm32_codeplug::model::{Codeplug, decode};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const CONTACTS: &[u8] = include_bytes!("../../../conformance/codeplug/csv/contacts.csv");
const RX_LISTS: &[u8] = include_bytes!("../../../conformance/codeplug/csv/rx-group-lists.csv");
const ZONES: &[u8] = include_bytes!("../../../conformance/codeplug/csv/zones.csv");
const CHANNELS: &[u8] = include_bytes!("../../../conformance/codeplug/csv/channels.csv");

fn corpus() -> Codeplug {
    decode(&Image::from_bytes(CORPUS))
}

fn get(cp: &Codeplug, name: &str) -> Vec<u8> {
    export_all(cp)
        .into_iter()
        .find(|f| f.name == name)
        .unwrap()
        .bytes
}

/// Rows of a golden: CRLF-separated, every row's cells split on `,` outside quotes.
fn rows(bytes: &[u8]) -> Vec<Vec<String>> {
    let text = std::str::from_utf8(bytes).unwrap();
    let text = text.strip_prefix('\u{FEFF}').unwrap();
    let (mut out, mut row, mut cell, mut q) = (vec![], vec![], String::new(), false);
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match (c, q) {
            ('"', true) if it.peek() == Some(&'"') => {
                cell.push('"');
                it.next();
            }
            ('"', _) => q = !q,
            (',', false) => row.push(std::mem::take(&mut cell)),
            ('\r', false) => {
                assert_eq!(it.next(), Some('\n'));
                row.push(std::mem::take(&mut cell));
                out.push(std::mem::take(&mut row));
            }
            (c, _) => cell.push(c),
        }
    }
    assert!(cell.is_empty() && row.is_empty(), "file ends with CRLF");
    out
}

#[test]
fn csv_order_and_names() {
    let names: Vec<_> = export_all(&corpus()).iter().map(|f| f.name).collect();
    assert_eq!(
        names,
        [
            "contacts.csv",
            "rx-group-lists.csv",
            "zones.csv",
            "channels.csv"
        ]
    );
}

#[test]
fn csv_contacts_rx_zones_identical() {
    let cp = corpus();
    assert_eq!(get(&cp, "contacts.csv"), CONTACTS);
    assert_eq!(get(&cp, "rx-group-lists.csv"), RX_LISTS);
    assert_eq!(get(&cp, "zones.csv"), ZONES);
}

#[test]
fn csv_channels_fm_dmr_rows_identical() {
    let cp = corpus();
    let (got, want) = (rows(&get(&cp, "channels.csv")), rows(CHANNELS));
    assert_eq!(got[0], want[0], "header");
    assert_eq!(got.len(), want.len());
    let mut plain = 0;
    for (e, (g, w)) in cp.channels.iter().zip(got[1..].iter().zip(&want[1..])) {
        if e.kind.is_none() {
            assert_eq!(g, w, "channel {}", e.channel.number);
            plain += 1;
        }
    }
    assert!(plain > 0);
    // untagged rows are byte-identical as text too
    if cp.channels.iter().all(|e| e.kind.is_none()) {
        assert_eq!(get(&cp, "channels.csv"), CHANNELS);
    }
}

#[test]
fn csv_channels_tagged_rows_owned_columns() {
    let cp = corpus();
    let (got, want) = (rows(&get(&cp, "channels.csv")), rows(CHANNELS));
    let head = &want[0];
    let mut tagged = 0;
    for (e, (g, w)) in cp.channels.iter().zip(got[1..].iter().zip(&want[1..])) {
        if e.kind.is_none() {
            continue;
        }
        tagged += 1;
        for (i, h) in head.iter().enumerate() {
            if PARAM_COLUMNS.contains(&h.as_str()) {
                assert_eq!(g[i], "", "{h} blank on tagged channel {}", e.channel.number);
            } else {
                assert_eq!(g[i], w[i], "{h} on channel {}", e.channel.number);
            }
        }
    }
    assert!(tagged > 0, "corpus has tagged channels");
    for h in PARAM_COLUMNS {
        assert!(head.iter().any(|x| x == h), "{h} is a real column");
    }
}

#[test]
fn csv_latin1_name() {
    let mut cp = corpus();
    cp.contacts[0].name = "Caf\u{e9} \u{a0}".to_string();
    let bytes = get(&cp, "contacts.csv");
    // U+00E9 is two UTF-8 bytes; a trailing NBSP is JS whitespace, so the cell is quoted
    let want = "\u{FEFF}Number,Name,ID,Call Type,Timeslot\r\n1,\"Caf\u{e9} \u{a0}\",91,Group,\r\n";
    assert!(bytes.starts_with(want.as_bytes()));
    assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
}

#[test]
fn csv_duplicate_name_uses_hash_n() {
    let mut cp = corpus();
    let dup = cp.contacts[1].name.clone();
    cp.contacts[0].name = dup;
    cp.contacts[2].name = "A|B".to_string();
    let text = String::from_utf8(get(&cp, "rx-group-lists.csv")).unwrap();
    // list 1 holds contacts 2, 5, 6 (TG9 Local, now shared by 1 and 2)
    assert!(
        text.contains("\r\n1,Local Net,#2|TG530 NZ|TG5300\r\n"),
        "{text}"
    );
    let text = String::from_utf8(get(&cp, "channels.csv")).unwrap();
    let row = text.lines().find(|l| l.starts_with("7,DMR TS1,")).unwrap();
    // channel 7's TX contact is contact 1 (unchanged); channel 8's is contact 3, now named "A|B"
    assert_eq!(row.split(',').nth(26), Some("TG91 World"));
    let row = text.lines().find(|l| l.starts_with("8,DMR TS2,")).unwrap();
    assert_eq!(row.split(',').nth(26), Some("#3"), "name with | uses #n");
    // a leading space is quoted too
    cp.contacts[0].name = " x".to_string();
    let text = String::from_utf8(get(&cp, "contacts.csv")).unwrap();
    assert!(text.lines().any(|l| l == "1,\" x\",91,Group,"), "{text}");
    // quotes and commas
    cp.contacts[0].name = "a,\"b\"".to_string();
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
