//! End-to-end DMR ID database scenarios on the sim: the dress rehearsal for the real-radio rungs (plan Task 6, R1-R4).
//! The whole commands (`run_build_with`, `run_iddb_write_with`, `run_lookup_with`, `run_show_with`, `run_info_with`:
//! the code the binary runs) over the firmware-faithful simulated radio, one radio carrying its state from command to
//! command as one cable would ([`Shared`]).
//!
//! Synthetic users only (never RadioID data): made-up callsigns, a few accented and non-Latin names and towns.
//!
//! Each scenario asserts what only its intended outcome could cause: exact `X 1` sequences (so a plan that wrote more
//! or fewer pages fails), exact lookup lines (so a mixed old/new database, a stale header cache or a wrong cleaning
//! fails), the radio's flash compared byte for byte outside the database pages, and, after each power cut, the radio's
//! own lookup matched against the state the command printed. The expected texts are written out by hand here, not
//! computed by the encoder's `clean`.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dm32_codeplug::image::EDITOR_REGIONS;
use dm32_proto::cps::CpsTiming;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::Timing;
use dm32_proto::transport::Transport;
use dm32_sim::{JournalStep, PowerCut, SimConfig, SimHandle};
use rf_tui::gates::iddb::{
    IddbEnv, IddbWriteRequest, NO_DATABASE_NOW, NONE_OR_NEW, OLD_OR_NONE, run_iddb_write_with,
};
use rf_tui::gates::{EXIT_REFUSED, EXIT_WRITE_FAILED, Simulated, WriteEnv};
use rf_tui::iddb_cmd::{
    BuildOpts, LinkEnv, Source, run_build_with, run_lookup_with, run_show_with,
};
use rf_tui::safe_write::CommitOps;
use rf_tui::write::Pacing;

#[path = "common/sim_ports.rs"]
mod sim_ports;
use sim_ports::{NotSimPort, Shared};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const CORPUS_UPSTREAM: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");
/// Database page 0 (the header), physical: area 1's start, image 0x50000 (iddb-compact.md 2).
const P0: u32 = 0x75_0000;
/// The firmware's sector journal (two sectors): the one place outside the database pages a write changes.
const JOURNAL: std::ops::Range<u32> = 0x71_9000..0x71_B000;
/// "the radio's database as it was": what the write prints when its first commit was never taken.
const AS_IT_WAS: &str = "nothing was written: the radio's database is as it was";

/// Physical address of database page `p`, written out independently of the crate's `page_addr`: area 1 is 64 pages
/// from 0x750000, area 2 from 0x7D8000.
fn phys(p: usize) -> u32 {
    if p < 64 {
        0x75_0000 + p as u32 * 0x1000
    } else {
        0x7D_8000 + (p as u32 - 64) * 0x1000
    }
}

fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-iddb-e2e-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

// --- synthetic users ---

/// First names as written in the CSV, and as the radio must show them (hand-cleaned: Latin spellings of the letters
/// without a decomposition, accents dropped, anything else outside ` 0-9A-Za-z.` a space, spaces collapsed).
const FIRST: [(&str, &str); 10] = [
    ("Alice", "Alice"),
    ("Søren", "Soren"),
    ("José", "Jose"),
    ("Łukasz", "Lukasz"),
    ("Zoë", "Zoe"),
    ("Bob", "Bob"),
    ("", ""),
    ("Ærin", "AErin"),
    ("太郎", ""),
    ("Mary-Jo", "Mary Jo"),
];
/// Towns, likewise; one quoted with a comma inside (RFC 4180), one only spaces (dropped).
const CITY: [(&str, &str); 9] = [
    ("Springfield", "Springfield"),
    ("Zürich", "Zurich"),
    ("Kraków", "Krakow"),
    ("Saint-Étienne", "Saint Etienne"),
    ("Großstadt", "Grossstadt"),
    ("\"Washington, D.C.\"", "Washington D.C."),
    ("Þórshöfn", "Thorshofn"),
    ("Ōsaka", "Osaka"),
    ("   ", ""),
];

/// One CSV row and the text the radio must show for its ID.
#[derive(Clone)]
struct User {
    id: u32,
    call: String,
    first: &'static str,
    city: &'static str,
    want: String,
}

impl User {
    fn row(&self) -> String {
        let last = if self.id.is_multiple_of(2) {
            "Smith"
        } else {
            "\"Smith, Jr.\""
        };
        format!(
            "{},{},{},{last},{},State,Utopia\n",
            self.id, self.call, self.first, self.city
        )
    }
}

/// `n` users from `first_id`, `step` apart, cycling through [`FIRST`] and [`CITY`].
fn population(n: u32, first_id: u32, step: u32) -> Vec<User> {
    (0..n)
        .map(|i| {
            let (f, fw) = FIRST[(i % 10) as usize];
            let (c, cw) = CITY[(i % 9) as usize];
            let call = format!("Z{}{i}", (b'A' + (i % 26) as u8) as char);
            let want = [call.as_str(), fw, cw]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            User {
                id: first_id + i * step,
                call,
                first: f,
                city: c,
                want,
            }
        })
        .collect()
}

/// Rows the cleaning and `prepare` treat specially, with what the radio must show (`None`: not in the database).
fn specials() -> Vec<(String, u32, Option<&'static str>)> {
    vec![
        // cut to 48 characters
        (
            "5000001,ZLONG1,Bartholomew,X,Llanfairpwllgwyngyllgogerychwyrndrobwllllantysiliogogogoch,S,Utopia\n"
                .into(),
            5_000_001,
            Some("ZLONG1 Bartholomew Llanfairpwllgwyngyllgogerychw"),
        ),
        // cut at a space: the trailing space trimmed
        (
            "5000002,ZCUT1,Anne,X,Abcdefghijklmnopqrstuvwxyzabcdefghij Next,S,Utopia\n".into(),
            5_000_002,
            Some("ZCUT1 Anne Abcdefghijklmnopqrstuvwxyzabcdefghij"),
        ),
        // above 2^24 - 1: dropped, never cut to 24 bits
        (
            "16777300,ZBIG1,Hugh,X,Bigtown,S,Utopia\n".into(),
            16_777_300,
            None,
        ),
    ]
}

/// A RadioID-style `user.csv`: the users in a scrambled order, the special rows, then repeats of some IDs with other
/// text (the first row of an ID is kept).
fn csv_text(users: &[User], dups: &[usize]) -> String {
    let mut s = String::from("RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\n");
    let n = users.len();
    // 7919 is prime and no test population is a multiple of it: every row once
    for k in 0..n {
        s.push_str(&users[(k * 7919) % n].row());
    }
    for (row, _, _) in specials() {
        s.push_str(&row);
    }
    for &i in dups {
        s.push_str(&format!(
            "{},DUPE{i},Wrong,X,Elsewhere,S,Utopia\n",
            users[i].id
        ));
    }
    s
}

