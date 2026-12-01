//! The firmware's open-firmware CPS shim (core/cps/cps_openfw.c), ported line for line: request assembly from the
//! byte stream (`needed`, `junk`, `process`, `cps_feed`), `R`, the `X 1/2/3` write state machine, `C`, the VFO side
//! effect, and the settings-area keep rule (core/codeplug/codeplug_kv.c). Line numbers below are cps_openfw.c's unless
//! another file is named.

use crate::flash::{CHANNEL_SIZE, EE_IMAGE_SIZE, EE_VFO_A, SECTOR, overlaps};
use crate::journal::{Outcome, Region, Storage, crc32};
use crate::radio::Sim;
use crate::vfo::{self, VfoSettings};

/// `CPS_REQUEST_MAX` (cps_openfw.h :16): the request buffer.
pub const CPS_REQUEST_MAX: usize = 2048;
/// cps_openfw.h :18-20.
pub const CPS_GAP_MS: u32 = 3;
pub const CPS_STALL_MS: u32 = 50;
pub const CPS_SESSION_MS: u32 = 10_000;
const NAK: u8 = 0x2D;

/// `cps_stats_t` (cps_openfw.h :28-39).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpsStats {
    pub requests: u32,
    pub reads: u32,
    pub commits: u32,
    pub refused: u32,
    pub overflows: u32,
    pub junk: u32,
    pub reboots_ignored: u32,
    pub last: u8,
    pub session: bool,
    pub pending: bool,
}

/// The engine's statics (:27-40).
pub(crate) struct Engine {
    req: [u8; CPS_REQUEST_MAX],
    req_len: usize,
    overflow: bool,
    pub(crate) last_rx_ms: u32,
    pub(crate) stats: CpsStats,
    sector: Option<Vec<u8>>,
    sector_addr: u32,
    sector_cal: bool,
    image_written: bool,
    reboot_req: Option<bool>,
    programming: bool,
}

impl Engine {
    pub(crate) fn new() -> Self {
        Self {
            req: [0; CPS_REQUEST_MAX],
            req_len: 0,
            overflow: false,
            last_rx_ms: 0,
            stats: CpsStats::default(),
            sector: None,
            sector_addr: 0,
            sector_cal: false,
            image_written: false,
            reboot_req: None,
            programming: false,
        }
    }

    /// `cps_init` (:655-666); `last_rx_ms` is not reset there either.
    pub(crate) fn init(&mut self) {
        let last = self.last_rx_ms;
        *self = Self::new();
        self.last_rx_ms = last;
    }

    /// `cps_mid_request` (:726-729): the shim holds part of a request (or is discarding an overflow).
    pub(crate) fn mid_request(&self) -> bool {
        self.req_len > 0 || self.overflow
    }

    /// The pending sector's physical address.
    pub(crate) fn pending(&self) -> Option<u32> {
        self.sector.as_ref().map(|_| self.sector_addr)
    }
}

fn be32(p: &[u8]) -> u32 {
    u32::from_be_bytes([p[0], p[1], p[2], p[3]])
}

