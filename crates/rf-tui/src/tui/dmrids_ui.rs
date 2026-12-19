//! The DMR IDs tab: every DM-32 plugged in, looked at read-only ([`crate::iddb_scan`]), one row each; the database
//! built from RadioID's list and the countries ([`crate::iddb_files`]); and one typed confirmation that writes it to
//! every radio it fits, side by side ([`crate::iddb_batch`]), each row with its own progress and outcome.
//!
//! The tab never picks a radio for the other tabs (`App::port`) and ignores the settings' preferred port: every radio
//! found is shown. Its threads report on channels drained by [`tick`], as the other tabs' workers are. A chip UID is
//! only ever shown masked (`...XXXX`), in the rows, the prompt and the log.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph};

use crate::app::{App, LogLine, Modal, PickTarget};
use crate::gates::iddb::{
    EXIT_LOOKUP_MISMATCH, IddbEvent, NO_DATABASE_NOW, NONE_OR_NEW, NOTHING_SENT, OLD_DATABASE,
    OLD_OR_NONE, OLD_OR_NONE_FAST, Phase,
};
use crate::gates::{EXIT_CLOSE_FAILED, EXIT_NOT_CONFIRMED, EXIT_REFUSED};
use crate::iddb_batch::{Batch, BatchEnv, BatchMsg, BatchTimings, Opener, RowCheck, SimRadios};
use crate::iddb_scan::{Fit, RadioLook, fits_at};
use crate::known_good_fetch::{Fetch, Https};
use crate::tui::file_picker::{FilePicker, PickerConfig, Shortcut};

/// The keys under the rows.
pub const KEYS: &str =
    "g get the latest list   c countries   f pick a user.csv   w write   r rescan";
/// The question `q` asks while radios are written.
pub const ASK_STOP: &str = "Stop every radio's write? (y/n)";
/// How long the tab is up before its first scan starts: passing through it does not hold the radios.
const OPEN_AFTER: Duration = Duration::from_millis(300);
/// Said when `q` came while the radios are looked at.
pub const WAITING_FOR_LOOKS: &str = "waiting for the radios to answer…";
/// Said when something would use a radio while the tab is using them.
pub const RADIOS_IN_USE: &str = "the DMR IDs tab is using the radios: wait for it to finish";

/// Where the list in use came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListFrom {
    /// Downloaded with `g` (or before): its UTC date, `YYYYMMDD`.
    Downloaded(String),
    /// Picked with `f`.
    Picked,
}

/// The `user.csv` the database is built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListFile {
    pub path: PathBuf,
    pub from: ListFrom,
}

/// The database built from the list and the countries, saved in the data dir.
#[derive(Debug, Clone)]
pub struct Db {
    pub path: PathBuf,
    pub bytes: Arc<Vec<u8>>,
    pub users: usize,
    pub pages: usize,
}

/// What a radio's run (check, then write) is doing or came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunState {
    /// The gates before the confirmation; the read's share done, once it started.
    Checking(Option<u8>),
    Ready(usize),
    Holds,
    Refused(String),
    Rechecking,
    Writing {
        done: usize,
        total: usize,
        secs_left: u64,
    },
    ReadBack(u8),
    Lookup,
    Written,
    Failed(String),
    /// Exit 6 (the link lost or a page wrong mid-write, an unplugged radio's end): what the radio holds, in the engine's
    /// words ([`IddbEvent::Failed`]); written again, it converges.
    WriteAgain(&'static str),
    /// Exit 7: written and verified, the closing `C 5` not answered.
    Restart,
    /// Exit 8: the radio's lookup does not show the database as written.
    LookupDiffers,
    /// Stopped by `q`: what the radio holds, in the engine's words.
    Stopped(&'static str),
}

/// One radio found.
#[derive(Debug, Clone)]
pub struct Row {
    pub look: RadioLook,
    /// The database's fit, `None` while there is no database.
    pub fit: Option<Fit>,
    /// Its run in the batch, `None` outside one (the row shows its look).
    pub run: Option<RunState>,
    /// The run's error lines that are not progress, for the reason a row shows.
    reasons: Vec<String>,
}

/// How fits are worked out for a database and some rooms ([`fits_at`]).
pub type FitWith = fn(&[u8], &[u32]) -> Vec<(u32, Fit)>;

/// What the build worker sends: the database and its fit for every room known when it started.
type Built = Result<(Db, Vec<(u32, Fit)>), String>;

/// The typed confirmation, shown once every radio of the batch has been checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    /// The N of `write N`: every ready radio's page writes summed.
    pub total: usize,
    /// Each radio to write, masked, and its page writes.
    pub ready: Vec<(String, usize)>,
    /// Each radio left out, masked, and why.
    pub left_out: Vec<(String, String)>,
    /// What has been typed.
    pub text: String,
}

/// The batch in flight: from `w` until every radio's `Done`.
struct Running {
    batch: Batch,
    rx: Receiver<BatchMsg>,
    ports: Vec<String>,
    checked: usize,
    done: usize,
}

pub struct DmrIdsView {
    /// The tab was opened once (its first scan started).
    pub opened: bool,
    /// Since when the tab has been up, while it is.
    shown_since: Option<Instant>,
    pub rows: Vec<Row>,
    /// The ports of the scan in flight, in cable order: rows are kept in it.
    scan_ports: Vec<String>,
    scan_rx: Option<Receiver<RadioLook>>,
    scan_left: usize,
    /// No cable was found at the last scan.
    pub no_cable: bool,
    pub list: Option<ListFile>,
    /// The countries for this run (the settings' at the first opening; `c` changes them here only).
    pub countries: Vec<String>,
    /// The countries being typed (`c`).
    pub editing: Option<String>,
    pub db: Option<Result<Db, String>>,
    build_rx: Option<Receiver<(u64, Built)>>,
    /// Counts the databases built: a fit or a build of an older one is dropped.
    build_gen: u64,
    /// The database's fit for each `openfw_end` worked out so far: radios of the same room share one.
    fits: HashMap<u32, Fit>,
    /// The `openfw_end`s whose fit a worker is working out.
    fits_pending: HashSet<u32>,
    fit_tx: mpsc::Sender<(u64, Vec<(u32, Fit)>)>,
    fit_rx: Receiver<(u64, Vec<(u32, Fit)>)>,
    /// How a worker works out fits: [`fits_at`]. Tests only put a failing one here.
    #[doc(hidden)]
    pub fit_with: FitWith,
    download_rx: Option<Receiver<Result<(), String>>>,
    /// A list arrived while a batch ran: the database is built again when it ends.
    stale: bool,
    running: Option<Running>,
    pub prompt: Option<Prompt>,
    /// `q` asked [`ASK_STOP`].
    pub ask_stop: bool,
    /// `y` was answered: the app quits when every radio is done.
    pub quit_when_done: bool,
    /// `q` came during a scan: the app quits when every look has ended.
    pub quit_after_scan: bool,
    /// The simulated radios of the app's life (sim mode): a look after a write sees what was written.
    pub sim_radios: SimRadios,
    /// Each radio's timings; tests give short ones.
    pub timings: BatchTimings,
    /// `RF_TUI_OFFLINE`: `g` refuses (read at the start; tests set it).
    pub offline: bool,
    /// Where `g` downloads from.
    pub fetch: Arc<dyn Fetch + Send + Sync>,
    /// How the scans and the batch open the radios instead of the app's own way (sim or serial). Tests only: a radio
    /// unplugged mid-write ([`Opener::SimCutAfter`]).
    #[doc(hidden)]
    pub opener: Option<Opener>,
}

