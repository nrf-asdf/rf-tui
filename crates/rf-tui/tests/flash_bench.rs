//! The bench log (stage 7a Task 3): `<data_dir>/bench.jsonl`, one JSON line per timed loader operation of a real-port
//! flash command, and `flash bench`'s summary. The simulator never writes it; a real port is stood in for here by the
//! simulated radio under `Gate0::RealChecked`. No test opens a serial device.

#[path = "common/bin.rs"]
mod isolated;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use dm32_sim::{Line, SimConfig, synthetic_app};
use rf_tui::bench::{BenchLine, append, summary};
use rf_tui::flash_cmd::{BackupArgs, FlashCmd, WriteArgs, run_on_gated, sim_env};
use rf_tui::gates::real_port::Gate0;

#[path = "common/sim_ports.rs"]
mod sim_ports;
use sim_ports::Shared;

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
    let d = std::env::temp_dir().join(format!("dm32-bench-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Scratch(d)
}

const SIM_GIT: &str = "cafe1234";

fn line(op: &str, sectors: u32, ms: u64) -> BenchLine {
    BenchLine {
        at: "2026-12-03T10:00:00Z".into(),
        command: "write".into(),
        entry: "debug-link".into(),
        uid: Some("00000001-00000002-00000003".into()),
        git: None,
        op: op.into(),
        sectors,
        bytes: u64::from(sectors) * 4096,
        ms,
    }
}

#[test]
fn bench_append_is_one_json_line() {
    let d = scratch("append");
    let p = d.join("bench.jsonl");
    let (a, b) = (line("WRITE", 10, 4200), line("READ", 3, 900));
    append(&p, &a).unwrap();
    append(&p, &b).unwrap();
    let text = std::fs::read_to_string(&p).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(serde_json::from_str::<BenchLine>(lines[0]).unwrap(), a);
    assert_eq!(serde_json::from_str::<BenchLine>(lines[1]).unwrap(), b);
}

#[test]
fn bench_summary_per_op() {
    let s = summary(&[line("WRITE", 10, 4200), line("WRITE", 20, 8400)]);
    assert!(s.contains("WRITE"), "{s}");
    assert!(s.contains("0.42 s/sector"), "{s}");
    assert!(s.contains("30 sectors"), "{s}");
}

fn bargs() -> FlashCmd {
    FlashCmd::Backup(BackupArgs {
        port: "sim".into(),
        any_cable: false,
        via_rom: false,
        slow_cable: false,
        data_flash: false,
        out: None,
    })
}

fn settle(sh: &Shared) {
    use dm32_proto::transport::Transport;
    let mut p = sh.port(|_, _| {});
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut buf = [0u8; 256];
    while sh.h.line() != Line::Firmware && std::time::Instant::now() < until {
        let _ = p.read(&mut buf, std::time::Duration::from_millis(5));
    }
}

/// A backup, then a write of a synthetic image against it, on one simulated radio under `gate0`. Returns stderr of
/// the write and the exit codes.
fn flow(data: &Path, gate0: Gate0) -> (i32, i32, String) {
    let sh = Shared::new(SimConfig::firmware_dm32());
    let img = data.parent().unwrap().join("fw.bin");
    std::fs::write(&img, synthetic_app("deadbee1", 0x8000, 9)).unwrap();
    let mut env = sim_env(data.to_path_buf());
    env.git = Some(SIM_GIT.into());
    let go = |cmd: &FlashCmd, typed: &str| {
        if sh.h.line() != Line::Off {
            settle(&sh);
        }
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut port = sh.port(|_, _| {});
        let code = run_on_gated(
            cmd,
            &mut port,
            gate0,
            &env,
            &mut Cursor::new(typed.as_bytes().to_vec()),
            &mut out,
            &mut err,
        );
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    };
    let (c1, out, _) = go(&bargs(), "");
    assert_eq!(c1, 0);
    let bundle = PathBuf::from(
        out.lines()
            .find_map(|l| l.strip_prefix("backup saved: "))
            .unwrap(),
    );
    let name = bundle.file_name().unwrap().to_str().unwrap().to_string();
    let w = |dry: bool| {
        FlashCmd::Write(WriteArgs {
            port: "sim".into(),
            any_cable: false,
            slow_cable: false,
            image: img.clone(),
            manifest: None,
            backup: false,
            use_backup: Some(bundle.clone()),
            data_flash: false,
            dry_run: dry,
            yes: false,
            expect_plan: None,
            accept_clear_transmit: false,
        })
    };
    let (_, out, _) = go(&w(true), "");
    let n: usize = out
        .split("plan: ")
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|s| s.parse().ok())
        .unwrap();
    let (c2, _, err) = go(&w(false), &format!("use {name}\nwrite {n}\n"));
    (c1, c2, err)
}

