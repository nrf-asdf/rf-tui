//! Real-radio acceptance: a codeplug read from the radio must decode, export and re-encode the way the web app's
//! own JS does. Gated on two env vars, so a normal `cargo test` skips it:
//!   DM32_CODEPLUG_FILE     the image (`rf-tui codeplug read --out`)
//!   DM32_CODEPLUG_JS_DIR   the output of `conformance/codeplug/decode-local.sh IMAGE DIR`: decoded.json (with the
//!                          settings area's `kv_state`), encoded.bin (the JS `encode(decode(image))`), redacted.bin and
//!                          redacted-encoded.bin (the JS `withoutSecrets` of the image and of encoded.bin) and six CSVs
//! The round trip is compared with the JS's own encode, not with the image: a codeplug the web app itself rewrites
//! (a packed zone table, a cleared stale bit) must match what the web app writes, not what was read.
//! `harness_self_test` runs the same check on the corpus when Node and the pinned web app are available.
//! The image is a person's data and test output can land in logs: every failure here names a JSON pointer, a CSV
//! row and column, or a byte offset, never a value.
use dm32_codeplug::Family;
use dm32_codeplug::csv::export_all;
use dm32_codeplug::image::Image;
use dm32_codeplug::keyring::{redacted, without_secrets};
use dm32_codeplug::model::{decode, encode};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

mod common;
use common::{canon, rows};

const MAX_REPORTED: usize = 20;

/// `validate` of the model against the web app's `validate` of the same image (validate.json), problem by problem, then
/// `encode_checked` against the web app's Save rule: it refuses exactly when the web app has an error, else writes
/// the JS encoded.bin. Failures name the problem's position and its code only; the params can hold names.
fn check_validate(cp: &dm32_codeplug::model::Codeplug, bytes: &[u8], js_dir: &Path) {
    use dm32_codeplug::validate::{EncodeRefused, Level, ValidateOpts, encode_checked, validate};
    let want: Vec<Value> = serde_json::from_slice(
        &std::fs::read(js_dir.join("validate.json")).expect("read validate.json"),
    )
    .expect("validate.json is JSON");
    let opts = ValidateOpts::dm32_default();
    let got = validate(cp, &opts);
    let mut found = vec![];
    for (i, (g, w)) in got.iter().zip(&want).enumerate() {
        let gv = canon(serde_json::to_value(g).unwrap());
        let mut wv = w.clone();
        wv.as_object_mut().unwrap().remove("item_index");
        if gv != canon(wv) {
            found.push(format!(
                "problem {i} (ours {}, theirs {})",
                g.code,
                w["code"].as_str().unwrap_or("?")
            ));
        } else if g.index != w["item_index"].as_u64().map(|n| n as usize) {
            found.push(format!("problem {i} ({}): the item's position", g.code));
        }
    }
    if got.len() != want.len() {
        found.push(format!("problem count {} vs {}", got.len(), want.len()));
    }
    report(
        "validate vs validate.json (problem positions and codes)",
        found,
    );
    let errors = want.iter().filter(|p| p["level"] == "error").count();
    let mut counts = std::collections::BTreeMap::new();
    for p in &want {
        *counts
            .entry(format!(
                "{} {}",
                p["level"].as_str().unwrap(),
                p["code"].as_str().unwrap()
            ))
            .or_insert(0usize) += 1;
    }
    eprintln!(
        "validate: {} problems ({errors} errors): {counts:?}",
        want.len()
    );
    let mut live = cp.clone();
    match encode_checked(&mut live, &opts) {
        Err(EncodeRefused::Problems(ps)) => {
            assert!(
                errors > 0,
                "encode_checked refused where the web app has no error"
            );
            assert!(
                ps.iter().all(|p| p.level == Level::Error) && ps.len() == errors,
                "refusal lists the errors"
            );
        }
        Err(e) => panic!("encode_checked failed past validation: {e}"),
        Ok(img) => {
            assert_eq!(
                errors, 0,
                "encode_checked wrote an image where the web app has an error"
            );
            let enc = std::fs::read(js_dir.join("encoded.bin")).expect("read encoded.bin");
            let bad: Vec<usize> = (0..enc.len().min(img.bytes().len()))
                .filter(|&i| enc[i] != img.bytes()[i])
                .take(8)
                .collect();
            assert!(
                bad.is_empty() && enc.len() == img.bytes().len(),
                "encode_checked vs encoded.bin: byte offsets {bad:x?}"
            );
        }
    }
    let _ = bytes;
}

