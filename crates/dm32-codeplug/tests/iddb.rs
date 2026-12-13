//! The format C DMR ID database (`dm32_codeplug::iddb`) against the firmware tree at the pinned commit: texts as the
//! web editor's `iddb.js` `clean` gives them, bytes and read-back as its `tools/iddb_write.py` `encode_c` and
//! `tools/iddb_read.py` give them for those texts, and `iddb.js`'s own encoder where `encode_c` misplaces a section;
//! through the vectors `conformance/iddb-regen.sh` wrote from synthetic records (`conformance/iddb-synthetic.py`),
//! and against the radio's lookup rules (`core/codeplug/dmr_iddb.c`, iddb-compact.md 3 and 5). SYNTHETIC ONLY: no
//! RadioID data here, ever.
//!
//! Two tests need more than the committed vectors and skip with a message without it:
//! - `oracle_live_matches_vectors`: the firmware tree at UPSTREAM.lock's `[radiofoundry]` commit
//!   (`DM32_FIRMWARE_DIR`, default `~/Projects/github.com/donttellmeimcute/DM32-nxdn-p25/build/current`),
//!   `python3` and `node`; it runs `iddb-regen.sh --check`.
//! - `radioid_csv_matches_oracle`: also `DM32_RADIOID_CSV`, a RadioID `user.csv` kept outside the repo, piped to
//!   the oracles. It prints counts only, never a record.

use dm32_codeplug::iddb::{
    self, AREA1, AREA1_SIZE, AREA2, DM32_OPENFW_END, Database, IddbError, PAGE, Record, clean,
    decode, decode_in, encode_c, place, records_from_radioid_csv,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const PHYS: u32 = 0x700000;

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/iddb")
        .join(name)
}

fn fixture(name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(fixture_path(name)).unwrap()).unwrap()
}

fn records_of(v: &Value) -> Vec<Record> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| Record {
            id: r["id"].as_u64().unwrap() as u32,
            text: r["text"].as_str().unwrap().into(),
        })
        .collect()
}

fn set(name: &str) -> (Vec<Record>, Value) {
    (
        records_of(&fixture(&format!("{name}.records.json"))),
        fixture(&format!("{name}.oracle.json")),
    )
}

/// The rule of iddb-synthetic.py `dictmax`.
fn dictmax_records() -> Vec<Record> {
    (0..34000u32)
        .map(|i| Record {
            id: 100000 + 7 * i,
            text: format!("Q{i:05} Fn{:05}abc Ct{:05}xyz", i / 2, i / 2),
        })
        .collect()
}

/// Like dictmax with 24-character names and towns: the dictionary's strings run past database offset 0x40000.
fn crossing_records() -> Vec<Record> {
    (0..34000u32)
        .map(|i| Record {
            id: 100000 + 7 * i,
            text: format!(
                "Q{i:05} Fn{:05}abcdefghijklmn Ct{:05}opqrstuvwxyz",
                i / 2,
                i / 2
            ),
        })
        .collect()
}

type Flash = BTreeMap<u32, [u8; PAGE]>;

fn flash(placed: &[(u32, [u8; PAGE])]) -> Flash {
    placed.iter().cloned().collect()
}

/// A read callback over placed pages: image address, length; 0xFF where nothing was put.
fn reader(f: &Flash) -> impl Fn(u32, usize) -> Vec<u8> + '_ {
    move |a, n| {
        (0..n as u32)
            .map(|k| {
                let x = a + k;
                f.get(&(x - x % PAGE as u32))
                    .map_or(0xFF, |p| p[(x % PAGE as u32) as usize])
            })
            .collect()
    }
}