fn le32(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

/// `junk` (:613-616).
fn junk(b: u8) -> bool {
    !matches!(b, b'R' | b'W' | b'X' | b'C' | b'D')
}

// --- codeplug_kv.c: the settings area and its keep rule ---

const KV_ADDR: u32 = 0xE000; // codeplug_kv.h :12
const KV_MAGIC: u32 = 0x564B_4652; // "RFKV"
const KV_VERSION: u8 = 1;
const KV_HDR: usize = 16;
const ENTRY_HDR: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KvState {
    Empty,
    Valid { hdr: usize, len: usize, crc: u32 },
    Bad,
    Newer,
}

/// `header` (codeplug_kv.c :32-50).
fn kv_header(h: &[u8]) -> KvState {
    if le32(h) != KV_MAGIC {
        return if h[..KV_HDR].iter().all(|&b| b == 0xFF) {
            KvState::Empty
        } else {
            KvState::Bad
        };
    }
    if h[4] != KV_VERSION {
        return if h[4] > KV_VERSION {
            KvState::Newer
        } else {
            KvState::Bad
        };
    }
    let hdr = usize::from(h[5]);
    let len = usize::from(u16::from_le_bytes([h[6], h[7]]));
    if hdr >= KV_HDR && hdr + len <= SECTOR as usize {
        KvState::Valid {
            hdr,
            len,
            crc: le32(&h[8..]),
        }
    } else {
        KvState::Bad
    }
}

/// `walk_ok` (codeplug_kv.c :53-66).
fn kv_walk_ok(data: &[u8]) -> bool {
    let mut at = 0;
    while at < data.len() {
        if data.len() - at < ENTRY_HDR
            || usize::from(u16::from_le_bytes([data[at + 2], data[at + 3]]))
                > data.len() - at - ENTRY_HDR
        {
            return false;
        }
        at += ENTRY_HDR + usize::from(u16::from_le_bytes([data[at + 2], data[at + 3]]));
    }
    true
}

/// `codeplug_kv_check` (codeplug_kv.c :107-117) on a sector's bytes. `check_flash` (:70-105) is the same checks on the
/// stored sector (the sim reads it whole), so both use this.
fn kv_check(sector: &[u8]) -> KvState {
    match kv_header(sector) {
        KvState::Valid { hdr, len, crc } => {
            let d = &sector[hdr..hdr + len];
            if crc32(0, d) == crc && kv_walk_ok(d) {
                KvState::Valid { hdr, len, crc }
            } else {
                KvState::Bad
            }
        }
        s => s,
    }
}

impl Sim {
    // --- storage glue ---

    pub(crate) fn region(&self) -> Region {
        match (&self.cfg.flash_map, &self.cfg.storage) {
            (Some(_), Some(s)) => match s.region {
                1 => Region::Ours,
                2 => Region::Foreign,
                _ => Region::None,
            },
            _ => Region::None,
        }
    }

    /// `storage_ready` (storage.c :396-399).
    pub(crate) fn storage_ready(&self) -> bool {
        self.region() == Region::Ours
    }

    /// `storage_sector_write` (storage.c :471-484 checks; the journal in `journal.rs`).
    fn storage_sector_write(&mut self, addr: u32, data: &[u8]) -> Outcome {
        if !self.storage_ready() {
            // `refused` (:463-469)
            if self.region() == Region::Foreign {
                self.storage.foreign_refusals += 1;
            }
            return Outcome::Done(false);
        }
        let map = self.cfg.flash_map.clone().expect("ready means a map");
        let cut = self.cfg.faults.power_cut;
        let fail_compare = self.cfg.faults.fail_compare;
        let mut st = Storage {
            flash: &mut self.flash,
            map: &map,
            stats: &mut self.storage,
        };
        st.sector_write(addr, data, &mut self.journaled, cut, fail_compare)
    }

    /// `area_addr` (codeplug_kv.c :20-30).
    fn kv_area_addr(&self) -> Option<u32> {
        let m = self.cfg.flash_map.as_ref()?;
        if self.cfg.codeplug_foreign
            || self.flash.size() == 0
            || u64::from(m.openfw_eeprom) + u64::from(KV_ADDR) + u64::from(SECTOR)
                > u64::from(self.flash.size())
        {
            return None;
        }
        Some(m.openfw_eeprom + KV_ADDR)
    }

    /// `codeplug_kv_keep` (codeplug_kv.c :229-240): the settings-area sector is left as stored when the stored area is
    /// newer, or valid while the CPS's copy is not.
    fn kv_keep(&self, addr: u32, sector: &[u8]) -> bool {
        let Some(a) = self.kv_area_addr() else {
            return false; // another sector, or a foreign codeplug's bytes: written as they come
        };
        if addr != a {
            return false;
        }
        let stored = match self.flash.read(a, SECTOR as usize) {
            Some(s) => kv_check(s),
            None => KvState::Empty,
        };
        stored == KvState::Newer
            || (matches!(stored, KvState::Valid { .. })
                && !matches!(kv_check(sector), KvState::Valid { .. }))
    }

    /// `codeplug_kv_commit` (codeplug_kv.c :242-245).
    pub(crate) fn kv_commit(&mut self, addr: u32, sector: &[u8]) -> Outcome {
        if self.kv_keep(addr, sector) {
            self.kv_kept += 1;
            return Outcome::Done(true);
        }
        self.storage_sector_write(addr, sector)
    }

    // --- output ---

    fn send(&mut self, b: &[u8]) {
        self.reply.extend_from_slice(b);
    }

    fn nak(&mut self) {
        self.send(&[NAK]);
    }

    fn refuse(&mut self) {
        self.eng.stats.refused += 1;
        self.nak();
    }

    fn ack(&mut self) {
        let r = [self.eng.req[0], self.eng.req[1]];
        self.send(&r);
    }

    fn drop_sector(&mut self) {
        self.eng.sector = None;
        self.eng.stats.pending = false;
    }

    /// `end_session` (:98-106): the `C 5` / session-timeout reload.
    fn end_session(&mut self) {
        self.drop_sector();
        if self.eng.image_written {
            self.eng.image_written = false;
            self.reloads += 1; // codeplug_written() -> codeplug_reload()
        }
        self.eng.stats.session = false;
    }

    // --- the VFO (:108-189) ---

    fn vfo_addr(&self) -> Option<u32> {
        self.cfg
            .flash_map
            .as_ref()
            .map(|m| m.openfw_eeprom + EE_VFO_A)
    }

    /// `vfo_record` (:132-141): the VFO A record as the radio shows it, the settings' VFO (`vfo_from_settings`
    /// :110-129) encoded over the stored bytes (`codeplug_openfw_encode`, so vendor bytes stay). `None` when the
    /// settings hold no VFO (`vfo_rx_hz` 0): then nothing is overlaid and R shows the stored bytes.
    pub(crate) fn vfo_record(&self) -> Option<Vec<u8>> {
        let v = self.vfo_addr()?;
        vfo::record(&self.vfo, self.flash.read(v, CHANNEL_SIZE as usize)?)
    }

    /// The live VFO overlaid on `data` read from physical `addr` (`read_flash` :250-267, `overlay_vfo` :144-152).
    pub(crate) fn overlay_vfo(&self, addr: u64, data: &mut [u8]) {
        let (Some(v), Some(rec)) = (self.vfo_addr(), self.vfo_record()) else {
            return;
        };
        let v = u64::from(v);
        for (i, &b) in rec.iter().enumerate().take(CHANNEL_SIZE as usize) {
            let a = v + i as u64;
            if a >= addr && a < addr + data.len() as u64 {
                data[(a - addr) as usize] = b;
            }
        }
    }

    /// `cps_openfw_vfo_written` (:165-189): a committed sector whose VFO A record differs from the live record and
    /// decodes gives the VFO its settings (:177-188). The record read back afterwards is the one re-encoded from them,
    /// not the one written.
    pub(crate) fn vfo_written(&mut self, addr: u32, data: &[u8]) {
        let Some(v) = self.vfo_addr() else {
            return;
        };
        if v < addr || u64::from(v) + u64::from(CHANNEL_SIZE) > u64::from(addr) + u64::from(SECTOR)
        {
            return;
        }
        let o = (v - addr) as usize;
        let rec = &data[o..o + CHANNEL_SIZE as usize];
        if self.vfo_record().as_deref() == Some(rec) {
            return; // unchanged (written back as read)
        }
        let Some(ch) = vfo::decode(rec) else {
            return; // not a valid record
        };
        self.vfo = VfoSettings::from_channel(&ch);
        self.vfo_settings_writes += 1;
    }

    // --- W / X (:350-476) ---

    /// `writable` (:359-377).
    fn writable(&self, addr: u32) -> Option<bool> {
        let m = self.cfg.flash_map.as_ref()?;
        if !self.storage_ready() || addr >= self.flash.size() {
            return None;
        }
        if overlaps(addr, SECTOR, m.settings_addr, m.settings_size)
            || overlaps(addr, SECTOR, m.journal_addr, 2 * SECTOR)
            || overlaps(addr, SECTOR, m.native_addr, m.native_size)
        {
            return None;
        }
        if m.calibration_size != 0 && overlaps(addr, SECTOR, m.calibration_addr, m.calibration_size)
        {
            return Some(true);
        }
        let ee = addr >= m.openfw_eeprom
            && u64::from(addr) < u64::from(m.openfw_eeprom) + u64::from(EE_IMAGE_SIZE);
        let fl = addr >= m.openfw_flash && addr < m.openfw_end;
        (ee || fl).then_some(false)
    }

    /// `byte_ok` (:381-388).
    fn byte_ok(&self, a: u32) -> bool {
        if self.eng.sector_cal {
            let m = self.cfg.flash_map.as_ref().expect("a sector is pending");
            return a >= m.calibration_addr && a < m.calibration_addr + m.calibration_size;
        }
        true
    }

    fn cmd_write(&mut self) {
        let sub = self.eng.req[1];
        if self.eng.req[0] == b'W' {
            // the STM32 family's "fake write" (:400-408)
            if (1..=4).contains(&sub) {
                self.ack();
            } else {
                self.refuse();
            }
            return;
        }
        match sub {
            1 => {
                let r = &self.eng.req;
                let addr = ((u32::from(r[2]) << 16) | (u32::from(r[3]) << 8) | u32::from(r[4]))
                    .wrapping_mul(SECTOR);
                let w = self.writable(addr);
                // :413-417 an X 1 while a sector is pending is refused, and the pending sector dropped
                let (true, Some(cal)) = (self.eng.sector.is_none(), w) else {
                    self.drop_sector();
                    self.refuse();
                    return;
                };
                // :418-423 the shared buffer (`buffer_held`: someone else has it; a fast block open holds it,
                // cps_fast.c :468) and the sector's bytes
                let bytes = if self.cfg.buffer_held || self.fast.holds_buffer() {
                    None
                } else {
                    self.flash.read(addr, SECTOR as usize).map(<[u8]>::to_vec)
                };
                let Some(bytes) = bytes else {
                    self.drop_sector();
                    self.refuse();
                    return;
                };
                self.eng.sector = Some(bytes);
                self.eng.sector_addr = addr;
                self.eng.sector_cal = cal;
                self.eng.stats.pending = true;
                self.ack();
            }
            2 => {
                let addr = be32(&self.eng.req[2..]);
                let mut len = u32::from(u16::from_be_bytes([self.eng.req[6], self.eng.req[7]]));
                if self.eng.sector.is_none() {
                    self.refuse();
                    return;
                }
                // :437-439, a FIRMWARE BUG ported as it is: `req_len` is size_t, so for a request handled with fewer
                // than 8 bytes (a short X 2 taken at the 50 ms stall) `req_len - 8u` wraps to a huge value and the
                // clip does nothing. The loop then takes the header's length (its missing bytes read as the cleared
                // 0 behind the request) and merges bytes from past what came: zeros from the cleared buffer, and past
                // the 2048-byte buffer whatever RAM follows it (the sim reads 0 there and counts it, `x2_overread`).
                let room = (self.eng.req_len as u32).wrapping_sub(8);
                if len > room {
                    len = room; // clipped to what came
                }
                for i in 0..len {
                    let a = addr.wrapping_add(i);
                    let idx = 8 + i as usize;
                    let b = if idx < CPS_REQUEST_MAX {
                        self.eng.req[idx]
                    } else {
                        self.x2_overread += 1;
                        0
                    };
                    let sa = self.eng.sector_addr;
                    if a >= sa
                        && u64::from(a) < u64::from(sa) + u64::from(SECTOR)
                        && self.byte_ok(a)
                    {
                        // :442 outside the pending sector: not merged, and still acknowledged below
                        self.eng.sector.as_mut().expect("checked")[(a - sa) as usize] = b;
                    }
                }
                self.ack();
            }
            3 => {
                let Some(sector) = self.eng.sector.clone() else {
                    self.refuse();
                    return;
                };
                let addr = self.eng.sector_addr;
                self.vfo_written(addr, &sector);
                // :455-457 the settings area's keep rule: acknowledged, left as stored
                let ok = match self.kv_commit(addr, &sector) {
                    Outcome::Done(ok) => ok,
                    Outcome::PowerCut => {
                        self.power_off();
                        return;
                    }
                };
                self.drop_sector();
                if !ok {
                    self.refuse();
                    return;
                }
                self.eng.stats.commits += 1;
                self.eng.image_written = true;
                self.ack();
            }
            4 => self.ack(), // EEPROM write: emulated in flash (:468-470)
            _ => {
                self.drop_sector();
                self.refuse();
            }
        }
    }

    // --- C (:478-520) ---

    fn cmd_control(&mut self) {
        let sub = self.eng.req[1];
        match sub {
            5 => self.end_session(),
            6 => match self.eng.req[2] {
                0 | 1 => {
                    self.nak();
                    // only after C 0 (:493-498)
                    if !self.eng.programming {
                        self.eng.stats.reboots_ignored += 1;
                        return;
                    }
                    self.eng.programming = false;
                    self.end_session();
                    self.eng.reboot_req = Some(self.eng.req[2] == 0);
                    return;
                }
                _ => {} // 2 settings_flush (not modelled), LEDs, clock, ...
            },
            0 => self.eng.programming = true,
            _ => {}
        }
        self.nak();
    }

    // --- R (:304-348) ---

    fn cmd_read(&mut self) {
        let req: [u8; 8] = self.eng.req[..8].try_into().expect("8 bytes");
        let r = self.answer_read(&req);
        if r == [NAK] {
            self.eng.stats.refused += 1;
        } else {
            self.eng.stats.reads += 1;
        }
        self.send(&r);
    }

    // --- request assembly (:522-653) ---

    /// `needed` (:525-576): > 0 the total, 0 more header bytes first, -1 ends at the gap.
    fn needed(&self) -> i64 {
        let (r, n) = (&self.eng.req, self.eng.req_len);
        if n == 0 {
            return 0;
        }
        match r[0] {
            b'R' => 8,
            b'W' | b'X' => {
                if n < 2 {
                    return 0;
                }
                match r[1] {
                    1 => 5,
                    3 => 2,
                    2 | 4 | 7 => {
                        if n < 8 {
                            0
                        } else {
                            8 + i64::from(u16::from_be_bytes([r[6], r[7]]))
                        }
                    }
                    _ => 2,
                }
            }
            b'C' => {
                if n < 2 {
                    return 0;
                }
                if r[1] == 2 {
                    for (i, &b) in r.iter().enumerate().take(n).skip(7) {
                        if b == 0 {
                            return i as i64 + 1;
                        }
                    }
                    return if n >= 23 { 23 } else { -1 };
                }
                if r[1] == 6 {
                    if n < 3 {
                        return 0;
                    }
                    return if r[2] == 7 { 7 } else { 3 };
                }
                if r[1] == b'P' {
                    return -1;
                }
                2
            }
            _ => -1,
        }
    }

    /// `handle` (:578-609), with the injected X faults.
    fn handle(&mut self, n: usize) {
        self.log
            .push(self.eng.req[..n.min(CPS_REQUEST_MAX)].to_vec());
        self.eng.stats.requests += 1;
        if self.cfg.programming_locked {
            // CONFIG_STARTUP_PIN and the lock closed: every request refused (:581-586)
            self.refuse();
            return;
        }
        self.eng.stats.last = self.eng.req[0];
        self.eng.stats.session = true;
        if self.eng.req[0] == b'X'
            && n > 1
            && self.eng.req[1] == 1
            && self.cfg.faults.refuse_next_x1 > 0
        {
            self.cfg.faults.refuse_next_x1 -= 1;
            self.drop_sector();
            self.refuse();
            return;
        }
        if self.eng.req[0] == b'X' && self.refuse_armed {
            // fault: refused as the firmware's own failure paths refuse (the pending sector dropped, nothing written)
            self.refuse_armed = false;
            self.drop_sector();
            self.refuse();
            return;
        }
        match self.eng.req[0] {
            b'R' => self.cmd_read(),
            b'W' | b'X' => self.cmd_write(),
            b'C' => self.cmd_control(),
            b'D' => {
                let r = [b'D', if n > 1 { self.eng.req[1] } else { 0 }, 0];
                self.send(&r);
            }
            _ => self.refuse(),
        }
    }

    /// `process` (:621-653).
    fn process(&mut self, gap: bool, stall: bool) {
        while self.eng.req_len > 0 && self.powered {
            let len = self.eng.req_len;
            let skip = self.eng.req[..len].iter().take_while(|&&b| junk(b)).count();
            if skip > 0 {
                self.eng.stats.junk += skip as u32;
                self.eng.req.copy_within(skip..len, 0);
                self.eng.req_len -= skip;
                self.eng.req[self.eng.req_len..len].fill(0);
                continue;
            }
            let n = self.needed();
            if n > CPS_REQUEST_MAX as i64 {
                self.eng.overflow = true; // wait for the gap, then '-'
                return;
            }
            if n > 0 && self.eng.req_len >= n as usize {
                let n = n as usize;
                self.handle(n);
                if !self.powered {
                    return;
                }
                let len = self.eng.req_len;
                self.eng.req.copy_within(n..len, 0);
                self.eng.req_len -= n;
                self.eng.req[self.eng.req_len..len].fill(0); // clear behind
            } else if if n < 0 { gap } else { stall } {
                let len = self.eng.req_len;
                self.handle(len);
                if !self.powered {
                    return;
                }
                self.eng.req[..len].fill(0);
                self.eng.req_len = 0;
            } else {
                return;
            }
        }
    }

    /// `reboot_now` (:669-679): the reboot `C 6 0 / 1` asked for, after the bytes at hand.
    fn reboot_now(&mut self) {
        if let Some(save) = self.eng.reboot_req.take() {
            self.eng.req_len = 0;
            self.reboots.push(save);
            self.boot();
        }
    }

    /// `cps_feed` (:681-719). `buf` empty is a tick.
    pub(crate) fn cps_feed(&mut self, buf: &[u8]) {
        if !self.powered {
            return;
        }
        let now = self.now_ms();
        let quiet = now.wrapping_sub(self.eng.last_rx_ms);
        let gap = quiet >= CPS_GAP_MS;
        let stall = quiet >= CPS_STALL_MS;
        if gap && self.eng.overflow {
            self.eng.overflow = false;
            self.eng.req_len = 0;
            self.eng.req.fill(0);
            self.eng.stats.overflows += 1;
            self.refuse();
        } else if gap && self.eng.req_len > 0 {
            self.process(true, stall);
        }
        if !self.powered {
            return;
        }
        if buf.is_empty() {
            if self.eng.stats.session && quiet > CPS_SESSION_MS {
                self.end_session();
            }
            self.reboot_now();
            return;
        }
        if quiet > CPS_SESSION_MS {
            self.eng.programming = false;
        }
        self.eng.last_rx_ms = now;
        if self.eng.overflow {
            return; // discard until the gap
        }
        if self.eng.req_len + buf.len() > CPS_REQUEST_MAX {
            self.eng.overflow = true;
            return;
        }
        let at = self.eng.req_len;
        self.eng.req[at..at + buf.len()].copy_from_slice(buf);
        self.eng.req_len += buf.len();
        self.process(false, false);
        if self.powered {
            self.reboot_now();
        }
    }
}
