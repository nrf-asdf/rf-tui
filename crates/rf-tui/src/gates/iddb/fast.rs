//! `iddb write` over the fast protocol (stage 5c; cps-fast.md 7.1, iddb-compact.md 4.3). The gates are 5b's: this
//! child builds no token and mints nothing. What differs:
//!
//! - **Gate 4** reads the database space by SUMS, then READ only for the pages that are neither blank nor the file's
//!   own page by CRC-32 (`Sends::known`: the design's "delta against a cached image, never trusted without the CRC").
//!   The same file already on the radio is then a few SUMS, and the plan below is empty: nothing is written.
//! - **Gate 6** plans the pages whose bytes differ from the page this write would send ([`Sends::get`]), in 4.3's
//!   order. A page whose block the fast protocol can't frame ([`preflight`]) is padded when it is a format C record
//!   page (below), and otherwise goes over the X path (its frames checked as 5b checks them).
//! - **Gate 8's re-read** is SUMS of the planned pages, each CRC-32 the fresh read's.
//!
//! # Padding a record page (the ledger's CRC-hazard ruling)
//!
//! About one block in 5,500 holds a hazard pair in its own CRC-32, which is in the BLOCK frame whatever the encoding.
//! For a format C record page the last byte (4095) is free: the radio's reader never interprets it. `compact_lookup`
//! (core/codeplug/dmr_iddb.c :294-352) seeks to the page (`seek(&r, at, at + C_PAGE)`), reads the record count (two
//! bytes) and then exactly `count` records, each a LEB128 ID and three tokens (`token`, :211-237: a code is one or two
//! bytes, a literal its length byte and `ceil(6 x chars / 8)` bytes, a byte above 0xF0 stops the page), returning at
//! the ID or past it; `compact_text` (:264-292) seeks back to a literal's own bytes (`t->at`, inside the record) or to
//! the dictionary. The 32-byte window (`next`, :189-203) fetches bytes ahead but only those consumed are ever looked
//! at. So no byte after the last record's last token is read, and iddb-compact.md 3.4 says the same ("The rest of the
//! page is 0xFF"); the host decoder ([`dm32_codeplug::iddb`] `compact_page`) and the web app's parse records the same
//! way. A page is padded only when it is a page the index lists, inside the header's record range (from `first`,
//! header bytes 6..8, below `size / 4096`), in a file whose index, dictionary table and every dictionary string lie
//! below `first` (so no read of those can land on the byte; [`record_pages`]), its records parse by those rules and
//! end before byte 4095, and byte 4095 is 0xFF in the file:
//! then byte 4095 becomes the first value from 0x00 up for which the block can be framed. Deterministic, so the same
//! file always gives the same page, and the plan compares the radio with it: a re-run finds nothing to write. The
//! page differs from the file in that byte only. Any other page (the header, the index, the dictionary, a format N
//! database) that can't be framed goes over the X path.
//!
//! # The write
//!
//! One [`FastWriteGuard`] with [`Purpose::Iddb`], sessions in 4.3's order, each verified by SUMS of its pages before
//! its COMMIT ([`crate::write::verify_sums`] / [`crate::write::commit_fast`]); the COMMIT ends the session, and the
//! radio reads its database header again (`codeplug_serial()` moves, as at 5b's `C 5`):
//!
//! 1. page 0 erased (a blank block), COMMIT: from here the radio has no database;
//! 2. every other changed page, COMMIT;
//! 3. page 0, COMMIT; then 5b's lookup.
//!
//! A page for the X path is sent after the fast session of its step: the guard becomes a stage 4 `WriteGuard` with
//! the same area ([`FastWriteGuard::into_x_guard`], no second permit), 5b's writer and read-back send it, and
//! everything after goes over the X path too (the X guard does not turn back), closing with `C 5` where 5b does
//! (after page 0's erase, and at the end). Ctrl-C is seen before each page; a stopped fast session is ABORTed.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use dm32_codeplug::iddb::PAGE;
use dm32_codeplug::plan::Run;
use dm32_proto::fast::{FastLink, FastWriteGuard, Purpose, REPLY_TIMEOUT, preflight};
use dm32_proto::guard::{IddbArea, ReadOnlyGuard, WriteGuard, WritePermit};
use dm32_proto::lz4::crc32;
use dm32_proto::transport::Transport;

