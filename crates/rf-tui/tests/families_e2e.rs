//! R2g: both firmware families end to end on the simulator, through the commands' own entry points: identify (over
//! the debug link and over the CPS shim), `codeplug read` and `write` (same family, then across families with the
//! migration check), `live status`, and `flash backup`. The fork sim is `SimConfig::firmware_dm32()`, the upstream one
//! `SimConfig::upstream()`. Synthetic data only; no real port is opened, and `HOME` points into a scratch dir.

use std::io::{BufRead, Cursor};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use clap::Parser;
use dm32_codeplug::Family;
use dm32_codeplug::family::{ImageFamily, image_family};
use dm32_codeplug::image::{CODEPLUG_SPAN, EDITOR_REGIONS, Image};
use dm32_codeplug::model::{decode, encode};
use dm32_flash::bundle::open_bundle;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::{Firmware, Link, Timing};
use dm32_proto::transport::Transport;
use dm32_proto::version::RadioFamily;
use dm32_sim::{SimConfig, SimRadio};
use rf_tui::cli::run_identify_with;
use rf_tui::codeplug_cmd::{
    CodeplugCmd, CodeplugDone, CodeplugIo, FamilyArg, ReadArgs, WriteArgs, WriteOutcome,
    run_with_session,
};
use rf_tui::compat::radio_family;
use rf_tui::confirm::Tty;
use rf_tui::flash_cmd::{
    BackupArgs, FlashCmd, FlashIo, SimSession, WriteArgs as FlashWriteArgs,
    run_with_session as flash_with_session, sim_session_cfg,
};
use rf_tui::gates::EXIT_REFUSED;
use rf_tui::live_cmd::{LiveCmd, LiveEnv, run_live_with};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");
const UPSTREAM: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");

const FORK_GIT: &str = "144fc773";
const UPSTREAM_GIT: &str = "dd35ee19";

struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The lock every test holds, and `HOME` at a fresh scratch dir for it (the data dir the commands use is under it).
fn home(name: &str) -> (MutexGuard<'static, ()>, Scratch) {
    static LOCK: Mutex<()> = Mutex::new(());
    let g = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let d = std::env::temp_dir().join(format!("dm32-families-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    // SAFETY: every test in this binary holds LOCK while it runs, so no other thread reads the environment meanwhile
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("HOME", &d);
        std::env::remove_var("RFTUI_ALLOW_SCRIPTED_WRITE");
    }
    (g, Scratch(d))
}

/// The two radios: the family, its sim config (holding `image`) and the git it runs.
fn radio(f: Family, image: &[u8]) -> SimConfig {
    match f {
        Family::Fork => SimConfig::firmware_dm32().with_codeplug(image),
        Family::Upstream => SimConfig::upstream().with_codeplug(image),
    }
}

fn other_git(f: Family) -> &'static str {
    match f {
        Family::Fork => UPSTREAM_GIT,
        Family::Upstream => FORK_GIT,
    }
}

fn git(f: Family) -> &'static str {
    match f {
        Family::Fork => FORK_GIT,
        Family::Upstream => UPSTREAM_GIT,
    }
}

/// A `--port sim` session whose radio is `cfg`, with the upstream/fork VERSION and program flash it brings (the
/// session's own faults and ROM timings stay).
fn session(f: Family, image: &[u8]) -> SimSession {
    sim_session_cfg("sim", |mut c| {
        if f == Family::Upstream {
            let u = SimConfig::upstream();
            c.version_text = u.version_text;
            c.program_flash = u.program_flash;
        }
        c.with_codeplug(image)
    })
    .unwrap()
}

/// What a codeplug command returned and printed.
struct Ran {
    done: CodeplugDone,
    out: String,
    err: String,
}

impl std::fmt::Debug for Ran {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?}\n--- out\n{}--- err\n{}",
            self.done, self.out, self.err
        )
    }
}

