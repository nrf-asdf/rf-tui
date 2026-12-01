//! End-to-end write scenarios on the sim: the whole command (`gates::run_write_with`, the code the binary runs) over
//! the firmware-faithful simulated radio, with the CSV workflow in front of it (`read`, `export-csv`, an edit,
//! `import-csv`).
//!
//! Every scenario ends one of two ways. Converged: the radio's image equals the wanted one over the write ranges, the
//! live VFO is as it was, and a fresh dry run reports an empty plan. Or a clear refusal or failure (an explicit exit
//! code and message): every sector wholly old or wholly new, and a re-run that converges.
//!
//! The sim only; no real port is opened here.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dm32_codeplug::image::{CODEPLUG_SPAN, EDITOR_REGIONS, Image};
use dm32_codeplug::plan::{PlanOpts, plan, write_ranges};
use dm32_proto::cps::CpsTiming;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::Timing;
use dm32_proto::transport::Transport;
use dm32_sim::{Faults, JournalStep, PowerCut, SimConfig, SimHandle, SimRadio, VfoSettings};
use rf_tui::gates::{
    AFTER_FAILURE, EXIT_REFUSED, EXIT_WRITE_FAILED, NOTHING_COMMITTED, NOTHING_TO_WRITE, WriteEnv,
    WriteRequest, WriteWhat, run_write_with,
};
use rf_tui::safe_write::CommitOps;
use rf_tui::write::Pacing;

#[path = "common/sim_ports.rs"]
mod sim_ports;
use sim_ports::{NotSim, Shared};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
/// Channel 1's frequencies: RX at 0x37A0, TX at 0x37A4, BCD little-endian.
const F438600: [u8; 3] = [0x00, 0x86, 0x43];
const VFO: (u32, u32) = (0x7590, 0x7600);

fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-e2e-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The corpus with channel 1 at 438.600, as a typical hotspot channel is (the name here is the corpus's own, "Simplex 1").
fn hotspot_corpus() -> Vec<u8> {
    let mut b = CORPUS.to_vec();
    b[0x37A1..0x37A4].copy_from_slice(&F438600);
    b[0x37A5..0x37A8].copy_from_slice(&F438600);
    b
}

fn base_cfg() -> SimConfig {
    SimConfig::firmware_dm32().with_vfo(VfoSettings {
        rx_hz: 145_500_000,
        tx_hz: 145_500_000,
        ..VfoSettings::default()
    })
}

fn env() -> WriteEnv<'static> {
    WriteEnv {
        identify: Timing {
            reply: Duration::from_millis(300),
            stock_gap: Duration::from_millis(50),
        },
        link_timeout: Duration::from_millis(500),
        read: CpsTiming {
            reply: Duration::from_millis(500),
            retry_waits: [Duration::from_millis(5); 4],
        },
        reply_timeout: Duration::from_millis(300),
        pacing: Pacing {
            delay: Box::new(|_| {}),
        },
        commit_ops: CommitOps::real(),
        backup_dir: None,
        keep_awake: Box::new(|_| Box::new(())),
    }
}

fn req(file: &Path, backup: &Path) -> WriteRequest {
    WriteRequest {
        what: WriteWhat::File(file.to_path_buf()),
        keep_identity: false,
        backup: Some(backup.to_path_buf()),
        dry_run: false,
        yes: true,
        allow_scripted: false,
        expect_plan: None,
        replace_keys: false,
        // these are the stage 4 X path's tests: tests/fast_cmd.rs has the fast path's
        cps: true,
    }
}

struct Done {
    code: i32,
    out: String,
    err: String,
}

impl Done {
    fn text(&self) -> String {
        format!(
            "exit {}\n--- out\n{}--- err\n{}",
            self.code, self.out, self.err
        )
    }
}

fn run_on<T: Transport + rf_tui::gates::Simulated>(
    t: T,
    r: &WriteRequest,
    e: &mut WriteEnv,
) -> Done {
    let (mut o, mut er) = (Vec::new(), Vec::new());
    let mut confirm = Cursor::new(Vec::new());
    let code = run_write_with(
        move |_| Ok(ReadOnlyGuard::new(t)),
        "sim",
        r,
        e,
        &mut confirm,
        &mut o,
        &mut er,
    );
    Done {
        code,
        out: String::from_utf8(o).unwrap(),
        err: String::from_utf8(er).unwrap(),
    }
}

/// The command over `radio`, with `hook` seeing every request first.
fn go(radio: &Shared, r: &WriteRequest, hook: impl FnMut(&[u8], &SimHandle)) -> Done {
    run_on(radio.port(hook), r, &mut env())
}

fn quiet(_: &[u8], _: &SimHandle) {}