fn oracle_blocks(o: &Value) -> Vec<(u32, Vec<u8>)> {
    o["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b[0].as_u64().unwrap() as u32, hex(b[1].as_str().unwrap())))
        .collect()
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn oracle_records(o: &Value) -> Vec<Record> {
    o["decoded"]["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| Record {
            id: r[0].as_u64().unwrap() as u32,
            text: r[1].as_str().unwrap().into(),
        })
        .collect()
}

fn le(b: &[u8]) -> u32 {
    b.iter().rev().fold(0, |v, &x| v << 8 | x as u32)
}

/// Pages placed for the DM-32 (openfw_end 0xF00000).
fn placed(db: &Database) -> Vec<(u32, [u8; PAGE])> {
    place(db, DM32_OPENFW_END).expect("fits the DM-32")
}

fn digest(placed: &[(u32, [u8; PAGE])]) -> String {
    let mut h = Sha256::new();
    for (a, p) in placed {
        h.update(a.to_le_bytes());
        h.update(p);
    }
    format!("{:x}", h.finalize())
}

fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    (0..a.len().max(b.len())).find(|&i| a.get(i) != b.get(i))
}

fn assert_matches_oracle(name: &str, recs: &[Record], o: &Value) {
    let db = encode_c(recs).unwrap();
    let ours = placed(&db);
    let theirs = oracle_blocks(o);
    let ours_addrs: Vec<u32> = ours.iter().map(|p| p.0).collect();
    let their_addrs: Vec<u32> = theirs.iter().map(|p| p.0).collect();
    assert_eq!(ours_addrs, their_addrs, "{name}: block addresses");
    for ((a, p), (_, q)) in ours.iter().zip(&theirs) {
        assert!(
            p[..] == q[..],
            "{name}: block {a:#x} differs from iddb_write.encode_c at byte {:?}",
            first_difference(p, q)
        );
    }
    assert_eq!(db.size(), ours.len() * PAGE, "{name}: size");
    assert_eq!(
        db.count() as u64,
        o["decoded"]["count"].as_u64().unwrap(),
        "{name}: count"
    );
}

#[test]
fn encode_matches_oracle() {
    let (recs, o) = set("synthetic");
    assert!(
        recs.len() > 5000,
        "5,000 records plus duplicates and IDs out of range"
    );
    assert_matches_oracle("synthetic", &recs, &o);
    // what the set is for: a dictionary past 128 entries (two-byte codes), several pages, every LEB128 length
    let db = encode_c(&recs).unwrap();
    let h = &db.pages[0];
    assert!(le(&h[22..24]) > 128, "two-byte dictionary codes");
    assert!(le(&h[20..22]) > 8, "several record pages");
    let mut ids: Vec<u32> = db.records().iter().map(|r| r.id).collect();
    ids.dedup();
    let gaps: Vec<u32> = ids.windows(2).map(|w| w[1] - w[0]).collect();
    for bits in [7, 14, 21] {
        assert!(
            gaps.iter().any(|&g| g >= 1 << bits),
            "a gap of at least 2^{bits}"
        );
    }
    for name in ["unicode", "edges"] {
        let (recs, o) = set(name);
        assert_matches_oracle(name, &recs, &o);
    }
}

#[test]
fn dictmax_matches_oracle_digest() {
    let o = fixture("dictmax.oracle.json");
    let db = encode_c(&dictmax_records()).unwrap();
    assert_eq!(
        le(&db.pages[0][22..24]),
        16512,
        "the dictionary stops at 16,512 entries"
    );
    let ours = placed(&db);
    let addrs: Vec<u64> = ours.iter().map(|p| p.0 as u64).collect();
    let theirs: Vec<u64> = o["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_u64().unwrap())
        .collect();
    assert_eq!(addrs, theirs);
    assert_eq!(digest(&ours), o["blocks_sha256"].as_str().unwrap());
    let f = flash(&ours);
    let d = decode(reader(&f)).unwrap();
    let back: Vec<(u32, String)> = d
        .records()
        .unwrap()
        .into_iter()
        .map(|r| (r.id, r.text))
        .collect();
    let json = serde_json::to_string(&back).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(json.as_bytes())),
        o["decoded"]["records_sha256"].as_str().unwrap()
    );
}

