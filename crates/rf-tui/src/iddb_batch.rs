//! The DMR ID database written to every connected radio side by side, with one confirmation: what the TUI's DMR IDs
//! tab runs. Each radio gets exactly what `rf-tui iddb write` gives it, its own gates and its own backup, and one
//! radio's refusal, failure or unplug never stops or changes another's run.
//!
//! [`Batch::start`] runs [`iddb_check`] on one thread per port (each thread owns its port) and reports each radio as
//! [`BatchMsg::Checked`]. A radio ready to write hands its plan (its [`Checked`], port still open) back to the batch,
//! because [`confirm_typed`] confirms every plan at once: [`Batch::confirm`] takes the operator's answer, which must be
//! `write N` with N the sum of every ready radio's page writes ([`Batch::total`]), and only then starts one write thread
//! per radio, each running [`iddb_write`] with its own [`crate::gates::iddb::Confirmation`]. Any other answer, or
//! [`Batch::cancel`], drops every plan with nothing written. Every port ends with exactly one [`BatchMsg::Done`],
//! whatever happens (a panic in its thread included).
//!
//! Nothing here asks for the confirmation or reads a terminal: the caller shows the plans' lines ([`BatchMsg::Line`],
//! the CLI's own text, per radio) and passes the answer it got.

use std::any::Any;
use std::collections::HashMap;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::time::Duration;

use dm32_proto::cps::CpsTiming;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::Timing;
use dm32_proto::serial::{OpenError, SerialTransport, open_readonly};
use dm32_proto::transport::Transport;
use dm32_sim::{JournalStep, PowerCut, SimRadio};

use crate::compat::List as KnownGood;
use crate::flash_cmd::{SimSession, sim_session};
use crate::gates::iddb::{
    BackupTarget, CheckOutcome, Checked, IddbEnv, IddbEvent, cancellable, confirm_typed,
    iddb_check, iddb_write,
};
use crate::gates::{EXIT_NOT_CONFIRMED, EXIT_REFUSED, Simulated, WriteEnv};
use crate::iddb_scan::{RadioLook, look};
use crate::safe_write::CommitOps;
use crate::tui::op::EXIT_PANICKED;
use crate::write::Pacing;

/// What one radio's gates came to, before the confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowCheck {
    /// Every gate before the confirmation passed: the plan's page writes (its share of `write N`), and the backup of
    /// the radio's database, already made.
    Ready { writes: usize, backup: PathBuf },
    /// The radio already holds the database: nothing sent, no backup made.
    Holds,
    /// Refused (the reason is in the radio's lines): the exit code `iddb write` would give.
    Refused { code: i32 },
}

/// What a batch tells its caller, each about one radio by its port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchMsg {
    /// A line the radio's run wrote, as the CLI writes it (`err`: its standard error). An empty `port` is the batch's
    /// own line: what the keep-awake said at the confirmation.
    Line {
        port: String,
        err: bool,
        text: String,
    },
    /// What the check or the write is doing ([`IddbEvent`]).
    Event { port: String, event: IddbEvent },
    /// The radio's gates up to the confirmation are done: once per port.
    Checked { port: String, result: RowCheck },
    /// The radio's run ended, with `iddb write`'s exit code: once per port, always last.
    Done { port: String, code: i32 },
}

/// What keeps the computer awake from the confirmation until the last radio's write ends: called once per batch,
/// telling what it did on the writer given; what it returns is dropped when the last write thread ends.
pub type BatchKeepAwake = Box<dyn FnMut(&mut dyn Write) -> Box<dyn Any + Send> + Send>;

/// Each radio's timings: the defaults are `iddb write`'s own ([`IddbEnv`]'s); tests pass short ones.
#[derive(Debug, Clone)]
pub struct BatchTimings {
    pub identify: Timing,
    pub link_timeout: Duration,
    pub read: CpsTiming,
    pub reply_timeout: Duration,
    /// The R reads' length (at most 32768).
    pub read_chunk: u16,
    /// The wait between a failed sector and its retry ([`Pacing`]): a real sleep by default.
    pub pace: fn(Duration),
}

