//! The sector writer and its read-back verify: a plan's runs sent through a [`WriteGuard`], one sector at a time, then
//! every written byte read back, and only then `C 5`.
//!
//! A port of the web app's CPS write (transport.js `cpsWrite`, `writeSector`, `verify`, `finish`; link.js
//! `cpsWriteParts`, `cpsClose`), with the guard's stricter replies (an exact echo, never "any two bytes") and the
//! stage 4 framing ([`cps::merge_frames`]: at most 255 data bytes an `X 2`, no stream hazard in any frame).
//!
//! # One sector
//!
//! `X 1` (prepare the sector), the `X 2` frames of every run in it in address order, `X 3` (commit). The radio keeps
//! nothing until `X 3`, and journals the commit, so after any fault every sector is wholly old or wholly new.
//!
//! # The retry (transport.js `writeSector` :328-344)
//!
//! A sector that fails is tried once more, as the web app does: after 1500 ms when the radio did not answer, 200 ms
//! when it refused (or, ours only, answered with something other than the exact echo), then the input is drained (JS
//! `this.stream.clear()`) and the whole sector is sent again from `X 1`. The second failure is final. Nothing else is
//! retried: a frame the guard refuses to send, or an I/O error, fails at once. Nor is a sector whose session the guard
//! saw expire mid-sector ([`FailClass::SessionExpired`]: the host stalled more than 10 s between frames, so the radio
//! dropped the pending sector too): a host that stalled once is likely to stall again, so it fails clearly and the
//! user writes again.
//!
//! After a lost `X 1` or `X 2` reply the radio still holds the sector pending (the guard, not knowing, assumes it does
//! not). The retry's `X 1` is then refused with `2D`, and that refusal drops the pending sector (cps_openfw.c
//! :413-417). The web app stops there (its second `cpsWriteParts` returns false at `X 1` and it throws
//! `write_refused`, with no third try). We do not: the retry's refused `X 1` is itself sent again (see below), and
//! with nothing pending now it is taken, so that case converges within the same write. Only when that `X 1` is refused
//! three times does the write fail with [`FailClass::Refused`] naming the sector, the radio and the guard both holding
//! nothing pending, and a re-run (a fresh read and plan) converges. After a lost `X 3` reply the commit happened (or
//! the radio lost power before it); with nothing pending the retry's `X 1` is taken and the sector is rewritten
//! whole, so that case converges within the same write.
//!
//! # The `X 1` refusal retry
//!
//! The firmware refuses `X 1` when a sector is already pending, when the sector is not writable, when the 4 KB
//! storage buffer cannot be had (it is shared with the radio's own settings store and others: a transient), or when
//! the flash read fails, and in every case it drops any pending sector *before* it refuses (cps_openfw.c `cmd_write`
//! case 1). So after a refused `X 1` nothing is pending, and sending `X 1` again at once is safe. A 1,144-page ID
//! database write stopped at page 41 on one such refusal. So every attempt at a sector (the sector retry's too) sends
//! a refused `X 1` again after [`X1_RETRY_WAIT`], up to [`X1_RETRIES`] more times (three attempts), noting each ("the
//! radio refused `X 1` for sector ...; retrying (k/2)"). Only then is the refusal the fatal [`FailClass::Refused`],
//! with no further sector retry (the refusals were already retried). No `X 2` goes out unless an `X 1` was
//! acknowledged, and a refused `X 1` commits nothing, so `nothing_committed` is unchanged. `X 2`, `X 3` and `C 5` are
//! not retried this way. The sector retry above (after a lost reply or a refused `X 2`/`X 3`) gets the same three
//! `X 1` attempts, which is what lets the "radio still held the sector" refusal after a lost reply converge. Each
//! resend counts in [`WriteReport::retries`], with the sectors' own retries, so the count the user sees is every
//! resend.
//!
//! # Verify (transport.js `verify` :373-386, made stricter)
//!
//! After the last sector, every sector written is read back whole (`R 1`, 4096 bytes at the sector's start: a
//! sector-aligned read request holds no stream hazard) and compared with what it should now hold: `have` (the fresh
//! read the plan was made from) with the runs applied. Every byte of the sector that lies in the write ranges
//! (`EDITOR_REGIONS` with `KEEP_OUT` cut out: the bytes a read of the editor regions gives as `have`) is compared.
//!
//! Two departures from the web app, both controller rulings for stage 4:
//!
//! - **The whole sector, not the runs only.** This catches a byte outside every run that a commit got wrong: after a
//!   failed flash compare (`X 3` answered `2D`), the retry's `X 1` loads the sector as the flash holds it, short byte
//!   and all (cps_openfw.c :418-419), the retry's `X 3` takes the identical-sector skip, and the byte stays wrong
//!   until the journal replays at the next boot. A re-run's fresh plan picks such a byte up.
//! - **The VFO window 0x7590..0x7600 is compared too** (the web app skips it). On this firmware a read overlays only
//!   VFO A, 0x7590..0x75C8, with the live VFO (cps_openfw.c :145-153); 0x75C8..0x7600 reads raw. `have` is a live
//!   read, and the write sends `have`'s window whenever it writes sector 0x7000 (`gates`, gate 6), so the read-back
//!   equals the expected bytes exactly. Skipping the window would hide an `X 2` tail cut inside it, and a corrupted
//!   VFO A that the commit decodes into the live settings.
//!
//! What the radio itself changes in a written sector between the read and the verify is a different matter, and the
//! only such bytes known in the write ranges are VFO A's, which change when the user tunes the VFO on the keypad:
//!
//! - **A tune between the read and the commit of sector 0x7000 is silently reverted**, not caught. The write sends
//!   `have`'s window (the VFO as it was read), the commit decodes that record into the live settings
//!   (cps_openfw.c `cps_openfw_vfo_written`), so the radio is back on the VFO as read, and the read-back then equals
//!   what was sent: verify passes. Nothing here can tell; the typed confirmation says so instead ("Don't touch the
//!   radio until the write finishes (a VFO change in that window is reverted)", `gates::DONT_TOUCH`).
//! - A tune after that commit and before the verify read-back is a false failure: no `C 5`, the radio loads what it
//!   holds at its session end, and the user writes again (which converges).
//!
//! Bytes of a written sector
//! outside the write ranges (0x0000..0x0080, `KEEP_OUT` 0x604B..0x6060 and 0x6060..0x7000 in sector 0x6000,
//! 0x7000..0x7500 in sector 0x7000, 0x211A0..0x22000 in sector 0x21000) are not compared: a read of the editor
//! regions does not give them, and the radio's own settings live there.
//!
//! Verify is the only defence against an `X 2` whose tail a stalled line dropped while the radio still echoed
//! `58 02`, so it is never skipped on a write: [`verify`] is the only way to the [`Verified`] token, and [`close`]
//! (`C 5`) takes one.
//!
//! # The DMR ID database
//!
//! `iddb write` (`gates::iddb`) uses the same sector writer, through [`write_runs_until`], which asks a stop function
//! (Ctrl-C) before each sector and never inside one ([`FailClass::Stopped`]), and its own verify,
//! [`verify_pages_with`]: every byte of each written page compared, since a database page holds nothing the radio
//! keeps for itself. The write ranges above are the codeplug's and do not apply there.
//!
//! # What not sending `C 5` does and does not do
//!
//! On a failed write or verify `C 5` is not sent, as in the web app (editor/app.js `writeChosen`: write, verify,
//! finish). That is not a protection: when the radio's session ends anyway, 10 s after the last byte, it calls
//! `end_session()`, which loads the codeplug whenever a sector was committed (cps_openfw.c :98-104, :698-700), exactly
//! as `C 5` would. So after a failed verify the radio loads what it now holds about 10 s later; the message says so,
//! and the cure is to write again.
//!
//! An empty plan sends nothing at all, `C 5` included ([`write_verify_close`] returns at once). [`verify_with`] of no
//! runs reads nothing and returns [`Verified`] (vacuously: nothing was written, so nothing can differ).
//!
//! # How long it takes
//!
//! The guard waits [`dm32_proto::guard::MIN_WRITE_GAP`] (120 ms) before every frame and drains before every step,
//! so the time goes on frames, not bytes: the hotspot edit (`X 1`, one `X 2`, `X 3`, one read, `C 5`) takes about
//! 0.85 s, and a large write runs at about 1.8 KB/s (255 data bytes an `X 2` frame). The reviewer's estimate
//! ([`x_write_secs`]); `gates` shows it before the confirmation. A read runs at about 0.4 s a 4 KB page
//! ([`X_READ_PAGE_SECS`], measured), and an `iddb write` at about 3.5 s a page with its reads ([`x_iddb_secs`]; stage
//! 5b measured 433 pages in 1,611 s).

