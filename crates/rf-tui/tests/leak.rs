//! No key leaves the CLI: `rf-tui codeplug show` (text and JSON) and `export-csv`, run as the binary over an image
//! made from the modes corpus (FAKE keys in distinctive patterns, see crates/dm32-codeplug/tests/leak.rs for the model's
//! own half of this), print and write no key, system secret or DMR Basic Privacy key, in hex, as decimal bytes or as
//! raw bytes. The same holds for `validate` and `import-csv` (stdout and stderr, text and `--json`, on success and on
//! refusal), while the image `import-csv` writes DOES carry every key: it is the user's complete codeplug.
//! `write` (run through its library entry on the sim: the binary has no sim port) prints no key either, on a write, a
//! dry run and a refusal, and names the keys it changes by algorithm and ID only.
#[path = "common/bin.rs"]
mod isolated;
use dm32_codeplug::Family;
use std::path::PathBuf;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

/// (name, bytes) of every fake secret in the corpus; each is repeated to its key's length.
fn fakes() -> Vec<(&'static str, Vec<u8>)> {
    let rep = |p: &[u8], n: usize| p.iter().cycle().take(n).copied().collect::<Vec<u8>>();
    vec![
        ("t3 key 1", rep(&[0xA5, 0x5A], 16)),
        ("t3 key 2", rep(&[0x5A, 0xA5], 16)),
        (
            "raw secret",
            vec![0xA5, 0x5A, 0xC3, 0x3C, 0xA5, 0x5A, 0xC3, 0x3C],
        ),
        ("p25", rep(&[0xB1, 0x1B], 32)),
        ("p25des", rep(&[0xD3, 0x3D], 8)),
        ("nxdn", rep(&[0xE7, 0x7E], 32)),
        ("dmr", rep(&[0x9C, 0xC9], 32)),
        ("dmr128", rep(&[0x6F, 0xF6], 16)),
        ("arc4", vec![0x8B, 0xB8, 0x8B, 0xB8, 0x8B]),
        ("scrambler", vec![0x5D, 0x6E]),
        // the T3 PSN 0x123456 (hex, and decimal 1193046) and the scrambler seed 0x6E5D in decimal
        ("t3 psn hex", vec![0x12, 0x34, 0x56]),
        ("t3 psn decimal", b"1193046".to_vec()),
        ("scrambler seed decimal", b"28253".to_vec()),
        ("undecodable record", rep(&[0xC4, 0x4C], 32)),
    ]
}

/// A bare "123456" is also the front of the corpus' own_id 1234567, so the PSN's hex is looked for only in the
/// spellings that cannot be a decimal number.
fn needles_of(name: &str, b: &[u8]) -> Vec<Vec<u8>> {
    if name == "t3 psn hex" {
        let mut v: Vec<Vec<u8>> = [
            "0x123456",
            "0X123456",
            "12 34 56",
            "12:34:56",
            "18, 52, 86",
            "18,52,86",
        ]
        .iter()
        .map(|s| s.as_bytes().to_vec())
        .collect();
        v.push(b.to_vec());
        return v;
    }
    needles(b)
}

fn needles(b: &[u8]) -> Vec<Vec<u8>> {
    let b = &b[..b.len().min(8)];
    let join =
        |f: &dyn Fn(u8) -> String, sep: &str| b.iter().map(|&x| f(x)).collect::<Vec<_>>().join(sep);
    let mut out: Vec<Vec<u8>> = vec![
        join(&|x| format!("{x:02x}"), ""),
        join(&|x| format!("{x:02X}"), ""),
        join(&|x| format!("{x:02x}"), " "),
        join(&|x| format!("{x:02X}"), " "),
        join(&|x| format!("{x:02x}"), ":"),
        join(&|x| format!("{x:#04x}"), ", "),
        join(&|x| format!("{x:#04X}"), ", "),
        join(&|x| x.to_string(), ", "),
        join(&|x| x.to_string(), ","),
        join(&|x| x.to_string(), " "),
    ]
    .into_iter()
    .map(String::into_bytes)
    .collect();
    out.push(b.to_vec());
    out
}

