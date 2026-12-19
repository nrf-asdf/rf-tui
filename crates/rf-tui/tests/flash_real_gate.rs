//! Stage 7a Task 1: a real port's own gate (gate 0). The decision is pure ([`real_port_decision`]: the cable's USB ID
//! and what identify heard) and is tested here directly; what a real port's gate 0 means to the flash functions
//! (`Gate0::RealChecked { recovery_only }`) is tested on the simulated radio. No test opens a serial device.

use std::cell::Cell;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use dm32_flash::bundle::open_bundle;
use dm32_flash::handoff::{DL_STUB, Entry};
use dm32_flash::ops::RestartTiming;
use dm32_flash::stub::Timing;
use dm32_proto::transport::Transport;
use dm32_sim::{BadWrite, Line, SimConfig, synthetic_app};
use rf_tui::flash_cmd::{BackupArgs, FlashCmd, RestoreArgs, VerifyArgs, WriteArgs, run_on};
use rf_tui::gates::EXIT_REFUSED;
use rf_tui::gates::EXIT_WRITE_FAILED;
use rf_tui::gates::flash::{
    BackupChoice, FlashBackupRequest, FlashEnv, FlashWriteRequest, run_flash_backup,
    run_flash_verify, run_flash_write,
};
use rf_tui::gates::real_port::{
    FlashKind, Gate0, Heard, NOTHING_ANSWERED, PortCheck, real_port_decision,
};
use rf_tui::sim::SimPort;

#[path = "common/sim_ports.rs"]
mod sim_ports;
use sim_ports::Shared;

const NEW_GIT: &str = "deadbee1";
const ALL: [FlashKind; 5] = [
    FlashKind::Backup,
    FlashKind::Write,
    FlashKind::Restore,
    FlashKind::Recover,
    FlashKind::Verify,
];

fn ch340(any_cable: bool) -> PortCheck {
    PortCheck::Real {
        vid: Some(0x1a86),
        pid: Some(0x7523),
        any_cable,
    }
}

fn dm32() -> Heard {
    Heard::OpenFw {
        board: "DM-32UV".into(),
        git: "144fc773".into(),
    }
}

// --- the pure decision ---

#[test]
fn real_gate_allows_dm32_open_firmware() {
    assert_eq!(
        real_port_decision(&ch340(false), &dm32(), FlashKind::Write),
        Ok(Gate0::RealChecked {
            recovery_only: false
        })
    );
    for k in ALL {
        assert_eq!(
            real_port_decision(&ch340(false), &dm32(), k),
            Ok(Gate0::RealChecked {
                // recover is attach-only whatever identify heard (final review, Important 3)
                recovery_only: k == FlashKind::Recover
            }),
            "{k:?}"
        );
    }
    // another board on the open firmware: not a DM-32
    let other = Heard::OpenFw {
        board: "RT-10".into(),
        git: "144fc773".into(),
    };
    let e = real_port_decision(&ch340(false), &other, FlashKind::Write).unwrap_err();
    assert!(e.contains("RT-10"), "{e}");
    assert!(e.contains("not a DM-32"), "{e}");
}

#[test]
fn real_gate_refuses_other_cable_without_flag() {
    let ftdi = |any_cable| PortCheck::Real {
        vid: Some(0x0403),
        pid: Some(0x6001),
        any_cable,
    };
    let e = real_port_decision(&ftdi(false), &dm32(), FlashKind::Write).unwrap_err();
    assert!(e.contains("1a86:7523"), "{e}");
    assert!(e.contains("0403:6001"), "{e}");
    assert!(e.contains("--any-cable"), "{e}");
    assert_eq!(
        real_port_decision(&ftdi(true), &dm32(), FlashKind::Write),
        Ok(Gate0::RealChecked {
            recovery_only: false
        })
    );
    // a port whose USB ID could not be read: refused the same way, unless --any-cable
    let unknown = |any_cable| PortCheck::Real {
        vid: None,
        pid: None,
        any_cable,
    };
    let e = real_port_decision(&unknown(false), &dm32(), FlashKind::Write).unwrap_err();
    assert!(e.contains("1a86:7523"), "{e}");
    assert!(
        real_port_decision(&unknown(true), &dm32(), FlashKind::Write).is_ok(),
        "--any-cable"
    );
    // the cable is checked whatever identify heard
    let e = real_port_decision(&ftdi(false), &Heard::Nothing, FlashKind::Recover).unwrap_err();
    assert!(e.contains("1a86:7523"), "{e}");
}

