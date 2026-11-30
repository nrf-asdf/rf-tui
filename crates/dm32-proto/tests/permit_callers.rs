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
    // and it does: the scan is not vacuous
    assert!(users("WritePermit::new").iter().any(|f| f == GATES));
}

#[test]
fn only_the_gate_module_implements_gates_passed() {
    for f in users("GatesPassed for") {
        assert_eq!(f, GATES, "{f} implements GatesPassed: only {GATES} may");
    }
    assert_eq!(users("GatesPassed for"), vec![GATES.to_string()]);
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

/// What names a real port, or the means to open one.
const PORT_NEEDLES: [&str; 4] = ["open_readonly", "serial::", "SerialTransport", "serialport"];

/// Code with comment lines dropped and all whitespace collapsed to single spaces.
fn flat(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//"))
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether `text` implements `TestTransport` for anything: `impl TestTransport for`, `impl<..> TestTransport for`,
/// a path-qualified trait, any spacing or line breaks.
fn implements_test_transport(text: &str) -> bool {
    let f = flat(text);
    let mut at = 0;
    while let Some(k) = f[at..].find("TestTransport for ") {
        let end = at + k;
        // the item header: back to the end of the previous item or block
        let start = f[..end].rfind([';', '}', '{']).map_or(0, |i| i + 1);
        let head = f[start..end].trim_start();
        let head = head.strip_prefix("unsafe ").unwrap_or(head);
        if head.starts_with("impl ") || head.starts_with("impl<") {
            return true;
        }
        at = end + 1;
    }
    false
}

/// The files that may make a transport eligible for `WriteGuard::new_for_test`: the scripted transports, the sim's
/// radio, and the guard tests' recording wrapper. An allowlist: every other implementation, anywhere, fails.
const TEST_TRANSPORT_IMPLS: [&str; 3] = [
    "crates/dm32-proto/src/testutil.rs",
    "crates/dm32-sim/src/radio.rs",
    "crates/dm32-proto/tests/write_guard.rs",
];

#[test]
fn only_the_allowlisted_files_implement_test_transport() {
    let mut seen = Vec::new();
    for (f, text) in sources() {
        if implements_test_transport(&text) {
            assert!(
                TEST_TRANSPORT_IMPLS.contains(&f.as_str()),
                "{f} implements TestTransport: only {TEST_TRANSPORT_IMPLS:?} may (a wrapper around a port would let \
                 the test token drive a real radio)"
            );
            seen.push(f);
        }
    }
    // the detector itself works: every allowlisted file is found
    for f in TEST_TRANSPORT_IMPLS {
        assert!(
            seen.iter().any(|s| s == f),
            "{f} no longer implements TestTransport, or the scan misses it"
        );
    }
    assert!(implements_test_transport(
        "impl<T: X>\n  dm32_proto::guard::TestTransport\n for P<T> {}"
    ));
    assert!(!implements_test_transport(
        "fn f<T: TestTransport>() {} // TestTransport for tests"
    ));
}

/// Non-src targets, each with the files it can include: a top-level file of `tests/`, `examples/` or `benches/`
/// (or `build.rs`) together with every file in a subdirectory of that directory (`tests/common/`, a multi-file
/// example), as any of its targets can `mod` them.
fn non_src_targets() -> Vec<(String, Vec<(String, String)>)> {
    let all: Vec<(String, String)> = sources().into_iter().filter(|(f, _)| !in_src(f)).collect();
    let dir_of = |f: &str| f.split('/').take(3).collect::<Vec<_>>().join("/");
    let top = |f: &str| f.split('/').count() <= 4;
    all.iter()
        .filter(|(f, _)| top(f))
        .map(|(f, text)| {
            let d = dir_of(f);
            let mut files = vec![(f.clone(), text.clone())];
            files.extend(
                all.iter()
                    .filter(|(g, _)| !top(g) && dir_of(g) == d)
                    .cloned(),
            );
            (f.clone(), files)
        })
        .collect()
}

#[test]
fn no_target_holds_the_test_token_and_a_port() {
    for (target, files) in non_src_targets() {
        let has = |needle: &str| {
            files
                .iter()
                .find(|(_, t)| code_has(t, needle))
                .map(|(f, _)| f.clone())
        };
        let Some(token) = has("TestGates").or_else(|| has("new_for_test")) else {
            continue;
        };
        for port in PORT_NEEDLES {
            if let Some(f) = has(port) {
                panic!(
                    "target {target}: {token} names the test token and {f} names {port}: a test guard must never \
                     meet a real port"
                );
            }
        }
    }
}

/// The files that may say a transport is (or is not) the simulated radio, which decides whether `--yes` may drive it
/// without `DM32_ALLOW_SCRIPTED_WRITE=1` and `--expect-plan`: the sim's own impl, the gate file's (`SerialTransport`,
/// false), and the tests' shared sim ports.
const SIMULATED_IMPLS: [&str; 3] = [
    "crates/rf-tui/src/sim.rs",
    GATES,
    "crates/rf-tui/tests/common/sim_ports.rs",
];
/// Of those, the ones that may say true: never the gate file.
const SIMULATED_TRUE: [&str; 2] = [
    "crates/rf-tui/src/sim.rs",
    "crates/rf-tui/tests/common/sim_ports.rs",
];

#[test]
fn only_the_sim_files_claim_a_simulated_port() {
    let impls = users("Simulated for");
    for f in &impls {
        assert!(
            SIMULATED_IMPLS.contains(&f.as_str()),
            "{f} implements Simulated: only {SIMULATED_IMPLS:?} may (a port that claims to be the sim may be driven by \
             --yes)"
        );
    }
    for f in users("SIMULATED: bool = true") {
        assert!(
            SIMULATED_TRUE.contains(&f.as_str()),
            "{f} claims SIMULATED = true: only {SIMULATED_TRUE:?} may"
        );
    }
    // the scan finds what it allows
    for f in SIMULATED_IMPLS {
        assert!(
            impls.iter().any(|g| g == f),
            "{f} no longer implements Simulated, or the scan misses it"
        );
    }
}

/// The write command's library entry builds a real permit once its gates pass, and the gates trust the transport's
/// `Simulated` to allow `--yes`: a test or example that calls it must never name a real port either.
#[test]
fn no_target_calls_the_write_entry_with_a_port() {
    for (target, files) in non_src_targets() {
        let Some((token, _)) = files.iter().find(|(_, t)| code_has(t, "run_write_with")) else {
            continue;
        };
        for port in PORT_NEEDLES {
            if let Some((f, _)) = files.iter().find(|(_, t)| code_has(t, port)) {
                panic!(
                    "target {target}: {token} calls the write entry and {f} names {port}: the write entry's tests run \
                     on the sim only"
                );
            }
        }
    }
    // the rule has something to check
    assert!(users("run_write_with").iter().any(|f| !in_src(f)));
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
