//! The fast codeplug protocol on the firmware profile: the sim's port of cps_fast.c (direct mode; the DM-32 has no
//! staging area), through the debug link's CODEPLUG command (0x1C). Line numbers are cps_fast.c's unless another file
//! is named; the protocol is the firmware's docs/spec/cps-fast.md.

use std::time::Duration;

use dm32_codeplug::iddb::{self, Record};
use dm32_proto::cps::{close_c5, x_commit, x_merge, x_prepare};
use dm32_proto::debuglink::{Decoder, encode};
use dm32_proto::fast::{FastError, FastWriteGuard, Purpose, Reason, fast_sums, plan_chunks};
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::lz4::{
    BLANK_CRC, BLOCK, crc32, lz4_decode_block, lz4_encode_block, lz4_encode_radio,
};
use dm32_proto::testutil::TestGates;
use dm32_proto::transport::Transport;
use dm32_sim::vfo::VfoSettings;
use dm32_sim::{Faults, JournalStep, PowerCut, SimConfig, SimHandle, SimRadio};

const BASE: u32 = 0x70_0000;
const OK: u8 = 0;
const BAD_ARG: u8 = 2;
const BUSY: u8 = 3;
const REFUSED: u8 = 7;
// cps_fast.h :59-68
const R_RANGE: u8 = 1;
const R_STORAGE: u8 = 2;
const R_NO_STAGING: u8 = 3;
const R_STATE: u8 = 6;
const R_CRC: u8 = 7;
const R_STREAM: u8 = 8;
// ops (cps_fast.h :29-38)
const INFO: u8 = 0;
const SUMS: u8 = 1;
const READ: u8 = 2;
const BEGIN: u8 = 3;
const BLOCKOP: u8 = 4;
const DATA: u8 = 5;
const END: u8 = 6;
const COMMIT: u8 = 7;
const STATUS: u8 = 8;
const ABORT: u8 = 9;

fn fw() -> (SimRadio, SimHandle) {
    let r = SimRadio::new(SimConfig::firmware_dm32());
    let h = r.handle();
    (r, h)
}

fn drain(r: &mut impl Transport) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = r.read(&mut buf, Duration::ZERO).unwrap();
        if n == 0 {
            return out;
        }
        out.extend_from_slice(&buf[..n]);
    }
}

fn ask(r: &mut impl Transport, req: &[u8]) -> Vec<u8> {
    r.write_all(req).unwrap();
    drain(r)
}

/// Every reply frame in `bytes`: (cmd, seq, payload).
fn frames(bytes: &[u8]) -> Vec<(u8, u8, Vec<u8>)> {
    let mut d = Decoder::new();
    d.feed(bytes);
    let mut v = Vec::new();
    while let Some(f) = d.next_frame() {
        let f = f.expect("a valid frame");
        v.push((f.cmd, f.seq, f.payload));
    }
    v
}

/// One CODEPLUG request: the reply payload (status first). `None`: no answer.
fn cp_maybe(r: &mut SimRadio, payload: &[u8]) -> Option<Vec<u8>> {
    let reply = ask(r, &encode(0x1C, 9, payload).unwrap());
    let mut f = frames(&reply);
    assert!(f.len() <= 1);
    f.pop().map(|(cmd, seq, p)| {
        assert_eq!((cmd, seq), (0x9C, 9));
        p
    })
}

fn cp(r: &mut SimRadio, payload: &[u8]) -> Vec<u8> {
    cp_maybe(r, payload).expect("an answer")
}

fn sums_req(addr: u32, n: u8) -> Vec<u8> {
    let mut p = vec![SUMS];
    p.extend_from_slice(&addr.to_le_bytes());
    p.push(n);
    p
}

fn read_req(addr: u32, off: u16) -> Vec<u8> {
    let mut p = vec![READ];
    p.extend_from_slice(&addr.to_le_bytes());
    p.extend_from_slice(&off.to_le_bytes());
    p
}

fn block_req(addr: u32, format: u8, len: u16, crc: u32) -> Vec<u8> {
    let mut p = vec![BLOCKOP];
    p.extend_from_slice(&addr.to_le_bytes());
    p.push(format);
    p.extend_from_slice(&len.to_le_bytes());
    p.extend_from_slice(&crc.to_le_bytes());
    p
}

fn data_req(off: u16, bytes: &[u8]) -> Vec<u8> {
    let mut p = vec![DATA];
    p.extend_from_slice(&off.to_le_bytes());
    p.extend_from_slice(bytes);
    p
}

fn le16(p: &[u8]) -> u16 {
    u16::from_le_bytes([p[0], p[1]])
}

