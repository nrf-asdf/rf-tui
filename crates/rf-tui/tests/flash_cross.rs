//! R3 Task 2: a firmware install (`flash write`) or restore (`flash restore`) that changes the radio's firmware family
//! first reads the radio's codeplug and runs R2's migration check (spec G2, rulings 8.1 and 8.2), on the simulated
//! radio through the library entry (`gates::flash`), as the binary runs it.
//!
//! Every refusal is judged from the sim's own records: no stub frame (the loader was never sent), the program flash
//! unchanged, and no backup bundle under the data dir.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use dm32_codeplug::Family;
use dm32_codeplug::family::Hit;
use dm32_codeplug::image::Image;
use dm32_codeplug::model::decode;
use dm32_flash::handoff::Entry;
use dm32_proto::version::RadioFamily;
use dm32_sim::{BadWrite, Line, SimConfig, SimHandle, synthetic_app};
use rf_tui::flash_cmd::{FlashCmd, WriteArgs, run_on, sim_env};
use rf_tui::gates::flash::{
    BackupChoice, FlashBackupRequest, FlashEnv, FlashRestoreRequest, FlashWriteRequest, Flashed,
    run_flash_backup, run_flash_restore, run_flash_write,
};
use rf_tui::gates::real_port::Gate0;
use rf_tui::gates::{EXIT_REFUSED, accepted_hash};
use rf_tui::sim::SimPort;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");
const UPSTREAM: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");
const FORK_GIT: &str = "144fc773";
const UPSTREAM_GIT: &str = "dd35ee19";

/// The same-family install's plan, pinned before R3 Task 2 (`same_family_install_byte_identical`): its stdout, the
/// scratch dir written `$DIR` and the backup's time-stamped name `BACKUP.zip`, for its dry run and its write, and its
/// hash.
const SAME_FAMILY_DRY: &str = "\
backup saved: $DIR/radios/11111111-22222222-33333333/backups/BACKUP.zip
calibration: found (page id 2) at data flash 0x005000
radio: Baofeng DM-32UV through the debug link, chip UID 11111111-22222222-33333333
image: 32768 bytes, SHA-256 75b1f42bb97933c032a759789a943d58f1428725fdf77cac4279037d76177f6f (no manifest), board string checked
backup: made now, $DIR/radios/11111111-22222222-33333333/backups/BACKUP.zip
codec slot: valid, kept (not written)
plan: 8 of 8 sectors differ: 32768 bytes to write, about 4 s; the first application sector last
  sectors: 0x0300D000-0x03013000, 0x0300C000
after the restart VERSION must say git=144fc773
plan hash 89f31713919493a11d385d653235d3bcecd034d8610020e908e738b88e451714
dry run: nothing was written
";
const SAME_FAMILY_WRITE: &str = "\
backup saved: $DIR/radios/11111111-22222222-33333333/backups/BACKUP.zip
calibration: found (page id 2) at data flash 0x005000
radio: Baofeng DM-32UV through the debug link, chip UID 11111111-22222222-33333333
image: 32768 bytes, SHA-256 75b1f42bb97933c032a759789a943d58f1428725fdf77cac4279037d76177f6f (no manifest), board string checked
backup: made now, $DIR/radios/11111111-22222222-33333333/backups/BACKUP.zip
codec slot: valid, kept (not written)
plan: 8 of 8 sectors differ: 32768 bytes to write, about 4 s; the first application sector last
  sectors: 0x0300D000-0x03013000, 0x0300C000
after the restart VERSION must say git=144fc773
plan hash 89f31713919493a11d385d653235d3bcecd034d8610020e908e738b88e451714
written 8 sectors (0 rewritten after a wrong read-back), 0 already right; verified all 8 byte for byte; bootloader unchanged (SHA-256 136349acae4b164813e6bcd9b48b75b53a9870a8510aa50617fcc1560c5404cd)
the radio answers: git=144fc773, codec=dm32-048
identity matched (VERSION git= is the image's own git string)
done: written, verified byte for byte, the radio runs the image with its codec
";
const SAME_FAMILY_HASH: &str = "89f31713919493a11d385d653235d3bcecd034d8610020e908e738b88e451714";

/// A scratch dir under the system's temp dir, removed when the test is done with it.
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
    let d = std::env::temp_dir().join(format!(
        "dm32-flash-cross-{}-{n}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Scratch(d)
}

/// `b` read as `f`, without the channels `gone`, encoded.
fn without(b: &[u8], f: Family, gone: &[u16]) -> Vec<u8> {
    let mut cp = decode(&Image::from_bytes(b), f);
    for n in gone {
        cp.remove_channel(*n).unwrap();
    }
    dm32_codeplug::model::encode(&cp).unwrap().bytes().to_vec()
}

/// The fork's modes corpus without its AM channel (as `write_cmd.rs`): on its way to upstream, per-channel DMR AES
/// (A1, channel 14) and Basic privacy (A2, channel 13), the two class (a) hits.
fn fork_class_a() -> Vec<u8> {
    without(MODES, Family::Fork, &[8])
}

/// The fork's corpus without its AM and parked-kind channels: no marker of either family (Neutral), plain FM/DMR.
fn neutral() -> Vec<u8> {
    let img = without(CORPUS, Family::Fork, &[22, 23, 24, 25, 26]);
    assert_eq!(
        dm32_codeplug::family::image_family(&Image::from_bytes(&img)),
        dm32_codeplug::family::ImageFamily::Neutral
    );
    img
}

/// Upstream's corpus without its two fork-marked records (channel 52, keyring key 3) and its NXDN scrambler channel 46
/// (as `write_cmd.rs`'s `upstream_b_only`): upstream's signs only.
fn upstream_only() -> Vec<u8> {
    let mut cp = decode(&Image::from_bytes(UPSTREAM), Family::Fork);
    for n in [46, 52] {
        cp.remove_channel(n).unwrap();
    }
    while !cp.keyring().keys().is_empty() {
        cp.remove_key(0).unwrap();
    }
    let img = dm32_codeplug::model::encode(&cp).unwrap();
    assert!(matches!(
        dm32_codeplug::family::image_family(&img),
        dm32_codeplug::family::ImageFamily::Upstream { .. }
    ));
    img.bytes().to_vec()
}

fn fork_radio(codeplug: &[u8]) -> SimConfig {
    SimConfig::firmware_dm32().with_codeplug(codeplug)
}

fn upstream_radio(codeplug: &[u8]) -> SimConfig {
    SimConfig::upstream().with_codeplug(codeplug)
}

/// A firmware image of the family whose known git is `git` (`synthetic_app`: the board name, the RadioFoundry mark and
/// the git string the radio's VERSION will say).
fn image(git: &str) -> Vec<u8> {
    synthetic_app(git, 0x8000, 7)
}

fn write_req(image: &[u8]) -> FlashWriteRequest {
    FlashWriteRequest {
        image: image.to_vec(),
        manifest: None,
        entry: Entry::DebugLink,
        backup: BackupChoice::Fresh,
        data_flash: false,
        dry_run: false,
        yes: true,
        allow_scripted: false,
        expect_plan: None,
        accept_clear_transmit: false,
        clear_by_typing: false,
    }
}

fn dry(r: &FlashWriteRequest) -> FlashWriteRequest {
    FlashWriteRequest {
        dry_run: true,
        yes: false,
        ..r.clone()
    }
}

fn env(dir: &Path, radio: Option<RadioFamily>) -> FlashEnv {
    let mut e = sim_env(dir.to_path_buf());
    e.radio_family = radio;
    e
}

/// A run's outcome, what it printed, and the radio it ran on.
struct Run {
    f: Flashed,
    out: String,
    err: String,
    h: SimHandle,
    /// The radio's program flash before the run.
    before: Vec<u8>,
}

impl Run {
    fn text(&self) -> String {
        format!("{}\n--- stderr ---\n{}", self.out, self.err)
    }

    /// The plan hash the run printed.
    fn hash(&self) -> String {
        self.out
            .lines()
            .find_map(|l| l.strip_prefix("plan hash "))
            .unwrap_or_else(|| panic!("no plan hash:\n{}", self.text()))
            .to_string()
    }

    /// The radio's codeplug reads over the run: the fast protocol's SUMS and READ, and the X path's `R` reads.
    fn codeplug_reads(&self) -> u32 {
        self.h.fast_requests(1) + self.h.fast_requests(2) + self.h.cps_stats().reads
    }

    /// Refused before the loader: exit 3, no stub frame, the program flash as it was, and no backup bundle.
    fn assert_refused_nothing_sent(&self, dir: &Path) {
        assert_eq!(self.f.code, EXIT_REFUSED, "{}", self.text());
        assert!(
            self.h.stub_frames().is_empty(),
            "the loader was not sent:\n{}",
            self.text()
        );
        assert_eq!(self.h.program_flash(), self.before, "nothing written");
        assert!(self.f.bundle.is_none(), "{}", self.text());
        assert_eq!(bundles(dir), Vec::<PathBuf>::new(), "no backup made");
    }

    fn assert_written(&self, git: &str) {
        assert_eq!(self.f.code, 0, "{}", self.text());
        assert!(self.f.report.is_some(), "{}", self.text());
        let pm = self.h.program_flash();
        assert_ne!(pm, self.before, "{}", self.text());
        let want = image(git);
        assert_eq!(&pm[0xC000..0xC000 + want.len()], &want[..]);
    }
}

/// Every backup bundle (`.zip`) under `dir`.
fn bundles(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "zip") {
                found.push(p);
            }
        }
    }
    found
}

