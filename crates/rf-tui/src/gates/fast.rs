//! `codeplug write` over the fast protocol (stage 5c): the gates are stage 4's, unchanged (this child of the gate
//! module builds no token and mints nothing: the permit comes from `gates.rs`); what differs is how *have* is read,
//! how the planned sectors are read again after the confirmation, and how the plan goes to the radio.
//!
//! - **Gate 4** reads the editor blocks whole over the fast protocol ([`crate::fast_path::read_editor`]): *have* is the
//!   X path's bytes exactly, and every block is also kept whole, the radio's own bytes outside the editor regions
//!   included.
//! - **Gate 6** is stage 4's plan (the same runs, the same hash: the VFO window carried with sector 0x7000,
//!   `make_framable`). Each sector it touches becomes one whole block: the fresh block with the plan's runs applied.
//!   A block no encoding lets the fast protocol frame ([`dm32_proto::fast::preflight`], about 1 in 5,500: a hazard pair
//!   in its own CRC-32) goes over the X path instead, its runs preflighted for it as stage 4 does; the plan shown
//!   says which.
//! - **Gate 8's re-read** is SUMS of every planned block, each CRC compared with the fresh block's: a whole-block
//!   write sends every byte of the block, so any change anywhere in it since the read refuses (stricter than stage 4,
//!   which compares the write ranges only, because its `X 1` reloads the stored bytes).
//!
//! # The write
//!
//! One [`FastWriteGuard`] with [`Purpose::Codeplug`] and the plan's ranges (only their bytes may differ from the fresh
//! block; KEEP_OUT, the bytes outside the editor regions and every unplanned byte must be the radio's), one direct
//! session: BEGIN, BLOCK/DATA/END per block (the guard's recovery for lost answers and overruns), then the verify, SUMS
//! of every written block against the expected CRC-32 ([`verify_sums`]: a block that differs is READ to name the byte),
//! and only with its [`crate::write::Verified`] the COMMIT, after which the radio re-reads its codeplug. The radio's
//! own rules apply to a fast block as to an `X 3` (cps_fast.c `op_end`: `cps_openfw_vfo_written`, then
//! `codeplug_kv_commit`): VFO A's record in block 0x7000 is the live one as read, so the VFO stays as it was; the
//! settings area at 0xE000 goes through the keep rule, which gate 5 has already refused to trip
//! (`image_would_keep`).
//!
//! Then, if the plan has blocks for the X path, the same guard becomes a stage 4 [`dm32_proto::guard::WriteGuard`]
//! with the same ranges ([`FastWriteGuard::into_x_guard`]: no second permit, the session continuing in the other
//! protocol) and the shared X writer sends their runs, reads them back and closes with `C 5`: a separate CPS session,
//! after the fast COMMIT.
//!
//! The race the re-read can't close is stage 4's, longer: a change the radio makes to a planned block between its
//! SUMS and its END is overwritten with the block as read (the VFO is the one the user can make; `DONT_TOUCH` says
//! so).
//!
//! A session that times out under the write (10 s without a request: the host slept; the computer is kept awake from
//! the confirmation on) refuses the next block: the failure says so ([`crate::fast_path::SESSION_ENDED`]), the blocks
//! already ENDed are written, the radio re-reads what it holds, and a re-run converges.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use dm32_codeplug::image::Image;
use dm32_codeplug::plan::{Run, SECTOR, sectors};
use dm32_proto::cps::PreflightError;
use dm32_proto::fast::{
    FastError, FastLink, FastWriteGuard, PlannedBlock, Purpose, REPLY_TIMEOUT, preflight,
};
use dm32_proto::guard::{ReadOnlyGuard, WritePermit};
use dm32_proto::lz4::{BLOCK, crc32};
use dm32_proto::transport::Transport;