// --- the commands ---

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

fn done(code: i32, o: Vec<u8>, e: Vec<u8>) -> Done {
    Done {
        code,
        out: String::from_utf8(o).unwrap(),
        err: String::from_utf8(e).unwrap(),
    }
}

fn link() -> LinkEnv {
    LinkEnv {
        identify: Timing {
            reply: Duration::from_millis(300),
            stock_gap: Duration::from_millis(50),
        },
        link_timeout: Duration::from_millis(500),
    }
}

/// Short timeouts, no real waits, large reads; `stop` never.
fn env() -> IddbEnv<'static> {
    IddbEnv {
        write: WriteEnv {
            known_good: rf_tui::compat::embedded_list(),
            identify: link().identify,
            link_timeout: link().link_timeout,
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
        stop: Box::new(|| false),
        events: Box::new(|_| {}),
    }
}

/// Fresh backup paths in `d`.
fn backup(d: &Path) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    d.join(format!("backup-{n}.iddb"))
}

/// `iddb write --yes` on the sim.
fn wreq(file: &Path, d: &Path) -> IddbWriteRequest {
    IddbWriteRequest {
        file: file.to_path_buf(),
        backup: Some(backup(d)),
        dry_run: false,
        yes: true,
        allow_scripted: false,
        expect_plan: None,
        // these are the X path's tests: tests/fast_cmd.rs has the fast path's
        cps: true,
    }
}

fn write_on<T: Transport + Simulated>(t: T, r: &IddbWriteRequest) -> Done {
    write_on_list(t, r, rf_tui::compat::embedded_list())
}

/// [`write_on`] against a given known-good list.
fn write_on_list<T: Transport + Simulated>(
    t: T,
    r: &IddbWriteRequest,
    list: known_good::List,
) -> Done {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let mut env = env();
    env.write.known_good = list;
    let code = run_iddb_write_with(
        move |_| Ok(ReadOnlyGuard::new(t)),
        "sim",
        r,
        &mut env,
        &mut Cursor::new(Vec::new()),
        &mut o,
        &mut e,
    );
    done(code, o, e)
}

fn build_on<T: Transport>(t: T, csv: &Path, out: &Path) -> Done {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_build_with(
        move |_| Ok(ReadOnlyGuard::new(t)),
        Some("sim"),
        &BuildOpts {
            csv: csv.to_path_buf(),
            countries: None,
            out: out.to_path_buf(),
            openfw_end: None,
        },
        &link(),
        &mut o,
        &mut e,
    );
    done(code, o, e)
}

fn lookup_on<T: Transport>(t: T, ids: &[u32]) -> Done {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_lookup_with(
        move |_| Ok(ReadOnlyGuard::new(t)),
        "sim",
        ids,
        &link(),
        &mut o,
        &mut e,
    );
    done(code, o, e)
}

fn show_on<T: Transport>(t: T) -> Done {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_show_with(
        move |_| Ok(ReadOnlyGuard::new(t)),
        &Source::Port("sim".into()),
        0,
        &link(),
        &mut o,
        &mut e,
    );
    done(code, o, e)
}

fn quiet(_: &[u8], _: &SimHandle) {}

/// A typical operator's radio: the corpus codeplug, the firmware's answers.
fn radio() -> Shared {
    Shared::new(SimConfig::firmware_dm32().with_codeplug(CORPUS))
}

/// The same on the upstream RadioFoundry simulated radio, with the upstream corpus.
fn radio_upstream() -> Shared {
    Shared::new(SimConfig::upstream().with_codeplug(CORPUS_UPSTREAM))
}

// --- what reached the radio ---

/// The sectors (physical) of the `X 1` requests that reached the radio, in order.
fn x1_sectors(h: &SimHandle) -> Vec<u32> {
    h.written()
        .iter()
        .filter(|w| w.len() == 5 && w[0] == b'X' && w[1] == 1)
        .map(|w| u32::from_be_bytes([0, w[2], w[3], w[4]]) * 4096)
        .collect()
}

/// Requests that write or end a session (`X` of any kind, any `C`).
fn writes(h: &SimHandle) -> usize {
    h.written()
        .iter()
        .filter(|w| w.first() == Some(&b'X') || w.first() == Some(&b'C'))
        .count()
}

/// The plan hash a dry run prints.
fn hash_of(d: &Done) -> String {
    d.out
        .lines()
        .find_map(|l| l.strip_prefix("plan hash: "))
        .unwrap_or_else(|| panic!("no plan hash:\n{}", d.text()))
        .to_string()
}

/// `X 1` sectors a write of a database of `n` pages sends when `changed` pages differ: page 0 erased, the changed
/// pages in order, page 0.
fn order(changed: &[usize]) -> Vec<u32> {
    let mut v = vec![P0];
    v.extend(changed.iter().map(|&p| phys(p)));
    v.push(P0);
    v
}

/// The file's pages (other than page 0) the radio does not hold now: what a re-run must write and nothing else.
fn pages_left(h: &SimHandle, file: &[u8]) -> Vec<usize> {
    let flash = h.flash();
    (1..file.len() / 4096)
        .filter(|&p| {
            let a = phys(p) as usize;
            flash[a..a + 4096] != file[p * 4096..(p + 1) * 4096]
        })
        .collect()
}

/// Every byte of the flash outside the file's database pages and the journal is as it was.
fn assert_only_database_pages_changed(before: &[u8], after: &[u8], n_pages: usize, what: &str) {
    let in_db = |a: u32| (0..n_pages).any(|p| (phys(p)..phys(p) + 4096).contains(&a));
    let bad: Vec<u32> = before
        .iter()
        .zip(after)
        .enumerate()
        .filter(|(_, (x, y))| x != y)
        .map(|(i, _)| i as u32)
        .filter(|&a| !in_db(a) && !JOURNAL.contains(&a))
        .take(8)
        .collect();
    assert!(
        bad.is_empty(),
        "{what}: bytes outside the database pages changed: {bad:x?}"
    );
}

// --- what the radio's own lookup says ---

/// A database the radio may hold: none, or one whose IDs and texts are known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Holds {
    None,
    Old,
    New,
}

/// IDs spread over a population: the first, the last and some between.
fn probes(users: &[User]) -> Vec<&User> {
    let n = users.len();
    if n < 2 {
        return users.iter().collect();
    }
    [0, 1, n / 4, n / 2, 3 * n / 4, n - 2, n - 1]
        .into_iter()
        .map(|i| &users[i])
        .collect()
}