impl Default for DmrIdsView {
    fn default() -> Self {
        let (fit_tx, fit_rx) = mpsc::channel();
        Self {
            opened: false,
            shown_since: None,
            rows: Vec::new(),
            scan_ports: Vec::new(),
            scan_rx: None,
            scan_left: 0,
            no_cable: false,
            list: None,
            countries: Vec::new(),
            editing: None,
            db: None,
            build_rx: None,
            build_gen: 0,
            fits: HashMap::new(),
            fits_pending: HashSet::new(),
            fit_tx,
            fit_rx,
            fit_with: fits_at,
            download_rx: None,
            stale: false,
            running: None,
            prompt: None,
            ask_stop: false,
            quit_when_done: false,
            quit_after_scan: false,
            sim_radios: SimRadios::default(),
            timings: BatchTimings::default(),
            offline: crate::known_good_fetch::offline(),
            fetch: Arc::new(Https),
            opener: None,
        }
    }
}

impl DmrIdsView {
    /// A scan or a batch runs: the radios are in use.
    pub fn busy(&self) -> bool {
        self.scan_left > 0 || self.running.is_some()
    }

    /// A batch runs (checking, asking or writing).
    pub fn writing(&self) -> bool {
        self.running.is_some()
    }
}

/// `...XXXX`: the last four hex digits of the chip UID's last word.
pub fn masked(uid: [u32; 3]) -> String {
    format!("...{:04X}", uid[2] & 0xFFFF)
}

/// A row's radio: its masked UID, or its port when the UID was not read.
fn label(look: &RadioLook) -> String {
    look.uid.map_or_else(|| look.port.clone(), masked)
}

