//! `rf-tui flash ...` (stage 6 Task 6): the binary for what needs no radio and for `--port sim` (one fresh simulated
//! radio per process, `HOME` a scratch dir so backups and the journal land there), and the library entry
//! (`flash_cmd::run_on`, what the binary runs) with one radio carried from command to command for the flows that need
//! the radio's state to persist: write then restore, a cut then recovery.
//!
//! Synthetic images only (`dm32_sim::synthetic_app`).

#[path = "common/bin.rs"]
mod isolated;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dm32_flash::image::dev_build_manifest;
use dm32_sim::{Line, SimConfig, SimHandle, synthetic_app};
use rf_tui::flash_cmd::{
    BackupArgs, FlashCmd, RecoverArgs, RestoreArgs, VerifyArgs, WriteArgs, run_on, sim_env,
};
use rf_tui::gates::flash::{EXIT_NOT_CONFIRMED_AFTER, NOT_THE_SIMULATOR, POWER_CYCLE};
use rf_tui::gates::{EXIT_NOT_CONFIRMED, EXIT_REFUSED, EXIT_USAGE, EXIT_WRITE_FAILED};

#[path = "common/sim_ports.rs"]
mod sim_ports;
use sim_ports::{NotSimPort, Shared};

const APP: usize = 0xC000;
const SECTOR: usize = 4096;
const NEW_GIT: &str = "deadbee1";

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
    let d = std::env::temp_dir().join(format!("dm32-flashcmd-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Scratch(d)
}

/// What the binary printed.
struct Out {
    code: i32,
    out: String,
    err: String,
}

impl std::fmt::Debug for Out {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "code {}\n--- out\n{}--- err\n{}",
            self.code, self.out, self.err
        )
    }
}

/// The binary with `HOME` at `home` (the data dir is `HOME/.local/share/rf-tui`) and no scripted-write variable.
fn bin(home: &Path, args: &[&str]) -> Out {
    let o = isolated::bin_at(home)
        .args(args)
        .env_remove("RFTUI_ALLOW_SCRIPTED_WRITE")
        .output()
        .unwrap();
    Out {
        code: o.status.code().unwrap(),
        out: String::from_utf8(o.stdout).unwrap(),
        err: String::from_utf8(o.stderr).unwrap(),
    }
}

fn file(dir: &Path, name: &str, bytes: &[u8]) -> String {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p.to_str().unwrap().to_string()
}

fn plan_hash(text: &str) -> String {
    let h = text
        .lines()
        .find_map(|l| l.strip_prefix("plan hash "))
        .unwrap_or_else(|| panic!("no plan hash in:\n{text}"));
    assert_eq!(h.len(), 64, "{h}");
    h.to_string()
}

fn data_dir(home: &Path) -> PathBuf {
    home.join(format!(".local/share/{}", rf_tui::data_dir::NAME))
}

// --- the binary ---

/// Every flash subcommand on a port that is not `sim` (stage 7a): gate 0 checks the cable's USB ID before the port is
/// opened. None of these ports is listed as the DM-32's cable (they do not exist), so each is refused with exit 3, the
/// cable's ID named, before it is opened (opening a port that does not exist would say "no such port"), and no file is
/// read (the files do not exist either). No test opens a serial device.
#[test]
fn real_port_refused_for_every_flash_command() {
    let h = scratch("real");
    // ports that can't exist anywhere, so none can be listed as a cable (nor opened, were the check to fail)
    for port in ["/nonexistent/cu.usbserial-0", "simulator", "sim2"] {
        for args in [
            vec!["flash", "backup", "--port", port],
            vec!["flash", "backup", "--port", port, "--data-flash"],
            vec!["flash", "write", "--port", port, "/nonexistent/image.bin"],
            vec![
                "flash",
                "write",
                "--port",
                port,
                "/nonexistent/image.bin",
                "--backup",
                "--yes",
            ],
            vec![
                "flash",
                "restore",
                "--port",
                port,
                "/nonexistent/bundle.zip",
            ],
            vec!["flash", "recover", "--port", port, "/nonexistent/image.bin"],
            vec!["flash", "verify", "--port", port, "/nonexistent/image.bin"],
        ] {
            let r = bin(&h, &args);
            assert_eq!(r.code, EXIT_REFUSED, "{args:?}: {r:?}");
            assert!(r.err.contains("1a86:7523"), "{args:?}: {r:?}");
            assert!(r.err.contains("--any-cable"), "{args:?}: {r:?}");
            assert!(r.err.contains("Nothing was sent"), "{args:?}: {r:?}");
            assert!(
                !r.err.contains("no such port"),
                "not opened: {args:?}: {r:?}"
            );
            assert!(!r.err.contains("stage 7"), "{args:?}: {r:?}");
            assert!(r.out.is_empty(), "{args:?}: {r:?}");
        }
    }
    // nothing was created: no backups, no journal
    assert!(!data_dir(&h).exists());
}

