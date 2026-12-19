//! The flash gates end to end on the simulated radio (stage 6 Task 5): backup, write, verify, restart, restore and
//! recovery through the boot ROM, run as the binary runs them (`rf_tui::gates::flash`) against `dm32-sim`'s flash
//! side, one radio carrying its state from run to run as one cable would ([`Shared`]).
//!
//! Synthetic images only (`dm32_sim::synthetic_app`: patterned bytes with the board name and a git string). Every run
//! is judged by the radio's whole program flash compared with what it should hold (`SimHandle::program_flash`), never
//! by VERSION alone, and its stub trace is checked: no SUMS or READ of more than 16 sectors, CONFIG before any WRITE,
//! every WRITE inside the program flash's application area and slot, never the data flash.

use std::cell::Cell;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use dm32_flash::bundle::{Calibration, What, open_bundle, write_bundle};
use dm32_flash::handoff::Entry;
use dm32_flash::ops::{After, Identity, RestartTiming};
use dm32_flash::stub::Timing;
use dm32_proto::transport::Transport;
use dm32_sim::{
    BadWrite, Line, RomTiming, SimConfig, SimHandle, StubFrame, synthetic_app,
    synthetic_program_flash,
};
use rf_tui::gates::flash::{
    BackupChoice, EXIT_NOT_CONFIRMED_AFTER, FlashBackupRequest, FlashEnv, FlashRestoreRequest,
    FlashWriteRequest, Flashed, NOT_THE_SIMULATOR, POWER_CYCLE, run_flash_backup,
    run_flash_restore, run_flash_verify, run_flash_write,
};
use rf_tui::gates::real_port::Gate0;
use rf_tui::gates::{EXIT_NOT_CONFIRMED, EXIT_REFUSED, EXIT_USAGE, EXIT_WRITE_FAILED};
use sha2::{Digest, Sha256};

#[path = "common/sim_ports.rs"]
mod sim_ports;
use sim_ports::{NotSimPort, Shared, Swap};

const APP: usize = 0xC000;
const SLOT: usize = 0xE8000;
const SECTOR: usize = 4096;
/// What the simulated radio runs before any write (`SimConfig::firmware_dm32`).
const OLD_GIT: &str = "144fc773";
const NEW_GIT: &str = "deadbee1";

