//! `rf-tui iddb write`: stage 4's gates for the DMR ID database, and the write in iddb-compact.md 4.3's order.
//!
//! A child of the gate module, so the permit is still minted in `gates.rs` alone ([`super::permit_iddb`]) from tokens
//! only this module and its parent can build. Each token is built in its own gate's function below.
//!
//! # The gates, as built
//!
//! Before the port is opened: the flags (`--yes` on a real port needs `RFTUI_ALLOW_SCRIPTED_WRITE=1` and
//! `--expect-plan`), a `--backup` path free, the file a whole number of database pages. Then, over one port:
//!
//! 2. **Identify**: stage 4's gate (known firmware, a DM-32 board, programming not locked, a family this build can
//!    tell), for the `iddb` area: an upstream build must be on the known-good list for `iddb` (its storage claim on
//!    the DM-32 is the fork's: boards/dm32 sets no NAND range).
//! 3. **STORAGE INFO**: stage 4's gate (our region, the codeplug at 0x700000). Then gate 3b, **the room**
//!    ([`Room`]): `openfw_end` from CODEPLUG INFO (op 0, the one fast-protocol frame on the read
//!    allowlist). Refused when INFO is unavailable or unparseable, says the flash can't be written, reports
//!    `openfw_eeprom` other than 0x700000, `openfw_flash` other than 0x720000 (the areas are offsets from it), or an
//!    `openfw_end` past 0xF00000, off a page boundary or not above area 2.
//!    The file must fit that room: else refused, with the number of users (the lowest IDs) that would.
//! 4. **Chip UID, fresh read, chip UID** ([`Fresh`]): area 1 whole and area 2 up to the file's end, read with `R 1`
//!    (physical addresses; the firmware's `cmd_read` takes any flash address, cps_openfw.c `cmd_read`). The radio's
//!    database as its reader sees it is asked once (IDDB, ID 0) and shown in the plan; that lookup also loads the
//!    reader's header cache, which the write's `C 5` after page 0's erase refreshes (see the write, below).
//! 6. **Plan** ([`Planned`]): the file's pages that differ from the fresh read; when any does (page 0 included),
//!    page 0 erased (all `FF`) first, the others in address order, page 0 last. Each page is one whole-page run,
//!    framed by `cps::merge_frames`; a page that can't be framed is named, and the write refused.
//! 7. **Backup**: the fresh read, as a database file (its pages from offset 0: `iddb write --file` restores it), by
//!    default in `DATA/radios/<UID>/backups/`.
//! 8. **Typed confirmation** `write N` (N page writes) or `--yes` (+ `--expect-plan`, whose hash is over the runs in
//!    write order and the chip UID); then the chip UID and every planned page read again.
//!
//! Gates 1 and 5 are the codeplug's (`encode_checked`, the settings-area merge) and have no counterpart here.
//!
//! # The write
//!
//! [`WriteGuard::new_iddb`]: whole pages of the two areas below the radio's `openfw_end`, nothing else. Page 0 erased
//! and read back (an `X 2` cut short is still acknowledged and committed with what came, which could leave the old
//! header over the new pages; a failed read-back stops the write before any other page), then `C 5`; then the other
//! pages (Ctrl-C checked before each, never inside one), each read back whole and compared; then page 0 written and
//! read back; then `C 5`, and only then the lookup.
//!
//! Both `C 5`s are for the radio's header cache: its reader (dmr_iddb.c:398-404 `dmr_iddb_count`) reads the header
//! again only when `codeplug_serial()` has moved, which happens when a CPS session that committed a sector ends
//! (`C 5`, 10 s of quiet, cps_openfw.c:98-106) or at a restart; hearing a DMR call does not (radio_sm.c:1966 looks the
//! caller up through the same cache). Gate 4's lookup cached the old header, so without the first `C 5` every call
//! heard during the write would be looked up with it against pages being rewritten; with it, the radio has no
//! database from the erase on. Without the second, the lookup would see the erased header. It asks for ID 0 (format
//! and count) and up to three IDs of the file. The `X 1` after a `C 5` starts the next session: the shim keeps no
//! session state but the pending sector, which `C 5` drops; the guard is not consumed by `C 5`, so one permit still
//! buys one write.
//!
//! A write cut anywhere after the first page-0 commit and before page 0's final write leaves page 0 erased: the radio
//! shows no names (never wrong ones) until a re-run, which reads the radio afresh and so converges. Once the `C 5`
//! after the erase is answered the radio already has no database ([`NO_DATABASE_NOW`]); a cut between the erase's
//! commit and that `C 5` (page 0's read-back) leaves the old header cached, but no other page has changed by then,
//! and the session's end (10 s of quiet, or the restart a power cut is) clears it. One cut during
//! page 0's final write may also have committed it ([`NONE_OR_NEW`]): no database, or the new one whole.
//!
//! # Check, confirmation, write
//!
//! The command is three calls, so that the TUI can run the gates on several radios, ask one confirmation for all of
//! them, and then write each: [`iddb_check`] (gates 2 to 7 and the plan's lines, the backup made), a confirmation the
//! caller asks ([`confirm_typed`], whose `write N` is the sum over every radio's plan, or [`confirm_scripted`], the
//! plan's hash), then [`iddb_write`] (gate 8's second half, the chip UID and every planned page read again, and the
//! write). Only those two functions make a [`Confirmation`], each bound to one plan's hash, and only [`iddb_write`]
//! turns one into gate 8's token, after its re-read. [`run_iddb_write_with`] is the CLI over them. Both calls send
//! [`IddbEvent`]s to [`IddbEnv::events`] beside the progress lines.
//!
//! The TUI's batch also stops a radio before anything is written: run inside [`cancellable`], gate 4's read, the
//! backup and gate 8's re-read end at the flag's next look (each read chunk, each re-read page) with nothing sent
//! ([`NOTHING_SENT`]). The CLI never calls it, so its reads run whole and its stop is Ctrl-C between pages alone.

use std::cell::RefCell;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dm32_codeplug::iddb::{AREA1, AREA1_SIZE, AREA2, DM32_OPENFW_END, PAGE, decode_in, room};
use dm32_codeplug::plan::Run;
use dm32_proto::cps::{CpsReader, CpsTiming, DM32_FLASH_BASE, merge_frames};
use dm32_proto::guard::{IddbArea, ReadOnlyGuard, WriteGuard};
use dm32_proto::iddb::{DM32_FLASH_OFFSET, Lookup, codeplug_info, iddb_lookup};
use dm32_proto::serial::OpenError;
use dm32_proto::session::DebugLink;
use dm32_proto::transport::Transport;

use super::{
    BackedUp, CHANGED_AT_PROMPT, Confirmed, EXIT_CLOSE_FAILED, EXIT_NOT_CONFIRMED, EXIT_REFUSED,
    EXIT_WRITE_FAILED, Identified, Simulated, StorageOk, WriteEnv, backup_path, backup_target,
    check_scripted, gate_identify, gate_storage, hash_runs, plural, refuse, save_backup, uid_of,
};
mod fast;

use crate::compat::Area;
use crate::fast_path::{read_secs, stream_len, write_secs};
use crate::iddb_cmd::{check_openfw_end, describe, describe_file, file_reader, fit_of, page_addr};
use crate::write::{
    FailClass, Pacing, VerifyError, VerifyFailure, WriteError, X_READ_PAGE_SECS, close,
    verify_pages_until, write_runs_noted, x_iddb_secs, x_write_secs,
};