#[test]
fn clean_matches_oracle_on_unicode() {
    for name in ["unicode", "synthetic", "edges"] {
        let (recs, o) = set(name);
        let want = o["clean"].as_array().unwrap();
        assert_eq!(recs.len(), want.len());
        for (k, (r, w)) in recs.iter().zip(want).enumerate() {
            assert_eq!(clean(&r.text), w.as_str().unwrap(), "{name} record {k}");
        }
    }
    // the cases the unicode set is for, spelled out
    for (raw, want) in [
        ("José García", "Jose Garcia"),
        ("e\u{301}mile", "emile"),
        ("Søren Øster", "Soren Oster"),
        ("Łukasz", "Lukasz"),
        ("Straße", "Strasse"),
        ("Ægir Þór Œuvre ı ð", "AEgir Thor OEuvre i d"),
        ("x\u{5b0}y\u{591}z", "x y z"),
        ("a\u{34f}b c\u{20dd}d", "ab c d"),
        ("Иван 李", ""),
        ("ﬁnal", "nal"),
        ("smile 😀 ok", "smile ok"),
        ("  lots   of   space  ", "lots of space"),
        ("a.b.c. d..e", "a.b.c. d..e"),
    ] {
        assert_eq!(clean(raw), want, "{raw:?}");
    }
}

#[test]
fn decode_round_trips() {
    for name in ["synthetic", "unicode", "edges"] {
        let (recs, o) = set(name);
        let want = oracle_records(&o);
        // our bytes, and the oracle's bytes, read the same way
        let ours = flash(&placed(&encode_c(&recs).unwrap()));
        let theirs: Flash = oracle_blocks(&o)
            .into_iter()
            .map(|(a, b)| (a, b.try_into().unwrap()))
            .collect();
        for f in [&ours, &theirs] {
            let d = decode(reader(f)).unwrap();
            assert_eq!(d.format(), Some('C'), "{name}");
            assert_eq!(d.count() as usize, want.len(), "{name}");
            assert_eq!(d.records().unwrap(), want, "{name}: every record");
            for r in &want {
                assert_eq!(
                    d.lookup(r.id).as_deref(),
                    Some(r.text.as_str()),
                    "{name}: lookup {}",
                    r.id
                );
            }
        }
    }
}

/// A small database for the lookup rules: four records on one page, a dictionary of two entries.
fn small() -> (Database, Flash) {
    let recs = vec![
        Record {
            id: 100,
            text: "AA1A Annabelle Townsville".into(),
        },
        Record {
            id: 105,
            text: "BB2B Bob Townsville".into(),
        },
        Record {
            id: 300,
            text: "CC3C".into(),
        },
        Record {
            id: 70000,
            text: "DD4D Annabelle".into(),
        },
    ];
    let db = encode_c(&recs).unwrap();
    let f = flash(&placed(&db));
    (db, f)
}

fn lookup(f: &Flash, id: u32) -> Option<String> {
    decode(reader(f)).unwrap().lookup(id)
}

fn format(f: &Flash) -> Option<char> {
    decode(reader(f)).unwrap().format()
}

/// The first record page's image address and the database's header address.
fn first_record_page(f: &Flash) -> u32 {
    AREA1 + le(&f[&AREA1][6..8]) * PAGE as u32
}