use dm32_codeplug::image::Image;
use dm32_codeplug::plan::{Run, SECTOR, sectors, write_ranges};
use dm32_proto::cps::{self, CpsReader, CpsTiming, DM32_FLASH_BASE, PreflightError, ProtoError};
use dm32_proto::fast::{FastError, FastWriteGuard, fast_read_block};
use dm32_proto::guard::{GuardError, Step, WriteGuard};
use dm32_proto::lz4::{BLOCK, crc32};
use dm32_proto::transport::{Transport, drain_bounded};
use std::fmt;
use std::time::Duration;

/// The time an X path write takes: about 0.85 s for a one-sector edit (`X 1`, one `X 2`, `X 3`, a read-back, `C 5`),
/// about 1.8 KB/s for a large write (see "How long it takes").
pub fn x_write_secs(sectors: usize, bytes: usize) -> f64 {
    0.4 + 0.45 * sectors as f64 + bytes as f64 / 1800.0
}

/// An X path read (`R 1`) of a 4 KB page. Stage 5c F1 (the stage5c real-radio run): the editor regions (129,760
/// bytes, 31.7 pages) in 12.9 s wall, about 0.4 s a page once the half second of identify the fast read's wall shows
/// is taken off.
pub const X_READ_PAGE_SECS: f64 = 0.4;