use super::{
    Check, Clock, EXIT_CLOSE_FAILED, EXIT_REFUSED, EXIT_WRITE_FAILED, IddbEnv, IddbEvent,
    NO_DATABASE_NOW, NONE_OR_NEW, OLD_DATABASE, OLD_OR_NONE, OLD_OR_NONE_FAST, Phase,
    READ_LINE_PAGES, bk, close, lookup_after, mmss, page_of, read_back, refuse, send,
};
use crate::fast_path::SESSION_ENDED;
use crate::iddb_cmd::page_addr;
use crate::write::{VerifyError, VerifyFailure, commit_fast, verify_sums};

/// What a file page goes to the radio as.
#[derive(Clone)]
pub(super) enum Send {
    /// Over the fast protocol: the page, padded or not.
    Fast { page: Box<[u8; PAGE]>, padded: bool },
    /// Over the X path: no encoding frames it, and it can't be padded.
    X,
}

/// The file's pages and how each is sent, worked out when first asked (only pages the radio doesn't already hold).
pub(super) struct Sends<'a> {
    pages: &'a [[u8; PAGE]],
    /// The record pages the index lists, each in the header's record range (`first..size/4096`), when no other
    /// section the radio reads reaches past `first` (format C only; see [`record_pages`]).
    records: Option<BTreeSet<usize>>,
    cache: RefCell<BTreeMap<usize, Send>>,
}

impl<'a> Sends<'a> {
    pub(super) fn new(pages: &'a [[u8; PAGE]]) -> Self {
        Self {
            pages,
            records: record_pages(pages),
            cache: RefCell::new(BTreeMap::new()),
        }
    }

    /// How page `k` goes.
    pub(super) fn get(&self, k: usize) -> Send {
        if let Some(s) = self.cache.borrow().get(&k) {
            return s.clone();
        }
        let page = &self.pages[k];
        let addr = page_addr(k);
        let s = if preflight(&[(addr, page)]).is_ok() {
            Send::Fast {
                page: Box::new(*page),
                padded: false,
            }
        } else {
            match self.pad(k) {
                Some(p) => Send::Fast {
                    page: Box::new(p),
                    padded: true,
                },
                None => Send::X,
            }
        };
        self.cache.borrow_mut().insert(k, s.clone());
        s
    }

    /// Record page `k` with byte 4095 set so its block can be framed (see the module docs), or `None`.
    fn pad(&self, k: usize) -> Option<[u8; PAGE]> {
        if !self.records.as_ref()?.contains(&k) {
            return None;
        }
        let page = &self.pages[k];
        if page[PAGE - 1] != 0xFF || records_end(page)? >= PAGE - 1 {
            return None;
        }
        (0..0xFFu8).find_map(|v| {
            let mut p = *page;
            p[PAGE - 1] = v;
            preflight(&[(page_addr(k), &p)]).is_ok().then_some(p)
        })
    }

    /// The bytes page `k` would be sent as, when the radio's page has CRC-32 `crc` and they match: the radio already
    /// holds it (by its CRC; never trusted without it).
    pub(super) fn known(&self, k: usize, crc: u32) -> Option<[u8; PAGE]> {
        let page = self.pages.get(k)?;
        if crc32(page) == crc {
            return Some(*page);
        }
        match self.get(k) {
            Send::Fast { page, padded: true } if crc32(&page[..]) == crc => Some(*page),
            _ => None,
        }
    }
}