fn leaks(hay: &[u8]) -> Vec<&'static str> {
    fakes()
        .into_iter()
        .filter(|(name, b)| {
            needles_of(name, b)
                .iter()
                .any(|n| hay.windows(n.len()).any(|w| w == n.as_slice()))
        })
        .map(|(name, _)| name)
        .collect()
}

fn scratch(name: &str) -> PathBuf {
    // one directory per call: tests run in parallel and must never share (or delete) each other's
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-leak-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn image() -> PathBuf {
    let p = scratch("img").join("modes.bin");
    std::fs::write(&p, CORPUS).unwrap();
    p
}

/// Runs the binary; returns (exit code, stdout, stderr) as bytes.
fn run(args: &[&str]) -> (i32, Vec<u8>, Vec<u8>) {
    let o = isolated::bin().args(args).output().unwrap();
    (o.status.code().unwrap(), o.stdout, o.stderr)
}

#[test]
fn the_image_holds_the_secrets_this_test_looks_for() {
    let found = leaks(CORPUS);
    for (name, _) in fakes() {
        // the decimal spellings (PSN, scrambler seed) are what a display would print, not what an image holds
        if name.ends_with("decimal") {
            continue;
        }
        assert!(found.contains(&name), "{name} is not in the corpus image");
    }
}

#[test]
fn show_json_carries_the_keyring_but_none_of_its_keys() {
    let f = image();
    let (code, out, err) = run(&["codeplug", "show", "--file", f.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0);
    assert!(leaks(&out).is_empty(), "stdout carries {:?}", leaks(&out));
    assert!(leaks(&err).is_empty(), "stderr carries {:?}", leaks(&err));
    // the scan ran over a full model: the keyring's keys are listed (slot, alg, id, flags) without bytes
    let j: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let keys = j["keyring"]["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 7);
    assert!(keys.iter().all(|k| k.as_object().unwrap().len() == 4));
    assert_eq!(j["systems"].as_array().unwrap().len(), 4);
    // the Basic Privacy channel shows its kind and no key
    let basic: Vec<_> = j["channels"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["privacy"]["kind"] == "basic")
        .collect();
    assert_eq!(basic.len(), 1);
    assert!(basic[0]["privacy"]["key"] == 0);
    // and the redacted image's own bytes carry none (the model the CLI shows is the redacted one)
    let text = String::from_utf8(out).unwrap();
    assert!(!text.contains("167"), "the Basic key's value");
}

#[test]
fn show_text_in_every_form_carries_no_key() {
    let f = image();
    for what in [
        "channels", "zones", "contacts", "rx-lists", "general", "systems", "keyring", "dtmf",
        "aprs",
    ] {
        let (code, out, err) = run(&[
            "codeplug",
            "show",
            "--file",
            f.to_str().unwrap(),
            "--what",
            what,
        ]);
        assert_eq!(code, 0, "{what}");
        assert!(!out.is_empty(), "{what}");
        assert!(
            leaks(&out).is_empty(),
            "show --what {what} carries {:?}",
            leaks(&out)
        );
        assert!(
            leaks(&err).is_empty(),
            "show --what {what} stderr carries {:?}",
            leaks(&err)
        );
    }
}

#[test]
fn export_csv_carries_no_key() {
    let f = image();
    let dir = scratch("csv").join("out");
    let (code, out, err) = run(&[
        "codeplug",
        "export-csv",
        "--file",
        f.to_str().unwrap(),
        "--out",
        dir.to_str().unwrap(),
    ]);
    assert_eq!(code, 0);
    assert!(leaks(&out).is_empty() && leaks(&err).is_empty());
    let mut n = 0;
    for e in std::fs::read_dir(&dir).unwrap() {
        let e = e.unwrap();
        let bytes = std::fs::read(e.path()).unwrap();
        assert!(!bytes.is_empty());
        assert!(
            leaks(&bytes).is_empty(),
            "{:?} carries {:?}",
            e.file_name(),
            leaks(&bytes)
        );
        n += 1;
    }
    assert_eq!(n, 6);
}

fn assert_clean(what: &str, out: &[u8], err: &[u8]) {
    assert!(
        leaks(out).is_empty(),
        "{what}: stdout carries {:?}",
        leaks(out)
    );
    assert!(
        leaks(err).is_empty(),
        "{what}: stderr carries {:?}",
        leaks(err)
    );
}

#[test]
fn validate_carries_no_key() {
    let f = image();
    for extra in [&[][..], &["--json"][..]] {
        let mut a = vec!["codeplug", "validate", "--file", f.to_str().unwrap()];
        a.extend_from_slice(extra);
        let (code, out, err) = run(&a);
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
        assert!(!out.is_empty());
        assert_clean(&format!("validate {extra:?}"), &out, &err);
    }
    // an image that fails validation prints its problems, and still no key
    let bad = bad_image();
    for extra in [&[][..], &["--json"][..]] {
        let mut a = vec!["codeplug", "validate", "--file", bad.to_str().unwrap()];
        a.extend_from_slice(extra);
        let (code, out, err) = run(&a);
        assert_eq!(code, 3);
        assert!(String::from_utf8_lossy(&out).contains("key_duplicate"));
        assert_clean(&format!("validate bad {extra:?}"), &out, &err);
    }
}

/// The corpus with a second key of the first key's algorithm and ID (an error-level `key_duplicate`).
fn bad_image() -> PathBuf {
    use dm32_codeplug::image::Image;
    let mut cp = dm32_codeplug::model::decode(&Image::from_bytes(CORPUS), Family::Fork);
    // the same algorithm, ID, flags and (fake) key, with no slot yet
    let k = &cp.keyring().keys()[0];
    let k = dm32_codeplug::keyring::Key::new(k.alg(), k.id(), k.flags, k.expose_hex());
    cp.add_key(k).unwrap();
    let p = scratch("bad").join("bad.bin");
    std::fs::write(&p, cp.encode_in_place().unwrap().bytes()).unwrap();
    p
}

fn export_dir(img: &std::path::Path) -> PathBuf {
    let dir = scratch("csvx").join("csv");
    let (code, ..) = run(&[
        "codeplug",
        "export-csv",
        "--file",
        img.to_str().unwrap(),
        "--out",
        dir.to_str().unwrap(),
    ]);
    assert_eq!(code, 0);
    dir
}

#[test]
fn import_csv_prints_no_key_but_writes_the_complete_image() {
    let f = image();
    let csv = export_dir(&f);
    for json in [false, true] {
        let out_img = scratch("imp").join("new.bin");
        let mut a = vec![
            "codeplug",
            "import-csv",
            "--file",
            f.to_str().unwrap(),
            "--csv",
            csv.to_str().unwrap(),
            "--out",
            out_img.to_str().unwrap(),
        ];
        if json {
            a.push("--json");
        }
        let (code, out, err) = run(&a);
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
        assert!(!out.is_empty());
        assert_clean(&format!("import-csv json={json}"), &out, &err);
        // the image is the user's whole codeplug: every key the base held is in it
        let written = std::fs::read(&out_img).unwrap();
        let held = leaks(CORPUS);
        assert!(!held.is_empty());
        let kept = leaks(&written);
        for name in &held {
            assert!(kept.contains(name), "the imported image lost {name}");
        }
    }
}

#[test]
fn a_refused_import_prints_no_key() {
    let bad = bad_image();
    let csv = export_dir(&image());
    for json in [false, true] {
        let out_img = scratch("ref").join("new.bin");
        let mut a = vec![
            "codeplug",
            "import-csv",
            "--file",
            bad.to_str().unwrap(),
            "--csv",
            csv.to_str().unwrap(),
            "--out",
            out_img.to_str().unwrap(),
        ];
        if json {
            a.push("--json");
        }
        let (code, out, err) = run(&a);
        assert_eq!(code, 3);
        assert!(String::from_utf8_lossy(&out).contains("key_duplicate"));
        assert_clean(&format!("refused import json={json}"), &out, &err);
        assert!(!out_img.exists());
    }
}

// --- write ---

/// The two keys only the write test's images hold (FAKE): one on the radio alone, one in the file alone.
fn write_keys() -> [(&'static str, String); 2] {
    [
        ("radio-only", "7aa7".repeat(16)),
        ("file-only", "4bb4".repeat(16)),
    ]
}

fn write_leaks(hay: &[u8]) -> Vec<&'static str> {
    let mut found = leaks(hay);
    for (name, hex) in write_keys() {
        let b: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        if needles(&b)
            .iter()
            .any(|n| hay.windows(n.len()).any(|w| w == n.as_slice()))
        {
            found.push(name);
        }
    }
    found
}

/// The modes corpus with `key` added.
fn corpus_with(alg: dm32_codeplug::keyring::KeyAlg, id: u16, hex: &str) -> Vec<u8> {
    use dm32_codeplug::image::Image;
    let mut cp = dm32_codeplug::model::decode(&Image::from_bytes(CORPUS), Family::Fork);
    cp.add_key(dm32_codeplug::keyring::Key::new(alg, id, 0, hex))
        .unwrap();
    cp.encode_in_place().unwrap().bytes().to_vec()
}

/// `codeplug write` of `file` to a sim holding `radio`, through the library entry; (exit, stdout, stderr).
fn write_on_sim(radio: &[u8], file: &[u8], dry_run: bool) -> (i32, Vec<u8>, Vec<u8>) {
    write_on_sim_with(radio, file, dry_run, dm32_sim::Faults::default())
}

/// As [`write_on_sim`], with the sim's `faults`.
fn write_on_sim_with(
    radio: &[u8],
    file: &[u8],
    dry_run: bool,
    faults: dm32_sim::Faults,
) -> (i32, Vec<u8>, Vec<u8>) {
    use rf_tui::gates::{WriteEnv, WriteRequest, WriteWhat, run_write_with};
    let d = scratch("write");
    let f = d.join("new.bin");
    std::fs::write(&f, file).unwrap();
    let req = WriteRequest {
        what: WriteWhat::File(f),
        keep_identity: false,
        backup: Some(d.join("backup.bin")),
        dry_run,
        yes: true,
        allow_scripted: false,
        expect_plan: None,
        // the key changes are the point here: let deletions and replacements through to the confirmation
        replace_keys: true,
        // the X path's refusals are driven here (`refuse_xs`)
        cps: true,
        family: None,
        accept_clear_transmit: false,
        clear_by_typing: false,
        accept_unknown_build: false,
    };
    let mut cfg = dm32_sim::SimConfig::firmware_dm32().with_codeplug(radio);
    cfg.faults = faults;
    let sim = dm32_sim::SimRadio::new(cfg);
    let mut env = WriteEnv {
        known_good: rf_tui::compat::embedded_list(),
        data_dir: None,
        pacing: rf_tui::write::Pacing {
            delay: Box::new(|_| {}),
        },
        keep_awake: Box::new(|_| Box::new(())),
        ..WriteEnv::default()
    };
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_write_with(
        move |_| Ok(dm32_proto::guard::ReadOnlyGuard::new(sim)),
        "sim",
        &req,
        &mut env,
        &mut std::io::empty(),
        &mut o,
        &mut e,
    );
    // the backup is the radio's own bytes: every key it held is in it
    let backup = std::fs::read(d.join("backup.bin")).unwrap_or_default();
    if !backup.is_empty() {
        let kept = write_leaks(&backup);
        for name in write_leaks(radio) {
            assert!(kept.contains(&name), "the backup lost {name}");
        }
    }
    (code, o, e)
}

#[test]
fn write_prints_no_key_and_names_key_changes_by_id_only() {
    use dm32_codeplug::keyring::KeyAlg;
    let [(_, radio_key), (_, file_key)] = write_keys();
    let radio = corpus_with(KeyAlg::Dmr, 201, &radio_key);
    let file = corpus_with(KeyAlg::P25, 0x4242, &file_key);
    // the same slot on both sides: the radio's key is named as replaced (key_changes names the radio's key then)
    for dry in [true, false] {
        let (code, out, err) = write_on_sim(&radio, &file, dry);
        let text = String::from_utf8_lossy(&out);
        assert_eq!(
            code,
            0,
            "dry={dry}\n{text}\n{}",
            String::from_utf8_lossy(&err)
        );
        assert!(text.contains("  replaced: dmr key, ID 201\n"), "{text}");
        assert!(
            write_leaks(&out).is_empty(),
            "dry={dry}: stdout carries {:?}",
            write_leaks(&out)
        );
        assert!(
            write_leaks(&err).is_empty(),
            "dry={dry}: stderr carries {:?}",
            write_leaks(&err)
        );
    }
    // a key the radio does not have, and one the file drops
    for (radio, file, line) in [
        (
            CORPUS.to_vec(),
            file.clone(),
            "  added: p25 key, ID 16962\n",
        ),
        (
            radio.clone(),
            CORPUS.to_vec(),
            "  deleted: dmr key, ID 201\n",
        ),
    ] {
        let (code, out, err) = write_on_sim(&radio, &file, true);
        let text = String::from_utf8_lossy(&out);
        assert_eq!(code, 0, "{text}\n{}", String::from_utf8_lossy(&err));
        assert!(text.contains(line), "{line:?} missing:\n{text}");
        assert!(write_leaks(&out).is_empty() && write_leaks(&err).is_empty());
    }
}

#[test]
fn a_refused_write_prints_no_key() {
    // the file fails validation (key_duplicate): its problems are printed, no key
    let bad = std::fs::read(bad_image()).unwrap();
    let (code, out, err) = write_on_sim(CORPUS, &bad, false);
    assert_eq!(code, 3, "{}", String::from_utf8_lossy(&err));
    assert!(String::from_utf8_lossy(&out).contains("key_duplicate"));
    assert_clean("refused write", &out, &err);
}

/// Every spelling of the first bytes of `b` that an error message could print: contiguous hex, the `{:02X?}` list
/// form with and without `0x`, upper and lower case, and decimal.
fn list_needles(b: &[u8]) -> Vec<String> {
    let b = &b[..b.len().min(4)];
    let join =
        |f: &dyn Fn(u8) -> String, sep: &str| b.iter().map(|&x| f(x)).collect::<Vec<_>>().join(sep);
    let mut v = Vec::new();
    for sep in ["", " ", ", ", ",", ":"] {
        v.push(join(&|x| format!("{x:02X}"), sep));
        v.push(join(&|x| format!("{x:02x}"), sep));
        v.push(join(&|x| format!("{x:#04X}"), sep));
        v.push(join(&|x| format!("{x:#04x}"), sep));
        v.push(join(&|x| x.to_string(), sep));
    }
    v
}

#[test]
fn a_refused_x2_into_the_settings_area_prints_no_key_in_any_format() {
    use dm32_codeplug::keyring::KeyAlg;
    let [_, (_, file_key)] = write_keys();
    let file = corpus_with(KeyAlg::P25, 0x4242, &file_key);
    // the radio holds the corpus; the file adds one key, so the plan is the settings area (0xE000) and nothing else:
    // X 1 is the 1st X, its frames the 2nd on. Refuse the nth X and, as the retry (X 1, then the same frames) sends that
    // frame as the 2nth, refuse that too: the write fails on that X 2, for each frame of the sector in turn
    let key: Vec<u8> = (0..file_key.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&file_key[i..i + 2], 16).unwrap())
        .collect();
    let mut refused = 0;
    for n in 2..=5u32 {
        let faults = dm32_sim::Faults {
            refuse_xs: vec![n, 2 * n],
            ..Default::default()
        };
        let (code, out, err) = write_on_sim_with(CORPUS, &file, false, faults);
        let text = String::from_utf8_lossy(&err);
        if code == 0 {
            continue; // fewer frames than n
        }
        assert_eq!(code, 6, "X {n}: {text}");
        assert!(text.contains("the radio refused"), "X {n}: {text}");
        refused += 1;
        for (what, hay) in [("stderr", &err), ("stdout", &out)] {
            let hay = String::from_utf8_lossy(hay);
            for needle in list_needles(&key) {
                assert!(
                    !hay.contains(&needle),
                    "X {n}: {what} carries {needle:?}:\n{hay}"
                );
            }
            assert!(
                write_leaks(hay.as_bytes()).is_empty(),
                "X {n}: {what}: {hay}"
            );
        }
    }
    assert!(refused >= 2, "only {refused} refused frames were driven");
}

/// The upstream corpus's FAKE secrets (conformance/upstream/corpus.mjs `FAKE`): the T3 key and its PSN, the three
/// per-system AES-256 traffic keys, the unknown type's raw secret and the fork keyring record's key. (Its NXDN seeds
/// are small numbers that a display prints for other reasons, so they are not looked for.)
fn upstream_fakes() -> Vec<(&'static str, Vec<u8>)> {
    let rep = |p: &[u8], n: usize| p.iter().cycle().take(n).copied().collect::<Vec<u8>>();
    vec![
        ("t3 key", rep(&[0xA5, 0x5A], 16)),
        ("aes north 0", rep(&[0x3C, 0xC3], 32)),
        ("aes north 255", rep(&[0xC3, 0x3C], 32)),
        ("aes south 0", rep(&[0x5A, 0xA5], 32)),
        (
            "raw secret",
            vec![0xA5, 0x5A, 0xC3, 0x3C, 0xA5, 0x5A, 0xC3, 0x3C],
        ),
        ("fork key", rep(&[0xC4, 0x4C], 32)),
        ("t3 psn decimal", b"1193046".to_vec()),
    ]
}

fn upstream_leaks(hay: &[u8]) -> Vec<&'static str> {
    upstream_fakes()
        .into_iter()
        .filter(|(_, b)| {
            needles(b)
                .iter()
                .any(|n| hay.windows(n.len()).any(|w| w == n.as_slice()))
        })
        .map(|(name, _)| name)
        .collect()
}

/// Upstream's per-system traffic keys and secrets leave the CLI as the fork's do not: `codeplug show --family upstream`
/// (JSON and text), the CSV export and the TUI's autosaved draft of the upstream corpus carry none of its keys, while
/// the image itself holds them all (the positive control).
#[test]
fn upstream_show_csv_and_draft_carry_no_key() {
    use dm32_codeplug::csv::export_all;
    use dm32_codeplug::image::Image;
    use dm32_codeplug::keyring::redacted;
    use dm32_codeplug::model::decode;
    use rf_tui::tui::editor::{Draft, Editor, EditorSource};
    const UP: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");
    let control: Vec<&str> = upstream_leaks(UP);
    for (name, _) in upstream_fakes() {
        if !name.ends_with("decimal") {
            assert!(
                control.contains(&name),
                "{name} is not in the upstream corpus"
            );
        }
    }
    let p = scratch("up").join("up.bin");
    std::fs::write(&p, UP).unwrap();
    let f = p.to_str().unwrap();
    for args in [
        vec![
            "codeplug", "show", "--file", f, "--family", "upstream", "--json",
        ],
        vec![
            "codeplug", "show", "--file", f, "--family", "upstream", "--what", "systems",
        ],
        vec![
            "codeplug", "show", "--file", f, "--family", "upstream", "--what", "channels",
        ],
    ] {
        let (code, out, err) = run(&args);
        assert_eq!(code, 0, "{args:?}: {}", String::from_utf8_lossy(&err));
        assert!(
            upstream_leaks(&out).is_empty(),
            "{args:?} stdout carries {:?}",
            upstream_leaks(&out)
        );
        assert!(
            upstream_leaks(&err).is_empty(),
            "{args:?} stderr carries {:?}",
            upstream_leaks(&err)
        );
    }
    let cp = decode(&Image::from_bytes(UP), Family::Upstream);
    for file in export_all(&redacted(&cp)) {
        assert!(
            upstream_leaks(&file.bytes).is_empty(),
            "{} carries {:?}",
            file.name,
            upstream_leaks(&file.bytes)
        );
    }
    let dir = scratch("up-draft");
    let ed = Editor::open(
        Image::from_bytes(UP),
        EditorSource::File(p.clone()),
        Family::Upstream,
    );
    Draft {
        dir: dir.join("drafts"),
    }
    .save(&ed)
    .unwrap();
    for name in ["current.bin", "current.json"] {
        let b = std::fs::read(dir.join("drafts").join(name)).unwrap();
        assert!(
            upstream_leaks(&b).is_empty(),
            "draft {name} carries {:?}",
            upstream_leaks(&b)
        );
    }
}
