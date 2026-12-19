//! `rf-tui iddb build | show | lookup | write` against the firmware-faithful sim, through the library entries (the
//! code the binary runs, with the sim's radio as the port), and `build` through the binary. Synthetic users only:
//! never RadioID data.
//!
//! Every refusal is checked from the sim's own records: no `X` and no `C 5` reached it.

#[path = "common/bin.rs"]
mod isolated;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dm32_codeplug::iddb::{self, AREA1, AREA1_SIZE, AREA2, PAGE, Record};
use dm32_proto::cps::CpsTiming;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::iddb::iddb_lookup;
use dm32_proto::identify::Timing;
use dm32_proto::session::DebugLink;
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimHandle, SimRadio};
use rf_tui::gates::iddb::{
    EXIT_LOOKUP_MISMATCH, IddbEnv, IddbWriteRequest, NO_DATABASE_NOW, NONE_OR_NEW, OLD_OR_NONE,
    run_iddb_write_with,
};
use rf_tui::gates::{EXIT_REFUSED, EXIT_USAGE, EXIT_WRITE_FAILED, Simulated, WriteEnv};
use rf_tui::iddb_cmd::{LinkEnv, Source, run_lookup_with, run_show_with};
use rf_tui::safe_write::CommitOps;
use rf_tui::write::Pacing;

#[path = "common/sim_ports.rs"]
mod sim_ports;
use sim_ports::{DropC5, NotSim, NotSimPort, Shared};

const BASE: u32 = 0x70_0000;

fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-iddb-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Synthetic users (never RadioID data): IDs from `first`, a few repeated names and towns.
fn users(n: u32, first: u32) -> Vec<Record> {
    let names = ["Alice", "Bob", "Carol", "Dave", "Erin"];
    let towns = ["Springfield", "Shelbyville", "Ogdenville"];
    (0..n)
        .map(|i| Record {
            id: first + i * 7,
            text: format!(
                "ZZ{}T{} {} {}",
                i % 10,
                i,
                names[(i % 5) as usize],
                towns[(i % 3) as usize]
            ),
        })
        .collect()
}

/// A synthetic `user.csv`, RadioID's columns, `country` for every row.
fn csv(recs: &[Record], country: &str) -> String {
    let mut s = String::from("RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\n");
    for r in recs {
        let mut p = r.text.split(' ');
        let (c, f, t) = (p.next().unwrap(), p.next().unwrap(), p.next().unwrap());
        s.push_str(&format!("{},{c},{f},Lastname,{t},State,{country}\n", r.id));
    }
    s
}

/// The database file `iddb build` writes for `recs`: the pages, offset 0 first.
fn db_file(dir: &Path, recs: &[Record]) -> PathBuf {
    let db = iddb::encode_c(recs).unwrap();
    let p = dir.join("users.iddb");
    std::fs::write(&p, db.pages.concat()).unwrap();
    p
}

/// Image address of database page `p`.
fn page_addr(p: usize) -> u32 {
    let off = (p * PAGE) as u32;
    if off < AREA1_SIZE {
        AREA1 + off
    } else {
        AREA2 + off - AREA1_SIZE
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

/// The test environment: short timeouts, no real waits, large reads, `stop` after `stop_after` page writes.
fn env(stop_after: Option<usize>) -> IddbEnv<'static> {
    let mut n = 0usize;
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
        stop: Box::new(move || {
            n += 1;
            stop_after.is_some_and(|k| n > k)
        }),
        events: Box::new(|_| {}),
    }
}