/// The pages padding may touch: a format C header (iddb-compact.md 3.1), and every section the radio reads other
/// than the record pages within the pages before `first`: the index (`index + 5 x entries`), the dictionary's table
/// (`table + 3 x dict`) and every string it points to (its length byte and `ceil(6 x len / 8)` characters), so no
/// read of a header, index or dictionary byte can land in a record page; then only the pages the index lists, inside
/// `first..size/4096`. Anything else (a foreign file laid out otherwise, format N): `None`, no padding.
fn record_pages(pages: &[[u8; PAGE]]) -> Option<BTreeSet<usize>> {
    let h = &pages[0];
    if &h[..5] != b"IdC\0\x01" {
        return None;
    }
    let le = |b: &[u8]| b.iter().rev().fold(0usize, |a, &x| a << 8 | usize::from(x));
    let byte = |off: usize| pages.get(off / PAGE).map(|p| p[off % PAGE]);
    let first = le(&h[6..8]);
    let size = le(&h[12..16]);
    let (index, entries, dict) = (le(&h[16..20]), le(&h[20..22]), le(&h[22..24]));
    let (table, strings) = (le(&h[24..28]), le(&h[28..32]));
    let limit = first.checked_mul(PAGE)?;
    if first == 0 || index + 5 * entries > limit || table + 3 * dict > limit || strings > limit {
        return None;
    }
    for e in 0..dict {
        let at = table + 3 * e;
        let off = le(&[byte(at)?, byte(at + 1)?, byte(at + 2)?]);
        let len = usize::from(byte(strings + off)?);
        if strings + off + 1 + (6 * len).div_ceil(8) > limit {
            return None;
        }
    }
    let end = (size / PAGE).min(pages.len());
    let mut out = BTreeSet::new();
    for i in 0..entries {
        let at = index + 5 * i;
        let p = le(&[byte(at + 3)?, byte(at + 4)?]);
        if (first..end).contains(&p) {
            out.insert(p);
        }
    }
    Some(out)
}

/// Where a format C record page's records end, read as the radio reads them (dmr_iddb.c `compact_lookup`, `token`):
/// the count, then each record's LEB128 ID (at most four bytes) and three tokens. `None`: the page stops the radio's
/// reader before its count (a token byte above 0xF0, an ID too long, past the page).
fn records_end(page: &[u8; PAGE]) -> Option<usize> {
    let count = usize::from(u16::from_le_bytes([page[0], page[1]]));
    let mut at = 2usize;
    let mut next = || {
        let b = *page.get(at)?;
        at += 1;
        Some(b)
    };
    for _ in 0..count {
        let mut shift = 0;
        loop {
            let b = next()?;
            if shift > 21 {
                return None;
            }
            shift += 7;
            if b & 0x80 == 0 {
                break;
            }
        }
        for _ in 0..3 {
            match next()? {
                0x00..=0x7F | 0xC0 => {}
                0x80..=0xBF => {
                    next()?;
                }
                b @ 0xC1..=0xF0 => {
                    for _ in 0..(6 * usize::from(b - 0xC0)).div_ceil(8) {
                        next()?;
                    }
                }
                _ => return None,
            }
        }
    }
    Some(at)
}

/// Gate 4's read on the fast path: the first `n` pages of the database space, as 5b's read gives them.
pub(super) fn read_space(
    t: &mut dyn Transport,
    n: usize,
    sends: &Sends<'_>,
    events: &mut dyn FnMut(IddbEvent),
    err: &mut dyn Write,
) -> Result<Vec<u8>, i32> {
    let addrs: Vec<u32> = (0..n).map(page_addr).collect();
    let started = Instant::now();
    if super::cancelled() {
        return Err(super::stopped_unsent(super::IN_CHECK, events, err));
    }
    let mut link = FastLink::new(t, REPLY_TIMEOUT);
    let read = crate::fast_path::read_blocks_until(
        &mut link,
        &addrs,
        &|a, crc| sends.known(page_of(a), crc),
        &mut |done, total| {
            // `total` counts the pages READ (neither blank nor the file's by CRC-32): the others are read already
            events(IddbEvent::Read {
                done: n - total + done,
                total: n,
            });
            if done % READ_LINE_PAGES == 0 && done < total {
                let el = started.elapsed().as_secs_f64();
                let _ = writeln!(
                    err,
                    "read (fast): {done}/{total} pages, {} elapsed, about {} left",
                    mmss(el as u64),
                    mmss((el * (total - done) as f64 / done as f64) as u64)
                );
            }
            // the batch's stop, between READs (never true outside `cancellable`)
            super::cancelled()
        },
    )
    .map_err(|(a, e)| refuse(err, &format!("the read failed at page {}: {e}", page_of(a))))?;
    let Some((blocks, st)) = read else {
        return Err(super::stopped_unsent(super::IN_CHECK, events, err));
    };
    let _ = writeln!(
        err,
        "read (fast): {} pages ({} blank, {} the file's by CRC-32, {} read), {:.1} s",
        st.blocks, st.blank, st.known, st.read, st.secs
    );
    events(IddbEvent::Read { done: n, total: n });
    Ok(addrs.iter().flat_map(|a| blocks[a]).collect())
}