/// A fresh backup path in `d` (each run of the command needs its own: a backup is never overwritten).
fn backup(d: &Path) -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    d.join(format!(
        "backup-{}.bin",
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

/// What a fresh read of the radio gives now: editor regions with the live VFO A overlaid, 0xFF elsewhere.
fn fresh(h: &SimHandle) -> Vec<u8> {
    let mut img = h.image();
    if let Some(live) = h.live_vfo() {
        img[0x7590..0x7590 + 56].copy_from_slice(&live);
    }
    let mut have = vec![0xFF; CODEPLUG_SPAN];
    for (a, b) in EDITOR_REGIONS {
        have[a..b].copy_from_slice(&img[a..b]);
    }
    have
}

fn diff(a: &[u8], b: &[u8]) -> Vec<usize> {
    a.iter()
        .zip(b)
        .enumerate()
        .filter(|(_, (x, y))| x != y)
        .map(|(i, _)| i)
        .collect()
}

/// The sectors a plan summary lists, in order.
fn plan_sectors(out: &str) -> Vec<u32> {
    out.lines()
        .filter_map(|l| l.strip_prefix("  sector 0x"))
        .map(|l| u32::from_str_radix(&l[..5], 16).unwrap())
        .collect()
}

fn hash_of(d: &Done) -> String {
    d.out
        .lines()
        .find_map(|l| l.strip_prefix("plan hash: "))
        .unwrap_or_else(|| panic!("no plan hash:\n{}", d.text()))
        .to_string()
}

fn writes(h: &SimHandle) -> usize {
    h.written()
        .iter()
        .filter(|w| w.first() == Some(&b'X') || w.starts_with(&[0x43, 0x05]))
        .count()
}

fn assert_nothing_sent(d: &Done, h: &SimHandle) {
    assert_eq!(writes(h), 0, "{}", d.text());
    assert_eq!(h.x_requests(), 0, "{}", d.text());
}

/// Every sector of the radio is wholly the old image or wholly the wanted one (the journal's own sectors aside).
fn assert_old_or_new(h: &SimHandle, old: &[u8], want: &[u8], what: &str) {
    let img = h.image();
    for s in (0..CODEPLUG_SPAN).step_by(4096) {
        if (0x1_9000..0x1_B000).contains(&s) {
            continue;
        }
        let got = &img[s..s + 4096];
        // the VFO window is the radio's own
        let hide = |b: &[u8]| {
            let mut v = b.to_vec();
            for (i, b) in v.iter_mut().enumerate() {
                if (VFO.0 as usize..VFO.1 as usize).contains(&(s + i)) {
                    *b = 0;
                }
            }
            v
        };
        let got = hide(got);
        assert!(
            got == hide(&old[s..s + 4096]) || got == hide(&want[s..s + 4096]),
            "{what}: sector 0x{s:05X} is torn"
        );
    }
}

/// `codeplug read` from the radio into `path`.
fn read_to(radio: &Shared, path: &Path) {
    use rf_tui::codeplug_cmd::run_read_with;
    let t = radio.port(quiet);
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_read_with(
        move |_| Ok(Box::new(t) as Box<dyn Transport>),
        "sim",
        path,
        CpsTiming::fast(),
        false,
        &CommitOps::real(),
        &mut o,
        &mut e,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&e));
}

/// `export-csv` of `img` to `dir/csv`, `edit` of the files (`name`, contents), `import-csv` into `out`.
fn csv_round_trip(img: &Path, dir: &Path, out: &Path, edit: impl FnOnce(&Path)) {
    use rf_tui::codeplug_cmd::{Source, run_export_csv_with, run_import_csv_with};
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let csv = dir.join("csv");
    assert_eq!(
        run_export_csv_with(Source::File(img.to_path_buf()), &csv, &mut o, &mut e),
        0
    );
    edit(&csv);
    let code = run_import_csv_with(
        img,
        &[csv],
        out,
        false,
        false,
        &CommitOps::real(),
        &mut o,
        &mut e,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&e));
}

fn edit_file(csv: &Path, name: &str, f: impl FnOnce(String) -> String) {
    let p = csv.join(name);
    let text = std::fs::read_to_string(&p).unwrap();
    let new = f(text.clone());
    assert_ne!(text, new, "{name}: the edit changed nothing");
    std::fs::write(p, new).unwrap();
}

/// A radio holding a codeplug that is a fixed point of the CSV round trip (as one the CSV path made is): the raw
/// corpus has a channel mode the editor drops on import, which would add a settings-area run unrelated to an edit.
fn settled(d: &Path, raw: &[u8]) -> Vec<u8> {
    settled_with(d, raw, |_| {})
}

fn settled_with(d: &Path, raw: &[u8], edit: impl FnOnce(&Path)) -> Vec<u8> {
    let raw_p = d.join("raw.bin");
    std::fs::write(&raw_p, raw).unwrap();
    let out = d.join("settled.bin");
    csv_round_trip(&raw_p, &d.join("settle"), &out, edit);
    std::fs::read(out).unwrap()
}

// --- fixtures ---

/// What the three-sector scenarios write: the settled radio's codeplug, and the same with a channel's frequencies
/// (sector 0x3000), a zone's name (0x8000) and a contact's name (0xA7000) edited through the CSV files.
struct Fx {
    cp: Vec<u8>,
    file: Vec<u8>,
}

fn three_edit(csv: &Path) {
    edit_file(csv, "channels.csv", |t| {
        t.replacen(
            "CTCSS Rpt,FM,147.000,147.600,",
            "CTCSS Rpt,FM,147.010,147.610,",
            1,
        )
    });
    edit_file(csv, "zones.csv", |t| {
        t.replacen("Local FM,", "Local FM2,", 1)
    });
    for f in ["contacts.csv", "rx-group-lists.csv"] {
        edit_file(csv, f, |t| t.replace("TG9 Local", "TG9 Locale"));
    }
}

fn three_fx() -> Fx {
    fx_from(settled(&scratch("fx"), &hotspot_corpus()))
}

/// [`three_fx`] over a codeplug with no standalone-mode channels (no channel-mode tags travel with a write): only FM
/// channels, and the zones without the channels that were dropped.
fn no_modes_fx() -> Fx {
    let d = scratch("nm");
    let cp = settled_with(&d, &hotspot_corpus(), |csv| {
        edit_file(csv, "channels.csv", |t| {
            t.split_inclusive('\n')
                .filter(|l| {
                    let mode = l.split(',').nth(2).unwrap_or("");
                    mode == "FM" || mode == "Mode" || l.starts_with('\u{feff}')
                })
                .collect()
        });
        edit_file(csv, "zones.csv", |t| {
            t.split_inclusive('\n')
                .filter(|l| !l.starts_with("Digital,"))
                .collect::<String>()
                .replace("|DMR TS1|DMR TS2", "")
                .replace("|NXDN Live|YSF New|AM Live", "")
        });
    });
    fx_from(cp)
}

fn fx_from(cp: Vec<u8>) -> Fx {
    let d = scratch("fxf");
    let radio = Shared::new(base_cfg().with_codeplug(&cp));
    let read = d.join("read.bin");
    read_to(&radio, &read);
    let new = d.join("new.bin");
    csv_round_trip(&read, &d.join("edit"), &new, three_edit);
    Fx {
        cp,
        file: std::fs::read(new).unwrap(),
    }
}