/// Where the backup goes: `--backup`'s path, or the radio's own folder under the data dir. The CLI resolves it before
/// the port is opened ([`run_iddb_write_with`]).
pub use super::BackupAt as BackupTarget;

/// Written, verified and closed, but the radio's own lookup does not show the database as written.
pub const EXIT_LOOKUP_MISMATCH: i32 = 8;

/// What a write that stopped after page 0's erase and the `C 5` after it leaves: the radio read its erased header
/// again at that `C 5`, so it has no database from then on.
pub const NO_DATABASE_NOW: &str = "the radio's database header (page 0) is erased, so the radio has no DMR ID \
     database now: it shows no names, never wrong ones. Run `rf-tui iddb write` again to finish; it reads the radio \
     afresh and converges";
/// What a write that failed during or after page 0's final write leaves: every other page was written and verified
/// with page 0 erased, so page 0's final commit, if the radio took it before the failure (an `X 3` whose reply was
/// lost, or the power dying after the flash was programmed: the journal's replay finishes it), gives the new database
/// whole, and otherwise page 0 is still erased.
pub const NONE_OR_NEW: &str = "the radio has no database, or the new one whole if page 0's final write reached the \
     flash. Run `rf-tui iddb show` to see which; `rf-tui iddb write` again finishes it (it finds nothing to write \
     if the new database is there)";
/// What a check, or the re-read after the confirmation, stopped by the TUI's batch ([`cancellable`]) leaves: no page
/// was written.
pub const NOTHING_SENT: &str = "nothing was sent to the radio: its database is as it was";
/// What a write that stopped before page 0's erase leaves: nothing was sent.
pub const OLD_DATABASE: &str = "the radio still has its old database: nothing was written";
/// The line before the typed confirmation.
pub const DONT_TOUCH_IDDB: &str = "Keep the radio connected and on, and this computer awake, until the write \
     finishes. The write erases page 0 first and then ends the session (C 5), so the radio reads its erased header \
     at once: from then until page 0's final write it has no database and shows no names (never wrong ones), \
     whatever calls it hears. Ctrl-C between pages stops the write, and the radio then has no database until the \
     write is run again.";

/// The R reads' size: the stage 4 read's, proven on the radio.
const READ_CHUNK: u16 = 4096;
/// The plan hash's first line: a database plan's hash never equals a codeplug plan's.
const HASH_DOMAIN: &[u8] = b"dm32-tui iddb plan v1\n";

/// The command's flags.
#[derive(Debug, Clone)]
pub struct IddbWriteRequest {
    pub file: PathBuf,
    pub backup: Option<PathBuf>,
    pub dry_run: bool,
    pub yes: bool,
    pub allow_scripted: bool,
    pub expect_plan: Option<String>,
    /// `--cps`: the X path even when the radio offers the fast protocol ([`crate::fast_path`]).
    pub cps: bool,
}

pub use super::{KeepAwake, KeptAwake};

/// Timings, waits and Ctrl-C: the defaults are the real ones.
pub struct IddbEnv<'a> {
    pub write: WriteEnv<'a>,
    /// The R reads' length (at most 32768).
    pub read_chunk: u16,
    /// Called once, right after the confirmation (so Ctrl-C at the prompt still ends the program at once): installs
    /// the Ctrl-C handler.
    pub arm_stop: Box<dyn FnMut() -> Result<(), String> + 'a>,
    /// Asked before each page write: true stops the write there.
    pub stop: Box<dyn FnMut() -> bool + 'a>,
    /// Told what the check and the write are doing, beside the progress lines ([`IddbEvent`]). The default does
    /// nothing; the CLI never sets it.
    pub events: Box<dyn FnMut(IddbEvent) + Send + 'a>,
}

impl Default for IddbEnv<'_> {
    fn default() -> Self {
        Self {
            write: WriteEnv::default(),
            read_chunk: READ_CHUNK,
            arm_stop: Box::new(crate::onair::install_interrupt_handler),
            stop: Box::new(crate::onair::interrupted),
            events: Box::new(|_| {}),
        }
    }
}

/// A stage of the check or the write, told as it starts ([`IddbEvent::Phase`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Gates 2, 3 and 3b: the firmware and board, the storage, the room.
    Identify,
    /// Gate 4: the radio's database read.
    Read,
    /// Gate 7: the backup.
    Backup,
    /// After the confirmation: the chip UID and every planned page read again.
    Recheck,
    /// Page 0 erased, verified, and its session ended: from here the radio has no database.
    Erase,
    /// The other changed pages written.
    Pages,
    /// The written pages read back (on the fast protocol, their CRC-32s by SUMS).
    ReadBack,
    /// Page 0 written last and verified, and the session ended.
    Close,
    /// The radio's own lookup of the new database.
    Lookup,
}

/// What [`iddb_check`] and [`iddb_write`] tell [`IddbEnv::events`]: at each phase's start, and where the progress
/// lines are written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IddbEvent {
    Phase(Phase),
    /// Pages read so far of the current read (gate 4's read, a read-back).
    Read {
        done: usize,
        total: usize,
    },
    /// Page writes done of the plan's, and about how many seconds the write takes still (its read-back included).
    Pages {
        done: usize,
        total: usize,
        secs_left: u64,
    },
    /// The write stopped (Ctrl-C), and what the radio holds now: [`OLD_DATABASE`] (stopped before page 0's erase was
    /// sent), [`OLD_OR_NONE`] (during the erase's read-back), [`NO_DATABASE_NOW`] (after it, before page 0's final
    /// write) or [`NONE_OR_NEW`] (after page 0's final write, before its read-back).
    Stopped {
        holds: &'static str,
    },
    /// The write failed (exit 6: the link lost, a page that did not read back), and what the radio holds now, in the
    /// words the failure's lines end with: [`OLD_DATABASE`] (nothing of page 0's erase reached the radio),
    /// [`OLD_OR_NONE`] or [`OLD_OR_NONE_FAST`] (during the erase), [`NO_DATABASE_NOW`] (after it, before page 0's
    /// final write) or [`NONE_OR_NEW`] (during or after page 0's final write).
    Failed {
        holds: &'static str,
    },
}

// --- the stop before the write ---

thread_local! {
    /// The flag that stops this thread's reads before the write ([`cancellable`]); `None` outside it (the CLI).
    static CANCEL: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Runs `f` (an [`iddb_check`] or an [`iddb_write`] on this thread) with `flag` stopping it before anything is written:
/// once the flag is set, gate 4's read (at its next chunk), the backup and gate 8's re-read (at its next page) end with
/// [`NOTHING_SENT`] said, told as [`IddbEvent::Stopped`], and the run refused. The writes themselves stop only through
/// [`IddbEnv::stop`], between pages, as before.
///
/// Not a field of [`IddbEnv`]: the CLI's `stop` is Ctrl-C, armed only after the confirmation, and callers' `stop`
/// hooks may count their calls (stop after N pages), so a read that asked it would change what they stop at. Only
/// the TUI's batch calls this; everything else runs as it always has.
pub fn cancellable<R>(flag: Arc<AtomicBool>, f: impl FnOnce() -> R) -> R {
    /// Puts back what was there before, however `f` ends (a panic included).
    struct Restore(Option<Arc<AtomicBool>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let was = self.0.take();
            CANCEL.with(|c| *c.borrow_mut() = was);
        }
    }
    let _restore = Restore(CANCEL.with(|c| c.borrow_mut().replace(flag)));
    f()
}

/// This thread's run is inside [`cancellable`] and its flag is set.
fn cancelled() -> bool {
    CANCEL.with(|c| {
        c.borrow()
            .as_ref()
            .is_some_and(|f| f.load(Ordering::SeqCst))
    })
}