/// JSON pointers where `a` and `b` differ (a missing key, a different length or a different leaf).
fn json_diffs(ptr: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                let p = format!("{ptr}/{k}");
                match (x.get(k), y.get(k)) {
                    (Some(l), Some(r)) => json_diffs(&p, l, r, out),
                    _ => out.push(format!("{p} (present on one side only)")),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push(format!("{ptr} (length {} vs {})", x.len(), y.len()));
            }
            for (i, (l, r)) in x.iter().zip(y).enumerate() {
                json_diffs(&format!("{ptr}/{i}"), l, r, out);
            }
        }
        _ if a != b => out.push(ptr.to_string()),
        _ => {}
    }
}

fn report(what: &str, mut found: Vec<String>) {
    if found.is_empty() {
        return;
    }
    let total = found.len();
    found.truncate(MAX_REPORTED);
    panic!(
        "{what}: {total} difference(s), first {}:\n  {}",
        found.len(),
        found.join("\n  ")
    );
}

/// Cell differences by (row, column header), CSV rows counted from 1 with the header as row 1.
fn cell_diffs(
    got: &[Vec<String>],
    want: &[Vec<String>],
    skip_row: impl Fn(usize) -> bool,
) -> Vec<String> {
    let mut out = vec![];
    if got.len() != want.len() {
        out.push(format!("row count {} vs {}", got.len(), want.len()));
    }
    for (r, (g, w)) in got.iter().zip(want).enumerate() {
        if skip_row(r) {
            continue;
        }
        if g.len() != w.len() {
            out.push(format!("row {}: {} vs {} cells", r + 1, g.len(), w.len()));
        }
        for (c, (x, y)) in g.iter().zip(w).enumerate() {
            if x != y {
                out.push(format!("row {} column {} ({})", r + 1, c + 1, want[0][c]));
            }
        }
    }
    out
}