/// `text` with every chip UID written as a folder name (`XXXXXXXX-XXXXXXXX-XXXXXXXX`) masked as `...XXXX`.
pub fn mask_uids(text: &str) -> String {
    const N: usize = 26;
    let b = text.as_bytes();
    let is_uid = |s: &[u8]| {
        s.len() == N
            && s.iter().enumerate().all(|(i, c)| {
                if i == 8 || i == 17 {
                    *c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }
            })
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < b.len() {
        if i + N <= b.len() && text.is_char_boundary(i + N) && is_uid(&b[i..i + N]) {
            out.push_str("...");
            out.push_str(&text[i + N - 4..i + N].to_ascii_uppercase());
            i += N;
        } else {
            let c = text[i..].chars().next().expect("a char boundary");
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

/// `n` with commas between thousands.
fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The tab's ports: every DM-32 cable the app's port source lists, once each.
fn cables(app: &App) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for p in (app.port_source)() {
        if crate::radio_search::is_dm32_cable(&p) && !v.contains(&p.path) {
            v.push(p.path);
        }
    }
    v
}

fn opener(app: &App) -> Opener {
    if let Some(o) = &app.dmrids.opener {
        o.clone()
    } else if app.sim {
        Opener::Sim(app.dmrids.sim_radios.clone())
    } else {
        Opener::Serial
    }
}

/// An operation, or the identify after one, has a radio: the tab waits.
fn port_taken(app: &App) -> Option<&'static str> {
    if app.op.is_some() {
        Some(crate::app::OP_RUNNING)
    } else if app.identifying.is_some() {
        Some(crate::app::IDENTIFYING)
    } else {
        None
    }
}

/// Called every tick: the first opening's scan and list, and whatever the tab's threads have sent.
pub fn tick(app: &mut App) {
    // a tab only passed through on the way to another (Tab, Tab) is not opened: its scan would hold every radio
    if app.tab != crate::app::Tab::DmrIds {
        app.dmrids.shown_since = None;
    } else if app.dmrids.shown_since.is_none() {
        app.dmrids.shown_since = Some(Instant::now());
    }
    let up = app
        .dmrids
        .shown_since
        .is_some_and(|t| t.elapsed() >= OPEN_AFTER);
    if up && !app.dmrids.opened && port_taken(app).is_none() {
        app.dmrids.opened = true;
        app.dmrids.countries = app.settings.countries.clone();
        if let Some(d) = app.settings_dir()
            && let Some((path, date)) = crate::iddb_files::newest_list(&d)
        {
            app.dmrids.list = Some(ListFile {
                path,
                from: ListFrom::Downloaded(date),
            });
        }
        rebuild(app);
        scan(app);
    }
    poll_scan(app);
    poll_build(app);
    poll_fits(app);
    poll_download(app);
    poll_batch(app);
}

/// Look at every cable again, one thread each; rows appear as each answers.
fn scan(app: &mut App) {
    let ports = cables(app);
    let v = &mut app.dmrids;
    v.rows.clear();
    v.no_cable = ports.is_empty();
    v.scan_left = ports.len();
    v.scan_ports = ports.clone();
    let (tx, rx) = mpsc::channel();
    v.scan_rx = Some(rx);
    let opener = opener(app);
    let known_good = app.known_good.clone();
    let timeout = app.dmrids.timings.link_timeout;
    for port in ports {
        let (t, opener, known_good) = (tx.clone(), opener.clone(), known_good.clone());
        let spawned = std::thread::Builder::new()
            .name(format!("iddb look {port}"))
            .spawn({
                let port = port.clone();
                move || {
                    let _ = t.send(opener.look(&port, &known_good, timeout));
                }
            });
        if let Err(e) = spawned {
            let _ = tx.send(RadioLook {
                port: port.clone(),
                uid: None,
                family: String::new(),
                git: String::new(),
                holds: None,
                room_pages: None,
                openfw_end: None,
                refused: Some(format!("cannot start the radio's thread: {e}")),
            });
        }
    }
}

fn poll_scan(app: &mut App) {
    let v = &mut app.dmrids;
    let Some(rx) = &v.scan_rx else { return };
    loop {
        match rx.try_recv() {
            Ok(mut look) => {
                v.scan_left = v.scan_left.saturating_sub(1);
                look.refused = look.refused.map(|r| mask_uids(&r));
                let at = |p: &str| v.scan_ports.iter().position(|q| q == p);
                let i = v
                    .rows
                    .iter()
                    .position(|r| at(&r.look.port) > at(&look.port))
                    .unwrap_or(v.rows.len());
                v.rows.insert(
                    i,
                    Row {
                        look,
                        fit: None,
                        run: None,
                        reasons: Vec::new(),
                    },
                );
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                v.scan_rx = None;
                v.scan_left = 0;
                break;
            }
        }
    }
    apply_fits(v);
    request_fits(v);
    if v.scan_left == 0 && std::mem::take(&mut v.quit_after_scan) {
        quit_now(app);
    }
}

/// Quit, unless the Codeplug tab asks about unsaved changes first.
fn quit_now(app: &mut App) {
    if !crate::tui::editor_ui::ask_quit(app) {
        app.quit = true;
    }
}

/// Build the database from the list and the countries on a worker, and save it in the data dir.
fn rebuild(app: &mut App) {
    let data = app.settings_dir();
    let v = &mut app.dmrids;
    v.build_gen += 1;
    v.build_rx = None;
    v.db = None;
    v.fits.clear();
    v.fits_pending.clear();
    let Some(list) = v.list.clone() else {
        apply_fits(v);
        return;
    };
    let Some(data) = data else {
        v.db = Some(Err("no data dir (no home directory)".into()));
        return;
    };
    apply_fits(v);
    let (tx, rx) = mpsc::channel();
    v.build_rx = Some(rx);
    let (n, countries) = (v.build_gen, v.countries.clone());
    // the rooms known now get their fit from the build worker, with the database; any found later, from a fit worker
    let (ends, with) = (rooms(v), v.fit_with);
    v.fits_pending.extend(ends.iter().copied());
    let _ = std::thread::Builder::new()
        .name("iddb build".into())
        .spawn(move || {
            let built = build(&list.path, &countries, &data).map(|db| {
                let fits = guarded(with, &db.bytes, &ends);
                (db, fits)
            });
            let _ = tx.send((n, built));
        });
}

/// Every row's `openfw_end`, once each.
fn rooms(v: &DmrIdsView) -> Vec<u32> {
    let mut ends: Vec<u32> = v.rows.iter().filter_map(|r| r.look.openfw_end).collect();
    ends.sort_unstable();
    ends.dedup();
    ends
}

/// The database of `csv`'s users in `countries` (all when empty), saved as `iddb_files::save_db` saves one.
fn build(csv: &Path, countries: &[String], data: &Path) -> Result<Db, String> {
    let text = std::fs::read(csv).map_err(|e| format!("cannot read {}: {e}", csv.display()))?;
    let built = crate::iddb_cmd::build_pages(&text, (!countries.is_empty()).then_some(countries))
        .map_err(|e| format!("cannot build the database: {e}"))?;
    let path = crate::iddb_files::save_db(
        data,
        &built.pages,
        countries,
        &crate::iddb_files::utc_today(),
    )
    .map_err(|e| format!("cannot save the database: {e}"))?;
    Ok(Db {
        path,
        bytes: Arc::new(built.pages.concat()),
        users: built.users,
        pages: built.pages.len(),
    })
}

/// Every row's fit as far as it is known: `None` while there is no database or its fit is still worked out.
fn apply_fits(v: &mut DmrIdsView) {
    let have_db = matches!(v.db, Some(Ok(_)));
    for r in &mut v.rows {
        r.fit = match r.look.openfw_end {
            _ if !have_db => None,
            None => Some(Fit::Unknown),
            Some(end) => v.fits.get(&end).copied(),
        };
    }
}

/// A worker for the fit of every room that has none and is not being worked out (the database read and encoded once
/// for all of them).
fn request_fits(v: &mut DmrIdsView) {
    let Some(Ok(db)) = &v.db else { return };
    let ends: Vec<u32> = rooms(v)
        .into_iter()
        .filter(|e| !v.fits.contains_key(e) && !v.fits_pending.contains(e))
        .collect();
    if ends.is_empty() {
        return;
    }
    v.fits_pending.extend(ends.iter().copied());
    let (bytes, tx, n, with) = (
        Arc::clone(&db.bytes),
        v.fit_tx.clone(),
        v.build_gen,
        v.fit_with,
    );
    let asked = ends.clone();
    let spawned = std::thread::Builder::new()
        .name("iddb fit".into())
        .spawn(move || {
            let _ = tx.send((n, guarded(with, &bytes, &ends)));
        });
    if spawned.is_err() {
        // no worker: the rooms it was to work out stay unknown rather than pending for ever
        let _ = v.fit_tx.send((n, unknown(&asked)));
    }
}

/// `Fit::Unknown` for each of `ends`.
fn unknown(ends: &[u32]) -> Vec<(u32, Fit)> {
    ends.iter().map(|&e| (e, Fit::Unknown)).collect()
}

/// `with(db, ends)`, or [`unknown`] for exactly `ends` when it panics: a failed computation never leaves a room
/// pending.
fn guarded(with: FitWith, db: &[u8], ends: &[u32]) -> Vec<(u32, Fit)> {
    std::panic::catch_unwind(|| with(db, ends)).unwrap_or_else(|_| unknown(ends))
}

fn poll_fits(app: &mut App) {
    let v = &mut app.dmrids;
    let mut got = false;
    while let Ok((n, fits)) = v.fit_rx.try_recv() {
        if n != v.build_gen {
            continue;
        }
        for (end, f) in fits {
            v.fits_pending.remove(&end);
            v.fits.insert(end, f);
        }
        got = true;
    }
    if got {
        apply_fits(v);
    }
}

/// Some row's fit is still being worked out.
fn fits_pending(v: &DmrIdsView) -> bool {
    matches!(v.db, Some(Ok(_))) && v.rows.iter().any(|r| r.fit.is_none())
}

fn poll_build(app: &mut App) {
    let v = &mut app.dmrids;
    let Some(rx) = &v.build_rx else { return };
    match rx.try_recv() {
        Ok((n, got)) => {
            v.build_rx = None;
            if n == v.build_gen {
                v.fits_pending.clear();
                v.db = Some(got.map(|(db, fits)| {
                    v.fits.extend(fits);
                    db
                }));
                apply_fits(v);
                request_fits(v);
            }
        }
        Err(TryRecvError::Empty) => {}
        Err(TryRecvError::Disconnected) => {
            v.build_rx = None;
            v.db = Some(Err("the database build stopped unexpectedly".into()));
        }
    }
}

/// `g`: RadioID's list downloaded on a worker; the status line says how it went.
fn download(app: &mut App) {
    if app.dmrids.download_rx.is_some() {
        app.message = Some("the list is already being downloaded".into());
        return;
    }
    let Some(data) = app.settings_dir() else {
        app.message = Some("nowhere to keep the list: no home directory".into());
        return;
    };
    let (tx, rx) = mpsc::channel();
    let fetch = Arc::clone(&app.dmrids.fetch);
    let offline = app.dmrids.offline;
    let _ = std::thread::Builder::new()
        .name("user.csv download".into())
        .spawn(move || {
            let today = crate::iddb_files::utc_today();
            let got = crate::iddb_files::download_with(&data, &*fetch, &today, offline);
            let _ = tx.send(got.map(|_| ()));
        });
    app.dmrids.download_rx = Some(rx);
    app.message = Some(format!(
        "downloading {} (about 17 MB)…",
        crate::iddb_files::USER_CSV_URL
    ));
}

fn poll_download(app: &mut App) {
    let Some(rx) = &app.dmrids.download_rx else {
        return;
    };
    let got = match rx.try_recv() {
        Ok(r) => r,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => Err("the download stopped unexpectedly".into()),
    };
    app.dmrids.download_rx = None;
    match got {
        Ok(()) => {
            let newest = app
                .settings_dir()
                .and_then(|d| crate::iddb_files::newest_list(&d));
            if let Some((path, date)) = newest {
                app.message = Some(format!("downloaded {}", file_name(&path)));
                app.dmrids.list = Some(ListFile {
                    path,
                    from: ListFrom::Downloaded(date),
                });
                if app.dmrids.writing() {
                    // the batch writes the database it started with: the new one is built when it ends
                    app.dmrids.stale = true;
                } else {
                    rebuild(app);
                }
            }
        }
        Err(e) => app.message = Some(e),
    }
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into())
}

/// `w`: check every radio the database fits and that is not refused, side by side.
fn write(app: &mut App) {
    if let Some(why) = port_taken(app) {
        app.message = Some(why.into());
        return;
    }
    let db = match &app.dmrids.db {
        Some(Ok(db)) => db.clone(),
        Some(Err(e)) => {
            app.message = Some(format!("no database to write: {e}"));
            return;
        }
        None if app.dmrids.list.is_none() => {
            app.message = Some("no list: g gets the latest, f picks one".into());
            return;
        }
        None => {
            app.message = Some("the database is being built: a moment".into());
            return;
        }
    };
    if fits_pending(&app.dmrids) {
        app.message = Some("each radio's fit is being worked out: a moment".into());
        return;
    }
    let ports: Vec<String> = app
        .dmrids
        .rows
        .iter()
        .filter(|r| r.look.refused.is_none() && r.fit == Some(Fit::Fits))
        .map(|r| r.look.port.clone())
        .collect();
    if ports.is_empty() {
        app.message = Some("no radio to write: none it fits that is not refused".into());
        return;
    }
    let Some(data) = app.settings_dir() else {
        app.message = Some("nowhere to keep the backups: no home directory".into());
        return;
    };
    let keep_awake: crate::iddb_batch::BatchKeepAwake = if app.sim {
        Box::new(|_| Box::new(()))
    } else {
        Box::new(|err| Box::new(crate::awake::keep_awake(err)))
    };
    let env = BatchEnv {
        data_dir: data,
        known_good: app.known_good.clone(),
        keep_awake,
        timings: app.dmrids.timings.clone(),
    };
    let (tx, rx) = mpsc::channel();
    let batch = Batch::start(ports.clone(), db.path.clone(), opener(app), env, tx);
    for r in &mut app.dmrids.rows {
        if ports.contains(&r.look.port) {
            r.run = Some(RunState::Checking(None));
            r.reasons.clear();
        } else {
            r.run = None;
        }
    }
    app.dmrids.running = Some(Running {
        batch,
        rx,
        ports,
        checked: 0,
        done: 0,
    });
    app.message = None;
}

/// An error line that only tells progress (not a reason).
fn is_progress(line: &str) -> bool {
    let l = line.trim();
    l.is_empty()
        || [
            "iddb write: page writes",
            "iddb write: read back",
            "iddb write: reading back",
            "reading the ",
            "read again:",
            "read:",
        ]
        .iter()
        .any(|p| l.starts_with(p))
}

fn poll_batch(app: &mut App) {
    loop {
        let Some(run) = &app.dmrids.running else {
            return;
        };
        let m = match run.rx.try_recv() {
            Ok(m) => m,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                // every thread has ended: whatever row did not hear its `Done` failed without one
                for r in &mut app.dmrids.rows {
                    if r.run.as_ref().is_some_and(|s| !finished(s)) {
                        r.run = Some(RunState::Failed("its thread ended without a result".into()));
                    }
                }
                end_batch(app);
                return;
            }
        };
        batch_msg(app, m);
    }
}