const THREE: [u32; 3] = [0x3000, 0x8000, 0xA7000];

/// A scratch dir holding `want.bin` (the file to write) and a radio holding `cp`.
fn setup(name: &str, cp: &[u8], file: &[u8]) -> (PathBuf, Shared) {
    let d = scratch(name);
    std::fs::write(d.join("want.bin"), file).unwrap();
    (d, Shared::new(base_cfg().with_codeplug(cp)))
}

/// The sectors a plan from the radio's fresh read to `want` would write (the live VFO window is the radio's own).
fn plan_left(h: &SimHandle, want: &[u8]) -> Vec<u32> {
    let have = fresh(h);
    let mut w = want.to_vec();
    w[VFO.0 as usize..VFO.1 as usize].copy_from_slice(&have[VFO.0 as usize..VFO.1 as usize]);
    let runs = plan(
        &Image::from_bytes(&have),
        &Image::from_bytes(&w),
        &PlanOpts::default(),
    );
    let mut s: Vec<u32> = runs.iter().map(|r| r.addr / 4096 * 4096).collect();
    s.dedup();
    s
}

/// The re-run of the same command: it re-reads and re-plans, writes what still differs, and converges. `left` is
/// the sectors it must plan.
fn rerun(radio: &Shared, d: &Path, file: &[u8], live: &Option<Vec<u8>>, what: &str) -> Done {
    let left = plan_left(&radio.h, file);
    let done = go(radio, &req(&d.join("want.bin"), &backup(d)), quiet);
    assert_eq!(done.code, 0, "{what}: re-run\n{}", done.text());
    if left.is_empty() {
        assert!(
            done.out.contains(NOTHING_TO_WRITE),
            "{what}: {}",
            done.text()
        );
    } else {
        assert!(
            done.out.contains("written and verified"),
            "{what}: {}",
            done.text()
        );
        assert_eq!(
            plan_sectors(&done.out),
            left,
            "{what}: the re-run's plan\n{}",
            done.text()
        );
    }
    assert_converged_fast(radio, file, live, what);
    done
}

/// [`assert_converged`] without the dry run: the plan from a fresh read is empty (what the dry run's plan is made of).
fn assert_converged_fast(radio: &Shared, want: &[u8], live: &Option<Vec<u8>>, what: &str) {
    let img = radio.h.image();
    for (a, b) in write_ranges() {
        for i in a..b {
            if (VFO.0 as usize..VFO.1 as usize).contains(&i) {
                continue;
            }
            assert!(
                img[i] == want[i],
                "{what}: the image differs from want at 0x{i:05X}"
            );
        }
    }
    assert_eq!(&radio.h.live_vfo(), live, "{what}: the live VFO changed");
    assert_eq!(radio.h.vfo_settings_writes(), 0, "{what}");
    assert_eq!(
        plan_left(&radio.h, want),
        Vec::<u32>::new(),
        "{what}: the plan is not empty"
    );
}

/// Runs each job on its own thread (they spend their time in the radio's pacing, not on the CPU).
fn par(jobs: Vec<(String, Box<dyn FnOnce() + Send + '_>)>) {
    std::thread::scope(|s| {
        let hs: Vec<_> = jobs.into_iter().map(|(n, j)| (n, s.spawn(j))).collect();
        let mut bad = Vec::new();
        for (n, h) in hs {
            if h.join().is_err() {
                bad.push(n);
            }
        }
        assert!(bad.is_empty(), "failed: {bad:?}");
    });
}

/// The nth `X` request (1-based) as the hook sees it.
fn at_nth_x(n: u32, mut f: impl FnMut(&SimHandle)) -> impl FnMut(&[u8], &SimHandle) {
    let mut seen = 0;
    move |b, h| {
        if b.first() == Some(&b'X') {
            seen += 1;
            if seen == n {
                f(h);
            }
        }
    }
}

// --- 1. the whole CSV workflow ---

#[test]
fn s01_the_csv_workflow_from_read_to_a_verified_write() {
    let d = scratch("s01");
    let cp = settled(&d, &hotspot_corpus());
    let radio = Shared::new(base_cfg().with_codeplug(&cp));
    let live = radio.h.live_vfo();
    let read = d.join("read.bin");
    read_to(&radio, &read);
    // a dry run of what the radio holds: nothing to write
    let mut dry = req(&read, &backup(&d));
    dry.dry_run = true;
    let done = go(&radio, &dry, quiet);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.out.contains(NOTHING_TO_WRITE), "{}", done.text());

    // export, edit channels.csv (frequency and power of channel 2, name of channel 3), import into the fresh read
    let new = d.join("new.bin");
    csv_round_trip(&read, &d.join("edit"), &new, |csv| {
        edit_file(csv, "channels.csv", |t| {
            let t = t.replacen(
                "CTCSS Rpt,FM,147.000,147.600,2,",
                "CTCSS Rpt,FM,147.010,147.610,Default,",
                1,
            );
            t.replacen("DCS Normal", "DCS Normal 2", 1)
        });
        edit_file(csv, "zones.csv", |t| {
            t.replace("DCS Normal", "DCS Normal 2")
        });
    });
    let want = std::fs::read(&new).unwrap();

    // a dry run prints the plan and its hash, and sends nothing
    let mut dry = req(&new, &backup(&d));
    dry.dry_run = true;
    let done = go(&radio, &dry, quiet);
    assert_eq!(done.code, 0, "{}", done.text());
    assert_eq!(writes(&radio.h), 0, "{}", done.text());
    let hash = hash_of(&done);
    for w in [
        "channel 2 (",
        "RX frequency",
        "TX frequency",
        "power",
        "channel 3 (name)",
    ] {
        assert!(done.out.contains(w), "{w:?} missing:\n{}", done.text());
    }
    assert!(done.out.contains("dry run: nothing was sent"));

    // the scripted write: --yes bound to that plan's hash
    let mut w = req(&new, &backup(&d));
    w.allow_scripted = true;
    w.expect_plan = Some(hash);
    let done = go(&radio, &w, quiet);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.out.contains("written and verified"), "{}", done.text());
    assert!(done.out.contains("channel 2 ("), "{}", done.text());
    assert_eq!(radio.h.reloads(), 1);
    // converged, with the real dry run as the last word
    std::fs::copy(&new, d.join("want.bin")).unwrap();
    assert_converged_fast(&radio, &want, &live, "s01");
    let mut dry = req(&d.join("want.bin"), &backup(&d));
    dry.dry_run = true;
    let done = go(&radio, &dry, quiet);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.out.contains(NOTHING_TO_WRITE), "{}", done.text());
}

