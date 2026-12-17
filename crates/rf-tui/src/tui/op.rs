//! A flash or codeplug operation on a worker thread (stage 7b, spec §3.1; stage 8a1 §5.2): the CLI's own `flash`
//! command ([`flash_cmd::run_with`](crate::flash_cmd::run_with), or [`run_with_session`](crate::flash_cmd::run_with_session)
//! on the TUI's `--sim` radio) or `codeplug read` / `codeplug write` ([`codeplug_cmd::run_with`], or
//! [`codeplug_cmd::run_with_session`] on the same radio), with its output streamed to the UI line by line and its
//! questions (a typed word, the boot ROM's Enter) answered from the UI's input line. Nothing here decides anything a gate decides: the answer is
//! handed to the gate exactly as typed plus `\n`, and end of input (Esc) is what the gates already take as no answer.
//!
//! The worker's writers split on `\n`: each line is one [`OpEvent::Out`] (stdout) or [`OpEvent::Err`] (stderr). A
//! prompt written without a newline is sent as its own line when the reader is about to wait for an answer (and the
//! newline that later ends it is not a second, empty line). The reader sends [`OpEvent::WantsInput`] each time it is
//! read with its buffer empty and the input not ended, then waits for [`Op::answer`] or [`Op::cancel_input`].

use std::cell::RefCell;
use std::io::{self, BufRead, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};

use dm32_proto::ports::PortInfo;

use crate::app::connect_port;
use crate::codeplug_cmd::{self, CodeplugCmd, CodeplugDone, CodeplugIo, codeplug_readable};
use crate::flash_cmd::{self, FlashCmd, FlashIo, SimSession};
use crate::gates::flash::Flashed;
use crate::radio_search::{self, Found};

/// The name of the worker thread (see [`quiet_worker_panics`]).
pub const WORKER_THREAD: &str = "dm32-flash-op";
/// The name of the release list / download worker (`tui::picker`; see [`quiet_worker_panics`]).
pub const NET_THREAD: &str = "dm32-net";
/// The name of the identify-after-an-operation worker (`App::refresh_identity`; see [`quiet_worker_panics`]).
pub const IDENTIFY_THREAD: &str = "dm32-identify";

/// Wrap the current panic hook so a panic on one of the TUI's workers ([`WORKER_THREAD`], [`NET_THREAD`],
/// [`IDENTIFY_THREAD`]) prints nothing. While the TUI owns the terminal a message written to stderr would garble the
/// alternate screen, and ratatui's hook would restore the terminal while the app keeps running. Each worker's failure
/// still reaches the UI: the flash worker catches its own panic and streams its payload as an [`OpEvent::Err`] line
/// (so it lands in the log), then `Done` with [`EXIT_PANICKED`]; the network and identify workers' channels
/// disconnect, which the app reports (a message and a log line; the error screen). Panics on any other thread still
/// reach the previous hook (ratatui's, which restores the terminal first).
pub fn quiet_worker_panics() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !is_quiet_worker(std::thread::current().name()) {
            prev(info);
        }
    }));
}

/// Whether a thread of this name is one of the workers [`quiet_worker_panics`] silences.
pub fn is_quiet_worker(name: Option<&str>) -> bool {
    matches!(name, Some(WORKER_THREAD | NET_THREAD | IDENTIFY_THREAD))
}

/// The line [`OpCmd::FindRadio`] streams before it probes `port`.
pub fn looking_for(port: &str) -> String {
    format!("looking for a radio on {port}")
}

/// The exit code of an operation whose worker panicked (Rust's own for a panicking process): no gate's meaning.
pub const EXIT_PANICKED: i32 = 101;

/// What a running operation tells the UI, in order; [`OpEvent::Done`] is the last.
#[derive(Debug)]
pub enum OpEvent {
    /// A stdout line (no newline).
    Out(String),
    /// A stderr line (no newline): the prompts, the boot ROM's instructions, the errors.
    Err(String),
    /// The operation waits for an answer: [`Op::answer`] or [`Op::cancel_input`].
    WantsInput,
    /// The gate's outcome.
    Done(OpDone),
}