/// A row's state that a `Done` has ended.
fn finished(s: &RunState) -> bool {
    matches!(
        s,
        RunState::Holds
            | RunState::Refused(_)
            | RunState::Written
            | RunState::Failed(_)
            | RunState::WriteAgain(_)
            | RunState::Restart
            | RunState::LookupDiffers
            | RunState::Stopped(_)
    )
}

fn batch_msg(app: &mut App, m: BatchMsg) {
    match m {
        BatchMsg::Line { port, err, text } => {
            // masked once, here: the log, and every reason a row shows, get it masked
            let text = mask_uids(&text);
            let who = app
                .dmrids
                .rows
                .iter()
                .find(|r| r.look.port == port)
                .map(|r| label(&r.look));
            if err
                && !is_progress(&text)
                && let Some(r) = app.dmrids.rows.iter_mut().find(|r| r.look.port == port)
            {
                r.reasons.push(text.clone());
            }
            app.push_log(LogLine {
                text: match who {
                    Some(w) => format!("{w}: {text}"),
                    None => text,
                },
                err,
            });
        }
        BatchMsg::Event { port, event } => {
            if let Some(r) = app.dmrids.rows.iter_mut().find(|r| r.look.port == port) {
                r.run = Some(event_state(r.run.take(), event));
            }
        }
        BatchMsg::Checked { port, result } => {
            if let Some(r) = app.dmrids.rows.iter_mut().find(|r| r.look.port == port) {
                r.run = Some(match (result, r.run.take()) {
                    // stopped during its check: it says so, not that it was refused
                    (_, Some(s @ RunState::Stopped(_))) => s,
                    (RowCheck::Ready { writes, .. }, _) => RunState::Ready(writes),
                    (RowCheck::Holds, _) => RunState::Holds,
                    (RowCheck::Refused { .. }, _) => RunState::Refused(reason(&r.reasons)),
                });
                // the reasons a write gives are its own
                r.reasons.clear();
            }
            let run = app.dmrids.running.as_mut().expect("a batch runs");
            run.checked += 1;
            if run.checked == run.ports.len() {
                all_checked(app);
            }
        }
        BatchMsg::Done { port, code } => {
            if let Some(r) = app.dmrids.rows.iter_mut().find(|r| r.look.port == port) {
                r.run = done_state(r.run.take(), code, &r.reasons);
            }
            let run = app.dmrids.running.as_mut().expect("a batch runs");
            run.done += 1;
            if run.done == run.ports.len() {
                end_batch(app);
            }
        }
    }
}

