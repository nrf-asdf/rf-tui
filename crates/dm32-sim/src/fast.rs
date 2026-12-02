//! The fast codeplug protocol engine (core/cps/cps_fast.c, docs/spec/cps-fast.md), ported op by op: the debug link's
//! CODEPLUG command (0x1C). Line numbers are cps_fast.c's unless another file is named.
//!
//! Direct mode only is reachable: the DM-32's map has no staging area (board.c :249-265, so `stage_cap()` :191-195 is
//! 0), BEGIN staged is refused NO_STAGING (:410-414), and nothing staged (slots, the record, the commit copy in
//! `cps_fast_tick` :667-690, `cps_fast_resume`'s copy :701-732) can happen. Those paths are not ported.
//!
//! The engine shares the storage sector buffer (storage.c :516-534 `storage_buffer_acquire`) with the CPS shim: a
//! pending `X 1` sector holds it (cps_openfw.c :418), and a fast block holds it from BLOCK to END (:468, :271-276), so
//! each makes the other busy. The engine's state is RAM: a boot clears it (`cps_fast_resume` :706 `memset`).

use dm32_proto::lz4::{BLOCK, Lz4Stream, MAX_STREAM, crc32, lz4_encode_radio};

use crate::flash::{EE_IMAGE_SIZE, FlashMap, SECTOR, overlaps};
use crate::journal::Outcome;
use crate::radio::Sim;

// debuglink_proto.h statuses
const ST_OK: u8 = 0;
const ST_BAD_ARG: u8 = 2;
const ST_BUSY: u8 = 3;
const ST_UNAVAILABLE: u8 = 4;
const ST_REFUSED: u8 = 7; // dl_frame.h:47 DL_ST_REFUSED

// cps_fast.h :18-25
const CPSF_VERSION: u8 = 1;
const CPSF_SUMS_MAX: u8 = 16;
const CPSF_DATA_MAX: usize = 61;
const CPSF_READ_MAX: usize = 1000;
const CPSF_SESSION_MS: u32 = 10_000;
const BLOCK32: u32 = BLOCK as u32;
/// `READ_HDR` (:36): status, addr, format, length, CRC-32, offset, the reserved byte.
const READ_HDR: usize = 15;

// cps_fast.h :29-39
const OP_INFO: u8 = 0;
const OP_SUMS: u8 = 1;
const OP_READ: u8 = 2;
const OP_BEGIN: u8 = 3;
const OP_BLOCK: u8 = 4;
const OP_DATA: u8 = 5;
const OP_END: u8 = 6;
const OP_COMMIT: u8 = 7;
const OP_STATUS: u8 = 8;
const OP_ABORT: u8 = 9;
const OP_PIN_READ: u8 = 10;

// cps_fast.h :44-45
const FMT_LZ4: u8 = 1;
const FMT_BLANK: u8 = 2;
const MODE_DIRECT: u8 = 0;
const MODE_STAGED: u8 = 1;

// cps_fast.h :49-54 `CPSF_ST_*`
const ST_IDLE: u8 = 0;
const ST_OPEN: u8 = 1;
const ST_BLOCK: u8 = 2;
const ST_COMMITTING: u8 = 3;
const ST_DONE: u8 = 4;

// cps_fast.h :59-68 `CPSF_R_*`
const R_NONE: u8 = 0;
const R_RANGE: u8 = 1;
const R_STORAGE: u8 = 2;
const R_NO_STAGING: u8 = 3;
const R_STATE: u8 = 6;
const R_CRC: u8 = 7;
const R_STREAM: u8 = 8;
const R_FLASH: u8 = 9;

// The radio's time (stage 5d), from the real radio (firmware 144fc773, the stage5c real-radio run). The sim models no
// wire, so these are the radio's share only; each moves the virtual clock (the firmware's loop is busy meanwhile, and
// `hal_millis` runs on, the session's 10 s included) and is counted in `Sim::radio_us`. Nothing is slept.
/// SUMS: a 4 KB block read from the flash (with the VFO overlay) and its CRC-32, blank blocks included. F2: 1,153 pages
/// in 12.7 s, about 11 ms a page (the 73 requests' own wire time, under 0.6 s at 115200 baud, is inside that figure).
const SUMS_BLOCK_US: u64 = 11_000;
/// END: a block's write through the sector journal (three journaled sector writes: erase and program). F3: one block
/// of 440 stream bytes took 0.4 s from BEGIN to COMMIT; about 50 ms of that is the wire (some 600 bytes of frames at
/// 115200 baud), 11 ms the verify's SUMS, and the rest the five round trips (BEGIN, BLOCK, a window of DATA, END,
/// COMMIT; not measured apart) and this. 280 ms leaves those round trips about 10 ms each.
const FLASH_BLOCK_US: u64 = 280_000;

