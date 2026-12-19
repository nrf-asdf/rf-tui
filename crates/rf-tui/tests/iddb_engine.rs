//! The DMR ID database write as the TUI drives it: [`iddb_check`] (the gates, the backup and the plan), a confirmation
//! the caller asks ([`confirm_typed`] for any number of radios at once, [`confirm_scripted`]), then [`iddb_write`]; and
//! the progress events both send. On the firmware-faithful sim, with a scratch data dir; synthetic users only.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dm32_codeplug::iddb::{self, PAGE, Record};
use dm32_proto::cps::CpsTiming;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::iddb::iddb_lookup;
use dm32_proto::identify::Timing;
use dm32_proto::session::DebugLink;
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimHandle};
use rf_tui::gates::iddb::{
    BackupTarget, CheckOutcome, Checked, IddbEnv, IddbEvent, NO_DATABASE_NOW, OLD_DATABASE, Phase,
    confirm_scripted, confirm_typed, iddb_check, iddb_write,
};
use rf_tui::gates::{EXIT_WRITE_FAILED, Simulated, WriteEnv};
use rf_tui::safe_write::CommitOps;
use rf_tui::write::Pacing;

#[path = "common/sim_ports.rs"]
mod sim_ports;
use sim_ports::Shared;

fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!(
        "dm32-iddb-engine-{}-{n}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Synthetic users (never RadioID data).
fn users(n: u32, first: u32) -> Vec<Record> {
    (0..n)
        .map(|i| Record {
            id: first + i * 7,
            text: format!("ZZ{}T{i} Alice Springfield", i % 10),
        })
        .collect()
}

/// The database file for `recs`, and its pages.
fn db_file(dir: &Path, recs: &[Record]) -> (PathBuf, Vec<[u8; PAGE]>) {
    let db = iddb::encode_c(recs).unwrap();
    let p = dir.join("users.iddb");
    std::fs::write(&p, db.pages.concat()).unwrap();
    let pages = rf_tui::iddb_cmd::load_db(&p).unwrap();
    (p, pages)
}

/// Short timeouts, no real waits; `stop` after `stop_after` asks; every event into `log`.
fn env(stop_after: Option<usize>, log: &Arc<Mutex<Vec<IddbEvent>>>) -> IddbEnv<'static> {
    let mut n = 0usize;
    let log = Arc::clone(log);
    IddbEnv {
        write: WriteEnv {
            known_good: rf_tui::compat::embedded_list(),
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
            data_dir: None,
            keep_awake: Box::new(|_| Box::new(())),
        },
        read_chunk: 32768,
        arm_stop: Box::new(|| Ok(())),
        stop: Box::new(move || {
            n += 1;
            stop_after.is_some_and(|k| n > k)
        }),
        events: Box::new(move |e| log.lock().unwrap().push(e)),
    }
}

/// One hook for every port, so ports over different radios are one type (a batch's `Checked`s are).
fn quiet(_: &[u8], _: &SimHandle) {}

fn log() -> Arc<Mutex<Vec<IddbEvent>>> {
    Arc::new(Mutex::new(Vec::new()))
}

/// `iddb_check` over `t`, the backup in the radio's folder under `data`.
fn check<T: Transport + Simulated>(
    t: T,
    pages: &[[u8; PAGE]],
    file: &Path,
    data: &Path,
    cps: bool,
    e: &mut IddbEnv<'_>,
) -> CheckOutcome<T> {
    check_out(t, pages, file, data, cps, e).0
}

/// [`check`], and what it wrote on `out`.
fn check_out<T: Transport + Simulated>(
    t: T,
    pages: &[[u8; PAGE]],
    file: &Path,
    data: &Path,
    cps: bool,
    e: &mut IddbEnv<'_>,
) -> (CheckOutcome<T>, String) {
    let (mut o, mut er) = (Vec::new(), Vec::new());
    let c = iddb_check(
        move |_| Ok(ReadOnlyGuard::new(t)),
        "sim",
        pages,
        file,
        &BackupTarget::Radio(data.to_path_buf()),
        cps,
        e,
        &mut o,
        &mut er,
    );
    (c, String::from_utf8(o).unwrap())
}

fn ready<T: Transport>(c: CheckOutcome<T>) -> Checked<T> {
    match c {
        CheckOutcome::Ready(p) => p,
        CheckOutcome::Holds => panic!("the radio already holds it"),
        CheckOutcome::Refused(c) => panic!("refused, exit {c}"),
    }
}