/// The CLI's words around a refusal's reason, which a row leaves out (the log keeps the whole line).
const REFUSING: &str = "refusing to write: ";
const NOTHING_WAS_SENT: &str = "; nothing was sent to the radio";

/// The refusal's words: its `refusing to write:` line, else its last; the reason alone ([`essential`]).
fn reason(lines: &[String]) -> String {
    lines
        .iter()
        .find(|l| l.starts_with(REFUSING))
        .or(lines.last())
        .map(|l| essential(l))
        .unwrap_or_else(|| "see the log".into())
}

/// A line's reason without the CLI's `refusing to write:` before it or `; nothing was sent to the radio` after it.
fn essential(line: &str) -> String {
    let l = line.strip_prefix(REFUSING).unwrap_or(line);
    l.strip_suffix(NOTHING_WAS_SENT).unwrap_or(l).to_string()
}

/// What a radio holds, in short words for its row: the engine's words matched whole (never searched).
fn short_holds(holds: &str) -> &'static str {
    [
        (NOTHING_SENT, "nothing was sent"),
        (OLD_DATABASE, "old database kept"),
        (OLD_OR_NONE, "old database or none"),
        (OLD_OR_NONE_FAST, "restart it, then old database or none"),
        (NO_DATABASE_NOW, "no database now"),
        (NONE_OR_NEW, "no database, or the new one"),
    ]
    .into_iter()
    .find(|(h, _)| *h == holds)
    .map_or("see the log", |(_, s)| s)
}

fn event_state(was: Option<RunState>, e: IddbEvent) -> RunState {
    match e {
        IddbEvent::Phase(Phase::Identify | Phase::Read | Phase::Backup) => match was {
            Some(RunState::Checking(p)) => RunState::Checking(p),
            _ => RunState::Checking(None),
        },
        IddbEvent::Phase(Phase::Recheck) => RunState::Rechecking,
        IddbEvent::Phase(Phase::Erase | Phase::Pages | Phase::Close) => match was {
            Some(w @ RunState::Writing { .. }) => w,
            _ => RunState::Writing {
                done: 0,
                total: 0,
                secs_left: 0,
            },
        },
        IddbEvent::Phase(Phase::ReadBack) => RunState::ReadBack(0),
        IddbEvent::Phase(Phase::Lookup) => RunState::Lookup,
        IddbEvent::Read { done, total } => {
            let pct = (done * 100 / total.max(1)).min(100) as u8;
            match was {
                Some(RunState::ReadBack(_)) => RunState::ReadBack(pct),
                Some(RunState::Checking(_)) | None => RunState::Checking(Some(pct)),
                Some(other) => other,
            }
        }
        IddbEvent::Pages {
            done,
            total,
            secs_left,
        } => RunState::Writing {
            done,
            total,
            secs_left,
        },
        IddbEvent::Stopped { holds } => RunState::Stopped(holds),
        IddbEvent::Failed { holds } => RunState::WriteAgain(holds),
    }
}

/// A row after its `Done`: `None` (back to its look) when nothing was confirmed.
fn done_state(was: Option<RunState>, code: i32, reasons: &[String]) -> Option<RunState> {
    let first = || {
        reasons
            .first()
            .map(|l| essential(l))
            .unwrap_or_else(|| format!("exit {code}, see the log"))
    };
    Some(match (was, code) {
        (
            Some(
                s @ (RunState::Stopped(_)
                | RunState::Holds
                | RunState::Refused(_)
                | RunState::WriteAgain(_)),
            ),
            _,
        ) => s,
        (_, 0) => RunState::Written,
        (_, EXIT_NOT_CONFIRMED) => return None,
        (_, EXIT_CLOSE_FAILED) => RunState::Restart,
        (_, EXIT_LOOKUP_MISMATCH) => RunState::LookupDiffers,
        (_, EXIT_REFUSED) => RunState::Refused(reason(reasons)),
        _ => RunState::Failed(first()),
    })
}

/// Every radio checked: the prompt when one is ready to write, else the batch ends by itself.
fn all_checked(app: &mut App) {
    let v = &mut app.dmrids;
    let mut ready = Vec::new();
    let mut left_out = Vec::new();
    for r in &v.rows {
        let who = label(&r.look);
        match &r.run {
            Some(RunState::Ready(n)) => ready.push((who, *n)),
            Some(RunState::Holds) => left_out.push((who, "already holds it".to_string())),
            Some(RunState::Refused(_)) => left_out.push((who, "refused".to_string())),
            Some(_) => {}
            None if r.look.refused.is_some() => left_out.push((who, "refused".to_string())),
            None => match r.fit {
                Some(Fit::TooSmall { .. }) => left_out.push((who, "too small".to_string())),
                _ => left_out.push((who, "not checked".to_string())),
            },
        }
    }
    if ready.is_empty() {
        if !v.quit_when_done {
            app.message = Some("nothing to write: every radio holds it or was refused".into());
        }
        return;
    }
    let total = v.running.as_ref().expect("a batch runs").batch.total();
    v.prompt = Some(Prompt {
        total,
        ready,
        left_out,
        text: String::new(),
    });
}