/// `cps_fast_stats_t` (cps_fast.h :75-84) with the state (`cps_fast_get_stats` :734-738): RAM, from zero at each
/// boot. The view's `cpsf.*` keys (debuglink_view.c :551-557).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FastStats {
    pub state: u8,
    pub blocks_read: u32,
    pub blocks_written: u32,
    pub commits: u32,
    pub refused: u32,
    /// The last refusal's reason (0 since BEGIN if none).
    pub reason: u8,
}

/// The engine's statics `s` (:39-57), direct mode's fields, and `stats` (:58).
#[derive(Debug, Clone, Default)]
pub(crate) struct FastEngine {
    state: u8,
    mode: u8,
    last_ms: u32,
    written: bool,
    blocks: u16,
    addr: u32,
    crc: u32,
    length: u16,
    received: u16,
    format: u8,
    /// `s.buf`: the shared sector buffer, held from BLOCK to END. A blank block's bytes; an LZ4 block decodes in
    /// `dec` (the firmware decodes straight into the buffer: the same bytes).
    buf: Option<Vec<u8>>,
    dec: Option<Lz4Stream>,
    copied: u16,
    pub(crate) stats: FastStats,
}

impl FastEngine {
    /// Whether the engine holds the storage sector buffer (a block between BLOCK and END).
    pub(crate) fn holds_buffer(&self) -> bool {
        self.buf.is_some()
    }

    /// `in_session` (:296-299).
    fn in_session(&self) -> bool {
        self.state == ST_OPEN || self.state == ST_BLOCK
    }

    /// `drop_block` (:271-280).
    fn drop_block(&mut self) {
        self.buf = None; // storage_buffer_release
        self.dec = None;
        if self.state == ST_BLOCK {
            self.state = ST_OPEN;
        }
    }
}

fn get16(p: &[u8]) -> u32 {
    u32::from(u16::from_le_bytes([p[0], p[1]]))
}

