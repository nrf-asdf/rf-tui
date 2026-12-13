//! The cell-level CSV API (`columns`, `cell`, `set_cell`, the row actions) against the exporter and importer it is
//! built from, on the CSV conformance corpora.
use dm32_codeplug::Family;
use dm32_codeplug::csv::{
    CellError, Changed, CsvTable, ORDER, add_row, cell, columns, duplicate_row, export_all,
    import_all, import_table, is_locked, is_read_only, references, remove_row, renumber_table,
    rows, set_cell,
};
use dm32_codeplug::image::Image;
use dm32_codeplug::model::{Codeplug, EditError, Table, decode};
use dm32_codeplug::raw::{self, Number};

mod common;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

fn corpora() -> [(&'static str, Codeplug); 2] {
    [
        ("corpus", decode(&Image::from_bytes(CORPUS), Family::Fork)),
        (
            "modes-corpus",
            decode(&Image::from_bytes(MODES_CORPUS), Family::Fork),
        ),
    ]
}

fn exported(cp: &Codeplug) -> Vec<Vec<u8>> {
    export_all(cp).into_iter().map(|f| f.bytes).collect()
}

/// The exported file of table `t` (export_all is in `ORDER`).
fn table_rows(cp: &Codeplug, t: CsvTable) -> Vec<Vec<String>> {
    let i = ORDER.iter().position(|x| *x == t).unwrap();
    common::rows(&export_all(cp)[i].bytes)
}

fn idx(t: CsvTable, header: &str) -> usize {
    columns(t, Family::Fork)
        .iter()
        .position(|h| *h == header)
        .unwrap_or_else(|| panic!("no column {header}"))
}

/// RFC 4180 with every cell quoted.
fn csv_text(rows: &[Vec<String>]) -> String {
    let mut s = String::new();
    for r in rows {
        let cells: Vec<String> = r
            .iter()
            .map(|v| format!("\"{}\"", v.replace('"', "\"\"")))
            .collect();
        s.push_str(&cells.join(","));
        s.push_str("\r\n");
    }
    s
}

/// A row whose name is held by no other row and exports as itself (no `#n`).
fn unique_name_row(cp: &Codeplug, t: CsvTable) -> usize {
    let name = idx(t, "Name");
    let names: Vec<String> = (0..rows(cp, t)).map(|r| cell(cp, t, r, name)).collect();
    (0..names.len())
        .find(|&r| {
            let n = &names[r];
            !n.is_empty()
                && !n.contains('|')
                && !n.starts_with('#')
                && names.iter().filter(|x| *x == n).count() == 1
        })
        .unwrap_or_else(|| panic!("no uniquely named {t:?}"))
}

#[test]
fn cell_matches_export() {
    for (name, cp) in corpora() {
        for t in ORDER {
            let want = table_rows(&cp, t);
            assert_eq!(
                columns(t, Family::Fork),
                want[0].as_slice(),
                "{name} {t:?} headers"
            );
            assert_eq!(rows(&cp, t), want.len() - 1, "{name} {t:?} rows");
            for (r, row) in want[1..].iter().enumerate() {
                for (c, text) in row.iter().enumerate() {
                    assert_eq!(
                        &cell(&cp, t, r, c),
                        text,
                        "{name} {t:?} row {r} {}",
                        columns(t, Family::Fork)[c]
                    );
                }
            }
        }
    }
}

#[test]
fn unchanged_cell_is_no_op() {
    for (name, mut cp) in corpora() {
        let before = exported(&cp);
        let mut dangling = 0;
        for t in ORDER {
            for r in 0..rows(&cp, t) {
                for c in 0..columns(t, Family::Fork).len() {
                    if is_read_only(t, c, Family::Fork) {
                        continue;
                    }
                    let text = cell(&cp, t, r, c);
                    if text.split('|').any(|p| p.starts_with('#')) {
                        dangling += 1;
                    }
                    assert_eq!(
                        set_cell(&mut cp, t, r, c, &text),
                        Ok(Changed::No),
                        "{name} {t:?} row {r} {}",
                        columns(t, Family::Fork)[c]
                    );
                }
            }
        }
        assert!(exported(&cp) == before, "{name}: export changed");
        if name == "corpus" {
            assert!(dangling > 0, "the corpus's dangling APRS #2 was covered");
        }
    }
}

#[test]
fn set_cell_uses_importer_message() {
    let t = CsvTable::Channels;
    let rx = idx(t, "RX Frequency (MHz)");
    for (name, mut cp) in corpora() {
        let before = exported(&cp);
        // what import-csv reports for the same value in the same column
        let mut file = table_rows(&cp, t);
        file[1][rx] = "abc".into();
        let mut other = cp.clone();
        let res = import_table(&mut other, &csv_text(&file), Some(t)).unwrap();
        let p = res
            .problems
            .iter()
            .find(|p| p.column == "RX Frequency (MHz)" && p.row == 2)
            .expect("import reports the cell");
        let err = set_cell(&mut cp, t, 0, rx, "abc").unwrap_err();
        assert_eq!(err.key, p.code, "{name}");
        assert_eq!(
            err.text, "Not a frequency. Use MHz, for example 446.00625.",
            "{name}"
        );
        assert!(exported(&cp) == before, "{name}: codeplug changed");
    }
}

#[test]
fn member_list_refused_whole() {
    let (_, mut cp) = corpora().into_iter().next().unwrap();
    for (t, of) in [
        (CsvTable::Zones, CsvTable::Channels),
        (CsvTable::RxLists, CsvTable::Contacts),
    ] {
        assert!(rows(&cp, t) > 0, "{t:?}");
        let col = idx(
            t,
            if t == CsvTable::Zones {
                "Channels"
            } else {
                "Contacts"
            },
        );
        let good = cell(&cp, of, unique_name_row(&cp, of), idx(of, "Name"));
        let before = exported(&cp);
        let err: CellError = set_cell(&mut cp, t, 0, col, &format!("{good}|NoSuchRecord"))
            .expect_err("one unknown part refuses the cell");
        assert_eq!(err.key, "unknown_ref", "{t:?}");
        assert!(err.text.contains("NoSuchRecord"), "{t:?}: {}", err.text);
        assert!(exported(&cp) == before, "{t:?}: changed");
        // every part resolving: the list is set
        assert_eq!(
            set_cell(&mut cp, t, 0, col, &format!("{good}|{good}")),
            Ok(Changed::Yes),
            "{t:?}"
        );
        assert_eq!(cell(&cp, t, 0, col), format!("{good}|{good}"), "{t:?}");
    }
}

#[test]
fn set_cell_matches_import_csv() {
    let t = CsvTable::Channels;
    let col = idx(t, "TX Contact");
    for (name, cp) in corpora() {
        let contact = cell(
            &cp,
            CsvTable::Contacts,
            unique_name_row(&cp, CsvTable::Contacts),
            idx(CsvTable::Contacts, "Name"),
        );
        let mut by_cell = cp.clone();
        assert_eq!(
            set_cell(&mut by_cell, t, 0, col, &contact),
            Ok(Changed::Yes),
            "{name}"
        );
        let mut by_import = cp.clone();
        let mut files: Vec<(String, String)> = export_all(&cp)
            .into_iter()
            .map(|f| (f.name.to_string(), String::from_utf8(f.bytes).unwrap()))
            .collect();
        let ch = files.iter_mut().find(|f| f.0 == "channels.csv").unwrap();
        let mut file = common::rows(ch.1.as_bytes());
        file[1][col] = contact.clone();
        ch.1 = csv_text(&file);
        import_all(&mut by_import, &files);
        assert!(
            exported(&by_cell) == exported(&by_import),
            "{name}: set_cell and import-csv differ"
        );
        assert_eq!(cell(&by_cell, t, 0, col), contact, "{name}");
    }
}

/// views.js `rxFreq` (line 57): an RX frequency in a receive-only band makes an own-frequency channel receive only,
/// TX on RX; in the low FM band (model.js `applyLowFm`) the channel also becomes plain FM.
#[test]
fn low_fm_rule_applies() {
    let t = CsvTable::Channels;
    let (rx, tx, mode, rx_only) = (
        idx(t, "RX Frequency (MHz)"),
        idx(t, "TX Frequency (MHz)"),
        idx(t, "Mode"),
        idx(t, "RX Only"),
    );
    let mut cp = decode(&Image::blank(), Family::Fork);
    let r = add_row(&mut cp, t).unwrap();
    set_cell(&mut cp, t, r, mode, "DMR").unwrap();
    set_cell(&mut cp, t, r, tx, "440").unwrap();
    assert_eq!(cell(&cp, t, r, rx_only), "No");

    // the air band: receive only, TX on RX, the mode kept
    set_cell(&mut cp, t, r, rx, "118.1").unwrap();
    assert_eq!(cell(&cp, t, r, mode), "DMR");
    assert_eq!(cell(&cp, t, r, rx_only), "Yes");
    assert_eq!(cell(&cp, t, r, tx), cell(&cp, t, r, rx));

    // the low FM band: plain FM as well
    set_cell(&mut cp, t, r, rx_only, "No").unwrap();
    set_cell(&mut cp, t, r, tx, "440").unwrap();
    set_cell(&mut cp, t, r, rx, "70.5").unwrap();
    assert_eq!(cell(&cp, t, r, rx), "70.500");
    assert_eq!(cell(&cp, t, r, tx), "70.500");
    assert_eq!(cell(&cp, t, r, mode), "FM");
    assert_eq!(cell(&cp, t, r, rx_only), "Yes");

    // a kind channel with its own frequencies becomes plain FM too
    let k = add_row(&mut cp, t).unwrap();
    set_cell(&mut cp, t, k, mode, "YSF").unwrap();
    assert_eq!(cell(&cp, t, k, mode), "YSF");
    set_cell(&mut cp, t, k, rx, "77").unwrap();
    assert_eq!(cell(&cp, t, k, mode), "FM");
    assert_eq!(cell(&cp, t, k, rx_only), "Yes");

    // outside the bands nothing else changes
    let p = add_row(&mut cp, t).unwrap();
    set_cell(&mut cp, t, p, tx, "440").unwrap();
    set_cell(&mut cp, t, p, rx, "430").unwrap();
    assert_eq!(cell(&cp, t, p, tx), "440.000");
    assert_eq!(cell(&cp, t, p, rx_only), "No");
}

#[test]
fn number_is_read_only() {
    for t in ORDER {
        for c in 0..columns(t, Family::Fork).len() {
            assert_eq!(
                is_read_only(t, c, Family::Fork),
                columns(t, Family::Fork)[c] == "Number",
                "{t:?} {c}"
            );
        }
    }
    let (_, mut cp) = corpora().into_iter().next().unwrap();
    let t = CsvTable::Channels;
    let n = idx(t, "Number");
    assert!(is_read_only(t, n, Family::Fork));
    let before = exported(&cp);
    let err = set_cell(&mut cp, t, 0, n, "999").unwrap_err();
    assert_eq!(err.key, "read_only");
    assert!(exported(&cp) == before);
}

#[test]
fn remove_row_cascades() {
    let (_, mut cp) = corpora().into_iter().next().unwrap();
    let ch = CsvTable::Channels;
    let co = CsvTable::Contacts;
    let tx = idx(ch, "TX Contact");
    let cname = idx(co, "Name");
    // a channel whose TX contact is a uniquely named contact
    let (r, crow) = (0..rows(&cp, ch))
        .find_map(|r| {
            let name = cell(&cp, ch, r, tx);
            let hits: Vec<usize> = (0..rows(&cp, co))
                .filter(|&k| !name.is_empty() && cell(&cp, co, k, cname) == name)
                .collect();
            (hits.len() == 1).then(|| (r, hits[0]))
        })
        .expect("a channel with a TX contact");
    let number = cell(&cp, ch, r, idx(ch, "Number"));
    let refs = references(&cp, co, crow);
    assert!(
        refs.contains(&format!("channel {number} TX Contact")),
        "{refs:?}"
    );
    let n_contacts = rows(&cp, co);
    remove_row(&mut cp, co, crow).unwrap();
    assert_eq!(rows(&cp, co), n_contacts - 1);
    assert_eq!(cell(&cp, ch, r, tx), "");

    // a zone member: removing the channel takes it out of the zone
    let z = CsvTable::Zones;
    let zc = idx(z, "Channels");
    let zone_name = cell(&cp, z, 0, idx(z, "Name"));
    let row = unique_name_row(&cp, ch);
    let chan = cell(&cp, ch, row, idx(ch, "Name"));
    set_cell(&mut cp, z, 0, zc, &chan).unwrap();
    let refs = references(&cp, ch, row);
    assert!(
        refs.contains(&format!("zone {zone_name} member")),
        "{refs:?}"
    );
    remove_row(&mut cp, ch, row).unwrap();
    assert_eq!(cell(&cp, z, 0, zc), "");
    assert!(references(&cp, z, 0).is_empty());
    remove_row(&mut cp, z, 0).unwrap();
}

#[test]
fn renumber_table_compacts() {
    let t = CsvTable::Channels;
    let num = idx(t, "Number");
    let mut cp = decode(&Image::blank(), Family::Fork);
    for _ in 0..3 {
        add_row(&mut cp, t).unwrap();
    }
    let z = add_row(&mut cp, CsvTable::Zones).unwrap();
    let zc = idx(CsvTable::Zones, "Channels");
    set_cell(
        &mut cp,
        CsvTable::Zones,
        z,
        zc,
        "Channel 3|Channel 1|Channel 2",
    )
    .unwrap();
    cp.renumber(Table::Channels, 3, 9).unwrap();
    cp.renumber(Table::Channels, 2, 5).unwrap();
    let nums = |cp: &Codeplug| {
        (0..rows(cp, t))
            .map(|r| cell(cp, t, r, num))
            .collect::<Vec<_>>()
    };
    assert_eq!(nums(&cp), ["1", "5", "9"]);
    assert_eq!(cp.zones()[z].channels(), [9, 1, 5]);

    renumber_table(&mut cp, t).unwrap();
    assert_eq!(nums(&cp), ["1", "2", "3"]);
    assert_eq!(cp.zones()[z].channels(), [3, 1, 2]);
    assert_eq!(
        cell(&cp, CsvTable::Zones, z, zc),
        "Channel 3|Channel 1|Channel 2"
    );

    // number order, not model order: a record numbered below the others comes first
    cp.renumber(Table::Channels, 1, 7).unwrap();
    renumber_table(&mut cp, t).unwrap();
    assert_eq!(nums(&cp), ["1", "2", "3"]);
    let names: Vec<String> = (0..3).map(|r| cell(&cp, t, r, idx(t, "Name"))).collect();
    assert_eq!(names, ["Channel 2", "Channel 3", "Channel 1"]);
    assert_eq!(
        cell(&cp, CsvTable::Zones, z, zc),
        "Channel 3|Channel 1|Channel 2"
    );

    // zones have no numbers
    let before = exported(&cp);
    renumber_table(&mut cp, CsvTable::Zones).unwrap();
    assert!(exported(&cp) == before);
}

#[test]
fn add_and_duplicate() {
    let mut cp = decode(&Image::blank(), Family::Fork);
    for (t, first, second) in [
        (CsvTable::Channels, "Channel 1", "Channel 2"),
        (CsvTable::Contacts, "Contact 1", "Contact 2"),
        (CsvTable::Zones, "Zone 1", "Zone 2"),
        (CsvTable::RxLists, "RX List 1", "RX List 2"),
        (CsvTable::DtmfContacts, "DTMF 1", "DTMF 2"),
        (CsvTable::Aprs, "APRS", "APRS"),
    ] {
        let name = idx(t, "Name");
        let before = rows(&cp, t);
        let r = add_row(&mut cp, t).unwrap();
        assert_eq!(r, before, "{t:?}");
        assert_eq!(cell(&cp, t, r, name), first, "{t:?}");
        let r2 = add_row(&mut cp, t).unwrap();
        assert_eq!(cell(&cp, t, r2, name), second, "{t:?}");
    }
    let c = CsvTable::Contacts;
    assert_eq!(cell(&cp, c, 0, idx(c, "ID")), "9");
    assert_eq!(cell(&cp, c, 0, idx(c, "Number")), "1");
    assert_eq!(cell(&cp, c, 1, idx(c, "Number")), "2");
    let a = CsvTable::Aprs;
    assert_eq!(cell(&cp, a, 0, idx(a, "SSID")), "7");
    assert_eq!(cell(&cp, a, 0, idx(a, "Path 1")), "WIDE1-1");
    assert_eq!(cell(&cp, CsvTable::DtmfContacts, 0, 2), "0");
    let ch = CsvTable::Channels;
    assert_eq!(cell(&cp, ch, 0, idx(ch, "RX Frequency (MHz)")), "446.00625");

    // duplicate: every column but Number (and the name, which the web app marks " +")
    for (name, mut cp) in corpora() {
        for t in ORDER {
            for r in 0..rows(&cp, t).min(4) {
                let d = duplicate_row(&mut cp, t, r).unwrap();
                assert_eq!(d, rows(&cp, t) - 1);
                for c in 0..columns(t, Family::Fork).len() {
                    let (h, want, got) = (
                        columns(t, Family::Fork)[c],
                        cell(&cp, t, r, c),
                        cell(&cp, t, d, c),
                    );
                    match h {
                        "Number" => assert_ne!(got, want, "{name} {t:?} {r}"),
                        "Name" => {
                            let max = if t == CsvTable::Aprs { 8 } else { 16 };
                            let units: Vec<u16> =
                                format!("{want} +").encode_utf16().take(max).collect();
                            let want = String::from_utf16_lossy(&units);
                            assert_eq!(got, want, "{name} {t:?} {r}");
                        }
                        _ => assert_eq!(got, want, "{name} {t:?} {r} {h}"),
                    }
                }
            }
        }
    }
}

/// views.js's RX column: a simplex channel stays simplex (TX follows RX when they were the same); a split one keeps
/// its TX.
#[test]
fn simplex_tx_follows_rx() {
    let t = CsvTable::Channels;
    let (rx, tx) = (idx(t, "RX Frequency (MHz)"), idx(t, "TX Frequency (MHz)"));
    let mut cp = decode(&Image::blank(), Family::Fork);
    let r = add_row(&mut cp, t).unwrap();
    assert_eq!(cell(&cp, t, r, tx), cell(&cp, t, r, rx));
    set_cell(&mut cp, t, r, rx, "430").unwrap();
    assert_eq!(cell(&cp, t, r, rx), "430.000");
    assert_eq!(cell(&cp, t, r, tx), "430.000");
    set_cell(&mut cp, t, r, tx, "440").unwrap();
    set_cell(&mut cp, t, r, rx, "435").unwrap();
    assert_eq!(cell(&cp, t, r, tx), "440.000");
    // a refused RX changes nothing
    let before = exported(&cp);
    assert!(set_cell(&mut cp, t, r, rx, "abc").is_err());
    assert!(exported(&cp) == before);
}

/// Each lock: `is_locked` gives the reason, a new value is refused with key `read_only` and that reason and the
/// codeplug unchanged, the cell's own text is `Changed::No`.
fn assert_locked(cp: &mut Codeplug, r: usize, header: &str, other: &str, why: &str) {
    let t = CsvTable::Channels;
    let c = idx(t, header);
    assert_eq!(is_locked(cp, t, r, c).as_deref(), Some(why), "{header}");
    let before = exported(cp);
    let err = set_cell(cp, t, r, c, other).expect_err(header);
    assert_eq!(
        err,
        CellError {
            key: "read_only",
            text: why.to_string()
        },
        "{header}"
    );
    assert!(exported(cp) == before, "{header}: changed");
    let own = cell(cp, t, r, c);
    assert_eq!(set_cell(cp, t, r, c, &own), Ok(Changed::No), "{header}");
}

/// views.js: a low-FM channel's TX, Mode and RX Only are read-only (its RX is not).
#[test]
fn low_fm_channel_locks() {
    let t = CsvTable::Channels;
    let mut cp = decode(&Image::blank(), Family::Fork);
    let r = add_row(&mut cp, t).unwrap();
    for c in 0..columns(t, Family::Fork).len() {
        assert_eq!(
            is_locked(&cp, t, r, c),
            None,
            "{}",
            columns(t, Family::Fork)[c]
        );
    }
    set_cell(&mut cp, t, r, idx(t, "RX Frequency (MHz)"), "70.5").unwrap();
    assert_locked(
        &mut cp,
        r,
        "TX Frequency (MHz)",
        "440",
        "TX follows RX on a low-FM channel.",
    );
    assert_locked(&mut cp, r, "Mode", "DMR", "A low-FM channel is always FM.");
    assert_locked(
        &mut cp,
        r,
        "RX Only",
        "No",
        "A low-FM channel is always receive only.",
    );
    let rx = idx(t, "RX Frequency (MHz)");
    assert_eq!(is_locked(&cp, t, r, rx), None);
    // out of the band, unlocked again
    set_cell(&mut cp, t, r, rx, "430").unwrap();
    for c in 0..columns(t, Family::Fork).len() {
        assert_eq!(
            is_locked(&cp, t, r, c),
            None,
            "{}",
            columns(t, Family::Fork)[c]
        );
    }
    // only channels lock
    for tt in ORDER {
        if tt != t && rows(&cp, tt) > 0 {
            assert_eq!(is_locked(&cp, tt, 0, 0), None);
        }
    }
}

/// views.js `own`: a channel of a kind without frequencies of its own (T3: its system's) has RX and TX read-only.
#[test]
fn trunked_channel_locks_frequencies() {
    let t = CsvTable::Channels;
    let mut cp = decode(&Image::blank(), Family::Fork);
    let r = add_row(&mut cp, t).unwrap();
    set_cell(&mut cp, t, r, idx(t, "Mode"), "T3").unwrap();
    assert_eq!(cell(&cp, t, r, idx(t, "Mode")), "T3");
    let why = "A trunked channel uses its system's frequencies.";
    assert_locked(&mut cp, r, "RX Frequency (MHz)", "430", why);
    assert_locked(&mut cp, r, "TX Frequency (MHz)", "430", why);
    assert_eq!(is_locked(&cp, t, r, idx(t, "Mode")), None);
}

/// renumber_table refuses, the codeplug unchanged, when compacting would put a record on a number a reference to no
/// record holds (the corpus's channel APRS `#2`: APRS 1, 3, 4 would become 1, 2, 3), and when the table holds more
/// records than numbers.
#[test]
fn renumber_table_refusals() {
    let (_, mut cp) = corpora().into_iter().next().unwrap();
    let a = CsvTable::Aprs;
    let nums: Vec<String> = (0..rows(&cp, a)).map(|r| cell(&cp, a, r, 0)).collect();
    assert_eq!(nums, ["1", "3", "4"]);
    let before = exported(&cp);
    assert_eq!(
        renumber_table(&mut cp, a),
        Err(EditError::Dangling {
            table: Table::Aprs,
            number: 2
        })
    );
    assert!(exported(&cp) == before);

    // nine APRS configurations, eight numbers
    let mut cp = decode(&Image::blank(), Family::Fork);
    for _ in 0..8 {
        add_row(&mut cp, a).unwrap();
    }
    assert_eq!(
        add_row(&mut cp, a),
        Err(EditError::NoFreeNumber { table: Table::Aprs })
    );
    let extra = cp.aprs()[0].clone();
    raw::tables(&mut cp).aprs.push(extra);
    raw::tables(&mut cp).aprs[8].set_number(0);
    let before = exported(&cp);
    assert_eq!(
        renumber_table(&mut cp, a),
        Err(EditError::NoFreeNumber { table: Table::Aprs })
    );
    assert!(exported(&cp) == before);
}

/// A number two channels share means the first (decode and the exporter resolve it so): removing the first holder
/// clears the references (and `references` lists them); removing the later one clears nothing.
#[test]
fn remove_row_with_a_shared_number() {
    let t = CsvTable::Channels;
    let (_, base) = corpora().into_iter().next().unwrap();
    let zone = base
        .zones()
        .iter()
        .position(|z| z.channels().contains(&5))
        .expect("a zone holding channel 5");
    let zone_name = base.zones()[zone].name.clone();
    let i = base
        .channels()
        .iter()
        .position(|e| e.channel.number() == 1)
        .unwrap();
    let j = base
        .channels()
        .iter()
        .position(|e| e.channel.number() == 5)
        .unwrap();
    let mut shared = base.clone();
    raw::tables(&mut shared).channels[i].channel.set_number(5);
    let (first, later) = (i.min(j), i.max(j));
    let fives = |cp: &Codeplug| -> usize {
        cp.zones()
            .iter()
            .map(|z| z.channels().iter().filter(|&&c| c == 5).count())
            .sum()
    };
    assert!(fives(&shared) > 0);

    // the later holder: nothing refers to it as its own
    let mut cp = shared.clone();
    assert!(references(&cp, t, later).is_empty());
    let n = rows(&cp, t);
    remove_row(&mut cp, t, later).unwrap();
    assert_eq!(rows(&cp, t), n - 1);
    assert_eq!(fives(&cp), fives(&shared));

    // the first holder: its references go, though the later one still holds 5
    let mut cp = shared.clone();
    let refs = references(&cp, t, first);
    assert!(
        refs.contains(&format!("zone {zone_name} member")),
        "{refs:?}"
    );
    remove_row(&mut cp, t, first).unwrap();
    assert_eq!(rows(&cp, t), n - 1);
    assert_eq!(fives(&cp), 0);
    assert!(cp.channels().iter().any(|e| e.channel.number() == 5));
}