/// The gate's own check stands behind the CLI's: the simulator's library entry (gate 0 `Simulator`) handed a transport
/// that is not the simulator refuses it for every subcommand, with `--yes` and an `--expect-plan` too.
#[test]
fn gate_refuses_a_real_transport_behind_the_cli() {
    let d = scratch("gate");
    let img = file(&d, "i.bin", &synthetic_app(NEW_GIT, 0x4000, 1));
    let sh = Shared::new(SimConfig::firmware_dm32());
    let hash = "0".repeat(64);
    let p = |s: &str| PathBuf::from(s);
    let cmds = [
        FlashCmd::Backup(BackupArgs {
            port: "sim".into(),
            any_cable: false,
            via_rom: false,
            slow_cable: false,
            data_flash: false,
            out: None,
        }),
        FlashCmd::Write(WriteArgs {
            port: "sim".into(),
            any_cable: false,
            slow_cable: false,
            image: p(&img),
            manifest: None,
            backup: true,
            use_backup: None,
            data_flash: false,
            dry_run: false,
            yes: true,
            expect_plan: Some(hash.clone()),
            accept_clear_transmit: false,
        }),
        FlashCmd::Restore(RestoreArgs {
            port: "sim".into(),
            any_cable: false,
            slow_cable: false,
            bundle: p(&img),
            backup: true,
            use_backup: None,
            dry_run: false,
            yes: true,
            expect_plan: Some(hash.clone()),
            accept_unproven: false,
            accept_clear_transmit: false,
        }),
        FlashCmd::Recover(RecoverArgs {
            port: "sim".into(),
            any_cable: false,
            slow_cable: false,
            file: p(&img),
            manifest: None,
            use_backup: Some(p(&img)),
            dry_run: false,
            yes: true,
            expect_plan: Some(hash.clone()),
            accept_unproven: false,
            accept_clear_transmit: false,
        }),
        FlashCmd::Verify(VerifyArgs {
            port: "sim".into(),
            any_cable: false,
            image: p(&img),
            manifest: None,
        }),
    ];
    for cmd in &cmds {
        let mut port = NotSimPort(sh.port(|_, _| {}));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_on(
            cmd,
            &mut port,
            &sim_env(d.join("data")),
            &mut Cursor::new(Vec::new()),
            &mut out,
            &mut err,
        );
        let err = String::from_utf8(err).unwrap();
        assert_eq!(code, EXIT_USAGE, "{err}");
        assert!(err.contains(NOT_THE_SIMULATOR), "{err}");
    }
    assert!(sh.h.stub_frames().is_empty(), "nothing was sent");
}

#[test]
fn check_reports_image_facts() {
    let d = scratch("check");
    let home = scratch("check-home");
    // 0x5100 bytes: 6 sectors, the last one part
    let img = synthetic_app(NEW_GIT, 0x5100, 3);
    let path = file(&d, "fw.bin", &img);
    let r = bin(&home, &["flash", "check", &path]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.out.contains(&format!("{} bytes", img.len())), "{r:?}");
    assert!(r.out.contains("6 sectors"), "{r:?}");
    assert!(r.out.contains(&format!("git: {NEW_GIT}")), "{r:?}");
    assert!(
        r.out
            .contains("manifest: no manifest (built from the image)"),
        "{r:?}"
    );
    assert!(r.out.contains("accepted"), "{r:?}");
    // a supplied manifest is labelled as such
    let m = serde_json::to_vec(&dev_build_manifest(&img)).unwrap();
    let mpath = file(&d, "fw.json", &m);
    let r = bin(&home, &["flash", "check", &path, "--manifest", &mpath]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.out.contains("manifest: manifest (supplied"), "{r:?}");
    assert!(!r.out.contains("no manifest"), "{r:?}");
    // no git string in the image: said plainly
    let mut nogit = img.clone();
    nogit[0x300..0x340].fill(0x5A);
    let r = bin(&home, &["flash", "check", &file(&d, "nogit.bin", &nogit)]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(
        r.out
            .contains("git: none: identity can't be checked after a write"),
        "{r:?}"
    );
    // check opened no port and made no data dir
    assert!(!data_dir(&home).exists());
}

/// A refused image prints every reason, not only the first, and exits 3.
#[test]
fn check_prints_every_refusal() {
    let d = scratch("check-bad");
    let home = scratch("check-bad-home");
    // too big for the application area AND another radio's (no DM-32 board string)
    let mut img = synthetic_app(NEW_GIT, 0xDC000, 4);
    img.push(0x55);
    img[0x200..0x208].copy_from_slice(b"RT10\0\0\0\0");
    let r = bin(&home, &["flash", "check", &file(&d, "big.bin", &img)]);
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert!(r.out.contains("refused"), "{r:?}");
    assert!(r.err.contains("application area holds at most"), "{r:?}");
    assert!(r.err.contains("not for the DM-32UV"), "{r:?}");
    // a stock file
    let mut stock = synthetic_app(NEW_GIT, 0x4000, 5);
    stock[..9].copy_from_slice(b"BFUV32-V2");
    let r = bin(&home, &["flash", "check", &file(&d, "stock.bin", &stock)]);
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("stock firmware"), "{r:?}");
    // a file that is not there
    let r = bin(&home, &["flash", "check", "/nonexistent/fw.bin"]);
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
}

