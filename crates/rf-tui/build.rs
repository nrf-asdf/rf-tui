use std::{fs, path::PathBuf};

fn main() {
    let lock = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../UPSTREAM.lock");
    println!("cargo:rerun-if-changed={}", lock.display());
    let text = fs::read_to_string(&lock).expect("read UPSTREAM.lock");
    let doc: toml::Table = text.parse().expect("parse UPSTREAM.lock");
    let get = |table: &str, key: &str| -> String {
        doc.get(table)
            .and_then(|t| t.get(key))
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("UPSTREAM.lock: missing [{table}] {key}"))
            .to_string()
    };
    println!(
        "cargo:rustc-env=DM32_WEBAPP_COMMIT={}",
        get("web_app", "commit")
    );
    println!("cargo:rustc-env=DM32_FW_GIT={}", get("firmware", "git"));
    println!("cargo:rustc-env=DM32_FW_REPO={}", get("firmware", "repo"));
    println!(
        "cargo:rustc-env=RF_UPSTREAM_REPO={}",
        get("radiofoundry", "repo")
    );
}