/// Holds the Rust crate to the web app's output for `bytes`, as written into `js_dir` by decode-local.sh.
fn check(bytes: &[u8], js_dir: &Path) {
    let golden: Value = serde_json::from_slice(
        &std::fs::read(js_dir.join("decoded.json")).expect("read decoded.json"),
    )
    .expect("decoded.json is JSON");
    let sha: String = Sha256::digest(bytes)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect();
    assert_eq!(
        Some(sha.as_str()),
        golden["corpus_sha256"].as_str(),
        "decoded.json was made from a different image than DM32_CODEPLUG_FILE"
    );
    let img = Image::from_bytes(bytes);
    let cp = decode(&img, Family::Fork);

    // 0. the settings area's condition (valid / empty / bad / newer), as the web app's decodeArea says
    assert_eq!(
        serde_json::to_value(cp.kv_state()).unwrap(),
        golden["kv_state"],
        "settings area condition differs from decoded.json kv_state"
    );

    // 1. decode
    let ours = canon(serde_json::to_value(&cp).unwrap());
    let mut found = vec![];
    json_diffs("", &ours, &canon(golden["codeplug"].clone()), &mut found);
    report("decode vs decoded.json (JSON pointers)", found);

    // 2. CSV
    let files = export_all(&cp);
    let get = |name: &str| files.iter().find(|f| f.name == name).unwrap().bytes.clone();
    let js = |name: &str| {
        std::fs::read(js_dir.join(name)).unwrap_or_else(|_| panic!("read {name} from the JS dir"))
    };
    for name in [
        "contacts.csv",
        "rx-group-lists.csv",
        "dtmf-contacts.csv",
        "aprs.csv",
        "channels.csv",
        "zones.csv",
    ] {
        let (got, want) = (get(name), js(name));
        let mut found = cell_diffs(&rows(&got), &rows(&want), |_| false);
        if found.is_empty() && got != want {
            let at = got
                .iter()
                .zip(&want)
                .position(|(a, b)| a != b)
                .unwrap_or(got.len().min(want.len()));
            found.push(format!("cells equal, bytes differ at offset {at}"));
        }
        report(&format!("{name} vs the JS export"), found);
    }

    // 3. re-encode: the Rust encode(decode(image)) against the web app's own encode(decode(image))
    let js_encoded =
        std::fs::read(js_dir.join("encoded.bin")).expect("read encoded.bin from the JS dir");
    let out = encode(&cp).expect("encode(decode(image))");
    let mut found = vec![];
    if out.bytes().len() != js_encoded.len() {
        found.push(format!(
            "length {} vs {}",
            out.bytes().len(),
            js_encoded.len()
        ));
    }
    found.extend(
        out.bytes()
            .iter()
            .zip(&js_encoded)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, _)| format!("byte offset {i:#x}")),
    );
    report("encode(decode(image)) vs the JS encoded.bin", found);

    // 4. the secrets taken out, byte for byte as the web app's withoutSecrets does: of the image, of the re-encoded
    // image (the redacted model is never encoded: the in-crate keyring test proves its image equals
    // without_secrets(encode(live)), so the JS comparison below covers it too)
    let offsets = |got: &[u8], name: &str| {
        let want = std::fs::read(js_dir.join(name)).unwrap_or_else(|_| panic!("read {name}"));
        let mut found = vec![];
        if got.len() != want.len() {
            found.push(format!("length {} vs {}", got.len(), want.len()));
        }
        found.extend(
            got.iter()
                .zip(&want)
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .take(MAX_REPORTED)
                .map(|(i, _)| format!("byte offset {i:#x}")),
        );
        found
    };
    report(
        "without_secrets(image) vs the JS redacted.bin",
        offsets(without_secrets(&img, Family::Fork).bytes(), "redacted.bin"),
    );
    report(
        "without_secrets(encode(decode(image))) vs the JS redacted-encoded.bin",
        offsets(
            without_secrets(&out, Family::Fork).bytes(),
            "redacted-encoded.bin",
        ),
    );
    report(
        "without_secrets(encode(live model)) vs the JS redacted-encoded.bin",
        offsets(
            without_secrets(&encode(&cp).expect("encode(live)"), Family::Fork).bytes(),
            "redacted-encoded.bin",
        ),
    );
    // a redacted model is never encoded: it must refuse
    assert!(
        encode(&redacted(&cp)).is_err(),
        "encode(redacted) must refuse"
    );
    common::assert_integrity_silent(&cp, "the real image");
    check_validate(&cp, bytes, js_dir);
    eprintln!(
        "real codeplug OK: {} channels ({} tagged), {} zones, {} contacts, {} rx lists, {} DTMF, {} APRS",
        cp.channels().len(),
        cp.channels().iter().filter(|e| e.kind().is_some()).count(),
        cp.zones().len(),
        cp.contacts().len(),
        cp.rx_lists().len(),
        cp.dtmf_contacts().len(),
        cp.aprs().len()
    );
}

#[test]
fn real_codeplug_matches_the_web_apps_decoder() {
    let (file, js_dir) = match (
        std::env::var_os("DM32_CODEPLUG_FILE"),
        std::env::var_os("DM32_CODEPLUG_JS_DIR"),
    ) {
        (Some(f), Some(d)) => (PathBuf::from(f), PathBuf::from(d)),
        _ => {
            eprintln!(
                "skipping: set DM32_CODEPLUG_FILE and DM32_CODEPLUG_JS_DIR to run the real-radio check"
            );
            return;
        }
    };
    let bytes = std::fs::read(&file).expect("read DM32_CODEPLUG_FILE");
    check(&bytes, &js_dir);
    check_csv_round_trip(&bytes, &js_dir);
}