/// Each subcommand's help names its exit codes, the typed words, the scripted flags, that the backup is mandatory,
/// and that DMR voice is off until restart once the loader has run.
#[test]
fn help_documents_each_subcommand() {
    let h = scratch("help");
    for sub in ["check", "backup", "write", "restore", "recover", "verify"] {
        let r = bin(&h, &["flash", sub, "--help"]);
        assert_eq!(r.code, 0, "{sub}: {r:?}");
        assert!(r.out.contains("Exit codes:"), "{sub}: {}", r.out);
    }
    for sub in ["write", "restore", "recover"] {
        let r = bin(&h, &["flash", sub, "--help"]);
        for needle in [
            "`write N`",
            "use NAME",
            "RFTUI_ALLOW_SCRIPTED_WRITE=1",
            "--yes --expect-plan",
            "DMR voice is off until the radio restarts",
            "1a86:7523",
            "--any-cable",
            "nothing answered on the debug link",
        ] {
            assert!(r.out.contains(needle), "{sub}: {needle:?} in\n{}", r.out);
        }
    }
    for sub in ["write", "restore"] {
        let r = bin(&h, &["flash", sub, "--help"]);
        assert!(r.out.contains("The backup is mandatory"), "{sub}");
        assert!(r.out.contains("`restore\nNAME`") || r.out.contains("restore NAME"));
    }
    let r = bin(&h, &["flash", "backup", "--help"]);
    assert!(
        r.out.contains("DMR voice is off until the radio restarts"),
        "{}",
        r.out
    );
    let r = bin(&h, &["flash", "write", "--help"]);
    for code in ["  0 ", "  2 ", "  3 ", "  5 ", "  6 ", "  7 "] {
        assert!(r.out.contains(code), "{code:?} in\n{}", r.out);
    }
    assert!(
        r.out.contains("failure before the first sector"),
        "{}",
        r.out
    );
    assert!(r.out.contains("flash verify"), "{}", r.out);
    for sub in ["write", "restore", "recover"] {
        let r = bin(&h, &["flash", sub, "--help"]);
        assert!(r.out.contains("--accept-unproven"), "{sub}: {}", r.out);
    }
    let r = bin(&h, &["flash", "recover", "--help"]);
    for needle in [
        "--use-backup",
        "another power cycle",
        "switch the radio off",
    ] {
        assert!(r.out.contains(needle), "{needle:?} in\n{}", r.out);
    }
    let r = bin(&h, &["flash", "verify", "--help"]);
    for code in ["  0 ", "  2 ", "  3 ", "  7 "] {
        assert!(r.out.contains(code), "verify {code:?} in\n{}", r.out);
    }
}

/// A dry run on the simulator: the plan, its hash and an estimate, nothing written; the same plan on a second fresh
/// radio has the same hash; the restart is announced with the time to wait.
#[test]
fn dry_run_plan_and_hash() {
    let d = scratch("dry");
    let img = file(&d, "fw.bin", &synthetic_app(NEW_GIT, 0x8000, 6));
    let (h1, h2) = (scratch("dry-h1"), scratch("dry-h2"));
    let args = [
        "flash",
        "write",
        "--port",
        "sim",
        &img,
        "--backup",
        "--dry-run",
    ];
    let r1 = bin(&h1, &args);
    assert_eq!(r1.code, 0, "{r1:?}");
    assert!(r1.out.contains("plan: "), "{r1:?}");
    assert!(r1.out.contains("sectors differ"), "{r1:?}");
    assert!(r1.out.contains(", about "), "ETA: {r1:?}");
    assert!(
        r1.out.contains(&format!("git={NEW_GIT}")),
        "what VERSION must say: {r1:?}"
    );
    assert!(
        r1.err.contains(
            "the radio is restarting (the loader had parked its DMR codec); wait about 10 s"
        ),
        "{r1:?}"
    );
    let r2 = bin(&h2, &args);
    assert_eq!(plan_hash(&r1.out), plan_hash(&r2.out));
    // a dry run changes no flash, so its sim was never written: no journal; the backup it made is there
    assert!(!data_dir(&h1).join("flash-journal.json").exists());
    assert_eq!(
        std::fs::read_dir(data_dir(&h1).join("radios/11111111-22222222-33333333/backups"))
            .unwrap()
            .count(),
        1
    );
    // no backup route: refused before anything is sent
    let r = bin(
        &scratch("dry-h3"),
        &["flash", "write", "--port", "sim", &img, "--dry-run"],
    );
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("nothing was written"), "{r:?}");
}