fn le32(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

/// STATUS: (state, mode, blocks, copied, reason).
fn status(r: &mut SimRadio) -> (u8, u8, u16, u16, u8) {
    let p = cp(r, &[STATUS]);
    assert_eq!((p[0], p.len()), (OK, 8));
    (p[1], p[2], le16(&p[3..]), le16(&p[5..]), p[7])
}

/// The image block at `img` as stored (no VFO overlay).
fn stored(h: &SimHandle, img: u32) -> Vec<u8> {
    let a = (BASE + img) as usize;
    h.flash()[a..a + BLOCK].to_vec()
}

/// A block of records, compressible (as codeplug blocks are).
fn records(seed: u8) -> [u8; BLOCK] {
    let mut b = [0xFFu8; BLOCK];
    for (i, x) in b.iter_mut().enumerate().take(3000) {
        let rec = i / 56;
        *x = match i % 56 {
            0..=15 => b'A' + ((rec as u8).wrapping_add(seed) % 26),
            16..=19 => (rec as u8) ^ seed,
            _ => 0,
        };
    }
    b
}

/// BLOCK, every DATA one at a time (each answered with the count so far), END; the END reply.
fn send_block(r: &mut SimRadio, addr: u32, block: &[u8; BLOCK]) -> Vec<u8> {
    let s = lz4_encode_block(block);
    assert_eq!(
        cp(r, &block_req(addr, 1, s.len() as u16, crc32(block))),
        [OK]
    );
    for (i, c) in s.chunks(61).enumerate() {
        let off = 61 * i;
        let got = cp(r, &data_req(off as u16, c));
        assert_eq!(got[0], OK);
        assert_eq!(usize::from(le16(&got[1..])), off + c.len());
    }
    cp(r, &[END])
}

/// READ every window of a block: (format, CRC-32, the whole stream).
fn read_block(r: &mut SimRadio, addr: u32) -> (u8, u32, Vec<u8>) {
    let mut stream = Vec::new();
    loop {
        let p = cp(r, &read_req(addr, stream.len() as u16));
        assert_eq!(p[0], OK, "READ {addr:#x}");
        assert_eq!(le32(&p[1..]), addr);
        let (format, total, crc, off) = (
            p[5],
            usize::from(le16(&p[6..])),
            le32(&p[8..]),
            le16(&p[12..]),
        );
        assert_eq!((usize::from(off), p[14]), (stream.len(), 0));
        let w = &p[15..];
        assert!(w.len() <= 1000);
        stream.extend_from_slice(w);
        if stream.len() == total {
            return (format, crc, stream);
        }
        assert_eq!(w.len(), 1000, "a short window before the end");
    }
}

// --- INFO, SUMS, READ (:303-393) ---

#[test]
fn sums_against_a_known_image() {
    let (mut r, h) = fw();
    let img = h.image();
    // 16 blocks of the EEPROM image (the synthetic image: none blank)
    let p = cp(&mut r, &sums_req(0, 16));
    assert_eq!(p.len(), 8 + 4 * 16);
    assert_eq!((p[0], le32(&p[1..]), p[5], le16(&p[6..])), (OK, 0, 16, 0));
    for i in 0..16 {
        let want = crc32(&img[i * BLOCK..(i + 1) * BLOCK]);
        assert_eq!(le32(&p[8 + 4 * i..]), want, "block {i}");
    }
    // the flash image's first blocks are erased: the blank mask, and the blank CRC
    let p = cp(&mut r, &sums_req(0x2_0000, 3));
    assert_eq!((p[0], p[5], le16(&p[6..])), (OK, 3, 0b111));
    for i in 0..3 {
        assert_eq!(le32(&p[8 + 4 * i..]), BLANK_CRC);
    }
    // a block of records there: its CRC, bit 1 clear
    let b = records(3);
    h.poke(BASE + 0x2_1000, &b);
    let p = cp(&mut r, &sums_req(0x2_0000, 3));
    assert_eq!(le16(&p[6..]), 0b101);
    assert_eq!(le32(&p[12..]), crc32(&b));
    // the client agrees
    let s = fast_sums(
        &mut dm32_proto::fast::FastLink::new(&mut r, Duration::from_secs(1)),
        0x2_0000,
        3,
    )
    .unwrap();
    assert_eq!(s.crcs[1], crc32(&b));
    // count 0 or 17, or a short request: bad argument (:324-326)
    assert_eq!(cp(&mut r, &sums_req(0, 0)), [BAD_ARG]);
    assert_eq!(cp(&mut r, &sums_req(0, 17)), [BAD_ARG]);
    assert_eq!(cp(&mut r, &[SUMS, 0, 0, 0, 0]), [BAD_ARG]);
    // a request reaching past the EEPROM image: refused RANGE whole (:328-332)
    assert_eq!(cp(&mut r, &sums_req(0xF000, 2)), [REFUSED, R_RANGE]);
    assert_eq!(h.fast_stats().refused, 1);
}

#[test]
fn read_sends_the_radios_own_stream_in_windows() {
    let (mut r, h) = fw();
    let img = h.image();
    // a random block: an incompressible stream of more than four windows
    let (format, crc, stream) = read_block(&mut r, 0x3000);
    let block = &img[0x3000..0x4000];
    assert_eq!((format, crc), (1, crc32(block)));
    assert_eq!(stream, lz4_encode_radio(block));
    assert!(stream.len() > 4000);
    assert_eq!(&lz4_decode_block(&stream).unwrap()[..], block);
    // a block of records: one window
    let b = records(7);
    h.poke(BASE + 0x2_3000, &b);
    let (format, crc, stream) = read_block(&mut r, 0x2_3000);
    assert_eq!((format, crc), (1, crc32(&b)));
    assert_eq!(stream, lz4_encode_radio(&b));
    assert!(stream.len() < 1000);
    // a blank block: format 2, length 0, the blank CRC, no stream (:369-373, :384)
    let p = cp(&mut r, &read_req(0x2_0000, 0));
    assert_eq!(p.len(), 15);
    assert_eq!(
        (p[0], p[5], le16(&p[6..]), le32(&p[8..])),
        (OK, 2, 0, BLANK_CRC)
    );
    // an offset past the stream: bad argument (:378-380); at its end: an empty window
    let total = lz4_encode_radio(&b).len() as u16;
    assert_eq!(cp(&mut r, &read_req(0x2_3000, total + 1)), [BAD_ARG]);
    assert_eq!(cp(&mut r, &read_req(0x2_3000, total)).len(), 15);
    assert_eq!(cp(&mut r, &read_req(0x2_0000, 1)), [BAD_ARG]);
    // a short request (:353-355)
    assert_eq!(cp(&mut r, &[READ, 0, 0x30, 0, 0, 0]), [BAD_ARG]);
    // blocks read whole: the random one, the records, the blank (twice: offset 0 and the empty window at the end)
    assert_eq!(h.fast_stats().blocks_read, 4);
}

/// The image is the one the CPS shows: the live VFO in VFO A (cps-fast.md 2; :177, :366).
#[test]
fn sums_and_read_show_the_live_vfo() {
    let c = SimConfig::firmware_dm32().with_vfo(VfoSettings::example());
    let live = c.vfo_record().expect("a VFO is set");
    let mut r = SimRadio::new(c);
    let h = r.handle();
    let mut shown = stored(&h, 0x7000);
    assert_ne!(&shown[0x590..0x590 + 56], &live[..]);
    shown[0x590..0x590 + 56].copy_from_slice(&live);
    let p = cp(&mut r, &sums_req(0x7000, 1));
    assert_eq!(le32(&p[8..]), crc32(&shown));
    let (_, crc, stream) = read_block(&mut r, 0x7000);
    assert_eq!(crc, crc32(&shown));
    assert_eq!(&lz4_decode_block(&stream).unwrap()[..], &shown[..]);
}

// --- refusals: the image and the radio's own areas (:143-165) ---

#[test]
fn range_refusals_for_every_protected_area() {
    let (mut r, _) = fw();
    // outside the images, misaligned, past the flash image's end (0xF00000 - 0x700000)
    for addr in [
        0x1_0000u32,
        0x1_F000,
        0x80_0000,
        0xFFFF_F000,
        0x3001,
        0x2_0800,
    ] {
        assert_eq!(
            cp(&mut r, &sums_req(addr, 1)),
            [REFUSED, R_RANGE],
            "SUMS {addr:#x}"
        );
        assert_eq!(
            cp(&mut r, &read_req(addr, 0)),
            [REFUSED, R_RANGE],
            "READ {addr:#x}"
        );
    }
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(
        cp(&mut r, &block_req(0x1_0000, 2, 0, BLANK_CRC)),
        [REFUSED, R_RANGE]
    );
    assert_eq!(status(&mut r).4, R_RANGE);
    assert_eq!(cp(&mut r, &[ABORT]), [OK]);

    // each of the radio's own areas, moved over a block of the image (the DM-32's own map keeps them all outside it)
    type Move = fn(&mut dm32_sim::FlashMap);
    let moves: [(&str, Move); 5] = [
        ("settings", |m| {
            (m.settings_addr, m.settings_size) = (0x73_0000, 0x1000)
        }),
        ("journal", |m| m.journal_addr = 0x73_0000),
        ("native", |m| {
            (m.native_addr, m.native_size) = (0x73_0000, 0x1000)
        }),
        ("staging", |m| {
            (m.staging_addr, m.staging_size) = (0x73_0000, 0x1000)
        }),
        ("calibration", |m| {
            (m.calibration_addr, m.calibration_size) = (0x73_0000, 0x1000)
        }),
    ];
    for (what, mv) in moves {
        let mut c = SimConfig::firmware_dm32();
        mv(c.flash_map.as_mut().unwrap());
        let mut r = SimRadio::new(c);
        // image 0x30000 is physical 0x730000
        assert_eq!(
            cp(&mut r, &sums_req(0x3_0000, 1)),
            [REFUSED, R_RANGE],
            "{what}"
        );
        assert_eq!(
            cp(&mut r, &sums_req(0x2_F000, 2)),
            [REFUSED, R_RANGE],
            "{what}"
        );
        assert_eq!(
            cp(&mut r, &read_req(0x3_0000, 0)),
            [REFUSED, R_RANGE],
            "{what}"
        );
        // the journal's two sectors reach 0x731FFF
        assert_eq!(cp(&mut r, &sums_req(0x3_2000, 1))[0], OK, "{what}");
        assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
        assert_eq!(
            cp(&mut r, &block_req(0x3_0000, 2, 0, BLANK_CRC)),
            [REFUSED, R_RANGE],
            "{what}"
        );
        assert_eq!(
            cp(&mut r, &block_req(0x3_2000, 2, 0, BLANK_CRC)),
            [OK],
            "{what}"
        );
    }

    // the fault: a block refused as if the map protected it
    let (mut r, h) = fw();
    h.set_faults(Faults {
        fast_refuse_blocks: vec![0x4000],
        ..Faults::default()
    });
    assert_eq!(cp(&mut r, &sums_req(0x3000, 2)), [REFUSED, R_RANGE]);
    assert_eq!(cp(&mut r, &read_req(0x4000, 0)), [REFUSED, R_RANGE]);
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(
        cp(&mut r, &block_req(0x4000, 2, 0, BLANK_CRC)),
        [REFUSED, R_RANGE]
    );
    assert_eq!(cp(&mut r, &block_req(0x5000, 2, 0, BLANK_CRC)), [OK]);
}

// --- a write session (:395-601) ---

#[test]
fn a_full_write_of_a_block_set_round_trips() {
    let (mut r, h) = fw();
    let before = h.flash();
    let reloads = h.reloads();
    let set: Vec<(u32, [u8; BLOCK])> = vec![
        (0x3000, records(1)),
        (0x4000, records(2)),
        (0x2_0000, records(3)),
        (0x7F_F000, records(4)),
    ];
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(status(&mut r), (1, 0, 0, 0, 0));
    for (a, b) in &set {
        assert_eq!(send_block(&mut r, *a, b), [OK], "{a:#x}");
    }
    // a blank block: no stream (:476-478)
    assert_eq!(cp(&mut r, &block_req(0x5000, 2, 0, BLANK_CRC)), [OK]);
    assert_eq!(status(&mut r).0, 2);
    assert_eq!(cp(&mut r, &[END]), [OK]);
    assert_eq!(status(&mut r), (1, 0, 5, 0, 0));
    // the codeplug is re-read at COMMIT, not before (:572-574, :287-290)
    assert_eq!(h.reloads(), reloads);
    assert_eq!(cp(&mut r, &[COMMIT]), [OK]);
    assert_eq!(h.reloads(), reloads + 1);
    assert_eq!(status(&mut r), (4, 0, 5, 0, 0));
    // the flash: the five blocks new, nothing else changed but the journal
    let after = h.flash();
    for (a, b) in &set {
        assert_eq!(&stored(&h, *a)[..], &b[..], "{a:#x}");
    }
    assert!(stored(&h, 0x5000).iter().all(|&x| x == 0xFF));
    for (i, (x, y)) in before.iter().zip(&after).enumerate() {
        let p = i as u32;
        let written = set
            .iter()
            .any(|(a, _)| (BASE + a..BASE + a + 4096).contains(&p))
            || (BASE + 0x5000..BASE + 0x6000).contains(&p)
            || (0x71_9000..0x71_B000).contains(&p);
        if !written {
            assert_eq!(x, y, "byte {p:#x} changed");
        }
    }
    // through the journal, one sector rewrite each; SUMS see them
    assert_eq!(h.storage_stats().sector_writes, 5);
    let p = cp(&mut r, &sums_req(0x3000, 3));
    assert_eq!(le32(&p[8..]), crc32(&set[0].1));
    assert_eq!(le32(&p[12..]), crc32(&set[1].1));
    assert_eq!(le16(&p[6..]), 0b100);
    let f = h.fast_stats();
    assert_eq!((f.blocks_written, f.commits, f.refused), (5, 1, 0));
    // the same bytes again: the journal skips them (cps-fast.md 3.4), the session still ends with a re-read
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(send_block(&mut r, 0x3000, &set[0].1), [OK]);
    assert_eq!(cp(&mut r, &[COMMIT]), [OK]);
    assert_eq!(h.storage_stats().sector_skips, 1);
    assert_eq!(h.storage_stats().sector_writes, 5);
    assert_eq!(h.reloads(), reloads + 2);
    // a session with nothing written ends without a re-read
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(cp(&mut r, &[COMMIT]), [OK]);
    assert_eq!(h.reloads(), reloads + 2);
}

#[test]
fn session_state_refusals() {
    let (mut r, h) = fw();
    let b = records(5);
    let s = lz4_encode_block(&b);
    // outside a session: BLOCK, DATA, END, COMMIT refused STATE (:453-455, :490-492, :533-535, :569-571)
    assert_eq!(
        cp(&mut r, &block_req(0x3000, 1, s.len() as u16, crc32(&b))),
        [REFUSED, R_STATE]
    );
    assert_eq!(cp(&mut r, &data_req(0, &s[..61])), [REFUSED, R_STATE]);
    assert_eq!(cp(&mut r, &[END]), [REFUSED, R_STATE]);
    assert_eq!(cp(&mut r, &[COMMIT]), [REFUSED, R_STATE]);
    // ABORT outside a session: OK, nothing happens (:648-655)
    assert_eq!(cp(&mut r, &[ABORT]), [OK]);
    // BEGIN: staged has no staging area here (:410-414); a bad mode or length is a bad argument
    assert_eq!(cp(&mut r, &[BEGIN, 1]), [REFUSED, R_NO_STAGING]);
    assert_eq!(cp(&mut r, &[BEGIN, 2]), [BAD_ARG]);
    assert_eq!(cp(&mut r, &[BEGIN]), [BAD_ARG]);
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    // the refusal reason since BEGIN is cleared (:437)
    assert_eq!(status(&mut r).4, 0);
    // BEGIN in a session (:403-405); END without BLOCK
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [REFUSED, R_STATE]);
    assert_eq!(cp(&mut r, &[END]), [REFUSED, R_STATE]);
    // BLOCK's arguments (:445-452): length 0 or past LZ4_MAX for LZ4, a blank with a length, another format
    for bad in [
        block_req(0x3000, 1, 0, 0),
        block_req(0x3000, 1, 4096 + 16 + 16 + 1, 0),
        block_req(0x3000, 2, 1, 0),
        block_req(0x3000, 0, 4096, 0),
        block_req(0x3000, 1, 100, 0)[..11].to_vec(),
    ] {
        assert_eq!(cp(&mut r, &bad), [BAD_ARG], "{bad:02X?}");
    }
    // COMMIT with a block open (:569-571)
    assert_eq!(
        cp(&mut r, &block_req(0x3000, 1, s.len() as u16, crc32(&b))),
        [OK]
    );
    assert_eq!(cp(&mut r, &[COMMIT]), [REFUSED, R_STATE]);
    // DATA's arguments (:487-489): no stream bytes (more than 61 cannot be framed: a request holds 64 bytes)
    assert_eq!(cp(&mut r, &[DATA, 0, 0]), [BAD_ARG]);
    // END before the stream is whole: STREAM, the block dropped (:536-539)
    assert_eq!(cp(&mut r, &data_req(0, &s[..61])), [OK, 61, 0]);
    assert_eq!(cp(&mut r, &[END]), [REFUSED, R_STREAM]);
    assert_eq!(status(&mut r).0, 1);
    assert_eq!(cp(&mut r, &data_req(61, &s[61..122])), [REFUSED, R_STATE]);
    // a whole stream with the wrong CRC-32: CRC (:540-543), nothing written
    let mut bad = vec![BLOCKOP];
    bad.extend_from_slice(&0x3000u32.to_le_bytes());
    bad.push(1);
    bad.extend_from_slice(&(s.len() as u16).to_le_bytes());
    bad.extend_from_slice(&(crc32(&b) ^ 1).to_le_bytes());
    assert_eq!(cp(&mut r, &bad), [OK]);
    for (i, c) in s.chunks(61).enumerate() {
        assert_eq!(cp(&mut r, &data_req((61 * i) as u16, c))[0], OK);
    }
    assert_eq!(cp(&mut r, &[END]), [REFUSED, R_CRC]);
    assert_ne!(&stored(&h, 0x3000)[..], &b[..]);
    // a corrupt stream: STREAM at the DATA that breaks it, and the block dropped (:499-502)
    assert_eq!(cp(&mut r, &block_req(0x3000, 1, 10, 0)), [OK]);
    // token: 0 literals, a match; offset 0
    assert_eq!(
        cp(&mut r, &data_req(0, &[0x00, 0x00, 0x00])),
        [REFUSED, R_STREAM]
    );
    assert_eq!(status(&mut r).0, 1);
    assert_eq!(cp(&mut r, &data_req(3, &[0])), [REFUSED, R_STATE]);
    // DATA on a blank block: nothing may come (length 0)
    assert_eq!(cp(&mut r, &block_req(0x3000, 2, 0, BLANK_CRC)), [OK]);
    assert_eq!(cp(&mut r, &data_req(0, &[0xFF])), [REFUSED, R_STREAM]);
    assert_eq!(status(&mut r), (2, 0, 0, 0, R_STREAM));
    // a blank block whose CRC is not the blank CRC: CRC at END
    assert_eq!(cp(&mut r, &block_req(0x3000, 2, 0, 0)), [OK]);
    assert_eq!(cp(&mut r, &[END]), [REFUSED, R_CRC]);
    assert_eq!(cp(&mut r, &[ABORT]), [OK]);
    assert_eq!(status(&mut r).0, 0);
    assert_eq!(h.fast_stats().blocks_written, 0);

    // a foreign settings region: BEGIN refused STORAGE (:406-408)
    let mut r = SimRadio::new(SimConfig::firmware_dm32().foreign_region());
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [REFUSED, R_STORAGE]);
}