fn req(file: &Path, backup: &Path) -> IddbWriteRequest {
    IddbWriteRequest {
        file: file.to_path_buf(),
        backup: Some(backup.to_path_buf()),
        dry_run: false,
        yes: true,
        allow_scripted: false,
        expect_plan: None,
        // these are the X path's tests: tests/fast_cmd.rs has the fast path's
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

fn write_on<T: Transport + Simulated>(t: T, r: &IddbWriteRequest, e: &mut IddbEnv<'_>) -> Done {
    let (mut o, mut er) = (Vec::new(), Vec::new());
    let mut confirm = Cursor::new(Vec::new());
    let code = run_iddb_write_with(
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

fn write(cfg: SimConfig, r: &IddbWriteRequest) -> (Done, SimHandle) {
    let radio = SimRadio::new(cfg);
    let h = radio.handle();
    (write_on(radio, r, &mut env(None)), h)
}

fn show<T: Transport>(t: T, src: &Source, samples: usize) -> Done {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_show_with(
        move |_| Ok(ReadOnlyGuard::new(t)),
        src,
        samples,
        &link(),
        &mut o,
        &mut e,
    );
    Done {
        code,
        out: String::from_utf8(o).unwrap(),
        err: String::from_utf8(e).unwrap(),
    }
}

fn lookup<T: Transport>(t: T, ids: &[u32]) -> Done {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_lookup_with(
        move |_| Ok(ReadOnlyGuard::new(t)),
        "sim",
        ids,
        &link(),
        &mut o,
        &mut e,
    );
    Done {
        code,
        out: String::from_utf8(o).unwrap(),
        err: String::from_utf8(e).unwrap(),
    }
}

/// The sectors (physical) of the `X 1` requests that reached the radio, in order.
fn x1_sectors(h: &SimHandle) -> Vec<u32> {
    h.written()
        .iter()
        .filter(|w| w.len() == 5 && w[0] == b'X' && w[1] == 1)
        .map(|w| u32::from_be_bytes([0, w[2], w[3], w[4]]) * 4096)
        .collect()
}

/// Write requests (`X` or `C 5`) that reached the radio.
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

/// The plan hash a dry run prints.
fn hash_of(d: &Done) -> String {
    d.out
        .lines()
        .find_map(|l| l.strip_prefix("plan hash: "))
        .unwrap_or_else(|| panic!("no plan hash:\n{}", d.text()))
        .to_string()
}

/// Whether a request is an IDDB debug frame.
fn is_iddb(w: &[u8]) -> bool {
    w.len() > 3 && w[..3] == [0xA5, 0x5A, 0x1F]
}

// --- build ---

#[test]
fn build_reports_counts_and_size() {
    let d = scratch("build");
    let mut recs = users(300, 3_100_001);
    recs.extend(users(200, 2_340_001));
    let input = d.join("user.csv");
    // NZ for the first 300, AU for the rest; one duplicate ID (the first row kept)
    let mut text = csv(&recs[..300], "Germany");
    text.push_str(&csv(&recs[300..], "Australia").replacen(
        "RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\n",
        "",
        1,
    ));
    text.push_str(&format!("{},DUP,Dup,X,Town,S,Germany\n", recs[0].id));
    std::fs::write(&input, text).unwrap();

    let out = d.join("world.iddb");
    let o = isolated::bin()
        .args(["iddb", "build", "--csv"])
        .arg(&input)
        .arg("--out")
        .arg(&out)
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success(),
        "{so}\n{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let want = iddb::encode_c(&recs).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!(
        bytes,
        want.pages.concat(),
        "the file is the database's pages, nothing else"
    );
    assert!(so.contains("500 users"), "{so}");
    assert!(
        so.contains(&format!(
            "{} pages, {} bytes",
            want.pages.len(),
            want.size()
        )),
        "{so}"
    );
    assert!(!so.contains("ZZ0T0"), "no user's text in the report: {so}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&out).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // never overwrites
    let again = isolated::bin()
        .args(["iddb", "build", "--csv"])
        .arg(&input)
        .arg("--out")
        .arg(&out)
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(3));

    // --countries: only those rows; --openfw-end: the fit
    let nz = d.join("nz.iddb");
    let o = isolated::bin()
        .args([
            "iddb",
            "build",
            "--countries",
            "germany",
            "--openfw-end",
            "0xF00000",
            "--csv",
        ])
        .arg(&input)
        .arg("--out")
        .arg(&nz)
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{so}");
    assert_eq!(
        std::fs::read(&nz).unwrap(),
        iddb::encode_c(&recs[..300]).unwrap().pages.concat()
    );
    assert!(so.contains("300 users"), "{so}");
    assert!(so.contains("fits"), "{so}");
    assert!(so.contains("of 1896 pages"), "{so}");

    // too big for the given openfw_end (area 1 and one page): refused with the count that fits, no file
    let many = d.join("many.csv");
    std::fs::write(&many, csv(&users(30_000, 1_000_001), "Utopia")).unwrap();
    let small = d.join("small.iddb");
    let o = isolated::bin()
        .args(["iddb", "build", "--openfw-end", "0x7D9000", "--csv"])
        .arg(&many)
        .arg("--out")
        .arg(&small)
        .output()
        .unwrap();
    let se = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(3), "{se}");
    assert!(se.contains("users (the lowest IDs) would fit"), "{se}");
    assert!(!small.exists() && !d.join("small.iddb.partial").exists());
}

// --- show and lookup ---

#[test]
fn show_reports_format_n_and_none() {
    let d = scratch("show");
    // no database
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    let done = show(radio, &Source::Port("sim".into()), 0);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.out.contains("no database"), "{}", done.text());
    assert_eq!(writes(&h), 0);

    // format N, three records (iddb-compact.md 3: `Id`, 'N', record size + 0x4A, count)
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    let mut page = vec![0xFFu8; PAGE];
    page[..12].copy_from_slice(&[b'I', b'd', b'N', 27 + 0x4A, b'0', b'0', b'1', 0, 3, 0, 0, 0]);
    h.poke(BASE + AREA1, &page);
    let done = show(radio, &Source::Port("sim".into()), 0);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.out.contains("format N, 3 records"), "{}", done.text());

    // a file: format, records, pages; samples only when asked
    let recs = users(50, 3_100_001);
    let f = db_file(&d, &recs);
    let done = show(
        SimRadio::new(SimConfig::firmware_dm32()),
        &Source::File(f.clone()),
        0,
    );
    assert_eq!(done.code, 0, "{}", done.text());
    let pages = iddb::encode_c(&recs).unwrap().pages.len();
    assert!(
        done.out
            .contains(&format!("format C, 50 records, {pages} pages")),
        "{}",
        done.text()
    );
    assert!(!done.out.contains("ZZ0T0"), "{}", done.text());
    let done = show(
        SimRadio::new(SimConfig::firmware_dm32()),
        &Source::File(f),
        2,
    );
    assert!(
        done.out.contains("3100001 ZZ0T0 Alice Springfield"),
        "{}",
        done.text()
    );
}

