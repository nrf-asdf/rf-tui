//! Who may mint a `WritePermit`, a `ControlPermit` or a `TxPermit`: the source-level half of the permits'
//! protection (the type-level half is in `guard.rs`'s and `live.rs`'s docs). Scans every `.rs` file of every crate
//! (`src`, `tests`, `examples`, `benches`, `build.rs`): all of them get dev-dependencies, so `test-util`, and all of
//! them can open a port.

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

/// Whether `text`'s code names `GatesPassed for` as a word (`guard::GatesPassed for` counts; the flash permit's
/// `FlashGatesPassed for`, which has its own rule below, does not).
fn names_gates_passed_for(text: &str) -> bool {
    text.lines()
        .map(str::trim_start)
        .filter(|l| !l.starts_with("//"))
        .any(|l| {
            l.match_indices("GatesPassed for").any(|(i, _)| {
                !l[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
            })
        })
}

#[test]
fn only_the_gate_module_implements_gates_passed() {
    let impls: Vec<String> = sources()
        .into_iter()
        .filter(|(_, text)| names_gates_passed_for(text))
        .map(|(f, _)| f)
        .collect();
    for f in &impls {
        assert_eq!(f, GATES, "{f} implements GatesPassed: only {GATES} may");
    }
    assert_eq!(impls, vec![GATES.to_string()]);
    // the word rule still catches the stage 4 trait however it is named, and only it
    assert!(names_gates_passed_for("unsafe impl GatesPassed for P {}"));
    assert!(names_gates_passed_for(
        "unsafe impl dm32_proto::guard::GatesPassed for P {}"
    ));
    assert!(names_gates_passed_for(
        "unsafe impl<T> GatesPassed for W<T> {}"
    ));
    assert!(!names_gates_passed_for(
        "unsafe impl FlashGatesPassed for P {}"
    ));
    assert!(!names_gates_passed_for(
        "// unsafe impl GatesPassed for P {}"
    ));
}

/// The live permission classes (`dm32-proto/src/live.rs`): who may mint each permit and implement its proof.
const CONTROL: &str = "crates/rf-tui/src/control.rs";
const ONAIR: &str = "crates/rf-tui/src/onair.rs";
const LIVE: &str = "crates/dm32-proto/src/live.rs";

/// Each needle and the files its code may appear in. A needle names a mint (`::new`) or an implementation of the
/// proof trait (`<Trait> for`, which an `unsafe impl` and an `impl<..>` both contain).
const LIVE_MINTS: [(&str, &[&str]); 4] = [
    ("ControlPermit::new", &[CONTROL, LIVE]),
    ("FenceConfirmed for", &[CONTROL]),
    ("TxPermit::new", &[ONAIR, LIVE]),
    ("OperatorConfirmed for", &[ONAIR]),
];

/// `(file, needle)` for each file in `files` whose code holds a needle outside its allowed files.
fn live_mint_violations(files: &[(String, String)]) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    for (needle, allowed) in LIVE_MINTS {
        for (f, text) in files {
            if code_has(text, needle) && !allowed.contains(&f.as_str()) {
                out.push((f.clone(), needle));
            }
        }
    }
    out
}

#[test]
fn only_the_control_and_onair_modules_mint_live_permits() {
    let v = live_mint_violations(&sources());
    assert!(
        v.is_empty(),
        "{v:?}: a ControlPermit is minted only in {CONTROL} (after the TX fence is confirmed), a TxPermit only in \
         {ONAIR} (after the operator's typed confirmation)"
    );
}

/// The scan is not vacuous before the two modules exist: a needle planted in a copy of the real sources, anywhere
/// but its own module, fails it; the same needle in its own module does not.
#[test]
fn a_planted_live_mint_fails_the_scan() {
    let real = sources();
    let plants = [
        (
            "crates/rf-tui/src/live_cmd.rs",
            "let p = ControlPermit::new(Fence);",
        ),
        (ONAIR, "let p = ControlPermit::new(Fence);"),
        (
            "crates/rf-tui/tests/live.rs",
            "unsafe impl FenceConfirmed for Fence {}",
        ),
        (
            "crates/dm32-sim/src/radio.rs",
            "unsafe impl<T> dm32_proto::live::FenceConfirmed for W<T> {}",
        ),
        (CONTROL, "let t = TxPermit::new(Typed);"),
        (
            "crates/rf-tui/src/cli.rs",
            "unsafe impl OperatorConfirmed for Typed {}",
        ),
        (
            "crates/dm32-proto/tests/live_guard.rs",
            "let t = dm32_proto::live::TxPermit::new(Typed);",
        ),
    ];
    for (file, line) in plants {
        let mut copy = real.clone();
        copy.push((file.to_string(), format!("fn f() {{\n    {line}\n}}\n")));
        assert!(
            live_mint_violations(&copy).iter().any(|(f, _)| f == file),
            "{line} planted in {file} passed the scan"
        );
    }
    for (file, line) in [
        (
            CONTROL,
            "unsafe impl FenceConfirmed for Fence {}\nlet p = ControlPermit::new(Fence);",
        ),
        (
            ONAIR,
            "unsafe impl OperatorConfirmed for Typed {}\nlet p = TxPermit::new(Typed);",
        ),
    ] {
        let mut copy = real.clone();
        copy.push((file.to_string(), line.to_string()));
        assert!(live_mint_violations(&copy).is_empty(), "{file} may: {line}");
    }
    // a comment is not code
    let mut copy = real;
    copy.push((
        "crates/rf-tui/src/x.rs".into(),
        "// ControlPermit::new(Fence)".into(),
    ));
    assert!(live_mint_violations(&copy).is_empty());
}