/// The scripted write: `--yes` needs the hash a dry run showed; a wrong one writes nothing; a malformed one is a usage
/// error. (`--yes` on a real port is refused at the CLI, above, and again by the gate.)
#[test]
fn scripted_write_needs_hash_and_env() {
    let d = scratch("script");
    let home = scratch("script-home");
    let img = file(&d, "fw.bin", &synthetic_app(NEW_GIT, 0x8000, 7));
    let r = bin(&home, &["flash", "backup", "--port", "sim"]);
    assert_eq!(r.code, 0, "{r:?}");
    let bundle = r
        .out
        .lines()
        .find_map(|l| l.strip_prefix("backup saved: "))
        .unwrap()
        .to_string();
    let base = [
        "flash",
        "write",
        "--port",
        "sim",
        &img,
        "--use-backup",
        &bundle,
    ];
    let with = |extra: &[&str]| -> Vec<String> {
        base.iter()
            .chain(extra)
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    let run = |extra: &[&str]| {
        let v = with(extra);
        let a: Vec<&str> = v.iter().map(String::as_str).collect();
        bin(&home, &a)
    };
    let dry = run(&["--dry-run"]);
    assert_eq!(dry.code, 0, "{dry:?}");
    let hash = plan_hash(&dry.out);
    // malformed hash: usage error, nothing sent
    let r = run(&["--yes", "--expect-plan", "abc"]);
    assert_eq!(r.code, EXIT_USAGE, "{r:?}");
    assert!(r.err.contains("64 hex digits"), "{r:?}");
    // a hash that is not the plan's: refused, nothing written
    let r = run(&["--yes", "--expect-plan", &"0".repeat(64)]);
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert!(!data_dir(&home).join("flash-journal.json").exists());
    // piped input is no typed answer: the plan is shown, nothing written, exit 0
    let r = run(&[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(!r.out.contains("written and verified"), "{r:?}");
    // the right hash: written and verified; the simulated DM-32UV stays silent after the loader's reset (as the real
    // one does every time), so the command asks for a power cycle and `flash verify` and exits 7
    let r = run(&["--yes", "--expect-plan", &hash]);
    assert_eq!(r.code, EXIT_NOT_CONFIRMED_AFTER, "{r:?}");
    assert!(r.out.contains("verified all"), "{r:?}");
    assert!(r.err.contains(POWER_CYCLE), "{r:?}");
    assert!(r.err.contains("write: sector 0x"), "progress: {r:?}");
    assert!(!data_dir(&home).join("flash-journal.json").exists());
}

/// A write cut by the power (`sim:cut=N`) leaves a journal and exits 6; `flash recover` (a fresh simulated radio, which
/// holds the old image again) finishes it through the boot ROM and removes the journal.
#[test]
fn recover_after_a_cut_through_the_binary() {
    let d = scratch("rec");
    let home = scratch("rec-home");
    let img = file(&d, "fw.bin", &synthetic_app(NEW_GIT, 0x8000, 8));
    let r = bin(&home, &["flash", "recover", "--port", "sim", &img]);
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("nothing to recover"), "{r:?}");
    assert!(
        r.err.contains("--use-backup BUNDLE"),
        "a flag recover takes: {r:?}"
    );
    let r = bin(
        &home,
        &[
            "flash",
            "write",
            "--port",
            "sim:cut=2",
            &img,
            "--backup",
            "--yes",
        ],
    );
    assert_eq!(r.code, EXIT_WRITE_FAILED, "{r:?}");
    assert!(data_dir(&home).join("flash-journal.json").exists());
    assert!(
        r.err
            .contains(&format!("rf-tui flash recover --port sim:cut=2 {img}")),
        "the real next command: {r:?}"
    );
    let dry = bin(
        &home,
        &["flash", "recover", "--port", "sim", &img, "--dry-run"],
    );
    assert_eq!(dry.code, 0, "{dry:?}");
    assert!(
        dry.out.contains("recovering the interrupted write"),
        "{dry:?}"
    );
    let hash = plan_hash(&dry.out);
    let r = bin(
        &home,
        &[
            "flash",
            "recover",
            "--port",
            "sim",
            &img,
            "--yes",
            "--expect-plan",
            &hash,
        ],
    );
    assert_eq!(
        r.code, EXIT_NOT_CONFIRMED_AFTER,
        "silent after the reset: {r:?}"
    );
    // the old "switch the radio off, then on now" line contradicted the prompts (final review): the prompts stand
    assert!(r.err.contains("goes through the radio's boot ROM"), "{r:?}");
    assert!(r.err.contains(dm32_flash::handoff::SWITCH_OFF), "{r:?}");
    assert!(r.err.contains(POWER_CYCLE), "{r:?}");
    assert!(!data_dir(&home).join("flash-journal.json").exists());
    // an unknown simulator option is a usage error
    let r = bin(&home, &["flash", "backup", "--port", "sim:nonsense"]);
    assert_eq!(r.code, EXIT_USAGE, "{r:?}");
}

#[test]
fn backup_out_copies_and_never_overwrites() {
    let d = scratch("out");
    let home = scratch("out-home");
    let to = d.join("copy.zip");
    let to_s = to.to_str().unwrap();
    let r = bin(&home, &["flash", "backup", "--port", "sim", "--out", to_s]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(to.exists());
    assert!(r.out.contains("copied to "), "{r:?}");
    let before = std::fs::read(&to).unwrap();
    let r = bin(&home, &["flash", "backup", "--port", "sim", "--out", to_s]);
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert_eq!(std::fs::read(&to).unwrap(), before, "never overwritten");
}

// --- the library entry, one radio carried from command to command ---

/// What the operator does after "wait about 10 s": wait (in real time, which the sim's clock follows) until
/// RadioFoundry runs again after the restart a command left it in. Not for a radio that is off.
fn settle(sh: &Shared) {
    use dm32_proto::transport::Transport;
    let mut p = sh.port(|_, _| {});
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut buf = [0u8; 256];
    while sh.h.line() != Line::Firmware && std::time::Instant::now() < until {
        let _ = p.read(&mut buf, std::time::Duration::from_millis(5));
    }
}

fn run_lib(sh: &Shared, cmd: &FlashCmd, data: &Path, typed: &str, boot_rom: bool) -> Out {
    if !boot_rom && sh.h.line() != Line::Off {
        settle(sh);
    }
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut off = boot_rom;
    let mut port = sh.port_with_read(
        |_, _| {},
        move |h| {
            if std::mem::take(&mut off) {
                h.power_cycle();
            }
        },
    );
    let code = run_on(
        cmd,
        &mut port,
        &sim_env(data.to_path_buf()),
        &mut Cursor::new(typed.as_bytes().to_vec()),
        &mut out,
        &mut err,
    );
    Out {
        code,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

fn wargs(img: &Path) -> WriteArgs {
    WriteArgs {
        port: "sim".into(),
        any_cable: false,
        slow_cable: false,
        image: img.to_path_buf(),
        manifest: None,
        backup: true,
        use_backup: None,
        data_flash: false,
        dry_run: false,
        yes: false,
        expect_plan: None,
        accept_clear_transmit: false,
    }
}

fn want_after(old: &[u8], image: &[u8]) -> Vec<u8> {
    let mut w = old.to_vec();
    let end = APP + image.len().div_ceil(SECTOR) * SECTOR;
    w[APP..end].fill(0xFF);
    w[APP..APP + image.len()].copy_from_slice(image);
    w
}

fn restarted(h: &SimHandle) {
    assert_eq!(h.line(), Line::Firmware, "the radio runs again");
}

/// The whole flow on one radio: backup, a dry run, the write with the typed `write N`, restart, identity matched; then
/// the restore of the backup (typed), which puts the old application back.
#[test]
fn full_flow_backup_write_restore() {
    let d = scratch("flow");
    let data = d.join("data");
    let sh = Shared::new(SimConfig::firmware_dm32());
    let old = sh.h.program_flash();
    let img_bytes = synthetic_app(NEW_GIT, 0x8000, 9);
    let img = d.join("fw.bin");
    std::fs::write(&img, &img_bytes).unwrap();

    let b = FlashCmd::Backup(BackupArgs {
        port: "sim".into(),
        any_cable: false,
        via_rom: false,
        slow_cable: false,
        data_flash: false,
        out: None,
    });
    let r = run_lib(&sh, &b, &data, "", false);
    assert_eq!(r.code, 0, "{r:?}");
    let bundle = PathBuf::from(
        r.out
            .lines()
            .find_map(|l| l.strip_prefix("backup saved: "))
            .unwrap(),
    );
    assert!(r.err.contains("wait about 10 s"), "{r:?}");

    // dry run: nothing written
    let mut w = wargs(&img);
    w.backup = false;
    w.use_backup = Some(bundle.clone());
    w.dry_run = true;
    let r = run_lib(&sh, &FlashCmd::Write(w), &data, "", false);
    assert_eq!(r.code, 0, "{r:?}");
    let n: usize = r
        .out
        .split("plan: ")
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("{r:?}"));
    assert_eq!(sh.h.program_flash(), old, "a dry run writes nothing");
    assert!(r.err.contains("wait about 10 s"), "{r:?}");

    // a wrong typed answer: exit 5, nothing written
    let mut w = wargs(&img);
    w.backup = false;
    w.use_backup = Some(bundle.clone());
    let name = bundle.file_name().unwrap().to_str().unwrap();
    let r = run_lib(&sh, &FlashCmd::Write(w), &data, "use nope\n", false);
    assert_eq!(r.code, EXIT_NOT_CONFIRMED, "{r:?}");
    assert_eq!(sh.h.program_flash(), old);

    // the real thing: typed `use NAME`, then `write N`
    let mut w = wargs(&img);
    w.backup = false;
    w.use_backup = Some(bundle.clone());
    let typed = format!("use {name}\nwrite {n}\n");
    let r = run_lib(&sh, &FlashCmd::Write(w), &data, &typed, false);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.out.contains("identity matched"), "{r:?}");
    assert!(r.err.contains("write: sector 0x"), "progress lines: {r:?}");
    assert!(r.err.contains(&format!("/{n})")), "progress of {n}: {r:?}");
    assert_eq!(sh.h.program_flash(), want_after(&old, &img_bytes));
    restarted(&sh.h);

    // restore the backup, with a fresh backup of the radio as it is now as the backup gate: the old application is back
    let mut ra = RestoreArgs {
        port: "sim".into(),
        any_cable: false,
        slow_cable: false,
        bundle: bundle.clone(),
        backup: true,
        use_backup: None,
        dry_run: false,
        yes: false,
        expect_plan: None,
        accept_unproven: false,
        accept_clear_transmit: false,
    };
    let dry = {
        ra.dry_run = true;
        run_lib(&sh, &FlashCmd::Restore(ra.clone()), &data, "", false)
    };
    assert_eq!(dry.code, 0, "{dry:?}");
    ra.dry_run = false;
    // the bundle carries this radio's chip UID, so no `restore NAME` is asked: the plan's `write N` is
    let n = plan_n(&dry.out);
    let r2 = run_lib(
        &sh,
        &FlashCmd::Restore(ra.clone()),
        &data,
        &format!("write {n}\n"),
        false,
    );
    assert_eq!(r2.code, 0, "{r2:?}");
    assert_eq!(sh.h.program_flash(), old, "restored");
    restarted(&sh.h);
}

fn plan_n(out: &str) -> usize {
    out.split("plan: ")
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("no plan in\n{out}"))
}

/// One radio: a write cut at a sector, then `flash recover` through the boot ROM on the same radio: the flash
/// converges to the image, the journal goes, identity matches.
#[test]
fn recover_flow_on_one_radio() {
    let d = scratch("recflow");
    let data = d.join("data");
    let sh = Shared::new(SimConfig::firmware_dm32());
    let old = sh.h.program_flash();
    let img_bytes = synthetic_app(NEW_GIT, 0x8000, 10);
    let img = d.join("fw.bin");
    std::fs::write(&img, &img_bytes).unwrap();
    sh.h.arm_power_cut_after_writes(3);
    let mut w = wargs(&img);
    w.yes = true;
    let r = run_lib(&sh, &FlashCmd::Write(w), &data, "", false);
    assert_eq!(r.code, EXIT_WRITE_FAILED, "{r:?}");
    assert!(data.join("flash-journal.json").exists());
    assert_eq!(sh.h.line(), Line::Off);
    let rec = FlashCmd::Recover(RecoverArgs {
        port: "sim".into(),
        any_cable: false,
        slow_cable: false,
        file: img.clone(),
        manifest: None,
        use_backup: None,
        dry_run: false,
        yes: true,
        expect_plan: None,
        accept_unproven: false,
        accept_clear_transmit: false,
    });
    let r = run_lib(&sh, &rec, &data, "", true);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.out.contains("recovering the interrupted write"), "{r:?}");
    assert!(r.out.contains("identity matched"), "{r:?}");
    assert_eq!(sh.h.program_flash(), want_after(&old, &img_bytes));
    assert!(!data.join("flash-journal.json").exists());
    // recover again: nothing recorded
    let r = run_lib(&sh, &rec, &data, "", true);
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("nothing to recover"), "{r:?}");
}