/// cps-fast.md 3.4: every operation is safe to repeat. DATA repeats are answered, not taken again; a gap is refused
/// with the block left open; BLOCK while a block is open starts it again; END after its answer was lost is refused.
#[test]
fn repeats_gaps_and_restarts() {
    let (mut r, h) = fw();
    let b = records(9);
    let s = lz4_encode_block(&b);
    assert!(s.len() > 200);
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(
        cp(&mut r, &block_req(0x3000, 1, s.len() as u16, crc32(&b))),
        [OK]
    );
    assert_eq!(cp(&mut r, &data_req(0, &s[..61])), [OK, 61, 0]);
    // the same DATA again (its answer lost): answered with the count, not taken (:494-507)
    assert_eq!(cp(&mut r, &data_req(0, &s[..61])), [OK, 61, 0]);
    assert_eq!(cp(&mut r, &data_req(20, &s[20..61])), [OK, 61, 0]);
    // a gap: refused STREAM, the block stays open
    assert_eq!(
        cp(&mut r, &data_req(122, &s[122..183])),
        [REFUSED, R_STREAM]
    );
    assert_eq!(status(&mut r).0, 2);
    // overlapping the end of what came, with new bytes: a gap too (offset must be what came)
    assert_eq!(cp(&mut r, &data_req(30, &s[30..91])), [REFUSED, R_STREAM]);
    assert_eq!(cp(&mut r, &data_req(61, &s[61..122])), [OK, 122, 0]);
    // BLOCK again: the block starts over (:468-481); the buffer is kept, not taken twice
    assert_eq!(
        cp(&mut r, &block_req(0x3000, 1, s.len() as u16, crc32(&b))),
        [OK]
    );
    assert_eq!(cp(&mut r, &data_req(61, &s[61..122])), [REFUSED, R_STREAM]);
    for (i, c) in s.chunks(61).enumerate() {
        assert_eq!(cp(&mut r, &data_req((61 * i) as u16, c))[0], OK);
    }
    // past the stream's declared length: STREAM
    assert_eq!(
        cp(&mut r, &data_req(s.len() as u16, &[0])),
        [REFUSED, R_STREAM]
    );
    assert_eq!(cp(&mut r, &[END]), [OK]);
    // END again (its answer lost): refused STATE; the host sends the block again
    assert_eq!(cp(&mut r, &[END]), [REFUSED, R_STATE]);
    assert_eq!(send_block(&mut r, 0x3000, &b), [OK]);
    assert_eq!(cp(&mut r, &[COMMIT]), [OK]);
    assert_eq!(&stored(&h, 0x3000)[..], &b[..]);
    // a rewrite of the same bytes is skipped by the journal
    assert_eq!(h.storage_stats().sector_writes, 1);
    assert_eq!(h.storage_stats().sector_skips, 1);
    // COMMIT again (its answer lost): STATE; STATUS says done
    assert_eq!(cp(&mut r, &[COMMIT]), [REFUSED, R_STATE]);
    assert_eq!(status(&mut r).0, 4);
}