/// The flash permit (`dm32-flash/src/permit.rs`, stage 6): a `FlashPermit` is minted only by the flash gates, the one
/// file that implements its proof `FlashGatesPassed`, and `StubWriter::new` (the only way to send the stub's WRITE)
/// consumes one.
const FLASH_GATES: &str = "crates/rf-tui/src/gates/flash.rs";
const FLASH_PERMIT: &str = "crates/dm32-flash/src/permit.rs";
const FLASH_MINTS: [(&str, &[&str]); 2] = [
    ("FlashPermit::new", &[FLASH_GATES]),
    ("FlashGatesPassed for", &[FLASH_GATES]),
];

/// `(file, needle)` for each file in `files` whose code holds a flash needle outside its allowed files.
fn flash_mint_violations(files: &[(String, String)]) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    for (needle, allowed) in FLASH_MINTS {
        for (f, text) in files {
            if code_has(text, needle) && !allowed.contains(&f.as_str()) {
                out.push((f.clone(), needle));
            }
        }
    }
    out
}

#[test]
fn only_the_flash_gate_mints_a_flash_permit() {
    let v = flash_mint_violations(&sources());
    assert!(
        v.is_empty(),
        "{v:?}: a FlashPermit is minted, and FlashGatesPassed implemented, only in {FLASH_GATES} (after every flash \
         gate has passed)"
    );
    // and it does: the scan is not vacuous now the gate file exists
    for (needle, _) in FLASH_MINTS {
        assert!(
            users(needle).iter().any(|f| f == FLASH_GATES),
            "{FLASH_GATES} no longer holds {needle}, or the scan misses it"
        );
    }
}

/// The scan is not vacuous before the gate file exists: a needle planted anywhere but its own file fails it; in its
/// own file it does not.
#[test]
fn a_planted_flash_mint_fails_the_scan() {
    let real = sources();
    let plants = [
        (
            "crates/dm32-flash/src/stub.rs",
            "let p = FlashPermit::new(Passed);",
        ),
        (
            "crates/rf-tui/src/gates.rs",
            "let p = dm32_flash::permit::FlashPermit::new(Passed);",
        ),
        (
            "crates/dm32-flash/tests/stub_frames.rs",
            "unsafe impl FlashGatesPassed for Passed {}",
        ),
        (
            "crates/dm32-sim/src/radio.rs",
            "unsafe impl<T> dm32_flash::permit::FlashGatesPassed for W<T> {}",
        ),
        (FLASH_PERMIT, "unsafe impl FlashGatesPassed for Passed {}"),
    ];
    for (file, line) in plants {
        let mut copy = real.clone();
        copy.push((file.to_string(), format!("fn f() {{\n    {line}\n}}\n")));
        assert!(
            flash_mint_violations(&copy).iter().any(|(f, _)| f == file),
            "{line} planted in {file} passed the scan"
        );
    }
    let mut copy = real.clone();
    copy.push((
        FLASH_GATES.to_string(),
        "unsafe impl FlashGatesPassed for Passed {}\nlet p = FlashPermit::new(Passed);".to_string(),
    ));
    assert!(flash_mint_violations(&copy).is_empty(), "{FLASH_GATES} may");
    let mut copy = real;
    copy.push((
        "crates/rf-tui/src/x.rs".into(),
        "// FlashPermit::new(Passed)".into(),
    ));
    assert!(
        flash_mint_violations(&copy).is_empty(),
        "a comment is not code"
    );
}

/// The stub port's permit (`dm32-proto/src/guard.rs`, stage 7a): the read-only guard comes off a real port for the
/// flasher's stub link only with a `StubPortPermit`, minted only in the flash gate file, from its private proof
/// `RealPortChecked`, after a real port's gate 0 (the cable's USB ID and identify) passed.
const STUB_PORT_MINTS: [(&str, &[&str]); 2] = [
    ("StubPortPermit::new", &[FLASH_GATES]),
    ("RealPortChecked for", &[FLASH_GATES]),
];

/// `(file, needle)` for each file in `files` whose code holds a stub port needle outside its allowed files.
fn stub_port_violations(files: &[(String, String)]) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    for (needle, allowed) in STUB_PORT_MINTS {
        for (f, text) in files {
            if code_has(text, needle) && !allowed.contains(&f.as_str()) {
                out.push((f.clone(), needle));
            }
        }
    }
    out
}

