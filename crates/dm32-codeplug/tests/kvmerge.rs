//! The settings-area merge for a write (stage 4 Task 4): `area_for_write` and `stock_aes_area_for_write` must send
//! what the web app's own `areaForWrite` and `stockAesAreaForWrite` send (conformance/codeplug/kvmerge-cases.json,
//! made by them: conformance/kvmerge-cases.mjs, via regen.sh; never edit a golden), and `firmware_would_keep` must
//! follow the firmware's keep rule (codeplug_kv.c :229-245), tested here on areas built from its own conditions.
//!
//! Every key is FAKE. No test compares an area or a key with `assert_eq!` (it would print the bytes): `assert!` with
//! offsets and names only.
use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::kv::{AreaState, KV_ADDR, KV_SIZE, KvArea, crc32, encode_area, parse_area};
use dm32_codeplug::kvmerge::{
    AreaChoice, AreaConflict, AreaOrigin, apply_area, area_for_write, choose_area,
    firmware_would_keep, forced_tags, image_would_keep, key_changes, stock_aes_area_for_write,
};
use dm32_codeplug::model::decode;
use serde_json::Value;

const CASES: &str = include_str!("../../../conformance/codeplug/kvmerge-cases.json");
const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn patched(base: &Image, patch: &Value) -> Image {
    let mut img = base.clone();
    for r in patch.as_array().unwrap() {
        let (off, d) = (
            r[0].as_u64().unwrap() as usize,
            unhex(r[1].as_str().unwrap()),
        );
        img.bytes_mut()[off..off + d.len()].copy_from_slice(&d);
    }
    img
}

fn base_of(name: &str) -> Image {
    match name {
        "corpus" => Image::from_bytes(CORPUS),
        "modes-corpus" => Image::from_bytes(MODES),
        n => panic!("unknown base {n}"),
    }
}

fn cases() -> Vec<Value> {
    let all: Value = serde_json::from_str(CASES).unwrap();
    all["cases"].as_array().unwrap().clone()
}

struct Case {
    name: String,
    stock: bool,
    file: Image,
    radio: Image,
    edit_base: Option<Image>,
    force: Vec<u16>,
}

fn load(c: &Value) -> Case {
    let base = base_of(c["base"].as_str().unwrap());
    Case {
        name: c["name"].as_str().unwrap().to_string(),
        stock: c["mode"] == "stock",
        file: patched(&base, &c["file_patch"]),
        radio: patched(&base, &c["radio_patch"]),
        edit_base: if c["edit_base_patch"].is_null() {
            None
        } else {
            Some(patched(&base, &c["edit_base_patch"]))
        },
        force: c["force_keys"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_u64().unwrap() as u16)
            .collect(),
    }
}

fn run(c: &Case) -> Result<AreaChoice, AreaConflict> {
    if c.stock {
        stock_aes_area_for_write(&c.file, &c.radio, c.edit_base.as_ref(), Family::Fork)
    } else {
        area_for_write(
            &c.file,
            &c.radio,
            c.edit_base.as_ref(),
            &c.force,
            Family::Fork,
        )
    }
}

fn sector(img: &Image) -> Vec<u8> {
    img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE].to_vec()
}

/// The first offset two sectors differ at, or None.
fn first_diff(a: &[u8], b: &[u8]) -> Option<usize> {
    a.iter().zip(b).position(|(x, y)| x != y)
}

fn variant(c: &AreaChoice) -> &'static str {
    match c {
        AreaChoice::Radio => "radio",
        AreaChoice::File => "file",
        AreaChoice::Merged(_) => "merged",
    }
}

