//! The DMR ID database written to several radios side by side ([`Batch`]): each radio's own gates, one typed
//! confirmation for the sum of every plan's page writes, each radio's own outcome. On simulated radios told apart by
//! their chip UIDs (`sim:uid=N`), a scratch data dir and short timings; synthetic users only, their IDs 8 digits (above
//! every 7-digit user ID RadioID allocates).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use dm32_proto::cps::CpsTiming;
use dm32_proto::identify::Timing;
use rf_tui::compat::{self, List};
use rf_tui::gates::iddb::{
    IddbEvent, NO_DATABASE_NOW, NONE_OR_NEW, NOTHING_SENT, OLD_DATABASE, OLD_OR_NONE,
    OLD_OR_NONE_FAST,
};
use rf_tui::gates::{EXIT_NOT_CONFIRMED, EXIT_REFUSED};
use rf_tui::iddb_batch::{Batch, BatchEnv, BatchMsg, BatchTimings, Opener, RowCheck, SimRadios};

/// How long a test waits for the next message before it fails, rather than hanging.
const WAIT: Duration = Duration::from_secs(60);
const T: Duration = Duration::from_millis(500);

fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-iddb-batch-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A synthetic `user.csv` (RadioID's columns) of `n` users, built and kept in the data dir as the TUI keeps one.
fn db_in(data: &Path, n: u32) -> PathBuf {
    let mut csv = String::from("RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\n");
    for i in 0..n {
        csv.push_str(&format!(
            "{},ZZ{}T{i},Alice,Lastname,Springfield,State,Nowhere\n",
            10_000_001 + i * 7,
            i % 10
        ));
    }
    let built = rf_tui::iddb_cmd::build_pages(csv.as_bytes(), None).unwrap();
    rf_tui::iddb_files::save_db(data, &built.pages, &[], "20261219").unwrap()
}

fn timings() -> BatchTimings {
    BatchTimings {
        identify: Timing {
            reply: Duration::from_millis(300),
            stock_gap: Duration::from_millis(50),
        },
        link_timeout: T,
        read: CpsTiming {
            reply: T,
            retry_waits: [Duration::from_millis(5); 4],
        },
        reply_timeout: Duration::from_millis(300),
        read_chunk: 32768,
        pace: |_| {},
    }
}

fn env_with(data: &Path, known_good: List) -> BatchEnv {
    BatchEnv {
        data_dir: data.to_path_buf(),
        known_good,
        keep_awake: Box::new(|_| Box::new(())),
        timings: timings(),
    }
}

fn env(data: &Path) -> BatchEnv {
    env_with(data, compat::embedded_list())
}

/// The embedded list with nothing on it: an upstream build is refused for `iddb`, the fork's is not.
fn no_upstream() -> List {
    let mut l = compat::embedded_list();
    l.epochs.clear();
    l.waivers.clear();
    l
}

fn ports(p: &[&str]) -> Vec<String> {
    p.iter().map(|s| s.to_string()).collect()
}

/// Every message a batch sent, by port.
#[derive(Default)]
struct Seen {
    checked: BTreeMap<String, RowCheck>,
    done: BTreeMap<String, i32>,
    events: BTreeMap<String, Vec<IddbEvent>>,
    lines: BTreeMap<String, Vec<String>>,
}

impl Seen {
    fn take(&mut self, m: BatchMsg) {
        match m {
            BatchMsg::Line { port, text, .. } => self.lines.entry(port).or_default().push(text),
            BatchMsg::Event { port, event } => self.events.entry(port).or_default().push(event),
            BatchMsg::Checked { port, result } => {
                assert!(
                    self.checked.insert(port.clone(), result).is_none(),
                    "{port} checked twice"
                );
            }
            BatchMsg::Done { port, code } => {
                assert!(
                    self.done.insert(port.clone(), code).is_none(),
                    "{port} done twice"
                );
            }
        }
    }

    /// Messages until `until` holds, failing after [`WAIT`] of quiet.
    fn until(&mut self, rx: &mpsc::Receiver<BatchMsg>, until: impl Fn(&Seen) -> bool) {
        while !until(self) {
            let m = rx
                .recv_timeout(WAIT)
                .unwrap_or_else(|e| panic!("no message ({e}): {:?}", self.lines));
            self.take(m);
        }
    }

    fn until_checked(&mut self, rx: &mpsc::Receiver<BatchMsg>, n: usize) {
        self.until(rx, |s| s.checked.len() == n);
    }

    /// Every port done, and then nothing more comes: exactly one `Done` each.
    fn until_done(&mut self, rx: &mpsc::Receiver<BatchMsg>, n: usize) {
        self.until(rx, |s| s.done.len() == n);
        while let Ok(m) = rx.recv_timeout(Duration::from_millis(200)) {
            self.take(m);
        }
    }

    fn writes(&self, port: &str) -> usize {
        match &self.checked[port] {
            RowCheck::Ready { writes, .. } => *writes,
            other => panic!("{port}: {other:?}\n{:?}", self.lines.get(port)),
        }
    }

    fn text(&self, port: &str) -> String {
        self.lines
            .get(port)
            .map(|l| l.join("\n"))
            .unwrap_or_default()
    }

    /// What each write that failed (not stopped) said its radio holds.
    fn failed(&self, port: &str) -> Vec<&'static str> {
        self.events
            .get(port)
            .into_iter()
            .flatten()
            .filter_map(|e| match *e {
                IddbEvent::Failed { holds } => Some(holds),
                _ => None,
            })
            .collect()
    }

    fn stopped(&self, port: &str) -> Vec<&'static str> {
        self.events
            .get(port)
            .into_iter()
            .flatten()
            .filter_map(|e| match *e {
                IddbEvent::Stopped { holds } => Some(holds),
                _ => None,
            })
            .collect()
    }
}