#[test]
fn lookup_answers_found_not_found_and_hazard_ids() {
    let recs = users(50, 3_100_001);
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    for (a, p) in iddb::place(&iddb::encode_c(&recs).unwrap(), 0xF0_0000).unwrap() {
        h.poke(BASE + a, &p);
    }
    let done = lookup(radio, &[3_100_008, 3_100_002, 0x0031_0158]);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.out.contains("format C, 50 records"), "{}", done.text());
    assert!(
        done.out.contains("3100008: ZZ1T1 Bob Shelbyville"),
        "{}",
        done.text()
    );
    assert!(done.out.contains("3100002: not found"), "{}", done.text());
    assert!(
        done.out.contains("3211608: can't be asked"),
        "{}",
        done.text()
    );
    assert_eq!(writes(&h), 0);
}

// --- write: refusals ---

#[test]
fn too_big_refused_nothing_sent() {
    let d = scratch("big");
    let recs = users(30_000, 1_000_001);
    let f = db_file(&d, &recs);
    let pages = std::fs::read(&f).unwrap().len() / PAGE;
    assert!(
        pages > 65,
        "{pages} pages: the test needs more than the room"
    );
    let mut cfg = SimConfig::firmware_dm32();
    cfg.flash_map.as_mut().unwrap().openfw_end = 0x7D_9000; // room: area 1 and one page
    let backup = d.join("backup.iddb");
    let (done, h) = write(cfg, &req(&f, &backup));
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err.contains("users (the lowest IDs) would fit"),
        "{}",
        done.text()
    );
    let fit: usize = done
        .err
        .split_whitespace()
        .zip(done.err.split_whitespace().skip(1))
        .find_map(|(n, w)| (w == "users").then(|| n.parse().ok()).flatten())
        .unwrap_or_else(|| panic!("{}", done.text()));
    assert!(fit > 0 && fit < 30_000);
    assert!(iddb::encode_c(&recs[..fit]).unwrap().size() <= 65 * PAGE);
    assert_nothing_sent(&done, &h);
    assert!(!backup.exists());
}

#[test]
fn openfw_end_comes_from_info_and_bad_info_refuses() {
    let d = scratch("info");
    let f = db_file(&d, &users(50, 3_100_001));
    // no CODEPLUG INFO (a build without the fast protocol: status 4)
    let mut cfg = SimConfig::firmware_dm32();
    cfg.cps_fast = false;
    let (done, h) = write(cfg, &req(&f, &d.join("b1")));
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(done.err.contains("CODEPLUG INFO"), "{}", done.text());
    assert_nothing_sent(&done, &h);
    // past the native codeplug, and not on a page boundary
    for end in [0xF0_1000u32, 0xEF_F800] {
        let mut cfg = SimConfig::firmware_dm32();
        cfg.flash_map.as_mut().unwrap().openfw_end = end;
        let (done, h) = write(cfg, &req(&f, &d.join(format!("b{end:x}"))));
        assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
        assert!(
            done.err.contains(&format!("0x{end:06X}")),
            "{}",
            done.text()
        );
        assert_nothing_sent(&done, &h);
    }
    // openfw_flash elsewhere than 0x20000 past the codeplug: the areas (flash_base() + 0x30000 / + 0xB8000) are not
    // where the guard puts them
    let mut cfg = SimConfig::firmware_dm32();
    cfg.flash_map.as_mut().unwrap().openfw_flash = 0x73_0000;
    let (done, h) = write(cfg, &req(&f, &d.join("b-flash")));
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(done.err.contains("openfw_flash"), "{}", done.text());
    assert_nothing_sent(&done, &h);
    // the INFO request is the one CODEPLUG frame sent: op 0
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    let mut r = req(&f, &d.join("b-dry"));
    r.dry_run = true;
    let done = write_on(radio, &r, &mut env(None));
    assert_eq!(done.code, 0, "{}", done.text());
    let cp: Vec<Vec<u8>> = h
        .written()
        .into_iter()
        .filter(|w| w.len() > 3 && w[..3] == [0xA5, 0x5A, 0x1C])
        .collect();
    assert_eq!(cp.len(), 1);
    assert_eq!(&cp[0][4..7], &[1, 0, 0], "payload [0]");
    assert!(done.out.contains("openfw_end 0xF00000"), "{}", done.text());
}

#[test]
fn unframable_page_is_named_and_refused() {
    let d = scratch("hazard");
    let db = iddb::encode_c(&users(3_000, 3_100_001)).unwrap();
    assert!(db.pages.len() > 5);
    let mut pages = db.pages.clone();
    // page 5 is image 0x55000 (physical 0x755000): a hazard pair `58 01` at bytes 0x800..0x802 forces a frame to
    // start at physical 0x755801, whose address bytes `58 01` are a hazard themselves
    pages[5][0x800] = 0x58;
    pages[5][0x801] = 0x01;
    let f = d.join("bad.iddb");
    std::fs::write(&f, pages.concat()).unwrap();
    let mut r = req(&f, &d.join("backup"));
    r.dry_run = true;
    let (done, h) = write(SimConfig::firmware_dm32(), &r);
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(done.err.contains("page 5 "), "{}", done.text());
    assert_nothing_sent(&done, &h);
}

