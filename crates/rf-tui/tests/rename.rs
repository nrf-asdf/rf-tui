//! The rename to rf-tui: names, the scripted-write switch, and the bytes that must not change.

#[path = "common/bin.rs"]
mod isolated;

fn bin(args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
    let mut c = isolated::bin();
    c.args(args)
        .env_remove("RFTUI_ALLOW_SCRIPTED_WRITE")
        .env_remove("DM32_ALLOW_SCRIPTED_WRITE");
    for (k, v) in env {
        c.env(k, v);
    }
    let o = c.output().unwrap();
    (
        o.status.code().unwrap(),
        String::from_utf8(o.stdout).unwrap(),
        String::from_utf8(o.stderr).unwrap(),
    )
}

#[test]
fn help_says_rf_tui() {
    let (code, out, _) = bin(&["--help"], &[]);
    assert_eq!(code, 0);
    assert!(out.lines().next().unwrap().contains("rf-tui"), "{out}");
    assert!(!out.contains("radiofoundry-tui"), "{out}");
    assert!(!out.contains("dm32-tui"), "{out}");
}

#[test]
fn version_names_the_tool() {
    let (code, out, _) = bin(&["--version"], &[]);
    assert_eq!(code, 0);
    assert!(out.starts_with("rf-tui "), "{out}");
}

const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn write_args(file: &str) -> Vec<&str> {
    vec![
        "codeplug",
        "write",
        "--port",
        "/nonexistent/port",
        "--file",
        file,
        "--yes",
        "--expect-plan",
        HASH,
    ]
}

const RENAMED: &str =
    "DM32_ALLOW_SCRIPTED_WRITE was renamed RFTUI_ALLOW_SCRIPTED_WRITE; nothing was sent";

#[test]
fn old_scripted_switch_refused() {
    let (code, _, err) = bin(&write_args("x.bin"), &[("DM32_ALLOW_SCRIPTED_WRITE", "1")]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains(RENAMED), "{err}");
    assert!(
        !err.contains("no such port"),
        "refused before the port: {err}"
    );
}

#[test]
fn old_switch_refused_even_with_new() {
    let (code, _, err) = bin(
        &write_args("x.bin"),
        &[
            ("DM32_ALLOW_SCRIPTED_WRITE", "1"),
            ("RFTUI_ALLOW_SCRIPTED_WRITE", "1"),
        ],
    );
    assert_eq!(code, 2, "{err}");
    assert!(err.contains(RENAMED), "{err}");
}

#[test]
fn new_scripted_switch_works() {
    // past the flag check, the first thing to fail is the file / port, never the switch
    let (_, _, err) = bin(&write_args("x.bin"), &[("RFTUI_ALLOW_SCRIPTED_WRITE", "1")]);
    assert!(!err.contains("was renamed"), "{err}");
    assert!(!err.contains("simulated radio only"), "{err}");
    // and without it, the old refusal names the new switch
    let (code, _, err) = bin(&write_args("x.bin"), &[]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("RFTUI_ALLOW_SCRIPTED_WRITE=1"), "{err}");
}

#[test]
fn bundle_tool_name() {
    let meta = dm32_flash::bundle::BundleMeta::new(
        dm32_flash::bundle::Radio::default(),
        serde_json::Value::Null,
    );
    let v = serde_json::to_value(&meta).unwrap();
    let site = v["tool"]["site"].as_str().unwrap();
    assert!(site.starts_with("rf-tui "), "{site}");
}

#[test]
fn user_agent() {
    assert!(
        rf_tui::releases::USER_AGENT.starts_with("rf-tui/"),
        "{}",
        rf_tui::releases::USER_AGENT
    );
}

#[test]
fn format_ids_unchanged() {
    assert_eq!(dm32_flash::journal::FORMAT, "dm32-tui-flash-journal/1");
    for (src, want) in [
        (include_str!("../src/gates.rs"), "b\"dm32-tui plan v1\\n\""),
        (
            include_str!("../src/gates.rs"),
            "b\"dm32-tui plan v1 accepted\\n\"",
        ),
        (
            include_str!("../src/codeplug_cmd.rs"),
            "b\"DM32-TUI DRAFT, NO KEY BYTES\\n\"",
        ),
        (
            include_str!("../../dm32-flash/src/plan.rs"),
            "b\"dm32-tui flash plan v1\\n\"",
        ),
        (
            include_str!("../src/gates/iddb.rs"),
            "b\"dm32-tui iddb plan v1\\n\"",
        ),
    ] {
        assert!(src.contains(want), "{want} missing");
    }
}

/// Every `*.rs` under `dir`, recursively (skipping `target`).
fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n != "target") {
                rust_files(&p, out);
            }
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn no_old_name_in_sources() {
    // the bytes that must not change carry the old name by design
    const FROZEN: [&str; 4] = [
        "dm32-tui-flash-journal/1",
        "dm32-tui plan v1",
        "dm32-tui flash plan v1",
        "dm32-tui iddb plan v1",
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    assert!(files.len() > 50, "walk found only {} files", files.len());
    let mut bad = Vec::new();
    for f in files {
        let rel = f
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        // build_upstream.rs tests tools/build-upstream.sh, which names the old data folder
        let name_kept = matches!(
            rel.as_str(),
            "rf-tui/src/data_dir.rs"
                | "rf-tui/tests/data_dir.rs"
                | "rf-tui/tests/rename.rs"
                | "rf-tui/tests/build_upstream.rs"
        );
        let dm32_kept = name_kept;
        for (i, line) in std::fs::read_to_string(&f).unwrap().lines().enumerate() {
            let rf = line.contains("radiofoundry-tui") || line.contains("radiofoundry_tui");
            let dm = (line.contains("dm32-tui") || line.contains("dm32_tui"))
                && !FROZEN.iter().any(|z| line.contains(z));
            if (rf && !name_kept) || (dm && !dm32_kept) {
                bad.push(format!("{rel}:{}: {}", i + 1, line.trim()));
            }
        }
    }
    assert!(bad.is_empty(), "old name left:\n{}", bad.join("\n"));
}