/// A run stopped through [`cancellable`] before anything was written (`when`: where): said, told, refused.
fn stopped_unsent(when: &str, events: &mut dyn FnMut(IddbEvent), err: &mut dyn Write) -> i32 {
    let _ = writeln!(err, "stopped {when}: {NOTHING_SENT}");
    events(IddbEvent::Stopped {
        holds: NOTHING_SENT,
    });
    EXIT_REFUSED
}

/// Where a check is stopped ([`stopped_unsent`]).
const IN_CHECK: &str = "during the check, before any backup";
/// Where a re-read after the confirmation is stopped.
const IN_RECHECK: &str = "before the write";

// --- the tokens (taken by `super::permit_iddb`) ---

/// Gate 3b: the radio's `openfw_end` (physical), checked.
pub(crate) struct Room {
    pub(crate) openfw_end_phys: u32,
}
/// Gate 4: the chip UID; the database space as read (offset 0 on, area 1 whole and area 2 up to the file's end); the
/// radio's database as its reader saw it.
pub(super) struct Fresh {
    uid: [u32; 3],
    have: Vec<u8>,
    current: Option<Lookup>,
}
/// Gate 6: the runs in write order (page 0 erased, the changed pages, page 0), never empty; on the fast path, which
/// runs (by index) go over the X path, and how many pages are padded.
pub(super) struct Planned {
    runs: Vec<Run>,
    fast: Option<(std::collections::BTreeSet<usize>, usize)>,
}

// --- the gates ---

pub(crate) fn gate_room(
    t: &mut dyn Transport,
    timeout: Duration,
    pages: &[[u8; PAGE]],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<Room, i32> {
    let info = codeplug_info(&mut DebugLink::new(t, timeout)).map_err(|e| {
        refuse(
            err,
            &format!("{e}: the radio's openfw_end (where the database's area 2 ends) is unknown"),
        )
    })?;
    if !info.flash_writable {
        return Err(refuse(err, "CODEPLUG INFO says the flash can't be written"));
    }
    if info.openfw_eeprom != DM32_FLASH_BASE {
        return Err(refuse(
            err,
            &format!(
                "CODEPLUG INFO puts the codeplug at 0x{:X}, not 0x{DM32_FLASH_BASE:X}",
                info.openfw_eeprom
            ),
        ));
    }
    if info.flash_offset != DM32_FLASH_OFFSET {
        return Err(refuse(
            err,
            &format!(
                "CODEPLUG INFO puts openfw_flash at 0x{:X}, not 0x{:X}: the database's areas (openfw_flash + 0x30000 \
                 and + 0xB8000) would not be where this build writes them",
                u64::from(info.openfw_eeprom) + u64::from(info.flash_offset),
                DM32_FLASH_BASE + DM32_FLASH_OFFSET
            ),
        ));
    }
    let end = info.openfw_end_phys();
    check_openfw_end(end).map_err(|e| refuse(err, &e))?;
    let size = pages.len() * PAGE;
    if size > room(end) {
        let bytes = pages.concat();
        let fit = match fit_of(&bytes, end) {
            Some(n) => format!("{n} users (the lowest IDs) would fit"),
            None => "the file's records can't be read back to count how many would fit".into(),
        };
        return Err(refuse(
            err,
            &format!(
                "the database is {size} bytes and the radio (openfw_end 0x{end:06X}) has room for {}: {fit}",
                room(end)
            ),
        ));
    }
    let _ = writeln!(
        out,
        "the radio's room: openfw_end 0x{end:06X}, {} pages",
        room(end) / PAGE
    );
    Ok(Room {
        openfw_end_phys: end,
    })
}

/// The database space from offset 0, `n` pages, read with `R 1` in `chunk`s, area by area.
fn read_space(
    t: &mut dyn Transport,
    n: usize,
    env: &mut IddbEnv<'_>,
    err: &mut dyn Write,
) -> Result<Vec<u8>, i32> {
    let a1 = n.min(AREA1_SIZE as usize / PAGE);
    let spans = [(AREA1, a1), (AREA2, n - a1)];
    let mut out = Vec::with_capacity(n * PAGE);
    let total = n * PAGE;
    let started = Instant::now();
    let mut next_line = READ_LINE_PAGES * PAGE;
    let mut reader = CpsReader::new(t, env.write.read);
    let chunk = env.read_chunk;
    let events: &mut dyn FnMut(IddbEvent) = &mut *env.events;
    if cancelled() {
        return Err(stopped_unsent(IN_CHECK, events, err));
    }
    for (img, k) in spans.into_iter().filter(|&(_, k)| k > 0) {
        let phys = DM32_FLASH_BASE + img;
        let before = out.len();
        let mut line = |got: u32, _: u32| {
            let done = before + got as usize;
            events(IddbEvent::Read {
                done: done / PAGE,
                total: n,
            });
            if done >= next_line && done < total {
                next_line = done + READ_LINE_PAGES * PAGE;
                let el = started.elapsed().as_secs_f64();
                let _ = writeln!(
                    err,
                    "read: {done}/{total} bytes, {} elapsed, about {} left",
                    mmss(el as u64),
                    mmss((el * (total - done) as f64 / done as f64) as u64)
                );
            }
            // the batch's stop, between chunks (never true outside `cancellable`)
            cancelled()
        };
        let b = reader
            .read_range_until(1, phys, (k * PAGE) as u32, chunk, &mut line)
            .map_err(|e| refuse(err, &format!("the read failed at 0x{phys:06X}: {e}")))?;
        if b.len() != k * PAGE && cancelled() {
            return Err(stopped_unsent(IN_CHECK, events, err));
        }
        if b.len() != k * PAGE {
            return Err(refuse(err, &format!("the read at 0x{phys:06X} came short")));
        }
        out.extend_from_slice(&b);
        let _ = writeln!(
            err,
            "read: 0x{phys:X} +{} ({}%)",
            b.len(),
            out.len() * 100 / (n * PAGE)
        );
    }
    Ok(out)
}

fn gate_fresh(
    t: &mut dyn Transport,
    n: usize,
    sends: Option<&fast::Sends<'_>>,
    env: &mut IddbEnv<'_>,
    err: &mut dyn Write,
) -> Result<Fresh, i32> {
    let read_space =
        |t: &mut dyn Transport, n: usize, env: &mut IddbEnv<'_>, err: &mut dyn Write| match sends {
            Some(s) => fast::read_space(t, n, s, &mut *env.events, err),
            None => read_space(t, n, env, err),
        };
    let timeout = env.write.link_timeout;
    let uid = |t: &mut dyn Transport, err: &mut dyn Write| {
        uid_of(t, timeout).map_err(|e| refuse(err, &format!("cannot read the chip UID: {e}")))
    };
    let current = iddb_lookup(&mut DebugLink::new(t, timeout), 0).ok();
    let before = uid(t, err)?;
    let mut have = read_space(t, n, env, err)?;
    let mut now = uid(t, err)?;
    if now != before {
        let _ = writeln!(
            err,
            "the chip UID changed during the read (another radio on the cable?): reading again"
        );
        have = read_space(t, n, env, err)?;
        let again = uid(t, err)?;
        if again != now {
            return Err(refuse(
                err,
                "the chip UID changed again during the second read; check the cable and the radio",
            ));
        }
        now = again;
    }
    Ok(Fresh {
        uid: now,
        have,
        current,
    })
}