fn write_on(
    cfg: SimConfig,
    req: &FlashWriteRequest,
    e: &FlashEnv,
    typed: &str,
    tweak: impl FnOnce(&SimHandle),
) -> Run {
    // the boot ROM path: the radio is switched on at the first read the tool makes waiting for its greeting
    let mut port = SimPort::new(cfg, req.entry == Entry::BootRom);
    let h = port.handle();
    tweak(&h);
    let before = h.program_flash();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_write(
        &mut port,
        Gate0::Simulator,
        req,
        e,
        &mut Cursor::new(typed.as_bytes().to_vec()),
        &mut out,
        &mut err,
    );
    Run {
        f,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
        h,
        before,
    }
}

fn write(cfg: SimConfig, req: &FlashWriteRequest, e: &FlashEnv, typed: &str) -> Run {
    write_on(cfg, req, e, typed, |_| {})
}

/// The class (a) hit ids a run's outcome carried as accepted.
fn accepted_ids(r: &Run) -> Vec<&'static str> {
    r.f.plan
        .as_ref()
        .map(|p| p.accepted.iter().map(|h| h.id).collect())
        .unwrap_or_default()
}

/// `out` with the scratch dir as `$DIR` and the backup's time-stamped file name as `BACKUP.zip`.
fn normalised(out: &str, dir: &Path) -> String {
    let mut s = out.replace(&dir.display().to_string(), "$DIR");
    while let Some(at) = s.find("DM32UV_Backup_") {
        let end = s[at..].find(".zip").map(|e| at + e + 4).unwrap();
        s.replace_range(at..end, "BACKUP.zip");
    }
    s
}

// --- same family: byte-identical to before ---

/// A fork image on a fork radio: the plan's lines, its hash and the write's output as pinned before this task, and no
/// codeplug read (the radio's codeplug is not consulted).
#[test]
fn same_family_install_byte_identical() {
    let d = scratch("same");
    let e = env(&d, Some(RadioFamily::Fork));
    let req = write_req(&image(FORK_GIT));
    let r = write(fork_radio(&fork_class_a()), &dry(&req), &e, "");
    assert_eq!(r.f.code, 0, "{}", r.text());
    assert_eq!(normalised(&r.out, &d), SAME_FAMILY_DRY);
    assert_eq!(r.hash(), SAME_FAMILY_HASH);
    assert_eq!(r.codeplug_reads(), 0, "{}", r.text());
    let w = FlashWriteRequest {
        expect_plan: Some(SAME_FAMILY_HASH.into()),
        ..req
    };
    let r = write(fork_radio(&fork_class_a()), &w, &e, "");
    r.assert_written(FORK_GIT);
    assert_eq!(normalised(&r.out, &d), SAME_FAMILY_WRITE);
    assert_eq!(r.codeplug_reads(), 0, "{}", r.text());
    assert_eq!(accepted_ids(&r), Vec::<&str>::new());
}

// --- across the families: the migration check ---

/// The fork radio holding a codeplug with per-channel DMR AES and Basic privacy, the upstream image, `--yes
/// --expect-plan` without the acceptance: refused, exit 3, the two hits listed, nothing sent past the codeplug read.
#[test]
fn fork_radio_upstream_image_class_a_refused() {
    let d = scratch("refused");
    let e = env(&d, Some(RadioFamily::Fork));
    let req = FlashWriteRequest {
        expect_plan: Some("0".repeat(64)),
        ..write_req(&image(UPSTREAM_GIT))
    };
    let r = write(fork_radio(&fork_class_a()), &req, &e, "");
    r.assert_refused_nothing_sent(&d);
    assert!(
        r.codeplug_reads() > 0,
        "the codeplug was read: {}",
        r.text()
    );
    for id in ["A1", "A2"] {
        assert!(
            r.out.contains(&format!("  {id} channel ")),
            "{id} listed:\n{}",
            r.text()
        );
    }
    assert!(
        r.out.contains(
            "migration check: a codeplug made for the DM32-nxdn-p25 fork, read by upstream RadioFoundry"
        ),
        "{}",
        r.text()
    );
    assert!(r.err.contains("--accept-clear-transmit"), "{}", r.text());
    // the plan was never made: no hash printed
    assert!(!r.out.contains("plan hash "), "{}", r.text());
}

/// The same with `--accept-clear-transmit`: written; the plan hash is not the plain one, and is the plain one bound
/// to the accepted hits (`accepted_hash`, `plan_hash_accepted`'s rule).
#[test]
fn cross_family_accepted_with_flag() {
    let d = scratch("accepted");
    let req = FlashWriteRequest {
        accept_clear_transmit: true,
        ..write_req(&image(UPSTREAM_GIT))
    };
    // the plain plan of the same radio and image: the radio's family unknown, so nothing is checked
    let plain = write(fork_radio(&fork_class_a()), &dry(&req), &env(&d, None), "");
    assert_eq!(plain.f.code, 0, "{}", plain.text());
    assert_eq!(plain.codeplug_reads(), 0);
    let r = write(
        fork_radio(&fork_class_a()),
        &req,
        &env(&d, Some(RadioFamily::Fork)),
        "",
    );
    r.assert_written(UPSTREAM_GIT);
    assert_eq!(accepted_ids(&r), vec!["A1", "A2"]);
    let accepted: Vec<Hit> = r.f.plan.as_ref().unwrap().accepted.clone();
    assert_ne!(r.hash(), plain.hash());
    assert_eq!(r.hash(), accepted_hash(&plain.hash(), &accepted));
    assert_eq!(r.f.plan.as_ref().unwrap().hash, r.hash());
    // R23's warning line stays in the plan, and the accepted hits are named there
    assert!(
        r.out
            .lines()
            .any(|l| l.starts_with("warning: this firmware is for upstream RadioFoundry")),
        "{}",
        r.text()
    );
    assert!(
        r.out
            .contains("2 class (a) accepted (--accept-clear-transmit)"),
        "{}",
        r.text()
    );
}

/// Ruling 8.2: a dry run without the acceptance is not refused: the hits, the plan and its hash, and a line saying
/// the write needs `--accept-clear-transmit`. Nothing written.
#[test]
fn dry_run_shows_hits_and_plan() {
    let d = scratch("dry");
    let e = env(&d, Some(RadioFamily::Fork));
    let r = write(
        fork_radio(&fork_class_a()),
        &dry(&write_req(&image(UPSTREAM_GIT))),
        &e,
        "",
    );
    assert_eq!(r.f.code, 0, "{}", r.text());
    for id in ["A1", "A2"] {
        assert!(r.out.contains(&format!("  {id} channel ")), "{}", r.text());
    }
    assert!(r.out.contains("plan: "), "{}", r.text());
    let _ = r.hash();
    assert!(
        r.out
            .lines()
            .any(|l| l.contains("--accept-clear-transmit") && l.contains("class (a)")),
        "{}",
        r.text()
    );
    assert!(
        r.out.contains("dry run: nothing was written"),
        "{}",
        r.text()
    );
    assert_eq!(r.h.program_flash(), r.before);
    // the hash binds the class (a) set the dry run listed
    assert_eq!(accepted_ids(&r), vec!["A1", "A2"]);
}

