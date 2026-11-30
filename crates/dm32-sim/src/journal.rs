//! The sector journal (core/storage/storage.c): `storage_sector_write` (:471-513) and the boot `replay` (:215-247).
//!
//! Two sectors at `journal_addr`: J0 holds the header (magic "OJNL", target, CRC-32 of the copy, header CRC, then the
//! done byte, `FF` = pending), J1 the new content. A rewrite: J1 erased and programmed, its CRC checked, J0 erased and
//! the header programmed, the target erased, programmed and compared, then the done byte programmed to 0. A cut before
//! the header is complete leaves the target as it was; a cut after it is finished at the next boot from J1.
//!
//! Not modelled: the patch transaction ("OJN2", `storage_write`, used by the on-radio editor, never by the CPS shim)
//! and the copy-on-write `replace` path (NAND boards; the DM-32's NOR has none).

use crate::flash::{Flash, FlashMap, SECTOR};

const J_MAGIC: u32 = 0x4C4E_4A4F; // "OJNL"
const J_HDR_LEN: u32 = 16;
const J_DONE: u32 = J_HDR_LEN;

/// One step of a journaled sector rewrite, in the order `storage_sector_write` (:505-508) does them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalStep {
    EraseJ1,
    ProgramJ1,
    CheckJ1,
    EraseJ0,
    ProgramHeader,
    EraseTarget,
    ProgramTarget,
    CompareTarget,
    ProgramDone,
}

impl JournalStep {
    pub const ALL: [JournalStep; 9] = [
        JournalStep::EraseJ1,
        JournalStep::ProgramJ1,
        JournalStep::CheckJ1,
        JournalStep::EraseJ0,
        JournalStep::ProgramHeader,
        JournalStep::EraseTarget,
        JournalStep::ProgramTarget,
        JournalStep::CompareTarget,
        JournalStep::ProgramDone,
    ];
}

/// Power dies during `step` of the `nth_sector`th journaled rewrite (1-based, counted over the sim's life, skipped
/// identical sectors not counted). An erase or a program it stops has done its first half; a check has done nothing
/// to the flash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerCut {
    pub step: JournalStep,
    pub nth_sector: u32,
}

/// `storage_stats_t` (storage.h :113-121), the fields the sim keeps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StorageStats {
    pub sector_writes: u32,
    pub sector_skips: u32,
    pub replays: u32,
    pub errors: u32,
    pub foreign_refusals: u32,
}

/// `storage_region_t` (storage.h :35-39).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    None,
    Ours,
    Foreign,
}

impl Region {
    pub fn key(self) -> &'static str {
        match self {
            Region::None => "none",
            Region::Ours => "ours",
            Region::Foreign => "foreign",
        }
    }
}

/// The result of a sector write: the firmware's bool, or the power went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done(bool),
    PowerCut,
}

/// `storage_crc32` (storage.c :36-48): IEEE, reflected, init and final XOR `FFFFFFFF`; `crc` 0 to start.
pub fn crc32(crc: u32, buf: &[u8]) -> u32 {
    let mut c = !crc;
    for &b in buf {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(c & 1));
        }
    }
    !c
}

fn get32(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

/// The flash, the map and the counters a storage operation works on.
pub struct Storage<'a> {
    pub flash: &'a mut Flash,
    pub map: &'a FlashMap,
    pub stats: &'a mut StorageStats,
}