#[test]
fn lookup_matches_radio_rules() {
    let (_, f) = small();
    assert_eq!(format(&f), Some('C'));
    assert_eq!(
        lookup(&f, 100).as_deref(),
        Some("AA1A Annabelle Townsville")
    );
    assert_eq!(lookup(&f, 300).as_deref(), Some("CC3C"));
    assert_eq!(lookup(&f, 70000).as_deref(), Some("DD4D Annabelle"));
    // absent: 0, below the first ID, between two, past the last
    for id in [0, 1, 99, 101, 104, 299, 69999, 70001, 0xFFFFFF] {
        assert_eq!(lookup(&f, id), None, "{id}");
    }

    // the header (3.1, dmr_iddb.c compact_init): any check failing is no database
    type Mutate = fn(&mut [u8; PAGE]);
    let header_cases: [(&str, Mutate); 11] = [
        ("tag", |h| h[0] = b'X'),
        ("byte 3 under 0x4A", |h| h[3] = 1),
        ("version 2", |h| h[4] = 2),
        ("no records", |h| h[8..12].fill(0)),
        ("over 0x400000 records", |h| {
            h[8..12].copy_from_slice(&0x400001u32.to_le_bytes())
        }),
        ("no index entries", |h| h[20..22].fill(0)),
        ("dictionary over 16,512", |h| {
            h[22..24].copy_from_slice(&16513u16.to_le_bytes())
        }),
        ("size not whole pages", |h| h[12] = 1),
        ("index in page 0", |h| h[16..20].fill(0)),
        ("table past size", |h| {
            h[24..28].copy_from_slice(&0x100000u32.to_le_bytes())
        }),
        ("strings in page 0", |h| h[28..32].fill(0)),
    ];
    for (what, f_) in header_cases {
        let mut g = f.clone();
        f_(g.get_mut(&AREA1).unwrap());
        assert_eq!(format(&g), None, "{what}");
        assert_eq!(lookup(&g, 100), None, "{what}");
    }
    // size past the radio's room: the same bytes are no database on a radio with less flash
    let tiny = decode_in(reader(&f), PHYS + AREA1 + 2 * PAGE as u32).unwrap();
    assert_eq!((tiny.format(), tiny.lookup(100)), (None, None));

    // a record page (3.4, 5): a token the radio stops at, a five-byte LEB128, a code past the dictionary
    let rp = first_record_page(&f);
    let mut g = f.clone();
    g.get_mut(&rp).unwrap()[3] = 0xF1; // record 1's first token (its ID 100 is one byte)
    assert_eq!(lookup(&g, 100), None, "a token over 0xF0");
    assert_eq!(
        lookup(&g, 105),
        None,
        "tokens are read through: the bad one before it stops the page"
    );
    let mut g = f.clone();
    g.get_mut(&rp).unwrap()[2..7].copy_from_slice(&[0x80, 0x80, 0x80, 0x80, 0x00]);
    assert_eq!(lookup(&g, 100), None, "an ID of five LEB128 bytes");
    let mut g = f.clone();
    assert_eq!(le(&g[&AREA1][22..24]), 2, "Annabelle and Townsville");
    let p = g.get_mut(&rp).unwrap();
    // record 1: ID (1 byte), AA1A as a literal (0xC4 and 3 bytes), then the codes of Annabelle (0) and Townsville (1)
    assert_eq!((p[3], p[7], p[8]), (0xC4, 0, 1));
    p[7] = 2;
    assert_eq!(lookup(&g, 100), None, "a code past the dictionary");
    assert_eq!(
        lookup(&g, 105).as_deref(),
        Some("BB2B Bob Townsville"),
        "only the text of the record found is read"
    );
    // a dictionary string's length byte of 0 or over 48
    for bad in [0u8, 49] {
        let mut g = f.clone();
        let strings = AREA1 + le(&g[&AREA1][28..32]);
        g.get_mut(&strings).unwrap()[0] = bad;
        let d = decode(reader(&g)).unwrap();
        let broken = [100, 105, 300, 70000]
            .iter()
            .filter(|&&id| d.lookup(id).is_none())
            .count();
        assert!(broken >= 1, "length byte {bad}");
    }
}