#[test]
fn scripted_write_needs_hash_and_env() {
    let d = scratch("yes");
    let f = db_file(&d, &users(50, 3_100_001));
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    let done = write_on(NotSim(radio), &req(&f, &d.join("b0")), &mut env(None));
    assert_eq!(done.code, EXIT_USAGE, "{}", done.text());
    assert!(
        done.err.contains("RFTUI_ALLOW_SCRIPTED_WRITE=1"),
        "{}",
        done.text()
    );
    assert!(h.written().is_empty());
    // the variable alone is not enough
    let mut r = req(&f, &d.join("b1"));
    r.allow_scripted = true;
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    let done = write_on(NotSim(radio), &r, &mut env(None));
    assert_eq!(done.code, EXIT_USAGE, "{}", done.text());
    assert!(h.written().is_empty());

    // a dry run's hash: another hash is refused, nothing sent; that one writes
    let shared = Shared::new(SimConfig::firmware_dm32());
    let mut dry = req(&f, &d.join("b2"));
    dry.dry_run = true;
    dry.yes = false;
    let done = write_on(shared.port(|_, _| {}), &dry, &mut env(None));
    assert_eq!(done.code, 0, "{}", done.text());
    let hash = hash_of(&done);
    r.backup = Some(d.join("b3"));
    r.expect_plan = Some("0".repeat(64));
    let done = write_on(NotSimPort(shared.port(|_, _| {})), &r, &mut env(None));
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err.contains(&format!("the plan's hash is {hash}")),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &shared.h);
    r.backup = Some(d.join("b4"));
    r.expect_plan = Some(hash);
    let done = write_on(NotSimPort(shared.port(|_, _| {})), &r, &mut env(None));
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(shared.h.x_requests() > 0);
}

// --- write: the plan, the backup, the order ---

#[test]
fn dry_run_plan_and_hash() {
    let d = scratch("dry");
    let recs = users(200, 3_100_001);
    let f = db_file(&d, &recs);
    let n = std::fs::read(&f).unwrap().len() / PAGE;
    let shared = Shared::new(SimConfig::firmware_dm32());
    let mut r = req(&f, &d.join("b0"));
    r.dry_run = true;
    let first = write_on(shared.port(|_, _| {}), &r, &mut env(None));
    assert_eq!(first.code, 0, "{}", first.text());
    assert_nothing_sent(&first, &shared.h);
    // the radio's database now, the new one, every page and the order
    assert!(
        first.out.contains("the radio holds: no database"),
        "{}",
        first.text()
    );
    assert!(
        first.out.contains("format C, 200 records"),
        "{}",
        first.text()
    );
    assert!(
        first.out.contains(&format!("{} page writes", n + 1)),
        "page 0 twice and every other page: {}",
        first.text()
    );
    assert!(
        first.out.contains("page 0 erased first"),
        "{}",
        first.text()
    );
    assert!(
        first.out.contains("dry run: nothing was sent"),
        "{}",
        first.text()
    );
    // the same radio and file: the same hash; a backup each time
    r.backup = Some(d.join("b1"));
    let second = write_on(shared.port(|_, _| {}), &r, &mut env(None));
    assert_eq!(hash_of(&first), hash_of(&second));
    assert!(d.join("b0").exists() && d.join("b1").exists());
    // another file: another hash
    let g = d.join("other.iddb");
    std::fs::write(
        &g,
        iddb::encode_c(&users(201, 3_100_001))
            .unwrap()
            .pages
            .concat(),
    )
    .unwrap();
    let mut r2 = req(&g, &d.join("b2"));
    r2.dry_run = true;
    let third = write_on(shared.port(|_, _| {}), &r2, &mut env(None));
    assert_ne!(hash_of(&first), hash_of(&third));
}