fn write<T: Transport>(p: Checked<T>, e: &mut IddbEnv<'_>) -> (i32, String) {
    let ok = confirm_typed(&[&p], &format!("write {}", p.writes()))
        .unwrap()
        .pop()
        .unwrap();
    let (mut o, mut er) = (Vec::new(), Vec::new());
    let code = iddb_write(p, ok, e, &mut o, &mut er);
    (
        code,
        format!(
            "exit {code}\n--- out\n{}--- err\n{}",
            String::from_utf8(o).unwrap(),
            String::from_utf8(er).unwrap()
        ),
    )
}

/// Files under `d`, recursively.
fn files_under(d: &Path) -> usize {
    std::fs::read_dir(d).map_or(0, |rd| {
        rd.flatten()
            .map(|e| {
                let p = e.path();
                if p.is_dir() { files_under(&p) } else { 1 }
            })
            .sum()
    })
}

#[test]
fn check_then_write() {
    let d = scratch("ctw");
    let data = d.join("data");
    let recs = users(200, 10_000_001);
    let (f, pages) = db_file(&d, &recs);
    let r = Shared::new(SimConfig::firmware_dm32());
    let l = log();
    let mut e = env(None, &l);
    let p = ready(check(r.port(quiet), &pages, &f, &data, true, &mut e));
    assert!(p.writes() > 0);
    assert_eq!(p.hash().len(), 64);
    assert!(p.secs() > 0.0);
    assert!(
        p.backup().exists(),
        "the backup is made before any confirmation"
    );
    assert!(p.backup().starts_with(&data));
    assert_eq!(r.h.x_requests(), 0, "nothing written by the check");
    let (code, text) = write(p, &mut e);
    assert_eq!(code, 0, "{text}");
    let mut port = r.port(quiet);
    let look = iddb_lookup(
        &mut DebugLink::new(&mut port, Duration::from_millis(500)),
        0,
    )
    .unwrap();
    assert_eq!(look.records as usize, recs.len());
}

#[test]
fn batch_needs_the_exact_total() {
    let d = scratch("batch");
    let (f, pages) = db_file(&d, &users(200, 10_000_001));
    let l = log();
    let mut e = env(None, &l);
    let mut cfg2 = SimConfig::firmware_dm32();
    cfg2.uid[2] = 0x3333_0002;
    let a = ready(check(
        Shared::new(SimConfig::firmware_dm32()).port(quiet),
        &pages,
        &f,
        &d.join("data"),
        true,
        &mut e,
    ));
    let b = ready(check(
        Shared::new(cfg2).port(quiet),
        &pages,
        &f,
        &d.join("data"),
        true,
        &mut e,
    ));
    let sum = a.writes() + b.writes();
    assert_eq!(
        confirm_typed(&[&a, &b], &format!("write {sum}")).map(|v| v.len()),
        Some(2)
    );
    assert_eq!(
        confirm_typed(&[&a, &b], &format!("  write {sum}\n")).map(|v| v.len()),
        Some(2),
        "trimmed"
    );
    for bad in [
        format!("write {}", sum - 1),
        format!("write {}", sum + 1),
        "write".to_string(),
        String::new(),
    ] {
        assert!(confirm_typed(&[&a, &b], &bad).is_none(), "{bad:?}");
    }
}

#[test]
fn scripted_needs_the_hash() {
    let d = scratch("scripted");
    let (f, pages) = db_file(&d, &users(200, 10_000_001));
    let l = log();
    let mut e = env(None, &l);
    let p = ready(check(
        Shared::new(SimConfig::firmware_dm32()).port(quiet),
        &pages,
        &f,
        &d.join("data"),
        true,
        &mut e,
    ));
    assert!(confirm_scripted(&p, p.hash()).is_some());
    assert!(confirm_scripted(&p, &p.hash().to_ascii_uppercase()).is_some());
    let other = if p.hash().starts_with('0') {
        "1".repeat(64)
    } else {
        "0".repeat(64)
    };
    assert!(confirm_scripted(&p, &other).is_none());
}

#[test]
fn a_radio_holding_it_is_holds() {
    let d = scratch("holds");
    let data = d.join("data");
    let (f, pages) = db_file(&d, &users(200, 10_000_001));
    let r = Shared::new(SimConfig::firmware_dm32());
    let l = log();
    let mut e = env(None, &l);
    let p = ready(check(r.port(quiet), &pages, &f, &data, true, &mut e));
    assert_eq!(write(p, &mut e).0, 0);
    let before = files_under(&data);
    let again = check(r.port(quiet), &pages, &f, &data, true, &mut e);
    assert!(matches!(again, CheckOutcome::Holds));
    assert_eq!(files_under(&data), before, "no backup made");
}

