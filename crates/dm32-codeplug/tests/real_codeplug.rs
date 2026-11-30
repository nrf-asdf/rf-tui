//! Real-radio acceptance: a codeplug read from the radio must decode, export and round-trip the way the web app's
//! own JS does. Gated on two env vars, so a normal `cargo test` skips it:
//!   DM32_CODEPLUG_FILE     the image (`rf-tui codeplug read --out`)
//!   DM32_CODEPLUG_JS_DIR   the output of `conformance/codeplug/decode-local.sh IMAGE DIR`
//! The image is a person's data and test output can land in logs: every failure here names a JSON pointer, a CSV
//! row and column, or a byte offset, never a value.
use dm32_codeplug::csv::export_all;
use dm32_codeplug::image::Image;
use dm32_codeplug::model::{decode, encode};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

mod common;
use common::{canon, rows, tagged_row_diffs};

const MAX_REPORTED: usize = 20;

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
    let golden: Value = serde_json::from_slice(
        &std::fs::read(js_dir.join("decoded.json")).expect("read decoded.json"),
    )
    .expect("decoded.json is JSON");
    let sha: String = Sha256::digest(&bytes)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect();
    assert_eq!(
        Some(sha.as_str()),
        golden["corpus_sha256"].as_str(),
        "decoded.json was made from a different image than DM32_CODEPLUG_FILE"
    );
    let img = Image::from_bytes(&bytes);
    let cp = decode(&img);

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
    for name in ["contacts.csv", "rx-group-lists.csv", "zones.csv"] {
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
    let (got, want) = (rows(&get("channels.csv")), rows(&js("channels.csv")));
    let tagged_rows: Vec<usize> = cp
        .channels
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind.is_some())
        .map(|(i, _)| i + 1)
        .collect();
    // Untagged rows must match whole; tagged rows on every column but PARAM_COLUMNS.
    let mut found = cell_diffs(&got, &want, |r| tagged_rows.contains(&r));
    if got.len() == want.len() && !want.is_empty() {
        for &r in &tagged_rows {
            for c in tagged_row_diffs(&want[0], &got[r], &want[r]) {
                found.push(format!(
                    "row {} column {} ({}) [tagged]",
                    r + 1,
                    c + 1,
                    want[0][c]
                ));
            }
        }
    }
    report("channels.csv vs the JS export", found);

    // 3. round trip
    let out = encode(&cp).expect("encode(decode(image))");
    assert_eq!(out.bytes().len(), bytes.len(), "re-encoded image length");
    let found: Vec<String> = out
        .bytes()
        .iter()
        .zip(&bytes)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| format!("byte offset {i:#x}"))
        .collect();
    report("encode(decode(image)) vs image", found);
    eprintln!(
        "real codeplug OK: {} channels ({} tagged), {} zones, {} contacts, {} rx lists",
        cp.channels.len(),
        tagged_rows.len(),
        cp.zones.len(),
        cp.contacts.len(),
        cp.rx_lists.len()
    );
}
