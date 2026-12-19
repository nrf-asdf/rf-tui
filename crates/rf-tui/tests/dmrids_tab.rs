//! The DMR IDs tab: every simulated radio plugged in (`sim:uid=1`, `sim:uid=2`) looked at read-only, the database
//! built from the newest list in a scratch data dir, written to both with one typed confirmation. Synthetic users
//! only: `Test User N`, `ZZ` callsigns, and IDs from [`FIRST_ID`], above every 7-digit user ID RadioID allocates (the
//! database takes IDs up to 16,777,215).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use dm32_proto::cps::CpsTiming;
use dm32_proto::identify::Timing;
use dm32_proto::ports::PortInfo;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rf_tui::app::{App, Tab, on_key};
use rf_tui::iddb_batch::{BatchTimings, Opener};
use rf_tui::releases::{Release, ReleaseSource};
use rf_tui::ui;

struct NoNet;

impl ReleaseSource for NoNet {
    fn family(&self) -> dm32_proto::version::RadioFamily {
        dm32_proto::version::RadioFamily::Fork
    }
    fn list(&self) -> Result<Vec<Release>, String> {
        Err("no network in tests".into())
    }
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        Err(format!("no network in tests: {url}"))
    }
}

/// How long a scan may take before the test fails, rather than hanging.
const SCAN: Duration = Duration::from_secs(10);
/// How long a write may take.
const WRITE: Duration = Duration::from_secs(60);

const HEADER: &str = "RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\n";
/// The first synthetic DMR ID: 8 digits, so no fixture ID is a person's (user IDs are 7 digits).
const FIRST_ID: u32 = 10_000_001;
/// What the simulated radios' chip UIDs are made of (`11111111-22222222-3333000N`): none of it may be shown whole.
const UID_PARTS: [&str; 4] = ["11111111", "22222222", "33330001", "33330002"];

/// Eight synthetic users: four in New Zealand, four in Australia.
fn fixture() -> String {
    let mut csv = String::from(HEADER);
    for i in 0..8u32 {
        let country = if i % 2 == 0 {
            "New Zealand"
        } else {
            "Australia"
        };
        let letter = char::from(b'A' + i as u8);
        csv.push_str(&format!(
            "{},ZZ1AA{letter},Test,User {i},Testtown,Teststate,{country}\n",
            FIRST_ID + i * 3
        ));
    }
    csv
}

