//! Who may mint a `WritePermit`: the source-level half of the permit's protection (the type-level half is in
//! `guard.rs`'s docs). Scans every crate's `src/` and fails on a caller outside the allowed files.

use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/dm32-proto sits two levels down")
        .to_path_buf()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Every `.rs` file under `crates/*/src`, as a workspace-relative path with `/` separators, and its text.
fn sources() -> Vec<(String, String)> {
    let root = workspace();
    let mut files = Vec::new();
    for c in std::fs::read_dir(root.join("crates")).unwrap().flatten() {
        let src = c.path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
        let build = c.path().join("build.rs");
        if build.is_file() {
            files.push(build);
        }
    }
    assert!(files.len() > 20, "the scan found too few files: {files:?}");
    files
        .into_iter()
        .map(|p| {
            let rel = p
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            (rel, std::fs::read_to_string(&p).unwrap())
        })
        .collect()
}

/// Files whose code (not comments) contains `needle`.
fn users(needle: &str) -> Vec<String> {
    sources()
        .into_iter()
        .filter(|(_, text)| {
            text.lines()
                .map(str::trim_start)
                .filter(|l| !l.starts_with("//"))
                .any(|l| l.contains(needle))
        })
        .map(|(f, _)| f)
        .collect()
}

const GATES: &str = "crates/rf-tui/src/gates.rs";

#[test]
fn only_the_gate_module_mints_a_permit() {
    for f in users("WritePermit::new") {
        assert!(
            f == GATES || f == "crates/dm32-proto/src/guard.rs",
            "{f} constructs a WritePermit: only {GATES} may (after every gate has passed)"
        );
    }
}

#[test]
fn only_the_gate_module_and_the_test_token_implement_gates_passed() {
    for f in users("GatesPassed for") {
        assert!(
            f == GATES || f == "crates/dm32-proto/src/testutil.rs",
            "{f} implements GatesPassed: only {GATES} may"
        );
    }
}

#[test]
fn the_test_token_stays_out_of_shipped_code() {
    for f in users("TestGates") {
        assert_eq!(
            f, "crates/dm32-proto/src/testutil.rs",
            "{f} names the test-only token"
        );
    }
}

/// The lint half: a crate that cannot write `unsafe` cannot implement the `unsafe trait GatesPassed`.
#[test]
fn unsafe_code_lints_stay_in_place() {
    let root = workspace().join("crates");
    let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap();
    for f in ["dm32-codeplug/src/lib.rs", "dm32-sim/src/lib.rs"] {
        assert!(
            read(f).contains("#![forbid(unsafe_code)]"),
            "{f} must forbid unsafe code"
        );
    }
    for f in [
        "dm32-proto/src/lib.rs",
        "rf-tui/src/lib.rs",
        "rf-tui/src/main.rs",
    ] {
        assert!(
            read(f).contains("#![deny(unsafe_code)]"),
            "{f} must deny unsafe code"
        );
    }
    // where unsafe is allowed back in, by file
    let allowed = [
        "crates/rf-tui/src/safe_write.rs",
        "crates/dm32-proto/src/guard.rs",
        "crates/dm32-proto/src/testutil.rs",
        GATES,
    ];
    for f in users("allow(unsafe_code)") {
        assert!(
            allowed.contains(&f.as_str()),
            "{f} allows unsafe code: add it to this list only with a reason"
        );
    }
}