/// The events of a check and a write, on the X path and the fast one.
#[test]
fn events_in_order() {
    for cps in [true, false] {
        let d = scratch("events");
        let (f, pages) = db_file(&d, &users(200, 10_000_001));
        let r = Shared::new(SimConfig::firmware_dm32());
        let l = log();
        let mut e = env(None, &l);
        let (c, out) = check_out(r.port(quiet), &pages, &f, &d.join("data"), cps, &mut e);
        assert_eq!(
            out.contains("path: the fast protocol"),
            !cps,
            "cps {cps}: {out}"
        );
        let (code, text) = write(ready(c), &mut e);
        assert_eq!(code, 0, "cps {cps}: {text}");
        let ev = l.lock().unwrap().clone();
        assert_eq!(
            ev.first(),
            Some(&IddbEvent::Phase(Phase::Identify)),
            "cps {cps}: {ev:?}"
        );
        assert_eq!(
            ev.last(),
            Some(&IddbEvent::Phase(Phase::Lookup)),
            "cps {cps}: {ev:?}"
        );
        let at = |want: IddbEvent| {
            ev.iter()
                .position(|x| *x == want)
                .unwrap_or_else(|| panic!("cps {cps}: no {want:?} in {ev:?}"))
        };
        let (read, backup, erase) = (
            at(IddbEvent::Phase(Phase::Read)),
            at(IddbEvent::Phase(Phase::Backup)),
            at(IddbEvent::Phase(Phase::Erase)),
        );
        assert!(read < backup && backup < erase, "cps {cps}: {ev:?}");
        assert!(
            at(IddbEvent::Phase(Phase::Recheck)) < erase,
            "cps {cps}: {ev:?}"
        );
        // the fresh read: done rises to its total
        let reads: Vec<(usize, usize)> = ev[read..backup]
            .iter()
            .filter_map(|x| match *x {
                IddbEvent::Read { done, total } => Some((done, total)),
                _ => None,
            })
            .collect();
        assert!(!reads.is_empty(), "cps {cps}: {ev:?}");
        assert!(
            reads.windows(2).all(|w| w[0].0 <= w[1].0),
            "cps {cps}: {reads:?}"
        );
        let &(done, total) = reads.last().unwrap();
        assert_eq!(done, total, "cps {cps}: {reads:?}");
        // the page writes: done rises to the plan's total, after the erase phase began
        let writes: Vec<(usize, usize)> = ev
            .iter()
            .enumerate()
            .filter_map(|(i, x)| match *x {
                IddbEvent::Pages { done, total, .. } => {
                    assert!(i > erase, "cps {cps}: a page write before the erase phase");
                    Some((done, total))
                }
                _ => None,
            })
            .collect();
        assert!(!writes.is_empty(), "cps {cps}: {ev:?}");
        assert!(
            writes.windows(2).all(|w| w[0].0 < w[1].0),
            "cps {cps}: {writes:?}"
        );
        let &(done, total) = writes.last().unwrap();
        assert_eq!(done, total, "cps {cps}: {writes:?}");
        assert!(!ev.iter().any(|x| matches!(x, IddbEvent::Stopped { .. })));
    }
}

#[test]
fn a_stop_says_what_the_radio_holds() {
    for cps in [true, false] {
        let stopped = |stop_after: usize| {
            let d = scratch("stop");
            let (f, pages) = db_file(&d, &users(200, 10_000_001));
            let r = Shared::new(SimConfig::firmware_dm32());
            let l = log();
            let mut e = env(Some(stop_after), &l);
            let p = ready(check(
                r.port(quiet),
                &pages,
                &f,
                &d.join("data"),
                cps,
                &mut e,
            ));
            let (code, text) = write(p, &mut e);
            assert_eq!(code, EXIT_WRITE_FAILED, "cps {cps}: {text}");
            let ev = l.lock().unwrap().clone();
            let holds: Vec<&'static str> = ev
                .iter()
                .filter_map(|x| match *x {
                    IddbEvent::Stopped { holds } => Some(holds),
                    _ => None,
                })
                .collect();
            (holds, text)
        };
        let (holds, text) = stopped(2);
        assert_eq!(holds, vec![NO_DATABASE_NOW], "cps {cps}: {text}");
        let (holds, text) = stopped(0);
        assert_eq!(holds, vec![OLD_DATABASE], "cps {cps}: {text}");
    }
}