fn get32(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

fn status_only(st: u8) -> Vec<u8> {
    vec![st]
}

impl Sim {
    /// `refuse` (:262-269).
    fn fast_refuse(&mut self, why: u8) -> Vec<u8> {
        self.fast.stats.refused += 1;
        self.fast.stats.reason = why;
        vec![ST_REFUSED, why]
    }

    /// `storage_buffer_acquire` (storage.c :516-527) as the fast engine sees it: taken by a pending CPS sector
    /// (cps_openfw.c :418), by a fast block, or by someone the sim does not model (`buffer_held`).
    fn fast_buffer_free(&self) -> bool {
        !self.cfg.buffer_held && self.eng.pending().is_none() && !self.fast.holds_buffer()
    }

    /// `end_session` (:284-294): a direct session that wrote blocks re-reads the codeplug (`codeplug_written`,
    /// codeplug.c :618-622, so `codeplug_serial()` moves: the sim's `reloads`).
    fn fast_end_session(&mut self, state: u8) {
        self.fast.drop_block();
        if self.fast.written {
            self.reloads += 1;
            self.fast.stats.commits += 1;
        }
        self.fast.written = false;
        self.fast.state = state;
    }

    /// The radio busy for `us` (see [`SUMS_BLOCK_US`]): its clock runs on; counted for the tests.
    fn radio_busy(&mut self, us: u64) {
        self.radio_us += us;
        self.clock_us = self.clock_us.saturating_add(us);
    }

    /// `cps_fast_tick` (:661-666), direct mode: a session 10 s past its last request ends as an ABORT. Run at every
    /// pass of the host link loop (hostlink.c:563): here whenever the virtual clock moves, and before each frame.
    pub(crate) fn fast_tick(&mut self) {
        if !self.powered {
            return;
        }
        let now = self.now_ms();
        if self.fast.in_session() && now.wrapping_sub(self.fast.last_ms) > CPSF_SESSION_MS {
            self.fast_end_session(ST_IDLE); // the host went away
        }
    }

    /// `phys` (:138-141).
    fn fast_phys(m: &FlashMap, off: u32) -> u32 {
        m.openfw_eeprom.wrapping_add(off)
    }

    /// `block_ok` (:153-165) with `protected_area` (:144-149); the fault `fast_refuse_blocks` adds blocks to it.
    fn fast_block_ok(&self, off: u32) -> bool {
        let Some(m) = &self.cfg.flash_map else {
            return false;
        };
        if !off.is_multiple_of(BLOCK32) {
            return false;
        }
        let fl = m.openfw_flash.wrapping_sub(m.openfw_eeprom);
        let end = m.openfw_end.wrapping_sub(m.openfw_eeprom);
        if !(off < EE_IMAGE_SIZE || (off >= fl && off < end && end - off >= BLOCK32)) {
            return false;
        }
        let p = Self::fast_phys(m, off);
        let protected = overlaps(p, BLOCK32, m.settings_addr, m.settings_size)
            || overlaps(p, BLOCK32, m.journal_addr, 2 * SECTOR)
            || overlaps(p, BLOCK32, m.native_addr, m.native_size)
            || overlaps(p, BLOCK32, m.staging_addr, m.staging_size)
            || overlaps(p, BLOCK32, m.calibration_addr, m.calibration_size);
        self.flash.size() >= BLOCK32
            && p <= self.flash.size() - BLOCK32
            && !protected
            && !self.cfg.faults.fast_refuse_blocks.contains(&off)
    }

    /// The image block at `off` as the CPS shows it: the stored bytes with the live VFO over VFO A (`block_hash`
    /// :168-186, `op_read` :364-367; cps_openfw.c `cps_openfw_vfo_overlay` :154-162). `None`: the flash read failed.
    fn fast_block_bytes(&self, off: u32) -> Option<Vec<u8>> {
        let m = self.cfg.flash_map.as_ref()?;
        let p = Self::fast_phys(m, off);
        let mut b = self.flash.read(p, BLOCK)?.to_vec();
        self.overlay_vfo(u64::from(p), &mut b);
        Some(b)
    }

    /// CODEPLUG (debuglink.c:893-898, `cps_fast_cmd` :603-659): the reply payload, status first.
    pub(crate) fn codeplug_cmd(&mut self, req: &[u8]) -> Vec<u8> {
        if !self.cfg.cps_fast {
            return status_only(ST_UNAVAILABLE); // debuglink.c:896-897
        }
        if self.cfg.programming_locked {
            // :605-616 CONFIG_STARTUP_PIN: refused unless programming is allowed (a PIN_READ, op 10, needs the read
            // PIN, which the sim does not model: refused too)
            return status_only(ST_REFUSED);
        }
        let Some(&op) = req.first() else {
            return status_only(ST_BAD_ARG); // :618-620
        };
        if self.cfg.flash_map.is_none() {
            return status_only(ST_UNAVAILABLE); // :621-623 `map() == NULL`
        }
        // the host link loop's tick ran since the last frame (hostlink.c:563)
        self.fast_tick();
        let now = self.now_ms();
        if self.fast.in_session() {
            self.fast.last_ms = now; // :624-626
        }
        let a = &req[1..];
        match op {
            OP_INFO => self.fast_info(),
            OP_SUMS => self.fast_sums(a),
            OP_READ => self.fast_read(a),
            OP_BEGIN => self.fast_begin(a, now),
            OP_BLOCK => self.fast_block(a),
            OP_DATA => self.fast_data(a),
            OP_END => self.fast_end(a.len()),
            OP_COMMIT => self.fast_commit(a.len()),
            OP_STATUS => self.fast_status(),
            OP_ABORT => {
                // :648-655 (ST_COMMITTING is staged only: unreachable here)
                if self.fast.state == ST_COMMITTING {
                    return status_only(ST_BUSY);
                }
                if self.fast.in_session() {
                    self.fast_end_session(ST_IDLE);
                }
                status_only(ST_OK)
            }
            // :608-611 PIN_READ: the DM-32 builds CONFIG_STARTUP_PIN (boards/dm32/config.mk:39), and the sim models no
            // read PIN (`settings_read_pin_available` false, settings_pin.c:170-173): refused, whatever follows. The
            // status is 7 (DL_ST_REFUSED, dl_frame.h:47) as cps_fast.c:608-611 answers it, not 2 (BAD_ARG)
            OP_PIN_READ => status_only(ST_REFUSED),
            _ => status_only(ST_BAD_ARG), // :656-657
        }
    }

    /// `op_info` (:303-320); `stage_cap()` (:191-195) is hard-coded 0: board.c :249-265 gives the DM-32 no staging
    /// area (debug-asserted: staged mode is not modelled).
    fn fast_info(&self) -> Vec<u8> {
        let m = self.cfg.flash_map.as_ref().expect("checked by the caller");
        debug_assert_eq!(
            m.staging_size, 0,
            "a staging area: staged mode is not modelled"
        );
        let cap: u16 = 0;
        let flags = u8::from(cap != 0) | if self.storage_ready() { 2 } else { 0 };
        let mut b = vec![ST_OK, CPSF_VERSION, flags];
        b.extend_from_slice(&BLOCK32.to_le_bytes()[..2]);
        b.extend_from_slice(&[CPSF_SUMS_MAX, CPSF_DATA_MAX as u8]);
        b.extend_from_slice(&(CPSF_READ_MAX as u16).to_le_bytes());
        for v in [
            EE_IMAGE_SIZE,
            m.openfw_flash.wrapping_sub(m.openfw_eeprom),
            m.openfw_end.wrapping_sub(m.openfw_eeprom),
            m.openfw_eeprom,
        ] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&cap.to_le_bytes());
        b
    }

    /// `op_sums` (:322-347): the whole request refused when any block is outside the image.
    fn fast_sums(&mut self, a: &[u8]) -> Vec<u8> {
        if a.len() != 5 || a[4] == 0 || a[4] > CPSF_SUMS_MAX {
            return status_only(ST_BAD_ARG);
        }
        let (addr, count) = (get32(a), u32::from(a[4]));
        for i in 0..count {
            if !self.fast_block_ok(addr.wrapping_add(i * BLOCK32)) {
                return self.fast_refuse(R_RANGE);
            }
        }
        let mut out = vec![ST_OK];
        out.extend_from_slice(&addr.to_le_bytes());
        out.push(count as u8);
        out.extend_from_slice(&[0, 0]); // the mask, below
        let mut mask: u16 = 0;
        for i in 0..count {
            let Some(b) = self.fast_block_bytes(addr.wrapping_add(i * BLOCK32)) else {
                return self.fast_refuse(R_FLASH);
            };
            if b.iter().all(|&x| x == 0xFF) {
                mask |= 1 << i;
            }
            out.extend_from_slice(&crc32(&b).to_le_bytes());
        }
        out[6..8].copy_from_slice(&mask.to_le_bytes());
        self.radio_busy(SUMS_BLOCK_US * u64::from(count));
        out
    }

    /// `op_read` (:351-393): one window of the block's stream, encoded again for every READ (the radio's encoder,
    /// cps_lz4.c, byte for byte: `lz4_encode_radio`). It takes the storage buffer for the read: busy while a block
    /// is open or a CPS sector is pending.
    fn fast_read(&mut self, a: &[u8]) -> Vec<u8> {
        if a.len() != 6 {
            return status_only(ST_BAD_ARG); // the reply buffer (`cap`) always holds a window: debuglink.c's 1024
        }
        let (addr, offset) = (get32(a), get16(&a[4..]) as usize);
        if !self.fast_block_ok(addr) {
            return self.fast_refuse(R_RANGE);
        }
        if !self.fast_buffer_free() {
            return status_only(ST_BUSY); // a block being written, or a CPS sector pending
        }
        let Some(b) = self.fast_block_bytes(addr) else {
            return self.fast_refuse(R_FLASH);
        };
        let crc = crc32(&b);
        let blank = b.iter().all(|&x| x == 0xFF);
        let stream = if blank {
            Vec::new()
        } else {
            lz4_encode_radio(&b)
        };
        let total = stream.len();
        if offset > total {
            return status_only(ST_BAD_ARG);
        }
        let n = (total - offset).min(CPSF_READ_MAX);
        let mut out = vec![ST_OK];
        out.extend_from_slice(&addr.to_le_bytes());
        out.push(if blank { FMT_BLANK } else { FMT_LZ4 });
        out.extend_from_slice(&(total as u16).to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(offset as u16).to_le_bytes());
        out.push(0); // reserved
        out.extend_from_slice(&stream[offset..offset + n]);
        debug_assert!(out.len() <= READ_HDR + CPSF_READ_MAX);
        if offset + n == total {
            self.fast.stats.blocks_read += 1;
        }
        out
    }

    /// `op_begin` (:395-441), direct mode; staged is refused NO_STAGING (no staging area).
    fn fast_begin(&mut self, a: &[u8], now: u32) -> Vec<u8> {
        if a.len() != 1 || a[0] > MODE_STAGED {
            return status_only(ST_BAD_ARG);
        }
        if self.fast.state == ST_COMMITTING {
            return status_only(ST_BUSY);
        }
        if self.fast.in_session() {
            return self.fast_refuse(R_STATE);
        }
        if !self.storage_ready() {
            return self.fast_refuse(R_STORAGE);
        }
        if a[0] == MODE_STAGED {
            // stage_cap() hard-coded 0 (the DM-32's map has no staging area; staged sessions are not ported)
            debug_assert_eq!(
                self.cfg.flash_map.as_ref().map_or(0, |m| m.staging_size),
                0,
                "a staging area: staged mode is not modelled"
            );
            return self.fast_refuse(R_NO_STAGING);
        }
        let f = &mut self.fast;
        f.state = ST_OPEN;
        f.mode = a[0];
        f.written = false;
        f.blocks = 0;
        f.copied = 0;
        f.last_ms = now;
        f.stats.reason = R_NONE;
        vec![ST_OK, 0, 0] // stage_max 0
    }

    /// `op_block` (:443-483). A BLOCK while a block is open starts it again with the buffer it holds.
    fn fast_block(&mut self, a: &[u8]) -> Vec<u8> {
        if a.len() != 11 {
            return status_only(ST_BAD_ARG);
        }
        let (addr, format, length) = (get32(a), a[4], get16(&a[5..]) as usize);
        let bad = if format == FMT_LZ4 {
            length == 0 || length > MAX_STREAM
        } else {
            format != FMT_BLANK || length != 0
        };
        if bad {
            return status_only(ST_BAD_ARG);
        }
        if !self.fast.in_session() {
            return self.fast_refuse(R_STATE);
        }
        if !self.fast_block_ok(addr) {
            return self.fast_refuse(R_RANGE);
        }
        // :459-467 the staged slot limit: staged sessions never open here
        if !self.fast.holds_buffer() {
            if !self.fast_buffer_free() {
                return status_only(ST_BUSY);
            }
            self.fast.buf = Some(vec![0; BLOCK]);
        }
        let f = &mut self.fast;
        f.addr = addr;
        f.format = format;
        f.length = length as u16;
        f.crc = get32(&a[7..]);
        f.received = 0;
        if format == FMT_BLANK {
            f.buf = Some(vec![0xFF; BLOCK]);
            f.dec = None;
        } else {
            f.dec = Some(Lz4Stream::new(BLOCK)); // cps_lz4_dec_init
        }
        f.state = ST_BLOCK;
        status_only(ST_OK)
    }

    /// `op_data` (:485-508): new bytes must follow on from what came; a repeat of bytes already taken is only
    /// answered; a gap is refused with the block left open; a corrupt stream drops the block.
    fn fast_data(&mut self, a: &[u8]) -> Vec<u8> {
        if a.len() < 3 || a.len() - 2 > CPSF_DATA_MAX {
            return status_only(ST_BAD_ARG);
        }
        if self.fast.state != ST_BLOCK {
            return self.fast_refuse(R_STATE);
        }
        let (off, n) = (get16(a) as usize, a.len() - 2);
        let received = usize::from(self.fast.received);
        if off + n > received {
            if off != received || off + n > usize::from(self.fast.length) {
                return self.fast_refuse(R_STREAM);
            }
            // `cps_lz4_dec_feed` (cps_lz4.c); a blank block has length 0 and never gets here
            let fed = self
                .fast
                .dec
                .as_mut()
                .is_some_and(|d| d.feed(&a[2..]).is_ok());
            if !fed {
                self.fast.drop_block();
                return self.fast_refuse(R_STREAM);
            }
            self.fast.received = (off + n) as u16;
        }
        let mut out = vec![ST_OK];
        out.extend_from_slice(&self.fast.received.to_le_bytes());
        out
    }

    /// `op_end` (:528-559), direct mode: the stream whole and decoded to 4096 bytes, the CRC-32, then the VFO side
    /// effect and the write through the settings area's rule and the sector journal (`codeplug_kv_commit`,
    /// codeplug_kv.c :242-245). A power cut in the journal answers nothing.
    fn fast_end(&mut self, len: usize) -> Vec<u8> {
        if len != 0 {
            return status_only(ST_BAD_ARG);
        }
        if self.fast.state != ST_BLOCK {
            return self.fast_refuse(R_STATE);
        }
        let whole = usize::from(self.fast.received) == usize::from(self.fast.length);
        let block = if self.fast.format == FMT_LZ4 {
            // `cps_lz4_dec_done` (cps_lz4.c :184-188)
            self.fast.dec.clone().and_then(|d| d.finish().ok())
        } else {
            self.fast.buf.clone()
        };
        let Some(block) = block.filter(|_| whole) else {
            self.fast.drop_block();
            return self.fast_refuse(R_STREAM);
        };
        if crc32(&block) != self.fast.crc {
            self.fast.drop_block();
            return self.fast_refuse(R_CRC);
        }
        // the decoded bytes are in the buffer (the firmware decodes into it)
        self.fast.buf = Some(block.clone());
        let p = Self::fast_phys(
            self.cfg.flash_map.as_ref().expect("checked by the caller"),
            self.fast.addr,
        );
        // the fault `fail_fast_end_flash`: this END's rewrite fails (nothing written here), refused FLASH
        if self
            .cfg
            .faults
            .fail_fast_end_flash
            .contains(&self.fast_ops[usize::from(OP_END)])
        {
            self.fast.drop_block();
            return self.fast_refuse(R_FLASH);
        }
        // :548 (staged mode's `stage_block` :545-546 is unreachable here)
        self.vfo_written(p, &block);
        let ok = match self.kv_commit(p, &block) {
            Outcome::Done(ok) => {
                self.radio_busy(FLASH_BLOCK_US);
                ok
            }
            Outcome::PowerCut => {
                self.power_off();
                return Vec::new();
            }
        };
        self.fast.written = self.fast.written || ok;
        self.fast.drop_block();
        if !ok {
            return self.fast_refuse(R_FLASH);
        }
        self.fast.blocks += 1;
        self.fast.stats.blocks_written += 1;
        status_only(ST_OK)
    }

    /// `op_commit` (:561-590), direct mode: the session ends, the codeplug re-read if a block was written.
    fn fast_commit(&mut self, len: usize) -> Vec<u8> {
        if len != 0 {
            return status_only(ST_BAD_ARG);
        }
        if self.fast.state == ST_COMMITTING {
            return status_only(ST_BUSY);
        }
        if self.fast.state != ST_OPEN {
            return self.fast_refuse(R_STATE);
        }
        // :572-575: direct (staged sessions never open here)
        debug_assert_eq!(self.fast.mode, MODE_DIRECT);
        self.fast_end_session(ST_DONE);
        status_only(ST_OK)
    }

    /// `op_status` (:592-601).
    fn fast_status(&self) -> Vec<u8> {
        let f = &self.fast;
        let mut out = vec![ST_OK, f.state, f.mode];
        out.extend_from_slice(&f.blocks.to_le_bytes());
        out.extend_from_slice(&f.copied.to_le_bytes());
        out.push(f.stats.reason);
        out
    }

    /// `cps_fast_get_stats` (:734-738).
    pub(crate) fn fast_stats(&self) -> FastStats {
        FastStats {
            state: self.fast.state,
            ..self.fast.stats.clone()
        }
    }
}