/// Gate 6 on the fast path: the runs (4.3's order: page 0 erased, the changed pages, page 0), which of them go over the
/// X path (by index), and how many pages are padded. `None`: the radio holds every page as it would be sent.
pub(super) struct Plan {
    pub(super) runs: Vec<Run>,
    pub(super) x: BTreeSet<usize>,
    pub(super) padded: usize,
}

pub(super) fn plan(have: &[u8], sends: &Sends<'_>) -> Option<Plan> {
    let held = |p: usize| &have[p * PAGE..(p + 1) * PAGE];
    let differs = |p: usize| {
        held(p) != &sends.pages[p][..]
            && !matches!(sends.get(p), Send::Fast { page, .. } if held(p) == &page[..])
    };
    let changed: Vec<usize> = (1..sends.pages.len()).filter(|&p| differs(p)).collect();
    if changed.is_empty() && !differs(0) {
        return None;
    }
    let mut runs = vec![Run {
        addr: page_addr(0),
        bytes: vec![0xFF; PAGE],
    }];
    let mut x = BTreeSet::new();
    if preflight(&[(page_addr(0), &[0xFF; PAGE])]).is_err() {
        x.insert(0);
    }
    let mut padded = 0;
    for p in changed.into_iter().chain([0]) {
        match sends.get(p) {
            Send::Fast { page, padded: pd } => {
                padded += usize::from(pd);
                runs.push(Run {
                    addr: page_addr(p),
                    bytes: page.to_vec(),
                });
            }
            Send::X => {
                x.insert(runs.len());
                runs.push(Run {
                    addr: page_addr(p),
                    bytes: sends.pages[p].to_vec(),
                });
            }
        }
    }
    Some(Plan { runs, x, padded })
}

/// Gate 8's re-read on the fast path: SUMS of every planned page, each CRC-32 the fresh read's.
pub(super) fn recheck(
    t: &mut dyn Transport,
    have: &[u8],
    runs: &[Run],
    err: &mut dyn Write,
) -> Result<(), i32> {
    let mut addrs: Vec<u32> = runs.iter().map(|r| r.addr).collect();
    addrs.sort_unstable();
    addrs.dedup();
    let sums = crate::fast_path::sums(&mut FastLink::new(t, REPLY_TIMEOUT), &addrs)
        .map_err(|(a, e)| refuse(err, &format!("cannot read page {} again: {e}", page_of(a))))?;
    for (a, (crc, _)) in sums {
        let k = page_of(a);
        if crc != crc32(&have[k * PAGE..(k + 1) * PAGE]) {
            let _ = writeln!(err, "{} (database page {k})", super::CHANGED_AT_PROMPT);
            return Err(EXIT_REFUSED);
        }
    }
    Ok(())
}

/// The guard, fast until a page needs the X path, then X to the end.
enum Link<T: Transport> {
    Fast(FastWriteGuard<T>),
    X(WriteGuard<T>),
    /// Only while changing over.
    Gone,
}

impl<T: Transport> Link<T> {
    /// The X guard, changing over if need be. `None`: a fast session is open (a bug) or the port is lost.
    fn x(&mut self, reply: std::time::Duration) -> Option<&mut WriteGuard<T>> {
        if let Link::Fast(_) = self {
            let Link::Fast(g) = std::mem::replace(self, Link::Gone) else {
                unreachable!()
            };
            *self = match g.into_x_guard() {
                Ok(x) => Link::X(x.with_reply_timeout(reply)),
                Err(g) => Link::Fast(g),
            };
        }
        match self {
            Link::X(x) => Some(x),
            _ => None,
        }
    }
}

/// Where a step was stopped (Ctrl-C), which decides what the radio holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StopAt {
    /// Before a page was sent: nothing of it reached the radio.
    Write,
    /// During a read-back, after the step's pages were sent.
    ReadBack,
}