// --- 2. a power cut at every journal step of every sector ---

#[test]
fn s02_a_power_cut_at_every_journal_step_of_every_sector_then_a_rerun_converges() {
    let fx = three_fx();
    let mut jobs: Vec<(String, Box<dyn FnOnce() + Send + '_>)> = Vec::new();
    for nth in 1..=3u32 {
        for step in JournalStep::ALL {
            let fx = &fx;
            jobs.push((
                format!("{step:?} in sector {nth}"),
                Box::new(move || {
                    let what = format!("{step:?} in sector {nth}");
                    let (d, radio) = setup("s02", &fx.cp, &fx.file);
                    let live = radio.h.live_vfo();
                    let old = radio.h.image();
                    radio.h.power_cut_at(Some(PowerCut {
                        step,
                        nth_sector: nth,
                    }));
                    let done = go(&radio, &req(&d.join("want.bin"), &backup(&d)), quiet);
                    assert_eq!(done.code, EXIT_WRITE_FAILED, "{what}\n{}", done.text());
                    assert!(
                        done.err.contains(AFTER_FAILURE) || done.err.contains(NOTHING_COMMITTED),
                        "{what}\n{}",
                        done.text()
                    );
                    assert!(
                        done.err.contains("wholly old or wholly new"),
                        "{what}\n{}",
                        done.text()
                    );
                    // the error names the last sector confirmed committed
                    if nth > 1 {
                        let last = format!(
                            "last sector confirmed committed is 0x{:05X}",
                            THREE[nth as usize - 2]
                        );
                        assert!(done.err.contains(&last), "{what}: {last}\n{}", done.text());
                    }
                    assert_eq!(radio.h.reloads(), 0, "{what}: no C 5 after a failure");
                    radio.h.power_cut_at(None);
                    radio.h.boot();
                    assert_old_or_new(&radio.h, &old, &fx.file, &what);
                    let left = plan_left(&radio.h, &fx.file);
                    // only sectors still different: the ones before the cut are done, the cut one old or replayed
                    assert!(
                        left.len() <= 3 - (nth as usize - 1)
                            && left.iter().all(|s| THREE.contains(s)),
                        "{what}: {left:x?}"
                    );
                    assert!(
                        !left.iter().any(|s| THREE[..nth as usize - 1].contains(s)),
                        "{what}: {left:x?}"
                    );
                    rerun(&radio, &d, &fx.file, &live, &what);
                }),
            ));
        }
    }
    par(jobs);
}

// --- the one-sector hotspot edit (rung C) ---

/// A typical operator's radio: a codeplug (a fixed point of the CSV round trip) with channel 1 at 438.600 MHz named like a
/// hotspot (a made-up name), and the file with channel 1 edited to 432.775 through the CSV files.
fn hotspot_fx() -> Fx {
    let d = scratch("hfx");
    let raw = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/codeplug/corpus.bin"),
    )
    .unwrap();
    let mut raw = raw;
    raw[0x37A1..0x37A4].copy_from_slice(&F438600);
    raw[0x37A5..0x37A8].copy_from_slice(&F438600);
    let raw_p = d.join("raw.bin");
    std::fs::write(&raw_p, &raw).unwrap();
    let settled_p = d.join("settled.bin");
    // the made-up name goes in channels.csv and in the zones that list it
    csv_round_trip(&raw_p, &d.join("settle"), &settled_p, |csv| {
        for f in ["channels.csv", "zones.csv"] {
            edit_file(csv, f, |t| t.replace("Simplex 1", "Test Hotspot"));
        }
    });
    let cp = std::fs::read(&settled_p).unwrap();
    let radio = Shared::new(base_cfg().with_codeplug(&cp));
    let read = d.join("read.bin");
    read_to(&radio, &read);
    let new = d.join("new.bin");
    csv_round_trip(&read, &d.join("edit"), &new, |csv| {
        edit_file(csv, "channels.csv", |t| {
            t.replacen(
                "1,Test Hotspot,FM,438.600,438.600,",
                "1,Test Hotspot,FM,432.775,432.775,",
                1,
            )
        });
    });
    Fx {
        cp,
        file: std::fs::read(new).unwrap(),
    }
}

const HOTSPOT_RUN: [u8; 6] = [0x75, 0x27, 0x43, 0x00, 0x75, 0x27];

// --- 3. the radio's settings area is newer than the file's ---

#[test]
fn s03_a_newer_radio_settings_area_is_kept_and_the_other_sectors_converge() {
    use dm32_codeplug::keyring::{Key, KeyAlg};
    use dm32_codeplug::model::decode;
    let fx = no_modes_fx();
    // the file carries a key the radio's (newer) area does not have
    let mut model = decode(&Image::from_bytes(&fx.file));
    model
        .add_key(Key::new(KeyAlg::Dmr, 33, 0, &"5ee5".repeat(16)))
        .unwrap();
    let file = model.encode_in_place().unwrap().bytes().to_vec();
    assert_ne!(
        &file[0xE000..0xF000],
        &fx.file[0xE000..0xF000],
        "the file's area differs"
    );
    // the radio's area is of a newer version than this build knows
    let mut cp = fx.cp.clone();
    cp[0xE000 + 4] = 2;
    assert_eq!(
        decode(&Image::from_bytes(&cp)).kv_state(),
        dm32_codeplug::kv::AreaState::Newer
    );
    // what is wanted: the file, with the radio's area as it is
    let mut want = file.clone();
    want[0xE000..0xF000].copy_from_slice(&cp[0xE000..0xF000]);
    let (d, radio) = setup("s03", &cp, &file);
    let live = radio.h.live_vfo();
    let done = go(&radio, &req(&d.join("want.bin"), &backup(&d)), quiet);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains("written and verified: 3 sectors"),
        "{}",
        done.text()
    );
    assert_eq!(plan_sectors(&done.out), THREE, "{}", done.text());
    assert!(done.out.contains("key changes: none"), "{}", done.text());
    assert_eq!(
        &radio.h.image()[0xE000..0xF000],
        &cp[0xE000..0xF000],
        "the radio's area is untouched"
    );
    assert_converged_fast(&radio, &want, &live, "s03");
}

