//! The fast codeplug protocol in the commands (stage 5c): which path a command takes, and the fast reads.
//!
//! `codeplug read`, `codeplug write` and `iddb write` take the fast protocol ([`dm32_proto::fast`]: the debug link's
//! CODEPLUG command, whole 4 KB blocks as LZ4 streams, CRC-32 sums) when the radio offers it, and the stage 4 X path
//! otherwise. [`choose`] decides, once per command, after identify:
//!
//! - `--cps` forces the X path.
//! - The radio's VERSION features must list `CPS_FAST`, and CODEPLUG INFO must answer sanely ([`fast_info`]: protocol
//!   1, 4096-byte blocks, the protocol's limits), with the codeplug at 0x700000 and, for a write, the flash writable.
//!   Anything else falls back to the X path with a one-line note saying why.
//!
//! The reads ([`read_blocks`]): SUMS (16 blocks at a time: which are blank, and each one's CRC-32), then READ for every
//! block that is not blank and not already known by its CRC (a database page equal to the file's), each READ checked
//! against its own CRC-32 by [`fast_read_block`]. A blank block is 4096 bytes of `FF` without a READ. The bytes are the
//! X path's (`R 1`): the radio overlays the live VFO A on both (cps_fast.c `op_read`/`block_hash`, cps_openfw.c
//! `cmd_read`).

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Instant;

use dm32_codeplug::image::{CODEPLUG_SPAN, EDITOR_REGIONS};
use dm32_proto::cps::DM32_FLASH_BASE;
use dm32_proto::fast::{
    FastError, FastInfo, FastLink, REPLY_TIMEOUT, SUMS_MAX, fast_info, fast_read_block, fast_sums,
};
use dm32_proto::lz4::{BLANK_CRC, BLOCK};
use dm32_proto::transport::Transport;

/// The VERSION feature that says the radio answers CODEPLUG (config/features.mk: `CPS_OPENFW` with `DEBUGLINK`).
pub const FAST_FEATURE: &str = "CPS_FAST";

/// What [`FastStatus`](dm32_proto::fast::FastStatus) `state` 0 after a refused step means: the radio's session ended
/// under the write (cps_fast.c `cps_fast_tick`: 10 s after the last request).
pub const SESSION_ENDED: &str = "the radio ended the write session: 10 s passed without a request from this computer \
     (did it sleep, or the cable stall?)";

/// The path a command takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The fast protocol, with the radio's INFO.
    Fast(FastInfo),
    /// The stage 4 X path (`R 1` reads, `X 1`/`X 2`/`X 3` writes).
    X,
}

impl Route {
    pub fn is_fast(&self) -> bool {
        matches!(self, Route::Fast(_))
    }
}

/// Whether a VERSION feature list (comma-separated, as the gates keep it) holds `CPS_FAST`.
pub fn offers_fast(features: &str) -> bool {
    features.split(',').any(|f| f.trim() == FAST_FEATURE)
}

/// The path for this command (see the module docs). `write`: the flash must be writable too. Says on `err` which path
/// and, on a fallback, why, in one line.
pub fn choose(
    t: &mut dyn Transport,
    features: &str,
    cps: bool,
    write: bool,
    err: &mut dyn Write,
) -> Route {
    if cps {
        let _ = writeln!(err, "path: the X path (--cps)");
        return Route::X;
    }
    let fallback = |why: &str, err: &mut dyn Write| {
        let _ = writeln!(err, "note: {why}: using the X path");
        Route::X
    };
    if !offers_fast(features) {
        return fallback(
            "the radio does not offer the fast protocol (no CPS_FAST in its VERSION features)",
            err,
        );
    }
    let info = match fast_info(&mut FastLink::new(t, REPLY_TIMEOUT)) {
        Ok(i) => i,
        Err(e) => return fallback(&format!("the fast protocol's INFO failed ({e})"), err),
    };
    if info.openfw_eeprom != DM32_FLASH_BASE {
        return fallback(
            &format!(
                "the fast protocol's INFO puts the codeplug at 0x{:X}, not 0x{DM32_FLASH_BASE:X}",
                info.openfw_eeprom
            ),
            err,
        );
    }
    if write && !info.writable {
        return fallback(
            "the fast protocol's INFO says the flash can't be written",
            err,
        );
    }
    let _ = writeln!(err, "path: the fast protocol (CODEPLUG)");
    Route::Fast(info)
}