impl Default for BatchTimings {
    fn default() -> Self {
        let e = IddbEnv::default();
        Self {
            identify: e.write.identify.clone(),
            link_timeout: e.write.link_timeout,
            read: e.write.read,
            reply_timeout: e.write.reply_timeout,
            read_chunk: e.read_chunk,
            pace: std::thread::sleep,
        }
    }
}

/// What every radio of a batch shares.
pub struct BatchEnv {
    /// The data dir: each radio's backup goes in its own `radios/<UID>/backups/` under it (a simulated radio's under
    /// its `sim` folder, as the TUI's other simulated runs keep theirs).
    pub data_dir: PathBuf,
    /// The known-good list each radio's access is decided by (the one the TUI holds).
    pub known_good: KnownGood,
    pub keep_awake: BatchKeepAwake,
    pub timings: BatchTimings,
}

/// The simulated radios of a program's life, one per port, so that a look after a batch sees what it wrote. Cheap to
/// clone (the clones share the radios).
#[derive(Clone, Default)]
pub struct SimRadios(Arc<Mutex<HashMap<String, SimSession>>>);

impl SimRadios {
    /// The radio on `port` (a `sim` or `sim:OPTIONS` port), made the first time it is asked for.
    fn session(&self, port: &str) -> Result<SimSession, String> {
        let mut m = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(s) = m.get(port) {
            return Ok(s.clone());
        }
        let s = sim_session(port)?;
        m.insert(port.to_string(), s.clone());
        Ok(s)
    }

    /// A port onto the radio on `port`, behind the read-only guard.
    pub fn open(&self, port: &str) -> Result<ReadOnlyGuard<SimRadio>, OpenError> {
        self.session(port)
            .map(|s| ReadOnlyGuard::new(s.handle().radio()))
            .map_err(OpenError::Other)
    }

    /// Where the radio on `port` keeps its backups: its session's folder under the data dir.
    fn data_dir(&self, data: &Path, port: &str) -> PathBuf {
        match self.session(port) {
            Ok(s) => data.join(s.dir_name()),
            Err(_) => data.to_path_buf(),
        }
    }
}

/// How a batch opens its ports: one transport type for the whole batch.
#[derive(Clone)]
pub enum Opener {
    /// Real serial ports ([`open_readonly`]).
    Serial,
    /// Simulated radios, kept for as long as the [`SimRadios`] are.
    Sim(SimRadios),
    /// [`Opener::Sim`], with the power of the radio on `port` cut during its `writes + 1`th sector rewrite (counted
    /// over the radio's life, so a radio not written before): a radio unplugged mid-write. Tests only.
    #[doc(hidden)]
    SimCutAfter {
        radios: SimRadios,
        port: String,
        writes: u32,
    },
}

impl Opener {
    /// A read-only look at the radio on `port` ([`look`]), opened as a batch would open it.
    pub fn look(&self, port: &str, known_good: &KnownGood, timeout: Duration) -> RadioLook {
        match self {
            Opener::Serial => look(open_readonly, port, known_good, timeout),
            Opener::Sim(r) | Opener::SimCutAfter { radios: r, .. } => {
                look(|p| r.open(p), port, known_good, timeout)
            }
        }
    }
}

/// A port's opener, shared by the batch's threads.
type Open<T> = Arc<dyn Fn(&str) -> Result<ReadOnlyGuard<T>, OpenError> + Send + Sync>;

/// Writes the DMR ID database to several radios side by side: see the module's doc.
pub struct Batch {
    run: Box<dyn Run>,
    stop: Arc<AtomicBool>,
}

impl Batch {
    /// Check every radio on `ports` against the database file `db`, one thread per port, reporting on `tx`. Each port
    /// gets one [`BatchMsg::Checked`]; a radio that holds the database or is refused gets its [`BatchMsg::Done`] at
    /// once, a ready one after [`confirm`](Self::confirm) or [`cancel`](Self::cancel).
    pub fn start(
        ports: Vec<String>,
        db: PathBuf,
        opener: Opener,
        env: BatchEnv,
        tx: mpsc::Sender<BatchMsg>,
    ) -> Batch {
        let stop = Arc::new(AtomicBool::new(false));
        let run: Box<dyn Run> = match opener {
            Opener::Serial => {
                let data = env.data_dir.clone();
                Box::new(Writes::<SerialTransport>::start(
                    ports,
                    &db,
                    Arc::new(open_readonly),
                    &|_| data.clone(),
                    env,
                    tx,
                    &stop,
                ))
            }
            Opener::Sim(radios) => sim_run(radios, ports, &db, env, tx, &stop),
            Opener::SimCutAfter {
                radios,
                port,
                writes,
            } => {
                if let Ok(s) = radios.session(&port) {
                    s.handle().power_cut_at(Some(PowerCut {
                        step: JournalStep::EraseTarget,
                        nth_sector: writes + 1,
                    }));
                }
                sim_run(radios, ports, &db, env, tx, &stop)
            }
        };
        Batch { run, stop }
    }