// --- 4. an AES conflict on the stock-AES path: not reachable ---
//
// `gate_merge` (gates.rs, "gate 5") calls `kvmerge::area_for_write(.., None, ..)` and never `choose_area` or
// `stock_aes_area_for_write`: the only callers of those are tests (`grep -rn choose_area crates` outside kvmerge.rs
// finds none in src). `radio_conflict` and `radio_area` therefore cannot come out of the CLI path, and Task 7's ledger
// entry says as much. What the CLI does with a key the radio holds is covered in write_cmd.rs
// (`deleting_or_replacing_a_radio_key_needs_replace_keys`). Skipped, with this citation.

// --- 5. a UID swap between the dry run and the scripted write ---

#[test]
fn s05_a_uid_swap_between_the_dry_run_and_the_scripted_write_is_refused_with_nothing_sent() {
    let fx = three_fx();
    let (d, radio) = setup("s05", &fx.cp, &fx.file);
    let live = radio.h.live_vfo();
    let old = radio.h.image();
    let mut dry = req(&d.join("want.bin"), &backup(&d));
    dry.dry_run = true;
    let done = go(&radio, &dry, quiet);
    assert_eq!(done.code, 0, "{}", done.text());
    let hash = hash_of(&done);
    // another radio (same codeplug) is on the cable now
    radio
        .h
        .configure(|c| c.uid = [0x1111_1111, 0x2222_2222, 0x7777_7777]);
    let mut w = req(&d.join("want.bin"), &backup(&d));
    w.allow_scripted = true;
    w.expect_plan = Some(hash.clone());
    let done = go(&radio, &w, quiet);
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err
            .contains("the radio or the file changed since the dry run"),
        "{}",
        done.text()
    );
    assert!(
        !done.err.contains(&format!("the plan's hash is {hash},")),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &radio.h);
    assert!(radio.h.image() == old, "the radio is untouched");
    // the dry run's new hash approves this radio: written, converged
    let new_hash = done
        .err
        .split("the plan's hash is ")
        .nth(1)
        .and_then(|t| t.split(',').next())
        .unwrap()
        .to_string();
    assert_ne!(new_hash, hash);
    w.backup = Some(backup(&d));
    w.expect_plan = Some(new_hash);
    let done = go(&radio, &w, quiet);
    assert_eq!(done.code, 0, "{}", done.text());
    assert_converged_fast(&radio, &fx.file, &live, "s05");
}

// --- 6. noise and late bytes ---