/// How a step failed.
enum StepErr {
    /// Nothing of this step reached the flash (the fast guard's preflight or BEGIN refused, an X write refused at
    /// its first `X 1`).
    NothingWritten(String),
    Stopped,
    Failed(String),
    Verify(VerifyError),
    /// Written and verified; the COMMIT or `C 5` that ends the session failed.
    Close(String),
}

/// One step of 4.3: its pages over the fast protocol (one session, verified by SUMS, committed) while the link is
/// fast, then those for the X path (5b's writer and read-back, `C 5` when `close`). `verifies`: the step tells
/// [`Phase::ReadBack`] before each verification, and [`Phase::Pages`] again before X path pages sent after one. A
/// stop (Ctrl-C) sets `stopped` to where it came.
#[allow(clippy::too_many_arguments)]
fn step<T: Transport>(
    link: &mut Link<T>,
    runs: &[(usize, &Run)],
    x: &BTreeSet<usize>,
    close_x: bool,
    verifies: bool,
    clock: &mut Clock,
    bytes: &mut usize,
    env: &mut IddbEnv<'_>,
    stopped: &mut Option<StopAt>,
    err: &mut dyn Write,
) -> Result<(), StepErr> {
    let fast: Vec<&Run> = match link {
        Link::Fast(_) => runs
            .iter()
            .filter(|(i, _)| !x.contains(i))
            .map(|(_, r)| *r)
            .collect(),
        _ => Vec::new(),
    };
    let slow: Vec<Run> = runs
        .iter()
        .filter(|(_, r)| !fast.iter().any(|f| std::ptr::eq(*f, *r)))
        .map(|(_, r)| (*r).clone())
        .collect();
    let IddbEnv {
        write,
        stop,
        events,
        ..
    } = env;
    let events: &mut dyn FnMut(IddbEvent) = &mut **events;
    let mut ask = |at: StopAt| {
        let s = stop();
        if s {
            *stopped = Some(at);
        }
        s
    };
    if let (false, Link::Fast(g)) = (fast.is_empty(), &mut *link) {
        let pages: Vec<(u32, [u8; PAGE])> = fast
            .iter()
            .map(|r| (r.addr, r.bytes[..].try_into().expect("a page")))
            .collect();
        let planned: Vec<_> = pages.iter().map(|(a, b)| (*a, b, None)).collect();
        g.preflight(&planned)
            .map_err(|e| StepErr::NothingWritten(e.to_string()))?;
        g.begin()
            .map_err(|e| StepErr::NothingWritten(format!("BEGIN: {e}")))?;
        for (a, _) in pages.iter() {
            if ask(StopAt::Write) {
                let _ = g.abort();
                return Err(StepErr::Stopped);
            }
            if let Err(e) = g.write_block(*a) {
                let mut m = format!("page {}: {e}", page_of(*a));
                if matches!(g.status(), Ok(s) if s.state == 0) {
                    m.push_str(&format!("\n{SESSION_ENDED}"));
                }
                // even the step's first block may have reached the flash once its BLOCK went out (a FLASH
                // refusal at END comes after the sector was erased, cps_fast.c op_end; an END whose answer was lost
                // may have written it): only a preflight or BEGIN failure is "nothing written"
                return Err(StepErr::Failed(m));
            }
            *bytes += g.stream_len(*a).unwrap_or(0);
            clock.line(*a, err, events);
        }
        let expected: Vec<_> = pages.iter().map(|(a, b)| (*a, b)).collect();
        if verifies {
            events(IddbEvent::Phase(Phase::ReadBack));
        }
        let ok = verify_sums(g, &expected).map_err(StepErr::Verify)?;
        commit_fast(g, ok).map_err(|e| StepErr::Close(format!("COMMIT: {e}")))?;
    }
    if slow.is_empty() {
        return Ok(());
    }
    let reply = write.reply_timeout;
    let Some(xg) = link.x(reply) else {
        return Err(StepErr::Failed(
            "the fast session did not end: the X path's pages were not sent".into(),
        ));
    };
    let _ = writeln!(
        err,
        "iddb write: {} over the X path",
        super::plural(slow.len(), "page", "pages")
    );
    if verifies && !fast.is_empty() {
        events(IddbEvent::Phase(Phase::Pages));
    }
    if let Err(e) = send(
        xg,
        &slow,
        clock,
        &mut write.pacing,
        &mut || ask(StopAt::Write),
        events,
        err,
    ) {
        return Err(if e.nothing_committed {
            StepErr::NothingWritten(e.to_string())
        } else {
            StepErr::Failed(e.to_string())
        });
    }
    let expected: Vec<(u32, Vec<u8>)> = slow.iter().map(|r| (r.addr, r.bytes.clone())).collect();
    if verifies {
        events(IddbEvent::Phase(Phase::ReadBack));
    }
    let ok = read_back(
        xg,
        "the X path's pages",
        &expected,
        write.read,
        &mut || ask(StopAt::ReadBack),
        events,
        err,
    )
    .map_err(|e| {
        if e.failure == VerifyFailure::Stopped {
            StepErr::Stopped
        } else {
            StepErr::Verify(e)
        }
    })?;
    if close_x {
        close(xg, ok).map_err(|e| StepErr::Close(format!("C 5: {e}")))?;
    }
    Ok(())
}