#[test]
fn backup_covers_database_areas() {
    let d = scratch("backup");
    // a database reaching into area 2, so the backup covers area 1 whole and area 2 up to the planned end
    let recs = users(200, 3_100_001);
    let db = iddb::encode_c(&recs).unwrap();
    let mut pages = db.pages.clone();
    pages.resize(66, [0xA5; PAGE]); // 64 pages of area 1, two of area 2
    let f = d.join("big.iddb");
    std::fs::write(&f, pages.concat()).unwrap();
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    // something already there, so the backup is not just 0xFF
    let old: Vec<u8> = (0..0x50000u32).map(|i| (i * 7 % 251) as u8).collect();
    h.poke(BASE + AREA1, &old[..AREA1_SIZE as usize]);
    h.poke(BASE + AREA2, &old[AREA1_SIZE as usize..]);
    let before = h.flash();
    let backup = d.join("backup.iddb");
    let mut r = req(&f, &backup);
    r.dry_run = true;
    let done = write_on(radio, &r, &mut env(None));
    assert_eq!(done.code, 0, "{}", done.text());
    let b = std::fs::read(&backup).unwrap();
    let mut want = before[(BASE + AREA1) as usize..(BASE + AREA1 + AREA1_SIZE) as usize].to_vec();
    want.extend_from_slice(&before[(BASE + AREA2) as usize..(BASE + AREA2) as usize + 2 * PAGE]);
    assert_eq!(b.len(), 66 * PAGE);
    assert!(
        b == want,
        "the backup is area 1 and area 2 up to the planned end, as the radio held them"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    // never overwritten
    std::fs::write(d.join("taken"), b"keep me").unwrap();
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    let done = write_on(radio, &req(&f, &d.join("taken")), &mut env(None));
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(h.written().is_empty());
    assert_eq!(std::fs::read(d.join("taken")).unwrap(), b"keep me");
}

#[test]
fn write_order_page0_first_and_last() {
    let d = scratch("order");
    let recs = users(200, 3_100_001);
    let f = db_file(&d, &recs);
    let file = std::fs::read(&f).unwrap();
    let n = file.len() / PAGE;
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    // page 2 already holds what the file has: it is not written
    h.poke(BASE + page_addr(2), &file[2 * PAGE..3 * PAGE]);
    let before = h.flash();
    let backup = d.join("backup");
    let done = write_on(radio, &req(&f, &backup), &mut env(None));
    assert_eq!(done.code, 0, "{}", done.text());
    let p0 = BASE + AREA1;
    let mut want = vec![p0];
    want.extend((1..n).filter(|&p| p != 2).map(|p| BASE + page_addr(p)));
    want.push(p0);
    assert_eq!(x1_sectors(&h), want, "{}", done.text());
    // the first page-0 write erases it: every X 2 before the second X 1 carries 0xFF only
    let w = h.written();
    let first_x1 = w
        .iter()
        .position(|w| w.len() == 5 && w[0] == b'X' && w[1] == 1)
        .unwrap();
    let second_x1 = first_x1
        + 1
        + w[first_x1 + 1..]
            .iter()
            .position(|w| w.len() == 5 && w[0] == b'X' && w[1] == 1)
            .unwrap();
    let merges: Vec<&Vec<u8>> = w[first_x1..second_x1]
        .iter()
        .filter(|w| w.len() > 8 && w[0] == b'X' && w[1] == 2)
        .collect();
    assert!(!merges.is_empty());
    assert!(merges.iter().all(|m| m[8..].iter().all(|&b| b == 0xFF)));
    // the radio holds the file now
    let after = h.flash();
    for p in 0..n {
        let a = (BASE + page_addr(p)) as usize;
        assert_eq!(
            &after[a..a + PAGE],
            &file[p * PAGE..(p + 1) * PAGE],
            "page {p}"
        );
    }
    // nothing outside the database pages written but the firmware's own journal (two sectors at 0x719000)
    for (i, (a, b)) in before.iter().zip(&after).enumerate() {
        let i = i as u32;
        let in_db =
            (0..n).any(|p| (BASE + page_addr(p)..BASE + page_addr(p) + PAGE as u32).contains(&i));
        if !in_db && !(0x71_9000..0x71_B000).contains(&i) {
            assert_eq!(a, b, "byte 0x{i:06X} changed");
        }
    }
}

/// An iddb write whose radio refuses `n` `X 1`s in a row, armed just before the `at`th sector (1 = page 0's erase).
fn write_refusing(n: u32, at: usize) -> (Done, SimHandle, usize) {
    let d = scratch("x1refuse");
    let recs = users(40, 3_100_001);
    let f = db_file(&d, &recs);
    let pages = std::fs::read(&f).unwrap().len() / PAGE;
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    let mut e = env(None);
    let hh = h.clone();
    let mut calls = 0usize;
    e.stop = Box::new(move || {
        calls += 1;
        if calls == at {
            hh.configure(|c| c.faults.refuse_next_x1 = n);
        }
        false
    });
    let done = write_on(radio, &req(&f, &d.join("backup")), &mut e);
    (done, h, pages)
}

/// One or two refused `X 1`s, at page 0's erase or in the middle of the pages (as at page 41 on the real radio): the
/// write retries, notes it, and converges.
#[test]
fn a_refused_x1_is_retried_in_an_iddb_write() {
    for at in [1usize, 5] {
        for k in [1u32, 2] {
            let (done, h, pages) = write_refusing(k, at);
            assert_eq!(done.code, 0, "at {at} k {k}: {}", done.text());
            // page 0 twice, every other page once, plus the refused attempts
            assert_eq!(
                x1_sectors(&h).len(),
                pages + 1 + k as usize,
                "at {at} k {k}"
            );
            assert_eq!(done.err.matches("retrying (").count(), k as usize);
            assert!(
                done.err
                    .contains("iddb write: the radio refused X 1 for sector 0x")
                    && done.err.contains("retrying (1/2)"),
                "{}",
                done.text()
            );
        }
    }
}

/// Three refusals in a row at page 0's erase: nothing was written, and no `X 2` went out. In the middle of the pages:
/// the existing "no database now" failure.
#[test]
fn three_refused_x1s_stop_an_iddb_write() {
    let (done, h, _) = write_refusing(3, 1);
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(
        done.err
            .contains("nothing was written: the radio's database is as it was"),
        "{}",
        done.text()
    );
    assert_eq!(x1_sectors(&h).len(), 3, "{}", done.text());
    assert!(
        h.written()
            .iter()
            .all(|w| !(w.first() == Some(&b'X') && w.get(1) == Some(&2))),
        "no X 2"
    );
    assert_eq!(done.err.matches("retrying (").count(), 2);

    let (done, _, _) = write_refusing(3, 5);
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(done.err.contains(NO_DATABASE_NOW), "{}", done.text());
    assert!(!done.err.contains("nothing was written"), "{}", done.text());
    assert_eq!(done.err.matches("retrying (").count(), 2);
}

#[test]
fn c5_before_the_verify_lookup_and_progress_lines() {
    let d = scratch("c5");
    let recs = users(200, 3_100_001);
    let f = db_file(&d, &recs);
    let n = std::fs::read(&f).unwrap().len() / PAGE;
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    let done = write_on(radio, &req(&f, &d.join("b")), &mut env(None));
    assert_eq!(done.code, 0, "{}", done.text());
    let w = h.written();
    let first_x = w.iter().position(|w| w.first() == Some(&b'X')).unwrap();
    let c5 = w
        .iter()
        .position(|w| w.starts_with(&[0x43, 0x05]))
        .expect("C 5 sent");
    // one lookup before the write: it caches the header, so a lookup after the write without C 5 sees the old one
    assert!(
        w[..first_x].iter().any(|w| is_iddb(w)),
        "a lookup before the write"
    );
    assert!(
        w[first_x..c5].iter().all(|w| !is_iddb(w)),
        "no lookup during the write"
    );
    assert!(
        w[c5..].iter().any(|w| is_iddb(w)),
        "the verify lookup after C 5"
    );
    assert!(
        done.out
            .contains("the radio looks up: format C, 200 records"),
        "{}",
        done.text()
    );
    // progress: pages done/total, elapsed, ETA
    let total = n + 1;
    assert!(
        done.err.contains(&format!("page writes 1/{total}"))
            && done.err.contains(&format!("{total}/{total}")),
        "{}",
        done.text()
    );
    assert!(
        done.err.contains("elapsed") && done.err.contains("left"),
        "{}",
        done.text()
    );
}

/// A radio that does not refresh its header after the write (as if C 5 had not been sent): the lookup check fails
/// rather than passing on the sim's kinder cache.
#[test]
fn a_lookup_that_does_not_show_the_database_is_reported() {
    let d = scratch("stale");
    let f = db_file(&d, &users(200, 3_100_001));
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    // the radio's header cache refreshes at a session end that committed; drop the C 5 on the way
    let done = write_on(DropC5(radio), &req(&f, &d.join("b")), &mut env(None));
    assert_eq!(done.code, EXIT_LOOKUP_MISMATCH, "{}", done.text());
    assert!(h.x_requests() > 0);
}

#[test]
fn ctrl_c_mid_write_leaves_no_database_and_a_rerun_converges() {
    let d = scratch("stop");
    let old = users(100, 2_000_001);
    let recs = users(200, 3_100_001);
    let f = db_file(&d, &recs);
    let shared = Shared::new(SimConfig::firmware_dm32());
    for (a, p) in iddb::place(&iddb::encode_c(&old).unwrap(), 0xF0_0000).unwrap() {
        shared.h.poke(BASE + a, &p);
    }
    // stop after the page-0 erase and one more page
    let done = write_on(
        shared.port(|_, _| {}),
        &req(&f, &d.join("b0")),
        &mut env(Some(2)),
    );
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(done.err.contains(NO_DATABASE_NOW), "{}", done.text());
    assert!(done.err.contains("Ctrl-C"), "{}", done.text());
    let flash = shared.h.flash();
    let p0 = (BASE + AREA1) as usize;
    assert!(
        flash[p0..p0 + PAGE].iter().all(|&b| b == 0xFF),
        "page 0 erased"
    );
    // the radio's session ends (10 s): it reads the header again and has no database
    shared.h.advance(11_000);
    let mut p = shared.port(|_, _| {});
    let l = iddb_lookup(&mut DebugLink::new(&mut p, Duration::from_millis(500)), 0).unwrap();
    assert_eq!((l.format, l.records), (0, 0), "no database");
    // a re-run converges
    let done = write_on(
        shared.port(|_, _| {}),
        &req(&f, &d.join("b1")),
        &mut env(None),
    );
    assert_eq!(done.code, 0, "{}", done.text());
    let done = write_on(
        shared.port(|_, _| {}),
        &req(&f, &d.join("b2")),
        &mut env(None),
    );
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.out.contains("the radio already holds this database"),
        "{}",
        done.text()
    );
}