#[test]
fn real_gate_refuses_stock() {
    // recover included (coordinator's ruling on the final fix wave): stock heard is not a half-written open-firmware
    // radio, and recovering it would be a first install from stock, a later stage
    for k in ALL {
        let e = real_port_decision(
            &ch340(false),
            &Heard::Stock {
                model: "DM-32UV".into(),
            },
            k,
        )
        .unwrap_err();
        assert!(e.contains("stock firmware"), "{k:?}: {e}");
    }
}

/// Ruling 3 (coordinator, 2026-12-03): nothing answering does not refuse in the decision; it allows only a loader
/// left running (and, for `flash recover`, the boot ROM). The refusal when no loader answers either is the flash
/// functions', tested on the sim below.
#[test]
fn identify_silence_is_attach_only() {
    for k in [
        FlashKind::Backup,
        FlashKind::Write,
        FlashKind::Restore,
        FlashKind::Verify,
    ] {
        assert_eq!(
            real_port_decision(&ch340(false), &Heard::Nothing, k),
            Ok(Gate0::RealChecked {
                recovery_only: true
            }),
            "{k:?}"
        );
    }
    assert!(NOTHING_ANSWERED.contains("Web Flasher"));
    assert!(NOTHING_ANSWERED.contains("nothing answered on the debug link"));
}

#[test]
fn real_gate_allows_silence_for_recover_only() {
    assert_eq!(
        real_port_decision(&ch340(false), &Heard::Nothing, FlashKind::Recover),
        Ok(Gate0::RealChecked {
            recovery_only: true
        })
    );
    // verify: attach-only too (ruling 3), never the debug link's full trust
    assert_eq!(
        real_port_decision(&ch340(false), &Heard::Nothing, FlashKind::Verify),
        Ok(Gate0::RealChecked {
            recovery_only: true
        })
    );
}

#[test]
fn sim_gate_unchanged() {
    for k in ALL {
        for h in [dm32(), Heard::Nothing, Heard::Stock { model: "x".into() }] {
            assert_eq!(
                real_port_decision(&PortCheck::Sim, &h, k),
                Ok(Gate0::Simulator),
                "{k:?}"
            );
        }
    }
}

// --- gate 0's recovery_only on the simulated radio ---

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

fn scratch(name: &str) -> Scratch {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-realgate-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Scratch(d)
}

fn quick(dir: &Path) -> FlashEnv {
    rf_tui::flash_cmd::sim_env(dir.to_path_buf())
}

fn write_req(image: &[u8], backup: BackupChoice) -> FlashWriteRequest {
    FlashWriteRequest {
        image: image.to_vec(),
        manifest: None,
        entry: Entry::DebugLink,
        backup,
        data_flash: false,
        dry_run: false,
        yes: true,
        allow_scripted: false,
        expect_plan: None,
        accept_clear_transmit: false,
        clear_by_typing: false,
    }
}

const ATTACH_ONLY: Gate0 = Gate0::RealChecked {
    recovery_only: true,
};

/// A debug-link frame carrying `DL_STUB` (`A5 5A 1A ...`).
fn is_dl_stub(b: &[u8]) -> bool {
    b.len() >= 3 && b[..2] == [0xA5, 0x5A] && b[2] == DL_STUB
}