/// The time an `iddb write` of `n_writes` pages (`bytes` in all) takes on the X path: the writes ([`x_write_secs`]),
/// the re-read of the planned pages after the confirmation and the read-back after the writes (page 0 once each).
/// Stage 5b R3 (the stage5b real-radio run): 433 page writes in 1,611 s, about 3.5 s a page.
pub fn x_iddb_secs(n_writes: usize, bytes: usize) -> f64 {
    x_write_secs(n_writes, bytes) + (2 * n_writes.saturating_sub(1)) as f64 * X_READ_PAGE_SECS
}

/// The wait before the retry when the radio did not answer (transport.js :335).
pub const RETRY_WAIT_NO_ANSWER: Duration = Duration::from_millis(1500);
/// The wait before the retry when the radio refused (transport.js :335).
pub const RETRY_WAIT_REFUSED: Duration = Duration::from_millis(200);

/// The wait before an `X 1` that was refused is sent again (see "The `X 1` refusal retry" in the module docs).
pub const X1_RETRY_WAIT: Duration = Duration::from_millis(250);
/// How many more times a refused `X 1` is sent: three attempts in all.
pub const X1_RETRIES: u32 = 2;

/// Where a write has got to, given after each sector is committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// The sector just committed (image address).
    pub sector: u32,
    pub sectors_done: usize,
    pub sectors_total: usize,
    pub bytes_done: usize,
    pub bytes_total: usize,
}

/// What a write sent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteReport {
    /// The sectors committed, in order (image addresses).
    pub sectors: Vec<u32>,
    /// `X 2` frames sent, retries included.
    pub frames: usize,
    /// Run bytes written (each once, as the plan has them).
    pub bytes: usize,
    /// Retries made: sectors that needed their one retry, plus each refused `X 1` sent again.
    pub retries: usize,
}

/// Why a sector failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailClass {
    /// The radio answered `2D` (JS `write_refused`).
    Refused,
    /// Nothing came back in time (JS `write_no_answer`).
    NoAnswer,
    /// A reply came that is not the exact echo (the web app would have taken any two bytes).
    EchoMismatch,
    /// A frame would hold a byte-stream hazard: refused before it was sent (`HazardError`, the guard's
    /// `StreamHazard`).
    Hazard,
    /// The guard refused locally (a range outside the approved plan, a run crossing a sector, runs out of order):
    /// a caller bug, nothing sent for it.
    Guard,
    /// The port failed.
    Io,
    /// The guard no longer held the sector pending mid-sector, which in this writer means its session timer expired
    /// (more than 10 s between frames: the host stalled), so the radio dropped the pending sector too. Inferred from
    /// the guard's `NoPendingSector`, which assumes that expiry (see `classify`). Not retried.
    SessionExpired,
    /// The caller asked to stop (Ctrl-C) before this sector: nothing of it was sent. Checked between sectors only, so
    /// every earlier sector is committed whole.
    Stopped,
}

impl fmt::Display for FailClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            FailClass::Refused => "the radio refused",
            FailClass::NoAnswer => "the radio did not answer",
            FailClass::EchoMismatch => "the radio's reply was not the expected echo",
            FailClass::Hazard => "a frame could not be sent safely",
            FailClass::Guard => "the write guard refused",
            FailClass::Io => "the serial port failed",
            FailClass::SessionExpired => {
                "the radio's session expired mid-sector (the host was stalled); write it again"
            }
            FailClass::Stopped => "stopped (Ctrl-C) before this sector was sent",
        })
    }
}

