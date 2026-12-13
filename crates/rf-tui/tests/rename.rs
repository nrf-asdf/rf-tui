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
    assert!(
        out.lines().next().unwrap().contains("rf-tui"),
        "{out}"
    );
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