/// A keep-awake hold that counts its release.
struct Hold(Arc<AtomicUsize>);

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn two_radios_written_side_by_side() {
    let d = scratch("two");
    let data = d.join("data");
    let db = db_in(&data, 200);
    let p = ports(&["sim:uid=1", "sim:uid=2"]);
    // one keep-awake hold for both radios, released by the time the last is done
    let held = Arc::new(AtomicUsize::new(0));
    let released = Arc::new(AtomicUsize::new(0));
    let mut e = env(&data);
    let (h, r) = (Arc::clone(&held), Arc::clone(&released));
    e.keep_awake = Box::new(move |_| {
        h.fetch_add(1, Ordering::SeqCst);
        Box::new(Hold(Arc::clone(&r)))
    });
    let (tx, rx) = mpsc::channel();
    let mut b = Batch::start(p.clone(), db, Opener::Sim(SimRadios::default()), e, tx);
    let mut s = Seen::default();
    s.until_checked(&rx, 2);
    let total = s.writes(&p[0]) + s.writes(&p[1]);
    assert_eq!(b.total(), total);
    assert_eq!(
        held.load(Ordering::SeqCst),
        0,
        "no hold before the confirmation"
    );
    b.confirm(&format!("write {total}")).unwrap();
    s.until_done(&rx, 2);
    assert_eq!(held.load(Ordering::SeqCst), 1);
    assert_eq!(released.load(Ordering::SeqCst), 1);
    for (port, uid) in p.iter().zip(["33330001", "33330002"]) {
        assert_eq!(s.done[port], 0, "{port}: {}", s.text(port));
        let RowCheck::Ready { backup, .. } = &s.checked[port] else {
            unreachable!()
        };
        assert!(backup.starts_with(&data), "{}", backup.display());
        let dir = backup.parent().unwrap();
        assert_eq!(dir.file_name().unwrap(), "backups", "{}", backup.display());
        let radio = dir.parent().unwrap();
        assert_eq!(
            radio.file_name().unwrap().to_string_lossy(),
            format!("11111111-22222222-{uid}"),
            "{}",
            backup.display()
        );
        assert_eq!(radio.parent().unwrap().file_name().unwrap(), "radios");
        assert!(backup.is_file());
        // each radio's own lines, as the CLI writes them
        let text = s.text(port);
        assert!(text.contains("plan hash:"), "{port}: {text}");
        assert!(text.contains("the radio looks up:"), "{port}: {text}");
    }
}