#[test]
fn real_checked_flow_logs_every_op() {
    let d = scratch("real");
    let data = d.join("data");
    let (c1, c2, err) = flow(
        &data,
        Gate0::RealChecked {
            recovery_only: false,
        },
    );
    assert_eq!((c1, c2), (0, 0), "{err}");
    let text = std::fs::read_to_string(data.join("bench.jsonl")).unwrap();
    let lines: Vec<BenchLine> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    for op in ["INFO", "SUMS", "READ", "WRITE", "RESTART"] {
        assert!(lines.iter().any(|l| l.op == op), "no {op} in\n{text}");
    }
    assert!(lines.iter().any(|l| l.command == "backup"), "{text}");
    assert!(lines.iter().any(|l| l.command == "write"));
    assert!(lines.iter().all(|l| l.entry == "debug-link"));
    assert!(lines.iter().all(|l| l.uid.is_some()), "{text}");
    assert!(
        lines.iter().all(|l| l.git.as_deref() == Some(SIM_GIT)),
        "{text}"
    );
    // outermost ops only: nothing logged from inside a READ's verify, so the sector totals do not overlap
    let read: u32 = lines
        .iter()
        .filter(|l| l.op == "READ")
        .map(|l| l.sectors)
        .sum();
    assert!(read > 0);
    assert!(
        lines
            .iter()
            .all(|l| l.at.ends_with('Z') && l.at.len() == 20)
    );
    let w: u32 = lines
        .iter()
        .filter(|l| l.op == "WRITE")
        .map(|l| l.sectors)
        .sum();
    assert!(w > 0);
}

#[test]
fn bench_log_unwritable_warns_once() {
    let d = scratch("unwritable");
    let data = d.join("data");
    // a directory where the file should be: every append fails
    std::fs::create_dir_all(data.join("bench.jsonl")).unwrap();
    let (c1, c2, err) = flow(
        &data,
        Gate0::RealChecked {
            recovery_only: false,
        },
    );
    assert_eq!((c1, c2), (0, 0), "the flash still runs: {err}");
    let n = err.lines().filter(|l| l.contains("bench log")).count();
    assert_eq!(n, 1, "{err}");
}

#[test]
fn sim_never_writes_bench() {
    let d = scratch("sim");
    let data = d.join("data");
    let (c1, c2, _) = flow(&data, Gate0::Simulator);
    assert_eq!((c1, c2), (0, 0));
    assert!(!data.join("bench.jsonl").exists());
}

fn bin(home: &Path, args: &[&str]) -> (i32, String, String) {
    let o = isolated::bin_at(home).args(args).output().unwrap();
    (
        o.status.code().unwrap(),
        String::from_utf8(o.stdout).unwrap(),
        String::from_utf8(o.stderr).unwrap(),
    )
}

#[test]
fn flash_bench_cli_prints_summary() {
    let d = scratch("cli");
    let (code, out, err) = bin(&d, &["flash", "bench"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("no bench log yet"), "{out}");

    let data = d.join(format!(".local/share/{}", rf_tui::data_dir::NAME));
    std::fs::create_dir_all(&data).unwrap();
    append(&data.join("bench.jsonl"), &line("WRITE", 10, 4200)).unwrap();
    let (code, out, err) = bin(&d, &["flash", "bench"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("WRITE") && out.contains("0.42 s/sector"),
        "{out}"
    );
}

#[test]
fn rom_wait_is_summarised_apart_from_the_per_sector_figures() {
    let s = summary(&[line("WRITE", 10, 4200), line("ROM-WAIT", 0, 30_000)]);
    let (ops, waits) = s.split_once("waits (include the operator)").expect(&s);
    assert!(!ops.contains("ROM-WAIT"), "{s}");
    assert!(
        waits.contains("ROM-WAIT") && waits.contains("30.0 s"),
        "{s}"
    );
    assert!(!waits.contains("s/sector"), "{s}");
}