/// The radio's lookup (a fresh session over the same radio) shows exactly `holds`: its format and count, every probe of
/// that database found with its exact text, every probe of the other one not found. A mix (one database's header over
/// the other's pages, or a stale header) fails one of these lines.
fn assert_holds(
    radio: &Shared,
    holds: Holds,
    old: &[User],
    new: &[User],
    new_count: usize,
    what: &str,
) {
    let mut ids: Vec<u32> = probes(old).iter().map(|u| u.id).collect();
    ids.extend(probes(new).iter().map(|u| u.id));
    let got = lookup_on(radio.port(quiet), &ids);
    assert_eq!(got.code, 0, "{what}\n{}", got.text());
    let header = match holds {
        Holds::None => "database: no database".to_string(),
        Holds::Old => format!("database: format C, {} records", old.len()),
        Holds::New => format!("database: format C, {new_count} records"),
    };
    let lines: Vec<&str> = got.out.lines().collect();
    assert_eq!(
        lines.first(),
        Some(&header.as_str()),
        "{what}\n{}",
        got.text()
    );
    for (set, which) in [(old, Holds::Old), (new, Holds::New)] {
        for u in probes(set) {
            let want = if holds == which {
                format!("{}: {}", u.id, u.want)
            } else {
                format!("{}: not found", u.id)
            };
            assert!(
                lines.contains(&want.as_str()),
                "{what}: holds {holds:?}, want {want:?}\n{}",
                got.text()
            );
        }
    }
}

/// The old database on the radio before a write: format C, IDs disjoint from the new one's.
fn old_users() -> Vec<User> {
    population(1500, 2_000_001, 5)
}

/// The old database's pages, poked onto the radio as an earlier write would have left them.
fn put_old(radio: &Shared, old: &[User]) -> Vec<[u8; 4096]> {
    let recs: Vec<dm32_codeplug::iddb::Record> = old
        .iter()
        .map(|u| dm32_codeplug::iddb::Record {
            id: u.id,
            text: u.want.clone(),
        })
        .collect();
    let db = dm32_codeplug::iddb::encode_c(&recs).unwrap();
    for (p, page) in db.pages.iter().enumerate() {
        radio.h.poke(phys(p), page);
    }
    db.pages
}

/// `iddb build` over the radio's port (the fit checked against its `openfw_end`): the file's bytes.
fn build(
    radio: &Shared,
    d: &Path,
    users: &[User],
    dups: &[usize],
    name: &str,
) -> (PathBuf, Vec<u8>) {
    let csv = d.join(format!("{name}.csv"));
    std::fs::write(&csv, csv_text(users, dups)).unwrap();
    let out = d.join(format!("{name}.iddb"));
    let b = build_on(radio.port(quiet), &csv, &out);
    assert_eq!(b.code, 0, "{}", b.text());
    let bytes = std::fs::read(&out).unwrap();
    (out, bytes)
}

/// Records a built file holds: the users and the two special rows that are kept.
fn count_of(users: &[User]) -> usize {
    users.len() + 2
}

// --- 1. the whole flow: build, dry run, scripted write, lookups (R2-R4) ---

#[test]
fn full_flow_build_dry_run_scripted_write_lookups() {
    full_flow_on("full", radio());
}

#[test]
fn full_flow_build_dry_run_scripted_write_lookups_upstream() {
    full_flow_on("full-upstream", radio_upstream());
}

fn full_flow_on(name: &str, radio: Shared) {
    let d = scratch(name);
    // a few thousand users: the page writes are paced in real time (120 ms a frame), so area 2 is rehearsed by the
    // refresh below, not here
    let users = population(3_000, 3_100_001, 3);
    let dups = [5usize, 17, 2_999];
    let before = radio.h.flash();
    let image_before = radio.h.image();

    // build: the count (duplicates and the ID above 2^24 - 1 dropped), the pages, the fit on this radio
    let csv = d.join("user.csv");
    std::fs::write(&csv, csv_text(&users, &dups)).unwrap();
    let file = d.join("world.iddb");
    let b = build_on(radio.port(quiet), &csv, &file);
    assert_eq!(b.code, 0, "{}", b.text());
    let bytes = std::fs::read(&file).unwrap();
    let n = bytes.len() / 4096;
    assert!((6..64).contains(&n), "{n} pages");
    assert!(
        b.out.starts_with(&format!(
            "{} users; format C: {n} pages, {} bytes\n",
            count_of(&users),
            bytes.len()
        )),
        "{}",
        b.text()
    );
    assert!(
        b.out.contains(&format!(
            "fits a radio with openfw_end 0xF00000: {n} of 1896 pages"
        )),
        "{}",
        b.text()
    );
    assert_eq!(writes(&radio.h), 0, "build sends nothing that writes");

    // R2: the dry run (no --yes): the plan's pages, bytes and hash; nothing sent
    let mut dry = wreq(&file, &d);
    dry.yes = false;
    dry.dry_run = true;
    let dr = write_on(radio.port(quiet), &dry);
    assert_eq!(dr.code, 0, "{}", dr.text());
    assert!(
        dr.out.contains("the radio holds: no database"),
        "{}",
        dr.text()
    );
    assert!(
        dr.out.contains(&format!(
            "plan: {} page writes ({} changed of {}), {} bytes",
            n + 1,
            n - 1,
            n - 1,
            (n + 1) * 4096
        )),
        "{}",
        dr.text()
    );
    let hash = hash_of(&dr);
    assert_eq!(hash.len(), 64);
    assert!(
        dr.out.contains("dry run: nothing was sent"),
        "{}",
        dr.text()
    );
    assert_eq!(writes(&radio.h), 0, "{}", dr.text());

    // R3: the scripted write, as on a real port: RFTUI_ALLOW_SCRIPTED_WRITE=1 and --expect-plan
    let mut w = wreq(&file, &d);
    w.allow_scripted = true;
    w.expect_plan = Some(hash);
    let wr = write_on(NotSimPort(radio.port(quiet)), &w);
    assert_eq!(wr.code, 0, "{}", wr.text());
    let all: Vec<usize> = (1..n).collect();
    assert_eq!(
        x1_sectors(&radio.h),
        order(&all),
        "page 0 erased, every other page in order, page 0"
    );
    assert!(
        wr.out
            .contains(&format!("written and verified: {} page writes", n + 1)),
        "{}",
        wr.text()
    );
    assert!(
        wr.out.contains(&format!(
            "the radio looks up: format C, {} records",
            count_of(&users)
        )),
        "{}",
        wr.text()
    );
    assert!(
        wr.out.contains("3 IDs looked up on the radio as written"),
        "{}",
        wr.text()
    );

    // the radio holds the file's pages; the codeplug's regions and every other byte (but the journal) as they were
    let after = radio.h.flash();
    for p in 0..n {
        let a = phys(p) as usize;
        assert!(
            after[a..a + 4096] == bytes[p * 4096..(p + 1) * 4096],
            "page {p}"
        );
    }
    let image_after = radio.h.image();
    for &(s, e) in &EDITOR_REGIONS {
        assert!(
            image_before[s..e] == image_after[s..e],
            "codeplug region 0x{s:05X}..0x{e:05X} changed"
        );
    }
    assert_only_database_pages_changed(&before, &after, n, "full flow");

    // R4: lookups, each the exact cleaned text; the dropped and absent IDs not found
    let mut ids: Vec<u32> = Vec::new();
    let mut want: Vec<String> = Vec::new();
    for i in [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 9, 17, 1_499, 2_999] {
        ids.push(users[i].id);
        want.push(format!("{}: {}", users[i].id, users[i].want));
    }
    for (_, id, text) in specials() {
        ids.push(id);
        want.push(match text {
            Some(t) => format!("{id}: {t}"),
            None => format!("{id}: not found"),
        });
    }
    // between two users' IDs, and just past the last
    for id in [users[100].id + 1, users[2_999].id + 3] {
        ids.push(id);
        want.push(format!("{id}: not found"));
    }
    let l = lookup_on(radio.port(quiet), &ids);
    assert_eq!(l.code, 0, "{}", l.text());
    let mut lines = vec![format!("database: format C, {} records", count_of(&users))];
    lines.extend(want);
    assert_eq!(
        l.out.lines().collect::<Vec<_>>(),
        lines,
        "the lookups, in order"
    );
    // spot-check a few hand-cleaned texts beyond the generated ones' shape
    for s in [
        "3100001: ZA0 Alice Springfield",
        "3100004: ZB1 Soren Zurich",
        "3100007: ZC2 Jose Krakow",
        "3100010: ZD3 Lukasz Saint Etienne",
        "3100013: ZE4 Zoe Grossstadt",
        "3100016: ZF5 Bob Washington D.C.",
        "3100019: ZG6 Thorshofn",
        "3100022: ZH7 AErin Osaka",
        "3100025: ZI8",
        "3100028: ZJ9 Mary Jo Springfield",
    ] {
        assert!(l.out.lines().any(|x| x == s), "{s:?}\n{}", l.text());
    }

    // a dry run now finds nothing to write
    let again = write_on(radio.port(quiet), &wreq(&file, &d));
    assert_eq!(again.code, 0, "{}", again.text());
    assert!(
        again
            .out
            .contains("the radio already holds this database: nothing was sent"),
        "{}",
        again.text()
    );
    assert_eq!(x1_sectors(&radio.h).len(), n + 1, "nothing more sent");
}