    /// The N of `write N`: the sum of every ready radio's page writes. Waits until every port has been checked (the
    /// caller asks once it has seen every [`BatchMsg::Checked`], so it does not wait then).
    pub fn total(&self) -> usize {
        self.run.total()
    }

    /// The operator's answer for every ready radio at once. `write N`, N the [`total`](Self::total): each ready radio
    /// is written on its own thread and ends with its [`BatchMsg::Done`]. Any other answer: nothing is written, every
    /// ready radio ends with [`EXIT_NOT_CONFIRMED`], and `Err` says why. `Err` too, with nothing written, when there is
    /// no radio to write, the batch was already answered or cancelled, or [`stop`](Self::stop) came first.
    pub fn confirm(&mut self, answer: &str) -> Result<(), String> {
        self.run.confirm(answer, &self.stop)
    }

    /// The operator backed out: nothing is written, and every ready radio (and any still being checked) ends with
    /// [`EXIT_NOT_CONFIRMED`]. Does nothing once the batch was answered.
    pub fn cancel(&mut self) {
        self.run.cancel();
    }

    /// Stop every radio's write at its next page (as Ctrl-C stops `iddb write`); each then says what its radio holds.
    /// A radio still being checked, or re-read after the confirmation, stops at its next read chunk or page with
    /// nothing sent ([`crate::gates::iddb::cancellable`]). Before the confirmation, it makes
    /// [`confirm`](Self::confirm) write nothing.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for Batch {
    /// A batch dropped unanswered writes nothing: as [`Batch::cancel`].
    fn drop(&mut self) {
        self.run.cancel();
    }
}

fn sim_run(
    radios: SimRadios,
    ports: Vec<String>,
    db: &Path,
    env: BatchEnv,
    tx: mpsc::Sender<BatchMsg>,
    stop: &Arc<AtomicBool>,
) -> Box<dyn Run> {
    let data = env.data_dir.clone();
    let dirs = radios.clone();
    Box::new(Writes::<SimRadio>::start(
        ports,
        db,
        Arc::new(move |p: &str| radios.open(p)),
        &|p| dirs.data_dir(&data, p),
        env,
        tx,
        stop,
    ))
}

/// A batch over one transport type, behind [`Batch`].
trait Run: Send {
    fn total(&self) -> usize;
    fn confirm(&mut self, answer: &str, stop: &AtomicBool) -> Result<(), String>;
    fn cancel(&mut self);
}

/// Whether the batch still waits for its answer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Waiting,
    /// Answered (rightly or not) or cancelled: no plan is taken any more.
    Over,
}

/// What the check threads hand back, under one lock: a plan enters `plans` only while the batch waits, so a plan
/// checked after a cancel is dropped by its own thread.
struct State<T: Transport> {
    phase: Phase,
    plans: Vec<(String, Checked<T>)>,
    reported: usize,
}

struct Shared<T: Transport> {
    state: Mutex<State<T>>,
    reported: Condvar,
}

impl<T: Transport> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// What every thread of a batch needs.
struct Ctx {
    tx: mpsc::Sender<BatchMsg>,
    timings: BatchTimings,
    known_good: KnownGood,
    stop: Arc<AtomicBool>,
}

impl Ctx {
    fn send(&self, m: BatchMsg) {
        // a caller that went away no longer reads: the runs go on to their end regardless
        let _ = self.tx.send(m);
    }

    fn line(&self, port: &str, text: String) {
        self.send(BatchMsg::Line {
            port: port.to_string(),
            err: true,
            text,
        });
    }