// --- the final fix wave ---

fn silent() -> SimConfig {
    let mut c = SimConfig::firmware_dm32();
    c.faults.silent_after_reset = true;
    c
}

/// Review I1: the DM-32UV stays silent after the loader's reset (`c7000ui.js:1309`, "every time"). The whole flow on
/// such a radio: the write exits 7 asking for a power cycle and `flash verify`; after the power cycle `flash verify`
/// finds the image's git and the codec, exit 0.
#[test]
fn silent_radio_write_power_cycle_then_verify() {
    let d = scratch("silent");
    let data = d.join("data");
    let sh = Shared::new(silent());
    let old = sh.h.program_flash();
    let img_bytes = synthetic_app(NEW_GIT, 0x8000, 20);
    let img = d.join("fw.bin");
    std::fs::write(&img, &img_bytes).unwrap();
    let mut w = wargs(&img);
    w.yes = true;
    let r = run_lib(&sh, &FlashCmd::Write(w), &data, "", false);
    assert_eq!(r.code, EXIT_NOT_CONFIRMED_AFTER, "{r:?}");
    assert!(r.err.contains("rf-tui flash verify --port"), "{r:?}");
    assert_eq!(sh.h.program_flash(), want_after(&old, &img_bytes));
    sh.h.power_cycle();
    let v = FlashCmd::Verify(VerifyArgs {
        port: "sim".into(),
        any_cable: false,
        image: img.clone(),
        manifest: None,
    });
    let r = run_lib(&sh, &v, &data, "", false);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.out.contains("identity matched"), "{r:?}");
}

