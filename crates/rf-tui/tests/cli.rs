use std::process::Command;

#[test]
fn version_names_pins() {
    let out = Command::new(env!("CARGO_BIN_EXE_rf-tui"))
        .arg("--version")
        .output()
        .expect("run rf-tui");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "exit status: {:?}", out.status);
    assert!(stdout.contains("c33a716"), "stdout: {stdout}");
    assert!(stdout.contains("144fc773"), "stdout: {stdout}");
}