/// `Ok(None)`: the radio already holds every page of the file.
fn gate_plan(
    f: &Fresh,
    pages: &[[u8; PAGE]],
    sends: Option<&fast::Sends<'_>>,
    err: &mut dyn Write,
) -> Result<Option<Planned>, i32> {
    if let Some(s) = sends {
        let Some(fp) = fast::plan(&f.have, s) else {
            return Ok(None);
        };
        // the X path's pages are framed as 5b frames them
        let bad: Vec<String> =
            fp.x.iter()
                .filter_map(|&i| {
                    let r = &fp.runs[i];
                    merge_frames(r.addr, &r.bytes)
                        .err()
                        .map(|e| format!("page {} (image 0x{:05X}): {e}", page_of(r.addr), r.addr))
                })
                .collect();
        if !bad.is_empty() {
            for b in &bad {
                let _ = writeln!(err, "unframable on either path: {b}");
            }
            return Err(refuse(
                err,
                &format!(
                    "{} can't be sent safely over the fast protocol or the CPS shim",
                    plural(bad.len(), "page", "pages")
                ),
            ));
        }
        return Ok(Some(Planned {
            runs: fp.runs,
            fast: Some((fp.x, fp.padded)),
        }));
    }
    let held = |p: usize| &f.have[p * PAGE..(p + 1) * PAGE];
    let changed: Vec<usize> = (1..pages.len())
        .filter(|&p| held(p) != &pages[p][..])
        .collect();
    if changed.is_empty() && held(0) == &pages[0][..] {
        return Ok(None);
    }
    let mut runs = vec![Run {
        addr: page_addr(0),
        bytes: vec![0xFF; PAGE],
    }];
    runs.extend(changed.iter().map(|&p| Run {
        addr: page_addr(p),
        bytes: pages[p].to_vec(),
    }));
    runs.push(Run {
        addr: page_addr(0),
        bytes: pages[0].to_vec(),
    });
    let bad: Vec<String> = runs
        .iter()
        .filter_map(|r| {
            merge_frames(r.addr, &r.bytes).err().map(|e| {
                let p = page_of(r.addr);
                format!("page {p} (image 0x{:05X}): {e}", r.addr)
            })
        })
        .collect();
    if !bad.is_empty() {
        for b in &bad {
            let _ = writeln!(err, "unframable: {b}");
        }
        return Err(refuse(
            err,
            &format!(
                "{} can't be sent safely over the CPS shim",
                plural(bad.len(), "page", "pages")
            ),
        ));
    }
    Ok(Some(Planned { runs, fast: None }))
}

/// Database page number of a page's image address.
fn page_of(addr: u32) -> usize {
    let off = if addr >= AREA2 {
        addr - AREA2 + AREA1_SIZE
    } else {
        addr - AREA1
    };
    off as usize / PAGE
}