/// `n` synthetic users: a database of several pages, whose write takes a while on the simulator.
fn big_fixture(n: u32) -> String {
    let mut csv = String::from(HEADER);
    for i in 0..n {
        csv.push_str(&format!(
            "{},ZZ{}T{i},Test,User {i},Testtown,Teststate,Nowhere\n",
            FIRST_ID + i * 7,
            i % 10
        ));
    }
    csv
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rf-tui-dmrids-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn sim_ports(ports: &[&str]) -> Vec<PortInfo> {
    ports
        .iter()
        .map(|p| PortInfo {
            path: p.to_string(),
            vid: None,
            pid: None,
            product: None,
            likely_cable: false,
        })
        .collect()
}

fn two_sim_radios() -> Vec<PortInfo> {
    sim_ports(&["sim:uid=1", "sim:uid=2"])
}

/// A fork radio; an upstream one (refused for `iddb` by a known-good list without upstream); and two cables whose
/// radios can't be opened (refused before their chip UID is read), told apart only by their ports.
fn refused_radios() -> Vec<PortInfo> {
    sim_ports(&[
        "sim:uid=1",
        "sim:uid=2,upstream",
        "sim:uid=3,nope",
        "sim:uid=4,nope",
    ])
}

fn timings() -> BatchTimings {
    let t = Duration::from_millis(500);
    BatchTimings {
        identify: Timing {
            reply: Duration::from_millis(300),
            stock_gap: Duration::from_millis(50),
        },
        link_timeout: t,
        read: CpsTiming {
            reply: t,
            retry_waits: [Duration::from_millis(5); 4],
        },
        reply_timeout: Duration::from_millis(300),
        read_chunk: 32768,
        pace: |_| {},
    }
}

/// A sim app whose cables are two simulated radios, its data dir holding `iddb/user-20261219.csv` = `csv`.
fn app_with(name: &str, csv: &str) -> App {
    let dir = scratch(name);
    std::fs::create_dir_all(dir.join("iddb")).unwrap();
    std::fs::write(dir.join("iddb/user-20261219.csv"), csv).unwrap();
    let mut app = App::new(true, Box::new(NoNet));
    app.port_source = two_sim_radios;
    app.data_dir = Some(dir);
    app.dmrids.timings = timings();
    app.dmrids.offline = true;
    app
}

fn press(app: &mut App, code: KeyCode) {
    on_key(app, KeyEvent::new(code, KeyModifiers::NONE), false);
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn screen(app: &App) -> String {
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| ui::render(app, f)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The app's tick until `done` holds on the screen, failing after `limit`.
fn wait(app: &mut App, limit: Duration, what: &str, done: impl Fn(&App, &str) -> bool) {
    let until = Instant::now() + limit;
    loop {
        app.drain_events();
        let s = screen(app);
        if done(app, &s) {
            return;
        }
        assert!(
            Instant::now() < until,
            "{what}: not seen\n{s}\nlog: {:?}",
            app.log
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The screen's row for the radio labelled `uid`.
fn row<'a>(s: &'a str, uid: &str) -> &'a str {
    s.lines()
        .find(|l| l.contains(uid) && (l.contains(" p ") || l.contains('-')))
        .unwrap_or_else(|| panic!("no row for {uid}\n{s}"))
}

/// The screen's row for the radio labelled `uid` and the line under it (where a long status goes on), read as one line:
/// the borders dropped and the spaces between words made one.
fn row_and_next(s: &str, uid: &str) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let i = lines
        .iter()
        .position(|l| l.contains(uid) && (l.contains(" p ") || l.contains('-')))
        .unwrap_or_else(|| panic!("no row for {uid}\n{s}"));
    let both = format!("{} {}", lines[i], lines.get(i + 1).unwrap_or(&""));
    both.replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every backup the runs made under `dir`.
fn backups(dir: &std::path::Path) -> Vec<PathBuf> {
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

fn both_rows(s: &str, want: &str) -> bool {
    ["...0001", "...0002"].iter().all(|u| {
        s.lines()
            .any(|l| l.contains(u) && l.contains(want) && !l.contains("Type"))
    })
}

/// Open the tab (Shift-Tab from the Radio tab) and wait for both radios' rows, the database and its fits.
fn open(app: &mut App) {
    assert_eq!(app.tab, Tab::Radio);
    press(app, KeyCode::BackTab);
    assert_eq!(app.tab, Tab::DmrIds);
    wait(app, SCAN, "both rows, the database and its fits", |_, s| {
        both_rows(s, "no database") && s.contains("users ·") && !s.contains("checking fit")
    });
}

#[test]
fn the_tab_finds_every_radio() {
    let mut app = app_with("finds", &fixture());
    open(&mut app);
    let s = screen(&app);
    assert!(s.contains("user-20261219.csv"), "{s}");
    assert!(s.contains("downloaded 2026-12-19"), "{s}");
    assert!(s.contains("countries all"), "{s}");
    assert!(s.contains("8 users"), "{s}");
    assert!(s.contains("fits every radio"), "{s}");
    for uid in ["...0001", "...0002"] {
        let r = row(&s, uid);
        assert!(r.contains("no database"), "{r}");
    }
    // the tab bar: DMR IDs between Codeplug and Radio
    let bar = s.lines().next().unwrap();
    let at = |t: &str| bar.find(t).unwrap_or_else(|| panic!("{t} not in {bar}"));
    assert!(at("Flasher") < at("Codeplug"));
    assert!(at("Codeplug") < at("DMR IDs"));
    assert!(at("DMR IDs") < at("Radio"));
    assert!(at("Radio") < at("Settings"));
    assert!(at("Settings") < at("About"));
    // the tab never picks a radio for the other tabs, and never shows a whole chip UID
    assert_eq!(app.port, None);
    assert!(s.contains("...0001") && s.contains("...0002"), "{s}");
    for part in UID_PARTS {
        assert!(!s.contains(part), "{part}\n{s}");
    }
}

#[test]
fn countries_from_settings_prefill() {
    let mut app = app_with("countries", &fixture());
    app.settings
        .set(rf_tui::settings::Key::Countries, "New Zealand")
        .unwrap();
    open(&mut app);
    let s = screen(&app);
    assert!(s.contains("countries New Zealand"), "{s}");
    assert!(s.contains("4 users"), "{s}");
    // the database was saved in the data dir, its name the countries' hash
    let dir = app.data_dir.clone().unwrap().join("iddb");
    let dbs: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .filter(|n| n.starts_with("db-") && n.ends_with(".bin"))
        .collect();
    assert_eq!(dbs.len(), 1, "{dbs:?}");
    assert!(!dbs[0].contains("-all"), "{dbs:?}");
    // `c` changes them for this run only: empty is all
    press(&mut app, KeyCode::Char('c'));
    for _ in 0.."New Zealand".len() {
        press(&mut app, KeyCode::Backspace);
    }
    press(&mut app, KeyCode::Enter);
    wait(&mut app, SCAN, "all users", |_, s| {
        s.contains("countries all") && s.contains("8 users")
    });
    assert_eq!(app.settings.countries, ["New Zealand"]);
}

#[test]
fn write_two_radios() {
    let mut app = app_with("write", &fixture());
    open(&mut app);
    press(&mut app, KeyCode::Char('w'));
    wait(&mut app, WRITE, "both ready and the prompt", |a, s| {
        both_rows(s, "ready:") && a.dmrids.prompt.is_some()
    });
    let total = app.dmrids.prompt.as_ref().unwrap().total;
    let s = screen(&app);
    assert!(s.contains("Write the DMR ID database to 2 radios:"), "{s}");
    for part in UID_PARTS {
        assert!(!s.contains(part), "{part}\n{s}");
    }
    assert!(
        s.contains(&format!("Type  write {total}  to go on:")),
        "{s}"
    );
    let prompt_n: usize = s
        .lines()
        .filter(|l| !l.contains("ready:"))
        .flat_map(|l| l.split("...").skip(1))
        .filter_map(|part| {
            part.split_whitespace()
                .nth(1)
                .and_then(|n| n.replace(',', "").parse::<usize>().ok())
        })
        .sum();
    assert_eq!(prompt_n, total, "each radio's N, summing to the total\n{s}");
    typed(&mut app, &format!("write {total}"));
    press(&mut app, KeyCode::Enter);
    wait(&mut app, WRITE, "both written", |_, s| {
        both_rows(s, "written and checked")
    });
    assert!(!app.busy());
    press(&mut app, KeyCode::Char('r'));
    wait(&mut app, SCAN, "both holding it", |_, s| {
        both_rows(s, "C, 8 users")
    });
    // the backup paths are in the log, the chip UID masked
    let log: Vec<&str> = app.log.iter().map(|l| l.text.as_str()).collect();
    assert!(
        log.iter()
            .any(|l| l.contains("backup") && l.contains("...0001")),
        "{log:?}"
    );
    for part in UID_PARTS {
        assert!(!log.iter().any(|l| l.contains(part)), "{part}: {log:?}");
    }
    assert_eq!(app.port, None);
}

#[test]
fn esc_at_the_prompt_writes_nothing() {
    let mut app = app_with("esc", &fixture());
    open(&mut app);
    press(&mut app, KeyCode::Char('w'));
    wait(&mut app, WRITE, "the prompt", |a, _| {
        a.dmrids.prompt.is_some()
    });
    press(&mut app, KeyCode::Esc);
    wait(&mut app, SCAN, "rows back to their look", |a, s| {
        !a.busy() && both_rows(s, "fits") && !s.contains("ready:")
    });
    press(&mut app, KeyCode::Char('r'));
    wait(&mut app, SCAN, "both still without a database", |_, s| {
        both_rows(s, "no database")
    });
}

#[test]
fn quit_during_a_run_stops_every_radio() {
    let mut app = app_with("quit", &big_fixture(4000));
    open(&mut app);
    press(&mut app, KeyCode::Char('w'));
    wait(&mut app, WRITE, "the prompt", |a, _| {
        a.dmrids.prompt.is_some()
    });
    let total = app.dmrids.prompt.as_ref().unwrap().total;
    typed(&mut app, &format!("write {total}"));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('q'));
    assert!(!app.quit, "q asks first");
    assert!(
        screen(&app).contains("Stop every radio's write? (y/n)"),
        "{}",
        screen(&app)
    );
    press(&mut app, KeyCode::Char('y'));
    wait(
        &mut app,
        WRITE,
        "both stopped and the app quitting",
        |a, s| both_rows(s, "stopped:") && a.quit,
    );
}

#[test]
fn g_offline_says_so() {
    let mut app = app_with("offline", &fixture());
    open(&mut app);
    press(&mut app, KeyCode::Char('g'));
    wait(&mut app, SCAN, "the offline refusal", |a, _| {
        a.message
            .as_deref()
            .is_some_and(|m| m.contains("RF_TUI_OFFLINE"))
    });
    // nothing changed: the same list
    assert!(screen(&app).contains("user-20261219.csv"));
}

/// The fits of a large database are worked out off the UI thread: every tick returns at once while they are, the rows
/// say so, and the fits arrive.
#[test]
fn fits_come_from_a_worker() {
    let mut app = app_with("fitworker", &big_fixture(100_000));
    press(&mut app, KeyCode::BackTab);
    let until = Instant::now() + WRITE;
    let mut pending_seen = false;
    loop {
        let t = Instant::now();
        app.drain_events();
        let s = screen(&app);
        let took = t.elapsed();
        assert!(
            took < Duration::from_millis(250),
            "a tick took {took:?}\n{s}"
        );
        if s.contains("users ·") && both_rows(&s, "checking fit") {
            pending_seen = true;
            // a key is handled meanwhile
            press(&mut app, KeyCode::Char('w'));
            assert!(
                app.message
                    .as_deref()
                    .is_some_and(|m| m.contains("a moment")),
                "{:?}",
                app.message
            );
        }
        if both_rows(&s, "fits") && !s.contains("checking fit") {
            break;
        }
        assert!(Instant::now() < until, "no fits\n{s}");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(pending_seen, "the rows never showed their fit pending");
    assert!(screen(&app).contains("fits every radio"));
}

/// `q` while the radios are being looked at waits for every look to end (no radio left in a debug session), then
/// quits.
#[test]
fn quit_during_a_scan_waits_for_it() {
    let mut app = app_with("quitscan", &fixture());
    open(&mut app);
    // `r` starts a scan of both radios, and `q` comes before any of them has answered
    press(&mut app, KeyCode::Char('r'));
    assert!(app.dmrids.busy(), "a scan runs");
    press(&mut app, KeyCode::Char('q'));
    assert!(!app.quit, "q waits for the scan");
    assert!(
        app.message
            .as_deref()
            .is_some_and(|m| m.contains("waiting for the radios to answer")),
        "{:?}",
        app.message
    );
    let until = Instant::now() + SCAN;
    while !app.quit {
        app.drain_events();
        assert!(Instant::now() < until, "never quit\n{}", screen(&app));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(app.dmrids.rows.len(), 2, "both looks had arrived");
    assert!(!app.dmrids.busy());
}

/// A fit worker that fails (here made to panic) leaves its rooms' fits unknown: the rows stop saying `checking fit`
/// and `w` no longer waits for them.
#[test]
fn a_failed_fit_worker_leaves_its_rows_unknown() {
    let mut app = app_with("fitpanic", &fixture());
    app.dmrids.fit_with = |_, _| panic!("a fit that fails (test)");
    press(&mut app, KeyCode::BackTab);
    wait(&mut app, SCAN, "both rows, their fit unknown", |_, s| {
        both_rows(s, "no database") && s.contains("fits 0 of 2") && !s.contains("checking fit")
    });
    press(&mut app, KeyCode::Char('w'));
    assert!(
        app.message
            .as_deref()
            .is_some_and(|m| m.contains("no radio to write")),
        "{:?}",
        app.message
    );
}

/// A radio unplugged mid-write (its power cut during a sector rewrite) ends its own row with the "write again" outcome
/// and what it holds, readable at 80x24 on two lines; the other radio is written and checked.
#[test]
fn a_cut_radio_says_write_again_and_what_it_holds() {
    let mut app = app_with("cut", &big_fixture(2000));
    app.dmrids.opener = Some(Opener::SimCutAfter {
        radios: app.dmrids.sim_radios.clone(),
        port: "sim:uid=2".into(),
        writes: 3,
    });
    open(&mut app);
    press(&mut app, KeyCode::Char('w'));
    wait(&mut app, WRITE, "the prompt", |a, _| {
        a.dmrids.prompt.is_some()
    });
    let total = app.dmrids.prompt.as_ref().unwrap().total;
    typed(&mut app, &format!("write {total}"));
    press(&mut app, KeyCode::Enter);
    wait(&mut app, WRITE, "both radios done", |a, _| !a.busy());
    let s = screen(&app);
    assert!(row(&s, "...0001").contains("written and checked"), "{s}");
    let cut = row_and_next(&s, "...0002");
    assert!(cut.contains("failed, write again:"), "{cut}\n{s}");
    let holds = [
        "no database now",
        "no database, or the new one",
        "old database or none",
        "old database kept",
    ];
    assert!(
        holds.iter().any(|h| cut.ends_with(h)),
        "what it holds: {cut}\n{s}"
    );
}

/// A refused radio's row says why, readable at 80x24 (on a second line when it must), without the CLI's
/// `refusing to write:` prefix; a radio refused before its chip UID was read shows enough of its port to tell two
/// cables apart.
#[test]
fn a_refused_row_says_why_at_80x24() {
    let mut app = app_with("refused", &fixture());
    app.port_source = refused_radios;
    let mut list = rf_tui::compat::embedded_list();
    list.epochs.clear();
    list.waivers.clear();
    app.known_good = list;
    press(&mut app, KeyCode::BackTab);
    wait(&mut app, SCAN, "four rows", |a, s| {
        a.dmrids.rows.len() == 4 && !a.dmrids.busy() && s.contains("users ·")
    });
    let s = screen(&app);
    let up = row_and_next(&s, "...0002");
    assert!(up.contains("refused:"), "{up}\n{s}");
    assert!(up.contains("not on rf-tui's known-good list"), "{up}\n{s}");
    assert!(!s.contains("refusing to write"), "{s}");
    for port in ["sim:uid=3,nope", "sim:uid=4,nope"] {
        assert!(
            s.lines().any(|l| l.starts_with(&format!("│  {port}"))),
            "{port} named in its row\n{s}"
        );
    }
}

/// `q` then `y` while the radios are checked stops every radio's check at once (no full read waited for), with
/// nothing sent and no backup made; a look afterwards finds no database on either.
#[test]
fn quit_during_the_check_stops_every_radio_at_once() {
    let mut app = app_with("quitcheck", &big_fixture(100_000));
    open(&mut app);
    press(&mut app, KeyCode::Char('w'));
    assert!(app.dmrids.writing(), "the check runs");
    press(&mut app, KeyCode::Char('q'));
    press(&mut app, KeyCode::Char('y'));
    let asked = Instant::now();
    wait(
        &mut app,
        WRITE,
        "both stopped, nothing sent, and the app quitting",
        |a, s| {
            a.quit
                && ["...0001", "...0002"]
                    .iter()
                    .all(|u| row_and_next(s, u).contains("stopped: nothing was sent"))
        },
    );
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(3), "the stop took {took:?}");
    let data = app.data_dir.clone().unwrap();
    assert_eq!(backups(&data), Vec::<PathBuf>::new(), "no backup made");
    app.quit = false;
    press(&mut app, KeyCode::Char('r'));
    wait(&mut app, SCAN, "both still without a database", |_, s| {
        both_rows(s, "no database")
    });
}