#[test]
fn every_golden_case_sends_what_the_web_app_sent() {
    let cs = cases();
    assert!(cs.len() >= 30, "the golden has {} cases", cs.len());
    for g in &cs {
        let c = load(g);
        let got = run(&c);
        match g["outcome"].as_str().unwrap() {
            "ok" => {
                let choice = got.unwrap_or_else(|e| panic!("case {}: refused: {e}", c.name));
                assert!(
                    variant(&choice) == g["expect"].as_str().unwrap(),
                    "case {}: chose {}, the web app's case shows {}",
                    c.name,
                    variant(&choice),
                    g["expect"]
                );
                let mut want = c.file.clone();
                apply_area(&mut want, &choice, &c.radio);
                let area = unhex(g["area"].as_str().unwrap());
                let d = first_diff(&sector(&want), &area);
                assert!(
                    d.is_none(),
                    "case {}: area differs at offset {:?}",
                    c.name,
                    d
                );
            }
            "problem" => {
                let want = match g["code"].as_str().unwrap() {
                    "radio_area" => AreaConflict::RadioArea,
                    "radio_conflict" => AreaConflict::RadioConflict {
                        id: g["id"].as_u64().unwrap() as u16,
                    },
                    other => panic!("case {}: code {other}", c.name),
                };
                assert!(
                    got.as_ref().err() == Some(&want),
                    "case {}: got {:?}, want {want:?}",
                    c.name,
                    got
                );
            }
            "throws" => {
                let e = got
                    .err()
                    .unwrap_or_else(|| panic!("case {}: no error", c.name));
                assert_eq!(
                    e.to_string(),
                    g["message"].as_str().unwrap(),
                    "case {}",
                    c.name
                );
            }
            o => panic!("outcome {o}"),
        }
    }
}