fn gate_backup(
    f: &Fresh,
    path: &Path,
    env: &IddbEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<BackedUp, i32> {
    save_backup(&f.have, path, &env.write.commit_ops, out, err)?;
    Ok(BackedUp)
}

/// Gate 8's second half: every planned page read again whole and compared with the fresh read.
fn recheck(
    t: &mut dyn Transport,
    f: &Fresh,
    p: &Planned,
    env: &mut IddbEnv<'_>,
    err: &mut dyn Write,
) -> Result<(), i32> {
    let mut pages: Vec<u32> = p.runs.iter().map(|r| r.addr).collect();
    pages.sort_unstable();
    pages.dedup();
    let n = pages.len();
    let _ = writeln!(
        err,
        "reading the {n} planned pages again before writing (about {} on the radio's link)",
        mmss((n as f64 * X_READ_PAGE_SECS) as u64)
    );
    let started = Instant::now();
    let mut reader = CpsReader::new(t, env.write.read);
    for (i, a) in pages.into_iter().enumerate() {
        if cancelled() {
            return Err(stopped_unsent(IN_RECHECK, &mut *env.events, err));
        }
        if i > 0 && i % READ_LINE_PAGES == 0 {
            let el = started.elapsed().as_secs_f64();
            let _ = writeln!(
                err,
                "read again: {i}/{n} pages, {} elapsed, about {} left",
                mmss(el as u64),
                mmss((el * (n - i) as f64 / i as f64) as u64)
            );
        }
        let got = reader
            .read_range(
                1,
                DM32_FLASH_BASE + a,
                PAGE as u32,
                PAGE as u16,
                &mut |_, _| {},
            )
            .map_err(|e| refuse(err, &format!("cannot read page 0x{a:05X} again: {e}")))?;
        let k = page_of(a);
        if got[..] != f.have[k * PAGE..(k + 1) * PAGE] {
            let _ = writeln!(err, "{CHANGED_AT_PROMPT} (database page {k})");
            return Err(EXIT_REFUSED);
        }
    }
    Ok(())
}

// --- check, confirmation, write ---

/// One radio's gates passed up to the confirmation ([`iddb_check`]): its port, the tokens, the plan, and the backup
/// already made. [`iddb_write`] takes it with a [`Confirmation`] for its hash.
pub struct Checked<T: Transport> {
    ro: ReadOnlyGuard<T>,
    identified: Identified,
    storage: StorageOk,
    room: Room,
    fresh: Fresh,
    planned: Planned,
    backed_up: BackedUp,
    backup: PathBuf,
    /// The file's bytes, its format and record count: what the lookup after the write expects.
    file: Vec<u8>,
    format: Option<char>,
    count: u32,
    hash: String,
    secs: f64,
}

impl<T: Transport> Checked<T> {
    /// The radio's chip UID, as gate 4 read it.
    pub fn uid(&self) -> [u32; 3] {
        self.fresh.uid
    }

    /// The plan's page writes: the N of `write N`.
    pub fn writes(&self) -> usize {
        self.planned.runs.len()
    }

    /// The plan's hash (64 hex digits), as `plan hash:` prints it.
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// The backup of the radio's database, made before any confirmation.
    pub fn backup(&self) -> &Path {
        &self.backup
    }

    /// About how long the write and its read-back take on the radio's real link, in seconds (the plan's estimate).
    pub fn secs(&self) -> f64 {
        self.secs
    }
}

/// What [`iddb_check`] came to.
// one per radio, moved once into the caller's hands: its size does not matter, and the caller matches on it unboxed
#[allow(clippy::large_enum_variant)]
pub enum CheckOutcome<T: Transport> {
    /// Every gate before the confirmation passed and the backup is made.
    Ready(Checked<T>),
    /// The radio already holds the file's database: nothing was sent, no backup made.
    Holds,
    /// Refused (the reason written): the exit code.
    Refused(i32),
}

/// Gate 8's first half, for one [`Checked`]: made only by [`confirm_typed`] and [`confirm_scripted`], and bound to the
/// plan's hash, so [`iddb_write`] writes only the plan it was given for.
pub struct Confirmation {
    hash: String,
}

/// The typed confirmation for any number of radios at once: `Some`, one per plan in order, only when the answer is
/// `write N` with N the sum of every plan's page writes.
pub fn confirm_typed<T: Transport>(
    plans: &[&Checked<T>],
    answer: &str,
) -> Option<Vec<Confirmation>> {
    let n: usize = plans.iter().map(|p| p.writes()).sum();
    (answer.trim() == format!("write {n}")).then(|| {
        plans
            .iter()
            .map(|p| Confirmation {
                hash: p.hash.clone(),
            })
            .collect()
    })
}

/// The scripted confirmation (`--yes` with `--expect-plan`): `Some` only when `expect_plan` is the plan's hash (case
/// aside).
pub fn confirm_scripted<T: Transport>(
    plan: &Checked<T>,
    expect_plan: &str,
) -> Option<Confirmation> {
    expect_plan
        .eq_ignore_ascii_case(&plan.hash)
        .then(|| Confirmation {
            hash: plan.hash.clone(),
        })
}

/// The gates over the port `open` gives, up to the confirmation: identify, storage, the room, the fresh read, the
/// plan, the backup, and the plan's lines on `out` up to `plan hash:`. `pages` is the file's (`file_name` names it in
/// the lines); `backup_at` is resolved before the port is opened ([`run_iddb_write_with`]).
#[allow(clippy::too_many_arguments)]
pub fn iddb_check<T: Transport + Simulated>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    port: &str,
    pages: &[[u8; PAGE]],
    file_name: &Path,
    backup_at: &BackupTarget,
    cps: bool,
    env: &mut IddbEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> CheckOutcome<T> {
    use CheckOutcome::Refused;
    let file_bytes = pages.concat();

    let mut ro = match open(port) {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return Refused(EXIT_REFUSED);
        }
    };
    let t: &mut dyn Transport = &mut ro;
    (env.events)(IddbEvent::Phase(Phase::Identify));
    let identified = match gate_identify(
        t,
        &env.write.identify,
        Area::Iddb,
        &env.write.known_good,
        err,
    ) {
        Ok(i) => i,
        Err(c) => return Refused(c),
    };
    // the round-trip fallback is the codeplug's alone: a build not known-good for `iddb` stays refused
    if !identified.known_good {
        return Refused(refuse(err, &crate::compat::describe(&identified.access)));
    }
    let storage = match gate_storage(t, env.write.link_timeout, err) {
        Ok(s) => s,
        Err(c) => return Refused(c),
    };
    let room_ok = match gate_room(t, env.write.link_timeout, pages, out, err) {
        Ok(r) => r,
        Err(c) => return Refused(c),
    };
    let route = crate::fast_path::choose(t, &identified.features, cps, true, err);
    if let crate::fast_path::Route::Fast(info) = &route
        && let Err(e) = crate::fast_path::same_end(info, room_ok.openfw_end_phys)
    {
        return Refused(refuse(err, &e));
    }
    let sends = route.is_fast().then(|| fast::Sends::new(pages));
    // area 1 whole, and area 2 up to the file's end
    let n_read = pages.len().max(AREA1_SIZE as usize / PAGE);
    (env.events)(IddbEvent::Phase(Phase::Read));
    let fresh = match gate_fresh(t, n_read, sends.as_ref(), env, err) {
        Ok(f) => f,
        Err(c) => return Refused(c),
    };
    let (new_format, new_count, new_what) = describe_file(&file_bytes, room_ok.openfw_end_phys);
    let now_what = fresh
        .current
        .as_ref()
        .map_or("unknown (the IDDB lookup failed)".into(), |l| {
            describe(l.format, l.records)
        });
    let _ = writeln!(out, "the radio holds: {now_what}");
    let _ = writeln!(
        out,
        "the file {}: {new_what}, {}",
        file_name.display(),
        plural(pages.len(), "page", "pages")
    );
    if new_format != Some('C') {
        let _ = writeln!(
            out,
            "note: the file is not a format C database the radio would read; after the write the radio shows {new_what}"
        );
    }
    let planned = match gate_plan(&fresh, pages, sends.as_ref(), err) {
        Ok(Some(p)) => p,
        Ok(None) => {
            let _ = writeln!(
                out,
                "the radio already holds this database: nothing was sent"
            );
            return CheckOutcome::Holds;
        }
        Err(c) => return Refused(c),
    };
    if cancelled() {
        return Refused(stopped_unsent(IN_CHECK, &mut *env.events, err));
    }
    (env.events)(IddbEvent::Phase(Phase::Backup));
    // the backup, by default in the radio's own folder: the UID just read
    let backup = match backup_path(backup_at, "iddb-before-write", &fresh.uid, err) {
        Ok(p) => p,
        Err(c) => return Refused(c),
    };
    let backed_up = match gate_backup(&fresh, &backup, env, out, err) {
        Ok(b) => b,
        Err(c) => return Refused(c),
    };
    // --- gate 8 ---
    let n_writes = planned.runs.len();
    let hash = hash_runs(HASH_DOMAIN, &fresh.uid, &planned.runs, None);
    let bytes: usize = planned.runs.iter().map(|r| r.bytes.len()).sum();
    let secs = match &planned.fast {
        None => x_iddb_secs(n_writes, bytes),
        // the re-read: SUMS of the planned pages; three sessions, each block by its compressed size and verified by
        // SUMS; the X path's pages as 5b's, read back once (their re-read is in the SUMS)
        Some((x, _)) => {
            let streams: Vec<usize> = planned
                .runs
                .iter()
                .enumerate()
                .filter(|(i, _)| !x.contains(i))
                .map(|(_, r)| stream_len(r.bytes[..].try_into().expect("a page")))
                .collect();
            read_secs(n_writes - 1, 0)
                + write_secs(3, &streams)
                + if x.is_empty() {
                    0.0
                } else {
                    x_write_secs(x.len(), x.len() * PAGE) + x.len() as f64 * X_READ_PAGE_SECS
                }
        }
    };
    let _ = writeln!(
        out,
        "radio: {} (UID ...{:04X})",
        identified.board,
        fresh.uid[2] & 0xFFFF
    );
    let _ = writeln!(
        out,
        "plan: {n_writes} page writes ({} changed of {}), {bytes} bytes: page 0 erased first (from then on the radio \
         has no database), then each changed page, then page 0 last",
        n_writes - 2,
        pages.len() - 1
    );
    if let Some((x, padded)) = &planned.fast {
        let _ = writeln!(
            out,
            "path: the fast protocol, {} (three sessions, each verified by CRC-32 before its COMMIT)",
            plural(n_writes - x.len(), "block", "blocks")
        );
        if *padded > 0 {
            let _ = writeln!(
                out,
                "  {} padded: the last byte of a record page, which the radio's reader never reads, set so its frame \
                 can be sent safely",
                plural(*padded, "page", "pages")
            );
        }
        if !x.is_empty() {
            let list: Vec<String> = x
                .iter()
                .map(|&i| format!("page {}", page_of(planned.runs[i].addr)))
                .collect();
            let _ = writeln!(
                out,
                "  {} over the X path (the fast protocol can't frame {}), after the fast session of its step; \
                 everything after it too: {}",
                plural(x.len(), "page write", "page writes"),
                if x.len() == 1 { "it" } else { "them" },
                list.join(", ")
            );
        }
    }
    let _ = writeln!(
        out,
        "about {} to write and read back (the radio's real link; Ctrl-C between pages stops it)",
        plural((secs / 60.0).ceil() as usize, "minute", "minutes")
    );
    let _ = writeln!(out, "plan hash: {hash}");
    CheckOutcome::Ready(Checked {
        ro,
        identified,
        storage,
        room: room_ok,
        fresh,
        planned,
        backed_up,
        backup,
        file: file_bytes,
        format: new_format,
        count: new_count,
        hash,
        secs,
    })
}

