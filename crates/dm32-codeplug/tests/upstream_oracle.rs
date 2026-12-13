//! The upstream RadioFoundry codeplug oracle (conformance/codeplug-upstream/): goldens written by upstream's own
//! editor, `site/static/js` at UPSTREAM.lock's `[radiofoundry_site]` commit, through `conformance/upstream/regen.sh`
//! (corpus, decode, encode, validate, CSV import and export, settings-area merge). The crate's upstream family is held
//! to them later; this file only keeps them honest. Never edit a golden by hand.
//!
//! `goldens_match_upstream_editor` needs the upstream clone (`DM32_UPSTREAM_DIR`, default
//! `~/Projects/github.com/RadioFoundry/RadioFoundry`, holding the pinned commit) and `node`; it runs `regen.sh --check`
//! and skips with a message without them.

use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::process::Command;

fn conformance(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../conformance")
        .join(path)
}

/// Exit code of the conformance scripts when node or the pinned clone is missing.
const UNAVAILABLE: i32 = 3;

/// The `commit` of an UPSTREAM.lock section.
fn pinned(section: &str) -> String {
    let lock = std::fs::read_to_string(conformance("../UPSTREAM.lock")).unwrap();
    let mut inside = false;
    for line in lock.lines() {
        if line.starts_with('[') {
            inside = line == format!("[{section}]");
        } else if inside && let Some(v) = line.strip_prefix("commit = ") {
            return v.trim_matches('"').to_string();
        }
    }
    panic!("UPSTREAM.lock has no [{section}] commit");
}

fn golden_json(name: &str) -> serde_json::Value {
    let text = std::fs::read_to_string(conformance("codeplug-upstream").join(name)).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn goldens_name_the_pin_and_the_corpus() {
    // every golden was written at the pinned commit, and decode.json is of the committed corpus.bin
    let pin = pinned("radiofoundry_site");
    assert_eq!(pin.len(), 40, "[radiofoundry_site] pins a full commit");
    for name in [
        "decode.json",
        "encode-cases.json",
        "validate-cases.json",
        "csv-import-cases.json",
        "kvmerge-cases.json",
    ] {
        assert_eq!(
            golden_json(name)["upstream_commit"],
            pin.as_str(),
            "{name} was not written at the pinned commit: run conformance/upstream/regen.sh"
        );
    }
    let corpus = std::fs::read(conformance("codeplug-upstream/corpus.bin")).unwrap();
    assert_eq!(corpus.len(), 0x120000);
    let sha: String = Sha256::digest(&corpus)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(golden_json("decode.json")["corpus_sha256"], sha.as_str());
}

#[test]
fn goldens_match_upstream_editor() {
    let out = Command::new("bash")
        .arg(conformance("upstream/regen.sh"))
        .arg("--check")
        .output()
        .unwrap();
    if out.status.code() == Some(UNAVAILABLE) {
        eprintln!(
            "skipping goldens_match_upstream_editor: no node or no upstream RadioFoundry clone holding the pinned commit ({})",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return;
    }
    assert_eq!(
        out.status.code(),
        Some(0),
        "the goldens differ from upstream's editor at the pin: run conformance/upstream/regen.sh\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