use super::{
    AFTER_FAILURE, CHANGED_AT_PROMPT, EXIT_CLOSE_FAILED, EXIT_REFUSED, EXIT_WRITE_FAILED, Planned,
    WriteEnv, plural, refuse, report,
};
use crate::fast_path::{Clock, SESSION_ENDED, read_secs, stream_len, write_secs};
use crate::write::{commit_fast, verify_sums, write_verify_close_noted, x_write_secs};

/// Gate 6 on the fast path: each planned block (the fresh block with the runs applied), and the sectors that go over
/// the X path because the fast protocol can't frame their block.
#[derive(Clone)]
pub(super) struct FastPlan {
    blocks: Vec<(u32, Box<[u8; BLOCK]>)>,
    x: BTreeSet<u32>,
    /// The plan's runs in the `x` sectors, for the X writer.
    x_runs: Vec<Run>,
}

impl FastPlan {
    /// Whether the run at `addr` goes over the X path.
    pub(super) fn is_x(&self, addr: u32) -> bool {
        self.x.contains(&(addr - addr % SECTOR))
    }

    /// The plan's path and its estimate.
    pub(super) fn print(&self, out: &mut dyn Write) {
        let _ = writeln!(
            out,
            "path: the fast protocol, {} (whole 4 KB blocks, LZ4, verified by CRC-32)",
            plural(self.blocks.len(), "block", "blocks")
        );
        if !self.x.is_empty() {
            let list: Vec<String> = self.x.iter().map(|s| format!("0x{s:05X}")).collect();
            let _ = writeln!(
                out,
                "  then over the X path, after the fast session's COMMIT: {} the fast protocol can't frame ({})",
                plural(self.x.len(), "sector", "sectors"),
                list.join(", ")
            );
        }
        // after the confirmation: SUMS of the planned blocks again, one session of them (each by its compressed size,
        // verified by SUMS), then the X path's sectors
        let streams: Vec<usize> = self.blocks.iter().map(|(_, b)| stream_len(b)).collect();
        let secs = read_secs(self.blocks.len() + self.x.len(), 0)
            + if streams.is_empty() {
                0.0
            } else {
                write_secs(1, &streams)
            }
            + if self.x.is_empty() {
                0.0
            } else {
                x_write_secs(self.x.len(), self.x.len() * SECTOR as usize)
            };
        let _ = writeln!(
            out,
            "estimated time: about {secs:.1} s (the fast protocol's blocks by their compressed size, about 0.4 s for a \
             one-block edit)"
        );
    }
}

/// Each sector the runs touch as a whole block (the fresh block, the runs applied), split by whether the fast protocol
/// can frame it. A run that crosses a 4 KB sector is refused as the X path's preflight refuses it: a planner bug, and
/// nothing has been sent.
pub(super) fn plan(
    blocks: &BTreeMap<u32, [u8; BLOCK]>,
    runs: &[Run],
) -> Result<FastPlan, PreflightError> {
    if let Some(r) = runs
        .iter()
        .find(|r| r.addr / SECTOR != (r.end().max(r.addr + 1) - 1) / SECTOR)
    {
        return Err(PreflightError::CrossesSector {
            addr: r.addr,
            len: r.bytes.len(),
        });
    }
    let mut fp = FastPlan {
        blocks: Vec::new(),
        x: BTreeSet::new(),
        x_runs: Vec::new(),
    };
    for s in sectors(runs) {
        let mut b = Box::new(blocks[&s]);
        for r in runs.iter().filter(|r| r.addr - r.addr % SECTOR == s) {
            let at = (r.addr - s) as usize;
            b[at..at + r.bytes.len()].copy_from_slice(&r.bytes);
        }
        if preflight(&[(s, &b)]).is_ok() {
            fp.blocks.push((s, b));
        } else {
            fp.x.insert(s);
        }
    }
    fp.x_runs = runs.iter().filter(|r| fp.is_x(r.addr)).cloned().collect();
    Ok(fp)
}