#[test]
fn a_wrong_total_writes_nothing() {
    let d = scratch("wrong");
    let data = d.join("data");
    let db = db_in(&data, 200);
    let p = ports(&["sim:uid=1", "sim:uid=2"]);
    let radios = SimRadios::default();
    let (tx, rx) = mpsc::channel();
    let mut b = Batch::start(p.clone(), db, Opener::Sim(radios.clone()), env(&data), tx);
    let mut s = Seen::default();
    s.until_checked(&rx, 2);
    let total = b.total();
    assert_eq!(total, s.writes(&p[0]) + s.writes(&p[1]));
    assert!(b.confirm(&format!("write {}", total - 1)).is_err());
    s.until_done(&rx, 2);
    let opener = Opener::Sim(radios);
    for port in &p {
        assert_eq!(s.done[port], EXIT_NOT_CONFIRMED, "{port}: {}", s.text(port));
        let l = opener.look(port, &compat::embedded_list(), T);
        assert_eq!(l.refused, None, "{l:?}");
        assert_eq!(
            l.holds,
            Some((None, 0)),
            "{port}: still without the database: {l:?}"
        );
    }
}

#[test]
fn holds_and_too_small_are_left_out() {
    let d = scratch("left-out");
    let data = d.join("data");
    let db = db_in(&data, 200);
    let radios = SimRadios::default();
    // radio 1 holds the database already
    {
        let (tx, rx) = mpsc::channel();
        let p = ports(&["sim:uid=1"]);
        let mut b = Batch::start(
            p.clone(),
            db.clone(),
            Opener::Sim(radios.clone()),
            env(&data),
            tx,
        );
        let mut s = Seen::default();
        s.until_checked(&rx, 1);
        b.confirm(&format!("write {}", b.total())).unwrap();
        s.until_done(&rx, 1);
        assert_eq!(s.done[&p[0]], 0, "{}", s.text(&p[0]));
    }
    let p = ports(&["sim:uid=1", "sim:upstream,uid=2", "sim:uid=3"]);
    let (tx, rx) = mpsc::channel();
    let mut b = Batch::start(
        p.clone(),
        db,
        Opener::Sim(radios),
        env_with(&data, no_upstream()),
        tx,
    );
    let mut s = Seen::default();
    s.until_checked(&rx, 3);
    assert_eq!(s.checked[&p[0]], RowCheck::Holds);
    assert_eq!(
        s.checked[&p[1]],
        RowCheck::Refused { code: 3 },
        "{}",
        s.text(&p[1])
    );
    let third = s.writes(&p[2]);
    assert_eq!(b.total(), third);
    b.cancel();
    s.until_done(&rx, 3);
    assert_eq!(s.done[&p[0]], 0);
    assert_eq!(s.done[&p[1]], 3);
    assert_eq!(s.done[&p[2]], EXIT_NOT_CONFIRMED, "{}", s.text(&p[2]));
}