/// The page-0 erase is read back before any other page is sent: an `X 2` cut to its header (acknowledged, nothing
/// merged) leaves page 0 with the old `Id` header, and the write stops there, every other page untouched.
#[test]
fn a_clipped_erase_stops_before_any_other_page() {
    let d = scratch("clip");
    let old = users(100, 2_000_001);
    let f = db_file(&d, &users(200, 3_100_001));
    let mut cfg = SimConfig::firmware_dm32();
    // the 2nd X is the erase's first X 2: the line stalls after its 8 header bytes, so the shim takes it with no data
    // and acknowledges it (cps_openfw.c: "clipped to what came"); the rest of the frame arrives as junk
    cfg.faults.stall_in_x = Some((2, 8));
    let radio = SimRadio::new(cfg);
    let h = radio.handle();
    for (a, p) in iddb::place(&iddb::encode_c(&old).unwrap(), 0xF0_0000).unwrap() {
        h.poke(BASE + a, &p);
    }
    let before = h.flash();
    let done = write_on(radio, &req(&f, &d.join("b")), &mut env(None));
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(done.err.contains("page 0's erase"), "{}", done.text());
    assert!(done.err.contains(OLD_OR_NONE), "{}", done.text());
    assert!(!done.err.contains(NO_DATABASE_NOW), "{}", done.text());
    assert_eq!(
        x1_sectors(&h),
        vec![BASE + AREA1],
        "only page 0 was prepared"
    );
    let after = h.flash();
    let p0 = (BASE + AREA1) as usize;
    assert_eq!(
        &after[p0..p0 + 2],
        b"Id",
        "the old header survived the cut frame"
    );
    for (i, (a, b)) in before.iter().zip(&after).enumerate() {
        let i = i as u32;
        if !(BASE + AREA1..BASE + AREA1 + PAGE as u32).contains(&i)
            && !(0x71_9000..0x71_B000).contains(&i)
        {
            assert_eq!(a, b, "byte 0x{i:06X} changed");
        }
    }
}

