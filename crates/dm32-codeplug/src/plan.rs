//! The write planner (port of the web app's transport.js `writeRanges`, `changes` and `keepIdentity`, and of the plan
//! `editor/app.js` `planWrite` builds from them): given `have` (a fresh read of the radio) and `want` (the edited
//! image), the sector-aligned runs a write must send. Pure: no I/O, no clock.
//!
//! What the web app does, and this does byte for byte (the goldens in conformance/codeplug/plan-cases.json are made by
//! its own functions):
//!
//! - changes are looked for only inside [`EDITOR_REGIONS`], with [`KEEP_OUT`] cut out ([`write_ranges`]);
//! - a run is the bytes of `want` from a changed byte to the last changed byte before 16 unchanged ones, so runs closer
//!   than 16 bytes merge and the unchanged bytes between them come from `want` (which equal `have`'s);
//! - a run never crosses a 4 KB sector: it is split there, even when the bytes on both sides are changed;
//! - with `keep_identity`, the radio's own name and DMR ID (`0xE0..0xEC`) and boot text (`0x7540..0x7560`) are taken
//!   from `have` before comparing, so one codeplug programs many radios without renaming them.
//!
//! The VFO pair `0x7590..0x7600` is not special here: the web app's plan sends it like any other bytes, and only its
//! read-back verify ignores it ([`VFOS`]).
//!
//! What it does not do: make a run's start framable for the `X 2` merge stream. That is a Rust-only post-pass in
//! `dm32_proto::cps::make_framable`, kept apart so that [`plan`] compares exactly with the web app.
use crate::image::{EDITOR_REGIONS, Image, KEEP_OUT};
use crate::model::{BOOT_TEXT, GENERAL};

/// The 4 KB flash sector, the unit a write erases and rewrites.
pub const SECTOR: u32 = 4096;
/// Runs closer than this many unchanged bytes are one run (transport.js `changes`, `gap`): one request costs more than
/// a few unchanged bytes.
pub const MERGE_GAP: usize = 16;
/// The VFO pair: a read shows the radio's live VFOs there, not the bytes written, so a verify does not compare it
/// (transport.js `VFOS`). The plan does not treat it specially.
pub const VFOS: (usize, usize) = (0x7590, 0x7600);
/// What makes one radio itself: its name and DMR ID, and its boot text (transport.js `IDENTITY`).
pub const IDENTITY: [(usize, usize); 2] = [(GENERAL, GENERAL + 12), (BOOT_TEXT, BOOT_TEXT + 32)];

/// One run to write: image address and bytes, inside one 4 KB sector. `plan` makes only such runs, but
/// `dm32_proto::cps::make_framable` can be given foreign ones, so `dm32_proto::cps::preflight` re-checks the
/// single-sector invariant before anything is sent.
#[derive(Clone, PartialEq, Eq)]
pub struct Run {
    pub addr: u32,
    pub bytes: Vec<u8>,
}

/// A run's address and length only: its bytes may be part of a codeplug.
impl std::fmt::Debug for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Run {{ addr: {:#x}, len: {} }}",
            self.addr,
            self.bytes.len()
        )
    }
}

impl Run {
    /// One past the run's last address.
    pub fn end(&self) -> u32 {
        self.addr + self.bytes.len() as u32
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlanOpts {
    /// Keep the radio's own name, DMR ID and boot text ([`IDENTITY`]) from `have`.
    pub keep_identity: bool,
}

/// The regions of the codeplug a write may change: [`EDITOR_REGIONS`] with [`KEEP_OUT`] cut out (transport.js
/// `writeRanges`). Half-open, in address order.
pub fn write_ranges() -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for &(a, b) in &EDITOR_REGIONS {
        let mut s = a;
        for &(ka, kb) in &KEEP_OUT {
            if ka >= s && ka < b {
                if ka > s {
                    out.push((s, ka));
                }
                s = s.max(kb);
            }
        }
        if s < b {
            out.push((s, b));
        }
    }
    out
}

/// `want` with the radio's own identity bytes (from `have`) in place of the file's (transport.js `keepIdentity`).
pub fn keep_identity(want: &Image, have: &Image) -> Image {
    let mut out = want.clone();
    for (a, b) in IDENTITY {
        out.bytes_mut()[a..b].copy_from_slice(&have.bytes()[a..b]);
    }
    out
}

/// The image the plan compares against `have`: `want`, with the radio's identity kept when asked.
pub fn effective_want(have: &Image, want: &Image, opts: &PlanOpts) -> Image {
    if opts.keep_identity {
        keep_identity(want, have)
    } else {
        want.clone()
    }
}

/// The runs that make the radio hold `want` where it holds `have`, in address order (transport.js `changes` over
/// `writeRanges`, with `keepIdentity`). Empty when nothing differs.
pub fn plan(have: &Image, want: &Image, opts: &PlanOpts) -> Vec<Run> {
    let want = effective_want(have, want, opts);
    let (w, h) = (want.bytes(), have.bytes());
    let mut runs = Vec::new();
    for (a, b) in write_ranges() {
        let mut i = a;
        while i < b {
            if w[i] == h[i] {
                i += 1;
                continue;
            }
            let sector_end = (i / SECTOR as usize + 1) * SECTOR as usize;
            let (mut j, mut same) = (i + 1, 0);
            while j < b && j < sector_end && same < MERGE_GAP {
                same = if w[j] == h[j] { same + 1 } else { 0 };
                j += 1;
            }
            let end = j - same;
            runs.push(Run {
                addr: i as u32,
                bytes: w[i..end].to_vec(),
            });
            i = end;
        }
    }
    runs.sort_by_key(|r| r.addr);
    runs
}

/// The 4 KB sectors the runs touch, each once, in address order.
pub fn sectors(runs: &[Run]) -> Vec<u32> {
    let mut out: Vec<u32> = runs
        .iter()
        .flat_map(|r| {
            let first = r.addr / SECTOR;
            let last = (r.end().max(r.addr + 1) - 1) / SECTOR;
            first..=last
        })
        .map(|s| s * SECTOR)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}