impl Storage<'_> {
    fn rd(&mut self, addr: u32, len: usize) -> Option<Vec<u8>> {
        let r = self.flash.read(addr, len).map(<[u8]>::to_vec);
        if r.is_none() {
            self.stats.errors += 1;
        }
        r
    }

    fn ok(&mut self, ok: bool) -> bool {
        if !ok {
            self.stats.errors += 1;
        }
        ok
    }

    /// `same` (:125-136).
    fn same(&mut self, addr: u32, data: &[u8]) -> bool {
        self.rd(addr, data.len()).is_some_and(|d| d == data)
    }

    fn flash_crc(&mut self, addr: u32, len: usize) -> Option<u32> {
        self.rd(addr, len).map(|d| crc32(0, &d))
    }

    /// `target_ok` (:154-160).
    fn target_ok(&self, target: u32) -> bool {
        let j = u64::from(self.map.journal_addr);
        let t = u64::from(target);
        target.is_multiple_of(SECTOR)
            && target < self.flash.size()
            && !(t + u64::from(SECTOR) > j && t < j + 2 * u64::from(SECTOR))
    }

    /// `storage_sector_write` (:471-513) with the storage ready (the caller checks `storage_ready`). `cut`: the step
    /// of this rewrite the power dies in, if it does.
    pub fn sector_write(
        &mut self,
        addr: u32,
        data: &[u8],
        journaled: &mut u32,
        cut: Option<PowerCut>,
        fail_compare: Option<u32>,
    ) -> Outcome {
        assert_eq!(data.len(), SECTOR as usize);
        if !self.target_ok(addr) {
            return Outcome::Done(false);
        }
        // :480-484 the identical-sector skip: no erase, no program
        if self.same(addr, data) {
            self.stats.sector_skips += 1;
            return Outcome::Done(true);
        }
        *journaled += 1;
        let cut = cut.filter(|c| c.nth_sector == *journaled).map(|c| c.step);
        // the fault: the target programmed one byte short (its last byte left erased), so the compare fails
        let short = fail_compare == Some(*journaled);
        let crc = crc32(0, data);
        let j0 = self.map.journal_addr;
        let j1 = j0 + SECTOR;
        let mut h = [0u8; J_HDR_LEN as usize];
        h[0..4].copy_from_slice(&J_MAGIC.to_le_bytes());
        h[4..8].copy_from_slice(&addr.to_le_bytes());
        h[8..12].copy_from_slice(&crc.to_le_bytes());
        let hc = crc32(0, &h[..12]);
        h[12..16].copy_from_slice(&hc.to_le_bytes());
        let half_sector = SECTOR as usize / 2;

        // :505-508, one step at a time; a cut does half of an erase or a program, nothing of a check
        for step in JournalStep::ALL {
            let dying = cut == Some(step);
            let ok = match step {
                JournalStep::EraseJ1 => {
                    let ok = self
                        .flash
                        .erase_part(j1, if dying { half_sector } else { SECTOR as usize });
                    self.ok(ok)
                }
                JournalStep::ProgramJ1 => {
                    let ok = self.flash.program_part(
                        j1,
                        data,
                        if dying { data.len() / 2 } else { data.len() },
                    );
                    self.ok(ok)
                }
                JournalStep::CheckJ1 => !dying && self.flash_crc(j1, SECTOR as usize) == Some(crc),
                JournalStep::EraseJ0 => {
                    let ok = self
                        .flash
                        .erase_part(j0, if dying { half_sector } else { SECTOR as usize });
                    self.ok(ok)
                }
                JournalStep::ProgramHeader => {
                    let ok =
                        self.flash
                            .program_part(j0, &h, if dying { h.len() / 2 } else { h.len() });
                    self.ok(ok)
                }
                JournalStep::EraseTarget => {
                    let ok = self
                        .flash
                        .erase_part(addr, if dying { half_sector } else { SECTOR as usize });
                    self.ok(ok)
                }
                JournalStep::ProgramTarget => {
                    let n = if dying {
                        data.len() / 2
                    } else if short {
                        data.len() - 1
                    } else {
                        data.len()
                    };
                    let ok = self.flash.program_part(addr, data, n);
                    self.ok(ok)
                }
                // storage.c :507 `same()`: a mismatch fails the write before the done byte
                JournalStep::CompareTarget => !dying && self.same(addr, data),
                JournalStep::ProgramDone => {
                    if dying {
                        false
                    } else {
                        let ok = self.flash.program(j0 + J_DONE, &[0]);
                        self.ok(ok)
                    }
                }
            };
            if dying {
                return Outcome::PowerCut;
            }
            if !ok {
                return Outcome::Done(false);
            }
        }
        self.stats.sector_writes += 1;
        Outcome::Done(true)
    }

    /// `replay` (:215-247): a pending journal entry (valid header, done byte `FF`, J1 matching the header's CRC) is
    /// finished by copying J1 over the target; the done byte is then set whenever the header was valid.
    pub fn replay(&mut self) {
        let j0 = self.map.journal_addr;
        let Some(h) = self.rd(j0, 24) else {
            return;
        };
        // The patch transaction ("OJN2") is not modelled: the sim never writes one (module docs)
        if get32(&h[0..]) != J_MAGIC
            || h[J_DONE as usize] != 0xFF
            || get32(&h[12..]) != crc32(0, &h[..12])
            || !self.target_ok(get32(&h[4..]))
        {
            return;
        }
        if self.flash_crc(j0 + SECTOR, SECTOR as usize) == Some(get32(&h[8..])) {
            let target = get32(&h[4..]);
            let crc = get32(&h[8..]);
            if self.flash_crc(target, SECTOR as usize) != Some(crc)
                && !self.copy_sector(target, j0 + SECTOR)
            {
                return; // try again at the next boot
            }
            self.stats.replays += 1;
        }
        let ok = self.flash.program(j0 + J_DONE, &[0]);
        self.ok(ok);
    }

    /// `copy_sector` (:139-152).
    fn copy_sector(&mut self, dst: u32, src: u32) -> bool {
        let ok = self.flash.erase(dst);
        if !self.ok(ok) {
            return false;
        }
        let Some(c) = self.rd(src, SECTOR as usize) else {
            return false;
        };
        let ok = self.flash.program(dst, &c);
        self.ok(ok)
    }
}