/// cps-fast.md 3.6: up to 8 DATA in one write, answered in order; a frame lost to an overrun leaves a gap, and the
/// requests after it are refused STREAM.
#[test]
fn pipelined_data_answered_in_order_and_a_dropped_frame_leaves_a_gap() {
    let (mut r, h) = fw();
    // the synthetic image's random bytes: a long stream
    let mut b: [u8; BLOCK] = stored(&h, 0x3000).try_into().unwrap();
    b[0] ^= 1;
    let s = lz4_encode_block(&b);
    let n = s.len().div_ceil(61);
    assert!(n >= 16, "{n} pieces");
    let window = |r: &mut SimRadio, first: usize, k: usize| -> Vec<(u8, Vec<u8>)> {
        let mut bytes = Vec::new();
        for (j, i) in (first..first + k).enumerate() {
            let c = &s[61 * i..(61 * i + 61).min(s.len())];
            bytes.extend(encode(0x1C, 0x40 + j as u8, &data_req((61 * i) as u16, c)).unwrap());
        }
        frames(&ask(r, &bytes))
            .into_iter()
            .map(|(_, seq, p)| (seq, p))
            .collect()
    };
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(
        cp(&mut r, &block_req(0x3000, 1, s.len() as u16, crc32(&b))),
        [OK]
    );
    let got = window(&mut r, 0, 8);
    assert_eq!(got.len(), 8);
    for (j, (seq, p)) in got.iter().enumerate() {
        assert_eq!(*seq, 0x40 + j as u8);
        assert_eq!(
            p[..],
            [OK, (61 * (j + 1)) as u8, ((61 * (j + 1)) >> 8) as u8]
        );
    }
    // the 3rd DATA of the next window lost on the line (the 11th DATA of the sim's life)
    h.set_faults(Faults {
        drop_fast_frame: vec![(DATA, 11)],
        ..Faults::default()
    });
    let got = window(&mut r, 8, 8);
    assert_eq!(got.len(), 7, "one frame never arrived");
    assert_eq!(got[0].1[0], OK);
    assert_eq!(got[1].1[0], OK);
    for (_, p) in &got[2..] {
        assert_eq!(p[..], [REFUSED, R_STREAM]);
    }
    assert_eq!(status(&mut r).0, 2, "the block stays open");
    // the host sends the block again from BLOCK, one DATA at a time
    h.set_faults(Faults::default());
    assert_eq!(send_block(&mut r, 0x3000, &b), [OK]);
    assert_eq!(cp(&mut r, &[COMMIT]), [OK]);
    assert_eq!(&stored(&h, 0x3000)[..], &b[..]);
}

