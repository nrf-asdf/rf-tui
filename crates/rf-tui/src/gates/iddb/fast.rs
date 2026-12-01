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
//! way. A page is padded only when it is one of the header's record pages (from `first`, header bytes 6..8, below
//! `size / 4096`), its records parse by those rules and end before byte 4095, and byte 4095 is 0xFF in the file:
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
    Check, Clock, EXIT_CLOSE_FAILED, EXIT_REFUSED, EXIT_WRITE_FAILED, IddbEnv, NO_DATABASE_NOW,
    NONE_OR_NEW, OLD_OR_NONE, READ_LINE_PAGES, bk, close, lookup_after, mmss, page_of, read_back,
    refuse, send,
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
    /// The header's record pages, `first..end` (format C only).
    records: Option<(usize, usize)>,
    cache: RefCell<BTreeMap<usize, Send>>,
}

impl<'a> Sends<'a> {
    pub(super) fn new(pages: &'a [[u8; PAGE]]) -> Self {
        let h = &pages[0];
        let records = (&h[..5] == b"IdC\0\x01").then(|| {
            let first = usize::from(u16::from_le_bytes([h[6], h[7]]));
            let size = u32::from_le_bytes(h[12..16].try_into().expect("4 bytes")) as usize;
            (first.max(1), (size / PAGE).min(pages.len()))
        });
        Self {
            pages,
            records,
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
        let (first, end) = self.records?;
        if !(first..end).contains(&k) {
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
    err: &mut dyn Write,
) -> Result<Vec<u8>, i32> {
    let addrs: Vec<u32> = (0..n).map(page_addr).collect();
    let started = Instant::now();
    let mut link = FastLink::new(t, REPLY_TIMEOUT);
    let (blocks, st) = crate::fast_path::read_blocks(
        &mut link,
        &addrs,
        &|a, crc| sends.known(page_of(a), crc),
        &mut |done, total| {
            if done % READ_LINE_PAGES == 0 && done < total {
                let el = started.elapsed().as_secs_f64();
                let _ = writeln!(
                    err,
                    "read (fast): {done}/{total} pages, {} elapsed, about {} left",
                    mmss(el as u64),
                    mmss((el * (total - done) as f64 / done as f64) as u64)
                );
            }
        },
    )
    .map_err(|(a, e)| refuse(err, &format!("the read failed at page {}: {e}", page_of(a))))?;
    let _ = writeln!(
        err,
        "read (fast): {} pages ({} blank, {} the file's by CRC-32, {} read), {:.1} s",
        st.blocks, st.blank, st.known, st.read, st.secs
    );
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

/// How a step failed.
enum StepErr {
    /// Nothing of this step reached the flash (a fast BEGIN or the first block refused, an X write refused at its
    /// first `X 1`).
    NothingWritten(String),
    Stopped,
    Failed(String),
    Verify(VerifyError),
    /// Written and verified; the COMMIT or `C 5` that ends the session failed.
    Close(String),
}

/// One step of 4.3: its pages over the fast protocol (one session, verified by SUMS, committed) while the link is
/// fast, then those for the X path (5b's writer and read-back, `C 5` when `close`).
#[allow(clippy::too_many_arguments)]
fn step<T: Transport>(
    link: &mut Link<T>,
    runs: &[(usize, &Run)],
    x: &BTreeSet<usize>,
    close_x: bool,
    clock: &mut Clock,
    bytes: &mut usize,
    env: &mut IddbEnv<'_>,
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
        for (k, (a, _)) in pages.iter().enumerate() {
            if (env.stop)() {
                let _ = g.abort();
                return Err(StepErr::Stopped);
            }
            if let Err(e) = g.write_block(*a) {
                let mut m = format!("page {}: {e}", page_of(*a));
                if matches!(g.status(), Ok(s) if s.state == 0) {
                    m.push_str(&format!("\n{SESSION_ENDED}"));
                }
                return Err(if k == 0 {
                    StepErr::NothingWritten(m)
                } else {
                    StepErr::Failed(m)
                });
            }
            *bytes += g.stream_len(*a).unwrap_or(0);
            clock.line(*a, err);
        }
        let expected: Vec<_> = pages.iter().map(|(a, b)| (*a, b)).collect();
        let ok = verify_sums(g, &expected).map_err(StepErr::Verify)?;
        commit_fast(g, ok).map_err(|e| StepErr::Close(format!("COMMIT: {e}")))?;
    }
    if slow.is_empty() {
        return Ok(());
    }
    let reply = env.write.reply_timeout;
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
    let IddbEnv { write, stop, .. } = env;
    let stop: &mut dyn FnMut() -> bool = &mut **stop;
    if let Err(e) = send(xg, &slow, clock, &mut write.pacing, stop, err) {
        return Err(if e.nothing_committed {
            StepErr::NothingWritten(e.to_string())
        } else {
            StepErr::Failed(e.to_string())
        });
    }
    let expected: Vec<(u32, Vec<u8>)> = slow.iter().map(|r| (r.addr, r.bytes.clone())).collect();
    let ok =
        read_back(xg, "the X path's pages", &expected, write.read, stop, err).map_err(|e| {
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
    // 1. page 0 erased, verified, its session ended: the radio reads the erased header (no database from here)
    match step(
        &mut link,
        &indexed[..1],
        x,
        true,
        &mut clock,
        &mut bytes,
        env,
        err,
    ) {
        Ok(()) => {}
        Err(StepErr::NothingWritten(m)) => {
            say(&m, err);
            say(
                "nothing was written: the radio's database is as it was",
                err,
            );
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
            bk(backup, err);
            return EXIT_WRITE_FAILED;
        }
        Err(e) => {
            say(&describe(&e, "page 0's erase"), err);
            say(OLD_OR_NONE, err);
            bk(backup, err);
            return EXIT_WRITE_FAILED;
        }
    }
    // 2. every other changed page: page 0 stays erased unless every one of them is right
    if let Err(e) = step(
        &mut link,
        &indexed[1..n - 1],
        x,
        false,
        &mut clock,
        &mut bytes,
        env,
        err,
    ) {
        say(&describe(&e, "the changed pages"), err);
        say(NO_DATABASE_NOW, err);
        bk(backup, err);
        return EXIT_WRITE_FAILED;
    }
    // 3. page 0, verified, the session ended: the radio reads the new header
    match step(
        &mut link,
        &indexed[n - 1..],
        x,
        true,
        &mut clock,
        &mut bytes,
        env,
        err,
    ) {
        Ok(()) => {}
        Err(StepErr::NothingWritten(m)) => {
            say(&m, err);
            say(NO_DATABASE_NOW, err);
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

    /// A record page is padded at its last byte only, deterministically; any other page never is.
    #[test]
    fn padding_only_for_record_pages_past_their_records() {
        let mut hdr = [0xFFu8; PAGE];
        hdr[..5].copy_from_slice(b"IdC\0\x01");
        hdr[6..8].copy_from_slice(&2u16.to_le_bytes()); // records from page 2
        hdr[12..16].copy_from_slice(&((4 * PAGE) as u32).to_le_bytes());
        let mut rec = [0xFFu8; PAGE];
        rec[..7].copy_from_slice(&[1, 0, 0x01, 0x05, 0xC0, 0xC0, 0xFF]);
        let pages = [hdr, rec, rec, rec];
        let s = Sends::new(&pages);
        assert_eq!(s.records, Some((2, 4)));
        assert!(s.pad(1).is_none(), "page 1 is not a record page");
        let a = s.pad(2).expect("a record page with room");
        let b = Sends::new(&pages).pad(2).unwrap();
        assert_eq!(a, b, "deterministic");
        assert!((0..PAGE - 1).all(|i| a[i] == rec[i]));
        assert_ne!(a[PAGE - 1], 0xFF);
        // a page whose records run to its end can't be padded (1024 four-byte records)
        let mut full = [0x01u8; PAGE];
        full[0] = 0x00;
        full[1] = 0x04;
        full[PAGE - 1] = 0xFF;
        let pages = [hdr, rec, full, rec];
        assert!(Sends::new(&pages).pad(2).is_none());
        // format N: never
        let mut n = hdr;
        n[2] = b'N';
        let pages = [n, rec, rec, rec];
        assert!(Sends::new(&pages).pad(2).is_none());
    }
}
