//! Per-area access (codeplug, iddb, live) from the known-good list: upstream builds by the list, the fork by
//! `compat.toml` as before. Upstream radios come from the library's sim (`SimConfig::upstream()`), with the VERSION
//! git overridden where a test needs another build; no real port is opened.

use std::path::PathBuf;

use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::{Firmware, Timing, identify};
use dm32_sim::{SimConfig, SimRadio};
use known_good::Area;
use rf_tui::compat::{Access, ReadOnlyReason, access_for_area, describe, embedded_list};
use rf_tui::control::{SessionError, identify_live};
use rf_tui::gates::{WriteEnv, WriteRequest, WriteWhat, run_write_with};

const AREAS: [Area; 3] = [Area::Codeplug, Area::Iddb, Area::Live];

/// The upstream sim with its VERSION (and `R 9`) git set to `git`.
fn upstream(git: &str) -> SimConfig {
    let mut c = SimConfig::upstream();
    c.version_text = c
        .version_text
        .replace("git=dd35ee19", &format!("git={git}"));
    assert!(c.version_text.contains(&format!("git={git}")));
    c
}

/// The firmware fork sim with its VERSION git set to `git`.
fn fork(git: &str) -> SimConfig {
    let mut c = SimConfig::firmware_dm32();
    c.version_text = c
        .version_text
        .replace("git=144fc773", &format!("git={git}"));
    assert!(c.version_text.contains(&format!("git={git}")));
    c
}

/// What identify finds on a sim with `cfg`.
fn firmware(cfg: SimConfig) -> Firmware {
    let mut t = ReadOnlyGuard::new(SimRadio::new(cfg));
    identify(&mut t, &Timing::default()).expect("the sim answers identify")
}

fn live(cfg: SimConfig) -> Result<rf_tui::control::Identified, SessionError> {
    let mut t = ReadOnlyGuard::new(SimRadio::new(cfg));
    identify_live(&mut t, &Timing::default(), &embedded_list())
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rf-tui-known-good-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Each family's conformance corpus: a codeplug its validation passes.
const FORK_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const UPSTREAM_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");

/// A dry-run `codeplug write --touch 0x3000` on a sim with `cfg` holding `corpus`: (exit code, stdout, stderr).
fn touch_dry_run(cfg: SimConfig, corpus: &[u8], name: &str) -> (i32, String, String) {
    touch_dry_run_with(cfg, corpus, name, embedded_list())
}

/// [`touch_dry_run`] deciding by `list` (what `WriteEnv::known_good` carries).
fn touch_dry_run_with(
    cfg: SimConfig,
    corpus: &[u8],
    name: &str,
    list: known_good::List,
) -> (i32, String, String) {
    let cfg = cfg.with_codeplug(corpus);
    let d = scratch(name);
    let req = WriteRequest {
        what: WriteWhat::Touch(0x3000),
        keep_identity: false,
        backup: Some(d.join("backup.bin")),
        dry_run: true,
        yes: false,
        allow_scripted: false,
        expect_plan: None,
        replace_keys: false,
        cps: true,
        family: None,
        accept_clear_transmit: false,
        clear_by_typing: false,
        accept_unknown_build: false,
    };
    let sim = SimRadio::new(cfg);
    let mut env = WriteEnv {
        known_good: list,
        data_dir: None,
        pacing: rf_tui::write::Pacing {
            delay: Box::new(|_| {}),
        },
        keep_awake: Box::new(|_| Box::new(())),
        ..WriteEnv::default()
    };
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_write_with(
        move |_| Ok(ReadOnlyGuard::new(sim)),
        "sim",
        &req,
        &mut env,
        &mut std::io::empty(),
        &mut o,
        &mut e,
    );
    (
        code,
        String::from_utf8(o).unwrap(),
        String::from_utf8(e).unwrap(),
    )
}

#[test]
fn embedded_list_is_the_seed() {
    let l = embedded_list();
    assert_eq!(l.format, 1);
    // the committed seed, unless a release build embedded a newer list (KNOWN_GOOD_FILE)
    let committed =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/known-good.toml")).unwrap();
    let committed = known_good::parse(&committed).unwrap();
    assert!(l.updated >= committed.updated);
    let ids: Vec<&str> = l.epochs.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, rf_tui::compat::SUPPORTED_EPOCHS);
}