/// The guard (dm32-proto fast.rs) against the sim: a DATA answer lost in a window fails the window, and the block
/// is sent again from BLOCK, one DATA at a time, and converges (cps-fast.md 3.6; plan Review Focus 1).
#[test]
fn window_with_a_lost_answer_resends_the_block() {
    let (r, h) = fw();
    let have: [u8; BLOCK] = stored(&h, 0x3000).try_into().unwrap();
    let mut want = have;
    want[0x100..0x200].fill(0x42);
    let pieces = plan_chunks(&lz4_encode_block(&want)).unwrap().len() as u32;
    assert!(pieces > 16, "{pieces} pieces: several windows");
    // the 3rd DATA's answer is lost: the radio took it
    h.set_faults(Faults {
        lose_fast_answer: vec![(DATA, 3)],
        ..Faults::default()
    });
    let mut g = FastWriteGuard::new_for_test(
        ReadOnlyGuard::new(r),
        TestGates,
        Purpose::Codeplug {
            ranges: vec![(0x3000, 0x1000)],
        },
    )
    .unwrap()
    .with_reply_timeout(Duration::from_millis(300));
    g.preflight(&[(0x3000, &want, Some(&have))]).unwrap();
    assert_eq!(
        g.stream_len(0x3000),
        Some(lz4_encode_block(&want).len()),
        "our encoding"
    );
    g.begin().unwrap();
    g.write_block(0x3000).unwrap();
    g.commit().unwrap();
    assert_eq!(&stored(&h, 0x3000)[..], &want[..]);
    // BLOCK went twice: the window, then the block again
    assert_eq!(h.fast_requests(BLOCKOP), 2);
    // DATA: the first window's 8 (the 3rd's answer lost fails it), then every piece again, one at a time
    assert_eq!(h.fast_requests(DATA), 8 + pieces);
    assert_eq!(h.fast_stats().blocks_written, 1);
    assert_eq!(h.storage_stats().sector_writes, 1);
}

/// The same with a frame dropped inside a window (an overrun gap): the later DATA are refused STREAM, the guard
/// sends the block again.
#[test]
fn window_with_a_dropped_frame_resends_the_block() {
    let (r, h) = fw();
    let have: [u8; BLOCK] = stored(&h, 0x4000).try_into().unwrap();
    let mut want = have;
    want[0x800..0x900].fill(0x17);
    h.set_faults(Faults {
        drop_fast_frame: vec![(DATA, 2)],
        ..Faults::default()
    });
    let mut g = FastWriteGuard::new_for_test(
        ReadOnlyGuard::new(r),
        TestGates,
        Purpose::Codeplug {
            ranges: vec![(0x4000, 0x1000)],
        },
    )
    .unwrap()
    .with_reply_timeout(Duration::from_millis(300));
    g.preflight(&[(0x4000, &want, Some(&have))]).unwrap();
    assert_eq!(
        g.stream_len(0x4000),
        Some(lz4_encode_block(&want).len()),
        "our encoding"
    );
    let pieces = plan_chunks(&lz4_encode_block(&want)).unwrap().len() as u32;
    assert!(pieces > 8, "{pieces} pieces: more than a window");
    g.begin().unwrap();
    g.write_block(0x4000).unwrap();
    g.commit().unwrap();
    assert_eq!(&stored(&h, 0x4000)[..], &want[..]);
    assert_eq!(h.fast_requests(BLOCKOP), 2);
    // DATA: the first window's 8 (the 2nd lost on the line, the 6 after it refused STREAM for the gap), then every
    // piece again, one at a time
    assert_eq!(h.fast_requests(DATA), 8 + pieces);
    assert_eq!(h.fast_stats().refused, 6, "the 6 after the gap");
}

/// A refused block (RANGE) comes back typed from the guard, nothing written.
#[test]
fn a_range_refusal_reaches_the_guard_typed() {
    let (r, h) = fw();
    let have: [u8; BLOCK] = stored(&h, 0x3000).try_into().unwrap();
    let mut want = have;
    want[0] ^= 0;
    want[0x10] ^= 0xFF;
    h.set_faults(Faults {
        fast_refuse_blocks: vec![0x3000],
        ..Faults::default()
    });
    let mut g = FastWriteGuard::new_for_test(
        ReadOnlyGuard::new(r),
        TestGates,
        Purpose::Codeplug {
            ranges: vec![(0x3000, 0x1000)],
        },
    )
    .unwrap()
    .with_reply_timeout(Duration::from_millis(300));
    g.preflight(&[(0x3000, &want, Some(&have))]).unwrap();
    g.begin().unwrap();
    assert!(matches!(
        g.write_block(0x3000),
        Err(FastError::Refused {
            reason: Reason::Range,
            ..
        })
    ));
    g.abort().unwrap();
    assert_eq!(&stored(&h, 0x3000)[..], &have[..]);
}