// --- 2. power cuts: the radio shows what the command said, never a mix; a re-run converges ---

/// What the command's words allow the radio to hold after a reboot.
fn printed(d: &Done) -> Vec<Holds> {
    if d.code == 0 {
        vec![Holds::New]
    } else if d.err.contains(NONE_OR_NEW) {
        vec![Holds::None, Holds::New]
    } else if d.err.contains(NO_DATABASE_NOW) {
        vec![Holds::None]
    } else if d.err.contains(OLD_OR_NONE) {
        vec![Holds::Old, Holds::None]
    } else if d.err.contains(AS_IT_WAS) {
        vec![Holds::Old]
    } else {
        panic!(
            "the command did not say what the radio holds:\n{}",
            d.text()
        )
    }
}

/// The new database for the cut scenarios: a few thousand users, all of area 1's first pages.
fn cut_users() -> Vec<User> {
    population(3000, 3_100_001, 3)
}

/// One power cut. The journaled sectors of the write are: 1, page 0's erase; 2..=n, pages 1..n-1; n+1, page 0's
/// final write (the old database's page 0 differs from all 0xFF, so the erase is never an identical-sector skip).
struct Cut {
    step: JournalStep,
    nth: u32,
    /// What the radio holds after the reboot.
    want: Holds,
    /// `X 1` sends by the time the command gave up: every sector before the cut one, the cut one, and its retry (which
    /// the unpowered radio does not answer). Proves where the cut landed.
    x1: usize,
    /// The file's pages (other than page 0) the radio lacks after the reboot.
    left: usize,
    what: String,
}

/// The cut: the old database on the radio, the power dies at `c.step` of the `c.nth` journaled sector. The command
/// fails and says what the radio holds; the `X 1` count and the last sector prove where; after a reboot the radio's raw
/// pages and its own lookup show exactly `c.want`, whole; a re-run writes only the pages the radio still lacks (none
/// when it holds the new database) and converges; a third run sends nothing.
fn cut_case(c: &Cut) {
    let what = c.what.as_str();
    let d = scratch("cut");
    let radio = radio();
    let old = old_users();
    let old_pages = put_old(&radio, &old);
    let users = cut_users();
    let (file, bytes) = build(&radio, &d, &users, &[7], "new");
    let n = bytes.len() / 4096;
    assert!(old_pages.len() < n, "{what}");
    let before = radio.h.flash();
    radio.h.power_cut_at(Some(PowerCut {
        step: c.step,
        nth_sector: c.nth,
    }));
    let cut = write_on(radio.port(quiet), &wreq(&file, &d));
    assert_eq!(cut.code, EXIT_WRITE_FAILED, "{what}\n{}", cut.text());
    assert!(!radio.h.powered(), "{what}: the power cut happened");
    let x1 = x1_sectors(&radio.h);
    let cut_sector = if c.nth == 1 || c.nth as usize == n + 1 {
        P0
    } else {
        phys(c.nth as usize - 1)
    };
    assert_eq!(x1.len(), c.x1, "{what}: X 1 sends at the cut: {x1:x?}");
    assert_eq!(
        x1[x1.len() - 2..],
        [cut_sector, cut_sector],
        "{what}: the cut sector and its retry"
    );
    let said = printed(&cut);
    radio.h.power_cut_at(None);
    radio.h.boot();
    assert!(
        said.contains(&c.want),
        "{what}: the radio holds {:?}, the command said {said:?}\n{}",
        c.want,
        cut.text()
    );

    // the raw pages: wholly one state
    let flash = radio.h.flash();
    let page = |p: usize| &flash[phys(p) as usize..phys(p) as usize + 4096];
    let file_page = |p: usize| &bytes[p * 4096..(p + 1) * 4096];
    let was = |p: usize| &before[phys(p) as usize..phys(p) as usize + 4096];
    let left = pages_left(&radio.h, &bytes);
    assert_eq!(left.len(), c.left, "{what}: pages left {left:?}");
    match c.want {
        Holds::Old => {
            for (p, o) in old_pages.iter().enumerate() {
                assert!(page(p) == &o[..], "{what}: old page {p}");
            }
            for p in old_pages.len()..n {
                assert!(page(p) == was(p), "{what}: page {p} as it was");
            }
        }
        Holds::None => {
            assert!(page(0).iter().all(|&b| b == 0xFF), "{what}: page 0 erased");
            let done = n - 1 - c.left;
            for p in 1..n {
                let want = if p <= done { file_page(p) } else { was(p) };
                assert!(
                    page(p) == want,
                    "{what}: page {p} (the first {done} written)"
                );
            }
        }
        Holds::New => {
            for p in 0..n {
                assert!(page(p) == file_page(p), "{what}: new page {p}");
            }
        }
    }
    assert_holds(&radio, c.want, &old, &users, count_of(&users), what);
    assert_only_database_pages_changed(&before, &flash, n, what);

    // the re-run: page 0 erased, the pages still missing, page 0; nothing at all when the radio holds the new one
    let sent = x1_sectors(&radio.h).len();
    let re = write_on(radio.port(quiet), &wreq(&file, &d));
    assert_eq!(re.code, 0, "{what}\n{}", re.text());
    if c.want == Holds::New {
        assert_eq!(
            x1_sectors(&radio.h).len(),
            sent,
            "{what}: the re-run sent nothing"
        );
        assert!(
            re.out
                .contains("the radio already holds this database: nothing was sent"),
            "{what}\n{}",
            re.text()
        );
    } else {
        assert_eq!(
            x1_sectors(&radio.h)[sent..],
            order(&left)[..],
            "{what}: the re-run writes only the {} pages left",
            left.len()
        );
    }
    assert_holds(&radio, Holds::New, &old, &users, count_of(&users), what);
    let third = write_on(radio.port(quiet), &wreq(&file, &d));
    assert!(
        third
            .out
            .contains("the radio already holds this database: nothing was sent"),
        "{what}\n{}",
        third.text()
    );
}