    fn done(&self, port: &str, code: i32) {
        self.send(BatchMsg::Done {
            port: port.to_string(),
            code,
        });
    }

    /// One radio's environment: `iddb write`'s, with the batch's stop flag between pages, its events on the channel,
    /// and no keep-awake of its own (the batch holds one for every radio).
    fn iddb_env(&self, port: &str) -> IddbEnv<'static> {
        let t = &self.timings;
        let stop = Arc::clone(&self.stop);
        let tx = self.tx.clone();
        let port = port.to_string();
        IddbEnv {
            write: WriteEnv {
                identify: t.identify.clone(),
                link_timeout: t.link_timeout,
                read: t.read,
                reply_timeout: t.reply_timeout,
                pacing: Pacing {
                    delay: Box::new(t.pace),
                },
                commit_ops: CommitOps::real(),
                data_dir: None,
                keep_awake: Box::new(|_| Box::new(())),
                known_good: self.known_good.clone(),
            },
            read_chunk: t.read_chunk,
            arm_stop: Box::new(|| Ok(())),
            stop: Box::new(move || stop.load(Ordering::SeqCst)),
            events: Box::new(move |event| {
                let _ = tx.send(BatchMsg::Event {
                    port: port.clone(),
                    event,
                });
            }),
        }
    }

    fn lines(&self, port: &str, err: bool) -> Lines {
        Lines {
            port: port.to_string(),
            err,
            buf: Vec::new(),
            tx: self.tx.clone(),
        }
    }
}

/// The keep-awake's hold, dropped when the last write thread ends.
struct Awake {
    left: AtomicUsize,
    hold: Mutex<Option<Box<dyn Any + Send>>>,
}

/// One write thread's share of [`Awake`]: the last one dropped releases the hold.
struct Release(Arc<Awake>);

impl Drop for Release {
    fn drop(&mut self) {
        if self.0.left.fetch_sub(1, Ordering::SeqCst) == 1 {
            let hold = self
                .0
                .hold
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            drop(hold);
        }
    }
}

struct Writes<T: Transport> {
    shared: Arc<Shared<T>>,
    ports: usize,
    ctx: Arc<Ctx>,
    keep_awake: BatchKeepAwake,
}

impl<T: Transport + Simulated + Send + 'static> Writes<T> {
    fn start(
        ports: Vec<String>,
        db: &Path,
        open: Open<T>,
        data_dir: &dyn Fn(&str) -> PathBuf,
        env: BatchEnv,
        tx: mpsc::Sender<BatchMsg>,
        stop: &Arc<AtomicBool>,
    ) -> Self {
        let BatchEnv {
            known_good,
            keep_awake,
            timings,
            ..
        } = env;
        let ctx = Arc::new(Ctx {
            tx,
            timings,
            known_good,
            stop: Arc::clone(stop),
        });
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                phase: Phase::Waiting,
                plans: Vec::new(),
                reported: 0,
            }),
            reported: Condvar::new(),
        });
        let run = Self {
            shared: Arc::clone(&shared),
            ports: ports.len(),
            ctx: Arc::clone(&ctx),
            keep_awake,
        };
        let pages = match crate::iddb_cmd::load_db(db) {
            Ok(p) => Arc::new(p),
            Err(e) => {
                // no radio is opened: each is refused as `iddb write` refuses the file
                for port in &ports {
                    report(&ctx, &shared, port, Err((EXIT_REFUSED, e.clone())));
                }
                return run;
            }
        };
        let db = Arc::new(db.to_path_buf());
        for port in ports {
            let backup = BackupTarget::Radio(data_dir(&port));
            let (ctx2, shared2, open, pages, db, p) = (
                Arc::clone(&ctx),
                Arc::clone(&shared),
                Arc::clone(&open),
                Arc::clone(&pages),
                Arc::clone(&db),
                port.clone(),
            );
            let spawned = std::thread::Builder::new()
                .name(format!("iddb check {port}"))
                .spawn(move || {
                    let got = catch_unwind(AssertUnwindSafe(|| {
                        let mut env = ctx2.iddb_env(&p);
                        let (mut out, mut err) = (ctx2.lines(&p, false), ctx2.lines(&p, true));
                        // the default backup target only (never a given path): its freedom is checked by the gate;
                        // the batch's stop ends the check's read at its next chunk, before any backup
                        cancellable(Arc::clone(&ctx2.stop), || {
                            iddb_check(
                                |port| open(port),
                                &p,
                                &pages,
                                &db,
                                &backup,
                                false,
                                &mut env,
                                &mut out,
                                &mut err,
                            )
                        })
                    }));
                    report(
                        &ctx2,
                        &shared2,
                        &p,
                        got.map_err(|e| {
                            (
                                EXIT_PANICKED,
                                format!("the check panicked: {}", panic_text(&e)),
                            )
                        }),
                    );
                });
            if let Err(e) = spawned {
                report(
                    &ctx,
                    &shared,
                    &port,
                    Err((
                        EXIT_REFUSED,
                        format!("cannot start the radio's thread: {e}"),
                    )),
                );
            }
        }
        run
    }

    /// Every port's report, the state locked.
    fn all_reported(&self) -> MutexGuard<'_, State<T>> {
        let mut st = self.shared.lock();
        while st.reported < self.ports {
            st = self
                .shared
                .reported
                .wait(st)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        st
    }

    /// Every plan dropped unwritten, each radio told why and done with [`EXIT_NOT_CONFIRMED`].
    fn drop_plans(&self, plans: Vec<(String, Checked<T>)>, why: &str) {
        for (port, plan) in plans {
            drop(plan);
            self.ctx.line(&port, why.to_string());
            self.ctx.done(&port, EXIT_NOT_CONFIRMED);
        }
    }
}

