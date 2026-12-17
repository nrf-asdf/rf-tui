//! The upstream RadioFoundry simulated radio: `--port sim:upstream` and `rf-tui --sim --upstream`. The VERSION it
//! answers is synthetic (no upstream radio's reply was captured). Access comes from the embedded known-good list; no
//! test fetches anything, opens a serial port or touches a real data dir.

use dm32_proto::identify::Firmware;
use dm32_proto::version::RadioFamily;
use known_good::Area;
use rf_tui::app::App;
use rf_tui::compat::{Access, access_for_area, embedded_list};
use rf_tui::flash_cmd::{SIM_DIR, SIM_DIR_UPSTREAM, sim_session};
use rf_tui::releases::{Release, ReleaseSource};
use rf_tui::tui::flasher::backups_base;
use rf_tui::{sim, tui};

#[path = "common/bin.rs"]
mod isolated;

struct NoNet;

impl ReleaseSource for NoNet {
    fn family(&self) -> RadioFamily {
        RadioFamily::Fork
    }
    fn list(&self) -> Result<Vec<Release>, String> {
        Err("no network in tests".into())
    }
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        Err(format!("no network in tests: {url}"))
    }
}

#[test]
fn sim_upstream_identifies_upstream() {
    let fw = sim::connect(sim::SIM_PORT_UPSTREAM).expect("the upstream sim identifies");
    let Firmware::OpenFw { version, .. } = &fw else {
        panic!("not an open firmware: {fw:?}");
    };
    assert_eq!(version.git, "dd35ee19");
    assert_eq!(
        dm32_proto::version::family(version),
        RadioFamily::Upstream,
        "{version:?}"
    );
    let list = embedded_list();
    for area in [Area::Codeplug, Area::Iddb, Area::Live] {
        assert_eq!(
            access_for_area(&fw, area, &list),
            Access::ReadWrite,
            "{area:?}"
        );
    }
    // the fork's port still answers the fork
    let fork = sim::connect(sim::SIM_PORT).unwrap();
    let Firmware::OpenFw { version, .. } = &fork else {
        panic!("{fork:?}");
    };
    assert_eq!(version.git, "144fc773");
}

#[test]
fn sim_upstream_unknown_option_lists_upstream() {
    let b = isolated::bin()
        .args(["flash", "backup", "--port", "sim:nonsense"])
        .output()
        .expect("run rf-tui");
    assert_eq!(b.status.code(), Some(2));
    let err = String::from_utf8(b.stderr).unwrap();
    assert!(err.contains("upstream"), "{err}");
    assert!(err.contains("dm32-144fc773"), "{err}");
}

/// Options that name two different builds (the fork's and upstream's) are a usage error, not the last one winning.
#[test]
fn sim_two_builds_is_a_usage_error() {
    for port in [
        "sim:upstream,dm32-144fc773",
        "sim:dm32-144fc773,upstream",
        "sim:dm32-dd35ee19,dm32-144fc773",
    ] {
        let b = isolated::bin()
            .args(["flash", "backup", "--port", port])
            .output()
            .expect("run rf-tui");
        let err = String::from_utf8(b.stderr).unwrap();
        assert_eq!(b.status.code(), Some(2), "{port}: {err}");
        assert!(err.contains("two builds"), "{port}: {err}");
        assert!(sim_session(port).is_err(), "{port}");
    }
    // the same build named twice is fine
    assert_eq!(
        sim_session("sim:upstream,dm32-dd35ee19")
            .unwrap()
            .dir_name(),
        "sim-upstream"
    );
}

#[test]
fn tui_sim_upstream_flag_requires_sim() {
    let out = isolated::bin()
        .arg("--upstream")
        .output()
        .expect("run rf-tui");
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("--sim"), "{err}");
    // with a subcommand too: nothing runs
    let out = isolated::bin()
        .args(["--upstream", "ports"])
        .output()
        .expect("run rf-tui");
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn sim_data_dirs_separate() {
    assert_eq!(SIM_DIR, "sim");
    assert_eq!(SIM_DIR_UPSTREAM, "sim-upstream");
    assert_eq!(sim_session("sim").unwrap().dir_name(), "sim");
    assert_eq!(sim_session("sim:dm32-144fc773").unwrap().dir_name(), "sim");
    assert_eq!(
        sim_session("sim:upstream").unwrap().dir_name(),
        "sim-upstream"
    );
    assert_eq!(
        sim_session("sim:dm32-dd35ee19").unwrap().dir_name(),
        "sim-upstream"
    );

    let dir = tempfile::tempdir().unwrap();
    let mut fork = App::new(true, Box::new(NoNet));
    fork.data_dir = Some(dir.path().to_path_buf());
    let mut up = App::new(true, Box::new(NoNet)).with_sim_upstream();
    up.data_dir = Some(dir.path().to_path_buf());
    assert_eq!(backups_base(&fork), Some(dir.path().join("sim")));
    assert_eq!(backups_base(&up), Some(dir.path().join("sim-upstream")));
    assert_eq!(
        tui::editor_ui::drafts_dir(&up),
        Some(dir.path().join("sim-upstream").join("drafts"))
    );
    assert_eq!(up.ports.len(), 1);
    assert_eq!(up.ports[0].path, sim::SIM_PORT_UPSTREAM);
}

/// The binary as every test runs it (`RF_TUI_OFFLINE` set by the helper): a command that decides access fetches no
/// known-good list and records no fetch, and `known-good refresh` says the network is off.
#[test]
fn binary_offline_reaches_no_network() {
    let home = tempfile::tempdir().unwrap();
    // identify decides by the list before it opens the port; the port is a path that does not exist
    let missing = home.path().join("no-such-port");
    let o = isolated::bin_at(home.path())
        .args(["identify", "--port", missing.to_str().unwrap()])
        .output()
        .expect("run rf-tui");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("no such port"), "{err}");
    assert!(!err.contains("note: known-good"), "{err}");
    let data = home.path().join(".local/share/rf-tui");
    assert!(!data.join("known-good.fetched").exists());
    assert!(!data.join("known-good.toml").exists());
    let o = isolated::bin_at(home.path())
        .args(["known-good", "refresh"])
        .output()
        .expect("run rf-tui");
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(3), "{err}");
    assert!(err.contains("RF_TUI_OFFLINE is set"), "{err}");
    assert!(!data.join("known-good.fetched").exists());
}