// --- power cuts: each block is written at END through the journal (cps-fast.md 7.1) ---

#[test]
fn power_cut_at_each_journal_step_of_an_end_leaves_the_block_old_or_new() {
    for step in JournalStep::ALL {
        let (mut r, h) = fw();
        let old = stored(&h, 0x3000);
        let new = records(13);
        h.power_cut_at(Some(PowerCut {
            step,
            nth_sector: 1,
        }));
        assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
        let s = lz4_encode_block(&new);
        assert_eq!(
            cp(&mut r, &block_req(0x3000, 1, s.len() as u16, crc32(&new))),
            [OK]
        );
        for (i, c) in s.chunks(61).enumerate() {
            assert_eq!(cp(&mut r, &data_req((61 * i) as u16, c))[0], OK);
        }
        // the power goes during END: no answer
        assert_eq!(cp_maybe(&mut r, &[END]), None, "{step:?}");
        assert!(!h.powered());
        h.power_cut_at(None);
        h.boot();
        let after = stored(&h, 0x3000);
        // a cut before the journal header is whole leaves the old block; after it the boot finishes the new one
        let want_new = matches!(
            step,
            JournalStep::EraseTarget
                | JournalStep::ProgramTarget
                | JournalStep::CompareTarget
                | JournalStep::ProgramDone
        );
        if want_new {
            assert_eq!(&after[..], &new[..], "{step:?}: new");
        } else {
            assert_eq!(after, old, "{step:?}: old");
        }
        // RAM after the boot: no session, the buffer free
        assert_eq!(status(&mut r), (0, 0, 0, 0, 0), "{step:?}");
        assert_eq!(cp(&mut r, &read_req(0x3000, 0))[0], OK);
        assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    }
}

// --- the codeplug's settings area (image 0xE000) and VFO A ---

/// A valid settings area with no entries (codeplug_kv.c `header` :32-50): magic "RFKV", `version`, header 16,
/// length 0, the CRC-32 of nothing.
fn kv_area(version: u8) -> [u8; BLOCK] {
    let mut b = [0xFFu8; BLOCK];
    b[..4].copy_from_slice(&0x564B_4652u32.to_le_bytes());
    b[4] = version;
    b[5] = 16;
    b[6..8].copy_from_slice(&0u16.to_le_bytes());
    b[8..12].copy_from_slice(&crc32(&[]).to_le_bytes());
    b
}

#[test]
fn the_settings_block_follows_its_transfer_rule() {
    let (mut r, h) = fw();
    let kept = h.kv_kept();
    // the radio's area valid, the one sent erased (a tool without the area): END OK, the radio's kept
    h.poke(BASE + 0xE000, &kv_area(1));
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(cp(&mut r, &block_req(0xE000, 2, 0, BLANK_CRC)), [OK]);
    assert_eq!(cp(&mut r, &[END]), [OK]);
    assert_eq!(&stored(&h, 0xE000)[..], &kv_area(1)[..]);
    assert_eq!(h.kv_kept(), kept + 1);
    // ... or a corrupt one: kept
    let mut junk = records(2);
    junk[..4].copy_from_slice(&0x564B_4652u32.to_le_bytes());
    assert_eq!(send_block(&mut r, 0xE000, &junk), [OK]);
    assert_eq!(&stored(&h, 0xE000)[..], &kv_area(1)[..]);
    assert_eq!(h.kv_kept(), kept + 2);
    // a valid area sent: written
    let mut mine = kv_area(1);
    mine[100] = 0x00; // past the area's data: still valid
    assert_eq!(send_block(&mut r, 0xE000, &mine), [OK]);
    assert_eq!(&stored(&h, 0xE000)[..], &mine[..]);
    // the radio's area of a newer version: kept whatever comes
    h.poke(BASE + 0xE000, &[0xFF; BLOCK]);
    h.poke(BASE + 0xE000, &kv_area(2));
    assert_eq!(send_block(&mut r, 0xE000, &kv_area(1)), [OK]);
    assert_eq!(&stored(&h, 0xE000)[..], &kv_area(2)[..]);
    assert_eq!(cp(&mut r, &[COMMIT]), [OK]);
    // blocks ended, kept or not
    assert_eq!(status(&mut r).2, 4);
}

#[test]
fn a_changed_vfo_a_record_gives_the_vfo_its_settings() {
    let c = SimConfig::firmware_dm32().with_vfo(VfoSettings::example());
    let live = c.vfo_record().unwrap();
    let mut r = SimRadio::new(c);
    let h = r.handle();
    // the block as the radio shows it (the live VFO), written back: no settings write
    let (_, _, s) = read_block(&mut r, 0x7000);
    let shown = lz4_decode_block(&s).unwrap();
    assert_eq!(&shown[0x590..0x590 + 56], &live[..]);
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(send_block(&mut r, 0x7000, &shown), [OK]);
    assert_eq!(h.vfo_settings_writes(), 0);
    // another VFO's record: the VFO takes it (:548), and the image shows the re-encoded record
    let other = VfoSettings {
        rx_hz: 433_500_000,
        ..VfoSettings::example()
    };
    let rec = SimConfig::firmware_dm32()
        .with_vfo(other)
        .vfo_record()
        .unwrap();
    assert_ne!(rec, live);
    let mut b = shown;
    b[0x590..0x590 + 56].copy_from_slice(&rec);
    assert_eq!(send_block(&mut r, 0x7000, &b), [OK]);
    assert_eq!(h.vfo_settings_writes(), 1);
    assert_eq!(cp(&mut r, &[COMMIT]), [OK]);
    let now = h.live_vfo().unwrap();
    assert_eq!(vfo_rx(&now), 433_500_000);
    let p = cp(&mut r, &sums_req(0x7000, 1));
    let (_, crc, _) = read_block(&mut r, 0x7000);
    assert_eq!(le32(&p[8..]), crc);
}

fn vfo_rx(rec: &[u8]) -> u32 {
    dm32_sim::vfo::freq(&rec[0x10..0x14]).unwrap()
}

// --- the 10 s session time-out (:661-666) ---