/// The database pages of [`cut_users`]' file (built once to learn the count; every case builds its own).
fn cut_pages() -> usize {
    let d = scratch("cutn");
    let (_, bytes) = build(&radio(), &d, &cut_users(), &[7], "n");
    bytes.len() / 4096
}

fn run_cases(cases: Vec<Cut>) {
    std::thread::scope(|s| {
        let hs: Vec<_> = cases
            .iter()
            .map(|c| (c.what.clone(), s.spawn(move || cut_case(c))))
            .collect();
        let bad: Vec<String> = hs
            .into_iter()
            .filter_map(|(w, h)| h.join().err().map(|_| w))
            .collect();
        assert!(bad.is_empty(), "failed: {bad:?}");
    });
}

fn cut(step: JournalStep, nth: usize, want: Holds, x1: usize, left: usize, what: &str) -> Cut {
    Cut {
        step,
        nth: nth as u32,
        want,
        x1,
        left,
        what: format!("{what}, {step:?}"),
    }
}

#[test]
fn cut_write_leaves_no_database_then_rerun_converges() {
    let n = cut_pages();
    assert!(n >= 6, "{n} pages");
    let mut cases = Vec::new();
    // during page 0's erase (journaled sector 1): before the journal header is whole the old database stays; from
    // the target's erase on, the boot's replay finishes the erase: no database. No other page was sent either way
    for (k, step) in JournalStep::ALL.into_iter().enumerate() {
        let want = if k < 5 { Holds::Old } else { Holds::None };
        cases.push(cut(step, 1, want, 2, n - 1, "page 0's erase"));
    }
    use JournalStep::*;
    // right after the erase's read-back: page 1's write never starts
    cases.push(cut(
        EraseJ1,
        2,
        Holds::None,
        3,
        n - 1,
        "right after the erase",
    ));
    // page 1 half programmed: the replay finishes it
    cases.push(cut(
        ProgramTarget,
        2,
        Holds::None,
        3,
        n - 2,
        "page 1 mid-program",
    ));
    // mid pages: page n/2 half programmed (sector 1 + n/2), finished by the replay
    cases.push(cut(
        ProgramTarget,
        1 + n / 2,
        Holds::None,
        2 + n / 2,
        n - 1 - n / 2,
        "mid pages",
    ));
    // the last other page, its done byte not yet written: every other page on the radio
    cases.push(cut(
        ProgramDone,
        n,
        Holds::None,
        n + 1,
        0,
        "last other page",
    ));
    // page 0's final write before its journal header is whole: every other page written, page 0 still erased
    cases.push(cut(
        EraseJ1,
        n + 1,
        Holds::None,
        n + 2,
        0,
        "just before page 0's final write",
    ));
    cases.push(cut(
        ProgramHeader,
        n + 1,
        Holds::None,
        n + 2,
        0,
        "page 0's final write",
    ));
    run_cases(cases);
}

/// After page 0's final write reached the flash (its journal header whole, the target erased or programmed), before its
/// read-back: the boot's replay finishes it, so the radio holds the new database whole, and the command (whose `X 3`
/// went unanswered) says no database or the new one ([`NONE_OR_NEW`]); the re-run finds nothing to write.
#[test]
fn cut_after_page0_final_write_says_what_the_radio_holds() {
    let n = cut_pages();
    use JournalStep::*;
    run_cases(
        [EraseTarget, ProgramTarget, CompareTarget, ProgramDone]
            .into_iter()
            .map(|s| cut(s, n + 1, Holds::New, n + 2, 0, "page 0's final write"))
            .collect(),
    );
}

// --- 3. a refresh: about 1% of the users changed, across the boundary into area 2 ---