fn end_batch(app: &mut App) {
    let v = &mut app.dmrids;
    v.running = None;
    v.prompt = None;
    v.ask_stop = false;
    if std::mem::take(&mut v.stale) {
        rebuild(app);
    }
    let v = &mut app.dmrids;
    if v.quit_when_done {
        v.quit_when_done = false;
        quit_now(app);
    }
}

/// `q` (or Ctrl-C) while a batch runs: ask first. The app's quit calls it; `false` when no batch runs.
pub fn ask_quit(app: &mut App) -> bool {
    if !app.dmrids.writing() {
        if app.dmrids.scan_left > 0 {
            // a look holds its radio in a debug session for a moment: it ends before the app does
            app.dmrids.quit_after_scan = true;
            app.message = Some(WAITING_FOR_LOOKS.into());
            return true;
        }
        return false;
    }
    app.tab = crate::app::Tab::DmrIds;
    app.dmrids.ask_stop = true;
    app.message = Some(ASK_STOP.into());
    true
}

/// A key on the DMR IDs tab: `true` when the tab used it (every key while a field is typed, the prompt is up or the
/// stop question asked, but Ctrl-C); `false` sends it on to the app's keys (Tab, q, ...).
pub fn key(app: &mut App, key: KeyEvent) -> bool {
    if key.kind != KeyEventKind::Press {
        return false;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return false;
    }
    if app.dmrids.ask_stop {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                app.dmrids.ask_stop = false;
                app.dmrids.quit_when_done = true;
                if let Some(run) = &mut app.dmrids.running {
                    run.batch.stop();
                    // radios still being checked, or waiting for the answer, end with nothing written
                    run.batch.cancel();
                }
                app.dmrids.prompt = None;
                app.message =
                    Some("stopping every radio: rf-tui quits when each has stopped".into());
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                app.dmrids.ask_stop = false;
                app.message = None;
            }
            _ => {}
        }
        return true;
    }
    if let Some(mut p) = app.dmrids.prompt.take() {
        match key.code {
            KeyCode::Enter => {
                let answer = std::mem::take(&mut p.text);
                if let Some(run) = &mut app.dmrids.running {
                    match run.batch.confirm(&answer) {
                        Ok(()) => app.message = None,
                        Err(why) => app.message = Some(why),
                    }
                }
                return true;
            }
            KeyCode::Esc => {
                if let Some(run) = &mut app.dmrids.running {
                    run.batch.cancel();
                }
                app.message = Some("not confirmed: nothing was written".into());
                return true;
            }
            KeyCode::Backspace => {
                p.text.pop();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => p.text.push(c),
            _ => {}
        }
        app.dmrids.prompt = Some(p);
        return true;
    }
    if let Some(mut text) = app.dmrids.editing.take() {
        match key.code {
            KeyCode::Enter => {
                app.dmrids.countries = text
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                rebuild(app);
                return true;
            }
            KeyCode::Esc => return true,
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => text.push(c),
            _ => {}
        }
        app.dmrids.editing = Some(text);
        return true;
    }
    let code = match key.code {
        KeyCode::Char(c @ ('g' | 'c' | 'f' | 'w' | 'r')) => c,
        _ => return false,
    };
    app.message = None;
    if app.dmrids.writing() {
        app.message = Some("radios are being written: wait for them to finish".into());
        return true;
    }
    match code {
        'g' => download(app),
        'c' => app.dmrids.editing = Some(app.dmrids.countries.join(", ")),
        'f' => {
            let picker = FilePicker::open(list_picker(app));
            app.modal = Some(Modal::File {
                picker,
                target: PickTarget::DmrIdsList,
            });
        }
        'w' if app.dmrids.scan_left > 0 => {
            app.message = Some("the radios are still being looked at: a moment".into());
        }
        'w' => write(app),
        _ => match port_taken(app) {
            Some(why) => app.message = Some(why.into()),
            None if app.dmrids.scan_left > 0 => {
                app.message = Some("the radios are still being looked at: a moment".into());
            }
            None => scan(app),
        },
    }
    true
}

/// A paste while the countries or the prompt are typed: its first line, typed. `false` when nothing is.
pub fn paste(app: &mut App, text: &str) -> bool {
    let v = &mut app.dmrids;
    let t = match (&mut v.prompt, &mut v.editing) {
        (Some(p), _) => &mut p.text,
        (None, Some(t)) => t,
        (None, None) => return false,
    };
    let first = text.split(['\n', '\r']).next().unwrap_or("");
    t.extend(first.chars().filter(|c| !c.is_control()));
    true
}