/// After the confirmation: the chip UID and every planned page read again, then the write. `ok` must be `plan`'s own
/// [`Confirmation`]; one for another plan is a caller's bug, refused with nothing sent (and a panic in a debug build).
/// Returns the exit code (see `iddb write --help`).
pub fn iddb_write<T: Transport>(
    plan: Checked<T>,
    ok: Confirmation,
    env: &mut IddbEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    debug_assert!(
        ok.hash == plan.hash,
        "iddb_write was given the confirmation of another plan"
    );
    if ok.hash != plan.hash {
        return refuse(err, "the confirmation given is not this plan's");
    }
    let Checked {
        mut ro,
        identified,
        storage,
        room: room_ok,
        fresh,
        planned,
        backed_up,
        backup,
        file: file_bytes,
        format: new_format,
        count: new_count,
        ..
    } = plan;
    // from here to the end the computer must not sleep: held until this returns
    let _awake = (env.write.keep_awake)(err);
    (env.events)(IddbEvent::Phase(Phase::Recheck));
    let t: &mut dyn Transport = &mut ro;
    match uid_of(t, env.write.link_timeout) {
        Ok(u) if u == fresh.uid => {}
        Ok(_) => {
            return refuse(
                err,
                "a different radio is on the cable (its chip UID changed since the read); run the write again",
            );
        }
        Err(e) => return refuse(err, &format!("cannot read the chip UID again: {e}")),
    }
    let rechecked = match &planned.fast {
        // one SUMS exchange: the stop is looked at before it, and after it (before anything is written)
        Some(_) if cancelled() => Err(stopped_unsent(IN_RECHECK, &mut *env.events, err)),
        Some(_) => fast::recheck(t, &fresh.have, &planned.runs, err),
        None => recheck(t, &fresh, &planned, env, err),
    };
    if let Err(c) = rechecked {
        return c;
    }
    if cancelled() {
        return stopped_unsent(IN_RECHECK, &mut *env.events, err);
    }
    // the confirmation is this plan's, and the radio is as it was when it was given
    let Confirmation { hash: _ } = ok;
    let confirmed = Confirmed;

    // --- every gate passed ---
    let area = IddbArea {
        openfw_end_phys: room_ok.openfw_end_phys,
    };
    let runs = planned.runs.clone();
    let fast_x = planned.fast.as_ref().map(|(x, _)| x.clone());
    let p = super::permit_iddb(
        identified, storage, &room_ok, &fresh, &planned, backed_up, confirmed,
    );
    let check = Check {
        file: &file_bytes,
        count: new_count,
        format: new_format,
        openfw_end_phys: area.openfw_end_phys,
    };
    if let Some(x) = fast_x {
        if let Err(e) = (env.arm_stop)() {
            return refuse(err, &e);
        }
        return fast::write_database(ro, p, area, &runs, &x, env, &check, &backup, out, err);
    }
    let mut guard = match WriteGuard::new_iddb(ro, p, area) {
        Ok(g) => g.with_reply_timeout(env.write.reply_timeout),
        Err(e) => {
            return refuse(
                err,
                &format!("the write guard refused the database session: {e}"),
            );
        }
    };
    if let Err(e) = (env.arm_stop)() {
        return refuse(err, &e);
    }
    write_database(&mut guard, &runs, env, &check, &backup, out, err)
}

// --- the command ---

/// `iddb write`: the checks before the port is opened, [`iddb_check`], the confirmation (typed, or `--yes`), then
/// [`iddb_write`]. Returns the exit code (see `iddb write --help`).
pub fn run_iddb_write_with<T: Transport + Simulated>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    port: &str,
    req: &IddbWriteRequest,
    env: &mut IddbEnv<'_>,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    // --- before the port is opened ---
    if let Err(c) = check_scripted::<T>(
        req.expect_plan.as_deref(),
        req.yes,
        req.dry_run,
        req.allow_scripted,
        err,
    ) {
        return c;
    }
    let backup_at = match backup_target(req.backup.as_deref(), env.write.data_dir.as_deref(), err) {
        Ok(at) => at,
        Err(c) => return c,
    };
    let pages = match crate::iddb_cmd::load_db(&req.file) {
        Ok(p) => p,
        Err(e) => return refuse(err, &e),
    };

    let plan = match iddb_check(
        open, port, &pages, &req.file, &backup_at, req.cps, env, out, err,
    ) {
        CheckOutcome::Ready(p) => p,
        CheckOutcome::Holds => return 0,
        CheckOutcome::Refused(c) => return c,
    };
    let hash = plan.hash.clone();
    let n_writes = plan.writes();
    if !req.yes && !req.dry_run {
        let _ = writeln!(
            err,
            "plan hash {hash}: {n_writes} page writes on {} (UID ...{:04X})",
            plan.identified.board,
            plan.fresh.uid[2] & 0xFFFF
        );
    }
    let mismatch = |want: &str, err: &mut dyn Write| {
        refuse(
            err,
            &format!(
                "the plan's hash is {hash}, not the expected {want}: the radio or the file changed since the dry run"
            ),
        )
    };
    if let Some(want) = &req.expect_plan
        && !want.eq_ignore_ascii_case(&hash)
    {
        return mismatch(want, err);
    }
    if req.dry_run {
        let _ = writeln!(out, "dry run: nothing was sent");
        return 0;
    }
    let ok = if req.yes {
        // on a real port `check_scripted` required --expect-plan, compared above; on the sim it may be left out, and
        // the plan is then taken as it is
        let want = req.expect_plan.as_deref().unwrap_or(&hash);
        match confirm_scripted(&plan, want) {
            Some(ok) => ok,
            None => return mismatch(want, err),
        }
    } else {
        let _ = writeln!(err, "{DONT_TOUCH_IDDB}");
        let _ = write!(
            err,
            "Type `write {n_writes}` ({n_writes} = the number of page writes) to write them, anything else to stop: "
        );
        let _ = err.flush();
        let mut answer = String::new();
        let got = confirm.read_line(&mut answer);
        let answer = answer.trim();
        match got {
            Ok(0) | Err(_) => {
                let _ = writeln!(err);
                let _ = writeln!(
                    out,
                    "no confirmation (not a terminal, or no answer): a dry run, nothing was sent"
                );
                return 0;
            }
            Ok(_) if answer.is_empty() => {
                let _ = writeln!(out, "no confirmation: a dry run, nothing was sent");
                return 0;
            }
            Ok(_) => match confirm_typed(&[&plan], answer).and_then(|mut v| v.pop()) {
                Some(ok) => ok,
                None => {
                    let _ = writeln!(
                        err,
                        "the answer was not `write {n_writes}`: not confirmed, nothing was sent"
                    );
                    return EXIT_NOT_CONFIRMED;
                }
            },
        }
    };
    iddb_write(plan, ok, env, out, err)
}

/// What the lookup after the write expects.
struct Check<'a> {
    file: &'a [u8],
    count: u32,
    format: Option<char>,
    openfw_end_phys: u32,
}

/// A read-back progress line every this many pages (256 KB).
const READ_LINE_PAGES: usize = 64;