/// A scratch dir under the system's temp dir, removed when the test is done with it (or panics).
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
    let d = std::env::temp_dir().join(format!("dm32-flash-e2e-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Scratch(d)
}

/// The host's waits, short where the sim answers at once (it adds the radio's own time to its clock, never sleeps it);
/// the pause after ENTER still outlasts the radio's 100 ms jump delay, as the real 300 ms does. A WRITE nothing
/// answers (a power cut) costs `write_base` + its wire time, twice.
fn quick() -> Timing {
    Timing {
        header: Duration::from_millis(1000),
        body_base: Duration::from_millis(1000),
        tries: 2,
        retry_pause: Duration::from_millis(1),
        read_first: Duration::from_millis(1000),
        read_next: Duration::from_millis(1000),
        drain_quiet: Duration::from_millis(5),
        drain_limit: Duration::from_millis(200),
        timer_span: Duration::from_millis(60),
        sums_base: Duration::from_millis(1000),
        sums_per: Duration::from_millis(5),
        write_base: Duration::from_millis(100),
        dl_reply: Duration::from_millis(1000),
        dl_tries: 4,
        after_enter: Duration::from_millis(150),
        enter_drain: Duration::from_millis(5),
        hello_within: Duration::from_millis(3000),
        attach_drain: Duration::from_millis(5),
        rom_wait: Duration::from_millis(5000),
        rom_ack: Duration::from_millis(1000),
        rom_repeat: None,
        rom_repeat_after: Duration::from_millis(150),
    }
}

/// The boot ROM's greeting, its measured 48 ms window, and the firmware's start, short.
const ROM: RomTiming = RomTiming {
    greet_ms: 30,
    window_ms: 48,
    boot_ms: 60,
};

fn env(dir: &Path) -> FlashEnv {
    FlashEnv {
        timing: quick(),
        restart: RestartTiming {
            boot_wait: Duration::from_millis(20),
            probe_for: Duration::from_millis(3000),
            reply: Duration::from_millis(300),
        },
        data_dir: dir.to_path_buf(),
        rom_countdown: false,
        git: None,
        radio_family: None,
        timer_probe: rf_tui::timers::sleep_p95,
    }
}

fn cfg() -> SimConfig {
    let mut c = SimConfig::firmware_dm32();
    c.rom = ROM;
    c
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

fn restore_req(bundle: &Path) -> FlashRestoreRequest {
    FlashRestoreRequest {
        bundle: bundle.to_path_buf(),
        entry: Entry::DebugLink,
        // the backup gate outside a recovery: a backup made now (recovery tests set `Neither`)
        backup: BackupChoice::Fresh,
        dry_run: false,
        yes: true,
        allow_scripted: false,
        expect_plan: None,
        accept_unproven: false,
        accept_clear_transmit: false,
        clear_by_typing: false,
    }
}

/// A run's output.
struct Run {
    f: Flashed,
    out: String,
    err: String,
}

/// A port over the shared radio. For a boot ROM entry the radio is switched on (a power cycle) at the port's first
/// read, as the operator switches it on once the tool waits for the greeting: the boot ROM path clears the line before
/// it waits, so a greeting sent earlier would be dropped (on the radio too).
fn port_for(sh: &Shared, entry: Entry) -> sim_ports::Port<impl FnMut(&[u8], &SimHandle)> {
    let mut off = entry == Entry::BootRom;
    sh.port_with_read(
        |_, _| {},
        move |h| {
            if off {
                off = false;
                h.power_cycle();
            }
        },
    )
}

fn write(sh: &Shared, req: &FlashWriteRequest, e: &FlashEnv, typed: &str) -> Run {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut port = port_for(sh, req.entry);
    let f = run_flash_write(
        &mut port,
        Gate0::Simulator,
        req,
        e,
        &mut Cursor::new(typed.as_bytes().to_vec()),
        &mut out,
        &mut err,
    );
    run(f, out, err)
}

fn restore(sh: &Shared, req: &FlashRestoreRequest, e: &FlashEnv, typed: &str) -> Run {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut port = port_for(sh, req.entry);
    let f = run_flash_restore(
        &mut port,
        Gate0::Simulator,
        req,
        e,
        &mut Cursor::new(typed.as_bytes().to_vec()),
        &mut out,
        &mut err,
    );
    run(f, out, err)
}

fn backup(sh: &Shared, e: &FlashEnv) -> Run {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut port = sh.port(|_, _| {});
    let f = run_flash_backup(
        &mut port,
        Gate0::Simulator,
        &FlashBackupRequest {
            entry: Entry::DebugLink,
            data_flash: false,
        },
        e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    run(f, out, err)
}

fn run(f: Flashed, out: Vec<u8>, err: Vec<u8>) -> Run {
    Run {
        f,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

impl std::fmt::Debug for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "code {}\n--- out\n{}--- err\n{}",
            self.f.code, self.out, self.err
        )
    }
}

/// Wait (in real time, which the sim's clock follows) until RadioFoundry runs again after a restart a refusal or a dry
/// run left it to (they do not wait for it).
fn settle(sh: &Shared) {
    let mut p = sh.port(|_, _| {});
    let until = Instant::now() + Duration::from_secs(3);
    let mut buf = [0u8; 256];
    while sh.h.line() != Line::Firmware && Instant::now() < until {
        let _ = p.read(&mut buf, Duration::from_millis(5));
    }
    assert_eq!(sh.h.line(), Line::Firmware, "the radio runs again");
}

/// `old` with `image` at the application base, padded with 0xFF to whole sectors.
fn want_after(old: &[u8], image: &[u8]) -> Vec<u8> {
    let mut w = old.to_vec();
    let end = APP + image.len().div_ceil(SECTOR) * SECTOR;
    w[APP..end].fill(0xFF);
    w[APP..APP + image.len()].copy_from_slice(image);
    w
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes(b[..4].try_into().unwrap())
}

/// A stub session's trace: SUMS and READ name at most 16 sectors; CONFIG answered OK before any WRITE; every WRITE
/// to the program flash (its SSI, flags without the GPIO chip select) at a sector of [0xC000, 0x100000).
fn trace_ok(frames: &[StubFrame]) {
    let mut configured = false;
    for f in frames {
        match f.op {
            0x07 => assert!(
                u16::from_be_bytes([f.payload[10], f.payload[11]]) <= 16,
                "SUMS of more than 16 sectors"
            ),
            0x09 => assert!(f.payload[10] <= 16, "READ of more than 16 sectors"),
            0x0D if f.status == Some(0x05) => configured = true,
            0x0E => {
                assert!(configured, "a WRITE before a confirmed CONFIG");
                assert_eq!(
                    be32(&f.payload),
                    0x0400_0000,
                    "WRITE to the program flash's SSI only"
                );
                assert_eq!(
                    f.payload[4] & 2,
                    0,
                    "WRITE with the data flash's chip select"
                );
                let a = be32(&f.payload[6..]) as usize;
                assert!(
                    (APP..0x10_0000).contains(&a) && a.is_multiple_of(SECTOR),
                    "WRITE at 0x{a:x}"
                );
            }
            0x03 if be32(&f.payload) == 0x1100_0000 => configured = false,
            _ => {}
        }
    }
}

/// The stub frames since `from`, their trace checked.
fn frames_since(h: &SimHandle, from: usize) -> Vec<StubFrame> {
    let f = h.stub_frames()[from..].to_vec();
    trace_ok(&f);
    assert_eq!(h.data_flash_writes(), 0, "the data flash is never written");
    assert_eq!(h.writes_below_app(), 0);
    f
}

fn writes_in(frames: &[StubFrame]) -> Vec<usize> {
    frames
        .iter()
        .filter(|f| f.op == 0x0E)
        .map(|f| be32(&f.payload[6..]) as usize)
        .collect()
}

fn sha(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn matched(a: &Option<After>) -> bool {
    matches!(a, Some(a) if a.is_success())
}

/// A complete backup of a fresh simulated radio (`firmware_dm32`, chip UID 11111111-22222222-33333333), saved in `dir`.
fn premade_bundle(dir: &Path) -> PathBuf {
    let sh = Shared::new(cfg());
    let r = backup(&sh, &env(dir));
    assert_eq!(r.f.code, 0, "{r:?}");
    r.f.bundle.unwrap()
}

// --- the write path ---

/// The whole write on the sim: a backup made now, the plan, the write, the full verify (every target sector, after the
/// last WRITE), the restart, and VERSION's git= matching the image's own git string with the codec present.
#[test]
fn verify_after_write() {
    let d = scratch("verify");
    let e = env(&d);
    let sh = Shared::new(cfg());
    let old = sh.h.program_flash();
    let img = synthetic_app(NEW_GIT, 0x2_0000, 5);
    let r = write(&sh, &write_req(&img, BackupChoice::Fresh), &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert_eq!(sh.h.program_flash(), want_after(&old, &img));
    let report = r.f.report.as_ref().unwrap();
    assert_eq!(report.verified, 32, "the whole target, written or not");
    assert_eq!(report.written.len() + report.same, 32);
    match &r.f.after {
        Some(After::Answered {
            identity: Identity::Matched,
            git,
            codec,
        }) => {
            assert_eq!(git, NEW_GIT);
            assert_eq!(codec.as_deref(), Some("dm32-048"));
        }
        a => panic!("{a:?}"),
    }
    assert!(
        r.out.contains("done: written, verified byte for byte"),
        "{r:?}"
    );
    // the backup: saved in the radio's folder, DATA/radios/<UID>/backups, 0600, the radio's program memory and its
    // calibration found
    let b = r.f.bundle.clone().unwrap();
    assert!(b.starts_with(d.join("radios/11111111-22222222-33333333/backups")));
    let bundle = open_bundle(&b).unwrap();
    assert_eq!(bundle.part(&What::Progmem).unwrap().data, old);
    assert!(matches!(
        bundle.calibration(),
        Calibration::Found { addr: 0x5000, .. }
    ));
    assert_eq!(
        bundle.meta.radio.chip.as_deref(),
        Some("11111111-22222222-33333333")
    );
    assert_eq!(
        bundle.meta.radio.bootloader_sha256.as_deref(),
        Some(sha(&old[..APP]).as_str())
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&b).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    // the journal is gone once the verify passed
    assert!(!d.join("flash-journal.json").exists());
    // the trace: after the last WRITE, SUMS over exactly the target (0xC000, 32 sectors), then the bootloader read
    let f = frames_since(&sh.h, 0);
    let last_w = f.iter().rposition(|x| x.op == 0x0E).unwrap();
    let sums: Vec<(usize, usize)> = f[last_w..]
        .iter()
        .filter(|x| x.op == 0x07 && be32(&x.payload[6..]) as usize >= APP)
        .map(|x| {
            (
                be32(&x.payload[6..]) as usize,
                usize::from(u16::from_be_bytes([x.payload[10], x.payload[11]])),
            )
        })
        .collect();
    assert_eq!(sums, vec![(APP, 16), (APP + 16 * SECTOR, 16)]);
    // a second run: the radio already holds it, nothing is written, the identity still checked
    let from = sh.h.stub_frames().len();
    let r = write(&sh, &write_req(&img, BackupChoice::Fresh), &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.out.contains("already holds this image"), "{r:?}");
    // nothing was written, and the last line says so
    assert!(
        r.out.contains(
            "done: nothing written (the radio already held the image); it runs the image with its codec"
        ),
        "{r:?}"
    );
    assert!(!r.out.contains("done: written"), "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, from)).is_empty());
    assert!(matched(&r.f.after));
}

/// A journal left by a write whose sectors all landed (cut during the verify, say): the re-run finds nothing to write,
/// its sums over the whole target are the verify, and the journal is removed.
#[test]
fn a_finished_write_journal_is_cleared_by_an_empty_rerun() {
    let d = scratch("finished");
    let e = env(&d);
    let sh = Shared::new(cfg());
    let img = synthetic_app(NEW_GIT, 0x8000, 24);
    let r = write(&sh, &write_req(&img, BackupChoice::Fresh), &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    let store = dm32_flash::journal::JournalStore::new(d.to_path_buf());
    store
        .save(&dm32_flash::journal::Journal::new_write(
            sha(&img),
            "00".repeat(32),
            r.f.bundle.clone().unwrap(),
            None,
        ))
        .unwrap();
    let from = sh.h.stub_frames().len();
    let r = write(&sh, &write_req(&img, BackupChoice::Neither), &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.out.contains("already holds this image"), "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, from)).is_empty());
    assert_eq!(store.load().unwrap(), None, "{r:?}");
}

/// The full verify is load-bearing: a sector whose sum disagrees after the last WRITE (`fakec7000.js` `misplace`, set
/// as the last WRITE goes out) fails the write with the sector named; the journal stays and no success is claimed.
#[test]
fn verify_mismatch_after_the_writes_fails_the_write() {
    let d = scratch("verify-bad");
    let e = env(&d);
    let bundle = premade_bundle(&d);
    let sh = Shared::new(cfg());
    let img = synthetic_app(NEW_GIT, 0x8000, 25);
    let mut req = write_req(&img, BackupChoice::Use(bundle));
    req.yes = true;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut port = sh.port(|b: &[u8], h: &SimHandle| {
        // the last planned WRITE is 0x0300C000's: from then on the radio's sum for 0x0300D000 is 0x0300E000's, once
        if b.len() > 16 && b[0] == 0x02 && b[1] == 0x0E && be32(&b[12..]) as usize == APP {
            let mut f = h.faults();
            f.misplace = vec![(APP + SECTOR) as u32];
            h.set_faults(f);
        }
    });
    let f = run_flash_write(
        &mut port,
        Gate0::Simulator,
        &req,
        &e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    let r = run(f, out, err);
    assert_eq!(r.f.code, EXIT_WRITE_FAILED, "{r:?}");
    assert!(
        r.err
            .contains("verify after write: sectors differ at 0x0300D000"),
        "{r:?}"
    );
    assert!(d.join("flash-journal.json").exists());
    assert!(r.f.after.is_none(), "no restart, no success claimed");
}

#[test]
fn only_differing_sectors_written_first_app_sector_last_on_the_sim() {
    let d = scratch("order");
    let e = env(&d);
    let mut c = cfg();
    let img = synthetic_app(NEW_GIT, 0x1_0000, 6);
    c.program_flash = want_after(&c.program_flash, &img);
    let sh = Shared::new(c);
    // the image changed in its sectors 0, 3 and 9 (the third outside the 16-sector image: not planned)
    let mut img2 = img.clone();
    for k in [0usize, 3, 9] {
        img2[k * SECTOR + 0x800] ^= 0x5A;
    }
    let from = sh.h.stub_frames().len();
    let r = write(&sh, &write_req(&img2, BackupChoice::Fresh), &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    let w = writes_in(&frames_since(&sh.h, from));
    assert_eq!(w, vec![APP + 3 * SECTOR, APP + 9 * SECTOR, APP], "{r:?}");
    assert!(r.out.contains("plan: 3 of 16 sectors differ"), "{r:?}");
    assert!(
        r.out
            .contains("sectors: 0x0300F000, 0x03015000, 0x0300C000"),
        "{r:?}"
    );
}

/// `stub.js` `writeProgram`: a sector whose read-back CRC is wrong is written again, 3 attempts in all, then the write
/// stops there with nothing further sent and the journal kept.
#[test]
fn three_attempts_then_stop() {
    let d = scratch("attempts");
    let e = env(&d);
    let bundle = premade_bundle(&d);
    let img = synthetic_app(NEW_GIT, 0x8000, 7);
    // three bad writes: the first planned sector three times, then nothing
    let sh = Shared::new(cfg());
    sh.h.arm_bad_writes(BadWrite { after: 0, count: 3 });
    let from = sh.h.stub_frames().len();
    let r = write(
        &sh,
        &write_req(&img, BackupChoice::Use(bundle.clone())),
        &e,
        "",
    );
    assert_eq!(r.f.code, EXIT_WRITE_FAILED, "{r:?}");
    assert!(r.err.contains("reads back wrong after 3 writes"), "{r:?}");
    assert_eq!(writes_in(&frames_since(&sh.h, from)), vec![APP + SECTOR; 3]);
    assert!(
        r.err.contains("written again (2 of 3)") || r.err.contains("writing it again (2 of 3)"),
        "{r:?}"
    );
    assert!(d.join("flash-journal.json").exists(), "kept for recovery");
    // two bad writes: the third attempt holds, the write goes on and verifies
    let d = scratch("attempts2");
    let e = env(&d);
    let sh = Shared::new(cfg());
    let old = sh.h.program_flash();
    sh.h.arm_bad_writes(BadWrite { after: 0, count: 2 });
    let from = sh.h.stub_frames().len();
    let r = write(&sh, &write_req(&img, BackupChoice::Use(bundle)), &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert_eq!(r.f.report.as_ref().unwrap().rewrites, 2);
    let w = writes_in(&frames_since(&sh.h, from));
    assert_eq!(&w[..3], &[APP + SECTOR; 3]);
    assert_eq!(*w.last().unwrap(), APP);
    assert_eq!(sh.h.program_flash(), want_after(&old, &img));
}

/// The bootloader's SHA-256 read before the first WRITE and after the verify, equal, and the radio's own.
#[test]
fn bootloader_hash_before_after() {
    let d = scratch("boot");
    let e = env(&d);
    let sh = Shared::new(cfg());
    let boot = sha(&sh.h.program_flash()[..APP]);
    let img = synthetic_app(NEW_GIT, 0x8000, 8);
    let r = write(&sh, &write_req(&img, BackupChoice::Fresh), &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert_eq!(r.f.report.as_ref().unwrap().bootloader_sha256, boot);
    assert!(
        r.out
            .contains(&format!("bootloader unchanged (SHA-256 {boot})")),
        "{r:?}"
    );
    let f = frames_since(&sh.h, 0);
    let boot_read =
        |x: &StubFrame| x.op == 0x09 && be32(&x.payload[6..]) == 0 && x.payload[10] == 12;
    let first_w = f.iter().position(|x| x.op == 0x0E).unwrap();
    let last_w = f.iter().rposition(|x| x.op == 0x0E).unwrap();
    assert!(f[..first_w].iter().any(boot_read), "read before");
    assert!(f[last_w..].iter().any(boot_read), "read after");
    assert_eq!(sh.h.program_flash()[..APP], cfg().program_flash[..APP]);
}

#[test]
fn invalid_slot_refuses_write() {
    let d = scratch("slot");
    let e = env(&d);
    let mut c = cfg();
    c.program_flash[SLOT + 0x200] ^= 0xFF; // inside the codec's code: the slot's chained CRC fails
    let sh = Shared::new(c);
    let before = sh.h.program_flash();
    let img = synthetic_app(NEW_GIT, 0x8000, 9);
    let r = write(&sh, &write_req(&img, BackupChoice::Fresh), &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("without DMR voice"), "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    assert_eq!(sh.h.program_flash(), before);
}

/// Review Focus 2: an image that would reach the codec slot (or past it), another radio's, a stock file: refused
/// before a single byte goes to the radio. And a real port: refused before anything at all.
#[test]
fn no_frame_sent_for_refused_image() {
    let d = scratch("refused");
    let e = env(&d);
    let mut too_big = synthetic_app(NEW_GIT, 0xDC000, 10);
    too_big.push(0x55);
    let mut no_board = synthetic_app(NEW_GIT, 0x4000, 11);
    no_board[0x200..0x208].copy_from_slice(b"RT10\0\0\0\0");
    let mut stock = synthetic_app(NEW_GIT, 0x4000, 12);
    stock[..9].copy_from_slice(b"BFUV32-V2");
    let mut zero = synthetic_app(NEW_GIT, 0x4000, 13);
    zero[..4].fill(0);
    for (what, img) in [
        ("reaches the codec slot", too_big),
        ("another radio's", no_board),
        ("stock", stock),
        ("first word 0", zero),
    ] {
        let sent = Rc::new(Cell::new(0usize));
        let s = Rc::clone(&sent);
        let (mut port, h) = Swap::new(cfg(), move |b, _| s.set(s.get() + b.len()));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let f = run_flash_write(
            &mut port,
            Gate0::Simulator,
            &write_req(&img, BackupChoice::Fresh),
            &e,
            &mut Cursor::new(Vec::new()),
            &mut out,
            &mut err,
        );
        let err = String::from_utf8(err).unwrap();
        assert_eq!(f.code, EXIT_REFUSED, "{what}: {err}");
        assert!(
            err.contains("refusing to flash: the image"),
            "{what}: {err}"
        );
        assert_eq!(sent.get(), 0, "{what}: bytes sent");
        assert!(h.stub_frames().is_empty(), "{what}");
        assert!(!h.codec_parked(), "{what}");
    }
    // gate 0 naming the simulator for a port that is not one: refused before anything is sent, every flash function
    let img = synthetic_app(NEW_GIT, 0x4000, 14);
    let sh = Shared::new(cfg());
    let sent = Rc::new(Cell::new(0usize));
    let s = Rc::clone(&sent);
    let mut port = NotSimPort(sh.port(move |b, _| s.set(s.get() + b.len())));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut none = Cursor::new(Vec::new());
    let codes = [
        run_flash_write(
            &mut port,
            Gate0::Simulator,
            &write_req(&img, BackupChoice::Fresh),
            &e,
            &mut none,
            &mut out,
            &mut err,
        )
        .code,
        run_flash_restore(
            &mut port,
            Gate0::Simulator,
            &restore_req(Path::new("x.zip")),
            &e,
            &mut none,
            &mut out,
            &mut err,
        )
        .code,
        run_flash_backup(
            &mut port,
            Gate0::Simulator,
            &FlashBackupRequest {
                entry: Entry::DebugLink,
                data_flash: false,
            },
            &e,
            &mut Cursor::new(Vec::new()),
            &mut out,
            &mut err,
        )
        .code,
        run_flash_verify(
            &mut port,
            Gate0::Simulator,
            &img,
            None,
            &e,
            &mut out,
            &mut err,
        )
        .code,
    ];
    assert_eq!(codes, [EXIT_USAGE; 4]);
    let err = String::from_utf8(err).unwrap();
    assert_eq!(err.matches(NOT_THE_SIMULATOR).count(), 4, "{err}");
    assert_eq!(sent.get(), 0);
    assert!(sh.h.stub_frames().is_empty());
}

/// Design 5.8 and parent 6.2: no write without a complete backup made now or a typed override naming an existing
/// bundle; after a cut, the journal's bundle stands and a fresh backup of the half-written radio does not.
#[test]
fn backup_gate_required() {
    let d = scratch("gate");
    let e = env(&d);
    let img = synthetic_app(NEW_GIT, 0x8000, 15);
    // no backup: refused before anything is sent
    let sh = Shared::new(cfg());
    let r = write(&sh, &write_req(&img, BackupChoice::Neither), &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("no backup"), "{r:?}");
    assert!(sh.h.stub_frames().is_empty());
    // through the boot ROM with no journal, a backup made now is refused: the radio may be half-written
    let mut rom = write_req(&img, BackupChoice::Fresh);
    rom.entry = Entry::BootRom;
    let r = write(&sh, &rom, &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("reached through its boot ROM"), "{r:?}");
    assert!(sh.h.stub_frames().is_empty());
    settle(&sh);
    // a journal of this image while RadioFoundry still answers (a cut after the last sector): a backup made now is
    // still refused, before anything is sent
    let store = dm32_flash::journal::JournalStore::new(d.to_path_buf());
    let j =
        dm32_flash::journal::Journal::new_write(sha(&img), "00".repeat(32), d.join("b.zip"), None);
    store.save(&j).unwrap();
    let r = write(&sh, &write_req(&img, BackupChoice::Fresh), &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(
        r.err.contains("a backup of it now is not a backup"),
        "{r:?}"
    );
    assert!(sh.h.stub_frames().is_empty());
    store.clear().unwrap();
    // a named bundle that is not one: refused before anything is sent
    let r = write(
        &sh,
        &write_req(&img, BackupChoice::Use(d.join("nope.zip"))),
        &e,
        "",
    );
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(sh.h.stub_frames().is_empty());
    // the typed override naming a bundle: `use NAME`, then `write N`
    let bundle = premade_bundle(&d);
    let name = bundle.file_name().unwrap().to_string_lossy().into_owned();
    let mut req = write_req(&img, BackupChoice::Use(bundle.clone()));
    req.yes = false;
    // the wrong name: not confirmed, nothing written
    let r = write(&sh, &req, &e, "use other.zip\nwrite 8\n");
    assert_eq!(r.f.code, EXIT_NOT_CONFIRMED, "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    settle(&sh);
    let old = sh.h.program_flash();
    let n = r.f.plan.as_ref().unwrap().sectors;
    let r = write(&sh, &req, &e, &format!("use {name}\nwrite {n}\n"));
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.err.contains(&format!("Type `use {name}`")), "{r:?}");
    assert_eq!(sh.h.program_flash(), want_after(&old, &img));
    assert_eq!(r.f.bundle.as_deref(), Some(bundle.as_path()));

    // after a cut, with the journal: a fresh backup is not accepted ...
    let d = scratch("gate-cut");
    let e = env(&d);
    let sh = Shared::new(cfg());
    let old = sh.h.program_flash();
    let img = synthetic_app(NEW_GIT, 0x8000, 16);
    sh.h.arm_power_cut_after_writes(2);
    let r = write(&sh, &write_req(&img, BackupChoice::Fresh), &e, "");
    assert_eq!(r.f.code, EXIT_WRITE_FAILED, "{r:?}");
    let first_bundle = r.f.bundle.clone().unwrap();
    assert!(d.join("flash-journal.json").exists());
    let from = sh.h.stub_frames().len();
    let mut req = write_req(&img, BackupChoice::Fresh);
    req.entry = Entry::BootRom;
    let r = write(&sh, &req, &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(
        r.err.contains("a backup of it now is not a backup"),
        "{r:?}"
    );
    assert!(
        sh.h.stub_frames()[from..].is_empty(),
        "refused before anything was sent"
    );
    // the cut write's bundle in the radio's folder, and none anywhere else (a boot ROM one would be in unsorted)
    assert_eq!(
        first_bundle.parent().unwrap(),
        d.join("radios/11111111-22222222-33333333/backups")
    );
    let count = |dir: std::path::PathBuf| std::fs::read_dir(dir).map_or(0, |r| r.count());
    assert_eq!(
        count(first_bundle.parent().unwrap().to_path_buf()) + count(d.join("unsorted/backups")),
        1,
        "no backup of the half-written radio was made"
    );
    // ... another image is not the journal's: refused without a named bundle ...
    let other = synthetic_app("0badf00d", 0x8000, 17);
    let mut oreq = write_req(&other, BackupChoice::Neither);
    oreq.entry = Entry::BootRom;
    let r = write(&sh, &oreq, &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("of another image is recorded"), "{r:?}");
    // ... and the same image with no backup flag: the journal's bundle stands, and the write converges
    let mut req = write_req(&img, BackupChoice::Neither);
    req.entry = Entry::BootRom;
    let r = write(&sh, &req, &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert_eq!(r.f.bundle.as_deref(), Some(first_bundle.as_path()));
    assert!(
        r.out.contains("from the journal of the interrupted write"),
        "{r:?}"
    );
    assert_eq!(sh.h.program_flash(), want_after(&old, &img));
    assert!(!d.join("flash-journal.json").exists());
}

/// Design 5.8: calibration only as the fallback copy, or missing: the backup is saved, labelled, and the gate refuses
/// without the typed override naming it.
#[test]
fn calibration_fallback_needs_override() {
    let img = synthetic_app(NEW_GIT, 0x8000, 18);
    let mut missing = cfg().calibration_fallback_only();
    missing.spi[0x71_0000..0x71_1000].fill(0xFF);
    for (c, fallback) in [(cfg().calibration_fallback_only(), true), (missing, false)] {
        let d = scratch("cal");
        let e = env(&d);
        let sh = Shared::new(c);
        let old = sh.h.program_flash();
        let r = write(&sh, &write_req(&img, BackupChoice::Fresh), &e, "");
        assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
        let saved = r.f.bundle.clone().expect("the backup is saved and named");
        assert!(
            r.err.contains(&format!("--use-backup {}", saved.display())),
            "{r:?}"
        );
        assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
        let b = open_bundle(&saved).unwrap();
        if fallback {
            assert!(r.out.contains("calibration: FALLBACK only"), "{r:?}");
            match b.calibration() {
                Calibration::Fallback(bytes) => {
                    assert_eq!(bytes.len(), 0x175);
                    assert_eq!(bytes[..8], [0x00, 0x40, 0x00, 0x47, 0xFF, 0xFF, 0xFF, 0xFF]);
                }
                c => panic!("{c:?}"),
            }
        } else {
            assert!(r.out.contains("calibration: MISSING"), "{r:?}");
            assert_eq!(b.calibration(), Calibration::Missing);
        }
        settle(&sh);
        // the typed override naming that bundle (--yes stands for the typed lines on the simulator)
        let r = write(&sh, &write_req(&img, BackupChoice::Use(saved)), &e, "");
        assert_eq!(r.f.code, 0, "{r:?}");
        assert_eq!(sh.h.program_flash(), want_after(&old, &img));
    }
}

/// Review Focus 4 (`silentAfterReset`): the radio silent after the stub's reset: the tool says to power-cycle, never
/// claims success; after the power cycle the check passes.
#[test]
fn silent_after_reset_asks_power_cycle() {
    let d = scratch("silent");
    let mut e = env(&d);
    e.restart.probe_for = Duration::from_millis(800);
    let mut c = cfg();
    c.faults.silent_after_reset = true;
    let sh = Shared::new(c);
    let old = sh.h.program_flash();
    let img = synthetic_app(NEW_GIT, 0x8000, 19);
    let r = write(&sh, &write_req(&img, BackupChoice::Fresh), &e, "");
    assert_eq!(r.f.code, EXIT_NOT_CONFIRMED_AFTER, "{r:?}");
    assert_eq!(r.f.after, Some(After::Silent));
    assert!(r.err.contains(POWER_CYCLE), "{r:?}");
    assert!(r.err.contains("switch the radio off and on"), "{r:?}");
    assert!(
        r.err.contains("rf-tui flash verify --port"),
        "a command that exists: {r:?}"
    );
    assert!(!r.out.contains("done:"), "{r:?}");
    // the flash is right and verified: the journal is gone, only the identity is open
    assert_eq!(sh.h.program_flash(), want_after(&old, &img));
    assert!(!d.join("flash-journal.json").exists());
    sh.h.power_cycle();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut port = sh.port(|_, _| {});
    let f = run_flash_verify(
        &mut port,
        Gate0::Simulator,
        &img,
        None,
        &e,
        &mut out,
        &mut err,
    );
    let r = run(f, out, err);
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(matched(&r.f.after));
    // a verify wrote nothing: its last line does not say "written"
    assert!(
        r.out
            .contains("done: verified byte for byte, the radio runs the image with its codec"),
        "{r:?}"
    );
    assert!(!r.out.contains("written"), "{r:?}");
}

/// Design 5.7: success needs VERSION's git= to be the git string read from the image itself; an image without one is
/// "identity not checked", and a radio running something else is a mismatch: neither is a success.
#[test]
fn identity_matched_mismatch_not_checked() {
    let d = scratch("identity");
    let e = env(&d);
    let sh = Shared::new(cfg());
    let img = synthetic_app(NEW_GIT, 0x1_0000, 20);
    let r = write(&sh, &write_req(&img, BackupChoice::Fresh), &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(matches!(
        &r.f.after,
        Some(After::Answered {
            identity: Identity::Matched,
            ..
        })
    ));
    // the radio checked against another image's git: a mismatch, loudly, exit 7
    let other = synthetic_app("0badf00d", 0x1_0000, 21);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut port = sh.port(|_, _| {});
    let r = run(
        run_flash_verify(
            &mut port,
            Gate0::Simulator,
            &other,
            None,
            &e,
            &mut out,
            &mut err,
        ),
        out,
        err,
    );
    assert_eq!(r.f.code, EXIT_NOT_CONFIRMED_AFTER, "{r:?}");
    assert_eq!(
        r.f.after,
        Some(After::Answered {
            identity: Identity::Mismatch(NEW_GIT.into()),
            git: NEW_GIT.into(),
            codec: Some("dm32-048".into())
        })
    );
    assert!(r.out.contains("IDENTITY MISMATCH"), "{r:?}");
    // an image with no git string: written and verified, the identity not checked, exit 7
    let mut bare = synthetic_app(NEW_GIT, 0x1_0000, 22);
    bare[0x300..0x320].fill(0x41);
    let old = sh.h.program_flash();
    let r = write(&sh, &write_req(&bare, BackupChoice::Fresh), &e, "");
    assert_eq!(r.f.code, EXIT_NOT_CONFIRMED_AFTER, "{r:?}");
    assert!(
        matches!(
            &r.f.after,
            Some(After::Answered {
                identity: Identity::NotChecked,
                ..
            })
        ),
        "{r:?}"
    );
    assert!(
        r.out
            .contains("the identity after the restart will not be checked"),
        "{r:?}"
    );
    assert!(r.out.contains("identity not checked"), "{r:?}");
    assert_eq!(sh.h.program_flash(), want_after(&old, &bare));
    // a radio whose codec slot fails its check reports codec=absent: the identity matches, and still no success
    let mut c = cfg();
    c.program_flash[SLOT + 0x200] ^= 0xFF;
    let sh = Shared::new(c);
    // a fresh sim answers with the captured VERSION; its codec= is worked out from the flash when the firmware starts
    sh.h.power_cycle();
    let running = sh.h.program_flash()[APP..APP + 0x4_0000].to_vec();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut port = sh.port(|_, _| {});
    let r = run(
        run_flash_verify(
            &mut port,
            Gate0::Simulator,
            &running,
            None,
            &e,
            &mut out,
            &mut err,
        ),
        out,
        err,
    );
    assert_eq!(r.f.code, EXIT_NOT_CONFIRMED_AFTER, "{r:?}");
    assert_eq!(
        r.f.after,
        Some(After::Answered {
            identity: Identity::Matched,
            git: OLD_GIT.into(),
            codec: Some("absent".into())
        })
    );
    assert!(r.err.contains("DMR voice will not work"), "{r:?}");
}

// --- restore ---

/// A radio whose application is another build: the synthetic flash with `NEW_GIT`'s 32-sector application.
fn changed_radio(uid: Option<[u32; 3]>) -> SimConfig {
    let mut c = cfg();
    c.program_flash = want_after(&c.program_flash, &synthetic_app(NEW_GIT, 0x2_0000, 23));
    if let Some(u) = uid {
        c.uid = u;
    }
    c
}

/// Design 5.8: the chip UID decides: the same one passes, another refuses; with none on either side, the bootloader
/// model and a typed `restore NAME` (or `--accept-unproven` with `--yes`).
#[test]
fn restore_checks_uid_or_typed_confirmation() {
    let d = scratch("restore");
    let e = env(&d);
    let bundle = premade_bundle(&d);
    let name = bundle.file_name().unwrap().to_string_lossy().into_owned();
    let pm = open_bundle(&bundle)
        .unwrap()
        .part(&What::Progmem)
        .unwrap()
        .data
        .clone();
    // the same radio (its UID): restored with `--yes`, the application and slot exactly, the identity matched
    let sh = Shared::new(changed_radio(None));
    let r = restore(&sh, &restore_req(&bundle), &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(
        r.out.contains("the backup's chip UID is this radio's"),
        "{r:?}"
    );
    assert_eq!(sh.h.program_flash(), pm);
    assert!(
        matches!(&r.f.after, Some(After::Answered { identity: Identity::Matched, git, .. }) if git == OLD_GIT)
    );
    let w = writes_in(&frames_since(&sh.h, 0));
    assert_eq!(*w.last().unwrap(), APP, "0x0300C000 last");
    assert!(w.iter().all(|&a| a >= APP), "never the bootloader");
    // another radio: refused, nothing written
    let sh = Shared::new(changed_radio(Some([9, 9, 9])));
    let before = sh.h.program_flash();
    let r = restore(&sh, &restore_req(&bundle), &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("is of another radio"), "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    assert_eq!(sh.h.program_flash(), before);
    // no UID on the connection (the boot ROM): not proven
    let sh = Shared::new(changed_radio(None));
    let before = sh.h.program_flash();
    let mut req = restore_req(&bundle);
    req.entry = Entry::BootRom;
    req.backup = BackupChoice::Neither;
    // --yes alone: refused with nothing written
    let r = restore(&sh, &req, &e, "");
    assert_eq!(r.f.code, EXIT_USAGE, "{r:?}");
    assert!(r.err.contains("--accept-unproven"), "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    // typed: no answer is a dry run; the restore word and then `write N` restore it
    req.yes = false;
    let r = restore(&sh, &req, &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.out.contains("NOT PROVEN"), "{r:?}");
    assert!(r.err.contains(&format!("Type `restore {name}`")), "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    assert_eq!(sh.h.program_flash(), before);
    let n = r.f.plan.as_ref().unwrap().sectors;
    let r = restore(&sh, &req, &e, &format!("restore {name}\nwrite {n}\n"));
    assert_eq!(r.f.code, 0, "{r:?}");
    assert_eq!(sh.h.program_flash(), pm);
    // --yes with --accept-unproven
    let sh = Shared::new(changed_radio(None));
    let mut req = restore_req(&bundle);
    req.entry = Entry::BootRom;
    req.backup = BackupChoice::Neither;
    req.accept_unproven = true;
    let r = restore(&sh, &req, &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert_eq!(sh.h.program_flash(), pm);
}

/// Review Focus 3: a web flasher bundle (`backup.js` `makeBundle`: deflate, `radio.chip: null`) restores, with the
/// typed confirmation that it can't prove which radio it came from. The committed fixture's program memory is a
/// 32 KB pattern (no whole program memory restores); its meta and layout are kept and its program memory replaced by
/// a whole one.
#[test]
fn web_bundle_restores_with_typed_confirmation() {
    let d = scratch("web");
    let e = env(&d);
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dm32-flash/tests/fixtures/web-bundle.zip");
    let web = open_bundle(&fixture).unwrap();
    assert_eq!(web.meta.radio.chip, None);
    // as it is: not a whole program memory, refused before anything is sent
    let sh = Shared::new(changed_radio(None));
    let r = restore(&sh, &restore_req(&fixture), &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("not the whole 1 MB"), "{r:?}");
    assert!(sh.h.stub_frames().is_empty());
    // with a whole program memory (the simulated radio's own)
    let pm = synthetic_program_flash(OLD_GIT);
    let mut b = web.clone();
    for p in &mut b.parts {
        if p.what == What::Progmem {
            p.data = pm.clone();
            p.addr = 0x0300_0000;
        }
    }
    let path = d.join("DM32UV_Backup_2026-12-02.zip");
    write_bundle(&path, &b).unwrap();
    let name = "DM32UV_Backup_2026-12-02.zip";
    // --yes without --accept-unproven: refused before anything is sent (the bundle alone settles it)
    let r = restore(&sh, &restore_req(&path), &e, "");
    assert_eq!(r.f.code, EXIT_USAGE, "{r:?}");
    assert!(sh.h.stub_frames().is_empty());
    // typed
    let mut req = restore_req(&path);
    req.yes = false;
    let r = restore(&sh, &req, &e, "restore wrong.zip\n");
    assert_eq!(r.f.code, EXIT_NOT_CONFIRMED, "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    settle(&sh);
    let n = r.f.plan.as_ref().unwrap().sectors;
    let r = restore(&sh, &req, &e, &format!("restore {name}\nwrite {n}\n"));
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.out.contains("NOT PROVEN"), "{r:?}");
    assert_eq!(sh.h.program_flash(), pm);
    assert!(matched(&r.f.after));
}

// --- power cuts and recovery through the boot ROM (Review Focus 1) ---

/// A realistic synthetic image: 768 KB (192 sectors), every sector different from the radio's.
fn big_image() -> Vec<u8> {
    synthetic_app("c0ffee12", 0xC_0000, 77)
}

/// Cut the power during the `k`th WRITE (0-based) of the write of `img`, switch the radio on, and recover through the
/// boot ROM with the journal: the radio converges to `want` and VERSION matches the image.
fn cut_and_recover(k: usize, img: &[u8], bundle: &Path) {
    let d = scratch(&format!("cut{k}"));
    let e = env(&d);
    let sh = Shared::new(cfg());
    let want = want_after(&sh.h.program_flash(), img);
    sh.h.arm_power_cut_after_writes(k);
    let r = write(
        &sh,
        &write_req(img, BackupChoice::Use(bundle.to_path_buf())),
        &e,
        "",
    );
    assert_eq!(r.f.code, EXIT_WRITE_FAILED, "cut {k}: {r:?}");
    assert!(d.join("flash-journal.json").exists(), "cut {k}");
    assert_eq!(sh.h.line(), Line::Off, "cut {k}");
    let w = writes_in(&frames_since(&sh.h, 0));
    // the cut WRITE was the plan's kth (its retry went to a radio with no power, which takes nothing)
    assert_eq!(w.len(), k + 1, "cut {k}");
    // switched on: the boot ROM's window, then nothing (a half-written application) or RadioFoundry (a cut that left
    // the application whole is not possible here: every planned sector is in the application area)
    let from = sh.h.stub_frames().len();
    let mut req = write_req(img, BackupChoice::Neither);
    req.entry = Entry::BootRom;
    let r = write(&sh, &req, &e, "");
    assert_eq!(r.f.code, 0, "recovery after cut {k}: {r:?}");
    assert_eq!(sh.h.program_flash(), want, "cut {k}: converged");
    assert!(
        matches!(
            &r.f.after,
            Some(After::Answered {
                identity: Identity::Matched,
                ..
            })
        ),
        "cut {k}"
    );
    assert!(!d.join("flash-journal.json").exists(), "cut {k}");
    let rw = writes_in(&frames_since(&sh.h, from));
    assert_eq!(
        *rw.last().unwrap(),
        APP,
        "cut {k}: 0x0300C000 last on recovery too"
    );
    // only what still differed: the cut sector and those after it in the plan's order (not 0xC000's, which is last)
    assert!(rw.len() <= 192 - k, "cut {k}: rewrote {} sectors", rw.len());
}

/// The plan's order for [`big_image`] over the simulated radio: 0x0300D000 up to the image's last sector, then
/// 0x0300C000. Sampled cut points: the first sector written, the last one (0x0300C000), the image's last sector (the
/// one before it), and 20 spread across the rest.
#[test]
fn cut_at_sampled_sectors_then_boot_rom_recovery_converges() {
    let img = big_image();
    let d = scratch("cut-bundle");
    let bundle = premade_bundle(&d);
    let mut ks = vec![0, 191, 190];
    ks.extend((1..190).step_by(10));
    assert!(ks.len() >= 22);
    for k in ks {
        cut_and_recover(k, &img, &bundle);
    }
}

/// Review Focus 1 in full: a cut at every sector of the plan. Long (run before merge with `--ignored`).
#[test]
#[ignore = "long: a power cut at each of the 192 sectors; run with --ignored"]
fn cut_at_every_sector_then_boot_rom_recovery_converges() {
    let img = big_image();
    let d = scratch("cut-all-bundle");
    let bundle = premade_bundle(&d);
    for k in 0..192 {
        cut_and_recover(k, &img, &bundle);
    }
}

/// A restore cut in the first codec-slot sector: the application is whole (its sectors went before), so RadioFoundry
/// starts and the recovery goes over the debug link with the journal.
#[test]
fn restore_cut_in_the_codec_slot_recovers_over_the_debug_link() {
    let d = scratch("cut-slot");
    let e = env(&d);
    let bundle = premade_bundle(&d);
    let pm = open_bundle(&bundle)
        .unwrap()
        .part(&What::Progmem)
        .unwrap()
        .data
        .clone();
    // the radio: another application, and a slot whose header differs (stock tag 49, still valid)
    let mut c = changed_radio(None);
    c.program_flash[SLOT + 60..SLOT + 64].copy_from_slice(&49u32.to_le_bytes());
    let sh = Shared::new(c);
    // its plan: the application sectors that differ, then 0x030E8000, then 0x0300C000; cut at the slot's
    let r = restore(
        &sh,
        &{
            let mut q = restore_req(&bundle);
            q.dry_run = true;
            q
        },
        &e,
        "",
    );
    assert_eq!(r.f.code, 0, "{r:?}");
    settle(&sh);
    let n = r.f.plan.as_ref().unwrap().sectors;
    assert!(r.out.contains("0x030E8000, 0x0300C000"), "{r:?}");
    let from = sh.h.stub_frames().len();
    sh.h.arm_power_cut_after_writes(n - 2);
    let r = restore(&sh, &restore_req(&bundle), &e, "");
    assert_eq!(r.f.code, EXIT_WRITE_FAILED, "{r:?}");
    let w = writes_in(&frames_since(&sh.h, from));
    assert_eq!(w[w.len() - 1], SLOT, "cut in the slot's first sector");
    sh.h.power_cycle();
    settle(&sh);
    let mut req = restore_req(&bundle);
    req.backup = BackupChoice::Neither;
    let r = restore(&sh, &req, &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert_eq!(sh.h.program_flash(), pm);
    assert!(matched(&r.f.after));
    assert!(
        r.out
            .contains("from the journal of the interrupted restore"),
        "{r:?}"
    );
    assert!(!d.join("flash-journal.json").exists());
}

// --- fix round 1: the plan hash's radio, the restore's backup gate, recovery bundles, the remaining gate branches ---

fn dry(req: &FlashWriteRequest) -> FlashWriteRequest {
    let mut q = req.clone();
    q.dry_run = true;
    q
}

fn restore_dry(req: &FlashRestoreRequest) -> FlashRestoreRequest {
    let mut q = req.clone();
    q.dry_run = true;
    q
}

/// A complete backup of a simulated radio built from `c`, saved in `dir`.
fn bundle_of_radio(dir: &Path, c: SimConfig) -> PathBuf {
    let sh = Shared::new(c);
    let r = backup(&sh, &env(dir));
    assert_eq!(r.f.code, 0, "{r:?}");
    r.f.bundle.unwrap()
}

/// Important 1 and 4: the plan hash covers the chip UID; `--expect-plan` matches only its own radio's plan, on a write
/// and on a restore, and a mismatch writes nothing.
#[test]
fn expect_plan_binds_the_radio_on_write_and_restore() {
    let d = scratch("expect");
    let e = env(&d);
    let img = synthetic_app(NEW_GIT, 0x8000, 30);
    let mut c_b = cfg();
    c_b.uid = [9, 9, 9];
    let (a, b) = (Shared::new(cfg()), Shared::new(c_b));
    let req = write_req(&img, BackupChoice::Fresh);
    let ra = write(&a, &dry(&req), &e, "");
    let rb = write(&b, &dry(&req), &e, "");
    assert_eq!((ra.f.code, rb.f.code), (0, 0), "{ra:?}\n{rb:?}");
    let (ha, hb) = (ra.f.plan.unwrap(), rb.f.plan.unwrap());
    assert_eq!(ha.sectors, hb.sectors, "the same sectors of the same image");
    assert_ne!(ha.hash, hb.hash, "but another radio");
    settle(&a);
    settle(&b);
    // A's hash on B: refused, nothing written
    let before = b.h.program_flash();
    let mut q = req.clone();
    q.expect_plan = Some(ha.hash.clone());
    let from = b.h.stub_frames().len();
    let r = write(&b, &q, &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(
        r.err.contains(&format!("not the expected {}", ha.hash)),
        "{r:?}"
    );
    assert!(writes_in(&frames_since(&b.h, from)).is_empty());
    assert_eq!(b.h.program_flash(), before);
    // A's hash on A: written
    let old = a.h.program_flash();
    let r = write(&a, &q, &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert_eq!(a.h.program_flash(), want_after(&old, &img));

    // a restore: the same, with the backup of a radio both share the bootloader of
    let bundle = premade_bundle(&d);
    let rreq = restore_req(&bundle);
    let ra = restore(&a, &restore_dry(&rreq), &e, "");
    assert_eq!(ra.f.code, 0, "{ra:?}");
    settle(&a);
    let h = ra.f.plan.unwrap().hash;
    let mut q = rreq.clone();
    q.expect_plan = Some("0".repeat(64));
    let from = a.h.stub_frames().len();
    let r = restore(&a, &q, &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("not the expected 0000"), "{r:?}");
    assert!(writes_in(&frames_since(&a.h, from)).is_empty());
    settle(&a);
    q.expect_plan = Some(h);
    let r = restore(&a, &q, &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert_eq!(
        a.h.program_flash(),
        open_bundle(&bundle)
            .unwrap()
            .part(&What::Progmem)
            .unwrap()
            .data
    );
}

/// Ruling 2: outside a recovery a restore meets the backup gate as a write does; only on a recovery does the bundle
/// restored stand for the backup.
#[test]
fn restore_backup_gate_outside_and_on_recovery() {
    let d = scratch("restore-gate");
    let e = env(&d);
    let bundle = premade_bundle(&d);
    let pm = open_bundle(&bundle)
        .unwrap()
        .part(&What::Progmem)
        .unwrap()
        .data
        .clone();
    // debug link, no journal, neither --backup nor --use-backup: refused before anything is sent
    let sh = Shared::new(changed_radio(None));
    let mut req = restore_req(&bundle);
    req.backup = BackupChoice::Neither;
    let r = restore(&sh, &req, &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("no backup"), "{r:?}");
    assert!(r.err.contains("stands for one only on a recovery"), "{r:?}");
    assert!(sh.h.stub_frames().is_empty());
    // a backup made now whose calibration is only the fallback: refused, the bundle saved and named
    let sh = Shared::new({
        let mut c = changed_radio(None).calibration_fallback_only();
        c.rom = ROM;
        c
    });
    let r = restore(&sh, &restore_req(&bundle), &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.out.contains("calibration: FALLBACK only"), "{r:?}");
    let saved = r.f.bundle.clone().expect("saved and named");
    assert!(
        r.err.contains(&format!("--use-backup {}", saved.display())),
        "{r:?}"
    );
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    settle(&sh);
    // the typed override naming a bundle: its own word, then `write N`; `write N` alone is not enough
    let name = saved.file_name().unwrap().to_string_lossy().into_owned();
    let mut req = restore_req(&bundle);
    req.backup = BackupChoice::Use(saved.clone());
    req.yes = false;
    let r = restore(&sh, &req, &e, "write 9\n");
    assert_eq!(r.f.code, EXIT_NOT_CONFIRMED, "{r:?}");
    assert!(r.err.contains(&format!("Type `use {name}`")), "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    settle(&sh);
    let n = r.f.plan.as_ref().unwrap().sectors;
    let r = restore(&sh, &req, &e, &format!("use {name}\nwrite {n}\n"));
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.out.contains("typed override"), "{r:?}");
    assert_eq!(sh.h.program_flash()[APP..], pm[APP..]);
    // a recovery over the debug link (a journal of another run recorded): the bundle restored stands
    let sh = Shared::new(changed_radio(None));
    let store = dm32_flash::journal::JournalStore::new(d.to_path_buf());
    store
        .save(&dm32_flash::journal::Journal::new_write(
            "ab".repeat(32),
            "00".repeat(32),
            bundle.clone(),
            None,
        ))
        .unwrap();
    let mut req = restore_req(&bundle);
    req.backup = BackupChoice::Neither;
    let r = restore(&sh, &req, &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.out.contains("stands for one on this recovery"), "{r:?}");
    assert_eq!(sh.h.program_flash(), pm);
    // a fresh backup on that recovery is refused
    store
        .save(&dm32_flash::journal::Journal::new_write(
            "ab".repeat(32),
            "00".repeat(32),
            bundle.clone(),
            None,
        ))
        .unwrap();
    let from = sh.h.stub_frames().len();
    let r = restore(&sh, &restore_req(&bundle), &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(
        r.err.contains("a backup of it now is not a backup"),
        "{r:?}"
    );
    assert!(r.err.contains("Run the restore without --backup"), "{r:?}");
    assert_eq!(sh.h.stub_frames().len(), from);
}

/// Important 3: a backup taken while a journal is recorded, or through the boot ROM, is marked and never satisfies
/// the gate (nor is it restored).
#[test]
fn a_backup_taken_during_recovery_never_satisfies_the_gate() {
    let d = scratch("recovery-backup");
    let e = env(&d);
    let img = synthetic_app(NEW_GIT, 0x8000, 31);
    let store = dm32_flash::journal::JournalStore::new(d.to_path_buf());
    // a journal recorded: `flash backup` warns and marks the bundle
    store
        .save(&dm32_flash::journal::Journal::new_write(
            "ab".repeat(32),
            "00".repeat(32),
            d.join("x.zip"),
            None,
        ))
        .unwrap();
    let sh = Shared::new(cfg());
    let r = backup(&sh, &e);
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.err.contains("never satisfies the backup gate"), "{r:?}");
    let marked_j = r.f.bundle.clone().unwrap();
    assert!(open_bundle(&marked_j).unwrap().meta.taken_during_recovery);
    store.clear().unwrap();
    // through the boot ROM, no journal: marked too
    let sh2 = Shared::new(cfg());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut port = port_for(&sh2, Entry::BootRom);
    let f = run_flash_backup(
        &mut port,
        Gate0::Simulator,
        &FlashBackupRequest {
            entry: Entry::BootRom,
            data_flash: false,
        },
        &e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    let r = run(f, out, err);
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.err.contains("reached through its boot ROM"), "{r:?}");
    let marked_rom = r.f.bundle.clone().unwrap();
    assert!(open_bundle(&marked_rom).unwrap().meta.taken_during_recovery);
    // neither satisfies the gate as an override, and neither is restored: refused before anything is sent
    settle(&sh);
    for m in [&marked_j, &marked_rom] {
        let from = sh.h.stub_frames().len();
        let r = write(&sh, &write_req(&img, BackupChoice::Use(m.clone())), &e, "");
        assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
        assert!(r.err.contains("was taken during a recovery"), "{r:?}");
        assert_eq!(sh.h.stub_frames().len(), from);
        let r = restore(&sh, &restore_req(m), &e, "");
        assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
        assert!(r.err.contains("taken during a recovery"), "{r:?}");
        assert_eq!(sh.h.stub_frames().len(), from);
    }
}

/// Important 4 and M3: a journal recorded for another chip UID refuses a write and a restore over the debug link,
/// naming the file and the remedy; nothing is written.
#[test]
fn a_journal_of_another_radio_refuses() {
    let d = scratch("other-journal");
    let e = env(&d);
    let img = synthetic_app(NEW_GIT, 0x8000, 32);
    let bundle = premade_bundle(&d);
    let store = dm32_flash::journal::JournalStore::new(d.to_path_buf());
    let sh = Shared::new(cfg());
    let before = sh.h.program_flash();
    let other = Some("00000009-00000009-00000009".to_string());
    store
        .save(&dm32_flash::journal::Journal::new_write(
            sha(&img),
            "00".repeat(32),
            bundle.clone(),
            other.clone(),
        ))
        .unwrap();
    let r = write(&sh, &write_req(&img, BackupChoice::Neither), &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(
        r.err
            .contains("was to another radio (chip UID 00000009-00000009-00000009"),
        "{r:?}"
    );
    assert!(
        r.err
            .contains(&format!("remove {} by hand", store.path().display())),
        "{r:?}"
    );
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    settle(&sh);
    let mut req = restore_req(&bundle);
    req.backup = BackupChoice::Neither;
    let r = restore(&sh, &req, &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("was to another radio"), "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    assert_eq!(sh.h.program_flash(), before);
    assert!(store.path().exists(), "kept for a person to look at");
}

/// Important 4 and M9: a write's `--use-backup` bundle of another radio (another chip UID, or another bootloader)
/// refuses; an unproven restore of a bundle with another bootloader refuses.
#[test]
fn an_override_of_another_radio_refuses() {
    let d = scratch("other-bundle");
    let e = env(&d);
    let img = synthetic_app(NEW_GIT, 0x8000, 33);
    let mut c = cfg();
    c.uid = [9, 9, 9];
    let other_uid = bundle_of_radio(&d, c);
    let mut c = cfg();
    c.program_flash[0x100] ^= 0x01; // another bootloader build; same UID
    let other_boot = bundle_of_radio(&d, c);
    let sh = Shared::new(cfg());
    let before = sh.h.program_flash();
    let r = write(&sh, &write_req(&img, BackupChoice::Use(other_uid)), &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(
        r.err.contains("is of another radio (chip UID 00000009"),
        "{r:?}"
    );
    settle(&sh);
    let r = write(
        &sh,
        &write_req(&img, BackupChoice::Use(other_boot.clone())),
        &e,
        "",
    );
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("is not this radio's"), "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    assert_eq!(sh.h.program_flash(), before);
    // unproven (the boot ROM): the restored bundle's bootloader is compared
    let mut req = restore_req(&other_boot);
    req.entry = Entry::BootRom;
    req.backup = BackupChoice::Neither;
    req.accept_unproven = true;
    let r = restore(&sh, &req, &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("is not this radio's"), "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    assert_eq!(sh.h.program_flash(), before);
}

/// A confirmation input that runs `f` when it is first read: the radio changes while the prompt waits.
struct ChangedAtPrompt<F: FnMut()> {
    text: Cursor<Vec<u8>>,
    f: Option<F>,
}

impl<F: FnMut()> std::io::Read for ChangedAtPrompt<F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        std::io::Read::read(&mut self.text, buf)
    }
}

impl<F: FnMut()> std::io::BufRead for ChangedAtPrompt<F> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if let Some(mut f) = self.f.take() {
            f();
        }
        self.text.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        self.text.consume(n);
    }
}

/// Important 4: the radio's sums read again after the confirmation; a change since the plan refuses, nothing written.
#[test]
fn a_change_while_the_prompt_waits_refuses() {
    let d = scratch("changed");
    let e = env(&d);
    let img = synthetic_app(NEW_GIT, 0x8000, 34);
    let sh = Shared::new(cfg());
    let before = sh.h.program_flash();
    let mut req = write_req(&img, BackupChoice::Fresh);
    req.yes = false;
    let n = {
        let r = write(&sh, &req, &e, "");
        settle(&sh);
        r.f.plan.unwrap().sectors
    };
    let h = sh.h.clone();
    let mut typed = ChangedAtPrompt {
        text: Cursor::new(format!("write {n}\n").into_bytes()),
        f: Some(move || {
            let mut f = h.faults();
            f.misplace = vec![(APP + SECTOR) as u32];
            h.set_faults(f);
        }),
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut port = sh.port(|_, _| {});
    let from = sh.h.stub_frames().len();
    let f = run_flash_write(
        &mut port,
        Gate0::Simulator,
        &req,
        &e,
        &mut typed,
        &mut out,
        &mut err,
    );
    let r = run(f, out, err);
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("changed since the plan was made"), "{r:?}");
    assert!(writes_in(&frames_since(&sh.h, from)).is_empty());
    assert_eq!(sh.h.program_flash(), before);
}

/// M1: a failure before the first sector (the bootloader read) says nothing was written and restarts the radio.
#[test]
fn a_failure_before_the_first_sector_says_nothing_was_written() {
    let d = scratch("before-first");
    let e = env(&d);
    let bundle = premade_bundle(&d);
    let img = synthetic_app(NEW_GIT, 0x8000, 35);
    let sh = Shared::new(cfg());
    let before = sh.h.program_flash();
    // the write's own bootloader read goes unanswered: the second READ at 0 of 12 sectors (the first is the override's
    // bootloader comparison; no backup is made now)
    let mut reads = 0;
    let mut port = sh.port(move |b: &[u8], h: &SimHandle| {
        if b.len() >= 18 && b[..2] == [0x02, 0x09] && be32(&b[12..]) == 0 && b[16] == 12 {
            reads += 1;
        }
        if reads == 2 {
            let mut f = h.faults();
            f.deaf_cable = true;
            h.set_faults(f);
        }
    });
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_write(
        &mut port,
        Gate0::Simulator,
        &write_req(&img, BackupChoice::Use(bundle)),
        &e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    let r = run(f, out, err);
    assert_eq!(
        r.f.code, EXIT_REFUSED,
        "refused before anything was written: {r:?}"
    );
    assert!(r.err.contains("failed before its first sector"), "{r:?}");
    assert!(
        r.err.contains("Nothing was written to the radio's flash"),
        "{r:?}"
    );
    assert!(
        r.err.contains("restarted") || r.err.contains("could not be restarted"),
        "{r:?}"
    );
    assert!(writes_in(&frames_since(&sh.h, 0)).is_empty());
    assert!(!d.join("flash-journal.json").exists());
    assert_eq!(sh.h.program_flash(), before);
}

/// M2: a changed bootloader (here: the read after the write served the next sector for sector 0, record and sum
/// alike, as `misplace` twice does) fails the write and is recorded in the journal, which every re-run then refuses
/// on, an empty one included.
#[test]
fn a_changed_bootloader_is_recorded_and_blocks_reruns() {
    let d = scratch("boot-changed");
    let e = env(&d);
    let bundle = premade_bundle(&d);
    let img = synthetic_app(NEW_GIT, 0x8000, 36);
    let sh = Shared::new(cfg());
    let mut port = sh.port(|b: &[u8], h: &SimHandle| {
        if b.len() > 16 && b[..2] == [0x02, 0x0E] && be32(&b[12..]) as usize == APP {
            let mut f = h.faults();
            f.misplace = vec![0, 0];
            h.set_faults(f);
        }
    });
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_write(
        &mut port,
        Gate0::Simulator,
        &write_req(&img, BackupChoice::Use(bundle.clone())),
        &e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    let r = run(f, out, err);
    assert_eq!(r.f.code, EXIT_WRITE_FAILED, "{r:?}");
    assert!(r.err.contains("BOOTLOADER CHANGED"), "{r:?}");
    let store = dm32_flash::journal::JournalStore::new(d.to_path_buf());
    let j = store.load().unwrap().expect("kept");
    assert!(j.failure.as_deref().unwrap().contains("BOOTLOADER CHANGED"));
    // the flash holds the image (only the read lied): a re-run would find nothing to write, and must not clear it
    let r = write(&sh, &write_req(&img, BackupChoice::Neither), &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(r.err.contains("recorded a failure"), "{r:?}");
    assert!(store.load().unwrap().unwrap().failure.is_some());
}

// --- the final fix wave ---

/// Review I2: a write that fails part way with the radio still powered (a sector that reads back wrong three times)
/// leaves the loader running; the same request again attaches to it (`stub.js` attach: a quiet line, one HELLO)
/// instead of speaking the debug link to it, and converges.
#[test]
fn a_rerun_attaches_to_the_loader_left_running() {
    let d = scratch("attach");
    let e = env(&d);
    let bundle = premade_bundle(&d);
    let img = synthetic_app(NEW_GIT, 0x8000, 40);
    let sh = Shared::new(cfg());
    let old = sh.h.program_flash();
    sh.h.arm_bad_writes(BadWrite { after: 0, count: 3 });
    let req = write_req(&img, BackupChoice::Use(bundle));
    let r = write(&sh, &req, &e, "");
    assert_eq!(r.f.code, EXIT_WRITE_FAILED, "{r:?}");
    assert_eq!(sh.h.line(), Line::Stub, "the loader still runs");
    assert!(r.err.contains("run the same command again"), "{r:?}");
    let r = write(&sh, &req, &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.out.contains("through a loader left running"), "{r:?}");
    assert_eq!(sh.h.program_flash(), want_after(&old, &img));
    assert!(!d.join("flash-journal.json").exists());
}

/// Ruling I4: restore-to-stock is a later stage. A bundle whose application area carries neither the RadioFoundry
/// nor the OpenDigitalRadio mark (`c7000.js` `analyze`) is refused before anything is sent.
#[test]
fn a_stock_bundle_is_not_restored() {
    let d = scratch("stock");
    let e = env(&d);
    let mut b = open_bundle(&premade_bundle(&d)).unwrap();
    for p in &mut b.parts {
        if p.what == What::Progmem {
            // a stock-like application: synthetic bytes without the RadioFoundry mark
            let app = dm32_sim::synthetic_image(0x4_0000, 0x5701);
            p.data[APP..APP + app.len()].copy_from_slice(&app);
        }
    }
    let path = d.join("stock.zip");
    write_bundle(&path, &b).unwrap();
    let sh = Shared::new(changed_radio(None));
    let r = restore(&sh, &restore_req(&path), &e, "");
    assert_eq!(r.f.code, EXIT_REFUSED, "{r:?}");
    assert!(
        r.err.contains("restore to stock comes in a later stage"),
        "{r:?}"
    );
    assert!(sh.h.stub_frames().is_empty());
}

/// Review M1: a changed bootloader whose journal record cannot be saved says so (never "recorded").
#[test]
fn a_changed_bootloader_that_cannot_be_recorded_says_so() {
    let d = scratch("boot-unrecorded");
    let e = env(&d);
    let bundle = premade_bundle(&d);
    let img = synthetic_app(NEW_GIT, 0x8000, 41);
    let sh = Shared::new(cfg());
    let blocker = d.join("flash-journal.json.partial");
    let mut port = sh.port(move |b: &[u8], h: &SimHandle| {
        if b.len() > 16 && b[..2] == [0x02, 0x0E] && be32(&b[12..]) as usize == APP {
            let mut f = h.faults();
            f.misplace = vec![0, 0];
            h.set_faults(f);
            // the journal's next save cannot land: its .partial is a directory (as root too)
            let _ = std::fs::create_dir_all(&blocker);
        }
    });
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_write(
        &mut port,
        Gate0::Simulator,
        &write_req(&img, BackupChoice::Use(bundle)),
        &e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    let r = run(f, out, err);
    assert_eq!(r.f.code, EXIT_WRITE_FAILED, "{r:?}");
    assert!(r.err.contains("BOOTLOADER CHANGED"), "{r:?}");
    assert!(r.err.contains("could NOT be recorded"), "{r:?}");
    assert!(!r.err.contains("the failure is recorded in"), "{r:?}");
}

/// Review M2: a recovery through the boot ROM (no chip UID) keeps the UID the interrupted write recorded.
#[test]
fn a_boot_rom_recovery_keeps_the_journal_uid() {
    let d = scratch("keep-uid");
    let e = env(&d);
    let bundle = premade_bundle(&d);
    let img = synthetic_app(NEW_GIT, 0x2_0000, 42);
    let sh = Shared::new(cfg());
    let store = dm32_flash::journal::JournalStore::new(d.to_path_buf());
    sh.h.arm_power_cut_after_writes(3);
    let r = write(&sh, &write_req(&img, BackupChoice::Use(bundle)), &e, "");
    assert_eq!(r.f.code, EXIT_WRITE_FAILED, "{r:?}");
    let uid = Some("11111111-22222222-33333333".to_string());
    assert_eq!(store.load().unwrap().unwrap().chip_uid, uid);
    // the recovery is cut too: the journal it saved still names the radio
    sh.h.arm_power_cut_after_writes(3);
    let mut req = write_req(&img, BackupChoice::Neither);
    req.entry = Entry::BootRom;
    let r = write(&sh, &req, &e, "");
    assert_eq!(r.f.code, EXIT_WRITE_FAILED, "{r:?}");
    assert_eq!(store.load().unwrap().unwrap().chip_uid, uid);
}

/// Spec 8.2: a radio whose family cannot be told (both families' feature tokens) still takes every flash command: the
/// flasher is the way out of an unknown build. A backup, then a write, verified.
#[test]
fn flash_still_works_on_unknown() {
    let d = scratch("unknown-family");
    let e = env(&d);
    let mut c = cfg();
    c.version_text = c.version_text.replace("features=", "features=BT_PTT,");
    let sh = Shared::new(c);
    let r = backup(&sh, &e);
    assert_eq!(r.f.code, 0, "{r:?}");
    assert!(r.f.bundle.as_ref().is_some_and(|b| b.exists()), "{r:?}");
    let old = sh.h.program_flash();
    let img = synthetic_app(NEW_GIT, 0x2_0000, 5);
    let r = write(&sh, &write_req(&img, BackupChoice::Fresh), &e, "");
    assert_eq!(r.f.code, 0, "{r:?}");
    assert_eq!(sh.h.program_flash(), want_after(&old, &img));
    assert!(
        r.out.contains("done: written, verified byte for byte"),
        "{r:?}"
    );
}
