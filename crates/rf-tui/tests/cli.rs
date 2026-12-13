#[path = "common/bin.rs"]
mod isolated;

#[test]
fn version_names_pins() {
    let out = isolated::bin()
        .arg("--version")
        .output()
        .expect("run rf-tui");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "exit status: {:?}", out.status);
    assert_eq!(
        stdout.trim_end(),
        format!(
            "rf-tui {} (web app c33a716, firmware 144fc773)",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn identify_bad_port_exit3() {
    let out = isolated::bin()
        .args(["identify", "--port", "/nonexistent"])
        .output()
        .expect("run rf-tui");
    assert_eq!(out.status.code(), Some(3));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("no such port"), "stderr: {stderr}");
}

#[test]
fn sim_conflicts_with_subcommands() {
    let out = isolated::bin()
        .args(["--sim", "identify", "--port", "x"])
        .output()
        .expect("run rf-tui");
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("--sim"), "stderr: {stderr}");
}
