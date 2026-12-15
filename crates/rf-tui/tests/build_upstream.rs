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
    let line = stdout
        .lines()
        .find_map(|l| l.strip_prefix("sha256: "))
        .expect("a sha256: line");
    let image = std::fs::read(&bin_path).unwrap();
    assert_eq!(line, sha256_hex(&image));
}

fn sha256_hex(data: &[u8]) -> String {
    use std::io::Write;
    let mut child = Command::new("shasum")
        .args(["-a", "256"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("shasum");
    child.stdin.take().unwrap().write_all(data).unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

fn exe(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn build_upstream_clone_without_the_pin_exits_3() {
    let t = tempfile::tempdir().unwrap();
    let repo = t.path().join("repo");
    let init = Command::new("git")
        .arg("init")
        .arg("-q")
        .arg(&repo)
        .output()
        .unwrap();
    assert!(init.status.success());
    let tc = t.path().join("tc");
    std::fs::create_dir(&tc).unwrap();
    exe(&tc.join("csky-elf-gcc"), "#!/bin/sh\nexit 0\n");
    let res = Command::new("sh")
        .arg(script())
        .arg("--clone")
        .arg(&repo)
        .arg("--toolchain")
        .arg(&tc)
        .arg("--out")
        .arg(t.path().join("o"))
        .output()
        .unwrap();
    assert_eq!(res.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&res.stderr).contains("does not hold commit"));
    assert!(!t.path().join("o").exists());
}

/// Either old data dir (and no new one) refuses the default `--out`: the binary moves the old dir on its first start,
/// so the script must not create the new one ahead of that.
#[test]
fn build_upstream_old_data_dir_refuses_the_default_out() {
    for old in rf_tui::data_dir::OLD_NAMES {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".local/share").join(old)).unwrap();
        let res = Command::new("sh")
            .arg(script())
            .env("HOME", home.path())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&res.stderr);
        assert_eq!(res.status.code(), Some(3), "{old}: {err}");
        assert!(err.contains(old), "{old}: {err}");
        assert!(err.contains("run rf-tui once"), "{old}: {err}");
        assert!(err.contains("--out"), "{old}: {err}");
        assert!(
            !home
                .path()
                .join(".local/share")
                .join(rf_tui::data_dir::NAME)
                .exists(),
            "{old}"
        );
    }
}