/// The write over the fast protocol (see the module docs). Every gate has passed: `p` is the permit.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_database<T: Transport>(
    ro: ReadOnlyGuard<T>,
    p: WritePermit,
    area: IddbArea,
    runs: &[Run],
    x: &BTreeSet<usize>,
    env: &mut IddbEnv<'_>,
    check: &Check<'_>,
    backup: &Path,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut link = match FastWriteGuard::new(ro, p, Purpose::Iddb { area }) {
        Ok(g) => Link::Fast(g.with_reply_timeout(env.write.reply_timeout)),
        Err(e) => {
            return refuse(
                err,
                &format!("the fast write guard refused the database session: {e}"),
            );
        }
    };
    let n = runs.len();
    let mut clock = Clock {
        started: Instant::now(),
        done: 0,
        total: n,
        // the X path's pages are read back; the fast protocol's are verified by SUMS
        read_pages: x.iter().filter(|&&i| i > 0).count(),
    };
    let mut bytes = 0usize;
    let indexed: Vec<(usize, &Run)> = runs.iter().enumerate().collect();
    let say = |what: &str, err: &mut dyn Write| {
        let _ = writeln!(err, "{what}");
    };
    // a stop (Ctrl-C) tells what the radio holds, by the step and where in it
    let mut stopped = None;
    let tell = |env: &mut IddbEnv<'_>, holds: &'static str| {
        (env.events)(IddbEvent::Stopped { holds });
    };
    // a failure that is not a stop: what the radio holds, as its lines end
    let gave_up = |env: &mut IddbEnv<'_>, holds: &'static str| {
        (env.events)(IddbEvent::Failed { holds });
    };
    // 1. page 0 erased, verified, its session ended: the radio reads the erased header (no database from here)
    (env.events)(IddbEvent::Phase(Phase::Erase));
    let first = step(
        &mut link,
        &indexed[..1],
        x,
        true,
        false,
        &mut clock,
        &mut bytes,
        env,
        &mut stopped,
        err,
    );
    match stopped {
        // before page 0's erase was sent (the fast session ABORTed before its block, or its X 1 never sent)
        Some(StopAt::Write) => tell(env, OLD_DATABASE),
        Some(StopAt::ReadBack) => tell(env, OLD_OR_NONE),
        None => {}
    }
    match first {
        Ok(()) => {}
        Err(StepErr::NothingWritten(m)) => {
            say(&m, err);
            say(
                "nothing was written: the radio's database is as it was",
                err,
            );
            if stopped.is_none() {
                gave_up(env, OLD_DATABASE);
            }
            bk(backup, err);
            return EXIT_WRITE_FAILED;
        }
        Err(StepErr::Close(m)) => {
            say(
                &format!(
                    "page 0 is erased, but ending the session after it ({m}) failed: stopped before any other page"
                ),
                err,
            );
            say(NO_DATABASE_NOW, err);
            if stopped.is_none() {
                gave_up(env, NO_DATABASE_NOW);
            }
            bk(backup, err);
            return EXIT_WRITE_FAILED;
        }
        Err(e) => {
            say(&describe(&e, "page 0's erase"), err);
            // page 0 over the X path (no encoding frames it for the fast protocol) can be partly erased: the X path's
            // words; over the fast protocol it is whole, old or erased
            let holds = if x.contains(&0) {
                OLD_OR_NONE
            } else {
                OLD_OR_NONE_FAST
            };
            say(holds, err);
            if stopped.is_none() {
                gave_up(env, holds);
            }
            bk(backup, err);
            return EXIT_WRITE_FAILED;
        }
    }
    // 2. every other changed page: page 0 stays erased unless every one of them is right
    (env.events)(IddbEvent::Phase(Phase::Pages));
    if let Err(e) = step(
        &mut link,
        &indexed[1..n - 1],
        x,
        false,
        true,
        &mut clock,
        &mut bytes,
        env,
        &mut stopped,
        err,
    ) {
        if stopped.is_some() {
            tell(env, NO_DATABASE_NOW);
        } else {
            gave_up(env, NO_DATABASE_NOW);
        }
        say(&describe(&e, "the changed pages"), err);
        say(NO_DATABASE_NOW, err);
        bk(backup, err);
        return EXIT_WRITE_FAILED;
    }
    // 3. page 0, verified, the session ended: the radio reads the new header
    (env.events)(IddbEvent::Phase(Phase::Close));
    let last = step(
        &mut link,
        &indexed[n - 1..],
        x,
        true,
        false,
        &mut clock,
        &mut bytes,
        env,
        &mut stopped,
        err,
    );
    match stopped {
        Some(StopAt::Write) => tell(env, NO_DATABASE_NOW),
        Some(StopAt::ReadBack) => tell(env, NONE_OR_NEW),
        None => {}
    }
    match last {
        Ok(()) => {}
        Err(StepErr::NothingWritten(m)) => {
            say(&m, err);
            say(NO_DATABASE_NOW, err);
            if stopped.is_none() {
                gave_up(env, NO_DATABASE_NOW);
            }
            bk(backup, err);
            return EXIT_WRITE_FAILED;
        }
        Err(StepErr::Close(m)) => {
            say(
                &format!(
                    "written and verified, but ending the session ({m}) failed; the radio reads the new database when \
                     its session ends or it restarts"
                ),
                err,
            );
            return EXIT_CLOSE_FAILED;
        }
        Err(e) => {
            say(&describe(&e, "page 0's final write"), err);
            say(NONE_OR_NEW, err);
            if stopped.is_none() {
                gave_up(env, NONE_OR_NEW);
            }
            bk(backup, err);
            return EXIT_WRITE_FAILED;
        }
    }
    let _ = writeln!(
        out,
        "written and verified: {} in {}s",
        super::plural(n, "page write", "page writes"),
        clock.started.elapsed().as_secs()
    );
    let _ = writeln!(
        err,
        "timing (fast): {bytes} stream bytes, {} blocks, {:.1} s",
        n - x.len(),
        clock.started.elapsed().as_secs_f64()
    );
    // the lookup, through the X guard (the fast guard sends CODEPLUG frames only): no write is sent
    let timeout = env.write.link_timeout;
    let reply = env.write.reply_timeout;
    (env.events)(IddbEvent::Phase(Phase::Lookup));
    match link.x(reply) {
        Some(xg) => lookup_after(xg, check, timeout, out, err),
        None => {
            let _ = writeln!(
                err,
                "written and verified, but the radio's lookup could not be asked"
            );
            super::EXIT_LOOKUP_MISMATCH
        }
    }
}