/// Ctrl-C during the read-back of the written pages, and during page 0's: each says what the radio holds.
#[test]
fn ctrl_c_during_the_read_backs_says_what_the_radio_holds() {
    let d = scratch("stoprb");
    let f = db_file(&d, &users(200, 3_100_001));
    let n = std::fs::read(&f).unwrap().len() / PAGE;
    // stop is asked: the erase (1), its read-back (2), each other page (n - 1), then before each page read back
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    let done = write_on(radio, &req(&f, &d.join("b0")), &mut env(Some(2 + (n - 1))));
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(
        done.err.contains("reading back the written pages"),
        "{}",
        done.text()
    );
    assert!(
        done.err
            .contains("the read-back stopped before page 1 (Ctrl-C)"),
        "{}",
        done.text()
    );
    assert!(done.err.contains(NO_DATABASE_NOW), "{}", done.text());
    let flash = h.flash();
    let p0 = (BASE + AREA1) as usize;
    assert!(flash[p0..p0 + PAGE].iter().all(|&b| b == 0xFF));
    let c5 = |h: &SimHandle| {
        h.written()
            .iter()
            .filter(|w| w.starts_with(&[0x43, 0x05]))
            .count()
    };
    assert_eq!(c5(&h), 1, "only the C 5 after page 0's erase");

    // after page 0's write, before its read-back
    let radio = SimRadio::new(SimConfig::firmware_dm32());
    let h = radio.handle();
    let done = write_on(
        radio,
        &req(&f, &d.join("b1")),
        &mut env(Some(2 + 2 * (n - 1) + 1)),
    );
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(
        done.err
            .contains("after page 0 was written, before it was read back"),
        "{}",
        done.text()
    );
    assert!(!done.err.contains(NO_DATABASE_NOW), "{}", done.text());
    assert_eq!(
        c5(&h),
        1,
        "no closing C 5: only the one after page 0's erase"
    );
    let file = std::fs::read(&f).unwrap();
    assert_eq!(
        &h.flash()[p0..p0 + PAGE],
        &file[..PAGE],
        "page 0 was written"
    );
}

/// Page 0's final write acknowledged, but its read-back differs (a byte changed under it here): every other page is
/// written and verified, so the radio has no database or the new one whole ([`NONE_OR_NEW`]), never "may have no
/// database" alone; no closing C 5.
#[test]
fn a_failed_page0_final_read_back_says_none_or_new() {
    let d = scratch("p0rb");
    let f = db_file(&d, &users(200, 3_100_001));
    let shared = Shared::new(SimConfig::firmware_dm32());
    let p0 = BASE + AREA1;
    let (mut p0_prepares, mut committed, mut poked) = (0, false, false);
    let port = shared.port(move |b: &[u8], h: &SimHandle| {
        if b.len() == 5 && b[0] == b'X' && b[1] == 1 {
            let s = u32::from_be_bytes([0, b[2], b[3], b[4]]) * 4096;
            p0_prepares += usize::from(s == p0);
        }
        if p0_prepares == 2 && b.starts_with(b"X\x03") {
            committed = true;
        }
        if committed && !poked && b.first() == Some(&b'R') {
            poked = true;
            h.poke(p0 + 100, &[0x5A]);
        }
    });
    let done = write_on(port, &req(&f, &d.join("b")), &mut env(None));
    assert_eq!(done.code, EXIT_WRITE_FAILED, "{}", done.text());
    assert!(done.err.contains(NONE_OR_NEW), "{}", done.text());
    assert!(
        !done.err.contains("may have no database"),
        "{}",
        done.text()
    );
    assert_eq!(
        shared
            .h
            .written()
            .iter()
            .filter(|w| w.starts_with(&[0x43, 0x05]))
            .count(),
        1,
        "only the C 5 after the erase"
    );
}