/// Ruling 3: on a real port where nothing answered identify, a write may only attach to a loader left running. A silent
/// radio with no loader: refused with the "Web Flasher" text, no `DL_STUB` frame sent, the codec not parked. (A named
/// backup: a fresh one is refused before the port is used, `attach_only_write_refuses_a_fresh_backup`.)
#[test]
fn silent_radio_no_loader_refuses_write_without_dl_stub() {
    let d = scratch("silent");
    let e = quick(&d);
    let bundle = a_bundle(&d);
    let img = synthetic_app(NEW_GIT, 0x4000, 1);
    for silent in [true, false] {
        let mut c = SimConfig::firmware_dm32();
        c.faults.silent = silent;
        let sh = Shared::new(c);
        let stub = Rc::new(Cell::new(0usize));
        let s = Rc::clone(&stub);
        let mut port = sh.port(move |b, _| {
            if is_dl_stub(b) {
                s.set(s.get() + 1);
            }
        });
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let f = run_flash_write(
            &mut port,
            ATTACH_ONLY,
            &write_req(&img, BackupChoice::Use(bundle.clone())),
            &e,
            &mut Cursor::new(Vec::new()),
            &mut out,
            &mut err,
        );
        let err = String::from_utf8(err).unwrap();
        assert_eq!(f.code, EXIT_REFUSED, "silent={silent}: {err}");
        assert!(err.contains(NOTHING_ANSWERED), "silent={silent}: {err}");
        // minor 4: identify's queries and the attach's HELLO went out, so not "nothing was sent"
        assert!(err.contains("no loader was sent"), "silent={silent}: {err}");
        assert!(!err.to_lowercase().contains("nothing was sent"), "{err}");
        assert_eq!(stub.get(), 0, "silent={silent}: DL_STUB sent");
        assert!(sh.h.stub_frames().is_empty(), "silent={silent}");
        assert!(!sh.h.codec_parked(), "silent={silent}");
    }
}

