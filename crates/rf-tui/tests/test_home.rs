//! No test process can reach the user's real data dir: the workspace's .cargo/config.toml gives every process cargo
//! runs `HOME` and `LOCALAPPDATA` under `target/test-home`. Its own test binary, and nothing here sets the environment,
//! so this is what every other test that leaves the data dir to the default resolves.

use std::path::{Path, PathBuf};

use rf_tui::data_dir::{base, data_dir, old_base};

/// The workspace's `target/test-home`, as .cargo/config.toml sets it.
fn test_home() -> PathBuf {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = crate_dir
        .parent()
        .and_then(Path::parent)
        .expect("crates/<name>");
    workspace.join("target").join("test-home")
}

/// The user's home from the account database (not `HOME`, which cargo has replaced).
#[cfg(unix)]
fn account_home() -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: getpwuid_r writes only into `pw` and `buf`, both live and sized as passed
    #[allow(unsafe_code)]
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pw,
            buf.as_mut_ptr(),
            buf.len(),
            &mut out,
        )
    };
    if rc != 0 || out.is_null() || pw.pw_dir.is_null() {
        return None;
    }
    // SAFETY: pw_dir points into `buf`, NUL-terminated
    #[allow(unsafe_code)]
    let dir = unsafe { CStr::from_ptr(pw.pw_dir) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
}

#[cfg(not(unix))]
fn account_home() -> Option<PathBuf> {
    None
}

#[test]
fn data_dir_resolves_under_the_test_home() {
    let home = test_home();
    let var = if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "HOME"
    };
    let root = PathBuf::from(std::env::var_os(var).expect("cargo sets it"));
    assert!(
        root.starts_with(&home),
        "{var} is {}, not under {} (.cargo/config.toml [env])",
        root.display(),
        home.display()
    );
    let data = data_dir().expect("a data dir");
    assert_eq!(data, base(&root));
    for p in [&data, &old_base(&root)] {
        assert!(
            p.starts_with(&home),
            "{} is outside the test home",
            p.display()
        );
        if let Some(real) = account_home() {
            let real_share = real.join(".local").join("share");
            assert!(
                !p.starts_with(&real_share),
                "{} is under the user's real {}",
                p.display(),
                real_share.display()
            );
        }
    }
}