/// A check thread's end: its row, and its plan handed to the batch (or dropped, with its `Done`, when the batch no
/// longer waits). `Err`: refused without a check, its exit code and why (said on the radio's lines).
fn report<T: Transport>(
    ctx: &Ctx,
    shared: &Shared<T>,
    port: &str,
    got: Result<CheckOutcome<T>, (i32, String)>,
) {
    let (row, plan) = match got {
        Ok(CheckOutcome::Ready(c)) => (
            RowCheck::Ready {
                writes: c.writes(),
                backup: c.backup().to_path_buf(),
            },
            Some(c),
        ),
        Ok(CheckOutcome::Holds) => (RowCheck::Holds, None),
        Ok(CheckOutcome::Refused(code)) => (RowCheck::Refused { code }, None),
        Err((code, e)) => {
            ctx.line(
                port,
                format!("refusing to write: {e}; nothing was sent to the radio"),
            );
            (RowCheck::Refused { code }, None)
        }
    };
    let mut st = shared.lock();
    st.reported += 1;
    let done = match (plan, st.phase) {
        (Some(c), Phase::Waiting) => {
            st.plans.push((port.to_string(), c));
            None
        }
        (Some(c), Phase::Over) => {
            drop(c);
            Some(EXIT_NOT_CONFIRMED)
        }
        (None, _) => Some(match row {
            RowCheck::Refused { code } => code,
            _ => 0,
        }),
    };
    // sent under the lock: a cancel's `Done` for this port can only follow its `Checked`
    ctx.send(BatchMsg::Checked {
        port: port.to_string(),
        result: row,
    });
    if let Some(code) = done {
        if code == EXIT_NOT_CONFIRMED {
            ctx.line(port, CANCELLED.to_string());
        }
        ctx.done(port, code);
    }
    drop(st);
    shared.reported.notify_all();
}

/// Said to a ready radio when the batch was cancelled.
const CANCELLED: &str = "cancelled: not confirmed, nothing was sent";

fn panic_text(e: &Box<dyn Any + Send>) -> String {
    e.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| e.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".into())
}

