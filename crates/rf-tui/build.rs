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
    embed_known_good();
}

/// Copies the known-good list to OUT_DIR for `include_str!` (compat.rs). The committed seed, unless `KNOWN_GOOD_FILE`
/// names a valid list whose `updated` is newer: the release workflow sets it to the daily job's file. An unset
/// variable, a missing or malformed file, or an older list all mean the committed seed (never a failed build).
fn embed_known_good() {
    let seed_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("known-good.toml");
    println!("cargo:rerun-if-changed={}", seed_path.display());
    println!("cargo:rerun-if-env-changed=KNOWN_GOOD_FILE");
    let seed = fs::read_to_string(&seed_path).expect("read known-good.toml");
    let mut chosen = seed.clone();
    if let Some(path) = std::env::var_os("KNOWN_GOOD_FILE").filter(|p| !p.is_empty()) {
        println!("cargo:rerun-if-changed={}", PathBuf::from(&path).display());
        let newer = fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|t| known_good::parse(&t).map(|l| (t, l)))
            .and_then(|(t, l)| {
                let committed = known_good::parse(&seed).map_err(|e| e.to_string())?;
                Ok((l.updated > committed.updated).then_some(t))
            });
        match newer {
            Ok(Some(text)) => {
                chosen = text;
                println!("cargo:rustc-env=RF_KNOWN_GOOD_OVERRIDE=1");
            }
            Ok(None) => println!(
                "cargo:warning=KNOWN_GOOD_FILE is not newer than the committed known-good.toml; using the committed one"
            ),
            Err(e) => println!(
                "cargo:warning=KNOWN_GOOD_FILE ignored ({}); using the committed known-good.toml",
                e.lines().next().unwrap_or("unreadable")
            ),
        }
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("known-good.toml");
    fs::write(out, chosen).expect("write known-good.toml to OUT_DIR");
}