/// 6-bit packed text, as format N stores it (open-firmware-cps.md 7.5).
fn pack6(text: &str, chars: usize) -> Vec<u8> {
    const A: &str = " 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz.";
    let t: Vec<u8> = text
        .bytes()
        .chain(std::iter::repeat(b' '))
        .take(chars)
        .collect();
    let mut out = vec![0u8; (6 * chars).div_ceil(8)];
    for (j, c) in t.iter().enumerate() {
        let v = A.find(*c as char).unwrap();
        for k in 0..6 {
            if v & (0x20 >> k) != 0 {
                out[(6 * j + k) / 8] |= 0x80 >> ((6 * j + k) % 8);
            }
        }
    }
    out
}

#[test]
fn format_n_is_read_as_the_radio_does() {
    // qdmr's 32-character records (27 bytes), three of them
    let mut f: Flash = BTreeMap::new();
    let mut page = [0xFF; PAGE];
    page[..12].copy_from_slice(&[b'I', b'd', b'N', 27 + 0x4A, b'0', b'0', b'1', 0, 3, 0, 0, 0]);
    for (k, (id, text)) in [
        (1234567u32, "ZL1AB Ann"),
        (1234568, "ZL1CD Bob Town"),
        (2000000, ""),
    ]
    .iter()
    .enumerate()
    {
        let r = 12 + 27 * k;
        page[r..r + 3].copy_from_slice(&id.to_le_bytes()[..3]);
        page[r + 3..r + 27].copy_from_slice(&pack6(text, 32));
    }
    f.insert(AREA1, page);
    let d = decode(reader(&f)).unwrap();
    assert_eq!((d.format(), d.count()), (Some('N'), 3));
    assert_eq!(d.lookup(1234567).as_deref(), Some("ZL1AB Ann"));
    assert_eq!(d.lookup(1234568).as_deref(), Some("ZL1CD Bob Town"));
    assert_eq!(d.lookup(2000000).as_deref(), Some(""));
    assert_eq!(d.lookup(1234566), None);
    assert_eq!(d.records().unwrap().len(), 3);
    // nothing at all: no database
    let blank = BTreeMap::new();
    let none = decode(reader(&blank)).unwrap();
    assert_eq!(
        (none.format(), none.count(), none.lookup(1234567)),
        (None, 0, None)
    );
}

#[test]
fn place_splits_areas() {
    let db = encode_c(&dictmax_records()).unwrap();
    assert!(db.pages.len() > 64);
    let p = placed(&db);
    assert_eq!(p.len(), db.pages.len());
    for (k, (a, page)) in p.iter().enumerate() {
        let off = (k * PAGE) as u32;
        let want = if off < AREA1_SIZE {
            AREA1 + off
        } else {
            AREA2 + off - AREA1_SIZE
        };
        assert_eq!(*a, want, "page {k}");
        assert!(page[..] == db.pages[k][..], "page {k}'s bytes");
    }
    assert_eq!(
        p[63].0, 0x8F000,
        "the last page of area 1 (physical 0x78F000)"
    );
    assert_eq!(
        p[64].0, 0xD8000,
        "database offset 0x40000 is area 2's start (physical 0x7D8000)"
    );
    assert_eq!(p[64].0 + PHYS, 0x7D8000);
    // a small database stays in area 1
    let (small_db, _) = small();
    assert!(
        placed(&small_db)
            .iter()
            .all(|(a, _)| (AREA1..AREA1 + AREA1_SIZE).contains(a))
    );
}