/// What an operation runs: a `flash` command, `codeplug read` / `codeplug write`, or the search for a radio whose
/// codeplug can be read.
pub enum OpCmd {
    Flash(FlashCmd),
    Codeplug(CodeplugCmd),
    /// [`radio_search::search`] over these ports, each probed with [`connect_port`] (the read-only guard and identify,
    /// nothing else) and judged by [`codeplug_readable`]; each port tried is streamed as a stdout line,
    /// `looking for a radio on <port>`.
    FindRadio(Vec<PortInfo>),
}

/// How an operation ended, by its kind.
#[derive(Debug)]
pub enum OpDone {
    /// A flash command's: exit code, bundle, plan, report (boxed: much larger than a codeplug command's).
    Flash(Box<Flashed>),
    /// A codeplug command's: exit code and, for a write, its outcome.
    Codeplug(CodeplugDone),
    /// The search's: the radios found, the cable ports that gave none and why, the other adapters.
    FindRadio(Found),
}

/// One command running on its own thread. Dropping it ends the input (a pending question reads end of input);
/// the operation still runs to its end.
pub struct Op {
    pub events: Receiver<OpEvent>,
    answers: Sender<Option<String>>,
}

impl Op {
    /// Start `cmd` on a worker: on the session's radio when `session` is `Some` (the TUI's `--sim`), else as the CLI
    /// would (a real port through gate 0, or a fresh simulated radio for `--port sim`). The boot ROM's wait prints
    /// the time left (`rom_countdown`). The data dir is the default one under `HOME`.
    pub fn start(cmd: OpCmd, session: Option<SimSession>) -> Op {
        Self::start_in(cmd, session, None)
    }

    /// [`Op::start`] with the data dir given (`None`: the default): for tests (and the TUI's own, which keep the real
    /// data dir out of them).
    pub fn start_in(cmd: OpCmd, session: Option<SimSession>, dir: Option<PathBuf>) -> Op {
        Self::start_with(cmd, session, dir, crate::compat::embedded_list())
    }

    /// [`Op::start_in`] with the known-good list a codeplug write decides its access by (the TUI's current one).
    pub fn start_with(
        cmd: OpCmd,
        session: Option<SimSession>,
        dir: Option<PathBuf>,
        list: crate::compat::List,
    ) -> Op {
        let (events, events_rx) = mpsc::channel();
        let (answers, answers_rx) = mpsc::channel();
        std::thread::Builder::new()
            .name(WORKER_THREAD.into())
            .spawn(move || work(cmd, session, dir, list, events, answers_rx))
            .expect("the operation's thread could not be started");
        Op {
            events: events_rx,
            answers,
        }
    }

    /// Answer the question: `line` and a newline, exactly as given (no trimming, no case change; the gate judges it).
    pub fn answer(&self, line: String) {
        let _ = self.answers.send(Some(line + "\n"));
    }

    /// End of input (Esc on the input line): the reader returns `Ok(0)` from now on. At a typed word that is a dry
    /// run (nothing written); at a real port's boot ROM Enter a refusal.
    pub fn cancel_input(&self) {
        let _ = self.answers.send(None);
    }
}