/// The image's own CSV export imported into its own decode: a no-op. The save path's encoder must then write what
/// the web app's `encode(decode(image))` writes (encoded.bin), and validate must still equal the web app's
/// (validate.json). (Not run on the corpus: its live tag of an unknown kind exports as DMR, which the web app's own
/// import then makes plain; csv-import-cases.json `rt_corpus` holds that.) Prints counts and codes only.
fn check_csv_round_trip(bytes: &[u8], js_dir: &Path) {
    use dm32_codeplug::csv::import_all;
    let img = Image::from_bytes(bytes);
    let mut cp = decode(&img, Family::Fork);
    let files: Vec<(String, String)> = export_all(&cp)
        .into_iter()
        .map(|f| {
            (
                f.name.to_string(),
                String::from_utf8(f.bytes).expect("UTF-8"),
            )
        })
        .collect();
    let r = import_all(&mut cp, &files);
    let mut codes = std::collections::BTreeMap::new();
    for x in &r.results {
        for p in &x.result.problems {
            *codes.entry(p.code.clone()).or_insert(0) += 1;
        }
    }
    eprintln!(
        "CSV round trip: {} files, {} skipped, added {}, updated {}, removed {}, problems {codes:?}",
        r.results.len(),
        r.skipped.len(),
        r.results.iter().map(|x| x.result.added).sum::<usize>(),
        r.results.iter().map(|x| x.result.updated).sum::<usize>(),
        r.results.iter().map(|x| x.result.removed).sum::<usize>(),
    );
    assert!(r.skipped.is_empty(), "a file of its own export was skipped");
    assert_eq!(
        r.results
            .iter()
            .map(|x| x.result.added + x.result.removed)
            .sum::<usize>(),
        0,
        "the round trip added or removed records"
    );
    check_validate(&cp, bytes, js_dir);
    let js_encoded =
        std::fs::read(js_dir.join("encoded.bin")).expect("read encoded.bin from the JS dir");
    let out = cp.encode_in_place().expect("encode after the round trip");
    let found: Vec<String> = out
        .bytes()
        .iter()
        .zip(&js_encoded)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| format!("offset {i:#x}"))
        .collect();
    report("CSV round trip, then encode, vs the JS encoded.bin", found);
    eprintln!("CSV round trip OK: the image is unchanged");
}

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

/// Runs decode-local.sh on the corpus and the check on its output, then breaks encoded.bin and decoded.json's
/// kv_state and expects the check to fail naming offsets or pointers only. Skipped without Node
/// or the pinned web app checkout (conformance/regen.sh needs them too).
#[test]
fn harness_self_test() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let webapp = std::env::var_os("DM32_WEBAPP_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| lib_sh_default("webapp"));
    let node = std::process::Command::new("node").arg("--version").output();
    if !webapp.is_dir() || !node.is_ok_and(|o| o.status.success()) {
        eprintln!("skipping: needs node and the web app checkout");
        return;
    }
    let dir = std::env::temp_dir().join(format!("dm32-selftest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let image = dir.join("corpus.bin");
    std::fs::write(&image, CORPUS).unwrap();
    let js = dir.join("js");
    let run = std::process::Command::new(root.join("conformance/codeplug/decode-local.sh"))
        .arg(&image)
        .arg(&js)
        .output()
        .expect("run decode-local.sh");
    assert!(
        run.status.success(),
        "decode-local.sh failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    check(CORPUS, &js);

    // the modes corpus holds a keyring, system secrets and Basic Privacy keys (FAKE): the same check over it holds the
    // secrets' redaction to the web app's too
    let modes = dir.join("modes.bin");
    std::fs::write(&modes, MODES).unwrap();
    let js_modes = dir.join("js-modes");
    let run = std::process::Command::new(root.join("conformance/codeplug/decode-local.sh"))
        .arg(&modes)
        .arg(&js_modes)
        .output()
        .expect("run decode-local.sh on the modes corpus");
    assert!(
        run.status.success(),
        "decode-local.sh failed on the modes corpus: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    check(MODES, &js_modes);

    // a broken encoded.bin must be reported by byte offset, and only by offset
    let mut enc = std::fs::read(js.join("encoded.bin")).unwrap();
    enc[0x80] ^= 0xFF;
    enc[0x3000] ^= 0x01;
    std::fs::write(js.join("encoded.bin"), &enc).unwrap();
    let msg = panic_message(|| check(CORPUS, &js));
    assert!(
        msg.contains("byte offset 0x80") && msg.contains("byte offset 0x3000"),
        "{msg}"
    );
    enc[0x80] ^= 0xFF;
    enc[0x3000] ^= 0x01;
    std::fs::write(js.join("encoded.bin"), &enc).unwrap();

    // a different settings area condition must be caught
    let mut golden: Value =
        serde_json::from_slice(&std::fs::read(js.join("decoded.json")).unwrap()).unwrap();
    golden["kv_state"] = Value::from("bad");
    std::fs::write(
        js.join("decoded.json"),
        serde_json::to_vec(&golden).unwrap(),
    )
    .unwrap();
    let msg = panic_message(|| check(CORPUS, &js));
    assert!(msg.contains("settings area condition"), "{msg}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn panic_message(f: impl FnOnce() + std::panic::UnwindSafe) -> String {
    let err = std::panic::catch_unwind(f).expect_err("the check should have failed");
    err.downcast_ref::<String>()
        .cloned()
        .or_else(|| err.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_default()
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