/// A write that stopped. Sectors before `sector` are committed (new); `sector` and every later one are each wholly
/// old or wholly new (the radio journals every commit); nothing has been verified.
#[derive(Debug)]
pub struct WriteError {
    pub class: FailClass,
    /// The sector that failed (image address).
    pub sector: u32,
    /// The last sector confirmed committed (its `X 3` answered with the exact echo), if any (image address). A
    /// sector whose `X 3` reply was lost may be committed too, but is never counted here.
    pub last_committed: Option<u32>,
    /// The step that failed, when one was sent.
    pub step: Option<Step>,
    /// The guard's or the chunker's own words.
    pub detail: String,
    /// Nothing was committed by this write: it stopped at the first sector, and every attempt at that sector failed at
    /// its `X 1` (or it stopped before anything was sent). Then the radio has no sector of this write, and its session
    /// end loads nothing new. False whenever an `X 2` or `X 3` of this write may have been taken.
    pub nothing_committed: bool,
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "writing sector 0x{:05X} failed: {} ({})",
            self.sector, self.class, self.detail
        )?;
        match self.last_committed {
            Some(s) => write!(f, "; the last sector confirmed committed is 0x{s:05X}")?,
            None => f.write_str("; no sector was confirmed committed")?,
        }
        f.write_str(
            ". Each sector on the radio is wholly old or wholly new; read the radio again and write again",
        )
    }
}

impl std::error::Error for WriteError {}

/// What went wrong in a verify.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyFailure {
    /// The byte at `addr` reads back different from the one written.
    Mismatch,
    /// The sector holding `addr` could not be read back.
    Unreadable(String),
    /// The run at `addr` is not one verify can check (it crosses a 4 KB sector, or lies past `have`): a caller bug.
    BadRun,
    /// The caller asked to stop (Ctrl-C) before the sector at `addr` was read back: it and every later one unchecked.
    Stopped,
}

/// A verify that failed, at image address `addr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyError {
    pub addr: u32,
    pub failure: VerifyFailure,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let addr = self.addr;
        match &self.failure {
            VerifyFailure::Mismatch => write!(
                f,
                "the radio does not match what was written at 0x{addr:05X}; the radio will load what it now holds \
                 when its session ends; write it again"
            ),
            VerifyFailure::Unreadable(e) => write!(
                f,
                "the radio could not be read back at 0x{addr:05X} ({e}); the write is unverified, and the radio \
                 will load what it now holds when its session ends; write it again"
            ),
            VerifyFailure::Stopped => write!(
                f,
                "the read-back stopped (Ctrl-C) before 0x{addr:05X}: from there on nothing was checked"
            ),
            VerifyFailure::BadRun => write!(
                f,
                "the run at 0x{addr:05X} crosses a 4 KB sector or lies past the image; a planner bug, nothing verified"
            ),
        }
    }
}

impl std::error::Error for VerifyError {}

/// Proof that [`verify`] passed: the one thing [`close`] takes, so `C 5` cannot be sent before a verify succeeds.
#[derive(Debug)]
#[must_use = "C 5 is sent only with a Verified, by close()"]
pub struct Verified {
    _sealed: (),
}

/// The waits a write makes between a failed sector and its retry. The default sleeps; tests pass a function that
/// moves the sim's clock instead, so a test never really waits 1.5 s.
pub struct Pacing<'a> {
    pub delay: Box<dyn FnMut(Duration) + 'a>,
}

impl Default for Pacing<'_> {
    fn default() -> Self {
        Self {
            delay: Box::new(std::thread::sleep),
        }
    }
}

/// [`write_runs_with`] with real waits.
pub fn write_runs<T: Transport>(
    guard: &mut WriteGuard<T>,
    runs: &[Run],
    progress: impl FnMut(Progress),
) -> Result<WriteReport, WriteError> {
    write_runs_with(guard, runs, progress, &mut Pacing::default())
}

/// The sectors of `runs` (in address order, each run inside one sector), each with the `X 2` frames of its runs.
type SectorFrames = Vec<(u32, Vec<Vec<u8>>, usize)>;