fn describe(e: &StepErr, what: &str) -> String {
    match e {
        StepErr::NothingWritten(m) | StepErr::Failed(m) | StepErr::Close(m) => {
            format!("{what}: {m}")
        }
        StepErr::Verify(v) => format!("{what}: {v}"),
        StepErr::Stopped => format!("{what}: stopped (Ctrl-C)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record page's records end where the radio's reader stops; a page it can't read gives `None`.
    #[test]
    fn records_end_follows_the_radios_reader() {
        let mut p = [0xFFu8; PAGE];
        // two records: ID 1000 (LEB128 E8 07), code 5, empty, literal of 3 chars (3 bytes); then +7, codes 1, 2, 3
        let rec: &[u8] = &[
            2, 0, 0xE8, 0x07, 0x05, 0xC0, 0xC3, 0x11, 0x22, 0x33, 0x07, 0x01, 0x02, 0x03,
        ];
        p[..rec.len()].copy_from_slice(rec);
        assert_eq!(records_end(&p), Some(rec.len()));
        // a two-byte code
        p[..9].copy_from_slice(&[1, 0, 0x01, 0x80, 0x10, 0xC0, 0xC0, 0xFF, 0xFF]);
        assert_eq!(records_end(&p), Some(7));
        // a token byte above 0xF0 stops the reader
        p[..7].copy_from_slice(&[1, 0, 0x01, 0xF1, 0xC0, 0xC0, 0xFF]);
        assert_eq!(records_end(&p), None);
        // more records than the page holds
        let mut q = [0u8; PAGE];
        q[0] = 0xFF;
        q[1] = 0xFF;
        assert_eq!(records_end(&q), None);
    }

    /// A header whose index lists pages 2 and 3 (`entries`), a one-entry dictionary, all in page 1.
    fn hdr(entries: u16, string_off: u32) -> [[u8; PAGE]; 2] {
        let mut h = [0xFFu8; PAGE];
        h[..5].copy_from_slice(b"IdC\0\x01");
        h[6..8].copy_from_slice(&2u16.to_le_bytes()); // records from page 2
        h[12..16].copy_from_slice(&((4 * PAGE) as u32).to_le_bytes());
        h[16..20].copy_from_slice(&(PAGE as u32).to_le_bytes()); // index
        h[20..22].copy_from_slice(&entries.to_le_bytes());
        h[22..24].copy_from_slice(&1u16.to_le_bytes()); // dictionary entries
        h[24..28].copy_from_slice(&((PAGE + 64) as u32).to_le_bytes()); // table
        h[28..32].copy_from_slice(&((PAGE + 128) as u32).to_le_bytes()); // strings
        let mut p1 = [0xFFu8; PAGE];
        p1[..10].copy_from_slice(&[1, 0, 0, 2, 0, 9, 0, 0, 3, 0]);
        p1[64..67].copy_from_slice(&string_off.to_le_bytes()[..3]);
        p1[128..130].copy_from_slice(&[1, 0x10]);
        [h, p1]
    }

    /// A record page is padded at its last byte only, deterministically; any other page never is, nor any page of a
    /// file whose header, index or dictionary would reach into the record pages.
    #[test]
    fn padding_only_for_record_pages_past_their_records() {
        let mut rec = [0xFFu8; PAGE];
        rec[..7].copy_from_slice(&[1, 0, 0x01, 0x05, 0xC0, 0xC0, 0xFF]);
        let [h, p1] = hdr(2, 0);
        let pages = [h, p1, rec, rec];
        let s = Sends::new(&pages);
        assert_eq!(s.records, Some(BTreeSet::from([2, 3])));
        assert!(s.pad(1).is_none(), "page 1 is not a record page");
        let a = s.pad(2).expect("a record page with room");
        let b = Sends::new(&pages).pad(2).unwrap();
        assert_eq!(a, b, "deterministic");
        assert!((0..PAGE - 1).all(|i| a[i] == rec[i]));
        assert_ne!(a[PAGE - 1], 0xFF);
        // a page the index does not list
        let [h, p1] = hdr(1, 0);
        let pages = [h, p1, rec, rec];
        assert!(Sends::new(&pages).pad(2).is_some());
        assert!(Sends::new(&pages).pad(3).is_none());
        // an index running into the record pages
        let [h, p1] = hdr(900, 0);
        assert!(Sends::new(&[h, p1, rec, rec]).records.is_none());
        // a dictionary string in a record page
        let [h, p1] = hdr(2, (PAGE as u32) * 2 - 128 - PAGE as u32 + 4000);
        assert!(Sends::new(&[h, p1, rec, rec]).records.is_none());
        // a page whose records run to its end can't be padded (1024 four-byte records)
        let mut full = [0x01u8; PAGE];
        full[0] = 0x00;
        full[1] = 0x04;
        full[PAGE - 1] = 0xFF;
        let [h, p1] = hdr(2, 0);
        assert!(Sends::new(&[h, p1, full, rec]).pad(2).is_none());
        // format N: never
        let [mut h, p1] = hdr(2, 0);
        h[2] = b'N';
        assert!(Sends::new(&[h, p1, rec, rec]).pad(2).is_none());
    }
}