impl<T: Transport + Simulated + Send + 'static> Run for Writes<T> {
    fn total(&self) -> usize {
        self.all_reported()
            .plans
            .iter()
            .map(|(_, c)| c.writes())
            .sum()
    }

    fn confirm(&mut self, answer: &str, stop: &AtomicBool) -> Result<(), String> {
        let plans = {
            let mut st = self.all_reported();
            if st.phase != Phase::Waiting {
                return Err("the batch was already answered or cancelled: nothing was sent".into());
            }
            st.phase = Phase::Over;
            std::mem::take(&mut st.plans)
        };
        if plans.is_empty() {
            return Err("no radio to write: nothing was sent".into());
        }
        if stop.load(Ordering::SeqCst) {
            let why = "stopped before the confirmation: not confirmed, nothing was sent";
            self.drop_plans(plans, why);
            return Err(why.into());
        }
        let total: usize = plans.iter().map(|(_, c)| c.writes()).sum();
        let refs: Vec<&Checked<T>> = plans.iter().map(|(_, c)| c).collect();
        let Some(oks) = confirm_typed(&refs, answer) else {
            let why =
                format!("the answer was not `write {total}`: not confirmed, nothing was sent");
            self.drop_plans(plans, &why);
            return Err(why);
        };
        drop(refs);
        // one hold for every radio, from here until the last write thread ends
        let hold = {
            let mut said = self.ctx.lines("", true);
            (self.keep_awake)(&mut said)
        };
        let awake = Arc::new(Awake {
            left: AtomicUsize::new(plans.len()),
            hold: Mutex::new(Some(hold)),
        });
        for ((port, plan), ok) in plans.into_iter().zip(oks) {
            let release = Release(Arc::clone(&awake));
            let (ctx, p) = (Arc::clone(&self.ctx), port.clone());
            let spawned = std::thread::Builder::new()
                .name(format!("iddb write {port}"))
                .spawn(move || {
                    let code = catch_unwind(AssertUnwindSafe(|| {
                        let mut env = ctx.iddb_env(&p);
                        let (mut out, mut err) = (ctx.lines(&p, false), ctx.lines(&p, true));
                        // the stop ends the re-read before the write at its next page; the write, between pages
                        cancellable(Arc::clone(&ctx.stop), || {
                            iddb_write(plan, ok, &mut env, &mut out, &mut err)
                        })
                    }))
                    .unwrap_or_else(|e| {
                        ctx.line(&p, format!("the write panicked: {}", panic_text(&e)));
                        EXIT_PANICKED
                    });
                    // the last radio's hold released before its `Done`
                    drop(release);
                    ctx.done(&p, code);
                });
            if let Err(e) = spawned {
                // the closure (its plan, its confirmation and its share of the hold) is dropped unrun
                self.ctx.line(
                    &port,
                    format!(
                        "refusing to write: cannot start the radio's thread ({e}); nothing was sent to the radio"
                    ),
                );
                self.ctx.done(&port, EXIT_REFUSED);
            }
        }
        Ok(())
    }

    fn cancel(&mut self) {
        let plans = {
            let mut st = self.shared.lock();
            if st.phase != Phase::Waiting {
                return;
            }
            st.phase = Phase::Over;
            std::mem::take(&mut st.plans)
        };
        self.drop_plans(plans, CANCELLED);
    }
}

/// A radio's `out` or `err` as [`BatchMsg::Line`]s: one per `\n`, and a last line without one sent when dropped.
struct Lines {
    port: String,
    err: bool,
    buf: Vec<u8>,
    tx: mpsc::Sender<BatchMsg>,
}

impl Lines {
    fn send(&mut self, line: &[u8]) {
        let _ = self.tx.send(BatchMsg::Line {
            port: self.port.clone(),
            err: self.err,
            text: String::from_utf8_lossy(line).into_owned(),
        });
    }
}

impl Write for Lines {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(b);
        while let Some(i) = self.buf.iter().position(|&c| c == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            self.send(&line[..i]);
        }
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for Lines {
    fn drop(&mut self) {
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            self.send(&rest);
        }
    }
}

const _: () = {
    // the plans and their ports move between threads
    const fn send<T: Send>() {}
    send::<Checked<SerialTransport>>();
    send::<Checked<SimRadio>>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_on_newlines_and_the_rest_is_sent_at_the_end() {
        let (tx, rx) = mpsc::channel();
        {
            let mut l = Lines {
                port: "p".into(),
                err: true,
                buf: Vec::new(),
                tx,
            };
            let _ = write!(l, "one\ntw");
            let _ = write!(l, "o\n\nthree");
        }
        let got: Vec<String> = rx
            .try_iter()
            .map(|m| match m {
                BatchMsg::Line { port, err, text } => {
                    assert!(port == "p" && err);
                    text
                }
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(got, ["one", "two", "", "three"]);
    }
}