#[test]
fn a_session_times_out_as_an_abort() {
    let (mut r, h) = fw();
    let b = records(21);
    let s = lz4_encode_block(&b);
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    // any request keeps it alive, a read included (:624-626)
    h.advance(9_000);
    assert_eq!(cp(&mut r, &[INFO])[0], OK);
    h.advance(9_000);
    assert_eq!(status(&mut r).0, 1);
    assert_eq!(send_block(&mut r, 0x3000, &b), [OK]);
    assert_eq!(
        cp(&mut r, &block_req(0x4000, 1, s.len() as u16, crc32(&b))),
        [OK]
    );
    assert_eq!(cp(&mut r, &data_req(0, &s[..61]))[0], OK);
    // the block holds the storage buffer: a CPS X 1 is refused
    assert_eq!(ask(&mut r, &x_prepare((BASE + 0x5000) / 4096)), [0x2D]);
    let reloads = h.reloads();
    h.advance(10_001);
    // ended as an ABORT: the block dropped, the buffer let go, the written block's codeplug re-read
    assert_eq!(status(&mut r), (0, 0, 1, 0, 0));
    assert_eq!(h.reloads(), reloads + 1);
    assert_eq!(cp(&mut r, &data_req(61, &s[61..122])), [REFUSED, R_STATE]);
    assert_eq!(cp(&mut r, &[COMMIT]), [REFUSED, R_STATE]);
    assert_eq!(&stored(&h, 0x3000)[..], &b[..]);
    assert_ne!(&stored(&h, 0x4000)[..], &b[..]);
    assert_eq!(
        ask(&mut r, &x_prepare((BASE + 0x5000) / 4096)),
        [0x58, 0x01]
    );
    assert_eq!(h.fast_stats().commits, 1);
    // ABORT does the same (:648-655)
    let (mut r, h) = fw();
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(send_block(&mut r, 0x3000, &b), [OK]);
    let reloads = h.reloads();
    assert_eq!(cp(&mut r, &[ABORT]), [OK]);
    assert_eq!(h.reloads(), reloads + 1);
    assert_eq!(status(&mut r).0, 0);
}

// --- the storage buffer, shared with the CPS shim (storage.c :516-534) ---

#[test]
fn the_storage_buffer_is_shared_with_the_cps_shim() {
    let (mut r, h) = fw();
    // a pending CPS sector holds the buffer: READ busy, BLOCK busy (:360-363, :468-470)
    assert_eq!(
        ask(&mut r, &x_prepare((BASE + 0x5000) / 4096)),
        [0x58, 0x01]
    );
    assert_eq!(h.pending(), Some(BASE + 0x5000));
    assert_eq!(cp(&mut r, &read_req(0x3000, 0)), [BUSY]);
    // SUMS does not take it
    assert_eq!(cp(&mut r, &sums_req(0x3000, 1))[0], OK);
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(cp(&mut r, &block_req(0x3000, 2, 0, BLANK_CRC)), [BUSY]);
    assert_eq!(status(&mut r).0, 1);
    // the sector committed: the buffer is free again
    let data = records(1);
    for (i, c) in data.chunks(1024).enumerate() {
        assert_eq!(
            ask(
                &mut r,
                &x_merge(BASE + 0x5000 + 1024 * i as u32, c).unwrap()
            ),
            [0x58, 0x02]
        );
    }
    assert_eq!(ask(&mut r, &x_commit()), [0x58, 0x03]);
    assert_eq!(cp(&mut r, &read_req(0x3000, 0))[0], OK);
    assert_eq!(cp(&mut r, &block_req(0x3000, 2, 0, BLANK_CRC)), [OK]);
    // a fast block open holds it: X 1 refused, READ busy
    assert_eq!(ask(&mut r, &x_prepare((BASE + 0x6000) / 4096)), [0x2D]);
    assert_eq!(cp(&mut r, &read_req(0x4000, 0)), [BUSY]);
    assert_eq!(cp(&mut r, &[END]), [OK]);
    assert_eq!(cp(&mut r, &read_req(0x4000, 0))[0], OK);
    assert_eq!(cp(&mut r, &[COMMIT]), [OK]);
    assert_eq!(
        ask(&mut r, &x_prepare((BASE + 0x6000) / 4096)),
        [0x58, 0x01]
    );
    assert_eq!(ask(&mut r, &close_c5()), [0x2D]);
    // someone else holds it (an on-radio edit): busy
    h.configure(|c| c.buffer_held = true);
    assert_eq!(cp(&mut r, &read_req(0x3000, 0)), [BUSY]);
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(cp(&mut r, &block_req(0x3000, 2, 0, BLANK_CRC)), [BUSY]);
}

// --- the view (debuglink_view.c :551-557) ---

#[test]
fn the_cps_view_has_the_fast_counters() {
    let (mut r, _) = fw();
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(send_block(&mut r, 0x3000, &records(1)), [OK]);
    assert_eq!(cp(&mut r, &[END]), [REFUSED, R_STATE]);
    let _ = read_block(&mut r, 0x2_0000);
    let reply = ask(&mut r, &encode(0x09, 9, &[27]).unwrap());
    let (_, _, p) = frames(&reply).remove(0);
    let text = String::from_utf8_lossy(&p[6..]).into_owned();
    assert!(
        text.contains(
            "cpsf.state=1\ncpsf.read=1\ncpsf.written=1\ncpsf.commits=0\ncpsf.refused=1\n"
        ),
        "{text}"
    );
}

// --- the DMR ID database reader's cache follows the COMMIT's re-read ---

fn users(n: u32) -> Vec<Record> {
    let first = ["Alice", "Bob", "Carol", "Dave", "Erin"];
    (0..n)
        .map(|i| Record {
            id: 3_100_001 + i * 7,
            text: format!("ZZ{}T{} {}", i % 10, i, first[(i % 5) as usize]),
        })
        .collect()
}

#[test]
fn iddb_lookup_cache_refreshes_after_commit() {
    let (mut r, h) = fw();
    let recs = users(300);
    let pages = iddb::place(&iddb::encode_c(&recs).unwrap(), 0xF0_0000).unwrap();
    // no database yet; the reader's header is now cached
    assert_eq!(h.heard(recs[5].id), (0, 0, None));
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    for (a, p) in pages.iter().skip(1).chain(pages.iter().take(1)) {
        assert_eq!(send_block(&mut r, *a, p), [OK], "page {a:#x}");
    }
    // written, but the reader still has the old header: no re-read before the session ends
    assert_eq!(h.heard(recs[5].id).0, 0);
    assert_eq!(cp(&mut r, &[COMMIT]), [OK]);
    let (format, count, text) = h.heard(recs[5].id);
    assert_eq!((format, count), (b'C', 300));
    assert_eq!(text.as_deref(), Some(recs[5].text.as_str()));
}

/// INFO still answers as before (stage 5b's test is in iddb.rs); STATUS before any session is idle.
#[test]
fn info_and_status_idle() {
    let (mut r, _) = fw();
    assert_eq!(cp(&mut r, &[INFO]).len(), 27);
    assert_eq!(status(&mut r), (0, 0, 0, 0, 0));
}

// --- fix round 1 ---

/// A power cut in one frame of a batched write (END in the journal) ends the write: the frames after it are never
/// taken, and nothing is answered.
#[test]
fn a_power_cut_inside_a_batched_write_stops_at_the_cut() {
    let (mut r, h) = fw();
    let b = records(17);
    let s = lz4_encode_block(&b);
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(
        cp(&mut r, &block_req(0x3000, 1, s.len() as u16, crc32(&b))),
        [OK]
    );
    for (i, c) in s.chunks(61).enumerate() {
        assert_eq!(cp(&mut r, &data_req((61 * i) as u16, c))[0], OK);
    }
    h.power_cut_at(Some(PowerCut {
        step: JournalStep::ProgramTarget,
        nth_sector: 1,
    }));
    let mut bytes = encode(0x1C, 0x21, &[END]).unwrap();
    bytes.extend(encode(0x1C, 0x22, &[STATUS]).unwrap());
    bytes.extend(encode(0x1C, 0x23, &[INFO]).unwrap());
    assert!(
        ask(&mut r, &bytes).is_empty(),
        "a powered-off radio answers nothing"
    );
    assert!(!h.powered());
    assert_eq!((h.fast_requests(STATUS), h.fast_requests(INFO)), (0, 0));
    h.power_cut_at(None);
    h.boot();
    assert_eq!(
        &stored(&h, 0x3000)[..],
        &b[..],
        "the journal finished the block"
    );
    assert_eq!(status(&mut r).0, 0);
}