/// The radio holds last month's database (30,000 users, area 1 and on into area 2, put there as an earlier write would
/// have: a whole write of it costs minutes of real-time pacing). This month's build has 1% of them changed, 300
/// neighbouring IDs re-registered with new callsigns of the same length around the end of area 1, and two more far
/// apart: only the pages holding them differ, so the dry run plans page 0 and those (some in area 2, at 0x7D8000 on),
/// and the write converges. (Changes that alter a record's length, or new users, repack every page after them: the
/// plan is per page, so a refresh scattered over the whole list rewrites most of it.)
#[test]
fn refresh_writes_only_the_changed_pages() {
    let d = scratch("refresh");
    let radio = radio();
    let a_users = population(30_000, 3_100_001, 3);
    let (_, a_bytes) = build(&radio, &d, &a_users, &[], "a");
    let n = a_bytes.len() / 4096;
    assert!(n > 70, "{n} pages: on into area 2");
    for p in 0..n {
        radio.h.poke(phys(p), &a_bytes[p * 4096..(p + 1) * 4096]);
    }
    let before = radio.h.flash();

    let mut b_users = a_users.clone();
    let changed_users: Vec<usize> = (23_150..23_450).chain([100, 29_000]).collect();
    for &i in &changed_users {
        let u = &mut b_users[i];
        u.call = u.call.replacen('Z', "Y", 1);
        u.want = u.want.replacen('Z', "Y", 1);
    }
    let (b_file, b_bytes) = build(&radio, &d, &b_users, &[], "b");
    assert_eq!(b_bytes.len(), a_bytes.len(), "same size");
    // the pages that differ between the two files, found byte by byte here (not by the planner)
    let diff: Vec<usize> = (0..n)
        .filter(|&p| a_bytes[p * 4096..(p + 1) * 4096] != b_bytes[p * 4096..(p + 1) * 4096])
        .collect();
    assert!(!diff.contains(&0), "the header is the same: {diff:?}");
    assert!(
        (3..=6).contains(&diff.len()),
        "a few of {n} pages: {diff:?}"
    );
    assert!(
        diff.iter().any(|&p| (60..64).contains(&p)) && diff.iter().any(|&p| (64..70).contains(&p)),
        "the block straddles the end of area 1: {diff:?}"
    );

    // the dry run: page 0 twice and the changed pages, nothing sent
    let mut dry = wreq(&b_file, &d);
    dry.dry_run = true;
    let dr = write_on(radio.port(quiet), &dry);
    assert_eq!(dr.code, 0, "{}", dr.text());
    assert!(
        dr.out.contains(&format!(
            "plan: {} page writes ({} changed of {}), {} bytes",
            diff.len() + 2,
            diff.len(),
            n - 1,
            (diff.len() + 2) * 4096
        )),
        "{}",
        dr.text()
    );
    assert!(
        dr.out.contains("the radio holds: format C, 30002 records"),
        "{}",
        dr.text()
    );
    assert_eq!(writes(&radio.h), 0, "the dry run sent nothing");

    // the write: exactly those pages; then nothing but they (and the journal) changed on the flash
    let wr = write_on(radio.port(quiet), &wreq(&b_file, &d));
    assert_eq!(wr.code, 0, "{}", wr.text());
    let order_b = order(&diff);
    assert_eq!(x1_sectors(&radio.h), order_b);
    assert!(
        order_b.iter().any(|&a| a >= 0x7D_8000),
        "pages written in area 2: {order_b:x?}"
    );
    let after = radio.h.flash();
    for p in 0..n {
        let a = phys(p) as usize;
        assert!(
            after[a..a + 4096] == b_bytes[p * 4096..(p + 1) * 4096],
            "page {p}"
        );
    }
    let in_diff = |a: u32| diff.iter().any(|&p| (phys(p)..phys(p) + 4096).contains(&a));
    assert!(
        before
            .iter()
            .zip(&after)
            .enumerate()
            .all(|(i, (x, y))| x == y || in_diff(i as u32) || JOURNAL.contains(&(i as u32))),
        "only the planned pages changed"
    );

    // the lookups: the new callsigns, their neighbours unchanged
    let mut ids = Vec::new();
    let mut want = vec![format!(
        "database: format C, {} records",
        count_of(&b_users)
    )];
    for i in [
        100usize, 101, 23_149, 23_150, 23_300, 23_449, 23_450, 29_000,
    ] {
        ids.push(b_users[i].id);
        want.push(format!("{}: {}", b_users[i].id, b_users[i].want));
    }
    let l = lookup_on(radio.port(quiet), &ids);
    assert_eq!(l.out.lines().collect::<Vec<_>>(), want, "{}", l.text());
    assert!(l.out.contains(": YK23150 "), "{}", l.text());
    assert!(l.out.contains(": ZJ23149 "), "{}", l.text());
    let again = write_on(radio.port(quiet), &wreq(&b_file, &d));
    assert!(
        again.out.contains("the radio already holds this database"),
        "{}",
        again.text()
    );
}

// --- 4. the radio restarts mid-write ---

/// A port that restarts the radio just before it sees the `X 3` (commit) of page 2, at most `times` times: the radio's
/// CPS session and its pending sector are gone, its header cache cleared, uptime from 0 (no TX fence is involved: the
/// database write never keys up).
fn restarting(radio: &Shared, times: u32) -> impl Transport + Simulated + use<> {
    let mut sector = 0u32;
    let mut left = times;
    radio.port(move |b: &[u8], h: &SimHandle| {
        if b.len() == 5 && b[0] == b'X' && b[1] == 1 {
            sector = u32::from_be_bytes([0, b[2], b[3], b[4]]) * 4096;
        }
        if b.first() == Some(&b'X') && b.get(1) == Some(&3) && sector == phys(2) && left > 0 {
            left -= 1;
            h.restart();
        }
    })
}

/// One restart before page 2's commit: the commit is refused (nothing pending), the write's one retry of that page
/// (a fresh `X 1`, its data, `X 3`) lands it, and the write finishes and verifies in the same run.
#[test]
fn a_restart_mid_write_is_absorbed_by_the_pages_retry() {
    let d = scratch("restart1");
    let radio = radio();
    let old = old_users();
    put_old(&radio, &old);
    let users = cut_users();
    let (file, bytes) = build(&radio, &d, &users, &[], "new");
    let n = bytes.len() / 4096;
    let done = write_on(restarting(&radio, 1), &wreq(&file, &d));
    assert_eq!(done.code, 0, "{}", done.text());
    let mut want = vec![P0, phys(1), phys(2), phys(2)];
    want.extend((3..n).map(phys));
    want.push(P0);
    assert_eq!(
        x1_sectors(&radio.h),
        want,
        "page 2 sent twice, nothing else"
    );
    assert!(
        done.out.contains(&format!(
            "the radio looks up: format C, {} records",
            count_of(&users)
        )),
        "{}",
        done.text()
    );
    assert_holds(
        &radio,
        Holds::New,
        &old,
        &users,
        count_of(&users),
        "one restart",
    );
}

/// The radio restarts at page 2's commit and again at its retry's: the write stops, says the radio has no database
/// (page 0 erased, page 1 written), and the radio's lookup agrees with no reboot needed (the C 5 after the erase, and
/// the restarts, cleared its header cache); a re-run writes pages 2 on and converges.
#[test]
fn repeated_restarts_stop_the_write_clearly_and_a_rerun_converges() {
    let d = scratch("restart2");
    let radio = radio();
    let old = old_users();
    put_old(&radio, &old);
    let users = cut_users();
    let (file, bytes) = build(&radio, &d, &users, &[], "new");
    let n = bytes.len() / 4096;
    let done = write_on(restarting(&radio, 2), &wreq(&file, &d));
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(done.err.contains(NO_DATABASE_NOW), "{}", done.text());
    assert_eq!(
        x1_sectors(&radio.h),
        vec![P0, phys(1), phys(2), phys(2)],
        "stopped at page 2's retry"
    );
    assert_eq!(
        radio
            .h
            .written()
            .iter()
            .filter(|w| w.starts_with(&[0x43, 0x05]))
            .count(),
        1,
        "only the C 5 after page 0's erase, no closing one"
    );
    assert_holds(
        &radio,
        Holds::None,
        &old,
        &users,
        count_of(&users),
        "two restarts",
    );
    let left = pages_left(&radio.h, &bytes);
    assert_eq!(left, (2..n).collect::<Vec<_>>(), "page 1 is on the radio");
    let sent = x1_sectors(&radio.h).len();
    let re = write_on(radio.port(quiet), &wreq(&file, &d));
    assert_eq!(re.code, 0, "{}", re.text());
    assert_eq!(x1_sectors(&radio.h)[sent..], order(&left)[..]);
    assert_holds(
        &radio,
        Holds::New,
        &old,
        &users,
        count_of(&users),
        "restart re-run",
    );
}