#[test]
fn s06_stream_noise_and_late_bytes_during_a_three_sector_write() {
    let fx = three_fx();
    // (fault, fails, X requests the radio saw): the nth X of three sectors (X 1, X 2, X 3 each: 1-3, 4-6, 7-9; nine
    // without a fault). Every case converges in the same write: a refused X 1 (the radio still held the sector) is sent
    // again and taken.
    type Setup = fn(&mut Faults);
    let cases: Vec<(&str, Setup, Option<&str>, usize)> = vec![
        (
            "2D before the X 1 reply of sector 1",
            |f| f.noise_before_x = Some((1, vec![0x2D])),
            None,
            11,
        ),
        (
            "2D before the X 2 reply of sector 2",
            |f| f.noise_before_x = Some((5, vec![0x2D])),
            None,
            12,
        ),
        (
            "2D before the X 1 reply of sector 3",
            |f| f.noise_before_x = Some((7, vec![0x2D])),
            None,
            11,
        ),
        (
            "FC before the X 3 reply of sector 1",
            |f| f.noise_before_x = Some((3, vec![0xFC])),
            None,
            12,
        ),
        (
            "FC before the X 3 reply of sector 2",
            |f| f.noise_before_x = Some((6, vec![0xFC])),
            None,
            12,
        ),
    ];
    let mut jobs: Vec<(String, Box<dyn FnOnce() + Send + '_>)> = Vec::new();
    for (what, setup_fault, how, xs) in cases {
        let fx = &fx;
        jobs.push((
            what.to_string(),
            Box::new(move || {
                let (d, radio) = setup("s06", &fx.cp, &fx.file);
                let live = radio.h.live_vfo();
                let old = radio.h.image();
                radio.h.configure(|c| setup_fault(&mut c.faults));
                let done = go(&radio, &req(&d.join("want.bin"), &backup(&d)), quiet);
                eprintln!("OUTCOME s06 {what}: exit {}", done.code);
                match how {
                    Some("fail") => {
                        assert_eq!(done.code, EXIT_WRITE_FAILED, "{what}\n{}", done.text());
                        assert!(
                            done.err.contains("wholly old or wholly new")
                                || done.err.contains(NOTHING_COMMITTED),
                            "{what}\n{}",
                            done.text()
                        );
                        assert_eq!(radio.h.reloads(), 0, "{what}");
                        assert_old_or_new(&radio.h, &old, &fx.file, what);
                        radio.h.set_faults(Faults::default());
                        rerun(&radio, &d, &fx.file, &live, what);
                    }
                    other => {
                        assert_eq!(done.code, 0, "{what}\n{}", done.text());
                        assert_eq!(
                            radio.h.x_requests(),
                            xs,
                            "{what}: exact X requests\n{}",
                            done.text()
                        );
                        assert!(
                            done.out.contains("written and verified: 3 sectors"),
                            "{what}\n{}",
                            done.text()
                        );
                        let retries = if other.is_some() {
                            "0 retries"
                        } else {
                            "1 retry"
                        };
                        assert!(
                            done.out.contains(retries),
                            "{what}: {retries}\n{}",
                            done.text()
                        );
                        assert_converged_fast(&radio, &fx.file, &live, what);
                    }
                }
            }),
        ));
    }
    par(jobs);
}

/// A late byte right after a reply: the host reads it (one byte more than a run without the fault, which is the proof
/// the fault fired) and drains it before the next step, so nothing is retried and the write converges.
#[test]
fn s06_a_late_byte_after_a_reply_is_read_and_drained_without_a_retry() {
    let fx = three_fx();
    let run = |nth: Option<u32>| {
        let (d, radio) = setup("s06late", &fx.cp, &fx.file);
        let live = radio.h.live_vfo();
        radio
            .h
            .configure(|c| c.faults.late_byte_after_x = nth.map(|n| (n, 0xFC)));
        let port = radio.port(quiet);
        let rx = port.rx.clone();
        let done = run_on(port, &req(&d.join("want.bin"), &backup(&d)), &mut env());
        assert_eq!(done.code, 0, "{nth:?}\n{}", done.text());
        assert!(
            done.out.contains("written and verified: 3 sectors"),
            "{}",
            done.text()
        );
        assert!(done.out.contains("0 retries"), "{nth:?}\n{}", done.text());
        assert_eq!(
            radio.h.x_requests(),
            9,
            "{nth:?}: X 1, X 2, X 3 for each of three sectors"
        );
        assert_converged_fast(&radio, &fx.file, &live, "s06late");
        rx.get()
    };
    let (base, a, b, c) = std::thread::scope(|s| {
        let h0 = s.spawn(|| run(None));
        let h1 = s.spawn(|| run(Some(1)));
        let h2 = s.spawn(|| run(Some(5)));
        let h3 = s.spawn(|| run(Some(9)));
        (
            h0.join().unwrap(),
            h1.join().unwrap(),
            h2.join().unwrap(),
            h3.join().unwrap(),
        )
    });
    assert_eq!(
        [a, b, c],
        [base + 1; 3],
        "each late byte was delivered to the host exactly once"
    );
}

// --- 7. the session timeout mid-plan ---

/// The radio's own 10 s session ends between two frames (the virtual clock moved by `advance`): the radio drops the
/// pending sector, answers the next frame with a refusal, and the write ends with a clear failure; a re-run converges.
#[test]
fn s07_the_radios_session_ending_mid_plan_fails_clearly_and_a_rerun_converges() {
    let fx = three_fx();
    let (d, radio) = setup("s07a", &fx.cp, &fx.file);
    let live = radio.h.live_vfo();
    // before the X 2 of sector 2 (the fifth X)
    let done = go(
        &radio,
        &req(&d.join("want.bin"), &backup(&d)),
        at_nth_x(5, |h| h.advance(10_001)),
    );
    // the radio dropped the pending sector: it refuses the X 2, and the retry (a fresh X 1) writes sector 2 again
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains("written and verified: 3 sectors"),
        "{}",
        done.text()
    );
    assert!(done.out.contains("1 retry"), "{}", done.text());
    assert_eq!(
        radio.h.x_requests(),
        11,
        "sector 1 (3), sector 2 (X 1, the refused X 2, then its retry's 3), sector 3 (3)"
    );
    assert_converged_fast(&radio, &fx.file, &live, "s07a");
}

/// The host stalls past 10 s between two frames (a real wait of 10.1 s, as the guard's timer is real time; the sim's
/// clock moves with `advance`): the guard has dropped the sector, so the write ends `SessionExpired` with nothing
/// wrongly sent; a re-run converges.
#[test]
fn s07_a_host_stall_over_ten_seconds_is_session_expired_and_a_rerun_converges() {
    let fx = three_fx();
    let (d, radio) = setup("s07b", &fx.cp, &fx.file);
    let live = radio.h.live_vfo();
    let old = radio.h.image();
    let armed = std::rc::Rc::new(std::cell::Cell::new(false));
    let a2 = armed.clone();
    let mut xs = 0;
    let port = radio.port_with_read(
        move |b, _| {
            if b.first() == Some(&b'X') {
                xs += 1;
                // the X 2 of sector 2 has just been sent: stall before its reply is read
                if xs == 5 {
                    a2.set(true);
                }
            }
        },
        move |h| {
            if armed.replace(false) {
                std::thread::sleep(Duration::from_millis(10_100));
                h.advance(10_001);
            }
        },
    );
    let done = run_on(port, &req(&d.join("want.bin"), &backup(&d)), &mut env());
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(
        done.err.contains("session expired mid-sector"),
        "{}",
        done.text()
    );
    assert!(
        done.err
            .contains("last sector confirmed committed is 0x03000"),
        "{}",
        done.text()
    );
    // no C 5 went out; the radio's own session ended (10 s without a byte) and it loaded what it held, as the docs say
    assert!(
        !radio
            .h
            .written()
            .iter()
            .any(|w| w.starts_with(&[0x43, 0x05]))
    );
    assert_eq!(radio.h.reloads(), 1);
    assert_old_or_new(&radio.h, &old, &fx.file, "s07b");
    rerun(&radio, &d, &fx.file, &live, "s07b");
}

// --- 8. lost replies ---

