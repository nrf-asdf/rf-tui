//! Who may mint a `WritePermit`: the source-level half of the permit's protection (the type-level half is in
//! `guard.rs`'s docs). Scans every `.rs` file of every crate (`src`, `tests`, `examples`, `benches`, `build.rs`): all
//! of them get dev-dependencies, so `test-util`, and all of them can open a port.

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

/// Every `.rs` file under `crates/*/` (any directory but `target`), as a workspace-relative path with `/`
/// separators, and its text.
fn sources() -> Vec<(String, String)> {
    let root = workspace();
    let mut files = Vec::new();
    for c in std::fs::read_dir(root.join("crates")).unwrap().flatten() {
        if !c.path().is_dir() {
            continue;
        }
        for e in std::fs::read_dir(c.path()).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() && p.file_name().is_some_and(|n| n != "target") {
                rust_files(&p, &mut files);
            } else if p.extension().is_some_and(|x| x == "rs") {
                files.push(p);
            }
        }
    }
    // this file names every needle it looks for
    files.retain(|p| !p.ends_with("dm32-proto/tests/permit_callers.rs"));
    assert!(files.len() > 40, "the scan found too few files: {files:?}");
    assert!(
        files.iter().any(|f| f.ends_with("tests/write_guard.rs")),
        "the scan misses tests/"
    );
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

fn code_has(text: &str, needle: &str) -> bool {
    text.lines()
        .map(str::trim_start)
        .filter(|l| !l.starts_with("//"))
        .any(|l| l.contains(needle))
}

/// Files whose code (not comments) contains `needle`.
fn users(needle: &str) -> Vec<String> {
    sources()
        .into_iter()
        .filter(|(_, text)| code_has(text, needle))
        .map(|(f, _)| f)
        .collect()
}

fn in_src(f: &str) -> bool {
    f.split('/').nth(2) == Some("src")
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
fn only_the_gate_module_implements_gates_passed() {
    for f in users("GatesPassed for") {
        assert_eq!(f, GATES, "{f} implements GatesPassed: only {GATES} may");
    }
}

#[test]
fn the_test_token_stays_out_of_shipped_code() {
    for f in users("TestGates").into_iter().filter(|f| in_src(f)) {
        assert!(
            f.starts_with("crates/dm32-proto/src/"),
            "{f} names the test-only token in shipped code"
        );
    }
}

#[test]
fn no_file_holds_the_test_token_and_a_serial_port() {
    for (f, text) in sources() {
        if in_src(&f) || !code_has(&text, "TestGates") {
            continue;
        }
        for port in ["open_readonly", "serial::", "SerialTransport"] {
            assert!(
                !code_has(&text, port),
                "{f} names TestGates and {port}: a test guard must never meet a real port"
            );
        }
    }
}

#[test]
fn the_scan_sees_outside_src() {
    // the rule above is only as good as the walk: it must reach tests/ (and so examples/ and benches/)
    let all = sources();
    assert!(all.iter().any(|(f, _)| !in_src(f) && f.contains("/tests/")));
    assert!(all.iter().all(|(f, _)| !f.contains("/target/")));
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
        GATES,
    ];
    for f in users("allow(unsafe_code)")
        .into_iter()
        .filter(|f| in_src(f))
    {
        assert!(
            allowed.contains(&f.as_str()),
            "{f} allows unsafe code: add it to this list only with a reason"
        );
    }
}