#[test]
fn strings_crossing_area1_end_go_to_area2() {
    // iddb_write.encode_c writes a section that runs past database offset 0x40000 on into image 0x90000.. (the flash
    // codeplug's neighbourhood) and leaves area 2 blank; the spec (2) and the radio's reader (c_read) continue it in
    // area 2. We follow the spec.
    let recs = crossing_records();
    let db = encode_c(&recs).unwrap();
    let h = &db.pages[0];
    let (strings, first) = (le(&h[28..32]) as usize / PAGE, le(&h[6..8]) as usize);
    assert!(
        strings < 64 && first > 64,
        "the strings run from area 1 into area 2 ({strings}..{first})"
    );
    let p = placed(&db);
    assert!(
        p.iter()
            .all(|(a, _)| (AREA1..AREA1 + AREA1_SIZE).contains(a) || *a >= AREA2)
    );
    // the web editor's own encoder (iddb.js `write(image, records, { format: "C", fresh: true })` at the pinned
    // commit, through conformance/iddb-js.sh in iddb-regen.sh) writes byte for byte this; it is iddb_write.encode_c's
    // bytes with the overflow moved to area 2
    let js = fixture("crossing.js.json");
    let addrs: Vec<u64> = p.iter().map(|x| x.0 as u64).collect();
    let theirs: Vec<u64> = js["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_u64().unwrap())
        .collect();
    assert_eq!(addrs, theirs);
    assert_eq!(digest(&p), js["blocks_sha256"].as_str().unwrap());
    let f = flash(&p);
    let d = decode(reader(&f)).unwrap();
    let back = d.records().unwrap();
    assert_eq!(back, db.records());
    for r in back.iter().step_by(97) {
        assert_eq!(d.lookup(r.id).as_deref(), Some(r.text.as_str()));
    }
}

#[test]
fn too_big_reports_fit() {
    let db = encode_c(&dictmax_records()).unwrap();
    let pages = db.pages.len();
    // a radio whose area 2 holds 100 pages fewer than the database needs past area 1
    let area2_pages = pages - 64 - 100;
    let end = PHYS + AREA2 + (area2_pages * PAGE) as u32;
    let room = (64 + area2_pages) * PAGE;
    match place(&db, end) {
        Err(IddbError::TooBig { fit, size, room: r }) => {
            assert_eq!((size, r), (db.size(), room));
            assert!(fit > 0 && fit < db.count(), "{fit}");
            let recs = db.records();
            assert!(
                encode_c(&recs[..fit]).unwrap().size() <= room,
                "{fit} records fit"
            );
            assert!(
                encode_c(&recs[..fit + 1]).unwrap().size() > room,
                "{} records don't",
                fit + 1
            );
        }
        other => panic!("{:?}", other.map(|p| p.len())),
    }
    // an area 2 ending a byte short of a page: whole pages only
    assert!(matches!(
        place(&db, PHYS + AREA2 + ((pages - 64) * PAGE) as u32 - 1),
        Err(IddbError::TooBig { .. })
    ));
    assert!(place(&db, PHYS + AREA2 + ((pages - 64) * PAGE) as u32).is_ok());
    // a radio without area 2: area 1 only
    let (small_db, _) = small();
    assert!(place(&small_db, PHYS + AREA1 + AREA1_SIZE).is_ok());
    assert!(matches!(
        place(&db, PHYS + AREA1 + AREA1_SIZE),
        Err(IddbError::TooBig { .. })
    ));
    assert!(matches!(
        place(&small_db, PHYS + AREA1 + PAGE as u32),
        Err(IddbError::TooBig { fit: 0, .. })
    ));
}

#[test]
fn encode_refuses_no_records() {
    assert!(matches!(encode_c(&[]), Err(IddbError::NoRecords)));
    let out_of_range = [
        Record {
            id: 0,
            text: "A".into(),
        },
        Record {
            id: 1 << 24,
            text: "B".into(),
        },
    ];
    assert!(matches!(encode_c(&out_of_range), Err(IddbError::NoRecords)));
}

#[test]
fn csv_drops_empty_parts_and_keeps_first_id() {
    let csv = "\u{FEFF}RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\r\n\
               1000001,ZZ1AA,Ann,Smith,Springfield,ST,Nowhere\r\n\
               1000002,ZZ1BB,,Jones,Riverton,,Nowhere\r\n\
               1000003,ZZ1CC,Bob,,,,\r\n\
               1000004,,Cat,Last,\"Port, Mara\",,\r\n\
               1000005,ZZ1EE,  ,x,  ,y,z\r\n\
               1000001,ZZ9ZZ,Dup,,Elsewhere,,\r\n\
               \r\n\
               1000006,ZZ1FF,Mary Ann,,New Ashby,,\n";
    let recs = records_from_radioid_csv(csv.as_bytes()).unwrap();
    let got: Vec<(u32, &str)> = recs.iter().map(|r| (r.id, r.text.as_str())).collect();
    assert_eq!(
        got,
        [
            (1000001, "ZZ1AA Ann Springfield"),
            (1000002, "ZZ1BB Riverton"),
            (1000003, "ZZ1CC Bob"),
            (1000004, "Cat Port, Mara"),
            (1000005, "ZZ1EE"),
            (1000006, "ZZ1FF Mary Ann New Ashby"),
        ]
    );
    // columns found by name, in any order
    let swapped = "CITY,RADIO_ID,FIRST_NAME,CALLSIGN\nTown,7,Eve,ZZ7A\n";
    let r = records_from_radioid_csv(swapped.as_bytes()).unwrap();
    assert_eq!((r[0].id, r[0].text.as_str()), (7, "ZZ7A Eve Town"));
    // refused: a missing column, an ID that isn't a number (named by row, never by value), not UTF-8
    assert!(matches!(
        records_from_radioid_csv("RADIO_ID,CALLSIGN,CITY\n1,A,B\n".as_bytes()),
        Err(iddb::CsvError::MissingColumn("FIRST_NAME"))
    ));
    assert!(matches!(
        records_from_radioid_csv(
            "RADIO_ID,CALLSIGN,FIRST_NAME,CITY\n1,A,B,C\nx1,A,B,C\n".as_bytes()
        ),
        Err(iddb::CsvError::BadId { row: 3 })
    ));
    assert!(matches!(
        records_from_radioid_csv(&b"RADIO_ID,CALLSIGN,FIRST_NAME,CITY\n1,\xff,B,C\n"[..]),
        Err(iddb::CsvError::NotUtf8)
    ));
}

fn conformance(script: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../conformance")
        .join(script)
}

/// A command with `input` on stdin (a pipe, never a file): its exit code and stdout.
fn run(cmd: &mut Command, input: Vec<u8>) -> (Option<i32>, Vec<u8>) {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let w = std::thread::spawn(move || std::io::Write::write_all(&mut stdin, &input));
    let out = child.wait_with_output().unwrap();
    w.join().unwrap().unwrap();
    (out.status.code(), out.stdout)
}

/// Exit code of the conformance scripts when the firmware tree, python3 or node is missing or not pinned.
const UNAVAILABLE: i32 = 3;

#[test]
fn oracle_live_matches_vectors() {
    // iddb-regen.sh --check: the vectors again from the pinned tree (iddb.js clean, iddb_write.encode_c, iddb_read,
    // iddb.js's encoder for the crossing set)
    let (code, _) = run(
        Command::new("bash")
            .arg(conformance("iddb-regen.sh"))
            .arg("--check"),
        Vec::new(),
    );
    if code == Some(UNAVAILABLE) {
        eprintln!(
            "skipping oracle_live_matches_vectors: no pinned firmware tree, python3 or node (see conformance/README.md)"
        );
        return;
    }
    assert_eq!(
        code,
        Some(0),
        "the vectors differ from the firmware tree's: run conformance/iddb-regen.sh"
    );
}

#[test]
fn radioid_csv_matches_oracle() {
    let Some(csv) = std::env::var_os("DM32_RADIOID_CSV") else {
        eprintln!("skipping radioid_csv_matches_oracle: DM32_RADIOID_CSV not set");
        return;
    };
    let recs = records_from_radioid_csv(std::fs::File::open(csv).unwrap()).unwrap();
    let db = encode_c(&recs).unwrap();
    let h = &db.pages[0];
    let room = AREA1_SIZE as usize + (DM32_OPENFW_END - PHYS - AREA2) as usize;
    eprintln!(
        "radioid: {} rows, {} records, {} pages ({} bytes), room {} bytes ({} pages), dictionary {} entries, \
         strings at page {}, records from page {}, {} record pages",
        recs.len(),
        db.count(),
        db.pages.len(),
        db.size(),
        room,
        room / PAGE,
        le(&h[22..24]),
        le(&h[28..32]) as usize / PAGE,
        le(&h[6..8]),
        le(&h[20..22]),
    );
    let ours = placed(&db);
    let addrs: Vec<u64> = ours.iter().map(|p| p.0 as u64).collect();
    let json = |text: &dyn Fn(&Record) -> String| {
        let v: Vec<Value> = recs
            .iter()
            .map(|r| serde_json::json!({"id": r.id, "text": text(r)}))
            .collect();
        serde_json::to_vec(&v).unwrap()
    };

    // 1. the web editor's own encoder over the raw texts: its clean and its bytes
    let (code, out) = run(
        Command::new("bash")
            .arg(conformance("iddb-js.sh"))
            .arg("--digest"),
        json(&|r| r.text.clone()),
    );
    if code == Some(UNAVAILABLE) {
        eprintln!("skipping radioid_csv_matches_oracle: no pinned firmware tree or node");
        return;
    }
    assert_eq!(code, Some(0), "iddb-js.sh failed");
    let js: Value = serde_json::from_slice(&out).unwrap();
    let theirs: Vec<u64> = js["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_u64().unwrap())
        .collect();
    assert_eq!(addrs, theirs, "block addresses (iddb.js)");
    assert_eq!(
        digest(&ours),
        js["blocks_sha256"].as_str().unwrap(),
        "blocks differ from iddb.js"
    );

    // 2. iddb_write.encode_c and iddb_read over the texts cleaned as iddb.js does (its own clean leaves them be)
    let script = conformance("iddb-oracle.py");
    let tree = std::env::var_os("DM32_FIRMWARE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| lib_sh_default("firmware"));
    let (code, out) = run(
        Command::new("python3")
            .arg("-I")
            .arg("-B")
            .arg(script)
            .arg(tree)
            .arg("--digest"),
        json(&|r| clean(&r.text)),
    );
    assert_eq!(code, Some(0), "iddb-oracle.py failed");
    let o: Value = serde_json::from_slice(&out).unwrap();
    let theirs: Vec<u64> = o["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_u64().unwrap())
        .collect();
    assert_eq!(addrs, theirs, "block addresses (encode_c)");
    assert_eq!(
        digest(&ours),
        o["blocks_sha256"].as_str().unwrap(),
        "blocks differ from iddb_write.encode_c"
    );
    let f = flash(&ours);
    let d = decode(reader(&f)).unwrap();
    let back: Vec<(u32, String)> = d
        .records()
        .unwrap()
        .into_iter()
        .map(|r| (r.id, r.text))
        .collect();
    let back = serde_json::to_string(&back).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(back.as_bytes())),
        o["decoded"]["records_sha256"].as_str().unwrap(),
        "decoded records differ from iddb_read"
    );
    eprintln!(
        "radioid: byte-identical to iddb.js and to iddb_write.encode_c on iddb.js-cleaned texts ({} blocks), \
         decoded as iddb_read does",
        ours.len()
    );
}

/// conformance/lib.sh's default for `var` (`firmware`, `webapp`): the checkout under the user's own home, which lib.sh
/// finds from the account database (under `cargo test`, HOME is a test home: .cargo/config.toml). Empty if bash fails.
fn lib_sh_default(var: &str) -> std::path::PathBuf {
    let lib = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/lib.sh");
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!(". \"$1\" && printf %s \"${var}\""))
        .arg("bash")
        .arg(lib)
        .output();
    std::path::PathBuf::from(
        out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default(),
    )
}