/// Gate 4's read on the fast path.
pub(super) fn read_have(
    t: &mut dyn Transport,
    err: &mut dyn Write,
) -> Result<(Image, BTreeMap<u32, [u8; BLOCK]>), i32> {
    match crate::fast_path::read_editor(t, err) {
        Ok((img, blocks)) => Ok((Image::from_bytes(&img), blocks)),
        Err(f) => Err(refuse(
            err,
            &format!("the read failed at 0x{:06X}: {}", f.at, f.what),
        )),
    }
}

/// Gate 8's re-read on the fast path: SUMS of every planned block, each CRC-32 the fresh block's.
pub(super) fn recheck(
    t: &mut dyn Transport,
    blocks: &BTreeMap<u32, [u8; BLOCK]>,
    p: &Planned,
    err: &mut dyn Write,
) -> Result<(), i32> {
    let secs = sectors(&p.runs);
    let sums = crate::fast_path::sums(&mut FastLink::new(t, REPLY_TIMEOUT), &secs)
        .map_err(|(a, e)| refuse(err, &format!("cannot read block 0x{a:05X} again: {e}")))?;
    for (a, (crc, _)) in sums {
        if crc != crc32(&blocks[&a]) {
            let _ = writeln!(err, "{CHANGED_AT_PROMPT} (block 0x{a:05X})");
            return Err(EXIT_REFUSED);
        }
    }
    Ok(())
}

/// What a fast step's failure leaves: the step, and whether the radio's session ended under it (STATUS idle).
fn failed<T: Transport>(g: &mut FastWriteGuard<T>, what: &str, e: &FastError, err: &mut dyn Write) {
    let _ = writeln!(err, "write (fast): {what}: {e}");
    if matches!(g.status(), Ok(s) if s.state == 0) {
        let _ = writeln!(err, "{SESSION_ENDED}");
    }
}