/// Review Focus 4: the dry run's hash with `--yes --expect-plan` and no acceptance is refused (nothing sent); with
/// `--accept-clear-transmit` it matches and the image is written.
#[test]
fn dry_run_hash_binds_accepted_set() {
    let d = scratch("binds");
    let e = env(&d, Some(RadioFamily::Fork));
    let req = write_req(&image(UPSTREAM_GIT));
    let dry_run = write(fork_radio(&fork_class_a()), &dry(&req), &e, "");
    assert_eq!(dry_run.f.code, 0, "{}", dry_run.text());
    let hash = dry_run.hash();
    let d2 = scratch("binds-no-flag");
    let no_flag = FlashWriteRequest {
        expect_plan: Some(hash.clone()),
        ..req.clone()
    };
    let r = write(
        fork_radio(&fork_class_a()),
        &no_flag,
        &env(&d2, Some(RadioFamily::Fork)),
        "",
    );
    r.assert_refused_nothing_sent(&d2);
    let flag = FlashWriteRequest {
        accept_clear_transmit: true,
        ..no_flag
    };
    let r = write(fork_radio(&fork_class_a()), &flag, &e, "");
    r.assert_written(UPSTREAM_GIT);
    assert_eq!(r.hash(), hash);
}

/// A plain FM/DMR codeplug (no family's marks) on its way from the fork to upstream: checked as the radio's family,
/// only class (a) considered, none: written, with the plain plan hash.
#[test]
fn plain_codeplug_cross_family_no_class_a() {
    let d = scratch("plain");
    let req = write_req(&image(UPSTREAM_GIT));
    let plain = write(fork_radio(&neutral()), &dry(&req), &env(&d, None), "");
    assert_eq!(plain.f.code, 0, "{}", plain.text());
    let r = write(
        fork_radio(&neutral()),
        &req,
        &env(&d, Some(RadioFamily::Fork)),
        "",
    );
    r.assert_written(UPSTREAM_GIT);
    assert!(r.codeplug_reads() > 0, "{}", r.text());
    assert!(
        r.out.contains("migration check: family unknown"),
        "{}",
        r.text()
    );
    assert!(
        r.out
            .contains("the radio's codeplug shows no sign of either firmware family"),
        "{}",
        r.text()
    );
    assert!(!r.out.contains("class (a) hits:"), "{}", r.text());
    assert_eq!(r.hash(), plain.hash());
    assert_eq!(accepted_ids(&r), Vec::<&str>::new());
}

/// Ruling 8.1: a codeplug already marked for the image's family (upstream marks, on a fork radio, upstream image)
/// gets no check: no hits section, written.
#[test]
fn upstream_marked_codeplug_to_upstream_unchecked() {
    let d = scratch("marked");
    let r = write(
        fork_radio(&upstream_only()),
        &write_req(&image(UPSTREAM_GIT)),
        &env(&d, Some(RadioFamily::Fork)),
        "",
    );
    r.assert_written(UPSTREAM_GIT);
    assert!(r.codeplug_reads() > 0, "{}", r.text());
    // no hits section and no counts line; R23's line points at the check, whose line says it is made for upstream
    assert!(!r.out.contains("migration check:"), "{}", r.text());
    assert!(!r.out.contains("migration check (above)"), "{}", r.text());
    assert!(
        r.out
            .contains("codeplug: made for upstream RadioFoundry already"),
        "{}",
        r.text()
    );
    assert_eq!(accepted_ids(&r), Vec::<&str>::new());
}