/// hostlink.c:326-352: while the CPS shim holds part of a request, a debug-link frame start is data of that request
/// (a UART delivers a request in pieces); in idle mode, or at a new request, it is a frame.
#[test]
fn a_frame_while_the_shim_holds_a_partial_request_goes_to_the_shim() {
    let mut c = SimConfig::firmware_dm32();
    c.auto_clock = false;
    let mut r = SimRadio::new(c);
    let h = r.handle();
    // idle: a frame is a frame
    assert_eq!(cp(&mut r, &[INFO]).len(), 27);
    // a CPS sector, then the first 10 of an X 2's 100 data bytes: the shim holds the request
    assert_eq!(
        ask(&mut r, &x_prepare((BASE + 0x5000) / 4096)),
        [0x58, 0x01]
    );
    let mut x2 = vec![b'X', 2];
    x2.extend_from_slice(&(BASE + 0x5000).to_be_bytes());
    x2.extend_from_slice(&100u16.to_be_bytes());
    x2.extend_from_slice(&[0x11; 10]);
    assert!(ask(&mut r, &x2).is_empty());
    h.advance(5); // past the 3 ms gap: still mid-request, so still the shim's
    let frame = encode(0x1C, 9, &[INFO]).unwrap();
    assert!(
        frames(&ask(&mut r, &frame)).is_empty(),
        "no debug-link answer"
    );
    assert_eq!(
        h.fast_requests(INFO),
        1,
        "only the idle-mode INFO reached the engine"
    );
    // the frame's bytes are the X 2's data
    let rest = vec![0x22; 100 - 10 - frame.len()];
    assert_eq!(ask(&mut r, &rest), [0x58, 0x02]);
    let logged = h.log().last().unwrap().clone();
    assert_eq!(&logged[18..18 + frame.len()], &frame[..]);
    // the request whole, 3 ms of quiet: a new request, the frame is a frame again
    h.advance(5);
    assert_eq!(cp(&mut r, &[INFO]).len(), 27);
    assert_eq!(h.fast_requests(INFO), 2);
}

/// PIN_READ (op 10): the DM-32 builds CONFIG_STARTUP_PIN; with no read PIN (the sim models none) it is refused
/// (cps_fast.c:608-611).
#[test]
fn pin_read_is_refused() {
    let (mut r, _) = fw();
    let mut p = vec![10];
    p.extend_from_slice(b"123456");
    p.push(INFO);
    assert_eq!(cp(&mut r, &p), [REFUSED]);
    assert_eq!(cp(&mut r, &[10]), [REFUSED]);
}

/// A COMMIT that never reaches the radio (both frames lost on the line; STATUS then says the session is still open)
/// fails, and the guard keeps the session: no X guard can be had over a session that is still running.
#[test]
fn a_failed_commit_keeps_the_session_and_refuses_the_x_guard() {
    let (r, h) = fw();
    let have: [u8; BLOCK] = stored(&h, 0x3000).try_into().unwrap();
    let mut want = have;
    want[0x100] ^= 0x5A;
    h.set_faults(Faults {
        drop_fast_frame: vec![(COMMIT, 1), (COMMIT, 2)],
        ..Faults::default()
    });
    let mut g = FastWriteGuard::new_for_test(
        ReadOnlyGuard::new(r),
        TestGates,
        Purpose::Codeplug {
            ranges: vec![(0x3000, 0x1000)],
        },
    )
    .unwrap()
    .with_reply_timeout(Duration::from_millis(300));
    g.preflight(&[(0x3000, &want, Some(&have))]).unwrap();
    g.begin().unwrap();
    g.write_block(0x3000).unwrap();
    assert!(g.commit().is_err());
    assert_eq!(h.fast_stats().state, 1, "the radio's session is still open");
    assert!(g.into_x_guard().is_err(), "no X guard over an open session");
}

// --- time on the radio (stage 5d), from the stage5c real-radio run ---

/// F2: SUMS over the 1,153 pages of a worldwide ID database took 12.7 s on the radio (about 11 ms a 4 KB page, blank
/// pages included). The sim counts that time on its virtual clock, not in real time.
#[test]
fn sim_sums_time_matches_radio() {
    let (mut r, h) = fw();
    // a mix: some pages of records, the rest erased
    for k in 0..40u32 {
        h.poke(BASE + 0x2_0000 + k * 0x7000, &records(k as u8));
    }
    let (t0, c0) = (h.radio_ms(), h.now_ms());
    let wall = std::time::Instant::now();
    let n = 1_153u32;
    let mut link = dm32_proto::fast::FastLink::new(&mut r, Duration::from_secs(1));
    let mut i = 0;
    while i < n {
        let k = (n - i).min(16);
        fast_sums(&mut link, 0x2_0000 + i * BLOCK as u32, k as u8).unwrap();
        i += k;
    }
    let radio = f64::from(h.radio_ms() - t0) / 1000.0;
    assert!(
        (12.7 * 0.85..=12.7 * 1.15).contains(&radio),
        "{radio:.2} s of radio time for SUMS of {n} pages (the radio: 12.7 s)"
    );
    assert!(
        f64::from(h.now_ms() - c0) / 1000.0 >= radio,
        "the radio's own clock ran through the SUMS"
    );
    assert!(wall.elapsed().as_secs_f64() < radio, "modelled, not slept");
}

/// F3: one 4 KB block written (440 stream bytes: BEGIN, BLOCK, 8 DATA, END, a one-block SUMS, COMMIT) took 0.4 s.
/// The sim's share of that is the radio's: the flash write at END and the SUMS (the wire and the USB round trips are
/// the rest, and the sim has neither).
#[test]
fn sim_one_block_write_time_matches_radio() {
    let (mut r, h) = fw();
    let b = records(7);
    let t0 = h.radio_ms();
    assert_eq!(cp(&mut r, &[BEGIN, 0]), [OK, 0, 0]);
    assert_eq!(send_block(&mut r, 0x3000, &b), [OK]);
    assert_eq!(cp(&mut r, &sums_req(0x3000, 1))[0], OK);
    assert_eq!(cp(&mut r, &[COMMIT]), [OK]);
    let radio = f64::from(h.radio_ms() - t0) / 1000.0;
    assert!(
        (0.2..=0.4).contains(&radio),
        "{radio:.3} s of radio time for one block (the radio: 0.4 s with the wire)"
    );
}