/// The file picker for `f`: `.csv` files, starting in the data dir's `iddb` folder.
fn list_picker(app: &App) -> PickerConfig {
    let base = app.settings_dir().map(|d| crate::iddb_files::dir(&d));
    let home = std::env::home_dir();
    let (start, note) = crate::tui::editor_ui::picker_start(
        app,
        base.clone().unwrap_or_else(|| PathBuf::from(".")),
    );
    let mut shortcuts = Vec::new();
    if let Some(b) = &base {
        shortcuts.push(Shortcut {
            label: "lists".into(),
            path: b.clone(),
        });
    }
    if let Some(h) = &home {
        shortcuts.push(Shortcut {
            label: "home".into(),
            path: h.clone(),
        });
    }
    PickerConfig {
        title: "Pick a user.csv".into(),
        start,
        what: "lists".into(),
        fallback: base.into_iter().chain(home.clone()).collect(),
        shortcuts,
        show: Box::new(|p, _| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv"))),
        label_file: Box::new(|_| None),
        label_dir: Box::new(|_| None),
        home,
        typed: String::new(),
        note,
    }
}

/// The file picker chose `path` as the list.
pub fn picked(app: &mut App, path: &Path) {
    app.dmrids.list = Some(ListFile {
        path: path.to_path_buf(),
        from: ListFrom::Picked,
    });
    rebuild(app);
}

// --- drawing ---

/// `s` cut to `n` characters.
fn cut(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// `s` cut to its last `n` characters: a port's end (`…usbserial-1420`) is what tells two cables apart.
fn cut_left(s: &str, n: usize) -> String {
    let len = s.chars().count();
    if len <= n {
        s.to_string()
    } else {
        let tail: String = s.chars().skip(len - n.saturating_sub(1)).collect();
        format!("…{tail}")
    }
}

/// `s` as a first line of at most `n` characters, broken at a space when one is there, and the rest (`None` when it
/// all fits).
fn split_at_words(s: &str, n: usize) -> (String, Option<String>) {
    if s.chars().count() <= n {
        return (s.to_string(), None);
    }
    let cut_at = s.char_indices().nth(n).map_or(s.len(), |(i, _)| i);
    let at_space = if s[cut_at..].starts_with(' ') {
        Some(cut_at)
    } else {
        s[..cut_at].rfind(' ')
    };
    match at_space {
        Some(i) if i > 0 => (
            s[..i].trim_end().to_string(),
            Some(s[i + 1..].trim_start().to_string()),
        ),
        _ => (
            s[..cut_at].to_string(),
            Some(s[cut_at..].trim_start().to_string()),
        ),
    }
}

fn list_line(v: &DmrIdsView) -> String {
    let list = match &v.list {
        None => "none: g gets the latest, f picks one".to_string(),
        Some(ListFile {
            path,
            from: ListFrom::Downloaded(d),
        }) => format!(
            "{} downloaded {}-{}-{}",
            file_name(path),
            &d[..4],
            &d[4..6],
            &d[6..8]
        ),
        Some(ListFile {
            path,
            from: ListFrom::Picked,
        }) => format!("{} picked", file_name(path)),
    };
    let countries = if v.countries.is_empty() {
        "all".to_string()
    } else {
        v.countries.join(", ")
    };
    format!("List  {list}  ·  countries {countries}")
}

fn db_line(v: &DmrIdsView) -> String {
    match &v.db {
        None if v.list.is_none() => "Database  none".into(),
        None => "Database  building…".into(),
        Some(Err(e)) => format!("Database  {e}"),
        Some(Ok(db)) => {
            let mut s = format!(
                "Database  {} users · {} pages",
                thousands(db.users),
                thousands(db.pages)
            );
            let fits = v.rows.iter().filter(|r| r.fit == Some(Fit::Fits)).count();
            if fits_pending(v) {
                s.push_str(" · checking fit");
            } else if !v.rows.is_empty() {
                if fits == v.rows.len() {
                    s.push_str(" · fits every radio");
                } else {
                    s.push_str(&format!(" · fits {fits} of {}", v.rows.len()));
                }
            }
            s
        }
    }
}

/// `███░░░░ 30%  31m`: a 7-cell bar, the share done and the minutes left.
fn bar(done: usize, total: usize, secs_left: u64) -> String {
    let total = total.max(1);
    let filled = (done * 7 + total / 2) / total;
    let filled = filled.min(7);
    format!(
        "{}{} {}%  {}m",
        "█".repeat(filled),
        "░".repeat(7 - filled),
        (done * 100 / total).min(100),
        secs_left.div_ceil(60)
    )
}

/// A row's status; `pending`: its fit is still being worked out.
fn status(r: &Row, pending: bool) -> String {
    match &r.run {
        Some(RunState::Checking(None)) => "checking".into(),
        Some(RunState::Checking(Some(p))) => format!("checking {p}%"),
        Some(RunState::Ready(n)) => format!("ready: {} page writes", thousands(*n)),
        Some(RunState::Holds) => "already holds it".into(),
        Some(RunState::Refused(why)) => format!("refused: {why}"),
        Some(RunState::WriteAgain(holds)) => {
            format!("failed, write again: {}", short_holds(holds))
        }
        Some(RunState::Rechecking) => "rechecking".into(),
        Some(RunState::Writing {
            done,
            total,
            secs_left,
        }) => bar(*done, *total, *secs_left),
        Some(RunState::ReadBack(p)) => format!("reading back {p}%"),
        Some(RunState::Lookup) => "looking up".into(),
        Some(RunState::Written) => "written and checked".into(),
        Some(RunState::Failed(why)) => format!("failed: {why}"),
        Some(RunState::Restart) => "restart the radio".into(),
        Some(RunState::LookupDiffers) => "lookup differs".into(),
        Some(RunState::Stopped(holds)) => format!("stopped: {}", short_holds(holds)),
        None => match (&r.look.refused, r.fit) {
            (Some(why), _) => format!("refused: {}", essential(why)),
            (None, Some(Fit::TooSmall { users_that_fit })) => {
                format!("too small: {} users fit", thousands(users_that_fit))
            }
            (None, Some(Fit::Fits)) => "fits".into(),
            (None, None) if pending => "checking fit".into(),
            (None, _) => String::new(),
        },
    }
}

fn holds(l: &RadioLook) -> String {
    match l.holds {
        Some((None, _)) => "no database".into(),
        Some((Some(f), n)) => format!("{f}, {} users", thousands(n as usize)),
        None if l.refused.is_some() && l.uid.is_none() => "-".into(),
        None => "?".into(),
    }
}

/// Where a status's second line may start: under the firmware column, so the radio's label stays the only thing in
/// its column.
const MORE_AT: usize = 11;

/// One radio's row, `width` wide at most: its status goes on to a second line, right-aligned under the row, when it
/// does not fit (never a third: the rest is cut, and the log has it whole).
fn row_lines(r: &Row, db: bool, width: usize) -> Vec<String> {
    let l = &r.look;
    let fw = if l.family.is_empty() {
        "-".to_string()
    } else {
        format!("{} {}", l.family, l.git.get(..8).unwrap_or(&l.git))
    };
    let room = l
        .room_pages
        .map_or_else(|| "-".to_string(), |p| format!("{} p", thousands(p)));
    let who = match l.uid {
        Some(uid) => format!("{:<9}{:<18}", masked(uid), cut(&fw, 17)),
        // refused before the UID was read: the port's end tells the cables apart, over the firmware column when no
        // firmware was read either
        None if l.family.is_empty() => format!("{:<27}", cut_left(&l.port, 26)),
        None => format!("{:<9}{:<18}", cut_left(&l.port, 8), cut(&fw, 17)),
    };
    let head = format!("  {who}{:<17}{:<8}", cut(&holds(l), 16), cut(&room, 7));
    let left = width.saturating_sub(head.chars().count());
    let (first, more) = split_at_words(&status(r, db && r.fit.is_none()), left);
    let mut lines = vec![format!("{head}{first}")];
    if let Some(more) = more {
        let more = cut(&more, width.saturating_sub(MORE_AT));
        lines.push(format!("{more:>width$}"));
    }
    lines
}

fn prompt_lines(p: &Prompt, width: usize) -> Vec<String> {
    let n = p.ready.len();
    let mut lines = vec![format!(
        "Write the DMR ID database to {n} radio{}:",
        if n == 1 { "" } else { "s" }
    )];
    for pair in p.ready.chunks(2) {
        let cells: Vec<String> = pair
            .iter()
            .map(|(who, n)| format!("{who}  {} page writes", thousands(*n)))
            .collect();
        lines.push(cut(
            &format!("  {:<34}{}", cells[0], cells.get(1).map_or("", |s| s)),
            width,
        ));
    }
    if !p.left_out.is_empty() {
        let out: Vec<String> = p
            .left_out
            .iter()
            .map(|(who, why)| format!("{who} {why}"))
            .collect();
        lines.push(cut(&format!("({})", out.join("; ")), width));
    }
    lines.push("Each radio's backup is in its own folder.".into());
    lines.push(cut(
        &format!("Type  write {}  to go on: {}▏", p.total, p.text),
        width,
    ));
    lines.push("Enter answers   Esc writes nothing".into());
    lines
}

pub fn draw(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::bordered().title("DMR IDs");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let v = &app.dmrids;
    let width = usize::from(inner.width);
    let foot: Vec<String> = if let Some(p) = &v.prompt {
        prompt_lines(p, width)
    } else if let Some(t) = &v.editing {
        vec![
            cut(&format!("Countries for this run: {t}▏"), width),
            "commas between, empty for all   Enter uses them   Esc leaves them".into(),
        ]
    } else if v.ask_stop {
        vec![ASK_STOP.into()]
    } else if v.writing() {
        vec!["radios are being written   q stops every radio's write".into()]
    } else {
        vec![KEYS.into()]
    };
    let [body, foot_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(foot.len() as u16)]).areas(inner);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let mut lines = vec![
        Line::from(cut(&list_line(v), width)),
        Line::from(cut(&db_line(v), width)),
        Line::from(""),
        Line::styled(
            cut(
                &format!(
                    "  {:<9}{:<18}{:<17}{:<8}status",
                    "radio", "firmware", "holds now", "room"
                ),
                width,
            ),
            bold,
        ),
    ];
    for r in &v.rows {
        for l in row_lines(r, matches!(v.db, Some(Ok(_))), width) {
            lines.push(Line::from(l));
        }
    }
    if v.scan_left > 0 {
        lines.push(Line::from(format!(
            "  looking at {} more radio{}…",
            v.scan_left,
            if v.scan_left == 1 { "" } else { "s" }
        )));
    } else if v.no_cable {
        lines.push(Line::from(
            "  no DM-32 cable found: plug one in and press r",
        ));
    }
    frame.render_widget(Paragraph::new(lines), body);
    frame.render_widget(
        Paragraph::new(foot.into_iter().map(Line::from).collect::<Vec<_>>()),
        foot_area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoNet;

    impl crate::releases::ReleaseSource for NoNet {
        fn family(&self) -> dm32_proto::version::RadioFamily {
            dm32_proto::version::RadioFamily::Fork
        }
        fn list(&self) -> Result<Vec<crate::releases::Release>, String> {
            Err("no network in tests".into())
        }
        fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
            Err(format!("no network in tests: {url}"))
        }
    }

    /// A refusal or failure line naming a backup folder shows its chip UID masked in the status, however wide.
    #[test]
    fn reasons_in_the_status_are_masked() {
        let mut app = App::new(true, Box::new(NoNet));
        let port = "sim:uid=1".to_string();
        app.dmrids.rows.push(Row {
            look: RadioLook {
                port: port.clone(),
                uid: Some([0x0011_aabb, 0x2233_4455, 0x6677_abcd]),
                family: "fork".into(),
                git: "144fc773".into(),
                holds: Some((None, 0)),
                room_pages: Some(10),
                openfw_end: Some(0x00F0_0000),
                refused: None,
            },
            fit: Some(Fit::Fits),
            run: Some(RunState::Checking(None)),
            reasons: Vec::new(),
        });
        batch_msg(
            &mut app,
            BatchMsg::Line {
                port,
                err: true,
                text: "refusing to write: cannot create /d/sim/radios/0011aabb-22334455-6677abcd/backups for the \
                       backup; nothing was sent to the radio"
                    .into(),
            },
        );
        let r = &app.dmrids.rows[0];
        for code in [EXIT_REFUSED, 6] {
            let shown = row_lines(
                &Row {
                    run: done_state(Some(RunState::Rechecking), code, &r.reasons),
                    ..r.clone()
                },
                true,
                200,
            )
            .join("\n");
            assert!(shown.contains("/radios/...ABCD/"), "{shown}");
            assert!(!shown.contains("0011aabb"), "{shown}");
        }
    }

    #[test]
    fn uids_in_text_are_masked() {
        assert_eq!(
            mask_uids("backup is /d/radios/0011aabb-22334455-6677abcd/backups/x.bin"),
            "backup is /d/radios/...ABCD/backups/x.bin"
        );
        assert_eq!(
            mask_uids("no uid here: 1234-5678"),
            "no uid here: 1234-5678"
        );
        assert_eq!(mask_uids("é 0011aabb-22334455-6677abcd"), "é ...ABCD");
    }

    #[test]
    fn long_statuses_break_at_words_and_ports_keep_their_end() {
        assert_eq!(split_at_words("fits", 24), ("fits".to_string(), None));
        assert_eq!(
            split_at_words("failed, write again: no database now", 24),
            (
                "failed, write again: no".to_string(),
                Some("database now".to_string())
            )
        );
        // a break exactly at the width
        assert_eq!(
            split_at_words("abcd efgh", 4),
            ("abcd".to_string(), Some("efgh".to_string()))
        );
        // no space: cut where it must be, never inside a character
        assert_eq!(
            split_at_words("ééééé", 3),
            ("ééé".to_string(), Some("éé".to_string()))
        );
        assert_eq!(cut_left("/dev/cu.usbserial-1420", 8), "…al-1420");
        assert_eq!(cut_left("COM3", 8), "COM3");
        assert_eq!(
            essential("refusing to write: the radio is locked; nothing was sent to the radio"),
            "the radio is locked"
        );
        assert_eq!(short_holds(NO_DATABASE_NOW), "no database now");
        assert_eq!(short_holds("the radio has no database now"), "see the log");
    }

    #[test]
    fn numbers_and_bars() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(1155), "1,155");
        assert_eq!(thousands(318916), "318,916");
        assert_eq!(bar(61, 100, 700), "████░░░ 61%  12m");
        assert_eq!(bar(0, 0, 0), "░░░░░░░ 0%  0m");
        assert_eq!(masked([1, 2, 0x1234_A3F1]), "...A3F1");
    }
}