/// The fast protocol's INFO must put `openfw_end` where the gates found it (`iddb write`'s gate 3b, from the same
/// command's INFO earlier): a radio that answers otherwise now is refused before anything is sent.
pub fn same_end(info: &FastInfo, openfw_end_phys: u32) -> Result<(), String> {
    let end = u64::from(info.openfw_eeprom) + u64::from(info.end);
    if end == u64::from(openfw_end_phys) {
        Ok(())
    } else {
        Err(format!(
            "the fast protocol's INFO puts openfw_end at 0x{end:06X}, not the 0x{openfw_end_phys:06X} read before"
        ))
    }
}

/// The 4 KB blocks (image offsets) holding any byte of the editor regions, in order.
pub fn editor_blocks() -> Vec<u32> {
    let mut v: Vec<u32> = EDITOR_REGIONS
        .iter()
        .flat_map(|&(a, b)| (a / BLOCK * BLOCK..b).step_by(BLOCK))
        .map(|a| a as u32)
        .collect();
    v.dedup();
    v
}

/// SUMS of `addrs` (block offsets, each once), 16 at a time over runs of consecutive blocks: each block's CRC-32 (a
/// blank block's is [`dm32_proto::lz4::BLANK_CRC`]) and whether it is blank.
pub fn sums(
    link: &mut FastLink<'_>,
    addrs: &[u32],
) -> Result<BTreeMap<u32, (u32, bool)>, (u32, FastError)> {
    let mut out = BTreeMap::new();
    let mut i = 0;
    while i < addrs.len() {
        let start = addrs[i];
        let mut n = 1;
        while i + n < addrs.len()
            && n < usize::from(SUMS_MAX)
            && addrs[i + n] == start + (n * BLOCK) as u32
        {
            n += 1;
        }
        let s = fast_sums(link, start, n as u8).map_err(|e| (start, e))?;
        if s.crcs.len() != n {
            return Err((
                start,
                FastError::Malformed {
                    op: dm32_proto::fast::Op::Sums,
                    what: "a count of CRCs other than asked",
                },
            ));
        }
        for (k, crc) in s.crcs.into_iter().enumerate() {
            let blank = s.blank_mask & (1 << k) != 0;
            let a = start + (k * BLOCK) as u32;
            if blank && crc != BLANK_CRC {
                return Err((
                    a,
                    FastError::Malformed {
                        op: dm32_proto::fast::Op::Sums,
                        what: "a block marked blank whose CRC-32 is not the blank block's",
                    },
                ));
            }
            out.insert(a, (crc, blank));
        }
        i += n;
    }
    Ok(out)
}

/// Whole blocks by image offset.
pub type Blocks = BTreeMap<u32, [u8; BLOCK]>;

/// How a read went, for the timing line.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ReadStats {
    pub blocks: usize,
    pub blank: usize,
    /// Blocks known by their CRC (no READ).
    pub known: usize,
    pub read: usize,
    pub secs: f64,
}