/// Review focus 3: the pinned upstream build dd35ee19 stays read & write in every area after the catch-up.
#[test]
fn pinned_build_known_good_all_areas() {
    let fw = firmware(SimConfig::upstream());
    let Firmware::OpenFw { version, .. } = &fw else {
        panic!("{fw:?}");
    };
    assert_eq!(version.git, "dd35ee19");
    for area in AREAS {
        assert_eq!(
            access_for_area(&fw, area, &embedded_list()),
            Access::ReadWrite,
            "{}",
            area.name()
        );
    }
    // the gates agree: live identifies, a codeplug write reaches its plan
    let id = live(SimConfig::upstream()).expect("live control identifies dd35ee19");
    assert_eq!(id.git(), "dd35ee19");
    let (code, out, err) = touch_dry_run(SimConfig::upstream(), UPSTREAM_CORPUS, "pinned-build");
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("dry run"), "{out}{err}");
}

#[test]
fn upstream_unlisted_git_not_known_good() {
    let fw = firmware(upstream("0badc0de"));
    let list = embedded_list();
    for area in AREAS {
        assert_eq!(
            access_for_area(&fw, area, &list),
            Access::ReadOnly(ReadOnlyReason::NotKnownGood {
                area,
                radio_git: "0badc0de".into(),
                list_updated: embedded_list().updated,
            }),
            "{}",
            area.name()
        );
    }
    let a = access_for_area(&fw, Area::Codeplug, &list);
    assert_eq!(
        describe(&a),
        "read-only for codeplug: upstream build 0badc0de is not on rf-tui's known-good list (list 2026-12-17)"
    );
    // the pin since the catch-up is known-good for codeplug only, in the seed
    let fw = firmware(upstream("7cdaf075"));
    assert_eq!(
        access_for_area(&fw, Area::Codeplug, &list),
        Access::ReadWrite
    );
    for area in [Area::Iddb, Area::Live] {
        assert!(
            matches!(
                access_for_area(&fw, area, &list),
                Access::ReadOnly(ReadOnlyReason::NotKnownGood { area: a, .. }) if a == area
            ),
            "{}",
            area.name()
        );
    }

    // live refuses it, naming the area
    let Err(e) = live(upstream("0badc0de")) else {
        panic!("live control identified an unlisted upstream build");
    };
    assert!(
        matches!(&e, SessionError::Refused(m) if m.contains("read-only for live") && m.contains("0badc0de")),
        "{e:?}"
    );
    // a codeplug write is not refused outright: it takes the round-trip fallback (tests/unknown_build.rs); a dry run
    // shows the warning and asks nothing
    let (code, out, err) = touch_dry_run(upstream("0badc0de"), UPSTREAM_CORPUS, "unlisted");
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        err.contains("this upstream build (0badc0de) is not on rf-tui's known-good list"),
        "{out}{err}"
    );
}

#[test]
fn fork_unchanged() {
    let fw = firmware(SimConfig::firmware_dm32());
    for area in AREAS {
        assert_eq!(
            access_for_area(&fw, area, &embedded_list()),
            Access::ReadWrite,
            "{}",
            area.name()
        );
    }
    // the list does not decide the fork: an empty list changes nothing
    let mut empty = embedded_list();
    empty.epochs.clear();
    for area in AREAS {
        assert_eq!(access_for_area(&fw, area, &empty), Access::ReadWrite);
    }
    let fw = firmware(fork("0badc0de"));
    for area in AREAS {
        assert_eq!(
            access_for_area(&fw, area, &embedded_list()),
            Access::ReadOnly(ReadOnlyReason::UnknownFirmware {
                radio_git: "0badc0de".into(),
                known: vec!["144fc773".into()],
            }),
            "{}",
            area.name()
        );
    }
    // and live control and codeplug writes still work on the fork
    assert!(live(SimConfig::firmware_dm32()).is_ok());
    let (code, out, err) = touch_dry_run(SimConfig::firmware_dm32(), FORK_CORPUS, "fork");
    assert_eq!(code, 0, "{out}{err}");
}