// --- 5. too big for the radio's room ---

/// A radio whose `openfw_end` leaves room for area 1 and one page of area 2 (65 pages): `build` over its port and
/// `write` of a file built offline both refuse, with the same number of users that would fit, and nothing reaches the
/// radio: no write, no session end, not even the fresh read of the database pages.
#[test]
fn too_big_for_a_lowered_openfw_end_is_refused_before_anything_is_sent() {
    too_big_on("big", SimConfig::firmware_dm32().with_codeplug(CORPUS));
}

#[test]
fn too_big_for_a_lowered_openfw_end_is_refused_before_anything_is_sent_upstream() {
    too_big_on(
        "big-upstream",
        SimConfig::upstream().with_codeplug(CORPUS_UPSTREAM),
    );
}

fn too_big_on(name: &str, cfg: SimConfig) {
    let d = scratch(name);
    let radio = Shared::new({
        let mut c = cfg;
        c.flash_map.as_mut().unwrap().openfw_end = 0x7D_9000;
        c
    });
    let users = population(30_000, 3_100_001, 3);
    let csv = d.join("user.csv");
    std::fs::write(&csv, csv_text(&users, &[])).unwrap();

    let fit_in = |s: &str| -> usize {
        let w: Vec<&str> = s.split_whitespace().collect();
        w.windows(4)
            .find_map(|x| {
                (x[1..] == ["users", "(the", "lowest"])
                    .then(|| x[0].parse().ok())
                    .flatten()
            })
            .unwrap_or_else(|| panic!("no fit count in {s:?}"))
    };
    // build over the radio's port
    let out = d.join("world.iddb");
    let b = build_on(radio.port(quiet), &csv, &out);
    assert_eq!(b.code, EXIT_REFUSED, "{}", b.text());
    let fit_build = fit_in(&b.err);
    assert!(!out.exists(), "nothing written");

    // a file built without the radio, then written to it
    let offline = d.join("offline.iddb");
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_build_with(
        |_| -> Result<ReadOnlyGuard<sim_ports::NotSim>, _> { unreachable!("no port") },
        None,
        &BuildOpts {
            csv: csv.clone(),
            countries: None,
            out: offline.clone(),
            openfw_end: None,
        },
        &link(),
        &mut o,
        &mut e,
    );
    assert_eq!(code, 0, "{}", done(code, o, e).text());
    let mut r = wreq(&offline, &d);
    let bk = r.backup.clone().unwrap();
    r.yes = true;
    let w = write_on(radio.port(quiet), &r);
    assert_eq!(w.code, EXIT_REFUSED, "{}", w.text());
    assert_eq!(
        fit_in(&w.err),
        fit_build,
        "build and write agree\n{}",
        w.text()
    );
    assert!(!bk.exists(), "no backup: refused before the read");
    assert_eq!(writes(&radio.h), 0);
    let db_reads = radio
        .h
        .written()
        .iter()
        .filter(|w| {
            w.len() >= 8 && w[0] == b'R' && u32::from_be_bytes([w[2], w[3], w[4], w[5]]) >= P0
        })
        .count();
    assert_eq!(db_reads, 0, "the database pages were never read");

    // the count is real: that many of the lowest IDs fit the 65 pages, and it is most of what would
    assert!(fit_build > 20_000 && fit_build < 30_000, "{fit_build}");
    let recs: Vec<dm32_codeplug::iddb::Record> = users[..fit_build]
        .iter()
        .map(|u| dm32_codeplug::iddb::Record {
            id: u.id,
            text: u.want.clone(),
        })
        .collect();
    assert!(dm32_codeplug::iddb::encode_c(&recs).unwrap().size() <= 65 * 4096);
}

// --- 6. the rehearsal of R1 (read-only) and of a format N radio replaced ---

/// R1: `info` and `iddb show` on a radio with no database, and on one holding a format N database; nothing that writes
/// reaches either. Then (R3, R4) the format C write replaces the format N database and the lookups show it.
#[test]
fn r1_read_only_then_format_n_replaced() {
    r1_on("r1", radio);
}

#[test]
fn r1_read_only_then_format_n_replaced_upstream() {
    r1_on("r1-upstream", radio_upstream);
}

fn r1_on(name: &str, radio: fn() -> Shared) {
    let d = scratch(name);
    let info = |radio: &Shared| {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let p = radio.port(quiet);
        let code = rf_tui::cli::run_info_with(
            move |_| Ok(Box::new(p) as Box<dyn Transport>),
            "sim",
            false,
            &link().identify,
            link().link_timeout,
            &mut o,
            &mut e,
        );
        done(code, o, e)
    };
    // no database
    let none = radio();
    let i = info(&none);
    assert_eq!(i.code, 0, "{}", i.text());
    assert!(i.out.contains("storage: ours"), "{}", i.text());
    let s = show_on(none.port(quiet));
    assert_eq!(s.code, 0, "{}", s.text());
    assert_eq!(
        s.out,
        "the radio holds: no database\nopenfw_end 0xF00000: room for 1896 pages\n"
    );
    assert_eq!(writes(&none.h), 0);

    // format N (iddb-compact.md 3: `Id`, 'N', record size + 0x4A, count 3)
    let fmt_n = radio();
    let mut page = vec![0xFFu8; 4096];
    page[..12].copy_from_slice(&[b'I', b'd', b'N', 27 + 0x4A, b'0', b'0', b'1', 0, 3, 0, 0, 0]);
    fmt_n.h.poke(P0, &page);
    let s = show_on(fmt_n.port(quiet));
    assert_eq!(s.code, 0, "{}", s.text());
    assert_eq!(
        s.out,
        "the radio holds: format N, 3 records\nopenfw_end 0xF00000: room for 1896 pages\n"
    );
    assert_eq!(writes(&fmt_n.h), 0);

    // the write replaces it: the plan says what it holds now; after C 5 the lookup shows format C
    let users = population(500, 3_100_001, 3);
    let (file, _) = build(&fmt_n, &d, &users, &[], "c");
    let w = write_on(fmt_n.port(quiet), &wreq(&file, &d));
    assert_eq!(w.code, 0, "{}", w.text());
    assert!(
        w.out.contains("the radio holds: format N, 3 records"),
        "{}",
        w.text()
    );
    assert_holds(
        &fmt_n,
        Holds::New,
        &[],
        &users,
        count_of(&users),
        "format N replaced",
    );
}

// --- the radio's lookups while the write runs ---

/// What a DMR call heard during the write shows, sampled before each request reaches the radio: where in the write it
/// was (the requests so far), the reader's format and count, and the text of each probe ID.
struct Heard {
    at: usize,
    format: u8,
    count: u32,
    texts: Vec<Option<String>>,
}