/// Frame the whole plan before anything is sent: a plan that cannot be sent whole is refused with nothing sent.
fn frame_plan(runs: &[Run]) -> Result<SectorFrames, WriteError> {
    let early = |sector: u32, class: FailClass, detail: String| WriteError {
        class,
        sector,
        last_committed: None,
        step: None,
        detail,
        nothing_committed: true,
    };
    let pairs: Vec<(u32, &[u8])> = runs.iter().map(|r| (r.addr, &r.bytes[..])).collect();
    if let Err(e) = cps::preflight(&pairs) {
        let (addr, class) = match &e {
            PreflightError::CrossesSector { addr, .. } => (*addr, FailClass::Guard),
            PreflightError::Hazard(h) => (h.run, FailClass::Hazard),
        };
        return Err(early(addr - addr % SECTOR, class, e.to_string()));
    }
    let mut out: SectorFrames = Vec::new();
    let mut last_end = 0u32;
    for r in runs {
        let sector = r.addr - r.addr % SECTOR;
        if r.bytes.is_empty() || (!out.is_empty() && r.addr < last_end) {
            return Err(early(
                sector,
                FailClass::Guard,
                format!(
                    "the run at 0x{:05X} is empty or out of address order; a planner bug",
                    r.addr
                ),
            ));
        }
        last_end = r.end();
        let frames = cps::merge_frames(r.addr, &r.bytes)
            .map_err(|e| early(sector, FailClass::Hazard, e.to_string()))?;
        match out.last_mut() {
            Some((s, f, n)) if *s == sector => {
                f.extend(frames);
                *n += r.bytes.len();
            }
            _ => out.push((sector, frames, r.bytes.len())),
        }
    }
    Ok(out)
}

fn classify(e: &GuardError) -> (FailClass, Option<Step>) {
    match e {
        GuardError::NoAnswer { step } => (FailClass::NoAnswer, Some(*step)),
        GuardError::Proto {
            step,
            source: ProtoError::Refused { .. },
        } => (FailClass::Refused, Some(*step)),
        GuardError::Proto {
            step,
            source: ProtoError::EchoMismatch { .. },
        } => (FailClass::EchoMismatch, Some(*step)),
        GuardError::Proto { step, .. } => (FailClass::Guard, Some(*step)),
        GuardError::Io { step, .. } => (FailClass::Io, Some(*step)),
        GuardError::StreamHazard { .. } => (FailClass::Hazard, None),
        // An assumption, not an observation: in `send_sector` every merge and commit follows a prepare that was
        // answered, so the guard can only have lost its pending sector to its session timer (`CPS_SESSION` with no
        // frame: the host stalled). A caller that merged or committed without a prepare would be misreported here.
        GuardError::NoPendingSector => (FailClass::SessionExpired, None),
        _ => (FailClass::Guard, None),
    }
}

/// One sector: `X 1`, its frames, `X 3`. Counts the frames it sent in `report.frames`. With `x1_retries` above 0 a
/// refused `X 1` is sent again (after [`X1_RETRY_WAIT`], the input drained) up to that many times, `note` told each
/// time and `report.retries` counting each; no frame is sent until an `X 1` was answered.
fn send_sector<T: Transport>(
    guard: &mut WriteGuard<T>,
    sector: u32,
    frames: &[Vec<u8>],
    report: &mut WriteReport,
    x1_retries: u32,
    pacing: &mut Pacing<'_>,
    note: &mut dyn FnMut(&str),
) -> Result<(), GuardError> {
    let mut k = 0;
    loop {
        match guard.prepare(sector) {
            Ok(_) => break,
            Err(e)
                if k < x1_retries
                    && classify(&e) == (FailClass::Refused, Some(Step::Prepare { sector })) =>
            {
                k += 1;
                report.retries += 1;
                note(&format!(
                    "the radio refused X 1 for sector 0x{sector:05X}; retrying ({k}/{x1_retries})"
                ));
                (pacing.delay)(X1_RETRY_WAIT);
                drain_bounded(guard, Duration::from_millis(20), Duration::from_millis(100))
                    .map_err(|source| GuardError::Io {
                        step: Step::Prepare { sector },
                        source,
                    })?;
            }
            Err(e) => return Err(e),
        }
    }
    for f in frames {
        report.frames += 1;
        guard.merge_frame(f)?;
    }
    guard.commit()?;
    Ok(())
}

/// Write `runs` (the plan: address order, each inside one 4 KB sector) sector by sector in ascending order, with the
/// web app's one retry per sector. Does not verify and does not close: see [`verify`] and [`close`], or
/// [`write_verify_close`] for all three.
pub fn write_runs_with<T: Transport>(
    guard: &mut WriteGuard<T>,
    runs: &[Run],
    progress: impl FnMut(Progress),
    pacing: &mut Pacing<'_>,
) -> Result<WriteReport, WriteError> {
    write_runs_until(guard, runs, progress, pacing, &mut || false)
}