/// Review I2: a write that fails part way with the radio powered leaves the loader running. The same command again
/// says exactly what to do (here: run it without --backup, the journal's backup stands); then it attaches to the
/// running loader and converges.
#[test]
fn a_failed_write_rerun_attaches_and_converges() {
    let d = scratch("rerun");
    let data = d.join("data");
    let sh = Shared::new(SimConfig::firmware_dm32());
    let old = sh.h.program_flash();
    let img_bytes = synthetic_app(NEW_GIT, 0x8000, 21);
    let img = d.join("fw.bin");
    std::fs::write(&img, &img_bytes).unwrap();
    sh.h.arm_bad_writes(dm32_sim::BadWrite { after: 0, count: 3 });
    let mut w = wargs(&img);
    w.yes = true;
    let r = run_lib(&sh, &FlashCmd::Write(w.clone()), &data, "", false);
    assert_eq!(r.code, EXIT_WRITE_FAILED, "{r:?}");
    assert_eq!(sh.h.line(), Line::Stub, "the loader still runs");
    assert!(r.err.contains("run the same command again"), "{r:?}");
    assert!(
        r.err.contains(&format!(
            "rf-tui flash recover --port sim {}",
            img.display()
        )),
        "{r:?}"
    );
    // the same command: --backup on an unfinished write is refused, and the message says what to run
    let r = run_lib(&sh, &FlashCmd::Write(w.clone()), &data, "", false);
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("Run it again without --backup"), "{r:?}");
    // as told: it attaches to the loader still running and converges
    w.backup = false;
    let r = run_lib(&sh, &FlashCmd::Write(w), &data, "", false);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.out.contains("through a loader left running"), "{r:?}");
    assert_eq!(sh.h.program_flash(), want_after(&old, &img_bytes));
    assert!(!data.join("flash-journal.json").exists());
}