/// The radio's reader caches the database header and reads it again only when a session that committed ends
/// (dmr_iddb.c:398-404, cps_openfw.c:98-106). The write's own lookup (gate 4) loads the old header into that cache;
/// without a session end after page 0's erase, every call heard during the write would be looked up with the old
/// header against pages being rewritten. So the write ends the session (`C 5`) once the erase reads back: from then on
/// until page 0's final write the radio has no database (format 0, no names), and the old database's names are never
/// served against the new pages.
#[test]
fn calls_heard_during_the_write_find_no_database_after_the_erase() {
    let d = scratch("heard");
    let radio = radio();
    let old = old_users();
    put_old(&radio, &old);
    let new = population(1_000, 3_100_001, 3);
    let (file, bytes) = build(&radio, &d, &new, &[], "new");
    let n = bytes.len() / 4096;
    let mut ids: Vec<u32> = probes(&old).iter().map(|u| u.id).collect();
    ids.extend(probes(&new).iter().map(|u| u.id));

    let heard = std::rc::Rc::new(std::cell::RefCell::new(Vec::<Heard>::new()));
    let log = std::rc::Rc::clone(&heard);
    let start = radio.h.written().len();
    let hook = move |_: &[u8], h: &SimHandle| {
        let (format, count, _) = h.heard(0);
        let texts = ids.iter().map(|&id| h.heard(id).2).collect();
        log.borrow_mut().push(Heard {
            at: h.written().len() - start,
            format,
            count,
            texts,
        });
    };
    let wr = write_on(radio.port(hook), &wreq(&file, &d));
    assert_eq!(wr.code, 0, "{}", wr.text());
    let all: Vec<usize> = (1..n).collect();
    assert_eq!(x1_sectors(&radio.h), order(&all));

    // the requests of this write, in order: page 0's erase (X 1 .. X 3), its read-back, then C 5 before any other page
    let sent: Vec<Vec<u8>> = radio.h.written()[start..].to_vec();
    let is_x1 = |w: &Vec<u8>| w.len() == 5 && w[0] == b'X' && w[1] == 1;
    let x1_at: Vec<usize> = (0..sent.len()).filter(|&i| is_x1(&sent[i])).collect();
    let c5_at: Vec<usize> = (0..sent.len())
        .filter(|&i| sent[i].starts_with(&[0x43, 0x05]))
        .collect();
    let last_x1 = *x1_at.last().unwrap();
    let heard = heard.borrow();
    let old_texts: Vec<Option<String>> =
        probes(&old).iter().map(|u| Some(u.want.clone())).collect();
    let none = vec![None; old_texts.len() + probes(&new).len()];
    // before the erase: the old database, whole
    let before = heard.iter().find(|s| s.at == x1_at[0]).unwrap();
    assert_eq!((before.format, before.count), (b'C', old.len() as u32));
    assert_eq!(before.texts[..old_texts.len()], old_texts[..]);
    // from the first page after the erase to page 0's final write: no database, no names (the new pages are being
    // written), at every request
    let during: Vec<&Heard> = heard
        .iter()
        .filter(|s| s.at >= x1_at[1] && s.at <= last_x1)
        .collect();
    assert!(during.len() > n, "{} samples", during.len());
    for s in &during {
        assert_eq!(
            (s.format, s.count, &s.texts),
            (0, 0, &none),
            "a call heard before request {} of the write",
            s.at
        );
    }
    assert_eq!(
        c5_at.len(),
        2,
        "C 5 after the erase and after page 0's final write"
    );
    assert!(
        x1_at[0] < c5_at[0] && c5_at[0] < x1_at[1],
        "the first C 5 is between page 0's erase and the first other page: X 1 at {x1_at:?}, C 5 at {c5_at:?}"
    );
    assert!(c5_at[1] > last_x1);

    // and so from that C 5 on, every request until the closing C 5 found no database
    assert!(
        heard
            .iter()
            .filter(|s| s.at > c5_at[0] && s.at <= c5_at[1])
            .all(|s| (s.format, s.count, &s.texts) == (0, 0, &none))
    );
    // between the erase's commit and that C 5 only page 0 is read back: no other page has changed yet
    assert!(
        sent[x1_at[0] + 1..c5_at[0]]
            .iter()
            .all(|w| w[0] != b'X' || w[1] != 1),
        "no page is prepared before the C 5"
    );
    // after the write: the new database
    assert_holds(
        &radio,
        Holds::New,
        &old,
        &new,
        count_of(&new),
        "after the write",
    );
}

// --- the default backup's place (spec §8.1) ---

/// `iddb write` with no `--backup` files its backup under the radio it read the chip UID of: `radios/<UID>/backups/`
/// of the data dir given, never a shared `backups/`.
#[test]
fn iddb_backup_in_radio_folder() {
    let d = scratch("radio-folder");
    let data = d.join("data");
    let radio = radio();
    let (file, _) = build(&radio, &d, &population(40, 3_100_001, 3), &[], "small");
    let mut r = wreq(&file, &d);
    r.backup = None;
    r.yes = false;
    r.dry_run = true;
    let mut env = env();
    env.write.data_dir = Some(data.clone());
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_iddb_write_with(
        move |_| Ok(ReadOnlyGuard::new(radio.port(quiet))),
        "sim",
        &r,
        &mut env,
        &mut Cursor::new(Vec::new()),
        &mut o,
        &mut e,
    );
    let dn = done(code, o, e);
    assert_eq!(dn.code, 0, "{}", dn.text());
    // SimConfig::firmware_dm32's chip UID (synthetic)
    let dir = data.join("radios/11111111-22222222-33333333/backups");
    let saved: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|err| panic!("{}: {err}: {}", dir.display(), dn.text()))
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(
        saved.len() == 1 && saved[0].starts_with("iddb-before-write-"),
        "{saved:?}"
    );
    assert!(!data.join("backups").exists() && !data.join("unsorted").exists());
}

/// The area's refusal twin: a list that does not admit the upstream build leaves the database write refused before
/// anything is sent or read, with the area named.
#[test]
fn iddb_write_refused_on_unlisted_build_upstream() {
    let d = scratch("unlisted-upstream");
    let radio = radio_upstream();
    let users = population(200, 3_100_001, 3);
    let (file, _) = build(&radio, &d, &users, &[], "c");
    let r = wreq(&file, &d);
    let bk = r.backup.clone().unwrap();
    let empty = known_good::List {
        epochs: Vec::new(),
        waivers: Vec::new(),
        ..rf_tui::compat::embedded_list()
    };
    let w = write_on_list(radio.port(quiet), &r, empty);
    assert_eq!(w.code, EXIT_REFUSED, "{}", w.text());
    assert!(
        w.err.contains("dd35ee19") && w.err.contains("known-good"),
        "{}",
        w.text()
    );
    assert_eq!(writes(&radio.h), 0, "nothing that writes was sent");
    assert!(!bk.exists(), "refused before the backup");
    assert_holds(&radio, Holds::None, &[], &users, 0, "refused");
}