/// Review Focus 1: the link drops during the codeplug read (the fast protocol's READs lost; on a radio answering only
/// through the CPS shim, the X path's reads failing part way): refused, exit 3, nothing sent, no backup, even with
/// the acceptance given.
#[test]
fn cross_family_read_failure_refuses() {
    let fast = |h: &SimHandle| {
        let mut f = h.faults();
        f.drop_fast_frame = (1..=400).map(|k| (2, k)).collect();
        h.set_faults(f);
    };
    let shim = |h: &SimHandle| {
        let mut f = h.faults();
        f.io_error_after_reads = Some(3);
        h.set_faults(f);
    };
    let mut shim_only = fork_radio(&fork_class_a());
    shim_only.debug_link = false;
    type Fault<'a> = &'a dyn Fn(&SimHandle);
    let cases: [(SimConfig, Fault<'_>); 2] =
        [(fork_radio(&fork_class_a()), &fast), (shim_only, &shim)];
    for (cfg, fault) in cases {
        let d = scratch("read-fails");
        let req = FlashWriteRequest {
            accept_clear_transmit: true,
            ..write_req(&image(UPSTREAM_GIT))
        };
        let r = write_on(cfg, &req, &env(&d, Some(RadioFamily::Fork)), "", |h| {
            fault(h)
        });
        r.assert_refused_nothing_sent(&d);
        assert!(r.codeplug_reads() > 0, "{}", r.text());
        assert!(r.err.contains("codeplug"), "{}", r.text());
    }
}

/// Review Focus 2: the radio's family Unknown, or an image whose family can't be told (an unknown git, no manifest):
/// no read, no check, the plan as it was.
#[test]
fn unknown_family_either_side_warns_only() {
    // an Unknown radio, the upstream image
    let d = scratch("unknown-radio");
    let req = write_req(&image(UPSTREAM_GIT));
    let before = write(fork_radio(&fork_class_a()), &dry(&req), &env(&d, None), "");
    for radio in [Some(RadioFamily::Unknown), None] {
        let r = write(fork_radio(&fork_class_a()), &dry(&req), &env(&d, radio), "");
        assert_eq!(r.f.code, 0, "{}", r.text());
        assert_eq!(r.codeplug_reads(), 0, "{}", r.text());
        assert!(!r.out.contains("migration check"), "{}", r.text());
        assert_eq!(r.hash(), before.hash());
    }
    let r = write(
        fork_radio(&fork_class_a()),
        &req,
        &env(&d, Some(RadioFamily::Unknown)),
        "",
    );
    r.assert_written(UPSTREAM_GIT);
    assert_eq!(r.codeplug_reads(), 0, "{}", r.text());

    // a fork radio, an image of no known family
    let d = scratch("unknown-image");
    let r = write(
        fork_radio(&fork_class_a()),
        &write_req(&image("0badc0de")),
        &env(&d, Some(RadioFamily::Fork)),
        "",
    );
    r.assert_written("0badc0de");
    assert_eq!(r.codeplug_reads(), 0, "{}", r.text());
    assert!(!r.out.contains("migration check"), "{}", r.text());
    assert!(!r.out.contains("warning: this firmware"), "{}", r.text());
}

/// A fork bundle (`flash backup` of a fork radio holding the fork's corpus; its `firmware_now` git the fork's), saved
/// under `dir`.
fn fork_bundle(dir: &Path) -> PathBuf {
    let mut port = SimPort::new(fork_radio(CORPUS), false);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let b = run_flash_backup(
        &mut port,
        Gate0::Simulator,
        &FlashBackupRequest {
            entry: Entry::DebugLink,
            data_flash: false,
        },
        &env(dir, Some(RadioFamily::Fork)),
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    assert_eq!(b.code, 0, "{}", String::from_utf8_lossy(&err));
    let bundle = b.bundle.unwrap();
    let meta = dm32_flash::bundle::open_bundle(&bundle).unwrap().meta;
    assert_eq!(meta.firmware_now["git"], FORK_GIT);
    bundle
}

fn restore_req(bundle: &Path) -> FlashRestoreRequest {
    FlashRestoreRequest {
        bundle: bundle.to_path_buf(),
        entry: Entry::DebugLink,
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

fn restore_on(
    cfg: SimConfig,
    req: &FlashRestoreRequest,
    e: &FlashEnv,
    tweak: impl FnOnce(&SimHandle),
) -> Run {
    let mut port = SimPort::new(cfg, false);
    let h = port.handle();
    tweak(&h);
    let before = h.program_flash();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_restore(
        &mut port,
        Gate0::Simulator,
        req,
        e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    Run {
        f,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
        h,
        before,
    }
}

/// A restore across the families: a fork bundle to an upstream radio holding upstream's corpus, whose NXDN scrambler
/// channel (U2) may transmit in the clear on the fork: refused without the acceptance; restored with it.
#[test]
fn restore_across_families_checked() {
    let made = scratch("fork-bundle");
    let bundle = fork_bundle(&made);
    let d = scratch("restore-refused");
    let up = Some(RadioFamily::Upstream);
    let r = restore_on(
        upstream_radio(UPSTREAM),
        &restore_req(&bundle),
        &env(&d, up),
        |_| {},
    );
    r.assert_refused_nothing_sent(&d);
    assert!(r.out.contains("  U2 channel "), "{}", r.text());
    assert!(
        r.out.contains(
            "migration check: a codeplug made for upstream RadioFoundry, read by the DM32-nxdn-p25 fork"
        ),
        "{}",
        r.text()
    );
    let d = scratch("restore-accepted");
    let req = FlashRestoreRequest {
        accept_clear_transmit: true,
        ..restore_req(&bundle)
    };
    let r = restore_on(upstream_radio(UPSTREAM), &req, &env(&d, up), |_| {});
    assert_eq!(r.f.code, 0, "{}", r.text());
    assert!(r.f.report.is_some(), "{}", r.text());
    assert_ne!(r.h.program_flash(), r.before);
    assert_eq!(accepted_ids(&r), vec!["U2"]);
}

/// A cross-family restore's dry run (ruling 8.2): not refused; U2 listed, the plan shown, the line naming
/// `--accept-clear-transmit`, the hit bound; nothing written.
#[test]
fn restore_cross_family_dry_run_lists_without_refusing() {
    let made = scratch("fork-bundle-dry");
    let bundle = fork_bundle(&made);
    let d = scratch("restore-dry");
    let req = FlashRestoreRequest {
        dry_run: true,
        yes: false,
        ..restore_req(&bundle)
    };
    let r = restore_on(
        upstream_radio(UPSTREAM),
        &req,
        &env(&d, Some(RadioFamily::Upstream)),
        |_| {},
    );
    assert_eq!(r.f.code, 0, "{}", r.text());
    assert!(r.out.contains("  U2 channel "), "{}", r.text());
    assert!(
        r.out
            .lines()
            .any(|l| l.contains("--accept-clear-transmit") && l.contains("class (a)")),
        "{}",
        r.text()
    );
    assert!(
        r.out.contains("dry run: nothing was written"),
        "{}",
        r.text()
    );
    assert_eq!(r.h.program_flash(), r.before);
    assert_eq!(accepted_ids(&r), vec!["U2"]);
}

/// A cross-family restore whose codeplug read fails: refused, nothing sent, no backup, even with the acceptance.
#[test]
fn restore_cross_family_read_failure_refuses() {
    let made = scratch("fork-bundle-fail");
    let bundle = fork_bundle(&made);
    let d = scratch("restore-read-fails");
    let req = FlashRestoreRequest {
        accept_clear_transmit: true,
        ..restore_req(&bundle)
    };
    let r = restore_on(
        upstream_radio(UPSTREAM),
        &req,
        &env(&d, Some(RadioFamily::Upstream)),
        |h| {
            let mut f = h.faults();
            f.drop_fast_frame = (1..=400).map(|k| (2, k)).collect();
            h.set_faults(f);
        },
    );
    r.assert_refused_nothing_sent(&d);
    assert!(r.err.contains("codeplug could not be read"), "{}", r.text());
}

/// The same-family restore's output, pinned before R3 Task 2 (as `SAME_FAMILY_DRY`; the bundle's creation time written
/// `$CREATED`).
const RESTORE_SAME_DRY: &str = "\
backup saved: $DIR/dry/radios/11111111-22222222-33333333/backups/BACKUP.zip
calibration: found (page id 2) at data flash 0x005000
radio: Baofeng DM-32UV through the debug link, chip UID 11111111-22222222-33333333
restore: $DIR/made/radios/11111111-22222222-33333333/backups/BACKUP.zip (made $CREATED, rf-tui $VERSION), program memory SHA-256 81e6e18f84267d857a5c3bbdb1e7f6cdc5a836c41e0ecedf7d0d523c103be973: the application area and the codec slot, never the bootloader
which radio: the backup's chip UID is this radio's
backup: made now, $DIR/dry/radios/11111111-22222222-33333333/backups/BACKUP.zip
plan: 1 of 244 sectors differ: 4096 bytes to write, about 3 s; the first application sector last
  sectors: 0x0300D000
after the restart VERSION must say git=144fc773
plan hash 219aa4a2db318b9dfa170ab895ea4e05925535298b82890520909f15373c44a1
dry run: nothing was written
";
const RESTORE_SAME_WRITE: &str = "\
backup saved: $DIR/write/radios/11111111-22222222-33333333/backups/BACKUP.zip
calibration: found (page id 2) at data flash 0x005000
radio: Baofeng DM-32UV through the debug link, chip UID 11111111-22222222-33333333
restore: $DIR/made/radios/11111111-22222222-33333333/backups/BACKUP.zip (made $CREATED, rf-tui $VERSION), program memory SHA-256 81e6e18f84267d857a5c3bbdb1e7f6cdc5a836c41e0ecedf7d0d523c103be973: the application area and the codec slot, never the bootloader
which radio: the backup's chip UID is this radio's
backup: made now, $DIR/write/radios/11111111-22222222-33333333/backups/BACKUP.zip
plan: 1 of 244 sectors differ: 4096 bytes to write, about 3 s; the first application sector last
  sectors: 0x0300D000
after the restart VERSION must say git=144fc773
plan hash 219aa4a2db318b9dfa170ab895ea4e05925535298b82890520909f15373c44a1
restored 1 sectors (0 rewritten after a wrong read-back), 243 already right; verified all 244 byte for byte; bootloader unchanged (SHA-256 136349acae4b164813e6bcd9b48b75b53a9870a8510aa50617fcc1560c5404cd)
the radio answers: git=144fc773, codec=dm32-048
identity matched (VERSION git= is the image's own git string)
done: written, verified byte for byte, the radio runs the image with its codec
";

/// A fork bundle restored to a fork radio whose application differs in one sector: the output and plan hash as
/// pinned before this task, and no codeplug read.
#[test]
fn restore_same_family_byte_identical() {
    let d = scratch("restore-same");
    let bundle = fork_bundle(&d.join("made"));
    let changed = || {
        let mut c = fork_radio(CORPUS);
        for b in &mut c.program_flash[0xD000..0xD100] {
            *b ^= 0x5A;
        }
        c
    };
    let created = |out: &str| {
        let s = normalised(out, &d);
        match (s.find("(made "), s.find(", rf-tui ")) {
            (Some(a), Some(b)) => format!("{}(made $CREATED{}", &s[..a], &s[b..]).replace(
                concat!("rf-tui ", env!("CARGO_PKG_VERSION")),
                "rf-tui $VERSION",
            ),
            _ => s,
        }
    };
    for (dry, sub, want) in [
        (true, "dry", RESTORE_SAME_DRY),
        (false, "write", RESTORE_SAME_WRITE),
    ] {
        let req = FlashRestoreRequest {
            dry_run: dry,
            yes: !dry,
            ..restore_req(&bundle)
        };
        let r = restore_on(
            changed(),
            &req,
            &env(&d.join(sub), Some(RadioFamily::Fork)),
            |_| {},
        );
        assert_eq!(r.f.code, 0, "{}", r.text());
        assert_eq!(created(&r.out), want);
        assert_eq!(r.codeplug_reads(), 0, "{}", r.text());
        assert_eq!(accepted_ids(&r), Vec::<&str>::new());
    }
}

/// The typed `clear N` is taken only where the request allows it (the TUI): `clear 2` for the two hits goes on to
/// `write N` and writes; `clear 1` refuses; without `clear_by_typing` a typed `clear 2` is still refused.
#[test]
fn typed_clear_only_when_clear_by_typing() {
    let d = scratch("typed");
    let e = env(&d, Some(RadioFamily::Fork));
    let base = FlashWriteRequest {
        yes: false,
        ..write_req(&image(UPSTREAM_GIT))
    };
    let sectors = write(fork_radio(&fork_class_a()), &dry(&base), &e, "")
        .f
        .plan
        .unwrap()
        .sectors;
    let typing = FlashWriteRequest {
        clear_by_typing: true,
        ..base.clone()
    };
    let r = write(
        fork_radio(&fork_class_a()),
        &typing,
        &e,
        &format!("clear 2\nwrite {sectors}\n"),
    );
    r.assert_written(UPSTREAM_GIT);
    assert_eq!(accepted_ids(&r), vec!["A1", "A2"]);
    assert!(r.out.contains("typed `clear N`"), "{}", r.text());

    let d1 = scratch("typed-wrong");
    let r = write(
        fork_radio(&fork_class_a()),
        &typing,
        &env(&d1, Some(RadioFamily::Fork)),
        &format!("clear 1\nwrite {sectors}\n"),
    );
    r.assert_refused_nothing_sent(&d1);

    let d2 = scratch("typed-not-allowed");
    let r = write(
        fork_radio(&fork_class_a()),
        &base,
        &env(&d2, Some(RadioFamily::Fork)),
        &format!("clear 2\nwrite {sectors}\n"),
    );
    r.assert_refused_nothing_sent(&d2);
}

/// The CLI's entry (`flash_cmd::run_on`, what `flash write --port sim` runs): `--accept-clear-transmit` reaches the
/// gate and writes; without it a typed `clear 2` is no acceptance (the CLI never takes one).
#[test]
fn cli_flag_accepts_typed_clear_does_not() {
    let d = scratch("cli");
    let img = d.join("fw.bin");
    std::fs::write(&img, image(UPSTREAM_GIT)).unwrap();
    let args = |accept: bool| WriteArgs {
        port: "sim".into(),
        any_cable: false,
        image: img.clone(),
        slow_cable: false,
        manifest: None,
        backup: true,
        use_backup: None,
        data_flash: false,
        dry_run: false,
        yes: false,
        expect_plan: None,
        accept_clear_transmit: accept,
    };
    let cli = |accept: bool, typed: &str, dir: &Path| -> Run {
        let mut port = SimPort::new(fork_radio(&fork_class_a()), false);
        let h = port.handle();
        let before = h.program_flash();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_on(
            &FlashCmd::Write(args(accept)),
            &mut port,
            &env(dir, Some(RadioFamily::Fork)),
            &mut Cursor::new(typed.as_bytes().to_vec()),
            &mut out,
            &mut err,
        );
        Run {
            f: Flashed {
                code,
                ..Flashed::default()
            },
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
            h,
            before,
        }
    };
    let d1 = scratch("cli-typed");
    cli(false, "clear 2\nwrite 8\n", &d1).assert_refused_nothing_sent(&d1);
    let r = cli(true, "write 8\n", &d);
    assert_eq!(r.f.code, 0, "{}", r.text());
    assert_ne!(r.h.program_flash(), r.before);
    assert!(
        r.out
            .contains("2 class (a) accepted (--accept-clear-transmit)"),
        "{}",
        r.text()
    );
}

/// The TUI's "Plan only" (a dry run with `clear_by_typing`): the pending line names the typed `clear N`, not the flag.
#[test]
fn tui_plan_only_names_the_typed_clear() {
    let d = scratch("plan-only");
    let req = FlashWriteRequest {
        clear_by_typing: true,
        ..dry(&write_req(&image(UPSTREAM_GIT)))
    };
    let r = write(
        fork_radio(&fork_class_a()),
        &req,
        &env(&d, Some(RadioFamily::Fork)),
        "",
    );
    assert_eq!(r.f.code, 0, "{}", r.text());
    assert!(
        r.out.contains(
            "2 class (a), not accepted: these channels may transmit in the clear, and the write will need the typed \
             `clear 2`"
        ),
        "{}",
        r.text()
    );
    assert!(!r.out.contains("--accept-clear-transmit,"), "{}", r.text());
}

/// Ruling R4: a cross-family write that fails part way with the radio still powered leaves the loader running; the
/// same command again attaches to it and completes without reading the codeplug (the loader can't answer a codeplug
/// read; the first run checked it) and without asking for the acceptance again.
#[test]
fn rerun_after_failed_cross_family_write_attaches_without_read() {
    let d = scratch("rerun");
    let e = env(&d, Some(RadioFamily::Fork));
    let mut port = SimPort::new(fork_radio(&fork_class_a()), false);
    let h = port.handle();
    let old = h.program_flash();
    h.arm_bad_writes(BadWrite { after: 0, count: 3 });
    let mut run = |req: &FlashWriteRequest| {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let f = run_flash_write(
            &mut port,
            Gate0::Simulator,
            req,
            &e,
            &mut Cursor::new(Vec::new()),
            &mut out,
            &mut err,
        );
        let r = Run {
            f,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
            h: h.clone(),
            before: old.clone(),
        };
        // the fast protocol's SUMS and READ over the radio's life (the X path's counter restarts with the radio)
        (h.fast_requests(1) + h.fast_requests(2), r)
    };
    let first = FlashWriteRequest {
        accept_clear_transmit: true,
        ..write_req(&image(UPSTREAM_GIT))
    };
    let (reads, r) = run(&first);
    assert_eq!(r.f.code, rf_tui::gates::EXIT_WRITE_FAILED, "{}", r.text());
    assert!(reads > 0, "the first run read the codeplug: {}", r.text());
    assert_eq!(h.line(), Line::Stub, "the loader still runs");
    assert!(r.err.contains("run the same command again"), "{}", r.text());
    // the same command again (the journal's backup stands; no acceptance given this time)
    let again = FlashWriteRequest {
        backup: BackupChoice::Neither,
        ..write_req(&image(UPSTREAM_GIT))
    };
    let (after, r) = run(&again);
    r.assert_written(UPSTREAM_GIT);
    assert_eq!(
        after,
        reads,
        "no codeplug read from the loader: {}",
        r.text()
    );
    assert!(
        r.out.contains("through a loader left running"),
        "{}",
        r.text()
    );
    assert!(r.err.contains("migration check: skipped"), "{}", r.text());
    assert!(
        !r.err.contains("path: "),
        "no codeplug read path chosen: {}",
        r.text()
    );
    assert!(!r.out.contains("migration check"), "{}", r.text());
    assert!(!d.join("flash-journal.json").exists());
    // no dry run recorded anything: the R4 path is as it was (ruling R9 adds nothing here)
    assert!(!d.join("migration-pending.json").exists());
}

/// A codeplug read that holds no records (an erased codeplug): the same warning `codeplug read` gives, then the
/// check as for a Neutral codeplug (no class (a)): written.
#[test]
fn empty_codeplug_read_warns() {
    let d = scratch("empty");
    let r = write(
        fork_radio(&vec![0xFF; dm32_codeplug::image::CODEPLUG_SPAN]),
        &write_req(&image(UPSTREAM_GIT)),
        &env(&d, Some(RadioFamily::Fork)),
        "",
    );
    assert!(
        r.err
            .contains("warning: the image read from the radio holds no codeplug records"),
        "{}",
        r.text()
    );
    r.assert_written(UPSTREAM_GIT);
    assert_eq!(accepted_ids(&r), Vec::<&str>::new());
}

// --- R3 final review: `flash recover` of a healthy radio (ruling R8) ---

/// A boot ROM request (`flash recover`) of the upstream image, with this radio's bundle named.
fn recover_req(image: &[u8], bundle: &Path) -> FlashWriteRequest {
    FlashWriteRequest {
        entry: Entry::BootRom,
        backup: BackupChoice::Use(bundle.to_path_buf()),
        ..write_req(image)
    }
}

/// The reviewer's reproduction: `flash recover` (the boot ROM entry) of a fork radio whose firmware answers (its family
/// known) and whose codeplug holds per-channel AES and Basic privacy, the upstream image, this radio's bundle named,
/// `--yes`: refused (exit 3) after the codeplug read, before the boot ROM's prompts; nothing sent, no backup.
#[test]
fn recover_of_healthy_radio_runs_the_check() {
    let made = scratch("recover-bundle");
    let bundle = fork_bundle(&made);
    let d = scratch("recover-refused");
    let req = recover_req(&image(UPSTREAM_GIT), &bundle);
    let r = write_on(
        fork_radio(&fork_class_a()),
        &req,
        &env(&d, Some(RadioFamily::Fork)),
        "",
        |_| {},
    );
    r.assert_refused_nothing_sent(&d);
    assert!(
        r.codeplug_reads() > 0,
        "the codeplug was read: {}",
        r.text()
    );
    for id in ["A1", "A2"] {
        assert!(
            r.out.contains(&format!("  {id} channel ")),
            "{id}:\n{}",
            r.text()
        );
    }
    assert!(
        r.err.contains("before the boot ROM's prompts"),
        "{}",
        r.text()
    );
    assert!(
        !r.err.contains("Switch the radio off"),
        "no boot ROM prompt: {}",
        r.text()
    );
    assert!(r.err.contains("--accept-clear-transmit"), "{}", r.text());
}

/// The same with `--accept-clear-transmit`: written through the boot ROM, the hits bound into the plan hash.
#[test]
fn recover_of_healthy_radio_accepted_with_flag() {
    let made = scratch("recover-bundle-ok");
    let bundle = fork_bundle(&made);
    let d = scratch("recover-accepted");
    let req = FlashWriteRequest {
        accept_clear_transmit: true,
        ..recover_req(&image(UPSTREAM_GIT), &bundle)
    };
    let r = write_on(
        fork_radio(&fork_class_a()),
        &req,
        &env(&d, Some(RadioFamily::Fork)),
        "",
        |_| {},
    );
    r.assert_written(UPSTREAM_GIT);
    assert_eq!(accepted_ids(&r), vec!["A1", "A2"]);
    assert!(r.out.contains("through the boot ROM"), "{}", r.text());
}

/// A truly silent radio (the radio's family not known: identify heard nothing): recover is unchanged, no codeplug
/// read, R23's warning not given either (no family), written.
#[test]
fn recover_of_silent_radio_unchanged() {
    let made = scratch("recover-bundle-silent");
    let bundle = fork_bundle(&made);
    let d = scratch("recover-silent");
    let r = write_on(
        fork_radio(&fork_class_a()),
        &recover_req(&image(UPSTREAM_GIT), &bundle),
        &env(&d, None),
        "",
        |_| {},
    );
    r.assert_written(UPSTREAM_GIT);
    assert_eq!(r.codeplug_reads(), 0, "{}", r.text());
    assert!(!r.out.contains("migration check"), "{}", r.text());
    assert_eq!(accepted_ids(&r), Vec::<&str>::new());
}

// --- R3 final review: a dry run whose restart fails (ruling R9) ---

/// A cross-family dry run lists class (a) hits and records them; its restart fails (the sim refuses the restart's
/// POKEs), so the loader keeps running. The write after it can't read the codeplug (the probe meets the loader): it
/// refuses without the acceptance (exit 3, nothing sent past the probe's HELLO, no backup), and with
/// `--accept-clear-transmit` writes; the record it showed and had accepted is gone.
#[test]
fn dry_run_restart_failed_then_write_needs_acceptance() {
    let d = scratch("pending");
    let e = env(&d, Some(RadioFamily::Fork));
    let marker = d.join("migration-pending.json");
    let mut port = SimPort::new(fork_radio(&fork_class_a()), false);
    let h = port.handle();
    let old = h.program_flash();
    let mut run = |req: &FlashWriteRequest| {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let f = run_flash_write(
            &mut port,
            Gate0::Simulator,
            req,
            &e,
            &mut Cursor::new(Vec::new()),
            &mut out,
            &mut err,
        );
        Run {
            f,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
            h: h.clone(),
            before: old.clone(),
        }
    };
    h.configure(|c| c.faults.refuse_poke = true);
    let req = FlashWriteRequest {
        backup: BackupChoice::Neither,
        ..write_req(&image(UPSTREAM_GIT))
    };
    let first = run(&FlashWriteRequest {
        backup: BackupChoice::Fresh,
        ..dry(&req)
    });
    assert_eq!(first.f.code, 0, "{}", first.text());
    assert!(
        first.out.contains("dry run: nothing was written"),
        "{}",
        first.text()
    );
    assert!(
        first.err.contains("could not be restarted"),
        "{}",
        first.text()
    );
    assert_eq!(h.line(), Line::Stub, "the loader still runs");
    let recorded = std::fs::read_to_string(&marker).expect("the dry run recorded its hits");
    assert!(
        recorded.contains("\"A1\"") && recorded.contains("\"A2\""),
        "{recorded}"
    );
    // keyed by the radio and the target family, not the image (ruling R12)
    assert!(recorded.contains("\"to\": \"upstream\""), "{recorded}");
    assert!(!recorded.contains(&format!(
        "{:x}",
        <sha2::Sha256 as sha2::Digest>::digest(image(UPSTREAM_GIT))
    )));
    assert!(
        recorded.contains("11111111-22222222-33333333"),
        "the chip UID: {recorded}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&marker).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    h.configure(|c| c.faults.refuse_poke = false);
    let bundles_before = bundles(&d);

    // the write without the acceptance: refused at the probe
    let frames = h.stub_frames().len();
    let r = run(&FlashWriteRequest {
        backup: BackupChoice::Fresh,
        ..req.clone()
    });
    assert_eq!(r.f.code, EXIT_REFUSED, "{}", r.text());
    assert_eq!(
        h.stub_frames().len(),
        frames + 1,
        "only the probe's HELLO: {}",
        r.text()
    );
    assert_eq!(h.program_flash(), old, "nothing written");
    assert!(r.f.bundle.is_none(), "{}", r.text());
    assert_eq!(bundles(&d), bundles_before, "no backup made");
    assert!(r.out.contains("migration check: not run"), "{}", r.text());
    assert!(
        r.out.contains("found 2 class (a) hits (A1, A2)"),
        "{}",
        r.text()
    );
    assert!(r.err.contains("--accept-clear-transmit"), "{}", r.text());
    assert!(marker.exists(), "the record stays");

    // with the acceptance: written through the loader left running, the record gone
    let r = run(&FlashWriteRequest {
        backup: BackupChoice::Fresh,
        accept_clear_transmit: true,
        ..req
    });
    r.assert_written(UPSTREAM_GIT);
    assert!(
        r.out.contains("through a loader left running"),
        "{}",
        r.text()
    );
    assert!(
        r.out
            .contains("the dry run's 2 class (a) accepted (--accept-clear-transmit)"),
        "{}",
        r.text()
    );
    // the record shown and accepted goes, by its id (ruling R15), though the attach told no chip UID
    assert!(!marker.exists(), "{}", r.text());
}

/// The same refusal where the radio's family is not known (a real port whose identify heard nothing while the
/// loader stays running, or a silent radio for `flash recover`): a record for the image refuses without the
/// acceptance; the typed `clear N` (the TUI) accepts it; with no record nothing changes (R23's warning only).
#[test]
fn unknown_family_with_record_needs_acceptance() {
    let d = scratch("pending-unknown");
    let marker = d.join("migration-pending.json");
    // the record a dry run left (its restart failed)
    let e = env(&d, Some(RadioFamily::Fork));
    let first = write_on(
        fork_radio(&fork_class_a()),
        &dry(&write_req(&image(UPSTREAM_GIT))),
        &e,
        "",
        |h| h.configure(|c| c.faults.refuse_poke = true),
    );
    assert_eq!(first.f.code, 0, "{}", first.text());
    assert!(marker.exists(), "{}", first.text());
    let silent = env(&d, None);
    let made = bundles(&d);
    // refused before the loader: exit 3, no stub frame, nothing written, no backup beyond the dry run's
    let refused = |r: &Run| {
        assert_eq!(r.f.code, EXIT_REFUSED, "{}", r.text());
        assert!(r.h.stub_frames().is_empty(), "{}", r.text());
        assert_eq!(r.h.program_flash(), r.before);
        assert!(r.f.bundle.is_none(), "{}", r.text());
        assert_eq!(bundles(&d), made, "no backup made");
    };
    let r = write(
        fork_radio(&fork_class_a()),
        &write_req(&image(UPSTREAM_GIT)),
        &silent,
        "",
    );
    refused(&r);
    assert_eq!(r.codeplug_reads(), 0, "{}", r.text());
    assert!(
        r.out.contains("firmware did not answer identify"),
        "{}",
        r.text()
    );
    // the TUI: a wrong count refuses, `clear 2` writes and drops the record
    let tui = FlashWriteRequest {
        yes: false,
        clear_by_typing: true,
        ..write_req(&image(UPSTREAM_GIT))
    };
    let r = write(fork_radio(&fork_class_a()), &tui, &silent, "clear 1\n");
    refused(&r);
    assert!(marker.exists());
    let r = write(
        fork_radio(&fork_class_a()),
        &tui,
        &silent,
        "clear 2\nwrite 8\n",
    );
    r.assert_written(UPSTREAM_GIT);
    assert!(!marker.exists(), "{}", r.text());
    // no record: as before (no check, no refusal)
    let r = write(
        fork_radio(&fork_class_a()),
        &write_req(&image(UPSTREAM_GIT)),
        &silent,
        "",
    );
    r.assert_written(UPSTREAM_GIT);
    assert!(!r.out.contains("migration check"), "{}", r.text());
}

// --- ruling R12: the record follows the radio and the target family ---

/// Another upstream image than `image(UPSTREAM_GIT)`: the same family, other bytes (another SHA-256).
fn other_upstream_image() -> Vec<u8> {
    synthetic_app(UPSTREAM_GIT, 0x8000, 11)
}

/// A port over one radio kept across runs.
fn keep_radio(cfg: SimConfig) -> (SimPort, SimHandle, Vec<u8>) {
    let port = SimPort::new(cfg, false);
    let h = port.handle();
    let old = h.program_flash();
    (port, h, old)
}

fn write_kept(
    port: &mut SimPort,
    h: &SimHandle,
    old: &[u8],
    req: &FlashWriteRequest,
    e: &FlashEnv,
) -> Run {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_write(
        port,
        Gate0::Simulator,
        req,
        e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    Run {
        f,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
        h: h.clone(),
        before: old.to_vec(),
    }
}

/// Ruling R12 (a): a dry run of upstream image A whose restart fails leaves the loader running; a write of another
/// upstream image B (another SHA-256) can't read the codeplug either and is refused without the acceptance (the
/// hazard is the codeplug read as upstream's, whatever the image), and written with it.
#[test]
fn record_binds_every_image_of_the_family() {
    let d = scratch("pending-other-image");
    let e = env(&d, Some(RadioFamily::Fork));
    let (mut port, h, old) = keep_radio(fork_radio(&fork_class_a()));
    h.configure(|c| c.faults.refuse_poke = true);
    let r = write_kept(
        &mut port,
        &h,
        &old,
        &dry(&write_req(&image(UPSTREAM_GIT))),
        &e,
    );
    assert_eq!(r.f.code, 0, "{}", r.text());
    assert_eq!(h.line(), Line::Stub, "the loader still runs");
    h.configure(|c| c.faults.refuse_poke = false);
    let frames = h.stub_frames().len();
    let b = write_req(&other_upstream_image());
    let r = write_kept(&mut port, &h, &old, &b, &e);
    assert_eq!(r.f.code, EXIT_REFUSED, "{}", r.text());
    assert_eq!(
        h.stub_frames().len(),
        frames + 1,
        "only the probe's HELLO: {}",
        r.text()
    );
    assert_eq!(h.program_flash(), old, "nothing written");
    assert!(
        r.out.contains("found 2 class (a) hits (A1, A2)"),
        "{}",
        r.text()
    );
    let accepted = FlashWriteRequest {
        accept_clear_transmit: true,
        ..b
    };
    let r = write_kept(&mut port, &h, &old, &accepted, &e);
    assert_eq!(r.f.code, 0, "{}", r.text());
    let pm = h.program_flash();
    let want = other_upstream_image();
    assert_eq!(&pm[0xC000..0xC000 + want.len()], &want[..]);
    assert!(
        !d.join("migration-pending.json").exists(),
        "the accepted record goes by its id: {}",
        r.text()
    );
}

/// Ruling R12 (b): radio Y's dry run recorded its hits (its restart failed); radio X's write with the acceptance then
/// completes. Only X's records go: Y's stays, and still refuses Y's next install that can't read the codeplug.
#[test]
fn another_radios_write_keeps_the_record() {
    let d = scratch("pending-two-radios");
    let e = env(&d, Some(RadioFamily::Fork));
    let marker = d.join("migration-pending.json");
    let (mut y, yh, yold) = keep_radio(fork_radio(&fork_class_a()));
    yh.configure(|c| {
        c.uid = [0x4444_4444, 0x5555_5555, 0x6666_6666];
        c.faults.refuse_poke = true;
    });
    let r = write_kept(
        &mut y,
        &yh,
        &yold,
        &dry(&write_req(&image(UPSTREAM_GIT))),
        &e,
    );
    assert_eq!(r.f.code, 0, "{}", r.text());
    assert_eq!(yh.line(), Line::Stub);
    yh.configure(|c| c.faults.refuse_poke = false);
    let rec = std::fs::read_to_string(&marker).unwrap();
    assert!(rec.contains("44444444-55555555-66666666"), "{rec}");
    // radio X (the sim's default UID): checked, accepted, written
    let (mut x, xh, xold) = keep_radio(fork_radio(&fork_class_a()));
    let accepted = FlashWriteRequest {
        accept_clear_transmit: true,
        ..write_req(&image(UPSTREAM_GIT))
    };
    let r = write_kept(&mut x, &xh, &xold, &accepted, &e);
    r.assert_written(UPSTREAM_GIT);
    assert_eq!(accepted_ids(&r), vec!["A1", "A2"]);
    let rec = std::fs::read_to_string(&marker).expect("Y's record stays");
    assert!(rec.contains("44444444-55555555-66666666"), "{rec}");
    // ... and still refuses Y's write through its loader left running
    let r = write_kept(&mut y, &yh, &yold, &write_req(&image(UPSTREAM_GIT)), &e);
    assert_eq!(r.f.code, EXIT_REFUSED, "{}", r.text());
    assert!(
        r.out
            .contains("the radio with chip UID 44444444-55555555-66666666's"),
        "{}",
        r.text()
    );
}

/// A record file that can't be read: an install that can't run the check is refused whatever is accepted (the flag;
/// the TUI's typed `clear N`), naming the file to delete after checking the radio's codeplug; nothing sent, no backup.
/// A dry run warns and goes on.
#[test]
fn unreadable_record_refuses_naming_it() {
    let d = scratch("pending-corrupt");
    let marker = d.join("migration-pending.json");
    std::fs::write(&marker, b"{not json").unwrap();
    let silent = env(&d, None);
    for req in [
        FlashWriteRequest {
            accept_clear_transmit: true,
            ..write_req(&image(UPSTREAM_GIT))
        },
        FlashWriteRequest {
            yes: false,
            clear_by_typing: true,
            ..write_req(&image(UPSTREAM_GIT))
        },
    ] {
        let r = write(
            fork_radio(&fork_class_a()),
            &req,
            &silent,
            "clear 2\nwrite 8\n",
        );
        r.assert_refused_nothing_sent(&d);
        assert!(
            r.err.contains(&marker.display().to_string()),
            "{}",
            r.text()
        );
        assert!(
            r.err
                .contains("delete it after checking the radio's codeplug"),
            "{}",
            r.text()
        );
    }
    let r = write(
        fork_radio(&fork_class_a()),
        &dry(&write_req(&image(UPSTREAM_GIT))),
        &silent,
        "",
    );
    assert_eq!(r.f.code, 0, "{}", r.text());
    assert!(
        r.err
            .contains("delete it after checking the radio's codeplug"),
        "{}",
        r.text()
    );
}

// --- ruling R14: only an accepting or checking run clears a record ---

/// The reviewer's route: radio Y's boot ROM recover dry run records its hits without a UID (the boot ROM path has
/// none); radio Z then completes a boot ROM recover to the same family (its own codeplug checked, nothing to accept).
/// Y's record stays, and Y's next install that can't read the codeplug is still refused without the acceptance.
#[test]
fn unrelated_completion_keeps_uidless_record() {
    let made = scratch("r14-bundle");
    let bundle = fork_bundle(&made);
    let d = scratch("r14-route");
    let e = env(&d, Some(RadioFamily::Fork));
    let marker = d.join("migration-pending.json");
    let y = write_on(
        fork_radio(&fork_class_a()),
        &dry(&recover_req(&image(UPSTREAM_GIT), &bundle)),
        &e,
        "",
        |_| {},
    );
    assert_eq!(y.f.code, 0, "{}", y.text());
    let rec = std::fs::read_to_string(&marker).expect("Y's dry run recorded");
    assert!(rec.contains("\"radio_uid\": null"), "{rec}");
    let z = write_on(
        fork_radio(&neutral()),
        &recover_req(&image(UPSTREAM_GIT), &bundle),
        &e,
        "",
        |_| {},
    );
    z.assert_written(UPSTREAM_GIT);
    assert!(z.out.contains("through the boot ROM"), "{}", z.text());
    assert!(
        marker.exists(),
        "Z's completion clears nothing: {}",
        z.text()
    );
    // Y, silent now (its family not known): refused without the acceptance
    let r = write(
        fork_radio(&fork_class_a()),
        &write_req(&image(UPSTREAM_GIT)),
        &env(&d, None),
        "",
    );
    assert_eq!(r.f.code, EXIT_REFUSED, "{}", r.text());
    assert!(r.h.stub_frames().is_empty(), "{}", r.text());
    assert!(
        r.out.contains("a radio's (its chip UID not known)"),
        "{}",
        r.text()
    );
}

/// A same-family install that completes (the radio already runs upstream: nothing checked, nothing accepted) leaves
/// the radio's record of upstream; a write of the same radio that reads and checks its codeplug and accepts the hits
/// clears it.
#[test]
fn only_an_accepting_or_checking_write_clears() {
    let d = scratch("r14-same");
    let marker = d.join("migration-pending.json");
    let r = write(
        fork_radio(&fork_class_a()),
        &dry(&write_req(&image(UPSTREAM_GIT))),
        &env(&d, Some(RadioFamily::Fork)),
        "",
    );
    assert_eq!(r.f.code, 0, "{}", r.text());
    assert!(
        std::fs::read_to_string(&marker)
            .unwrap()
            .contains("11111111-22222222-33333333")
    );
    // the same radio (same UID) running upstream, an upstream image: same family, completed
    let r = write(
        upstream_radio(UPSTREAM),
        &write_req(&image(UPSTREAM_GIT)),
        &env(&d, Some(RadioFamily::Upstream)),
        "",
    );
    r.assert_written(UPSTREAM_GIT);
    assert_eq!(r.codeplug_reads(), 0, "{}", r.text());
    assert!(
        marker.exists(),
        "a plain completion clears nothing: {}",
        r.text()
    );
    // the fork radio again: checked, accepted with the flag, written: its own UID's record goes
    let r = write(
        fork_radio(&fork_class_a()),
        &FlashWriteRequest {
            accept_clear_transmit: true,
            ..write_req(&image(UPSTREAM_GIT))
        },
        &env(&d, Some(RadioFamily::Fork)),
        "",
    );
    r.assert_written(UPSTREAM_GIT);
    assert!(!marker.exists(), "{}", r.text());
}

// --- ruling R15: a run clears only the records it showed and had accepted ---

/// Radio Y's boot ROM recover dry run records its hits without a UID (and its restart may fail); radio Z, through the
/// boot ROM with its firmware answering, runs its own check and the operator accepts Z's hits with the flag. The
/// connection has no UID, so Z's acceptance clears nothing: Y's record survives and still refuses Y.
#[test]
fn accepting_own_hits_without_uid_keeps_other_records() {
    let made = scratch("r15-bundle");
    let bundle = fork_bundle(&made);
    let d = scratch("r15-route-a");
    let e = env(&d, Some(RadioFamily::Fork));
    let marker = d.join("migration-pending.json");
    let y = write_on(
        fork_radio(&fork_class_a()),
        &dry(&recover_req(&image(UPSTREAM_GIT), &bundle)),
        &e,
        "",
        |_| {},
    );
    assert_eq!(y.f.code, 0, "{}", y.text());
    assert!(marker.exists(), "{}", y.text());
    let z = write_on(
        fork_radio(&fork_class_a()),
        &FlashWriteRequest {
            accept_clear_transmit: true,
            ..recover_req(&image(UPSTREAM_GIT), &bundle)
        },
        &e,
        "",
        |_| {},
    );
    z.assert_written(UPSTREAM_GIT);
    assert_eq!(accepted_ids(&z), vec!["A1", "A2"]);
    assert!(
        marker.exists(),
        "Y's record survives Z's acceptance: {}",
        z.text()
    );
    let r = write(
        fork_radio(&fork_class_a()),
        &write_req(&image(UPSTREAM_GIT)),
        &env(&d, None),
        "",
    );
    assert_eq!(r.f.code, EXIT_REFUSED, "{}", r.text());
    assert!(r.h.stub_frames().is_empty(), "{}", r.text());
}

/// A reader of typed answers that, when the question is read (after the records were listed), adds another record
/// to the file: one written between the show and the clear.
struct InjectOnRead {
    inner: Cursor<Vec<u8>>,
    marker: PathBuf,
    done: bool,
}

impl InjectOnRead {
    fn inject(&mut self) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        let mut v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&self.marker).unwrap()).unwrap();
        v["pending"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "id": "written-meanwhile",
                "radio_uid": null,
                "to": "upstream",
                "class_a": ["A1"],
                "created": "meanwhile",
            }));
        std::fs::write(&self.marker, serde_json::to_vec(&v).unwrap()).unwrap();
    }
}

impl std::io::Read for InjectOnRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inject();
        self.inner.read(buf)
    }
}

impl std::io::BufRead for InjectOnRead {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        self.inject();
        self.inner.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        self.inner.consume(n);
    }
}

/// Two UID-less records (two radios' boot ROM dry runs): an install that can't read the codeplug lists both, N is
/// the sum of their hits (`clear 4`), and accepting it clears exactly those two; a record written after the list was
/// shown stays.
#[test]
fn every_record_shown_and_only_those_cleared() {
    let made = scratch("r15-bundle-b");
    let bundle = fork_bundle(&made);
    let d = scratch("r15-route-b");
    let e = env(&d, Some(RadioFamily::Fork));
    let marker = d.join("migration-pending.json");
    for _ in 0..2 {
        let y = write_on(
            fork_radio(&fork_class_a()),
            &dry(&recover_req(&image(UPSTREAM_GIT), &bundle)),
            &e,
            "",
            |_| {},
        );
        assert_eq!(y.f.code, 0, "{}", y.text());
    }
    let req = FlashWriteRequest {
        yes: false,
        clear_by_typing: true,
        ..write_req(&image(UPSTREAM_GIT))
    };
    // a wrong count (one record's): refused
    let r = write(
        fork_radio(&fork_class_a()),
        &req,
        &env(&d, None),
        "clear 2\n",
    );
    assert_eq!(r.f.code, EXIT_REFUSED, "{}", r.text());
    assert!(r.out.contains("2 records in"), "{}", r.text());
    assert_eq!(r.out.matches("  a dry run (").count(), 2, "{}", r.text());
    assert!(r.err.contains("Type `clear 4`"), "{}", r.text());
    // `clear 4`: written; the two shown go, the one written meanwhile stays
    let mut port = SimPort::new(fork_radio(&fork_class_a()), false);
    let h = port.handle();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut typed = InjectOnRead {
        inner: Cursor::new(b"clear 4\nwrite 8\n".to_vec()),
        marker: marker.clone(),
        done: false,
    };
    let f = run_flash_write(
        &mut port,
        Gate0::Simulator,
        &req,
        &env(&d, None),
        &mut typed,
        &mut out,
        &mut err,
    );
    let text = format!(
        "{}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&out),
        String::from_utf8_lossy(&err)
    );
    assert_eq!(f.code, 0, "{text}");
    assert!(f.report.is_some(), "{text}");
    let left: serde_json::Value = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
    let ids: Vec<&str> = left["pending"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["written-meanwhile"], "{text}");
    let pm = h.program_flash();
    let want = image(UPSTREAM_GIT);
    assert_eq!(&pm[0xC000..0xC000 + want.len()], &want[..]);
}