/// [`write_runs_with`], asking `stop` before each sector (the first included): when it says yes, nothing more is
/// sent and the write ends with [`FailClass::Stopped`] naming the sector not sent. Never inside a sector.
pub fn write_runs_until<T: Transport>(
    guard: &mut WriteGuard<T>,
    runs: &[Run],
    progress: impl FnMut(Progress),
    pacing: &mut Pacing<'_>,
    stop: &mut dyn FnMut() -> bool,
) -> Result<WriteReport, WriteError> {
    write_runs_noted(guard, runs, progress, pacing, stop, &mut |_| {})
}

/// [`write_runs_until`], telling `note` (one line, no newline) each time a refused `X 1` is sent again.
pub fn write_runs_noted<T: Transport>(
    guard: &mut WriteGuard<T>,
    runs: &[Run],
    mut progress: impl FnMut(Progress),
    pacing: &mut Pacing<'_>,
    stop: &mut dyn FnMut() -> bool,
    note: &mut dyn FnMut(&str),
) -> Result<WriteReport, WriteError> {
    let plan = frame_plan(runs)?;
    let bytes_total: usize = plan.iter().map(|(_, _, n)| n).sum();
    let mut report = WriteReport::default();
    for (i, (sector, frames, n)) in plan.iter().enumerate() {
        if stop() {
            return Err(WriteError {
                class: FailClass::Stopped,
                sector: *sector,
                last_committed: report.sectors.last().copied(),
                step: None,
                detail: "Ctrl-C".into(),
                nothing_committed: i == 0,
            });
        }
        let at_prepare = |e: &GuardError| matches!(classify(e).1, Some(Step::Prepare { .. }));
        // `earlier`: every attempt before this one at this sector failed at its X 1
        let fail = |e: &GuardError, report: &WriteReport, earlier: bool| {
            let (class, step) = classify(e);
            WriteError {
                class,
                sector: *sector,
                last_committed: report.sectors.last().copied(),
                step,
                detail: e.to_string(),
                nothing_committed: i == 0 && earlier && at_prepare(e),
            }
        };
        let first = send_sector(
            guard,
            *sector,
            frames,
            &mut report,
            X1_RETRIES,
            pacing,
            note,
        );
        if let Err(first) = first {
            let (class, _) = classify(&first);
            let first_at_prepare = at_prepare(&first);
            let wait = match class {
                // the X 1 retries above were spent: a refusal at X 1 is final
                FailClass::Refused if first_at_prepare => return Err(fail(&first, &report, true)),
                FailClass::NoAnswer => RETRY_WAIT_NO_ANSWER,
                FailClass::Refused | FailClass::EchoMismatch => RETRY_WAIT_REFUSED,
                _ => return Err(fail(&first, &report, true)),
            };
            report.retries += 1;
            (pacing.delay)(wait);
            // a late or stray byte of the failed attempt is never read as the retry's reply (JS: stream.clear())
            drain_bounded(guard, Duration::from_millis(20), Duration::from_millis(100)).map_err(
                |e| WriteError {
                    class: FailClass::Io,
                    sector: *sector,
                    last_committed: report.sectors.last().copied(),
                    step: None,
                    detail: e.to_string(),
                    nothing_committed: i == 0 && first_at_prepare,
                },
            )?;
            send_sector(
                guard,
                *sector,
                frames,
                &mut report,
                X1_RETRIES,
                pacing,
                note,
            )
            .map_err(|e| fail(&e, &report, first_at_prepare))?;
        }
        report.sectors.push(*sector);
        report.bytes += n;
        progress(Progress {
            sector: *sector,
            sectors_done: i + 1,
            sectors_total: plan.len(),
            bytes_done: report.bytes,
            bytes_total,
        });
    }
    Ok(report)
}

/// [`verify_with`] with the reader's default timing.
pub fn verify<T: Transport>(
    guard: &mut WriteGuard<T>,
    have: &Image,
    runs: &[Run],
) -> Result<Verified, VerifyError> {
    verify_with(guard, have, runs, CpsTiming::default())
}