/// A build that fails (git submodule stubbed to fail, so no network) leaves the clone, OUT and the temp dir as they were.
#[test]
fn build_upstream_failure_leaves_nothing_behind() {
    let Ok(clone) = std::env::var("RFTUI_UPSTREAM_CLONE") else {
        eprintln!("skipped: set RFTUI_UPSTREAM_CLONE (a RadioFoundry clone holding the pin)");
        return;
    };
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .arg("-C")
            .arg(&clone)
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let before = (git(&["rev-parse", "HEAD"]), git(&["status", "--porcelain"]));
    let t = tempfile::tempdir().unwrap();
    let tmp = t.path().join("tmp");
    std::fs::create_dir(&tmp).unwrap();
    let shim = t.path().join("shim");
    std::fs::create_dir(&shim).unwrap();
    let real_git = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    exe(
        &shim.join("git"),
        &format!(
            "#!/bin/sh\n[ \"$1\" = submodule ] && exit 1\nexec {} \"$@\"\n",
            real_git.trim()
        ),
    );
    let tc = t.path().join("tc");
    std::fs::create_dir(&tc).unwrap();
    exe(&tc.join("csky-elf-gcc"), "#!/bin/sh\nexit 0\n");
    let path = format!("{}:{}", shim.display(), std::env::var("PATH").unwrap());
    let out = t.path().join("out");
    let res = Command::new("sh")
        .arg(script())
        .args(["--clone", &clone, "--out"])
        .arg(&out)
        .arg("--toolchain")
        .arg(&tc)
        .env("PATH", path)
        .env("TMPDIR", &tmp)
        .env("RFTUI_BIN", "sh")
        .output()
        .unwrap();
    assert_eq!(
        res.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    assert!(!out.exists());
    assert_eq!(
        std::fs::read_dir(&tmp).unwrap().count(),
        0,
        "temp dir left behind"
    );
    assert_eq!(
        before,
        (git(&["rev-parse", "HEAD"]), git(&["status", "--porcelain"]))
    );
}

/// A read-only parent: the staging dir cannot be made at publish time, so OUT does not appear. Real build.
#[test]
fn build_upstream_unwritable_out_parent_leaves_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let (Ok(clone), Ok("1")) = (
        std::env::var("RFTUI_UPSTREAM_CLONE"),
        std::env::var("RFTUI_BUILD_UPSTREAM").as_deref(),
    ) else {
        eprintln!("skipped: set RFTUI_BUILD_UPSTREAM=1 and RFTUI_UPSTREAM_CLONE");
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let parent = t.path().join("ro");
    std::fs::create_dir(&parent).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
    let bin = isolated::bin();
    let tui = bin.get_program().to_owned();
    let res = Command::new("sh")
        .arg(script())
        .args(["--clone", &clone])
        .args(
            std::env::var("RFTUI_UPSTREAM_TOOLCHAIN")
                .iter()
                .flat_map(|t| ["--toolchain", t.as_str()]),
        )
        .arg("--out")
        .arg(parent.join("out"))
        .env("RFTUI_BIN", &tui)
        .output()
        .unwrap();
    let left = std::fs::read_dir(&parent).unwrap().count();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_ne!(res.status.code(), Some(0));
    assert_eq!(left, 0, "something was left in the read-only parent");
}

/// The final rename fails (mv shimmed): a pre-existing empty OUT stays, no staging dir is left. Real build.
#[test]
fn build_upstream_failed_publish_leaves_out_as_it_was() {
    if std::env::var("RFTUI_BUILD_UPSTREAM").as_deref() != Ok("1") {
        eprintln!("skipped: set RFTUI_BUILD_UPSTREAM=1");
        return;
    }
    let bin = isolated::bin();
    let tui = bin.get_program().to_owned();
    let t = tempfile::tempdir().unwrap();
    let shim = t.path().join("shim");
    std::fs::create_dir(&shim).unwrap();
    exe(&shim.join("mv"), "#!/bin/sh\nexit 1\n");
    let out = t.path().join("o").join("up");
    std::fs::create_dir_all(&out).unwrap();
    let mut cmd = Command::new("sh");
    cmd.arg(script())
        .arg("--out")
        .arg(&out)
        .env("RFTUI_BIN", &tui)
        .env(
            "PATH",
            format!("{}:{}", shim.display(), std::env::var("PATH").unwrap()),
        );
    if let Ok(c) = std::env::var("RFTUI_UPSTREAM_CLONE") {
        cmd.arg("--clone").arg(c);
    }
    if let Ok(c) = std::env::var("RFTUI_UPSTREAM_TOOLCHAIN") {
        cmd.arg("--toolchain").arg(c);
    }
    let res = cmd.output().unwrap();
    assert_eq!(
        res.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    assert!(out.is_dir());
    let names: Vec<_> = std::fs::read_dir(t.path().join("o")).unwrap().collect();
    assert_eq!(names.len(), 1, "staging dir left behind: {names:?}");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
}

/// A trailing slash on `--out` means the same directory, absent or already empty. Real builds.
#[test]
fn build_upstream_trailing_slash_out() {
    if std::env::var("RFTUI_BUILD_UPSTREAM").as_deref() != Ok("1") {
        eprintln!("skipped: set RFTUI_BUILD_UPSTREAM=1");
        return;
    }
    let bin = isolated::bin();
    let tui = bin.get_program().to_owned();
    let t = tempfile::tempdir().unwrap();
    for (name, precreate) in [("absent", false), ("empty", true)] {
        let out = t.path().join(name);
        if precreate {
            std::fs::create_dir(&out).unwrap();
        }
        let mut cmd = Command::new("sh");
        cmd.arg(script())
            .arg("--out")
            .arg(format!("{}/", out.display()))
            .env("RFTUI_BIN", &tui);
        if let Ok(c) = std::env::var("RFTUI_UPSTREAM_CLONE") {
            cmd.arg("--clone").arg(c);
        }
        if let Ok(c) = std::env::var("RFTUI_UPSTREAM_TOOLCHAIN") {
            cmd.arg("--toolchain").arg(c);
        }
        let res = cmd.output().unwrap();
        assert_eq!(
            res.status.code(),
            Some(0),
            "{name}: {}",
            String::from_utf8_lossy(&res.stderr)
        );
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 3, "{name}");
        let siblings = std::fs::read_dir(t.path()).unwrap().count();
        assert_eq!(
            siblings,
            if precreate { 2 } else { 1 },
            "staging dir left behind"
        );
    }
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