/// Review I3: a half-written radio with no journal (cut, then the journal lost) is recovered through the CLI with
/// `flash recover --use-backup BUNDLE` and the typed `use NAME`; without the flag it is refused, naming the flag.
#[test]
fn recover_without_a_journal_with_use_backup() {
    let d = scratch("nojournal");
    let data = d.join("data");
    let sh = Shared::new(SimConfig::firmware_dm32());
    let old = sh.h.program_flash();
    let b = run_lib(
        &sh,
        &FlashCmd::Backup(BackupArgs {
            port: "sim".into(),
            any_cable: false,
            via_rom: false,
            slow_cable: false,
            data_flash: false,
            out: None,
        }),
        &data,
        "",
        false,
    );
    assert_eq!(b.code, 0, "{b:?}");
    let bundle = PathBuf::from(
        b.out
            .lines()
            .find_map(|l| l.strip_prefix("backup saved: "))
            .unwrap(),
    );
    let img_bytes = synthetic_app(NEW_GIT, 0x8000, 22);
    let img = d.join("fw.bin");
    std::fs::write(&img, &img_bytes).unwrap();
    sh.h.arm_power_cut_after_writes(2);
    let mut w = wargs(&img);
    w.backup = false;
    w.use_backup = Some(bundle.clone());
    w.yes = true;
    let r = run_lib(&sh, &FlashCmd::Write(w), &data, "", false);
    assert_eq!(r.code, EXIT_WRITE_FAILED, "{r:?}");
    std::fs::remove_file(data.join("flash-journal.json")).unwrap();
    let mut rec = RecoverArgs {
        port: "sim".into(),
        any_cable: false,
        slow_cable: false,
        file: img.clone(),
        manifest: None,
        use_backup: None,
        dry_run: false,
        yes: false,
        expect_plan: None,
        accept_unproven: false,
        accept_clear_transmit: false,
    };
    let r = run_lib(&sh, &FlashCmd::Recover(rec.clone()), &data, "", true);
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("--use-backup BUNDLE"), "{r:?}");
    // with the override: a dry run for the plan's size, then the typed words
    rec.use_backup = Some(bundle.clone());
    rec.dry_run = true;
    let dry = run_lib(&sh, &FlashCmd::Recover(rec.clone()), &data, "", true);
    assert_eq!(dry.code, 0, "{dry:?}");
    assert!(
        dry.err.contains("goes through the radio's boot ROM"),
        "{dry:?}"
    );
    let n = plan_n(&dry.out);
    rec.dry_run = false;
    let name = bundle.file_name().unwrap().to_str().unwrap();
    let r = run_lib(
        &sh,
        &FlashCmd::Recover(rec),
        &data,
        &format!("use {name}\nwrite {n}\n"),
        true,
    );
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(sh.h.program_flash(), want_after(&old, &img_bytes));
    assert!(!data.join("flash-journal.json").exists());
}

// --- stage 7a Task 2: the boot ROM on a real port (`--via-rom`, `--slow-cable`, `sim:latency=MS`) ---

fn saved_bundle(out: &str) -> PathBuf {
    PathBuf::from(
        out.lines()
            .find_map(|l| l.strip_prefix("backup saved: "))
            .unwrap_or_else(|| panic!("no bundle saved in:\n{out}")),
    )
}

/// `flash backup --via-rom`: the loader through the boot ROM (the operator's two prompts, in order), then the normal
/// backup, marked as taken during a recovery.
#[test]
fn via_rom_backup_is_marked_recovery() {
    let home = scratch("via-rom");
    let r = bin(&home, &["flash", "backup", "--via-rom", "--port", "sim"]);
    assert_eq!(r.code, 0, "{r:?}");
    let off = r
        .err
        .find("Switch the radio off now. Keep the cable in.")
        .unwrap_or_else(|| panic!("no off prompt: {r:?}"));
    let on = r
        .err
        .find("Switch it on.")
        .unwrap_or_else(|| panic!("no on prompt: {r:?}"));
    assert!(off < on, "off, then on: {r:?}");
    assert!(r.err.contains("reached through its boot ROM"), "{r:?}");
    let b = saved_bundle(&r.out);
    assert!(
        dm32_flash::bundle::open_bundle(&b)
            .unwrap()
            .meta
            .taken_during_recovery
    );
}