fn go(cmd: CodeplugCmd, typed: &str, s: &SimSession) -> Ran {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut confirm = Cursor::new(typed.as_bytes().to_vec());
    let done = run_with_session(
        cmd,
        CodeplugIo {
            confirm: &mut confirm,
            out: &mut out,
            err: &mut err,
        },
        s,
    );
    Ran {
        done,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

fn write_args(file: &Path, backup: &Path) -> WriteArgs {
    WriteArgs {
        port: "sim".into(),
        file: Some(file.to_path_buf()),
        keep_identity: false,
        backup: Some(backup.to_path_buf()),
        dry_run: false,
        yes: false,
        expect_plan: None,
        replace_keys: true,
        touch: None,
        cps: false,
        family: None,
        accept_clear_transmit: false,
        accept_unknown_build: false,
    }
}

/// The sector count a dry run of `a` plans ("plan: N sectors, ...").
fn planned(a: &WriteArgs, d: &Path, s: &SimSession, tag: &str) -> usize {
    let dry = WriteArgs {
        backup: Some(d.join(format!("dry-{tag}.bin"))),
        dry_run: true,
        ..clone_args(a)
    };
    let r = go(CodeplugCmd::Write(dry), "", s);
    assert_eq!(r.done.outcome, Some(WriteOutcome::DryRun), "{r:?}");
    r.out
        .lines()
        .find_map(|l| l.strip_prefix("plan: "))
        .and_then(|l| l.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no plan line: {r:?}"))
}

fn clone_args(a: &WriteArgs) -> WriteArgs {
    WriteArgs {
        port: a.port.clone(),
        file: a.file.clone(),
        keep_identity: a.keep_identity,
        backup: a.backup.clone(),
        dry_run: a.dry_run,
        yes: a.yes,
        expect_plan: a.expect_plan.clone(),
        replace_keys: a.replace_keys,
        touch: a.touch,
        cps: a.cps,
        family: a.family,
        accept_clear_transmit: a.accept_clear_transmit,
        accept_unknown_build: a.accept_unknown_build,
    }
}

fn file(d: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = d.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

/// The radio's image over the editor regions, 0xFF elsewhere (what a fresh read gives).
fn editor_view(img: &[u8]) -> Vec<u8> {
    let mut have = vec![0xFF; CODEPLUG_SPAN];
    for (a, b) in EDITOR_REGIONS {
        have[a..b].copy_from_slice(&img[a..b]);
    }
    have
}

/// `bytes` read as `f`, without the channels `gone`, then channel `n` renamed to `name`, encoded.
fn edited(bytes: &[u8], f: Family, gone: &[u16], n: u16, name: &str) -> Vec<u8> {
    let mut cp = decode(&Image::from_bytes(bytes), f);
    for g in gone {
        cp.remove_channel(*g).unwrap();
    }
    cp.edit_channel(n, |c| c.name = name.into()).unwrap();
    encode(&cp).unwrap().bytes().to_vec()
}

/// The radio's channel `n` name, its stored codeplug read as `f`.
fn radio_name(s: &SimSession, f: Family, n: u16) -> Option<String> {
    decode(&Image::from_bytes(&s.handle().image()), f)
        .channels()
        .iter()
        .find(|e| e.channel.number() == n)
        .map(|e| e.channel.name.clone())
}

// ---- identify ----

fn identify_text(cfg: SimConfig, json: bool) -> String {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let t = Timing {
        reply: Duration::from_millis(300),
        stock_gap: Duration::from_millis(50),
    };
    let code = run_identify_with(
        move |_| Ok(Box::new(SimRadio::new(cfg)) as Box<dyn Transport>),
        "sim",
        json,
        &t,
        &rf_tui::compat::embedded_list(),
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
    String::from_utf8(out).unwrap()
}

#[test]
fn identify_both() {
    for (cfg, fam, title) in [
        (SimConfig::firmware_dm32(), "fork", "DM32-nxdn-p25 fork"),
        (SimConfig::upstream(), "upstream", "upstream RadioFoundry"),
    ] {
        let text = identify_text(cfg.clone(), false);
        assert!(text.contains(&format!("family:   {title}\n")), "{text}");
        assert!(text.contains("access: read & write"), "{text}");
        let v: serde_json::Value = serde_json::from_str(&identify_text(cfg, true)).unwrap();
        assert_eq!(v["family"], fam, "{v}");
        assert_eq!(v["access"], "read-write", "{v}");
    }
    // the git each reports
    assert!(identify_text(SimConfig::firmware_dm32(), false).contains(FORK_GIT));
    assert!(identify_text(SimConfig::upstream(), false).contains(UPSTREAM_GIT));
}

/// Ruling R3: over the CPS shim (no debug link) the family comes from the `R 9` git, so an upstream sim reads as
/// upstream there too.
#[test]
fn identify_over_the_shim_both() {
    for (cfg, want, g) in [
        (SimConfig::firmware_dm32(), RadioFamily::Fork, FORK_GIT),
        (SimConfig::upstream(), RadioFamily::Upstream, UPSTREAM_GIT),
    ] {
        let mut cfg = cfg;
        cfg.debug_link = false;
        let mut r = SimRadio::new(cfg);
        let fw = dm32_proto::identify::identify(
            &mut r,
            &Timing {
                reply: Duration::from_millis(300),
                stock_gap: Duration::from_millis(50),
            },
        )
        .unwrap();
        let Firmware::OpenFw { version, via, .. } = &fw else {
            panic!("{fw:?}")
        };
        assert_eq!(*via, Link::CpsShim);
        assert_eq!(version.git, g);
        assert_eq!(radio_family(&fw), Some(want));
    }
}

// ---- codeplug read and write, the radio's own family ----

#[test]
fn codeplug_read_write_both() {
    // each family's own image: the fork's corpus; upstream's corpus without the records only the fork's signs mark
    let upstream_image = {
        let mut cp = decode(&Image::from_bytes(UPSTREAM), Family::Fork);
        for n in [46, 52] {
            cp.remove_channel(n).unwrap();
        }
        while !cp.keyring().keys().is_empty() {
            cp.remove_key(0).unwrap();
        }
        encode(&cp).unwrap().bytes().to_vec()
    };
    assert!(matches!(
        image_family(&Image::from_bytes(&upstream_image)),
        ImageFamily::Upstream { .. }
    ));
    for (f, base) in [
        (Family::Fork, CORPUS.to_vec()),
        (Family::Upstream, upstream_image),
    ] {
        let (_g, h) = home(&format!("rw-{}", git(f)));
        let s = session(f, &base);
        // read: the radio's codeplug as a file, byte for byte over the editor regions
        let out = h.join("read.bin");
        let r = go(
            CodeplugCmd::Read(ReadArgs {
                port: "sim".into(),
                out: out.clone(),
                cps: false,
            }),
            "",
            &s,
        );
        assert_eq!(r.done.code, 0, "{r:?}");
        let got = std::fs::read(&out).unwrap();
        assert_eq!(editor_view(&got), editor_view(&s.handle().image()), "{r:?}");
        // the same bytes a model of the radio's own family round-trips
        let first = decode(&Image::from_bytes(&got), f)
            .channels()
            .first()
            .map(|e| e.channel.number())
            .unwrap();
        let want_name = format!("E2E {}", git(f));
        assert_ne!(
            radio_name(&s, f, first).as_deref(),
            Some(want_name.as_str())
        );
        // write the file renamed: a same-family write runs no migration check, so the plan is the sectors alone
        let bytes = edited(&got, f, &[], first, &want_name);
        assert_ne!(
            editor_view(&bytes),
            editor_view(&got),
            "the rename changes the image"
        );
        let wf = file(&h, "renamed.bin", &bytes);
        let a = write_args(&wf, &h.join("backup.bin"));
        let n = planned(&a, &h, &s, "rw");
        assert!(n >= 1, "a rename changes at least a sector");
        let r = go(CodeplugCmd::Write(a), &format!("write {n}\n"), &s);
        assert_eq!(r.done.code, 0, "{r:?}");
        assert_eq!(
            r.done.outcome,
            Some(WriteOutcome::Written { sectors: n }),
            "{r:?}"
        );
        assert!(
            !r.out.contains("class (a)") && !r.out.contains("migration"),
            "{r:?}"
        );
        assert_eq!(
            radio_name(&s, f, first).as_deref(),
            Some(want_name.as_str()),
            "{r:?}"
        );
        // converged: a fresh dry run plans nothing
        let a = write_args(&wf, &h.join("backup2.bin"));
        let dry = WriteArgs { dry_run: true, ..a };
        let r = go(CodeplugCmd::Write(dry), "", &s);
        assert_eq!(r.done.code, 0, "{r:?}");
        assert_eq!(r.done.outcome, Some(WriteOutcome::AlreadyHeld), "{r:?}");
    }
}

// ---- across families ----

/// The fork's modes corpus without its AM channel: per-channel DMR AES (A1) and Basic privacy (A2), which upstream
/// reads without the cipher the fork meant.
fn fork_class_a() -> Vec<u8> {
    let mut cp = decode(&Image::from_bytes(MODES), Family::Fork);
    cp.remove_channel(8).unwrap();
    encode(&cp).unwrap().bytes().to_vec()
}

#[test]
fn fork_to_upstream_refusal_and_acceptance() {
    let (_g, h) = home("fork-to-upstream");
    let s = session(Family::Upstream, CORPUS);
    let before = s.handle().image();
    let wf = file(&h, "fork.bin", &fork_class_a());
    let a = write_args(&wf, &h.join("backup.bin"));
    // refused, exit 3, nothing sent: no answer, a dry run, and a wrong count (`clear N`, N = the 2 hits)
    for (dry, yes, typed) in [
        (false, false, ""),
        (true, false, ""),
        (false, false, "clear 1\n"),
    ] {
        let r = go(
            CodeplugCmd::Write(WriteArgs {
                dry_run: dry,
                yes,
                ..clone_args(&a)
            }),
            typed,
            &s,
        );
        assert_eq!(r.done.code, EXIT_REFUSED, "{r:?}");
        assert!(
            r.out.contains("  A1 channel ") && r.out.contains("  A2 channel "),
            "{r:?}"
        );
        assert!(r.err.contains("nothing was sent to the radio"), "{r:?}");
        assert_eq!(s.handle().image(), before, "nothing written: {r:?}");
        assert!(!h.join("backup.bin").exists(), "refused before the backup");
    }
    // accepted: the write goes through and the radio holds the file's channels
    let acc = WriteArgs {
        accept_clear_transmit: true,
        ..clone_args(&a)
    };
    let n = planned(&acc, &h, &s, "acc");
    let r = go(CodeplugCmd::Write(acc), &format!("write {n}\n"), &s);
    assert_eq!(r.done.code, 0, "{r:?}");
    assert_eq!(
        r.done.outcome,
        Some(WriteOutcome::Written { sectors: n }),
        "{r:?}"
    );
    assert!(
        r.out
            .contains("2 class (a) accepted (--accept-clear-transmit)"),
        "{r:?}"
    );
    assert_eq!(
        radio_name(&s, Family::Upstream, 14).as_deref(),
        Some("DMR AES")
    );
}

#[test]
fn upstream_to_fork_u2_class_a() {
    let (_g, h) = home("upstream-to-fork");
    let s = session(Family::Fork, CORPUS);
    let before = s.handle().image();
    let wf = file(&h, "upstream.bin", UPSTREAM);
    // upstream's corpus carries both families' signs: --family says it was made for upstream
    let a = WriteArgs {
        family: Some(FamilyArg::Upstream),
        ..write_args(&wf, &h.join("backup.bin"))
    };
    let r = go(CodeplugCmd::Write(clone_args(&a)), "", &s);
    assert_eq!(r.done.code, EXIT_REFUSED, "{r:?}");
    assert!(r.out.contains("  U2 channel "), "{r:?}");
    assert!(r.err.contains("nothing was sent to the radio"), "{r:?}");
    assert_eq!(s.handle().image(), before, "nothing written: {r:?}");
    let acc = WriteArgs {
        accept_clear_transmit: true,
        ..a
    };
    let n = planned(&acc, &h, &s, "acc");
    let r = go(CodeplugCmd::Write(acc), &format!("write {n}\n"), &s);
    assert_eq!(r.done.code, 0, "{r:?}");
    assert!(
        r.out
            .contains("1 class (a) accepted (--accept-clear-transmit)"),
        "{r:?}"
    );
    assert_eq!(
        radio_name(&s, Family::Fork, 46).as_deref(),
        Some("NXDN Keyed")
    );
}

// ---- live status ----

fn live_status(cfg: SimConfig, json: bool) -> (i32, String, String) {
    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: LiveCmd,
    }
    let mut args = vec!["live", "status", "--port", "sim"];
    if json {
        args.push("--json");
    }
    let cmd = Cli::try_parse_from(args).unwrap().cmd;
    let mut reader = Cursor::new(Vec::new());
    let mut env = LiveEnv {
        known_good: rf_tui::compat::embedded_list(),
        timing: Timing::default(),
        timeout: Duration::from_millis(400),
        input: Tty::new(&mut reader as &mut dyn BufRead, false),
        stdout_tty: false,
        poll: Duration::from_millis(250),
        stop: &|| false,
        on_confirmed: &|| Ok(()),
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_live_with(
        |_| Ok(ReadOnlyGuard::new(SimRadio::new(cfg))),
        &cmd,
        &mut env,
        &mut out,
        &mut err,
    );
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn live_status_both() {
    for f in [Family::Fork, Family::Upstream] {
        let cfg = radio(f, CORPUS);
        let (code, out, err) = live_status(cfg.clone(), false);
        assert_eq!(code, 0, "{err}");
        assert!(out.contains(&format!("firmware: git {}", git(f))), "{out}");
        let (code, out, err) = live_status(cfg, true);
        assert_eq!(code, 0, "{err}");
        let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(v["firmware"]["git"], git(f), "{v}");
        // GET_VIEW view 7 was parsed: the live state the status prints is the radio's, on upstream as on the fork
        assert!(v["features"]["test_tone"].is_boolean(), "{v}");
        assert_eq!(v["channel"]["name"], "Simplex 1", "{v}");
        assert_eq!(v["zone"]["name"], "Local FM", "{v}");
        assert_eq!(v["mode"], "fm", "{v}");
        assert_eq!(v["rx_hz"], 146_520_000, "{v}");
        assert_eq!(v["state"], "idle", "{v}");
    }
}

// ---- flash backup ----

#[test]
fn flash_backup_both() {
    for f in [Family::Fork, Family::Upstream] {
        let (_g, h) = home(&format!("backup-{}", git(f)));
        let s = session(f, CORPUS);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut confirm = Cursor::new(Vec::new());
        let done = flash_with_session(
            FlashCmd::Backup(BackupArgs {
                port: "sim".into(),
                any_cable: false,
                data_flash: false,
                via_rom: false,
                slow_cable: false,
                out: None,
            }),
            FlashIo {
                confirm: &mut confirm,
                out: &mut out,
                err: &mut err,
                rom_countdown: false,
            },
            &s,
        );
        let (out, err) = (
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        );
        assert_eq!(done.code, 0, "{out}{err}");
        let b = done.bundle.clone().unwrap_or_else(|| panic!("{out}{err}"));
        assert!(b.is_file(), "{b:?}");
        assert!(b.starts_with(&*h), "under the scratch HOME: {b:?}");
        // the bundle records the firmware the radio runs: the git string of its family
        let bundle = open_bundle(&b).unwrap();
        let now = bundle.meta.firmware_now.to_string();
        assert!(now.contains(git(f)), "{now}");
        assert!(!now.contains(other_git(f)), "{now}");
        // after the backup the session's radio still identifies as its family
        let fw = s.identify().unwrap();
        assert_eq!(
            radio_family(&fw),
            Some(match f {
                Family::Fork => RadioFamily::Fork,
                Family::Upstream => RadioFamily::Upstream,
            })
        );
    }
}

// ---- flash write across the families (ruling R23) ----

/// Ruling R23: a firmware for the other family warns in the write's plan (one line, before the plan; a warning only,
/// nothing blocked); the same family's firmware does not. A dry run: nothing is written.
#[test]
fn flash_write_plan_warns_across_families() {
    for radio in [Family::Fork, Family::Upstream] {
        for image in [Family::Fork, Family::Upstream] {
            let (_g, h) = home(&format!("flash-{}-{}", git(radio), git(image)));
            let s = session(radio, CORPUS);
            let fw = h.join("fw.bin");
            std::fs::write(&fw, dm32_sim::synthetic_app(git(image), 0x8000, 7)).unwrap();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut confirm = Cursor::new(Vec::new());
            let done = flash_with_session(
                FlashCmd::Write(FlashWriteArgs {
                    port: "sim".into(),
                    any_cable: false,
                    image: fw,
                    slow_cable: false,
                    manifest: None,
                    backup: true,
                    use_backup: None,
                    data_flash: false,
                    dry_run: true,
                    yes: false,
                    expect_plan: None,
                    accept_clear_transmit: false,
                }),
                FlashIo {
                    confirm: &mut confirm,
                    out: &mut out,
                    err: &mut err,
                    rom_countdown: false,
                },
                &s,
            );
            let (out, err) = (
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            );
            assert_eq!(done.code, 0, "{out}{err}");
            assert!(out.contains("plan hash "), "{out}{err}");
            let warned: Vec<&str> = out
                .lines()
                .filter(|l| l.starts_with("warning: this firmware is for"))
                .collect();
            if radio == image {
                assert!(warned.is_empty(), "{out}");
                continue;
            }
            assert_eq!(warned.len(), 1, "{out}");
            // the dry run read the codeplug and ran the migration check itself (R3), so the line points at it
            let want = format!(
                "warning: this firmware is for {}, the radio runs {}: once installed, its codeplug will be read with \
                 the other family's meanings; the migration check below reads it first",
                title(image),
                title(radio),
            );
            assert_eq!(warned[0], want);
            let at = |p: &str| out.lines().position(|l| l.starts_with(p)).unwrap();
            assert!(at("warning: this firmware") < at("plan: "), "{out}");
        }
    }
}

fn title(f: Family) -> &'static str {
    match f {
        Family::Fork => "the DM32-nxdn-p25 fork",
        Family::Upstream => "upstream RadioFoundry",
    }
}

/// R3 Task 2: the TUI's flash entry (`flash_cmd::run_with_session`) takes the migration check's typed `clear N` for
/// an image of the other family, as its codeplug entry does; the hits accepted come back with the plan.
#[test]
fn flash_install_tui_entry_takes_typed_clear() {
    let (_g, h) = home("flash-typed-clear");
    let s = session(Family::Fork, &fork_class_a());
    let fw = h.join("fw.bin");
    std::fs::write(&fw, dm32_sim::synthetic_app(UPSTREAM_GIT, 0x8000, 7)).unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut confirm = Cursor::new(b"clear 2\nwrite 8\n".to_vec());
    let done = flash_with_session(
        FlashCmd::Write(FlashWriteArgs {
            port: "sim".into(),
            any_cable: false,
            image: fw,
            slow_cable: false,
            manifest: None,
            backup: true,
            use_backup: None,
            data_flash: false,
            dry_run: false,
            yes: false,
            expect_plan: None,
            accept_clear_transmit: false,
        }),
        FlashIo {
            confirm: &mut confirm,
            out: &mut out,
            err: &mut err,
            rom_countdown: false,
        },
        &s,
    );
    let (out, err) = (
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    );
    assert!(done.report.is_some(), "written: {out}{err}");
    let ids: Vec<&str> = done
        .plan
        .as_ref()
        .unwrap()
        .accepted
        .iter()
        .map(|h| h.id)
        .collect();
    assert_eq!(ids, vec!["A1", "A2"], "{out}");
    assert!(
        out.contains("2 class (a) accepted (typed `clear N`)"),
        "{out}"
    );
}