#[test]
fn only_the_flash_gate_takes_the_guard_off_a_port() {
    let v = stub_port_violations(&sources());
    assert!(
        v.is_empty(),
        "{v:?}: a StubPortPermit is minted, and RealPortChecked implemented, only in {FLASH_GATES} (after a real \
         port's gate 0 passed)"
    );
    for (needle, _) in STUB_PORT_MINTS {
        assert!(
            users(needle).iter().any(|f| f == FLASH_GATES),
            "{FLASH_GATES} no longer holds {needle}, or the scan misses it"
        );
    }
    // a needle planted anywhere else fails the scan; in the gate file, or in a comment, it does not
    let real = sources();
    for (file, line) in [
        (
            "crates/rf-tui/src/flash_cmd.rs",
            "let p = StubPortPermit::new(Ok);",
        ),
        (
            "crates/rf-tui/src/gates.rs",
            "let p = dm32_proto::guard::StubPortPermit::new(Ok);",
        ),
        (
            "crates/rf-tui/tests/flash_real_gate.rs",
            "unsafe impl RealPortChecked for Ok {}",
        ),
        (
            "crates/dm32-proto/src/guard.rs",
            "unsafe impl<T> RealPortChecked for W<T> {}",
        ),
    ] {
        let mut copy = real.clone();
        copy.push((file.to_string(), format!("fn f() {{\n    {line}\n}}\n")));
        assert!(
            stub_port_violations(&copy).iter().any(|(f, _)| f == file),
            "{line} planted in {file} passed the scan"
        );
    }
    let mut copy = real.clone();
    copy.push((
        FLASH_GATES.to_string(),
        "unsafe impl RealPortChecked for Ok {}\nlet p = StubPortPermit::new(Ok);".to_string(),
    ));
    assert!(stub_port_violations(&copy).is_empty(), "{FLASH_GATES} may");
    let mut copy = real;
    copy.push((
        "crates/rf-tui/src/x.rs".into(),
        "// StubPortPermit::new(Ok)".into(),
    ));
    assert!(
        stub_port_violations(&copy).is_empty(),
        "a comment is not code"
    );
}

/// The flash tests' token (`dm32-flash/src/permit.rs`, feature `test-util`): a `FlashPermit` no gate passed. Tests
/// only, as `OperatorOk::for_test`: no shipped file names it, and no target that names it names a port.
const FLASH_TEST_TOKEN: &str = "FlashPermit::for_test";

