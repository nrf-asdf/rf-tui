//! `tools/build-upstream.sh` builds the pinned upstream DM-32 image. A real build takes minutes, needs the RadioFoundry
//! clone, the csky-elf toolchain and the network (the pin's submodules), so it only runs with `RFTUI_BUILD_UPSTREAM=1`.
//! `RFTUI_UPSTREAM_CLONE` and `RFTUI_UPSTREAM_TOOLCHAIN` (the toolchain's bin dir) stand in for the script's
//! `--clone` / `--toolchain`; unset, the script's own defaults apply (cargo points HOME at the test home, so set them
//! when the clone is not reachable from there).

#[path = "common/bin.rs"]
mod isolated;

use std::path::PathBuf;
use std::process::Command;

fn script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/build-upstream.sh")
}

fn pin() -> String {
    let lock = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../UPSTREAM.lock"),
    )
    .expect("read UPSTREAM.lock");
    let doc: toml::Table = lock.parse().expect("UPSTREAM.lock is TOML");
    doc["radiofoundry_firmware"]["commit"]
        .as_str()
        .expect("[radiofoundry_firmware].commit")
        .to_string()
}

#[test]
fn build_upstream_script() {
    if std::env::var("RFTUI_BUILD_UPSTREAM").as_deref() != Ok("1") {
        eprintln!(
            "skipped: set RFTUI_BUILD_UPSTREAM=1 (needs the RadioFoundry clone, the csky-elf toolchain, network)"
        );
        return;
    }
    let bin = isolated::bin();
    let tui = bin.get_program().to_owned();
    let out_parent = tempfile::tempdir().expect("temp out");
    let out = out_parent.path().join("upstream");
    let mut cmd = Command::new("sh");
    cmd.arg(script())
        .arg("--out")
        .arg(&out)
        .env("RFTUI_BIN", &tui);
    if let Ok(c) = std::env::var("RFTUI_UPSTREAM_CLONE") {
        cmd.arg("--clone").arg(c);
    }
    if let Ok(t) = std::env::var("RFTUI_UPSTREAM_TOOLCHAIN") {
        cmd.arg("--toolchain").arg(t);
    }
    let res = cmd.output().expect("run build-upstream.sh");
    let stdout = String::from_utf8_lossy(&res.stdout);
    assert!(
        res.status.success(),
        "exit {:?}\n{stdout}\n{}",
        res.status,
        String::from_utf8_lossy(&res.stderr)
    );

    let commit = pin();
    let git8 = &commit[..8];
    let mut names: Vec<String> = std::fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "SHA256SUMS".to_string(),
            format!("rfoundry-dm32-dev-{git8}.bin"),
            format!("rfoundry-dm32-dev-{git8}.json"),
        ]
    );
    let bin_path = out.join(format!("rfoundry-dm32-dev-{git8}.bin"));
    let json_path = out.join(format!("rfoundry-dm32-dev-{git8}.json"));

    let check = isolated::bin()
        .args(["flash", "check"])
        .arg(&bin_path)
        .arg("--manifest")
        .arg(&json_path)
        .output()
        .expect("flash check");
    let text = String::from_utf8_lossy(&check.stdout);
    assert!(check.status.success(), "{text}");
    assert!(text.contains("result: accepted"), "{text}");

    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&json_path).unwrap()).expect("manifest JSON");
    assert_eq!(manifest["git"].as_str(), Some(git8));
    assert_eq!(
        manifest["codec"]["included"],
        serde_json::Value::Bool(false)
    );

    // an existing non-empty OUT is refused
    let again = Command::new("sh")
        .arg(script())
        .arg("--out")
        .arg(&out)
        .env("RFTUI_BIN", &tui)
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(1));
}

#[test]
fn build_upstream_usage_errors() {
    let bad = Command::new("sh")
        .arg(script())
        .arg("--nope")
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    let missing = Command::new("sh")
        .arg(script())
        .arg("--clone")
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
    let out = tempfile::tempdir().unwrap();
    let nowhere = Command::new("sh")
        .arg(script())
        .arg("--clone")
        .arg(out.path().join("absent"))
        .arg("--out")
        .arg(out.path().join("o"))
        .output()
        .unwrap();
    assert_eq!(nowhere.status.code(), Some(3));
}