/// Read back every sector `runs` touch, whole (`R 1`, 4096 bytes), and compare it with `have` (the read the plan was
/// made from) with the runs applied: every byte in the write ranges, the VFO window included (see the module docs).
/// The first difference is the error. No runs: nothing read, [`Verified`].
pub fn verify_with<T: Transport>(
    guard: &mut WriteGuard<T>,
    have: &Image,
    runs: &[Run],
    timing: CpsTiming,
) -> Result<Verified, VerifyError> {
    let ranges = write_ranges();
    for r in runs {
        let end = u64::from(r.addr) + r.bytes.len() as u64;
        let last = end.max(u64::from(r.addr) + 1) - 1;
        if u64::from(r.addr) / u64::from(SECTOR) != last / u64::from(SECTOR)
            || end > have.bytes().len() as u64
        {
            return Err(VerifyError {
                addr: r.addr,
                failure: VerifyFailure::BadRun,
            });
        }
    }
    let mut expected = Vec::new();
    for sector in sectors(runs) {
        let (lo, hi) = (sector as usize, (sector + SECTOR) as usize);
        let Some(base) = have.bytes().get(lo..hi) else {
            return Err(VerifyError {
                addr: sector,
                failure: VerifyFailure::Unreadable(
                    "the image read before the write is too short".into(),
                ),
            });
        };
        let mut e = base.to_vec();
        for r in runs.iter().filter(|r| r.addr - r.addr % SECTOR == sector) {
            let at = (r.addr - sector) as usize;
            e[at..at + r.bytes.len()].copy_from_slice(&r.bytes);
        }
        expected.push((sector, e));
    }
    read_back(
        guard,
        &expected,
        timing,
        |a| ranges.iter().any(|&(s, e)| (s..e).contains(&(a as usize))),
        &mut |_, _| false,
    )
}

/// Read every sector of `expected` back whole (`R 1`, 4096 bytes at its start) and compare the bytes at the image
/// addresses `compared` takes. The first difference is the error. `each(done, total)` is called before each sector
/// (sectors read so far, of how many); when it answers true the read-back stops there ([`VerifyFailure::Stopped`]).
fn read_back<T: Transport>(
    guard: &mut WriteGuard<T>,
    expected: &[(u32, Vec<u8>)],
    timing: CpsTiming,
    compared: impl Fn(u32) -> bool,
    each: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<Verified, VerifyError> {
    let mut reader = CpsReader::new(guard, timing);
    for (k, (sector, want)) in expected.iter().enumerate() {
        let sector = *sector;
        if each(k, expected.len()) {
            return Err(VerifyError {
                addr: sector,
                failure: VerifyFailure::Stopped,
            });
        }
        let got = reader
            .read_range(
                1,
                DM32_FLASH_BASE + sector,
                SECTOR,
                SECTOR as u16,
                &mut |_, _| {},
            )
            .map_err(|e| VerifyError {
                addr: sector,
                failure: VerifyFailure::Unreadable(e.to_string()),
            })?;
        if got.len() != SECTOR as usize || want.len() != SECTOR as usize {
            return Err(VerifyError {
                addr: sector + got.len() as u32,
                failure: VerifyFailure::Unreadable("the read-back came short".into()),
            });
        }
        for (i, (g, w)) in got.iter().zip(want).enumerate() {
            let a = sector + i as u32;
            if compared(a) && g != w {
                return Err(VerifyError {
                    addr: a,
                    failure: VerifyFailure::Mismatch,
                });
            }
        }
    }
    Ok(Verified { _sealed: () })
}

/// The DMR ID database's verify: every page of `pages` (image address, what it must hold now) read back whole and
/// compared byte for byte, all 4096 (a database page has no bytes the radio keeps for itself). No pages: nothing
/// read, [`Verified`]. A page address not on a 4 KB boundary is [`VerifyFailure::BadRun`], nothing read.
pub fn verify_pages_with<T: Transport>(
    guard: &mut WriteGuard<T>,
    pages: &[(u32, Vec<u8>)],
    timing: CpsTiming,
) -> Result<Verified, VerifyError> {
    verify_pages_until(guard, pages, timing, &mut |_, _| false)
}

/// [`verify_pages_with`], calling `each(done, total)` before each page (progress; true stops the read-back there
/// with [`VerifyFailure::Stopped`], so Ctrl-C is seen within one page's read).
pub fn verify_pages_until<T: Transport>(
    guard: &mut WriteGuard<T>,
    pages: &[(u32, Vec<u8>)],
    timing: CpsTiming,
    each: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<Verified, VerifyError> {
    if let Some((a, _)) = pages
        .iter()
        .find(|(a, p)| !a.is_multiple_of(SECTOR) || p.len() != SECTOR as usize)
    {
        return Err(VerifyError {
            addr: *a,
            failure: VerifyFailure::BadRun,
        });
    }
    read_back(guard, pages, timing, |_| true, each)
}

/// `C 5`: end the session; the radio re-reads its codeplug. Only after a verify passed.
pub fn close<T: Transport>(
    guard: &mut WriteGuard<T>,
    verified: Verified,
) -> Result<(), GuardError> {
    drop(verified);
    guard.close()
}

/// The fast protocol's verify: the CRC-32 of every block of `expected` (image offset, the 4096 bytes it must hold
/// now) from SUMS, read through the guard ([`FastWriteGuard::reads`]), compared with the expected bytes' own. A block
/// whose CRC differs is READ, and the first differing byte named ([`VerifyFailure::Mismatch`]); one that can't be read
/// is named at its start. Every byte of the block is compared: a whole-block write sends every byte (the radio's own
/// bytes outside the plan's ranges were the fresh read's, and the guard checked they are unchanged), and SUMS shows
/// the live VFO A as the X path's read-back does. No blocks: nothing read, [`Verified`].
pub fn verify_sums<T: Transport>(
    guard: &mut FastWriteGuard<T>,
    expected: &[(u32, &[u8; BLOCK])],
) -> Result<Verified, VerifyError> {
    let mut addrs: Vec<u32> = expected.iter().map(|&(a, _)| a).collect();
    addrs.sort_unstable();
    addrs.dedup();
    let want: std::collections::BTreeMap<u32, &[u8; BLOCK]> = expected.iter().copied().collect();
    guard.reads(|link| {
        let sums = crate::fast_path::sums(link, &addrs).map_err(|(a, e)| VerifyError {
            addr: a,
            failure: VerifyFailure::Unreadable(e.to_string()),
        })?;
        for (&a, &(crc, _)) in &sums {
            let w = want[&a];
            if crc == crc32(w) {
                continue;
            }
            let at = match fast_read_block(link, a) {
                Ok(got) => got
                    .iter()
                    .zip(w.iter())
                    .position(|(g, x)| g != x)
                    .map_or(a, |i| a + i as u32),
                Err(_) => a,
            };
            return Err(VerifyError {
                addr: at,
                failure: VerifyFailure::Mismatch,
            });
        }
        Ok(Verified { _sealed: () })
    })
}

/// COMMIT: the fast session ends and the radio re-reads its codeplug (and its database header). Only after a verify
/// passed, as [`close`] is for `C 5`.
pub fn commit_fast<T: Transport>(
    guard: &mut FastWriteGuard<T>,
    verified: Verified,
) -> Result<(), FastError> {
    drop(verified);
    guard.commit()
}

/// Why [`write_verify_close`] stopped.
#[derive(Debug)]
pub enum WriteFailure {
    Write(WriteError),
    Verify(VerifyError),
    /// Written and verified; the closing `C 5` was not answered as expected. The radio holds the new codeplug and
    /// re-reads it at its next session end or restart.
    Close(GuardError),
}

impl fmt::Display for WriteFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteFailure::Write(e) => e.fmt(f),
            WriteFailure::Verify(e) => e.fmt(f),
            WriteFailure::Close(e) => write!(
                f,
                "written and verified, but closing the session failed ({e}); restart the radio to load the new codeplug"
            ),
        }
    }
}