/// `identify` shows each area's access, in text and JSON.
#[test]
fn identify_shows_each_area() {
    let run = |cfg: SimConfig, json: bool| {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let code = rf_tui::cli::run_identify_with(
            move |_| Ok(Box::new(SimRadio::new(cfg))),
            "sim",
            json,
            &Timing::default(),
            &rf_tui::compat::embedded_list(),
            &mut o,
            &mut e,
        );
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&e));
        String::from_utf8(o).unwrap()
    };
    // the pin since the catch-up: known-good for codeplug only, in the seed
    let out = run(upstream("7cdaf075"), false);
    assert!(out.contains("access: read & write\n"), "{out}");
    assert!(
        out.contains("areas:  read & write: codeplug · read-only: iddb, live\n"),
        "{out}"
    );
    assert!(
        out.contains(
            "  iddb: read-only for iddb: upstream build 7cdaf075 is not on rf-tui's known-good list (list 2026-12-17)\n"
        ),
        "{out}"
    );
    assert!(
        out.contains("  live: read-only for live: upstream build 7cdaf075"),
        "{out}"
    );
    let v: serde_json::Value =
        serde_json::from_str(run(upstream("7cdaf075"), true).trim()).unwrap();
    assert_eq!(v["access"], "read-write", "{v}");
    assert_eq!(v["areas"]["codeplug"], "read-write", "{v}");
    assert_eq!(v["areas"]["iddb"], "read-only", "{v}");
    assert_eq!(v["areas"]["live"], "read-only", "{v}");
    // the fork, and the pinned dd35ee19 build: every area
    for cfg in [SimConfig::firmware_dm32(), SimConfig::upstream()] {
        let out = run(cfg, false);
        assert!(out.contains("areas:  read & write\n"), "{out}");
        assert!(!out.contains("read-only"), "{out}");
    }
}

/// Spec 4.1, "What is shown": identify names an upstream build's standing on the list, with the list's date.
#[test]
fn identify_says_known_good_with_the_list_date() {
    let run = |cfg: SimConfig, list: known_good::List| {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let code = rf_tui::cli::run_identify_with(
            move |_| Ok(Box::new(SimRadio::new(cfg))),
            "sim",
            false,
            &Timing::default(),
            &list,
            &mut o,
            &mut e,
        );
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&e));
        String::from_utf8(o).unwrap()
    };
    let date = embedded_list().updated[..10].to_string();
    let out = run(SimConfig::upstream(), embedded_list());
    assert!(
        out.contains(&format!("upstream dd35ee19, known-good (list {date})\n")),
        "{out}"
    );
    let out = run(upstream("7cdaf075"), embedded_list());
    assert!(
        out.contains(&format!(
            "upstream 7cdaf075, known-good for codeplug (list {date})\n"
        )),
        "{out}"
    );
    // not on the list: said so, and the codeplug is writable after the round-trip check, not a bare read-only
    let empty = known_good::List {
        epochs: Vec::new(),
        ..embedded_list()
    };
    let out = run(SimConfig::upstream(), empty);
    assert!(
        out.contains("upstream dd35ee19, not on the known-good list\n"),
        "{out}"
    );
    assert!(
        out.contains("areas:  read-only (codeplug writable after a round-trip check)\n"),
        "{out}"
    );
    // the fork has no such line
    let out = run(SimConfig::firmware_dm32(), embedded_list());
    assert!(!out.contains("known-good"), "{out}");
}

/// The write decides by the list the env carries, not by the embedded one: the same build takes the fallback when the
/// downloaded list no longer holds it.
#[test]
fn write_env_list_decides_codeplug_access() {
    let mut without = embedded_list();
    without.epochs.clear();
    let (code, out, err) = touch_dry_run_with(
        upstream("dd35ee19"),
        UPSTREAM_CORPUS,
        "env-list-empty",
        without,
    );
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        err.contains("this upstream build (dd35ee19) is not on rf-tui's known-good list"),
        "{out}{err}"
    );
    let (_, out, err) = touch_dry_run(upstream("dd35ee19"), UPSTREAM_CORPUS, "env-list-embedded");
    assert!(!err.contains("known-good list"), "{out}{err}");
}