/// Every block of `addrs`: SUMS, then READ for each block neither blank nor `known(addr, crc)` (bytes the caller holds
/// whose CRC-32 is that one; the CRC must be checked by the caller). `progress(done, total)` after each READ.
pub fn read_blocks(
    link: &mut FastLink<'_>,
    addrs: &[u32],
    known: &dyn Fn(u32, u32) -> Option<[u8; BLOCK]>,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<(Blocks, ReadStats), (u32, FastError)> {
    read_blocks_until(link, addrs, known, &mut |done, total| {
        progress(done, total);
        false
    })
    .map(|r| r.expect("never stopped"))
}

/// [`read_blocks`], with `progress` answering after each READ whether to stop there: `Ok(None)` when it did (the same
/// requests sent up to that point).
pub fn read_blocks_until(
    link: &mut FastLink<'_>,
    addrs: &[u32],
    known: &dyn Fn(u32, u32) -> Option<[u8; BLOCK]>,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<Option<(Blocks, ReadStats)>, (u32, FastError)> {
    let started = Instant::now();
    let s = sums(link, addrs)?;
    let mut st = ReadStats {
        blocks: addrs.len(),
        ..ReadStats::default()
    };
    let mut out = BTreeMap::new();
    let to_read = s
        .iter()
        .filter(|&(&a, &(crc, blank))| !blank && known(a, crc).is_none())
        .count();
    for (&a, &(crc, blank)) in &s {
        if blank {
            st.blank += 1;
            out.insert(a, [0xFF; BLOCK]);
        } else if let Some(b) = known(a, crc) {
            st.known += 1;
            out.insert(a, b);
        } else {
            out.insert(a, fast_read_block(link, a).map_err(|e| (a, e))?);
            st.read += 1;
            if progress(st.read, to_read) {
                return Ok(None);
            }
        }
    }
    st.secs = started.elapsed().as_secs_f64();
    Ok(Some((out, st)))
}

/// The editor regions over the fast protocol: the image as the X path's `read_regions` gives it (the regions' bytes,
/// `FF` elsewhere) and every block read whole (the radio's own bytes outside the regions included, which a whole-block
/// write must send back unchanged). Progress on `err`.
pub(crate) fn read_editor(
    t: &mut dyn Transport,
    err: &mut dyn Write,
) -> Result<(Vec<u8>, Blocks), crate::codeplug_cmd::ReadFail> {
    let addrs = editor_blocks();
    let mut link = FastLink::new(t, REPLY_TIMEOUT);
    let started = Instant::now();
    let (blocks, st) = read_blocks(&mut link, &addrs, &|_, _| None, &mut |done, total| {
        if done % 8 == 0 || done == total {
            let el = started.elapsed().as_secs_f64();
            let _ = writeln!(
                err,
                "read (fast): {done}/{total} blocks, {:.1} s, about {:.1} s left",
                el,
                el * (total - done) as f64 / done as f64
            );
        }
    })
    .map_err(|(a, e)| crate::codeplug_cmd::ReadFail {
        at: DM32_FLASH_BASE + a,
        what: e.to_string(),
    })?;
    let mut image = vec![0xFF; CODEPLUG_SPAN];
    for &(a, b) in &EDITOR_REGIONS {
        for x in a..b {
            let blk = (x / BLOCK * BLOCK) as u32;
            image[x] = blocks[&blk][x % BLOCK];
        }
    }
    let _ = writeln!(
        err,
        "read (fast): {} blocks ({} blank, {} read), {} bytes, {:.1} s",
        st.blocks,
        st.blank,
        st.read,
        st.blocks * BLOCK,
        st.secs
    );
    Ok((image, blocks))
}

// --- time estimates (stage 5d), from the real radio: firmware 144fc773, the stage5c real-radio run ---

/// Bytes a second on the radio's link: 115200 baud, 8N1.
pub const WIRE_BYTES_PER_SEC: f64 = 11_520.0;
/// SUMS, a 4 KB block, blank or not. F2: 1,153 pages in 12.7 s (the requests' wire time inside the figure).
pub const SUMS_BLOCK_SECS: f64 = 0.011;
/// READ of a block not blank, beyond its SUMS. F1: 34 blocks (19 blank, 15 read) in 0.8 s, so the 15 READs took the
/// 0.43 s the SUMS (34 x 11 ms) left. Codeplug blocks are sparse and compress well; a dense block streams longer.
pub const READ_BLOCK_SECS: f64 = 0.028;
/// One short request and its answer (BEGIN, COMMIT, and a DATA window's turnaround): the USB serial adapter's latency
/// and the frames. Not measured apart: the share F3's 0.4 s leaves after the flash, the wire and the SUMS.
pub const REQUEST_SECS: f64 = 0.01;
/// A block's fixed cost: BLOCK and END (two requests) and the radio's write of it through its sector journal (about
/// 280 ms: three journaled sector writes; the sim models the same, dm32-sim fast.rs `FLASH_BLOCK_US`).
pub const BLOCK_SECS: f64 = 0.3;
/// A DATA frame's bytes beside its stream bytes: the frame (8), op and offset (3) out, the 11-byte answer back.
const DATA_FRAME_BYTES: usize = 22;

/// The time a fast read takes: SUMS of `blocks`, then READ of `read` of them.
pub fn read_secs(blocks: usize, read: usize) -> f64 {
    blocks as f64 * SUMS_BLOCK_SECS + read as f64 * READ_BLOCK_SECS
}

/// The time one block's write takes, from its stream length (0: a blank block, BLOCK and END only): its DATA frames
/// on the wire, a turnaround a window of them (the guard sends [`dm32_proto::fast::WINDOW`] at once), the block's
/// fixed cost, and its share of the verify (one SUMS block). The compressed size drives it: real names compress less
/// than synthetic text, and a flat rate a block was about twice too quick for them (the stage 5c review).
pub fn block_secs(stream: usize) -> f64 {
    let frames = stream.div_ceil(dm32_proto::fast::DATA_MAX);
    (stream + frames * DATA_FRAME_BYTES) as f64 / WIRE_BYTES_PER_SEC
        + frames.div_ceil(dm32_proto::fast::WINDOW) as f64 * REQUEST_SECS
        + BLOCK_SECS
        + SUMS_BLOCK_SECS
}

/// The time a fast write takes: `sessions` (BEGIN and COMMIT each) and a block for each stream length in `streams`
/// ([`block_secs`]). F3: one block of 440 stream bytes, 0.4 s.
pub fn write_secs(sessions: usize, streams: &[usize]) -> f64 {
    sessions as f64 * 2.0 * REQUEST_SECS + streams.iter().map(|&s| block_secs(s)).sum::<f64>()
}

/// The stream length a block is sent with: the guard's first encoding (ours; another only when ours can't be framed,
/// about 1 in 5,500), 0 for a blank block.
pub fn stream_len(block: &[u8; BLOCK]) -> usize {
    if block.iter().all(|&b| b == 0xFF) {
        0
    } else {
        dm32_proto::lz4::lz4_encode_block(block).len()
    }
}

/// `m:ss`.
pub fn mmss(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Progress of a fast write: a line per block with the time left, and the totals for the timing line.
pub struct Clock {
    started: Instant,
    pub done: usize,
    pub total: usize,
    pub bytes: usize,
}

impl Clock {
    pub fn new(total: usize) -> Self {
        Self {
            started: Instant::now(),
            done: 0,
            total,
            bytes: 0,
        }
    }

    /// One block written: `what` names it.
    pub fn line(&mut self, what: &str, stream: usize, err: &mut dyn Write) {
        self.done += 1;
        self.bytes += stream;
        let el = self.secs();
        let left = el * (self.total - self.done) as f64 / self.done as f64;
        let _ = writeln!(
            err,
            "write (fast): {what} ({}/{}), {} elapsed, about {} left",
            self.done,
            self.total,
            mmss(el),
            mmss(left)
        );
    }

    pub fn secs(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// The timing line: what the real-radio rungs compare.
    pub fn timing(&self) -> String {
        format!(
            "timing (fast): {} stream bytes, {} blocks, {:.1} s",
            self.bytes,
            self.done,
            self.secs()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(eeprom: u32, end: u32) -> FastInfo {
        FastInfo {
            version: 1,
            staging: false,
            writable: true,
            block: 4096,
            sums_max: 16,
            data_max: 61,
            read_max: 1000,
            ee_size: 0x10000,
            flash_start: 0x20000,
            end,
            openfw_eeprom: eeprom,
            stage_max: 0,
        }
    }

    #[test]
    fn openfw_end_must_be_the_one_read_before() {
        assert!(same_end(&info(0x70_0000, 0x80_0000), 0xF0_0000).is_ok());
        let e = same_end(&info(0x70_0000, 0x7F_F000), 0xF0_0000).unwrap_err();
        assert!(e.contains("0xEFF000") && e.contains("0xF00000"), "{e}");
    }

    /// A transport answering one SUMS: block 0x3000 marked blank with `crc`.
    struct OneSums(Vec<u8>);

    impl Transport for OneSums {
        fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
            let seq = b[3];
            let crc: u32 = 0x1234_5678;
            let mut p = vec![0u8];
            p.extend(0x3000u32.to_le_bytes());
            p.extend([1, 1, 0]);
            p.extend(crc.to_le_bytes());
            let mut f = vec![0xA5, 0x5A, 0x9C, seq];
            f.extend((p.len() as u16).to_le_bytes());
            f.extend(&p);
            let c = dm32_proto::crc::crc16_ccitt_false(&f[2..]);
            f.extend(c.to_le_bytes());
            self.0.extend(f);
            Ok(())
        }
        fn read(&mut self, buf: &mut [u8], _: std::time::Duration) -> std::io::Result<usize> {
            let n = buf.len().min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0.drain(..n);
            Ok(n)
        }
    }

    /// SUMS answering a block blank with a CRC other than the blank block's is refused, not taken as blank.
    #[test]
    fn a_blank_bit_must_come_with_the_blank_crc() {
        let mut t = OneSums(Vec::new());
        let r = sums(&mut FastLink::new(&mut t, REPLY_TIMEOUT), &[0x3000]);
        assert!(matches!(r, Err((0x3000, FastError::Malformed { .. }))));
    }
}