fn mmss(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Progress of the page writes: done of the plan's, elapsed, and time left including the read-back still to come.
struct Clock {
    started: Instant,
    done: usize,
    total: usize,
    /// Pages the read-back after the writes will read.
    read_pages: usize,
}

impl Clock {
    fn line(&mut self, sector: u32, err: &mut dyn Write, events: &mut dyn FnMut(IddbEvent)) {
        self.done += 1;
        let el = self.started.elapsed().as_secs_f64();
        let writes_left = el * (self.total - self.done) as f64 / self.done as f64;
        let left = writes_left + self.read_pages as f64 * X_READ_PAGE_SECS;
        let _ = writeln!(
            err,
            "iddb write: page writes {}/{} (page {}), {} elapsed, about {} left{}",
            self.done,
            self.total,
            page_of(sector),
            mmss(el as u64),
            mmss(left as u64),
            if self.read_pages == 0 {
                String::new()
            } else {
                format!(" (with the read-back of {} pages)", self.read_pages)
            }
        );
        events(IddbEvent::Pages {
            done: self.done,
            total: self.total,
            secs_left: left as u64,
        });
    }
}

fn send<T: Transport>(
    guard: &mut WriteGuard<T>,
    runs: &[Run],
    clock: &mut Clock,
    pacing: &mut Pacing<'_>,
    stop: &mut dyn FnMut() -> bool,
    events: &mut dyn FnMut(IddbEvent),
    err: &mut dyn Write,
) -> Result<(), WriteError> {
    let err = std::cell::RefCell::new(err);
    write_runs_noted(
        guard,
        runs,
        |p| clock.line(p.sector, &mut **err.borrow_mut(), events),
        pacing,
        stop,
        &mut |m| {
            let _ = writeln!(err.borrow_mut(), "iddb write: {m}");
        },
    )
    .map(|_| ())
}

/// Read `pages` back with progress lines (one first, then every [`READ_LINE_PAGES`]), Ctrl-C seen before each page.
fn read_back<T: Transport>(
    guard: &mut WriteGuard<T>,
    what: &str,
    pages: &[(u32, Vec<u8>)],
    timing: CpsTiming,
    stop: &mut dyn FnMut() -> bool,
    events: &mut dyn FnMut(IddbEvent),
    err: &mut dyn Write,
) -> Result<crate::write::Verified, VerifyError> {
    let n = pages.len();
    if n > 1 {
        let _ = writeln!(
            err,
            "iddb write: reading back {what} ({n} pages, about {} on the radio's link)",
            mmss((n as f64 * X_READ_PAGE_SECS) as u64)
        );
    }
    let started = Instant::now();
    let read = verify_pages_until(guard, pages, timing, &mut |done, total| {
        events(IddbEvent::Read { done, total });
        if done > 0 && done % READ_LINE_PAGES == 0 {
            let el = started.elapsed().as_secs_f64();
            let left = el * (total - done) as f64 / done as f64;
            let _ = writeln!(
                err,
                "iddb write: read back {done}/{total} pages, {} elapsed, about {} left",
                mmss(el as u64),
                mmss(left as u64)
            );
        }
        stop()
    });
    if read.is_ok() {
        events(IddbEvent::Read { done: n, total: n });
    }
    read
}

fn bk(backup: &Path, err: &mut dyn Write) {
    let _ = writeln!(
        err,
        "the backup of the database pages it held before is {}",
        backup.display()
    );
}

/// What a write that stopped at page 0's erase (its write or its read-back) leaves: no other page was sent.
pub const OLD_OR_NONE: &str = "no other page was sent. Page 0 may be as it was, erased, or partly erased with its \
     old header (a write frame cut short is still acknowledged): the radio has its old database (perhaps missing \
     records of its first page) or none. Run `rf-tui iddb write` again; it reads the radio afresh";

/// [`OLD_OR_NONE`] on the fast path, where page 0 was sent over the fast protocol (cps_fast.c). A cut on the line
/// can't leave page 0 part written there: the radio decodes and checks a block whole and only then rewrites its
/// sector, at END, in one journaled rewrite (`op_end` :528-559, `codeplug_kv_commit`, storage.c :471-514); a request
/// cut short is not taken at all (the debug link's parser drops a frame that stalls, `DL_FRAME_TIMEOUT_MS`, and one
/// filled out with later bytes fails its CRC-16); step 1's session holds no other block. A failure inside the radio's
/// rewrite can: `storage_sector_write` erases and programs the target after the journal's header, and an erase or
/// compare that fails there is refused FLASH (cps_fast.c :551-553) with the sector partly erased, the old header
/// perhaps intact, while the radio runs on. Only the journal's replay at the next boot (storage.c :216-246) finishes
/// it, so the words tell the user to restart first. The same holds behind a lost END answer, and after a power cut.
pub const OLD_OR_NONE_FAST: &str = "no other page was sent. A cut on the line can't leave page 0 part written: the \
     radio rewrites a page in one step when its END arrives, and a request cut short is not taken. A flash failure \
     inside the radio (a FLASH refusal, or one behind a lost answer) can leave it partly erased until the radio \
     restarts, when it finishes the erase. Restart the radio, then run `rf-tui iddb write` again; it reads the radio \
     afresh. After the restart page 0 is as it was or erased, and the radio has its old database or none";

/// The write itself, 4.3's order, then `C 5`, then the lookup.
fn write_database<T: Transport>(
    guard: &mut WriteGuard<T>,
    runs: &[Run],
    env: &mut IddbEnv<'_>,
    check: &Check<'_>,
    backup: &Path,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let (erase, rest) = runs.split_first().expect("a plan is never empty");
    let (last, middle) = rest.split_last().expect("page 0 last");
    let mut clock = Clock {
        started: Instant::now(),
        done: 0,
        total: runs.len(),
        read_pages: runs.len() - 1,
    };
    let IddbEnv {
        write,
        stop,
        events,
        ..
    } = env;
    let stop: &mut dyn FnMut() -> bool = &mut **stop;
    let events: &mut dyn FnMut(IddbEvent) = &mut **events;
    let stopped = |holds: &'static str, events: &mut dyn FnMut(IddbEvent)| {
        events(IddbEvent::Stopped { holds });
    };
    // a failure that is not a stop: what the radio holds, as its lines end
    let gave_up = |holds: &'static str, events: &mut dyn FnMut(IddbEvent)| {
        events(IddbEvent::Failed { holds });
    };
    events(IddbEvent::Phase(Phase::Erase));
    // 1. page 0 erased, and read back: an X 2 cut short is still acknowledged and its sector committed with what
    // came, which could keep the old header over the new pages written next
    if let Err(e) = send(
        guard,
        std::slice::from_ref(erase),
        &mut clock,
        &mut write.pacing,
        stop,
        events,
        err,
    ) {
        let _ = writeln!(err, "{e}");
        if e.nothing_committed {
            let _ = writeln!(
                err,
                "nothing was written: the radio's database is as it was"
            );
        } else {
            let _ = writeln!(err, "{OLD_OR_NONE}");
        }
        if e.class == FailClass::Stopped {
            // asked before the erase's X 1: nothing of it was sent
            stopped(OLD_DATABASE, events);
        } else if e.nothing_committed {
            gave_up(OLD_DATABASE, events);
        } else {
            gave_up(OLD_OR_NONE, events);
        }
        bk(backup, err);
        return EXIT_WRITE_FAILED;
    }
    let erased = [(erase.addr, vec![0xFF; PAGE])];
    let erase_ok = match read_back(guard, "page 0", &erased, write.read, stop, events, err) {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(err, "page 0's erase: {e}");
            let _ = writeln!(err, "{OLD_OR_NONE}");
            if e.failure == VerifyFailure::Stopped {
                stopped(OLD_OR_NONE, events);
            } else {
                gave_up(OLD_OR_NONE, events);
            }
            bk(backup, err);
            return EXIT_WRITE_FAILED;
        }
    };
    // 1b. C 5: the session that committed the erase ends, so the radio reads its header again (codeplug_written
    // moves codeplug_serial, which dmr_iddb_count follows) and finds none: from here to page 0's final write a call
    // it hears finds no database, rather than the header gate 4's lookup cached looked up against pages being
    // rewritten. The next X 1 is simply the next request of a new session (cps_openfw.c keeps no session state
    // beyond the pending sector, which C 5 has dropped). C 5's other effects are the closing C 5's: the codeplug
    // reloaded, and a stored "use anyway" of a foreign codeplug dropped (codeplug.c codeplug_written).
    if let Err(e) = close(guard, erase_ok) {
        let _ = writeln!(
            err,
            "page 0 is erased, but ending the session after it (C 5) failed ({e}): stopped before any other page"
        );
        let _ = writeln!(err, "{NO_DATABASE_NOW}");
        gave_up(NO_DATABASE_NOW, events);
        bk(backup, err);
        return EXIT_WRITE_FAILED;
    }
    let failed = |what: &dyn std::fmt::Display, err: &mut dyn Write| {
        let _ = writeln!(err, "{what}");
        let _ = writeln!(err, "{NO_DATABASE_NOW}");
        bk(backup, err);
        EXIT_WRITE_FAILED
    };
    // 2. every other changed page, then their read-back: page 0 stays erased unless every one of them is right
    events(IddbEvent::Phase(Phase::Pages));
    if let Err(e) = send(
        guard,
        middle,
        &mut clock,
        &mut write.pacing,
        stop,
        events,
        err,
    ) {
        if e.class == FailClass::Stopped {
            stopped(NO_DATABASE_NOW, events);
        } else {
            gave_up(NO_DATABASE_NOW, events);
        }
        return failed(&e, err);
    }
    let expected: Vec<(u32, Vec<u8>)> = middle.iter().map(|r| (r.addr, r.bytes.clone())).collect();
    events(IddbEvent::Phase(Phase::ReadBack));
    if let Err(e) = read_back(
        guard,
        "the written pages",
        &expected,
        write.read,
        stop,
        events,
        err,
    ) {
        if e.failure == VerifyFailure::Stopped {
            stopped(NO_DATABASE_NOW, events);
            let _ = writeln!(
                err,
                "every changed page was written; the read-back stopped before page {} (Ctrl-C), so the pages from \
                 there on are unchecked",
                page_of(e.addr)
            );
        } else {
            gave_up(NO_DATABASE_NOW, events);
        }
        return failed(&e, err);
    }
    // 3. page 0, read back. A failed send that may have reached the radio may still have committed it (a lost X 3
    // reply, a power cut after the flash was programmed): no database, or the new one whole. Stopped before its X 1
    // (Ctrl-C) or refused at every X 1, page 0 is still erased
    events(IddbEvent::Phase(Phase::Close));
    if let Err(e) = send(
        guard,
        std::slice::from_ref(last),
        &mut clock,
        &mut write.pacing,
        stop,
        events,
        err,
    ) {
        if e.nothing_committed {
            if e.class == FailClass::Stopped {
                stopped(NO_DATABASE_NOW, events);
            } else {
                gave_up(NO_DATABASE_NOW, events);
            }
            return failed(&e, err);
        }
        let _ = writeln!(err, "{e}");
        let _ = writeln!(err, "{NONE_OR_NEW}");
        gave_up(NONE_OR_NEW, events);
        bk(backup, err);
        return EXIT_WRITE_FAILED;
    }
    let ok = match read_back(
        guard,
        "page 0",
        &[(last.addr, last.bytes.clone())],
        write.read,
        stop,
        events,
        err,
    ) {
        Ok(v) => v,
        Err(e) if e.failure == VerifyFailure::Stopped => {
            // every other page verified, page 0 written but unchecked: the new database whole, or (page 0 wrong)
            // none that a re-run would not fix
            stopped(NONE_OR_NEW, events);
            let _ = writeln!(
                err,
                "stopped (Ctrl-C) after page 0 was written, before it was read back: every other page is written and \
                 verified, and the radio holds the new header unchecked. No closing C 5 was sent: the radio reads the \
                 header when its session ends (about 10 s) or it restarts. Run `rf-tui iddb write` again to check (it \
                 finds nothing to write if page 0 is right)"
            );
            bk(backup, err);
            return EXIT_WRITE_FAILED;
        }
        Err(e) => {
            let _ = writeln!(err, "{e}");
            let _ = writeln!(
                err,
                "every other page was written and verified; page 0 did not read back as written"
            );
            let _ = writeln!(err, "{NONE_OR_NEW}");
            gave_up(NONE_OR_NEW, events);
            bk(backup, err);
            return EXIT_WRITE_FAILED;
        }
    };
    let _ = writeln!(
        out,
        "written and verified: {} in {}s",
        plural(runs.len(), "page write", "page writes"),
        clock.started.elapsed().as_secs()
    );
    // 4. C 5: the radio reads the new header only after a writing session ends
    if let Err(e) = close(guard, ok) {
        let _ = writeln!(
            err,
            "written and verified, but closing the session (C 5) failed ({e}); the radio reads the new database when \
             its session ends or it restarts"
        );
        return EXIT_CLOSE_FAILED;
    }
    events(IddbEvent::Phase(Phase::Lookup));
    lookup_after(guard, check, write.link_timeout, out, err)
}