/// Ruling 3: a write that failed with the radio still powered left the loader running; the same write on a real port
/// (identify hears nothing from a running loader) attaches to it and converges. The stage 6 advice stands.
#[test]
fn attach_only_gate_attaches_to_a_loader_left_running() {
    let d = scratch("attach");
    let e = quick(&d);
    let img = synthetic_app(NEW_GIT, 0x8000, 2);
    let sh = Shared::new(SimConfig::firmware_dm32());
    sh.h.arm_bad_writes(BadWrite { after: 0, count: 3 });
    let req = write_req(&img, BackupChoice::Fresh);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_write(
        &mut sh.port(|_, _| {}),
        Gate0::RealChecked {
            recovery_only: false,
        },
        &req,
        &e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    let err = String::from_utf8(err).unwrap();
    assert_eq!(f.code, EXIT_WRITE_FAILED, "{err}");
    assert!(err.contains("run the same command again"), "{err}");
    assert_eq!(sh.h.line(), Line::Stub, "the loader still runs");
    // the re-run: the journal's backup stands
    let req = write_req(&img, BackupChoice::Neither);
    let stub = Rc::new(Cell::new(0usize));
    let s = Rc::clone(&stub);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_write(
        &mut sh.port(move |b, _| {
            if is_dl_stub(b) {
                s.set(s.get() + 1);
            }
        }),
        ATTACH_ONLY,
        &req,
        &e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    let (out, err) = (
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    );
    assert_eq!(f.code, 0, "{out}\n{err}");
    assert!(out.contains("through a loader left running"), "{out}");
    assert_eq!(stub.get(), 0, "attached, never the debug link");
    assert!(!d.join("flash-journal.json").exists());
}

/// Ruling 3 for verify: attach-only does not refuse it (it loads no loader); a silent radio is reported as silent
/// (exit 7, the power-cycle advice), and nothing but VERSION is sent.
#[test]
fn attach_only_verify_probes_without_the_loader() {
    let d = scratch("verify");
    let e = quick(&d);
    let img = synthetic_app("144fc773", 0x4000, 3);
    let mut c = SimConfig::firmware_dm32();
    c.faults.silent = true;
    let sh = Shared::new(c);
    let stub = Rc::new(Cell::new(0usize));
    let s = Rc::clone(&stub);
    let mut port = sh.port(move |b, _| {
        if is_dl_stub(b) {
            s.set(s.get() + 1);
        }
    });
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_verify(&mut port, ATTACH_ONLY, &img, None, &e, &mut out, &mut err);
    assert_eq!(
        f.code,
        rf_tui::gates::flash::EXIT_NOT_CONFIRMED_AFTER,
        "{}",
        String::from_utf8_lossy(&err)
    );
    assert_eq!(stub.get(), 0);
    assert!(!sh.h.codec_parked());
}

// --- the whole flow at the real timings ---

/// Wait (in real time, which the sim's clock follows) until RadioFoundry runs again.
fn settle(p: &mut SimPort) {
    let h = p.handle();
    let until = Instant::now() + Duration::from_secs(15);
    let mut buf = [0u8; 256];
    while h.line() != Line::Firmware && Instant::now() < until {
        let _ = p.read(&mut buf, Duration::from_millis(5));
    }
    assert_eq!(h.line(), Line::Firmware, "the radio runs again");
}

fn lib(p: &mut SimPort, cmd: &FlashCmd, e: &FlashEnv) -> (i32, String, String) {
    settle(p);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_on(cmd, p, e, &mut Cursor::new(Vec::new()), &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

/// Spec 3.1: backup, dry run, write, power cycle, verify and restore on one simulated radio at the real timings
/// (`Timing::default()`, `RestartTiming::default()`), every one exit 0. The radio answers after the loader's reset
/// here (the CLI's sim is the silent DM-32UV, whose write exits 7 by design); the power cycle and `flash verify` are
/// run all the same, as the documented step after a write.
#[test]
#[ignore = "long: the real timings (a restart waits 9 s); run with --ignored"]
fn sim_full_flow_at_default_timings() {
    let started = Instant::now();
    let d = scratch("default-timings");
    let e = FlashEnv {
        timing: Timing::default(),
        restart: RestartTiming::default(),
        data_dir: d.join("data"),
        rom_countdown: false,
        git: None,
        radio_family: None,
        timer_probe: rf_tui::timers::sleep_p95,
    };
    let img = d.join("fw.bin");
    std::fs::write(&img, synthetic_app(NEW_GIT, 0x8000, 4)).unwrap();
    let mut p = SimPort::new(SimConfig::firmware_dm32(), false);

    let (code, out, err) = lib(
        &mut p,
        &FlashCmd::Backup(BackupArgs {
            port: "sim".into(),
            data_flash: false,
            out: None,
            any_cable: false,
            via_rom: false,
            slow_cable: false,
        }),
        &e,
    );
    assert_eq!(code, 0, "backup: {out}\n{err}");
    let bundle = PathBuf::from(
        out.lines()
            .find_map(|l| l.strip_prefix("backup saved: "))
            .unwrap(),
    );

    let w = |dry_run: bool, expect_plan: Option<String>| {
        FlashCmd::Write(WriteArgs {
            port: "sim".into(),
            image: img.clone(),
            manifest: None,
            backup: false,
            use_backup: Some(bundle.clone()),
            data_flash: false,
            dry_run,
            yes: !dry_run,
            expect_plan,
            any_cable: false,
            slow_cable: false,
            accept_clear_transmit: false,
        })
    };
    let (code, out, err) = lib(&mut p, &w(true, None), &e);
    assert_eq!(code, 0, "dry run: {out}\n{err}");
    let hash = out
        .lines()
        .find_map(|l| l.strip_prefix("plan hash "))
        .unwrap()
        .to_string();

    let (code, out, err) = lib(&mut p, &w(false, Some(hash)), &e);
    assert_eq!(code, 0, "write: {out}\n{err}");
    assert!(out.contains(&format!("git={NEW_GIT}")), "{out}");

    p.handle().power_cycle();
    let (code, out, err) = lib(
        &mut p,
        &FlashCmd::Verify(VerifyArgs {
            port: "sim".into(),
            image: img.clone(),
            manifest: None,
            any_cable: false,
        }),
        &e,
    );
    assert_eq!(code, 0, "verify: {out}\n{err}");

    let (code, out, err) = lib(
        &mut p,
        &FlashCmd::Restore(RestoreArgs {
            port: "sim".into(),
            bundle: bundle.clone(),
            backup: true,
            use_backup: None,
            dry_run: false,
            yes: true,
            expect_plan: None,
            accept_unproven: false,
            any_cable: false,
            slow_cable: false,
            accept_clear_transmit: false,
        }),
        &e,
    );
    assert_eq!(code, 0, "restore: {out}\n{err}");
    assert!(out.contains("git=144fc773"), "{out}");
    eprintln!(
        "sim_full_flow_at_default_timings: {:.1} s",
        started.elapsed().as_secs_f64()
    );
}

/// Stage 7a Task 2: `flash backup --via-rom` reaches the loader through the boot ROM, so a radio that answers nothing
/// (switched off, or a half-written image) is allowed like `flash recover`, and a radio running the open firmware too
/// (the operator is about to switch it off). Stock firmware stays refused.
#[test]
fn real_gate_backup_via_rom() {
    assert_eq!(
        real_port_decision(&ch340(false), &Heard::Nothing, FlashKind::BackupViaRom),
        Ok(Gate0::RealChecked {
            recovery_only: true
        })
    );
    assert_eq!(
        real_port_decision(&ch340(false), &dm32(), FlashKind::BackupViaRom),
        Ok(Gate0::RealChecked {
            recovery_only: false
        })
    );
    let e = real_port_decision(
        &ch340(false),
        &Heard::Stock {
            model: "DM-32UV".into(),
        },
        FlashKind::BackupViaRom,
    )
    .unwrap_err();
    assert!(e.contains("stock firmware"), "{e}");
    let e = real_port_decision(
        &PortCheck::Real {
            vid: Some(0x0403),
            pid: Some(0x6001),
            any_cable: false,
        },
        &Heard::Nothing,
        FlashKind::BackupViaRom,
    )
    .unwrap_err();
    assert!(e.contains("1a86:7523"), "{e}");
}

// --- final review fixes ---

/// Every `Heard` gate 0 can be given, a DM-32 on the open firmware first.
fn every_heard() -> Vec<Heard> {
    vec![
        dm32(),
        Heard::OpenFw {
            board: "RT-10".into(),
            git: "144fc773".into(),
        },
        Heard::Stock {
            model: "DM-32UV".into(),
        },
        Heard::Nothing,
        Heard::CpsShimOnly,
        Heard::IdentifyIo("Broken pipe".into()),
    ]
}

/// Important 3: identify never blocks `flash recover` (it goes through the boot ROM whatever runs, and is gated by the
/// journal or `--use-backup`, `use NAME` and the UID check): every outcome is attach-only, except stock firmware
/// positively heard (coordinator's ruling: refused, `real_gate_refuses_stock`). The cable is still checked.
#[test]
fn identify_never_blocks_recover() {
    for h in every_heard()
        .into_iter()
        .filter(|h| !matches!(h, Heard::Stock { .. }))
    {
        assert_eq!(
            real_port_decision(&ch340(false), &h, FlashKind::Recover),
            Ok(Gate0::RealChecked {
                recovery_only: true
            }),
            "{h:?}"
        );
    }
    let ftdi = PortCheck::Real {
        vid: Some(0x0403),
        pid: Some(0x6001),
        any_cable: false,
    };
    assert!(real_port_decision(&ftdi, &dm32(), FlashKind::Recover).is_err());
    // the other commands still refuse what identify could not use
    for k in [
        FlashKind::Backup,
        FlashKind::BackupViaRom,
        FlashKind::Write,
        FlashKind::Restore,
        FlashKind::Verify,
    ] {
        let e = real_port_decision(&ch340(false), &Heard::CpsShimOnly, k).unwrap_err();
        assert!(e.contains("CPS shim"), "{k:?}: {e}");
        let e = real_port_decision(&ch340(false), &Heard::IdentifyIo("Broken pipe".into()), k)
            .unwrap_err();
        assert!(e.contains("Broken pipe"), "{k:?}: {e}");
    }
}

/// A backup of a radio on the sim, through `Gate0::Simulator`: a bundle to name with `--use-backup`.
fn a_bundle(d: &Path) -> PathBuf {
    let sh = Shared::new(SimConfig::firmware_dm32());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_backup(
        &mut sh.port(|_, _| {}),
        Gate0::Simulator,
        &FlashBackupRequest {
            entry: Entry::DebugLink,
            data_flash: false,
        },
        &quick(d),
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    assert_eq!(f.code, 0, "{}", String::from_utf8_lossy(&err));
    f.bundle.unwrap()
}

/// A loader left running on a radio no journal speaks for (a write failed with the radio powered, and the journal is
/// gone): what attach-only finds.
fn loader_left_running(d: &Path, e: &FlashEnv) -> Shared {
    let sh = Shared::new(SimConfig::firmware_dm32());
    sh.h.arm_bad_writes(BadWrite { after: 0, count: 3 });
    let img = synthetic_app(NEW_GIT, 0x8000, 7);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_write(
        &mut sh.port(|_, _| {}),
        Gate0::RealChecked {
            recovery_only: false,
        },
        &write_req(&img, BackupChoice::Fresh),
        e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    assert_eq!(
        f.code,
        EXIT_WRITE_FAILED,
        "{}",
        String::from_utf8_lossy(&err)
    );
    assert_eq!(sh.h.line(), Line::Stub);
    std::fs::remove_file(d.join("flash-journal.json")).unwrap();
    sh
}

/// Important 2: identify could not place the radio (nothing answered), so a backup that attaches to a loader left
/// running is marked as taken during a recovery, journal or not.
#[test]
fn attach_only_backup_is_marked_recovery() {
    let d = scratch("attach-backup");
    let e = quick(&d);
    let sh = loader_left_running(&d, &e);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_backup(
        &mut sh.port(|_, _| {}),
        ATTACH_ONLY,
        &FlashBackupRequest {
            entry: Entry::DebugLink,
            data_flash: false,
        },
        &e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    let err = String::from_utf8(err).unwrap();
    assert_eq!(f.code, 0, "{err}");
    assert!(err.contains("never satisfies the backup gate"), "{err}");
    let b = f.bundle.unwrap();
    assert!(open_bundle(&b).unwrap().meta.taken_during_recovery);
}

/// Important 2: `flash write --backup` on a radio identify could not place is refused by the backup gate, before
/// anything is sent.
#[test]
fn attach_only_write_refuses_a_fresh_backup() {
    let d = scratch("attach-fresh");
    let e = quick(&d);
    let sh = loader_left_running(&d, &e);
    let img = synthetic_app(NEW_GIT, 0x8000, 8);
    let sent = Rc::new(Cell::new(0usize));
    let s = Rc::clone(&sent);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_write(
        &mut sh.port(move |_, _| s.set(s.get() + 1)),
        ATTACH_ONLY,
        &write_req(&img, BackupChoice::Fresh),
        &e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    let err = String::from_utf8(err).unwrap();
    assert_eq!(f.code, EXIT_REFUSED, "{err}");
    assert!(err.contains("a backup of it now is not a backup"), "{err}");
    assert!(err.contains("identify"), "{err}");
    assert_eq!(sent.get(), 0, "refused before anything was sent");
    assert!(f.bundle.is_none());
}

/// Minor 5: an attach that fails with an I/O error (a cable pulled out) says so, not "nothing answered".
#[test]
fn attach_only_io_error_is_reported() {
    struct Unplugged;
    impl Transport for Unplugged {
        fn write_all(&mut self, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "device not configured",
            ))
        }
        fn read(&mut self, _: &mut [u8], _: Duration) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "device not configured",
            ))
        }
    }
    let d = scratch("unplugged");
    let e = quick(&d);
    let bundle = a_bundle(&d);
    let img = synthetic_app(NEW_GIT, 0x4000, 9);
    // not the simulator: no --yes (the typed confirmation would come after the attach)
    let mut req = write_req(&img, BackupChoice::Use(bundle));
    req.yes = false;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_write(
        &mut sim_ports::NotSimPort(Unplugged),
        ATTACH_ONLY,
        &req,
        &e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    let err = String::from_utf8(err).unwrap();
    assert_eq!(f.code, EXIT_REFUSED, "{err}");
    assert!(err.contains("device not configured"), "{err}");
    assert!(!err.contains(NOTHING_ANSWERED), "{err}");
}

/// A typed-answer reader that runs `f` when it is first read (the moment the operator presses Enter).
struct Operator<F: FnMut()> {
    typed: Cursor<Vec<u8>>,
    f: Option<F>,
}

impl<F: FnMut()> std::io::Read for Operator<F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(mut f) = self.f.take() {
            f();
        }
        self.typed.read(buf)
    }
}

impl<F: FnMut()> std::io::BufRead for Operator<F> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if let Some(mut f) = self.f.take() {
            f();
        }
        self.typed.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        self.typed.consume(n);
    }
}