/// The write (see the module docs). Every gate has passed: `p` is the permit.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_codeplug<T: Transport>(
    ro: ReadOnlyGuard<T>,
    p: WritePermit,
    ranges: &[(u32, u32)],
    fresh: &BTreeMap<u32, [u8; BLOCK]>,
    have: &Image,
    fp: &FastPlan,
    env: &mut WriteEnv<'_>,
    backup: &Path,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let bk = |err: &mut dyn Write| {
        let _ = writeln!(
            err,
            "the backup of what it held before is {}",
            backup.display()
        );
    };
    let purpose = Purpose::Codeplug {
        ranges: ranges.to_vec(),
    };
    let mut g = match FastWriteGuard::new(ro, p, purpose) {
        Ok(g) => g.with_reply_timeout(env.reply_timeout),
        Err(e) => return refuse(err, &format!("the fast write guard refused the plan: {e}")),
    };
    let planned: Vec<PlannedBlock<'_>> = fp
        .blocks
        .iter()
        .map(|(a, b)| (*a, &**b, Some(&fresh[a])))
        .collect();
    let mut clock = Clock::new(planned.len());
    if !planned.is_empty() {
        if let Err(e) = g.preflight(&planned) {
            return refuse(err, &format!("the fast write guard refused the plan: {e}"));
        }
        if let Err(e) = g.begin() {
            failed(&mut g, "BEGIN", &e, err);
            let _ = writeln!(err, "nothing was written; run the write again");
            bk(err);
            return EXIT_WRITE_FAILED;
        }
        for &(a, _, _) in &planned {
            if let Err(e) = g.write_block(a) {
                failed(&mut g, &format!("block 0x{a:05X}"), &e, err);
                let _ = writeln!(err, "{AFTER_FAILURE}");
                bk(err);
                return EXIT_WRITE_FAILED;
            }
            let n = g.stream_len(a).unwrap_or(0);
            clock.line(&format!("block 0x{a:05X}"), n, err);
        }
        let expected: Vec<(u32, &[u8; BLOCK])> =
            fp.blocks.iter().map(|(a, b)| (*a, &**b)).collect();
        let ok = match verify_sums(&mut g, &expected) {
            Ok(v) => v,
            Err(e) => {
                let _ = writeln!(err, "{e}");
                bk(err);
                return EXIT_WRITE_FAILED;
            }
        };
        if let Err(e) = commit_fast(&mut g, ok) {
            if fp.x.is_empty() {
                let _ = writeln!(
                    err,
                    "written and verified, but COMMIT failed ({e}); the radio loads the new codeplug when its \
                     session ends (10 s) or it restarts"
                );
                return EXIT_CLOSE_FAILED;
            }
            // the X path's sectors are still due: the codeplug on the radio is part old, part new
            let list: Vec<String> = fp.x.iter().map(|s| format!("0x{s:05X}")).collect();
            let _ = writeln!(
                err,
                "write (fast): COMMIT failed ({e}): the fast protocol's {} reached the radio (their CRC-32 checked), but the X \
                 path's {} were not sent: {}",
                plural(planned.len(), "block", "blocks"),
                plural(fp.x.len(), "sector", "sectors"),
                list.join(", ")
            );
            let _ = writeln!(err, "{AFTER_FAILURE}");
            bk(err);
            return EXIT_WRITE_FAILED;
        }
    }
    let x_runs = &fp.x_runs;
    if !x_runs.is_empty() {
        let _ = writeln!(
            err,
            "write: {} over the X path",
            plural(fp.x.len(), "sector", "sectors")
        );
        let mut x = match g.into_x_guard() {
            Ok(x) => x.with_reply_timeout(env.reply_timeout),
            Err(_) => {
                let _ = writeln!(
                    err,
                    "the fast session did not end: the X path's sectors were not sent"
                );
                bk(err);
                return EXIT_WRITE_FAILED;
            }
        };
        let r = {
            let cell = std::cell::RefCell::new(&mut *err);
            write_verify_close_noted(
                &mut x,
                have,
                x_runs,
                |p| {
                    let _ = writeln!(
                        cell.borrow_mut(),
                        "write: sector 0x{:05X} committed ({}/{})",
                        p.sector,
                        p.sectors_done,
                        p.sectors_total
                    );
                },
                &mut env.pacing,
                env.read,
                &mut |m| {
                    let _ = writeln!(cell.borrow_mut(), "write: {m}");
                },
            )
        };
        if r.is_err() {
            if !planned.is_empty() {
                let _ = writeln!(
                    err,
                    "the fast protocol's {} were written, verified and committed before this",
                    plural(planned.len(), "block", "blocks")
                );
            }
            return report(r, backup, out, err);
        }
    }
    let _ = writeln!(
        out,
        "written and verified over the fast protocol: {}{}; the radio loads the new codeplug now",
        plural(planned.len(), "block", "blocks"),
        if fp.x.is_empty() {
            String::new()
        } else {
            format!(
                ", and {} over the X path",
                plural(fp.x.len(), "sector", "sectors")
            )
        }
    );
    let _ = writeln!(err, "{}", clock.timing());
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Task 3b: a run crossing a sector is refused with the X path's words, never a panic, even when every block it
    /// touches was read.
    #[test]
    fn a_run_crossing_a_sector_is_refused_not_panicked() {
        let blocks: BTreeMap<u32, [u8; BLOCK]> =
            [0x7000, 0x8000].map(|s| (s, [0xFF; BLOCK])).into();
        let crossing = Run {
            addr: 0x7500,
            bytes: vec![0; 0x1000],
        };
        let e = plan(&blocks, &[crossing]).err().expect("refused");
        assert_eq!(
            e.to_string(),
            "the run at 0x07500 (4096 bytes) crosses a 4 KB sector; a planner bug, nothing was sent"
        );
        // a run up to the sector's end is not one
        let inside = Run {
            addr: 0x7500,
            bytes: vec![0; 0xB00],
        };
        let fp = plan(&blocks, &[inside]).expect("planned");
        assert_eq!(fp.blocks.len(), 1);
        assert_eq!(fp.blocks[0].0, 0x7000);
    }
}