/// After `C 5`: the radio's lookup shows the file's format and count, and the text of up to three of its IDs.
fn lookup_after(
    t: &mut dyn Transport,
    c: &Check<'_>,
    timeout: Duration,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut link = DebugLink::new(t, timeout);
    let head = match iddb_lookup(&mut link, 0) {
        Ok(l) => l,
        Err(e) => {
            let _ = writeln!(
                err,
                "written and verified, but the radio's lookup failed: {e}"
            );
            return EXIT_LOOKUP_MISMATCH;
        }
    };
    let _ = writeln!(
        out,
        "the radio looks up: {}",
        describe(head.format, head.records)
    );
    let want_format = c.format.map_or(0, |f| f as u8);
    if head.format != want_format || head.records != c.count {
        let _ = writeln!(
            err,
            "the radio's lookup shows {}, not the file's {}",
            describe(head.format, head.records),
            describe(want_format, c.count)
        );
        return EXIT_LOOKUP_MISMATCH;
    }
    let none_checked = |out: &mut dyn Write| {
        let _ = writeln!(
            out,
            "no IDs checked: the file's records can't be read back (it is not a format C database), so only the \
             format and count were compared"
        );
        0
    };
    let Ok(file) = decode_in(file_reader(c.file), c.openfw_end_phys.min(DM32_OPENFW_END)) else {
        return none_checked(out);
    };
    let Ok(recs) = file.records() else {
        return none_checked(out);
    };
    let mut asked = 0;
    let picks = [0, recs.len() / 2, recs.len().saturating_sub(1)];
    for &i in picks.iter().filter(|&&i| i < recs.len()) {
        let id = recs[i].id;
        let want = file.lookup(id);
        match iddb_lookup(&mut link, id) {
            Ok(l) if l.found && Some(&l.text) == want.as_ref() => asked += 1,
            Ok(_) => {
                let _ = writeln!(
                    err,
                    "the radio's lookup of DMR ID {id} does not give the file's text"
                );
                return EXIT_LOOKUP_MISMATCH;
            }
            Err(dm32_proto::iddb::LookupError::StreamHazard { .. }) => {}
            Err(e) => {
                let _ = writeln!(err, "the radio's lookup of DMR ID {id} failed: {e}");
                return EXIT_LOOKUP_MISMATCH;
            }
        }
    }
    if asked == 0 {
        let _ = writeln!(
            out,
            "no IDs checked: none of the file's IDs could be asked over the link (or it holds none), so only the \
             format and count were compared"
        );
    } else {
        let _ = writeln!(
            out,
            "{} looked up on the radio as written",
            plural(asked, "ID", "IDs")
        );
    }
    0
}