#[test]
fn the_flash_test_token_stays_out_of_shipped_code() {
    let u = users(FLASH_TEST_TOKEN);
    for f in &u {
        assert!(
            !in_src(f),
            "{f} names the flash permit's test token in shipped code"
        );
    }
    assert!(
        u.iter().any(|f| f.starts_with("crates/dm32-flash/tests/")),
        "no test uses {FLASH_TEST_TOKEN}: {u:?}"
    );
    let permit = flat(
        &sources()
            .into_iter()
            .find(|(f, _)| f == FLASH_PERMIT)
            .expect("permit.rs")
            .1,
    );
    assert!(
        permit.contains("#[cfg(feature = \"test-util\")] pub fn for_test() -> Self"),
        "{FLASH_PERMIT}: FlashPermit::for_test must be behind #[cfg(feature = \"test-util\")]"
    );
    assert_eq!(
        permit.matches("fn for_test").count(),
        1,
        "{FLASH_PERMIT}: one for_test"
    );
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

/// The on-air tests' operator token (`rf-tui/src/onair.rs`, feature `test-util`): an `OperatorOk` that no one
/// typed. Like `TestGates`, tests only: no shipped file names it, and no target that names it names a port.
const OPERATOR_TEST_TOKEN: &str = "OperatorOk::for_test";

#[test]
fn the_operator_test_token_stays_out_of_shipped_code() {
    let u = users(OPERATOR_TEST_TOKEN);
    for f in &u {
        assert!(
            !in_src(f),
            "{f} names the operator's test token in shipped code: an OperatorOk in src/ comes only from the typed \
             confirmation"
        );
    }
    // the rule has something to check: the on-air tests use it
    assert!(
        u.iter().any(|f| f.starts_with("crates/rf-tui/tests/")),
        "no test uses {OPERATOR_TEST_TOKEN}: {u:?}"
    );
    // and it exists only with the test-util feature
    let onair = sources()
        .into_iter()
        .find(|(f, _)| f == ONAIR)
        .expect("onair.rs")
        .1;
    let flat = flat(&onair);
    assert!(
        flat.contains("#[cfg(feature = \"test-util\")] pub fn for_test()"),
        "{ONAIR}: OperatorOk::for_test must be behind #[cfg(feature = \"test-util\")]"
    );
    assert_eq!(
        flat.matches("fn for_test").count(),
        1,
        "{ONAIR}: one for_test"
    );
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

/// The files that may make a transport eligible for `WriteGuard::new_for_test` and `FastWriteGuard::new_for_test`:
/// the scripted transports, the sim's radio, the guard tests' recording wrapper and the fast guard tests' fake of
/// `cps_fast.c`. An allowlist: every other implementation, anywhere, fails.
const TEST_TRANSPORT_IMPLS: [&str; 4] = [
    "crates/dm32-proto/src/testutil.rs",
    "crates/dm32-sim/src/radio.rs",
    "crates/dm32-proto/tests/write_guard.rs",
    "crates/dm32-proto/tests/fast.rs",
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
    non_src_targets_of(&sources())
}

/// [`non_src_targets`] over `files` (the real sources, or a copy with a needle planted).
fn non_src_targets_of(files: &[(String, String)]) -> Vec<(String, Vec<(String, String)>)> {
    let all: Vec<(String, String)> = files.iter().filter(|(f, _)| !in_src(f)).cloned().collect();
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
        let Some(token) = has("TestGates")
            .or_else(|| has("new_for_test"))
            .or_else(|| has("new_iddb_for_test"))
            .or_else(|| has(OPERATOR_TEST_TOKEN))
            .or_else(|| has(FLASH_TEST_TOKEN))
        else {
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
/// without `RFTUI_ALLOW_SCRIPTED_WRITE=1` and `--expect-plan`: the sim's own impl, the gate file's (`SerialTransport`,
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

/// What can stand in for the operator's typed word: the commands' library entries (which ask for it through a
/// `LiveEnv` the caller builds), the confirmation itself, a terminal on the caller's word (`Tty::new(reader, true)`)
/// and the tests' answer timing.
const CONFIRM_NEEDLES: [&str; 6] = [
    "run_test_with",
    "run_test_logged",
    "run_live_with",
    "confirm_transmit",
    "Tty::new",
    "answered_after",
];
/// Where shipped code may name them: the confirmation, the two commands that ask for it, and the on-air frame.
const CONFIRM_SRC: [&str; 4] = [
    "crates/rf-tui/src/confirm.rs",
    "crates/rf-tui/src/live_cmd.rs",
    "crates/rf-tui/src/test_cmd.rs",
    ONAIR,
];

/// `(file or target, what)` for each breach of the confirmation's rules in `files`: in `src/`, `Tty::new` and
/// `confirm_transmit` only in [`CONFIRM_SRC`] and `answered_after` only in `confirm.rs`; outside `src/`, no target
/// that names a [`CONFIRM_NEEDLES`] needle also names a real port ([`PORT_NEEDLES`]), since a `Tty` on the
/// caller's word mints an `OperatorOk` from a `Cursor`.
fn confirm_violations(files: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (f, text) in files.iter().filter(|(f, _)| in_src(f)) {
        for needle in ["Tty::new", "confirm_transmit"] {
            if code_has(text, needle) && !CONFIRM_SRC.contains(&f.as_str()) {
                out.push((f.clone(), needle.to_string()));
            }
        }
        if code_has(text, "answered_after") && f != "crates/rf-tui/src/confirm.rs" {
            out.push((f.clone(), "answered_after".into()));
        }
    }
    for (target, tf) in non_src_targets_of(files) {
        let has = |needle: &str| {
            tf.iter()
                .find(|(_, t)| code_has(t, needle))
                .map(|(f, _)| f.clone())
        };
        let Some(c) = CONFIRM_NEEDLES
            .iter()
            .find_map(|n| has(n).map(|f| format!("{f} names {n}")))
        else {
            continue;
        };
        for port in PORT_NEEDLES {
            if let Some(f) = has(port) {
                out.push((target.clone(), format!("{c} and {f} names {port}")));
            }
        }
    }
    out
}

#[test]
fn the_typed_confirmation_stays_with_the_confirming_modules() {
    let v = confirm_violations(&sources());
    assert!(
        v.is_empty(),
        "{v:?}: a Tty on the caller's word or the confirmation itself mints an OperatorOk; shipped code names them only \
         in {CONFIRM_SRC:?}, and no test that names them may name a real port"
    );
    // the rule has something to check: the tests drive the commands, and shipped code asks for the word
    assert!(users("run_test_with").iter().any(|f| !in_src(f)));
    assert!(users("confirm_transmit").iter().any(|f| in_src(f)));
}

/// The rule fires: each needle planted where it may not be fails the scan; in its own place it does not.
#[test]
fn a_planted_confirmation_needle_fails_the_scan() {
    let real = sources();
    let plants: [(&str, &str); 9] = [
        // a test that drives the commands, or builds a terminal on its word, and names a port
        (
            "crates/rf-tui/tests/zz_plant.rs",
            "let p = dm32_proto::serial::open_readonly(\"/dev/x\");\nrun_test_with(|_| Ok(p), &c, &mut e, o, r);",
        ),
        (
            "crates/rf-tui/tests/zz_plant.rs",
            "let t = Tty::new(Cursor::new(b\"transmit\\n\".to_vec()), true);\nlet p = SerialTransport::open(x);",
        ),
        (
            "crates/rf-tui/tests/zz_plant.rs",
            "run_live_with(open_readonly, &c, &mut e, o, r);",
        ),
        (
            "crates/rf-tui/examples/zz_plant.rs",
            "let ok = confirm_transmit(&mut i, &mut o);\nlet p = serialport::new(x, 115200);",
        ),
        (
            "crates/rf-tui/tests/zz_plant.rs",
            "let t = Tty::new(r, true).answered_after(d);\nuse dm32_proto::serial::OpenError;",
        ),
        // shipped code outside the confirming modules
        (
            "crates/rf-tui/src/parrot.rs",
            "let t = Tty::new(Cursor::new(b\"transmit\\n\".to_vec()), true);",
        ),
        (
            "crates/rf-tui/src/control.rs",
            "let ok = crate::onair::confirm_transmit(&mut i, &mut o);",
        ),
        (
            "crates/rf-tui/src/cli.rs",
            "let t = confirm::Tty::new(r, true);",
        ),
        (
            "crates/rf-tui/src/test_cmd.rs",
            "let t = env.input.answered_after(d);",
        ),
    ];
    for (file, line) in plants {
        let mut copy = real.clone();
        copy.push((file.to_string(), format!("fn f() {{\n    {line}\n}}\n")));
        let v = confirm_violations(&copy);
        assert!(
            v.iter().any(|(f, _)| f == file),
            "{line} planted in {file} passed the scan: {v:?}"
        );
    }
    // in its own place, and in a test with no port, it passes
    for (file, line) in [
        (
            "crates/rf-tui/src/test_cmd.rs",
            "let t = Tty::new(r, true);",
        ),
        (
            "crates/rf-tui/src/onair.rs",
            "let ok = confirm_transmit(&mut i, &mut o);",
        ),
        (
            "crates/rf-tui/src/confirm.rs",
            "let t = Tty::new(r, true).answered_after(d);",
        ),
        (
            "crates/rf-tui/tests/zz_plant.rs",
            "let t = Tty::new(r, true).answered_after(d);\nrun_test_with(|_| Ok(sim), &c, &mut e, o, r);",
        ),
    ] {
        let mut copy = real.clone();
        copy.push((file.to_string(), format!("fn f() {{\n    {line}\n}}\n")));
        assert!(confirm_violations(&copy).is_empty(), "{file} may: {line}");
    }
}

const FAST: &str = "crates/dm32-proto/src/fast.rs";

/// The fast write guard (`dm32-proto/src/fast.rs`) is built the way `WriteGuard` is: its one shipped constructor
/// consumes a `WritePermit`, and its test constructor takes the test token and a `TestTransport` only, behind
/// `test-util`. Nothing else builds one: no other constructor, no `Default`, no struct literal outside its file.
#[test]
fn the_fast_write_guard_is_built_with_a_permit_or_the_test_token() {
    let all = sources();
    let fast = flat(&all.iter().find(|(f, _)| f == FAST).expect("fast.rs").1);
    assert!(
        fast.contains("pub fn new( port: ReadOnlyGuard<T>, permit: WritePermit, purpose: Purpose, ) -> Result<Self, FastError> { drop(permit);"),
        "{FAST}: FastWriteGuard::new must take and consume a WritePermit"
    );
    assert!(
        fast.contains(
            "#[cfg(feature = \"test-util\")] pub fn new_for_test( port: ReadOnlyGuard<T>, _token: crate::testutil::TestGates, \
             purpose: Purpose, ) -> Result<Self, FastError> where T: crate::guard::TestTransport,"
        ),
        "{FAST}: new_for_test must be test-util only, take TestGates and a TestTransport"
    );
    // the guard's constructors: exactly these two, and `build` is private
    let impl_at = fast
        .find("impl<T: Transport> FastWriteGuard<T> {")
        .expect("the guard's impl");
    let body = &fast[impl_at..];
    let ctors = body.matches("-> Result<Self, FastError>").count();
    assert_eq!(
        ctors, 3,
        "{FAST}: new, new_for_test and the private build, nothing else returns a guard"
    );
    assert!(body.contains(" fn build(") && !body.contains("pub fn build("));
    assert!(
        !fast.contains("Default for FastWriteGuard")
            && !fast.contains("derive(Default)] pub struct FastWriteGuard")
    );
    // nothing outside fast.rs writes the struct by its fields
    for (f, text) in &all {
        if f != FAST {
            assert!(
                !code_has(text, "FastWriteGuard {"),
                "{f} builds a FastWriteGuard by hand"
            );
        }
    }
    // and the target rule above covers its test constructor: it is named `new_for_test`
    assert!(
        users("FastWriteGuard::new_for_test")
            .iter()
            .all(|f| !in_src(f))
    );
    assert!(
        !users("FastWriteGuard::new_for_test").is_empty(),
        "the tests use it"
    );
}

/// The fast guard's one way to a stage 4 `WriteGuard` (the X path for blocks the fast protocol can't frame) mints no
/// permit and keeps the purpose: it consumes the fast guard and builds the X guard with the same ranges or area,
/// through `WriteGuard`'s private builders, which nothing else outside guard.rs calls.
#[test]
fn the_fast_guard_becomes_an_x_guard_only_with_its_own_purpose() {
    let all = sources();
    let fast = flat(&all.iter().find(|(f, _)| f == FAST).expect("fast.rs").1);
    assert!(fast.contains("pub fn into_x_guard(mut self) -> Result<WriteGuard<T>, Self> {"));
    assert!(fast.contains("(Some(area), _) => WriteGuard::build_iddb(port, area),"));
    assert!(fast.contains("(None, Some(ranges)) => WriteGuard::build(port, &ranges),"));
    assert_eq!(fast.matches("WriteGuard::build").count(), 2);
    for needle in [
        "WriteGuard::build(",
        "WriteGuard::build_iddb(",
        "ReadOnlyGuard::from_parts(",
    ] {
        for f in users(needle) {
            assert!(
                f == FAST
                    || f == "crates/dm32-proto/src/guard.rs"
                    || f == "crates/dm32-proto/tests/permit_callers.rs",
                "{f} calls {needle}"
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
        "dm32-flash/src/lib.rs",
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
        // the live permits' proof traits: declared in live.rs, implemented only in control.rs and onair.rs
        LIVE,
        CONTROL,
        ONAIR,
        // the typed confirmation's discard of input typed ahead: tcflush / FlushConsoleInputBuffer
        "crates/rf-tui/src/term.rs",
        // the boot ROM path out of macOS's background state: getpriority / setpriority (PRIO_DARWIN_PROCESS)
        "crates/rf-tui/src/timers.rs",
        // the flash permit's proof trait: declared in permit.rs, implemented only in the flash gate file
        FLASH_PERMIT,
        FLASH_GATES,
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

/// `test key --transmit` (operator's choice, 2026-12-18): the confirmation on the command line. The token that stands
/// for it, `OperatorOk::from_transmit_flag`, is defined once in the on-air frame and called once, from `test key`'s
/// own file: never from the parrot, the refused-PTT probe, any `live` command, or a test. The path to it is held too
/// ([`transmit_path_violations`]): only the `test` command's dispatch calls `key::key`, and only the CLI's parsing
/// builds a `test key` with `--transmit`. Like the other permit scans, this stops a careless caller (a new command
/// that reaches for the shortcut), not a determined one: anything in the crate could still do it on purpose.
const TRANSMIT_FLAG_TOKEN: &str = "from_transmit_flag";
const KEY: &str = "crates/rf-tui/src/key.rs";

/// `(file, what)` for each breach: named outside onair.rs and key.rs (src or not), defined other than once in
/// onair.rs, called other than once in key.rs, or called in key.rs outside the `--transmit` path.
fn transmit_flag_violations(files: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (f, text) in files {
        if code_has(text, TRANSMIT_FLAG_TOKEN) && f != ONAIR && f != KEY {
            out.push((f.clone(), "names the --transmit token".into()));
        }
    }
    let text_of = |f: &str| {
        files
            .iter()
            .find(|(g, _)| g == f)
            .map(|(_, t)| flat(t))
            .unwrap_or_default()
    };
    let onair = text_of(ONAIR);
    if onair.matches("fn from_transmit_flag").count() != 1
        || !onair.contains("pub(crate) fn from_transmit_flag() -> Self")
    {
        out.push((
            ONAIR.into(),
            "must define `pub(crate) fn from_transmit_flag() -> Self` once".into(),
        ));
    }
    let key = text_of(KEY);
    // the command itself is the crate's own: nothing outside it can build its way in
    if !key.contains("pub(crate) fn key<") || key.contains("pub fn key<") {
        out.push((KEY.into(), "`key::key` must be `pub(crate)`".into()));
    }
    if key.matches(TRANSMIT_FLAG_TOKEN).count() != 1 {
        out.push((
            KEY.into(),
            "must call the --transmit token exactly once".into(),
        ));
    }
    // the one call is in `confirmed_by_flag`, which runs only when `--transmit` was given
    let Some(start) = key.find("fn confirmed_by_flag") else {
        out.push((KEY.into(), "has no `fn confirmed_by_flag`".into()));
        return out;
    };
    let body = &key[start..];
    let end = body[3..].find(" fn ").map_or(body.len(), |i| i + 3);
    if !body[..end].contains(TRANSMIT_FLAG_TOKEN) {
        out.push((
            KEY.into(),
            "calls the --transmit token outside `confirmed_by_flag`".into(),
        ));
    }
    if key.matches("confirmed_by_flag(").count() != 2
        || !key.contains("if a.transmit { confirmed_by_flag(")
    {
        out.push((
            KEY.into(),
            "`confirmed_by_flag` must be defined once and called once, as `if a.transmit { confirmed_by_flag(..`".into(),
        ));
    }
    out
}

#[test]
fn only_test_key_transmit_uses_the_flag_token() {
    let v = transmit_flag_violations(&sources());
    assert!(
        v.is_empty(),
        "{v:?}: an OperatorOk without the typed word comes only from `test key --transmit`"
    );
    // the rule has something to check
    assert_eq!(
        users(TRANSMIT_FLAG_TOKEN).len(),
        2,
        "{:?}",
        users(TRANSMIT_FLAG_TOKEN)
    );
}

/// The rule fires: the token planted in the parrot, the probe's file, a `live` command, the confirmation, the
/// control session, the CLI or a test fails the scan; so does a second call in key.rs.
#[test]
fn a_planted_transmit_flag_token_fails_the_scan() {
    let real = sources();
    for file in [
        "crates/rf-tui/src/parrot.rs",
        "crates/rf-tui/src/test_cmd.rs",
        "crates/rf-tui/src/live_cmd.rs",
        "crates/rf-tui/src/confirm.rs",
        "crates/rf-tui/src/control.rs",
        "crates/rf-tui/src/cli.rs",
        "crates/rf-tui/tests/zz_plant.rs",
        KEY,
    ] {
        let mut copy = real.clone();
        let line = "let ok = crate::onair::OperatorOk::from_transmit_flag();";
        match copy.iter_mut().find(|(f, _)| f == file) {
            Some((_, t)) => t.push_str(&format!("\nfn plant() {{\n    {line}\n}}\n")),
            None => copy.push((file.to_string(), format!("fn f() {{\n    {line}\n}}\n"))),
        }
        assert!(
            !transmit_flag_violations(&copy).is_empty(),
            "a planted call in {file} was not caught"
        );
    }
}

/// In src/, the path to `test key --transmit`: `key::key` (or the `key` module by any path) named only in test_cmd.rs
/// (its dispatch) and key.rs; `test_cmd`'s `KeyArgs` named only in test_cmd.rs and key.rs; a `TestCmd::Key(`, a
/// `transmit: true` or a `.transmit =` only in test_cmd.rs or cli.rs (what clap parsed).
fn transmit_path_violations(files: &[(String, String)]) -> Vec<(String, String)> {
    const DISPATCH: &str = "crates/rf-tui/src/test_cmd.rs";
    const CLI: &str = "crates/rf-tui/src/cli.rs";
    let mut out = Vec::new();
    for (f, text) in files
        .iter()
        .filter(|(f, _)| in_src(f) && f.starts_with("crates/rf-tui/"))
    {
        let flat = flat(text);
        let module = ["key::key", "crate::key", "super::key", "rf_tui::key"]
            .iter()
            .find(|n| flat.contains(*n));
        if let Some(n) = module
            && f != DISPATCH
            && f != KEY
        {
            out.push((
                f.clone(),
                format!("names `{n}`: only the test dispatch reaches `test key`"),
            ));
        }
        // `test_cmd`'s KeyArgs, by a path or a `use` group (live_cmd.rs has a KeyArgs of its own)
        let names_test_key_args = flat.match_indices("test_cmd::").any(|(i, _)| {
            let rest = &flat[i + "test_cmd::".len()..];
            let item = if rest.starts_with('{') {
                &rest[..rest.find('}').unwrap_or(rest.len())]
            } else {
                rest.split(|c: char| !c.is_alphanumeric() && c != '_')
                    .next()
                    .unwrap_or("")
            };
            item.split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|w| w == "KeyArgs")
        });
        if names_test_key_args && f != DISPATCH && f != KEY {
            out.push((f.clone(), "names test_cmd's KeyArgs".into()));
        }
        // as a word: `accept_clear_transmit: true` is another flag
        let word = |n: &str| {
            flat.match_indices(n).any(|(i, _)| {
                n.starts_with('.')
                    || !flat[..i]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_')
            })
        };
        for n in ["TestCmd::Key(", "transmit: true", ".transmit ="] {
            if word(n) && f != DISPATCH && f != CLI {
                out.push((f.clone(), format!("builds `{n}`")));
            }
        }
    }
    out
}

#[test]
fn only_the_test_dispatch_reaches_test_key() {
    let v = transmit_path_violations(&sources());
    assert!(v.is_empty(), "{v:?}");
    // the rule has something to check: the dispatch is where it says
    let dispatch = sources()
        .into_iter()
        .find(|(f, _)| f == "crates/rf-tui/src/test_cmd.rs")
        .expect("test_cmd.rs")
        .1;
    assert!(flat(&dispatch).contains("crate::key::key("));
}

/// The rule fires: a direct call of `key::key`, a `KeyArgs` built with `transmit: true`, a `TestCmd::Key(` built by
/// hand, or a `.transmit =` set, planted in live_cmd.rs, parrot.rs and other files, each fails the scan.
#[test]
fn a_planted_path_to_test_key_fails_the_scan() {
    let real = sources();
    let plants = [
        "crate::key::key(port, id, &a, env, &log, out, err);",
        "use crate::key;",
        "let a = crate::test_cmd::KeyArgs { port: p, seconds: 1, tone: false, transmit: true };",
        "use crate::test_cmd::{ask, KeyArgs};",
        "let c = TestCmd::Key(a);",
        "a.transmit = true;",
    ];
    for file in [
        "crates/rf-tui/src/live_cmd.rs",
        "crates/rf-tui/src/parrot.rs",
        "crates/rf-tui/src/control.rs",
        "crates/rf-tui/src/onair.rs",
    ] {
        for line in plants {
            let mut copy = real.clone();
            let (_, t) = copy.iter_mut().find(|(f, _)| f == file).expect(file);
            t.push_str(&format!("\nfn plant() {{\n    {line}\n}}\n"));
            assert!(
                !transmit_path_violations(&copy).is_empty(),
                "`{line}` planted in {file} was not caught"
            );
        }
    }
    // the CLI may hold what clap parsed, never a call of key::key
    let mut copy = real.clone();
    let (_, t) = copy
        .iter_mut()
        .find(|(f, _)| f == "crates/rf-tui/src/cli.rs")
        .expect("cli.rs");
    t.push_str("\nfn plant() {\n    crate::key::key(p, i, &a, e, &l, o, r);\n}\n");
    assert!(!transmit_path_violations(&copy).is_empty());
}

/// Whether `flat` names `item` from the `module::` path, directly (`test_cmd::run(`) or in a `use` group
/// (`test_cmd::{ask, run}`).
fn names_item(flat: &str, module: &str, item: &str) -> bool {
    flat.match_indices(module).any(|(i, _)| {
        let rest = &flat[i + module.len()..];
        let group = if rest.starts_with('{') {
            &rest[..rest.find('}').unwrap_or(rest.len())]
        } else {
            rest.split(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or("")
        };
        group
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|w| w == item)
    })
}

/// The clap re-parse shortcut to `test key --transmit`: a file that builds the argument list itself and hands it to
/// the parser, or calls the `test` command's real entry. In src/: `--transmit` in code (a string literal; comments,
/// so doc-comment help, are skipped) only in cli.rs, test_cmd.rs (clap declares the flag there, `#[arg(long)] pub
/// transmit`, and its help consts name it) and key.rs (its output); `test_cmd::run` (any path form) only in the real dispatch, cli.rs (and main.rs); the library
/// entries `run_test_with` / `run_test_logged` called only in test_cmd.rs. As careless-caller-proof as the rest.
fn reparse_violations(files: &[(String, String)]) -> Vec<(String, String)> {
    const FLAG_TEXT: [&str; 3] = [
        "crates/rf-tui/src/cli.rs",
        "crates/rf-tui/src/test_cmd.rs",
        KEY,
    ];
    const DISPATCH: [&str; 2] = ["crates/rf-tui/src/cli.rs", "crates/rf-tui/src/main.rs"];
    let mut out = Vec::new();
    for (f, text) in files
        .iter()
        .filter(|(f, _)| in_src(f) && f.starts_with("crates/rf-tui/"))
    {
        if code_has(text, "--transmit") && !FLAG_TEXT.contains(&f.as_str()) {
            out.push((f.clone(), "names `--transmit` in code".into()));
        }
        let flat = flat(text);
        if names_item(&flat, "test_cmd::", "run") && !DISPATCH.contains(&f.as_str()) {
            out.push((f.clone(), "names `test_cmd::run`".into()));
        }
        for entry in ["run_test_with(", "run_test_logged("] {
            if flat.contains(entry)
                && f != "crates/rf-tui/src/test_cmd.rs"
                && !flat.contains(&format!("fn {entry}"))
            {
                out.push((f.clone(), format!("calls `{entry}`")));
            }
        }
    }
    out
}

#[test]
fn only_the_cli_reparses_or_dispatches_test() {
    let v = reparse_violations(&sources());
    assert!(v.is_empty(), "{v:?}");
    // the rule has something to check: the dispatch and the flag's text are where it says
    let all = sources();
    let text = |f: &str| flat(&all.iter().find(|(g, _)| g == f).expect(f).1);
    assert!(names_item(
        &text("crates/rf-tui/src/cli.rs"),
        "test_cmd::",
        "run"
    ));
    let key = &all.iter().find(|(f, _)| f == KEY).expect(KEY).1;
    assert!(code_has(key, "--transmit"));
}
/// The rule fires: an argument list with `--transmit`, a call of the real `test` entry, or of its library entries,
/// planted in live_cmd.rs or parrot.rs, each fails the scan.
#[test]
fn a_planted_reparse_fails_the_scan() {
    let real = sources();
    let plants = [
        r#"let c = TestCli::try_parse_from(["test", "key", "--port", p, "--transmit"]);"#,
        r#"let v = vec!["--transmit"];"#,
        "crate::test_cmd::run(c, out, err);",
        "use crate::test_cmd::run;",
        "use crate::test_cmd::{ask, run};",
        "super::test_cmd::run(c, out, err);",
        "crate::test_cmd::run_test_with(open, &c, env, out, err);",
        "crate::test_cmd::run_test_logged(open, &c, env, log, out, err);",
    ];
    for file in [
        "crates/rf-tui/src/live_cmd.rs",
        "crates/rf-tui/src/parrot.rs",
    ] {
        for line in plants {
            let mut copy = real.clone();
            let (_, t) = copy.iter_mut().find(|(f, _)| f == file).expect(file);
            t.push_str(&format!("\nfn plant() {{\n    {line}\n}}\n"));
            assert!(
                !reparse_violations(&copy).is_empty(),
                "`{line}` planted in {file} was not caught"
            );
        }
    }
}