/// The computer is kept awake from the confirmation on (once, before the chip UID is read again and anything is
/// written), and not for a dry run, an unanswered prompt or a refusal.
#[test]
fn kept_awake_from_the_confirmation_on_only() {
    use std::cell::RefCell;
    use std::rc::Rc;
    let d = scratch("awake");
    let f = db_file(&d, &users(200, 3_100_001));
    // (X requests the radio had seen, "held" dropped yet) at each call
    let run = |r: IddbWriteRequest, typed: &str| {
        let radio = SimRadio::new(SimConfig::firmware_dm32());
        let h = radio.handle();
        let calls: Rc<RefCell<Vec<usize>>> = Rc::default();
        let dropped = Rc::new(std::cell::Cell::new(false));
        let mut e = env(None);
        let (c, hh, dd) = (Rc::clone(&calls), h.clone(), Rc::clone(&dropped));
        struct Held(Rc<std::cell::Cell<bool>>);
        impl Drop for Held {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        e.write.keep_awake = Box::new(move |err| {
            let _ = writeln!(err, "AWAKE");
            c.borrow_mut().push(hh.x_requests());
            Box::new(Held(Rc::clone(&dd)))
        });
        let (mut o, mut er) = (Vec::new(), Vec::new());
        let code = run_iddb_write_with(
            move |_| Ok(ReadOnlyGuard::new(radio)),
            "sim",
            &r,
            &mut e,
            &mut Cursor::new(typed.as_bytes().to_vec()),
            &mut o,
            &mut er,
        );
        let calls = calls.borrow().clone();
        (
            code,
            calls,
            dropped.get(),
            String::from_utf8(er).unwrap(),
            h,
        )
    };
    // --yes: once, before any X; released when the write returns
    let (code, calls, dropped, err, h) = run(req(&f, &d.join("b1")), "");
    assert_eq!(code, 0, "{err}");
    assert_eq!(calls, vec![0], "{err}");
    assert!(dropped);
    assert!(h.x_requests() > 0);
    let awake = err.find("AWAKE").unwrap();
    assert!(err[awake..].contains("iddb write: page writes 1/"), "{err}");
    // the typed confirmation: after the prompt's answer
    let mut r = req(&f, &d.join("b2"));
    r.yes = false;
    let n_writes = std::fs::read(&f).unwrap().len() / PAGE + 1;
    let (code, calls, _, err, _) = run(r.clone(), &format!("write {n_writes}\n"));
    assert_eq!(code, 0, "{err}");
    assert_eq!(calls, vec![0], "{err}");
    assert!(
        err.find("Type `write").unwrap() < err.find("AWAKE").unwrap(),
        "{err}"
    );
    // not for a dry run, no answer, a wrong answer
    let mut dry = req(&f, &d.join("b3"));
    dry.dry_run = true;
    for (r, typed) in [(dry, ""), (r.clone(), ""), (r, "write 1\n")] {
        let (_, calls, _, err, h) = run(r, typed);
        assert!(calls.is_empty(), "{err}");
        assert_eq!(h.x_requests(), 0);
    }
}

// --- R2: the radio's firmware family (spec 8.2, 8.8) ---

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");

/// The fork radio with an upstream-only switch added to its features: both families' tokens, so its family cannot be
/// told (spec 8.1 rule 4).
fn unknown_family() -> SimConfig {
    let mut c = SimConfig::firmware_dm32().with_codeplug(CORPUS);
    c.version_text = c.version_text.replace("features=", "features=BT_PTT,");
    c
}

#[test]
fn unknown_family_refuses_codeplug_and_iddb_writes() {
    use rf_tui::gates::{WriteRequest, WriteWhat, run_write_with};
    let d = scratch("unknown");
    // the database
    let f = db_file(&d, &users(50, 3_100_001));
    let backup = d.join("b-iddb");
    let (done, h) = write(unknown_family(), &req(&f, &backup));
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err
            .contains("cannot tell whether the radio's firmware"),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);
    assert!(!h.written().iter().any(|w| is_iddb(w)), "{}", done.text());
    assert!(!backup.exists());
    // the codeplug
    let cp = d.join("cp.bin");
    std::fs::write(&cp, CORPUS).unwrap();
    let backup = d.join("b-cp");
    let r = WriteRequest {
        what: WriteWhat::File(cp),
        keep_identity: false,
        backup: Some(backup.clone()),
        dry_run: false,
        yes: true,
        allow_scripted: false,
        expect_plan: None,
        replace_keys: true,
        cps: true,
        family: Some(dm32_codeplug::Family::Fork),
        accept_clear_transmit: true,
        clear_by_typing: false,
        accept_unknown_build: false,
    };
    let radio = SimRadio::new(unknown_family());
    let h = radio.handle();
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_write_with(
        move |_| Ok(ReadOnlyGuard::new(radio)),
        "sim",
        &r,
        &mut env(None).write,
        &mut Cursor::new(Vec::new()),
        &mut o,
        &mut e,
    );
    let done = Done {
        code,
        out: String::from_utf8(o).unwrap(),
        err: String::from_utf8(e).unwrap(),
    };
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err
            .contains("cannot tell whether the radio's firmware"),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);
    assert!(!backup.exists());
}

#[test]
fn iddb_write_allowed_on_upstream() {
    // spec 4.3: upstream's DM-32 storage claim is the fork's (no NAND range on boards/dm32), so a build known-good for
    // `iddb` (dd35ee19, the pinned build) takes the write with every gate the fork's has: a dry run reaches the plan
    let d = scratch("upstream");
    let f = db_file(&d, &users(50, 3_100_001));
    let mut r = req(&f, &d.join("b"));
    r.dry_run = true;
    r.yes = false;
    let (done, h) = write(SimConfig::upstream().with_codeplug(CORPUS), &r);
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        !done.err.contains("upstream RadioFoundry"),
        "{}",
        done.text()
    );
    assert!(done.out.contains("openfw_end 0xF00000"), "{}", done.text());
    assert_eq!(hash_of(&done).len(), 64, "{}", done.text());
    assert!(
        done.out.contains("dry run: nothing was sent"),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);

    // a build not known-good for `iddb` stays refused, with nothing sent: 7cdaf075 is known-good for codeplug only
    let mut cfg = SimConfig::upstream().with_codeplug(CORPUS);
    cfg.version_text = cfg.version_text.replace("git=dd35ee19", "git=7cdaf075");
    r.backup = Some(d.join("b2"));
    let (done, h) = write(cfg, &r);
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(
        done.err
            .contains("read-only for iddb: upstream build 7cdaf075"),
        "{}",
        done.text()
    );
    assert_nothing_sent(&done, &h);
}