#[test]
fn the_goldens_show_every_branch() {
    // a golden that stopped showing a branch would let a mutation of it through
    let cs = cases();
    let by = |n: &str| {
        cs.iter()
            .find(|c| c["name"] == n)
            .unwrap_or_else(|| panic!("no case {n}"))
            .clone()
    };
    for (n, expect) in [
        ("radio_newer", "radio"),
        ("edit_unchanged", "radio"),
        ("file_area_bad", "radio"),
        ("file_area_erased", "radio"),
        ("radio_area_missing", "file"),
        ("radio_area_bad", "file"),
        ("no_base_file_as_is", "file"),
        ("merged_keys", "merged"),
        ("merged_key_removed", "merged"),
        ("merged_both_changed_file_wins", "merged"),
        ("forced_key_restored", "merged"),
        ("forced_key_absent_ignored", "radio"),
        ("stock_aes_new_id", "merged"),
        ("stock_aes_same_key", "merged"),
    ] {
        assert_eq!(by(n)["expect"], expect, "{n}");
    }
    assert_eq!(by("stock_aes_clash")["code"], "radio_conflict");
    assert_eq!(by("stock_aes_clash")["id"], 7);
    assert_eq!(by("stock_aes_clash_second")["id"], 7);
    assert_eq!(by("stock_radio_area_newer")["code"], "radio_area");
    assert_eq!(
        by("stock_merge_changes_radio_key")["code"],
        "radio_conflict"
    );
    assert_eq!(by("stock_area_full_throws")["outcome"], "throws");
    assert_eq!(by("forced_radio_newer_throws")["outcome"], "throws");
    assert!(
        !by("forced_as_the_editor_picks")["force_keys"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_new_aes_key_takes_the_first_free_slot_and_the_radios_keys_stay() {
    let g = cases()
        .into_iter()
        .find(|c| c["name"] == "stock_aes_slot_skips_used")
        .unwrap();
    let c = load(&g);
    let AreaChoice::Merged(b) = run(&c).unwrap() else {
        panic!("not merged")
    };
    let a = parse_area(b[..].try_into().unwrap());
    assert!(a.state == AreaState::Valid);
    let keys: Vec<u16> = a
        .entries
        .iter()
        .map(|(k, _)| *k)
        .filter(|k| (0x1900..0x1D00).contains(k))
        .collect();
    // the radio held slots 0 and 1; the file's key (id 9) is slot 2
    assert_eq!(keys, vec![0x1900, 0x1901, 0x1902]);
    let id = |k: u16| {
        a.entries
            .iter()
            .find(|(x, _)| *x == k)
            .map(|(_, v)| v[2])
            .unwrap()
    };
    assert_eq!((id(0x1900), id(0x1901), id(0x1902)), (7, 8, 9));
}

#[test]
fn the_merge_keeps_the_radios_header_as_found() {
    for n in ["merged_keeps_radio_header", "stock_aes_keeps_radio_header"] {
        let g = cases().into_iter().find(|c| c["name"] == n).unwrap();
        let c = load(&g);
        let mut want = c.file.clone();
        apply_area(&mut want, &run(&c).unwrap(), &c.radio);
        let s = sector(&want);
        assert!(s[5] == 24, "{n}: header length {}", s[5]);
        assert!(
            s[12..24].iter().all(|&x| x == 0xA5),
            "{n}: header bytes after the CRC"
        );
    }
}

#[test]
fn choose_area_forces_the_tags_of_a_file_and_not_of_a_radio_read() {
    let g = cases()
        .into_iter()
        .find(|c| c["name"] == "forced_as_the_editor_picks")
        .unwrap();
    let c = load(&g);
    let model = decode(c.edit_base.as_ref().unwrap(), Family::Fork);
    // the keys the web app forced for this model
    assert_eq!(forced_tags(&model), c.force);
    let from_file = choose_area(&model, &c.file, &c.radio, AreaOrigin::default()).unwrap();
    let AreaChoice::Merged(m) = &from_file else {
        panic!("{from_file:?}")
    };
    assert!(first_diff(m, &unhex(g["area"].as_str().unwrap())).is_none());
    // read from the radio: nothing is forced, and the area is as the base had it: the radio's
    let from_radio = choose_area(
        &model,
        &c.file,
        &c.radio,
        AreaOrigin {
            from_radio: true,
            stock_aes: false,
        },
    )
    .unwrap();
    assert_eq!(from_radio, AreaChoice::Radio);
}

#[test]
fn choose_area_takes_the_stock_aes_path_when_asked() {
    let g = cases()
        .into_iter()
        .find(|c| c["name"] == "stock_aes_clash")
        .unwrap();
    let c = load(&g);
    let model = decode(c.edit_base.as_ref().unwrap(), Family::Fork);
    let stock = AreaOrigin {
        from_radio: false,
        stock_aes: true,
    };
    assert_eq!(
        choose_area(&model, &c.file, &c.radio, stock).err(),
        Some(AreaConflict::RadioConflict { id: 7 })
    );
    // the same images by the plain path: no AES logic, so no conflict
    assert!(choose_area(&model, &c.file, &c.radio, AreaOrigin::default()).is_ok());
}

#[test]
fn messages_are_the_web_apps_and_hold_no_bytes() {
    assert_eq!(
        AreaConflict::RadioConflict { id: 7 }.to_string(),
        "Writing would replace a destination AES-256 key with Encryption ID 7. Resolve the keyring conflict first."
    );
    assert_eq!(
        AreaConflict::RadioArea.to_string(),
        "This radio\u{2019}s keyring cannot accept the imported AES-256 keys."
    );
    // a merged choice holding a fake key prints its size only
    let g = cases()
        .into_iter()
        .find(|c| c["name"] == "stock_aes_new_id")
        .unwrap();
    let c = load(&g);
    let choice = run(&c).unwrap();
    let shown = format!("{choice:?}");
    assert_eq!(shown, "AreaChoice::Merged(4096 bytes)");
    for d in [
        format!("{:?}", AreaConflict::RadioConflict { id: 7 }),
        AreaConflict::Full.to_string(),
    ] {
        assert!(!d.to_lowercase().contains("3c3c") && !d.to_lowercase().contains("c3c3"));
    }
}

// ---- the firmware's keep rule: areas built from codeplug_kv.c's own conditions ----

/// A valid area of one entry (fake value).
fn valid() -> Vec<u8> {
    let a = KvArea {
        state: AreaState::Valid,
        header: Vec::new(),
        entries: vec![(1, vec![1, 2, 3, 4])],
    };
    encode_area(&a, &[0xFF; KV_SIZE]).unwrap().to_vec()
}

/// A sector with this header length and data, and the correct CRC.
fn with_data(hdr: u8, data: &[u8]) -> Vec<u8> {
    let mut s = vec![0xFF; KV_SIZE];
    s[..4].copy_from_slice(b"RFKV");
    s[4] = 1;
    s[5] = hdr;
    s[6..8].copy_from_slice(&(data.len() as u16).to_le_bytes());
    s[8..12].copy_from_slice(&crc32(data).to_le_bytes());
    s[12..hdr as usize].fill(0);
    s[hdr as usize..hdr as usize + data.len()].copy_from_slice(data);
    s
}

fn erased() -> Vec<u8> {
    vec![0xFF; KV_SIZE]
}

fn with_version(mut s: Vec<u8>, v: u8) -> Vec<u8> {
    s[4] = v;
    s
}

#[test]
fn a_newer_radio_area_keeps_whatever_arrives() {
    // codeplug_kv.c :239 `s == CODEPLUG_KV_NEWER`, the state `header()` :43-46 gives a version above ours
    let newer = with_version(valid(), 2);
    for new in [
        valid(),
        erased(),
        with_version(valid(), 2),
        with_version(valid(), 9),
    ] {
        assert!(firmware_would_keep(&newer, &new));
    }
    // the highest version byte, still newer (> not !=)
    assert!(firmware_would_keep(&with_version(valid(), 0xFE), &valid()));
}

#[test]
fn a_valid_radio_area_is_replaced_by_a_valid_one_only() {
    // :239 `s == VALID && codeplug_kv_check(sector) != VALID`
    let radio = valid();
    // a valid one replaces it, even an empty valid area or a different one
    assert!(!firmware_would_keep(&radio, &valid()));
    assert!(!firmware_would_keep(&radio, &with_data(16, &[])));
    assert!(!firmware_would_keep(
        &radio,
        &with_data(32, &[7, 0, 1, 0, 9])
    ));
    // not valid: kept. The erased sector (header :36-41 all 0xFF is EMPTY)
    assert!(firmware_would_keep(&radio, &erased()));
    // a newer one (the check gives NEWER, not VALID)
    assert!(firmware_would_keep(&radio, &with_version(valid(), 2)));
    // version 0: a damaged byte, BAD (:44)
    assert!(firmware_would_keep(&radio, &with_version(valid(), 0)));
    // magic broken
    let mut m = valid();
    m[0] = b'X';
    assert!(firmware_would_keep(&radio, &m));
    // header length below CODEPLUG_KV_HDR (16), :50
    let mut h = valid();
    h[5] = 15;
    assert!(firmware_would_keep(&radio, &h));
    // a header shorter than 16 with a good CRC and framing (data from byte 12, after the CRC), :50 `hdr >= HDR`
    assert!(firmware_would_keep(
        &radio,
        &with_data(12, &[1, 0, 1, 0, 9])
    ));
    assert!(firmware_would_keep(
        &radio,
        &with_data(15, &[1, 0, 1, 0, 9])
    ));
    assert!(!firmware_would_keep(
        &radio,
        &with_data(16, &[1, 0, 1, 0, 9])
    ));
    // header plus length past the sector, :50 `hdr + len <= STORAGE_SECTOR`
    let mut big = valid();
    big[6..8].copy_from_slice(&(KV_SIZE as u16).to_le_bytes());
    assert!(firmware_would_keep(&radio, &big));
    // and exactly to the end of the sector is allowed: 16 + 4080
    let mut data = vec![0u8; 4080];
    data[..4].copy_from_slice(&[9, 0, 0xEC, 0x0F]);
    assert!(!firmware_would_keep(&radio, &with_data(16, &data)));
    // CRC wrong, :115
    let mut c = valid();
    c[8] ^= 0xFF;
    assert!(firmware_would_keep(&radio, &c));
    // a data byte changed after the CRC was made
    let mut d = valid();
    d[16] ^= 0x01;
    assert!(firmware_would_keep(&radio, &d));
}

#[test]
fn the_entries_framing_is_checked_as_walk_ok_does() {
    let radio = valid();
    // walk_ok :59: fewer than 4 bytes left for an entry header (3 stray bytes), CRC right
    assert!(firmware_would_keep(&radio, &with_data(16, &[1, 2, 3])));
    // an entry whose length runs past the data (:59 `get16 > len - at - 4`), CRC right
    assert!(firmware_would_keep(
        &radio,
        &with_data(16, &[1, 0, 5, 0, 9])
    ));
    // exactly to the end: length 1 with one byte
    assert!(!firmware_would_keep(
        &radio,
        &with_data(16, &[1, 0, 1, 0, 9])
    ));
    // a second entry that breaks the walk after a good first
    assert!(firmware_would_keep(
        &radio,
        &with_data(16, &[1, 0, 1, 0, 9, 2, 0])
    ));
}

#[test]
fn an_empty_or_bad_radio_area_takes_whatever_arrives() {
    // :239 keeps only NEWER and VALID: over EMPTY or BAD the commit is written
    let bad_crc = {
        let mut c = valid();
        c[8] ^= 0xFF;
        c
    };
    for radio in [
        erased(),
        bad_crc,
        with_version(valid(), 0),
        vec![0u8; KV_SIZE],
    ] {
        for new in [
            valid(),
            erased(),
            with_version(valid(), 2),
            vec![0u8; KV_SIZE],
        ] {
            assert!(!firmware_would_keep(&radio, &new));
        }
    }
}

#[test]
fn a_slice_that_is_not_a_sector_is_refused_as_kept() {
    assert!(firmware_would_keep(&valid()[..100], &valid()));
    assert!(firmware_would_keep(&valid(), &valid()[..100]));
}

#[test]
fn no_merge_output_is_a_commit_the_firmware_would_decline() {
    // After the merge the 0xE000 sector is sent only when it differs from the radio's, and then it is valid over a radio
    // area that is not (File) or a valid merge (Merged): the firmware writes it. A newer radio area gets Radio, whose
    // sector is the radio's: not sent, so not predicted as kept (the case that made the first predicate a false positive).
    let (mut newer, mut sent) = (0, 0);
    for g in cases() {
        if g["outcome"] != "ok" {
            continue;
        }
        let c = load(&g);
        let mut want = c.file.clone();
        apply_area(&mut want, &run(&c).unwrap(), &c.radio);
        let is_newer =
            parse_area(sector(&c.radio)[..].try_into().unwrap()).state == AreaState::Newer;
        let is_sent = sector(&want) != sector(&c.radio);
        newer += usize::from(is_newer);
        sent += usize::from(is_sent);
        assert!(!image_would_keep(&c.radio, &want), "case {}", c.name);
        // the raw rule still sees a newer radio area as kept, which is why the sector must not be sent
        if is_newer {
            assert!(
                !is_sent,
                "case {}: a newer radio area's sector is sent",
                c.name
            );
            assert!(firmware_would_keep(&sector(&c.radio), &sector(&want)));
        }
    }
    assert!(newer >= 2 && sent >= 15, "newer {newer}, sent {sent}");
}

#[test]
fn a_sector_that_is_sent_and_declined_is_predicted() {
    // the positive case no merge makes: the file's own invalid area sent over a valid radio area
    let g = cases()
        .into_iter()
        .find(|c| c["name"] == "file_area_bad")
        .unwrap();
    let c = load(&g);
    assert!(sector(&c.file) != sector(&c.radio));
    assert!(image_would_keep(&c.radio, &c.file));
    // and a newer radio area with a different valid sector sent over it
    let g = cases()
        .into_iter()
        .find(|c| c["name"] == "radio_newer")
        .unwrap();
    let c = load(&g);
    assert!(image_would_keep(&c.radio, &c.file));
    // the same sector as the radio's is not sent: no prediction
    assert!(!image_would_keep(&c.radio, &c.radio));
}

fn ring(entries: &[(u16, Vec<u8>)]) -> Image {
    let mut img = Image::blank();
    let a = KvArea {
        state: AreaState::Valid,
        header: Vec::new(),
        entries: entries.to_vec(),
    };
    let s = encode_area(&a, &[0xFF; KV_SIZE]).unwrap();
    img.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&s);
    img
}

fn rec(alg: u8, id: u16, fill: u8) -> Vec<u8> {
    let mut v = vec![0xFF, alg, id as u8, (id >> 8) as u8, 0];
    v.extend(std::iter::repeat_n(fill, 32));
    v
}

#[test]
fn key_changes_names_what_the_merge_deletes_replaces_and_adds() {
    let radio = ring(&[
        (1, vec![1]),
        (0x1900, rec(0x25, 7, 0x3C)),
        (0x1901, rec(0x84, 9, 0x3C)),
        (0x1902, rec(0x25, 8, 0x3C)),
    ]);
    let merged = ring(&[
        (1, vec![2]),
        (0x1900, rec(0x25, 7, 0x3C)),  // kept
        (0x1901, rec(0x84, 9, 0xC3)),  // another key at the slot
        (0x1903, rec(0x25, 12, 0xC3)), // new; 0x1902 gone
    ]);
    let got = key_changes(
        &radio,
        &merged.bytes()[KV_ADDR..KV_ADDR + KV_SIZE],
        Family::Fork,
    );
    use dm32_codeplug::kvmerge::{KeyChange as K, KeyChangeKind as T};
    assert_eq!(
        got,
        vec![
            K {
                alg: 0x84,
                id: 9,
                kind: T::Replaced
            },
            K {
                alg: 0x25,
                id: 8,
                kind: T::Deleted
            },
            K {
                alg: 0x25,
                id: 12,
                kind: T::Added
            },
        ]
    );
    // nothing changes: nothing listed; a changed flags byte is a replace; a non-ring key is not listed
    assert!(
        key_changes(
            &radio,
            &radio.bytes()[KV_ADDR..KV_ADDR + KV_SIZE],
            Family::Fork
        )
        .is_empty()
    );
    let mut flagged = rec(0x25, 7, 0x3C);
    flagged[4] = 1;
    let m = ring(&[
        (0x1900, flagged),
        (0x1901, rec(0x84, 9, 0x3C)),
        (0x1902, rec(0x25, 8, 0x3C)),
    ]);
    assert_eq!(
        key_changes(&radio, &m.bytes()[KV_ADDR..KV_ADDR + KV_SIZE], Family::Fork).len(),
        1
    );
    // a merged sector that is not valid (or not a sector) deletes every radio key
    assert_eq!(key_changes(&radio, &[0xFF; 100], Family::Fork).len(), 3);
    assert_eq!(key_changes(&radio, &[0u8; KV_SIZE], Family::Fork).len(), 3);
    // a radio without a valid area has none to change; the merged keys are added
    assert_eq!(
        key_changes(
            &Image::blank(),
            &merged.bytes()[KV_ADDR..KV_ADDR + KV_SIZE],
            Family::Fork
        )
        .len(),
        3
    );
    // no key bytes in what it prints
    let shown = format!("{got:?}");
    assert!(!shown.to_lowercase().contains("3c") && !shown.to_lowercase().contains("c3"));
}

#[test]
fn the_goldens_key_changes_are_the_aes_the_file_brought() {
    use dm32_codeplug::kvmerge::KeyChangeKind::Added;
    let g = cases()
        .into_iter()
        .find(|c| c["name"] == "stock_aes_new_id")
        .unwrap();
    let c = load(&g);
    let AreaChoice::Merged(m) = run(&c).unwrap() else {
        panic!()
    };
    let ch = key_changes(&c.radio, &m, Family::Fork);
    assert!(ch.len() == 1 && ch[0].kind == Added && ch[0].id == 9 && ch[0].alg == 0x25);
    // the same key as the radio's: nothing changes
    let g = cases()
        .into_iter()
        .find(|c| c["name"] == "stock_aes_same_key")
        .unwrap();
    let c = load(&g);
    let AreaChoice::Merged(m) = run(&c).unwrap() else {
        panic!()
    };
    assert!(key_changes(&c.radio, &m, Family::Fork).is_empty());
}

#[test]
fn a_file_area_that_is_invalid_would_be_kept_by_the_firmware_if_sent_as_it_is() {
    // the reason the merge sends the radio's area when the file's is invalid: sent as it is, the radio would silently
    // decline it (valid radio area, invalid new one)
    let g = cases()
        .into_iter()
        .find(|c| c["name"] == "file_area_bad")
        .unwrap();
    let c = load(&g);
    assert!(image_would_keep(&c.radio, &c.file));
    let mut want = c.file.clone();
    apply_area(&mut want, &run(&c).unwrap(), &c.radio);
    assert!(!image_would_keep(&c.radio, &want));
}