#[test]
fn s08_lost_replies_on_x1_x2_x3_and_double_losses() {
    let fx = hotspot_fx();
    // (first lost X, further lost Xs, exit code, X requests the radio saw, X 3 commits it executed): X 1-3 are the first attempt,
    // 4-6 the retry. A lost X 1 or X 2 reply leaves the sector pending, so the retry's X 1 is refused; that refusal drops
    // the sector and the X 1 sent again is taken, so the write converges within the run (one commit, no skip). A
    // lost X 3 reply was committed; its retry rewrites the identical sector (a skip, but still a commit: 2). A second
    // lost reply in the retry then fails the write.
    let cases: [(u32, &[u32], i32, usize, u32); 8] = [
        (1, &[], 0, 5, 1),
        (2, &[], 0, 6, 1),
        (3, &[], 0, 6, 2),
        (1, &[4], 6, 4, 0),
        (2, &[4], 6, 4, 0),
        (3, &[4], 6, 4, 1),
        (3, &[6], 6, 6, 2),
        (3, &[4, 6], 6, 4, 1),
    ];
    let mut jobs: Vec<(String, Box<dyn FnOnce() + Send + '_>)> = Vec::new();
    for (first, more, code, xs, commits) in cases {
        let fx = &fx;
        jobs.push((
            format!("lost {first}+{more:?}"),
            Box::new(move || {
                let what = format!("lost X {first} and {more:?}");
                let (d, radio) = setup("s08", &fx.cp, &fx.file);
                let live = radio.h.live_vfo();
                let old = radio.h.image();
                radio.h.configure(|c| {
                    c.faults.lose_reply_on_x = Some(first);
                    c.faults.lose_replies_on_x = more.to_vec();
                });
                let done = go(&radio, &req(&d.join("want.bin"), &backup(&d)), quiet);
                assert_eq!(done.code, code, "{what}\n{}", done.text());
                assert_eq!(
                    radio.h.x_requests(),
                    xs,
                    "{what}: the fault changed what the radio saw\n{}",
                    done.text()
                );
                assert_eq!(radio.h.commits(), commits, "{what}\n{}", done.text());
                if code == 0 {
                    assert!(
                        done.out.contains("written and verified"),
                        "{what}\n{}",
                        done.text()
                    );
                    assert!(done.out.contains("1 retry"), "{what}\n{}", done.text());
                    assert_eq!(
                        radio.h.sector_skips(),
                        u32::from(first == 3),
                        "{what}: only a lost X 3 reply's retry rewrites a committed sector"
                    );
                    assert_converged_fast(&radio, &fx.file, &live, &what);
                } else {
                    assert!(
                        done.err.contains(AFTER_FAILURE) || done.err.contains(NOTHING_COMMITTED),
                        "{what}\n{}",
                        done.text()
                    );
                    assert_eq!(radio.h.reloads(), 0, "{what}: no C 5 after a failure");
                    assert_old_or_new(&radio.h, &old, &fx.file, &what);
                    radio.h.set_faults(Faults::default());
                    rerun(&radio, &d, &fx.file, &live, &what);
                }
            }),
        ));
    }
    par(jobs);
}

// --- 9. a forced-split hazard: refused at preflight ---

#[test]
fn s09_an_unframable_plan_is_refused_before_the_backup_and_a_clean_file_then_converges() {
    let fx = hotspot_fx();
    // X 1's pair `58 01` in the data at 0x5800 forces a frame to start at 0x5801, whose address bytes are `58 01`
    use dm32_codeplug::model::decode;
    let mut bad = fx.file.clone();
    bad[0x5800] = 0x58;
    bad[0x5801] = 0x01;
    let bad = decode(&Image::from_bytes(&bad))
        .encode_in_place()
        .unwrap()
        .bytes()
        .to_vec();
    assert_eq!(
        &bad[0x5800..0x5802],
        &[0x58, 0x01],
        "the bytes survive the encoder"
    );
    let (d, radio) = setup("s09", &fx.cp, &bad);
    let live = radio.h.live_vfo();
    let old = radio.h.image();
    let b = backup(&d);
    let done = go(&radio, &req(&d.join("want.bin"), &b), quiet);
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(done.err.contains("can't be sent safely"), "{}", done.text());
    assert_nothing_sent(&done, &radio.h);
    // the preflight (gate 6, the plan) comes before the backup (gate 7): no backup was written
    assert!(!b.exists(), "no backup for a plan that was refused");
    assert!(radio.h.image() == old);
    assert_eq!(radio.h.reloads(), 0);
    // a file without the hazard writes and converges
    std::fs::write(d.join("want.bin"), &fx.file).unwrap();
    rerun(&radio, &d, &fx.file, &live, "s09");
}

// --- 10. idempotence ---

#[test]
fn s10_writing_the_same_file_twice_sends_nothing_the_second_time() {
    let fx = hotspot_fx();
    let (d, radio) = setup("s10", &fx.cp, &fx.file);
    let live = radio.h.live_vfo();
    let done = go(&radio, &req(&d.join("want.bin"), &backup(&d)), quiet);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains("written and verified: 1 sector, 6 bytes"),
        "{}",
        done.text()
    );
    let (sent, requests, log) = (writes(&radio.h), radio.h.x_requests(), radio.h.log().len());
    let b = backup(&d);
    let done = go(&radio, &req(&d.join("want.bin"), &b), quiet);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.out.contains(NOTHING_TO_WRITE), "{}", done.text());
    assert_eq!(writes(&radio.h), sent, "nothing sent, not even C 5");
    assert_eq!(radio.h.x_requests(), requests);
    assert_eq!(radio.h.reloads(), 1, "the one reload was the first write's");
    assert!(!b.exists(), "an empty plan needs no backup");
    assert!(
        radio.h.log().len() > log,
        "(the second run did read the radio)"
    );
    assert_converged_fast(&radio, &fx.file, &live, "s10");
}

// --- 11. rung B: --touch ---