/// Review Focus 5: the backup taken through the boot ROM never satisfies the backup gate.
#[test]
fn via_rom_backup_never_satisfies_gate() {
    let home = scratch("via-rom-gate");
    let d = scratch("via-rom-gate-files");
    let r = bin(&home, &["flash", "backup", "--via-rom", "--port", "sim"]);
    assert_eq!(r.code, 0, "{r:?}");
    let b = saved_bundle(&r.out);
    let img = synthetic_app(NEW_GIT, 0x8000, 31);
    let img = file(&d, "new.bin", &img);
    let r = bin(
        &home,
        &[
            "flash",
            "write",
            "--port",
            "sim",
            &img,
            "--use-backup",
            b.to_str().unwrap(),
        ],
    );
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("taken during a recovery"), "{r:?}");
}

/// When this host's timers are too coarse for slow cable mode: the 95th percentile of 40 sleeps of 2 ms, if it is over
/// 10 ms. The answers go out every 30 ms against the boot ROM's 48 ms window, and the sim follows real time, so a host
/// that sleeps far longer than asked (macOS at background QoS, where a 2 ms sleep takes about 60 ms, as on a busy CI
/// runner) misses the window every time, as a real radio would on that host: that tests the host, not rf-tui.
fn coarse_timers() -> Option<Duration> {
    let mut d: Vec<Duration> = (0..40)
        .map(|_| {
            let t = Instant::now();
            std::thread::sleep(Duration::from_millis(2));
            t.elapsed()
        })
        .collect();
    d.sort();
    Some(d[37]).filter(|p| *p > Duration::from_millis(10))
}

/// `sim:latency=MS`: a cable that carries the host's bytes that late. 60 ms is beyond the boot ROM's 48 ms window, so
/// the answer sent on the greeting is late and the advice is slow cable mode; `--slow-cable` meets the window.
///
/// The sim's clock follows real time, and slow cable mode's answers go out every 30 ms against a 48 ms window: a host
/// thread the scheduler holds back more than about 18 ms between two answers lets the window pass with none arriving,
/// as it would on a real radio. A loaded CI runner does that now and then, so the slow cable run gets up to
/// [`SLOW_CABLE_TRIES`] tries, and a try may miss only in that one way (the ROM started its firmware with the answers
/// sent ahead); anything else fails at once. Missing the window without `--slow-cable` needs no retry: lateness only
/// makes it later. A host whose timers are far too coarse ([`coarse_timers`]) skips the slow cable run.
#[test]
fn slow_cable_through_the_binary() {
    const SLOW_CABLE_TRIES: usize = 3;
    let home = scratch("slow-cable");
    let r = bin(
        &home,
        &["flash", "backup", "--via-rom", "--port", "sim:latency=60"],
    );
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("--slow-cable"), "{r:?}");
    // a bad latency is a usage error naming the options
    let r = bin(
        &home,
        &["flash", "backup", "--via-rom", "--port", "sim:latency=x"],
    );
    assert_eq!(r.code, EXIT_USAGE, "{r:?}");
    assert!(r.err.contains("latency=MS"), "{r:?}");
    if let Some(p95) = coarse_timers() {
        eprintln!("slow cable mode's load not judged: this host's 2 ms sleeps take {p95:?} (p95)");
        return;
    }
    let mut missed = Vec::new();
    let passed = (0..SLOW_CABLE_TRIES).any(|_| {
        let r = bin(
            &home,
            &[
                "flash",
                "backup",
                "--via-rom",
                "--slow-cable",
                "--port",
                "sim:latency=60",
            ],
        );
        if r.code == 0 {
            return true;
        }
        assert!(
            r.code == EXIT_REFUSED && r.err.contains("sent ahead"),
            "slow cable mode failed other than by a scheduler-late answer: {r:?}"
        );
        missed.push(r);
        false
    });
    assert!(
        passed,
        "slow cable mode missed the window {SLOW_CABLE_TRIES} times: {missed:?}"
    );
}

/// The new flags parse on the commands that have them, and are refused where they mean nothing.
#[test]
fn via_rom_and_slow_cable_flags() {
    let h = scratch("flags");
    for args in [
        vec!["flash", "backup", "--help"],
        vec!["flash", "write", "--help"],
        vec!["flash", "restore", "--help"],
        vec!["flash", "recover", "--help"],
    ] {
        let r = bin(&h, &args);
        assert!(r.out.contains("--slow-cable"), "{args:?}: {}", r.out);
    }
    let r = bin(&h, &["flash", "backup", "--help"]);
    assert!(r.out.contains("--via-rom"), "{}", r.out);
    // --via-rom is backup's alone; --slow-cable is not verify's
    let r = bin(
        &h,
        &["flash", "write", "--via-rom", "--port", "sim", "x.bin"],
    );
    assert_eq!(r.code, EXIT_USAGE, "{r:?}");
    let r = bin(
        &h,
        &["flash", "verify", "--slow-cable", "--port", "sim", "x.bin"],
    );
    assert_eq!(r.code, EXIT_USAGE, "{r:?}");
    // a real port with the new flags: still refused on the cable before the port is opened
    let r = bin(
        &h,
        &[
            "flash",
            "backup",
            "--via-rom",
            "--slow-cable",
            "--port",
            "/nonexistent/cu.usbserial-0",
        ],
    );
    assert_eq!(r.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("1a86:7523"), "{r:?}");
}