#[test]
fn one_radio_cut_the_other_finishes() {
    let d = scratch("cut");
    let data = d.join("data");
    let db = db_in(&data, 2000);
    let p = ports(&["sim:uid=1", "sim:uid=2"]);
    let opener = Opener::SimCutAfter {
        radios: SimRadios::default(),
        port: p[1].clone(),
        writes: 3,
    };
    let (tx, rx) = mpsc::channel();
    let mut b = Batch::start(p.clone(), db, opener, env(&data), tx);
    let mut s = Seen::default();
    s.until_checked(&rx, 2);
    b.confirm(&format!("write {}", b.total())).unwrap();
    s.until_done(&rx, 2);
    assert_eq!(s.done[&p[0]], 0, "{}", s.text(&p[0]));
    assert_eq!(s.done[&p[1]], 6, "{}", s.text(&p[1]));
    let text = s.text(&p[1]);
    let named = !s.stopped(&p[1]).is_empty()
        || [NO_DATABASE_NOW, NONE_OR_NEW, OLD_OR_NONE, OLD_DATABASE]
            .iter()
            .any(|h| text.contains(h));
    assert!(named, "radio 2 says what it holds: {text}");
    // and tells it as an event, one of the engine's own words, beside its lines
    let failed = s.failed(&p[1]);
    assert_eq!(failed.len(), 1, "{:?}", s.events[&p[1]]);
    let all = [
        NO_DATABASE_NOW,
        NONE_OR_NEW,
        OLD_OR_NONE,
        OLD_OR_NONE_FAST,
        OLD_DATABASE,
    ];
    assert!(all.contains(&failed[0]), "{}", failed[0]);
    assert!(
        text.contains(failed[0]),
        "the event's words are the line's: {text}"
    );
    assert!(s.failed(&p[0]).is_empty());
}

/// Every backup under `dir`.
fn backups(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                todo.push(p);
            } else if p.to_string_lossy().contains("iddb-before-write") {
                found.push(p);
            }
        }
    }
    found
}

/// A stop while the radios are checked ends each check at its next read chunk, not after the radio's whole read:
/// each radio says nothing was sent, no backup is made, and the batch can't be confirmed.
#[test]
fn stop_during_the_check_sends_nothing() {
    let d = scratch("stopcheck");
    let data = d.join("data");
    let db = db_in(&data, 100_000);
    let p = ports(&["sim:uid=1", "sim:uid=2"]);
    let (tx, rx) = mpsc::channel();
    let mut b = Batch::start(
        p.clone(),
        db,
        Opener::Sim(SimRadios::default()),
        env(&data),
        tx,
    );
    b.stop();
    let mut s = Seen::default();
    s.until_done(&rx, 2);
    for port in &p {
        assert_eq!(s.done[port], EXIT_REFUSED, "{port}: {}", s.text(port));
        assert_eq!(
            s.stopped(port),
            [NOTHING_SENT],
            "{port}: {:?}",
            s.events[port]
        );
        assert!(s.text(port).contains(NOTHING_SENT), "{}", s.text(port));
    }
    assert!(b.confirm("write 0").is_err());
    assert_eq!(backups(&data), Vec::<PathBuf>::new());
}

#[test]
fn stop_stops_every_radio() {
    let d = scratch("stop");
    let data = d.join("data");
    let db = db_in(&data, 4000);
    let p = ports(&["sim:uid=1", "sim:uid=2"]);
    let (tx, rx) = mpsc::channel();
    let mut b = Batch::start(
        p.clone(),
        db,
        Opener::Sim(SimRadios::default()),
        env(&data),
        tx,
    );
    let mut s = Seen::default();
    s.until_checked(&rx, 2);
    b.confirm(&format!("write {}", b.total())).unwrap();
    let paged = |s: &Seen, port: &str| {
        s.events
            .get(port)
            .is_some_and(|e| e.iter().any(|x| matches!(x, IddbEvent::Pages { .. })))
    };
    s.until(&rx, |s| paged(s, &p[0]) && paged(s, &p[1]));
    b.stop();
    s.until_done(&rx, 2);
    for port in &p {
        assert_eq!(s.done[port], 6, "{port}: {}", s.text(port));
        assert_eq!(s.stopped(port).len(), 1, "{port}: {:?}", s.events[port]);
    }
}