impl std::error::Error for WriteFailure {}

/// The whole write: [`write_runs_with`], then [`verify_with`] against `have` (the fresh read the plan `runs` was made
/// from), then [`close`]. Success only once verify has passed;
/// `C 5` is never sent after a failed write or a failed verify.
pub fn write_verify_close<T: Transport>(
    guard: &mut WriteGuard<T>,
    have: &Image,
    runs: &[Run],
    progress: impl FnMut(Progress),
    pacing: &mut Pacing<'_>,
    read_timing: CpsTiming,
) -> Result<WriteReport, WriteFailure> {
    write_verify_close_noted(
        guard,
        have,
        runs,
        progress,
        pacing,
        read_timing,
        &mut |_| {},
    )
}

/// [`write_verify_close`], telling `note` each time a refused `X 1` is sent again.
pub fn write_verify_close_noted<T: Transport>(
    guard: &mut WriteGuard<T>,
    have: &Image,
    runs: &[Run],
    progress: impl FnMut(Progress),
    pacing: &mut Pacing<'_>,
    read_timing: CpsTiming,
    note: &mut dyn FnMut(&str),
) -> Result<WriteReport, WriteFailure> {
    if runs.is_empty() {
        // nothing to write: nothing sent, `C 5` included
        return Ok(WriteReport::default());
    }
    let report = write_runs_noted(guard, runs, progress, pacing, &mut || false, note)
        .map_err(WriteFailure::Write)?;
    let ok = verify_with(guard, have, runs, read_timing).map_err(WriteFailure::Verify)?;
    close(guard, ok).map_err(WriteFailure::Close)?;
    Ok(report)
}