const ROM_REPLY: [u8; 4] = [0x02, 0x14, 0x00, 0x03];

fn rom_cfg() -> SimConfig {
    let mut c = SimConfig::firmware_dm32();
    c.rom = dm32_sim::RomTiming {
        greet_ms: 30,
        window_ms: 48,
        boot_ms: 60,
    };
    c
}

/// Important 1: on a real port, every boot ROM entry (`backup --via-rom` with the radio running or silent) says
/// `SWITCH_OFF`, waits for the operator's Enter on the confirmation reader, then `SWITCH_ON`; nothing (not even slow
/// cable mode's answers) is sent before the Enter. The radio is switched on after `SWITCH_ON`.
#[test]
fn real_port_rom_entry_waits_for_enter() {
    for gate0 in [
        ATTACH_ONLY,
        Gate0::RealChecked {
            recovery_only: false,
        },
    ] {
        let d = scratch("rom-enter");
        let mut e = quick(&d);
        e.timing.rom_repeat = Some(dm32_flash::handoff::ROM_REPEAT);
        let sh = Shared::new(rom_cfg());
        let writes = Rc::new(Cell::new(0usize));
        let answers = Rc::new(Cell::new(0usize));
        let entered = Rc::new(Cell::new(false));
        let at_enter = Rc::new(Cell::new(None::<usize>));
        let (w, a) = (Rc::clone(&writes), Rc::clone(&answers));
        let en = Rc::clone(&entered);
        let mut on = false;
        let mut port = sh.port_with_read(
            move |b, _| {
                w.set(w.get() + 1);
                if b == ROM_REPLY {
                    a.set(a.get() + 1);
                }
            },
            move |h| {
                // the operator switches the radio on once told to, after the Enter
                if en.get() && !on {
                    on = true;
                    h.power_cycle();
                }
            },
        );
        let (w, en, ae) = (
            Rc::clone(&writes),
            Rc::clone(&entered),
            Rc::clone(&at_enter),
        );
        let mut typed = Operator {
            typed: Cursor::new(b"\n".to_vec()),
            f: Some(move || {
                ae.set(Some(w.get()));
                en.set(true);
            }),
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let f = run_flash_backup(
            &mut port,
            gate0,
            &FlashBackupRequest {
                entry: Entry::BootRom,
                data_flash: false,
            },
            &e,
            &mut typed,
            &mut out,
            &mut err,
        );
        let err = String::from_utf8(err).unwrap();
        assert_eq!(f.code, 0, "{gate0:?}: {err}");
        assert_eq!(
            at_enter.get(),
            Some(0),
            "{gate0:?}: nothing sent before the Enter"
        );
        assert!(
            answers.get() > 0,
            "slow cable mode answered after the Enter"
        );
        let off = err
            .find(dm32_flash::handoff::SWITCH_OFF)
            .expect("off prompt");
        let enter = err.find("press Enter").expect("the Enter prompt");
        let on = err.find(dm32_flash::handoff::SWITCH_ON).expect("on prompt");
        assert!(off < enter && enter < on, "{err}");
        assert!(!err.contains("then on now"), "the old line is gone: {err}");
        assert!(
            open_bundle(&f.bundle.unwrap())
                .unwrap()
                .meta
                .taken_during_recovery
        );
    }
}

/// Important 1: piped stdin (an empty reader) is not an Enter: a real port's boot ROM entry is refused (exit 3, a
/// terminal is needed), with nothing sent past identify: no ROM answer, no write at all. For `backup --via-rom` and
/// for `flash recover` (a write through the boot ROM), the radio running or silent.
#[test]
fn real_port_rom_entry_without_a_terminal_refused() {
    let d = scratch("rom-no-tty");
    let mut e = quick(&d);
    e.timing.rom_repeat = Some(dm32_flash::handoff::ROM_REPEAT);
    let bundle = a_bundle(&d);
    let img = synthetic_app(NEW_GIT, 0x4000, 10);
    for gate0 in [
        ATTACH_ONLY,
        Gate0::RealChecked {
            recovery_only: false,
        },
    ] {
        for recover in [false, true] {
            let sh = Shared::new(rom_cfg());
            let writes = Rc::new(Cell::new(0usize));
            let w = Rc::clone(&writes);
            let mut port = sh.port_with_read(move |_, _| w.set(w.get() + 1), |h| h.power_cycle());
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let f = if recover {
                let mut req = write_req(&img, BackupChoice::Use(bundle.clone()));
                req.entry = Entry::BootRom;
                run_flash_write(
                    &mut port,
                    gate0,
                    &req,
                    &e,
                    &mut std::io::empty(),
                    &mut out,
                    &mut err,
                )
            } else {
                run_flash_backup(
                    &mut port,
                    gate0,
                    &FlashBackupRequest {
                        entry: Entry::BootRom,
                        data_flash: false,
                    },
                    &e,
                    &mut std::io::empty(),
                    &mut out,
                    &mut err,
                )
            };
            let err = String::from_utf8(err).unwrap();
            assert_eq!(f.code, EXIT_REFUSED, "{gate0:?} recover={recover}: {err}");
            assert!(
                err.contains("a terminal is needed to confirm the radio is off"),
                "{err}"
            );
            assert!(!err.contains(dm32_flash::handoff::SWITCH_ON), "{err}");
            assert_eq!(writes.get(), 0, "{gate0:?} recover={recover}: nothing sent");
            assert!(f.bundle.is_none());
        }
    }
}

/// Important 1: the simulator keeps its behaviour: no Enter is asked for, an empty reader is fine.
#[test]
fn simulator_rom_entry_needs_no_enter() {
    let d = scratch("rom-sim");
    let e = quick(&d);
    let sh = Shared::new(rom_cfg());
    let mut first = true;
    let mut port = sh.port_with_read(
        |_, _| {},
        move |h| {
            if std::mem::take(&mut first) {
                h.power_cycle();
            }
        },
    );
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_backup(
        &mut port,
        Gate0::Simulator,
        &FlashBackupRequest {
            entry: Entry::BootRom,
            data_flash: false,
        },
        &e,
        &mut std::io::empty(),
        &mut out,
        &mut err,
    );
    let err = String::from_utf8(err).unwrap();
    assert_eq!(f.code, 0, "{err}");
    assert!(!err.contains("press Enter"), "{err}");
}