fn work(
    cmd: OpCmd,
    session: Option<SimSession>,
    dir: Option<PathBuf>,
    list: crate::compat::List,
    events: Sender<OpEvent>,
    answers: Receiver<Option<String>>,
) {
    let (mut out, mut err, mut reader) = pipes(events.clone(), answers);
    let panicked = match &cmd {
        OpCmd::Flash(_) => OpDone::Flash(Box::new(Flashed::code(EXIT_PANICKED))),
        OpCmd::Codeplug(c) => OpDone::Codeplug(CodeplugDone {
            code: EXIT_PANICKED,
            // a write's outcome is always given: one that panicked came to nothing the editor may count on
            outcome: matches!(c, CodeplugCmd::Write(_))
                .then_some(crate::codeplug_cmd::WriteOutcome::Refused),
        }),
        OpCmd::FindRadio(_) => OpDone::FindRadio(Found::default()),
    };
    let ran = catch_unwind(AssertUnwindSafe(|| match cmd {
        OpCmd::Flash(cmd) => {
            let io = FlashIo {
                confirm: &mut reader,
                out: &mut out,
                err: &mut err,
                rom_countdown: true,
            };
            OpDone::Flash(Box::new(match &session {
                Some(s) => flash_cmd::run_with_session_in(cmd, io, s, dir),
                None => flash_cmd::run_with_in(cmd, io, dir),
            }))
        }
        OpCmd::Codeplug(cmd) => {
            let io = CodeplugIo {
                confirm: &mut reader,
                out: &mut out,
                err: &mut err,
            };
            OpDone::Codeplug(match &session {
                Some(s) => codeplug_cmd::run_with_session_in(cmd, io, s, dir, list),
                None => codeplug_cmd::run_with_in(cmd, io, dir, list),
            })
        }
        OpCmd::FindRadio(ports) => {
            let mut trying = |port: &str| {
                let _ = writeln!(out, "{}", looking_for(port));
            };
            OpDone::FindRadio(radio_search::search(
                &ports,
                &mut |port: &str| connect_port(port),
                &codeplug_readable,
                &mut trying,
            ))
        }
    }));
    // a last line with no newline is still a line
    out.finish();
    err.finish();
    let f = ran.unwrap_or_else(|p| {
        let why = p
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let _ = events.send(OpEvent::Err(format!(
            "the operation stopped on an internal error: {why}"
        )));
        panicked
    });
    let _ = events.send(OpEvent::Done(f));
}

/// A writer's unfinished line, shared with the reader so a prompt can be sent before it waits.
#[derive(Default)]
struct Pending {
    line: Vec<u8>,
    /// The line was just sent unfinished (a prompt): the newline that ends it is not a line of its own.
    flushed: bool,
}

/// stdout or stderr of the operation: one event per line.
struct LineWriter {
    pending: Rc<RefCell<Pending>>,
    events: Sender<OpEvent>,
    stderr: bool,
}

fn event(stderr: bool, line: &[u8]) -> OpEvent {
    let l = String::from_utf8_lossy(line).into_owned();
    if stderr {
        OpEvent::Err(l)
    } else {
        OpEvent::Out(l)
    }
}

impl LineWriter {
    /// Send what is pending as a line, if anything is.
    fn finish(&mut self) {
        flush_partial(&self.pending, &self.events, self.stderr);
    }
}

impl Write for LineWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut p = self.pending.borrow_mut();
        for &b in buf {
            if b == b'\n' {
                let line = std::mem::take(&mut p.line);
                if !(line.is_empty() && p.flushed) {
                    let _ = self.events.send(event(self.stderr, &line));
                }
            } else {
                p.line.push(b);
            }
            p.flushed = false;
        }
        Ok(buf.len())
    }

    /// Nothing: a partial line is sent only when the reader is about to wait (a prompt), or at the end.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn flush_partial(pending: &RefCell<Pending>, events: &Sender<OpEvent>, stderr: bool) {
    let mut p = pending.borrow_mut();
    if !p.line.is_empty() {
        let line = std::mem::take(&mut p.line);
        let _ = events.send(event(stderr, &line));
        p.flushed = true;
    }
}

/// The confirmation reader: the UI's answers, one at a time.
struct ChanReader {
    answers: Receiver<Option<String>>,
    buf: Vec<u8>,
    pos: usize,
    /// End of input: `Ok(0)` from now on.
    ended: bool,
    events: Sender<OpEvent>,
    out: Rc<RefCell<Pending>>,
    err: Rc<RefCell<Pending>>,
}