#[test]
fn s11_touch_0x3000_is_one_skip_and_one_commit_and_leaves_the_image() {
    let fx = hotspot_fx();
    let (d, radio) = setup("s11", &fx.cp, &fx.file);
    let live = radio.h.live_vfo();
    let before = radio.h.image();
    let b = backup(&d);
    let pre_read = fresh(&radio.h);
    let mut r = req(&d.join("want.bin"), &b);
    r.what = WriteWhat::Touch(0x3000);
    let done = go(&radio, &r, quiet);
    assert_eq!(done.code, 0, "{}", done.text());
    assert_eq!(radio.h.sector_skips(), 1, "{}", done.text());
    assert_eq!(radio.h.commits(), 1, "{}", done.text());
    assert!(
        done.out
            .contains("storage.sector_skips 0 -> 1 (+1), cps.commits 0 -> 1 (+1)"),
        "{}",
        done.text()
    );
    let mut a = radio.h.image();
    let mut z = before;
    a[0x1_9000..0x1_B000].fill(0); // the journal's own sectors change with every rewrite
    z[0x1_9000..0x1_B000].fill(0);
    assert!(a == z, "the image is unchanged");
    assert_eq!(&radio.h.live_vfo(), &live);
    assert!(
        std::fs::read(&b).unwrap() == pre_read,
        "the backup is the radio as it was read, byte for byte"
    );
    assert_eq!(radio.h.reloads(), 1);
}

// --- 12. rung C ---

#[test]
fn s12_the_rung_c_rehearsal_one_six_byte_run_and_nothing_else_changes() {
    let fx = hotspot_fx();
    let d = scratch("s12");
    let new = d.join("new.bin");
    std::fs::write(&new, &fx.file).unwrap();
    let radio = Shared::new(base_cfg().with_codeplug(&fx.cp));
    let live = radio.h.live_vfo();
    let read = d.join("radio.bin");
    read_to(&radio, &read);
    // the dry run: one sector, one 6-byte run at record+0x11, named by what it changes
    let mut dry = req(&new, &backup(&d));
    dry.dry_run = true;
    let done = go(&radio, &dry, quiet);
    assert_eq!(done.code, 0, "{}", done.text());
    for w in [
        "plan: 1 sector, 6 bytes, 1 run",
        "  sector 0x03000: 0x037A1 +6",
        "    0x037A1 +6: channel 1 (RX frequency, TX frequency)",
    ] {
        assert!(done.out.contains(w), "{w:?} missing:\n{}", done.text());
    }
    let hash = hash_of(&done);
    // the scripted write bound to that hash
    let b = backup(&d);
    let mut w = req(&new, &b);
    w.allow_scripted = true;
    w.expect_plan = Some(hash);
    let done = go(&radio, &w, quiet);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains("written and verified: 1 sector, 6 bytes"),
        "{}",
        done.text()
    );
    // the six bytes went over the wire in one X 2, and nowhere else
    let x2: Vec<Vec<u8>> = radio
        .h
        .log()
        .into_iter()
        .filter(|q| q.starts_with(&[b'X', 2]))
        .collect();
    assert_eq!(x2.len(), 1, "one X 2");
    // 58 02, the physical address 0x007037A1 (big-endian), the length 6 (big-endian), the six bytes: 14 bytes
    assert_eq!(
        x2[0],
        [
            0x58, 0x02, 0x00, 0x70, 0x37, 0xA1, 0x00, 0x06, 0x75, 0x27, 0x43, 0x00, 0x75, 0x27
        ],
        "the exact X 2 frame"
    );
    assert_eq!(radio.h.reloads(), 1);
    // a read afterwards differs from the backup at those bytes only
    let after = d.join("after.bin");
    read_to(&radio, &after);
    let (was, now) = (std::fs::read(&b).unwrap(), std::fs::read(&after).unwrap());
    assert_eq!(
        std::fs::read(&read).unwrap(),
        was,
        "the backup is the radio as it was read"
    );
    assert_eq!(diff(&was, &now), vec![0x37A1, 0x37A2, 0x37A5, 0x37A6]);
    assert_eq!(&now[0x37A1..0x37A7], &HOTSPOT_RUN);
    assert_converged_fast(&radio, &fx.file, &live, "s12");
}

// --- 11b. rung B through the real command form ---

/// A dry run of `--touch 0x3000` shows the plan hash; the write is bound to it with `--yes --expect-plan` and
/// `DM32_ALLOW_SCRIPTED_WRITE`, on a port that does not claim to be the sim (so the `--yes` bypass for the sim is not
/// what lets it through). A wrong hash is refused with nothing sent.
#[test]
fn s11_touch_through_the_scripted_form_is_bound_to_the_dry_runs_hash() {
    let fx = hotspot_fx();
    let d = scratch("s11b");
    let new = d.join("want.bin");
    std::fs::write(&new, &fx.file).unwrap();
    let cfg = base_cfg().with_codeplug(&fx.cp);
    let touch = |dry: bool, hash: Option<String>| {
        let mut r = req(&new, &backup(&d));
        r.what = WriteWhat::Touch(0x3000);
        r.dry_run = dry;
        r.yes = !dry;
        r.allow_scripted = true;
        r.expect_plan = hash;
        let radio = SimRadio::new(cfg.clone());
        let h = radio.handle();
        (run_on(NotSim(radio), &r, &mut env()), h)
    };
    let (dry, h) = touch(true, None);
    assert_eq!(dry.code, 0, "{}", dry.text());
    assert_nothing_sent(&dry, &h);
    let hash = hash_of(&dry);
    assert_eq!(hash.len(), 64);
    // a wrong hash: refused, no X at all
    let (bad, h) = touch(false, Some("0".repeat(64)));
    assert_eq!(bad.code, EXIT_REFUSED, "{}", bad.text());
    assert!(
        bad.err.contains(&format!("the plan's hash is {hash}")),
        "{}",
        bad.text()
    );
    assert_nothing_sent(&bad, &h);
    // the right one: one skip, one commit, the image as it was
    let (ok, h) = touch(false, Some(hash));
    assert_eq!(ok.code, 0, "{}", ok.text());
    assert_eq!(
        (h.sector_skips(), h.commits(), h.reloads()),
        (1, 1, 1),
        "{}",
        ok.text()
    );
    assert!(
        ok.out
            .contains("storage.sector_skips 0 -> 1 (+1), cps.commits 0 -> 1 (+1)"),
        "{}",
        ok.text()
    );
}