impl BufRead for ChanReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.pos >= self.buf.len() && !self.ended {
            // about to wait: what was asked (a prompt with no newline) goes out first
            flush_partial(&self.out, &self.events, false);
            flush_partial(&self.err, &self.events, true);
            let _ = self.events.send(OpEvent::WantsInput);
            self.pos = 0;
            match self.answers.recv() {
                Ok(Some(a)) => self.buf = a.into_bytes(),
                // Esc, or the UI gone
                Ok(None) | Err(_) => {
                    self.ended = true;
                    self.buf.clear();
                }
            }
        }
        Ok(&self.buf[self.pos.min(self.buf.len())..])
    }

    fn consume(&mut self, n: usize) {
        self.pos = (self.pos + n).min(self.buf.len());
    }
}

impl Read for ChanReader {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = {
            let a = self.fill_buf()?;
            let n = a.len().min(b.len());
            b[..n].copy_from_slice(&a[..n]);
            n
        };
        self.consume(n);
        Ok(n)
    }
}

/// The operation's stdout, stderr and confirmation reader over the two channels.
fn pipes(
    events: Sender<OpEvent>,
    answers: Receiver<Option<String>>,
) -> (LineWriter, LineWriter, ChanReader) {
    let (o, e) = (Rc::default(), Rc::default());
    let out = LineWriter {
        pending: Rc::clone(&o),
        events: events.clone(),
        stderr: false,
    };
    let err = LineWriter {
        pending: Rc::clone(&e),
        events: events.clone(),
        stderr: true,
    };
    let reader = ChanReader {
        answers,
        buf: Vec::new(),
        pos: 0,
        ended: false,
        events,
        out: o,
        err: e,
    };
    (out, err, reader)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::{Duration, Instant};

    use clap::Parser;
    use dm32_sim::synthetic_app;

    use super::*;
    use crate::flash_cmd::{
        BackupArgs, CheckArgs, FlashCmd, RecoverArgs, RestoreArgs, SimSession, VerifyArgs,
        WriteArgs, sim_session,
    };
    use crate::gates::EXIT_NOT_CONFIRMED;
    use crate::gates::flash::Flashed;

    /// How long one operation may take before the test fails instead of hanging.
    const LIMIT: Duration = Duration::from_secs(120);

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(name: &str) -> Scratch {
        let d = std::env::temp_dir().join(format!("dm32-op-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Scratch(d)
    }

    fn image(dir: &Path, seed: u32) -> PathBuf {
        let p = dir.join("fw.bin");
        std::fs::write(&p, synthetic_app("deadbee1", 0x8000, seed)).unwrap();
        p
    }

    fn backup_args() -> BackupArgs {
        BackupArgs {
            port: "sim".into(),
            any_cable: false,
            data_flash: false,
            via_rom: false,
            slow_cable: false,
            out: None,
        }
    }

    fn write_args(img: &Path) -> WriteArgs {
        WriteArgs {
            port: "sim".into(),
            any_cable: false,
            image: img.to_path_buf(),
            slow_cable: false,
            manifest: None,
            backup: true,
            use_backup: None,
            data_flash: false,
            dry_run: false,
            yes: false,
            expect_plan: None,
            accept_clear_transmit: false,
        }
    }

    /// What an operation streamed (every event but `Done`, in order), its outcome, and how often it asked.
    struct Ran {
        events: Vec<OpEvent>,
        done: OpDone,
        asked: usize,
    }

    impl Ran {
        /// A flash command's outcome.
        fn f(&self) -> &Flashed {
            match &self.done {
                OpDone::Flash(f) => f,
                other => panic!("not a flash outcome: {other:?}"),
            }
        }

        /// The streamed lines, stderr's marked `! `.
        fn log(&self) -> String {
            let mut s = String::new();
            for e in &self.events {
                match e {
                    OpEvent::Out(l) => s.push_str(&format!("{l}\n")),
                    OpEvent::Err(l) => s.push_str(&format!("! {l}\n")),
                    OpEvent::WantsInput => s.push_str("<wants input>\n"),
                    OpEvent::Done(_) => unreachable!(),
                }
            }
            s
        }
    }

    impl std::fmt::Debug for Ran {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let code = match &self.done {
                OpDone::Flash(f) => f.code,
                OpDone::Codeplug(c) => c.code,
                OpDone::FindRadio(_) => 0,
            };
            write!(f, "code {code}\n{}", self.log())
        }
    }

    /// Run `op` to `Done` (or fail after [`LIMIT`]); `on_input` is called at each `WantsInput` with what was streamed
    /// so far.
    fn drive(op: Op, mut on_input: impl FnMut(&Op, &[OpEvent])) -> Ran {
        let until = Instant::now() + LIMIT;
        let mut events = Vec::new();
        let mut asked = 0;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match op.events.recv_timeout(left) {
                Ok(OpEvent::Done(done)) => {
                    return Ran {
                        events,
                        done,
                        asked,
                    };
                }
                Ok(OpEvent::WantsInput) => {
                    asked += 1;
                    events.push(OpEvent::WantsInput);
                    on_input(&op, &events);
                }
                Ok(e) => events.push(e),
                Err(RecvTimeoutError::Timeout) => {
                    panic!("no Done within {LIMIT:?}; streamed so far:\n{events:?}")
                }
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("the worker went away without Done; streamed:\n{events:?}")
                }
            }
        }
    }

    /// The `write N` the gate asks for, from the streamed prompt ("Type `write N` (...)").
    fn typed_word(events: &[OpEvent]) -> Option<String> {
        events.iter().rev().find_map(|e| match e {
            OpEvent::Out(l) | OpEvent::Err(l) => {
                let rest = l.split("Type `write ").nth(1)?;
                let n = rest.split('`').next()?;
                n.parse::<usize>().ok().map(|n| format!("write {n}"))
            }
            _ => None,
        })
    }

    fn start(cmd: FlashCmd, session: Option<SimSession>, dir: &Path) -> Op {
        Op::start_in(OpCmd::Flash(cmd), session, Some(dir.to_path_buf()))
    }

    #[test]
    fn op_backup_streams_lines_then_done() {
        let d = scratch("backup");
        let r = drive(
            start(FlashCmd::Backup(backup_args()), None, &d.0),
            |_, _| panic!("a backup asks nothing"),
        );
        assert_eq!(r.f().code, 0, "{r:?}");
        assert!(
            r.events
                .iter()
                .any(|e| matches!(e, OpEvent::Out(l) if l.contains("backup saved:"))),
            "{r:?}"
        );
        assert!(r.f().bundle.is_some(), "{r:?}");
    }

    /// The typed word goes to the gate as typed: a wrong one is exit 5 and nothing written; the word the plan asked
    /// for writes. On one session (the TUI's `--sim`) or a fresh radio per command (plain `--port sim`).
    fn typed_answer(session: Option<SimSession>, name: &str) {
        let d = scratch(name);
        let img = image(&d.0, 7);
        let cmd = FlashCmd::Write(write_args(&img));
        let r = drive(start(cmd.clone(), session.clone(), &d.0), |op, _| {
            op.answer("write 999".into())
        });
        assert_eq!(r.f().code, EXIT_NOT_CONFIRMED, "{r:?}");
        assert!(r.f().report.is_none(), "{r:?}");
        assert_eq!(r.asked, 1, "{r:?}");
        let mut word = None;
        let r = drive(start(cmd, session, &d.0), |op, ev| {
            let w = typed_word(ev).unwrap_or_else(|| panic!("no `write N` asked:\n{ev:?}"));
            word = Some(w.clone());
            op.answer(w)
        });
        assert!(word.is_some(), "{r:?}");
        assert!(r.f().report.is_some(), "written with {word:?}: {r:?}");
    }

    #[test]
    fn typed_answer_is_verbatim() {
        typed_answer(Some(sim_session("sim").unwrap()), "typed-session");
    }

    #[test]
    fn typed_answer_is_verbatim_fresh_sim() {
        typed_answer(None, "typed-fresh");
    }

    /// Esc at the typed word: end of input, which the gate takes as no answer (a dry run, exit 0, nothing written).
    #[test]
    fn cancel_input_writes_nothing() {
        let d = scratch("cancel");
        let s = sim_session("sim").unwrap();
        let before = s.handle().program_flash();
        let cmd = FlashCmd::Write(write_args(&image(&d.0, 8)));
        let r = drive(start(cmd, Some(s.clone()), &d.0), |op, _| op.cancel_input());
        assert_eq!(r.f().code, 0, "{r:?}");
        assert!(r.f().report.is_none(), "{r:?}");
        assert!(r.f().plan.is_some(), "{r:?}");
        assert_eq!(r.asked, 1, "{r:?}");
        assert!(r.log().contains("nothing was written"), "{r:?}");
        assert!(
            s.handle().program_flash() == before,
            "the radio's flash changed: {r:?}"
        );
    }

    /// `codeplug write` on the worker: the plan and its `write N` question stream like a flash command's, the typed
    /// word is handed to the gate, and the outcome comes back as [`OpDone::Codeplug`]; the session's radio holds the
    /// new codeplug.
    #[test]
    fn op_codeplug_write_typed_word() {
        use dm32_codeplug::Family;
        use dm32_codeplug::csv::{CsvTable, cell, columns, set_cell};
        use dm32_codeplug::image::Image;
        use dm32_codeplug::model::{decode, encode};

        use crate::codeplug_cmd::{CodeplugCmd, WriteArgs, WriteOutcome};
        use crate::flash_cmd::sim_session_with_codeplug;

        const CORPUS: &[u8] = include_bytes!("../../../../conformance/codeplug/corpus.bin");
        let d = scratch("codeplug");
        let name = columns(CsvTable::Channels, Family::Fork)
            .iter()
            .position(|c| *c == "Name")
            .unwrap();
        let mut cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
        set_cell(&mut cp, CsvTable::Channels, 0, name, "OP RENAMED").unwrap();
        let f = d.0.join("renamed.bin");
        std::fs::write(&f, encode(&cp).unwrap().bytes()).unwrap();
        let s = sim_session_with_codeplug("sim", CORPUS).unwrap();
        let cmd = CodeplugCmd::Write(WriteArgs {
            port: "sim".into(),
            file: Some(f),
            keep_identity: false,
            backup: None,
            dry_run: false,
            yes: false,
            expect_plan: None,
            replace_keys: false,
            touch: None,
            cps: false,
            family: None,
            accept_clear_transmit: false,
            accept_unknown_build: false,
        });
        let mut word = None;
        let op = Op::start_in(OpCmd::Codeplug(cmd), Some(s.clone()), Some(d.0.clone()));
        let r = drive(op, |op, ev| {
            let w = typed_word(ev).unwrap_or_else(|| panic!("no `write N` asked:\n{ev:?}"));
            word = Some(w.clone());
            op.answer(w)
        });
        assert_eq!(r.asked, 1, "{r:?}");
        let OpDone::Codeplug(c) = &r.done else {
            panic!("not a codeplug outcome: {r:?}")
        };
        let Some(WriteOutcome::Written { sectors }) = c.outcome else {
            panic!("not written: {r:?}")
        };
        assert_eq!(c.code, 0, "{r:?}");
        assert_eq!(word, Some(format!("write {sectors}")), "{r:?}");
        let held = decode(&Image::from_bytes(&s.handle().image()), Family::Fork);
        assert_eq!(cell(&held, CsvTable::Channels, 0, name), "OP RENAMED");
        // the session's backup, never the real data dir's
        assert!(
            d.0.join("sim/radios/11111111-22222222-33333333/backups")
                .is_dir(),
            "{r:?}"
        );
        assert!(
            !d.0.join("backups").exists() && !d.0.join("radios").exists(),
            "{r:?}"
        );
    }

    /// The boot ROM path streams its prompts. The simulator's gate asks for no Enter (it goes on once the line is
    /// quiet; only a real port reads one), so on sim nothing is asked and the backup completes.
    #[test]
    fn boot_rom_enter_through_channel() {
        let d = scratch("rom");
        let mut a = backup_args();
        a.via_rom = true;
        let r = drive(start(FlashCmd::Backup(a), None, &d.0), |op, _| {
            op.answer(String::new())
        });
        assert_eq!(r.f().code, 0, "{r:?}");
        let log = r.log();
        let off = log
            .find("Switch the radio off now. Keep the cable in.")
            .unwrap_or_else(|| panic!("{r:?}"));
        assert!(log[off..].contains("Switch it on."), "{r:?}");
        assert!(
            log.contains("waiting for the radio's boot ROM: "),
            "rom_countdown is on: {r:?}"
        );
        assert_eq!(r.asked, 0, "sim never asks for the Enter: {r:?}");
    }

    /// The reader hands the gate exactly the answer plus `\n` (no trimming, no case change), and end of input is
    /// `Ok(0)` from then on; a prompt with no newline is streamed as its own line before the reader waits.
    #[test]
    fn reader_is_verbatim_and_flushes_prompts() {
        use std::io::{BufRead, Write};
        let (ev_tx, ev_rx) = std::sync::mpsc::channel();
        let (ans_tx, ans_rx) = std::sync::mpsc::channel();
        let (mut out, mut err, mut reader) = pipes(ev_tx, ans_rx);
        ans_tx.send(Some("Write 5 \n".to_string())).unwrap();
        ans_tx.send(None).unwrap();
        write!(out, "line one\nhalf").unwrap();
        write!(err, "Type `write 5` to go on: ").unwrap();
        err.flush().unwrap();
        let mut got = String::new();
        assert_eq!(reader.read_line(&mut got).unwrap(), 9);
        assert_eq!(got, "Write 5 \n");
        got.clear();
        assert_eq!(reader.read_line(&mut got).unwrap(), 0);
        assert_eq!(reader.read_line(&mut got).unwrap(), 0);
        writeln!(err).unwrap();
        writeln!(out, " more").unwrap();
        drop((out, err, reader));
        let ev: Vec<String> = ev_rx
            .iter()
            .map(|e| match e {
                OpEvent::Out(l) => format!("out {l}"),
                OpEvent::Err(l) => format!("err {l}"),
                OpEvent::WantsInput => "wants".into(),
                OpEvent::Done(_) => "done".into(),
            })
            .collect();
        assert_eq!(
            ev,
            [
                "out line one",
                "out half",
                "err Type `write 5` to go on: ",
                "wants",
                // the second read found the buffer empty again: asked, and the end of input answered it
                "wants",
                // the newline that ends a flushed prompt is not an empty line of its own; the rest of a flushed
                // partial line is
                "out  more",
            ]
        );
    }

    /// `Op::answer` sends what was typed plus `\n`, nothing trimmed or changed; `cancel_input` sends end of input.
    #[test]
    fn answer_is_sent_verbatim() {
        let (_ev_tx, events) = std::sync::mpsc::channel();
        let (answers, rx) = std::sync::mpsc::channel();
        let op = Op { events, answers };
        for typed in ["Write 5 ", " write 5", "", "write\t5"] {
            op.answer(typed.to_string());
            assert_eq!(rx.recv().unwrap(), Some(format!("{typed}\n")));
        }
        op.cancel_input();
        assert_eq!(rx.recv().unwrap(), None);
    }

    #[derive(Parser)]
    #[command(name = "rf-tui")]
    struct Top {
        #[command(subcommand)]
        c: crate::cli::Command,
    }

    /// Split a POSIX shell line: single quotes, backslashes outside them, spaces.
    fn shell_split(line: &str) -> Vec<String> {
        let (mut words, mut w, mut any) = (Vec::new(), String::new(), false);
        let mut it = line.chars();
        while let Some(c) = it.next() {
            match c {
                ' ' => {
                    if any {
                        words.push(std::mem::take(&mut w));
                        any = false;
                    }
                }
                '\'' => {
                    any = true;
                    for c in it.by_ref() {
                        if c == '\'' {
                            break;
                        }
                        w.push(c);
                    }
                }
                '\\' => {
                    any = true;
                    w.extend(it.next());
                }
                c => {
                    any = true;
                    w.push(c);
                }
            }
        }
        if any {
            words.push(w);
        }
        words
    }

    #[test]
    fn command_line_matches_clap() {
        let p = |s: &str| PathBuf::from(s);
        let mut cmds = vec![
            FlashCmd::Bench,
            FlashCmd::Check(CheckArgs {
                image: p("fw.bin"),
                manifest: None,
            }),
            FlashCmd::Check(CheckArgs {
                image: p("/tmp/my firmware/it's.bin"),
                manifest: Some(p("m.json")),
            }),
            FlashCmd::Backup(backup_args()),
            FlashCmd::Backup(BackupArgs {
                port: "/dev/cu.usbserial-110".into(),
                any_cable: true,
                data_flash: true,
                via_rom: true,
                slow_cable: true,
                out: Some(p("out.zip")),
            }),
            FlashCmd::Write(write_args(&p("-odd.bin"))),
            FlashCmd::Write(WriteArgs {
                port: "sim:cut=2,latency=5".into(),
                any_cable: true,
                image: p("fw.bin"),
                slow_cable: true,
                manifest: Some(p("fw.json")),
                backup: false,
                use_backup: Some(p("b.rfbackup")),
                data_flash: true,
                dry_run: true,
                yes: true,
                expect_plan: Some("ab".repeat(32)),
                accept_clear_transmit: true,
            }),
            FlashCmd::Restore(RestoreArgs {
                port: "sim".into(),
                any_cable: false,
                bundle: p("b.rfbackup"),
                slow_cable: false,
                backup: true,
                use_backup: None,
                dry_run: false,
                yes: false,
                expect_plan: None,
                accept_unproven: false,
                accept_clear_transmit: false,
            }),
            FlashCmd::Restore(RestoreArgs {
                port: "COM3".into(),
                any_cable: true,
                bundle: p("b.rfbackup"),
                slow_cable: true,
                backup: false,
                use_backup: Some(p("old.rfbackup")),
                dry_run: true,
                yes: true,
                expect_plan: Some("cd".repeat(32)),
                accept_unproven: true,
                accept_clear_transmit: true,
            }),
            FlashCmd::Recover(RecoverArgs {
                port: "sim".into(),
                any_cable: true,
                file: p("fw.bin"),
                slow_cable: true,
                manifest: Some(p("fw.json")),
                use_backup: Some(p("b.rfbackup")),
                dry_run: true,
                yes: true,
                expect_plan: Some("ef".repeat(32)),
                accept_unproven: true,
                accept_clear_transmit: true,
            }),
            FlashCmd::Verify(VerifyArgs {
                port: "sim".into(),
                any_cable: false,
                image: p("fw.bin"),
                manifest: None,
            }),
        ];
        let mut odd = backup_args();
        odd.port = "-weird port".into();
        cmds.push(FlashCmd::Backup(odd));
        for cmd in cmds {
            let line = cmd.command_line();
            assert!(line.starts_with("rf-tui flash "), "{line}");
            let words = shell_split(&line);
            let top = Top::try_parse_from(&words).unwrap_or_else(|e| panic!("{line}: {e}"));
            let crate::cli::Command::Flash(back) = top.c else {
                panic!("{line}: not a flash command")
            };
            assert_eq!(back, cmd, "{line}");
        }
        // the order clap prints them: options as declared, the positional last
        let line = FlashCmd::Write(write_args(&p("fw.bin"))).command_line();
        assert_eq!(line, "rf-tui flash write --port sim --backup fw.bin");
    }
}
