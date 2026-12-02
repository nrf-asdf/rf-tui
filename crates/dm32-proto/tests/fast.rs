#![cfg(feature = "test-util")]
//! The fast codeplug protocol's client and permit-gated write guard (`dm32_proto::fast`, cps-fast.md 3): the read
//! ops' exact frames and the read-only allowlist; the guard's purpose, KEEP_OUT and stream-hazard rules; pipelining;
//! refusal mapping; the recovery of cps-fast.md 3.4 / 3.6. Against a scripted transport and a small fake of
//! `cps_fast.c`'s direct mode (this file's `Engine`). SYNTHETIC blocks only.

use dm32_codeplug::image::{EDITOR_REGIONS, KEEP_OUT};
use dm32_proto::cps::stream_hazard;
use dm32_proto::debuglink::{Decoder, encode};
use dm32_proto::fast::{
    CMD_CODEPLUG, DATA_MAX, FAULT_GAP, FastError, FastLink, FastWriteGuard, Op, Purpose, Reason,
    WINDOW, fast_info, fast_read_block, fast_status, fast_sums, plan_chunks, preflight,
};
use dm32_proto::guard::{IddbArea, MIN_WRITE_GAP, ReadOnlyGuard, TestTransport, allowed};
use dm32_proto::lz4::{BLANK_CRC, BLOCK, crc32, lz4_decode_block, lz4_encode_radio};
use dm32_proto::testutil::{ScriptedTransport, TestGates};
use dm32_proto::transport::Transport;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

const T: Duration = Duration::from_millis(40);

/// A scripted transport the test keeps a handle to.
#[derive(Clone, Default)]
struct Sh(Rc<RefCell<ScriptedTransport>>);

impl Transport for Sh {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut().write_all(bytes)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.0.borrow_mut().read(buf, timeout)
    }
}

/// A reply frame (up to 1024 payload bytes; `encode` builds requests, at most 64).
fn reply(cmd: u8, seq: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![0xA5, 0x5A, cmd, seq];
    f.extend((payload.len() as u16).to_le_bytes());
    f.extend(payload);
    let crc = dm32_proto::crc::crc16_ccitt_false(&f[2..]);
    f.extend(crc.to_le_bytes());
    f
}

/// The request frame for `payload` with the first hazard-free seq from `seq` on.
fn req(seq: u8, payload: &[u8]) -> (u8, Vec<u8>) {
    (0..=255u8)
        .map(|i| seq.wrapping_add(i))
        .map(|s| (s, encode(0x1C, s, payload).unwrap()))
        .find(|(_, f)| stream_hazard(f).is_none())
        .unwrap()
}

// --- synthetic blocks ---

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn byte(&mut self) -> u8 {
        (self.next() >> 56) as u8
    }
}

fn random(seed: u64) -> [u8; BLOCK] {
    let mut r = Rng(seed);
    let mut b = [0u8; BLOCK];
    b.iter_mut().for_each(|x| *x = r.byte());
    b
}

/// Codeplug-like: records of `size` bytes (a name, frequencies differing in a digit, flags), 0xFF after `count`.
fn records(size: usize, count: usize, seed: u64) -> [u8; BLOCK] {
    let mut r = Rng(seed);
    let mut b = [0xFFu8; BLOCK];
    for (k, rec) in b.chunks_mut(size).take(count).enumerate() {
        rec.fill(0);
        let name = format!(
            "CH{:03} {}",
            k + 1,
            ["RPT", "SIMPLEX", "ZL0TST", "WX"][k % 4]
        );
        let n = name.len().min(16).min(rec.len());
        rec[..n].copy_from_slice(&name.as_bytes()[..n]);
        if size >= 24 {
            rec[16..20].copy_from_slice(&(43_812_500u32 + 1250 * (k as u32 % 9)).to_le_bytes());
            rec[20] = r.byte();
            rec[21] = 0x40 | (k % 2) as u8;
            rec[22] = r.byte();
            rec[23] = r.byte();
        }
    }
    b
}

// --- a fake of cps_fast.c's direct mode ---

/// What the fake radio does with the next frames: drop the answer of the `n`th frame of op `op` (1-based, counted
/// over the whole run).
#[derive(Default)]
struct Faults {
    drop_answer: Vec<(u8, usize)>,
    /// Bytes put on the line after the `n`th frame of op `op` (and its answer, unless dropped): noise.
    noise: Vec<(u8, usize, Vec<u8>)>,
    /// Refuse BEGIN in staged mode as the DM-32 does (no staging area).
    seen: BTreeMap<u8, usize>,
}

#[derive(Default)]
struct Engine {
    flash: BTreeMap<u32, [u8; BLOCK]>,
    session: bool,
    block: Option<(u32, u8, u16, u32, Vec<u8>)>, // addr, format, length, crc, stream so far
    written: Vec<u32>,
    commits: usize,
    /// The last session ended with a COMMIT (STATUS state 4).
    done: bool,
    faults: Faults,
    requests: Vec<Vec<u8>>,        // every request payload, in order
    frames: Vec<Vec<u8>>,          // every request frame, as written
    writes: Vec<(Instant, usize)>, // each write_all: when, and how many frames it held
    raw: Vec<Vec<u8>>,             // each write_all's bytes, as written (CPS bytes included)
    dec: Decoder,
    out: Vec<u8>,
    /// Lengths of the answers queued in `out` and not yet wholly read, and how much of the first was read.
    unread: std::collections::VecDeque<usize>,
    read_into_first: usize,
    /// The most requests ever outstanding: written, and their answers not yet read by the host.
    max_outstanding: usize,
    end_range: u32,
}

impl Engine {
    fn get(&self, addr: u32) -> [u8; BLOCK] {
        self.flash.get(&addr).copied().unwrap_or([0xFF; BLOCK])
    }
    fn refuse(r: u8) -> Vec<u8> {
        vec![7, r]
    }
    fn op(&mut self, p: &[u8]) -> Vec<u8> {
        let le32 = |b: &[u8]| u32::from_le_bytes(b[..4].try_into().unwrap());
        let le16 = |b: &[u8]| u16::from_le_bytes(b[..2].try_into().unwrap());
        let a = &p[1..];
        match p[0] {
            0 => {
                let mut o = vec![0, 1, 2];
                o.extend(4096u16.to_le_bytes());
                o.extend([16, 61]);
                o.extend(1000u16.to_le_bytes());
                for v in [0x1_0000u32, 0x2_0000, self.end_range, 0x70_0000] {
                    o.extend(v.to_le_bytes());
                }
                o.extend(0u16.to_le_bytes());
                o
            }
            1 => {
                let (addr, n) = (le32(a), a[4] as u32);
                let mut o = vec![0];
                o.extend(addr.to_le_bytes());
                o.push(n as u8);
                let mut mask = 0u16;
                let mut crcs = Vec::new();
                for i in 0..n {
                    let b = self.get(addr + i * 4096);
                    if b == [0xFF; BLOCK] {
                        mask |= 1 << i;
                    }
                    crcs.extend(crc32(&b).to_le_bytes());
                }
                o.extend(mask.to_le_bytes());
                o.extend(crcs);
                o
            }
            2 => {
                let (addr, off) = (le32(a), le16(&a[4..]) as usize);
                if self.block.is_some() {
                    return vec![3];
                }
                let b = self.get(addr);
                let blank = b == [0xFF; BLOCK];
                let s = if blank { vec![] } else { lz4_encode_radio(&b) };
                if off > s.len() {
                    return vec![2];
                }
                let n = (s.len() - off).min(1000);
                let mut o = vec![0];
                o.extend(addr.to_le_bytes());
                o.push(if blank { 2 } else { 1 });
                o.extend((s.len() as u16).to_le_bytes());
                o.extend(crc32(&b).to_le_bytes());
                o.extend((off as u16).to_le_bytes());
                o.push(0);
                o.extend(&s[off..off + n]);
                o
            }
            3 => {
                if a[0] == 1 {
                    return Self::refuse(3);
                }
                if self.session {
                    return Self::refuse(6);
                }
                self.session = true;
                self.done = false;
                vec![0, 0, 0]
            }
            4 => {
                if !self.session {
                    return Self::refuse(6);
                }
                self.block = Some((le32(a), a[4], le16(&a[5..]), le32(&a[7..]), vec![]));
                vec![0]
            }
            5 => {
                let Some((_, _, len, _, s)) = self.block.as_mut() else {
                    return Self::refuse(6);
                };
                let (off, n) = (le16(a) as usize, a.len() - 2);
                if off + n > s.len() {
                    if off != s.len() || off + n > *len as usize {
                        return Self::refuse(8);
                    }
                    s.extend(&a[2..]);
                }
                let mut o = vec![0];
                o.extend((s.len() as u16).to_le_bytes());
                o
            }
            6 => {
                let Some((addr, fmt, len, crc, s)) = self.block.take() else {
                    return Self::refuse(6);
                };
                let data = if fmt == 2 {
                    [0xFF; BLOCK]
                } else {
                    if s.len() != len as usize {
                        return Self::refuse(8);
                    }
                    match lz4_decode_block(&s) {
                        Ok(d) => d,
                        Err(_) => return Self::refuse(8),
                    }
                };
                if crc32(&data) != crc {
                    return Self::refuse(7);
                }
                self.flash.insert(addr, data);
                self.written.push(addr);
                vec![0]
            }
            7 => {
                if !self.session || self.block.is_some() {
                    return Self::refuse(6);
                }
                self.session = false;
                self.commits += 1;
                self.done = true;
                vec![0]
            }
            8 => {
                let state = match (self.block.is_some(), self.session, self.done) {
                    (true, _, _) => 2,
                    (false, true, _) => 1,
                    (false, false, true) => 4,
                    _ => 0,
                };
                vec![0, state, 0, 0, 0, 0, 0, 0]
            }
            9 => {
                self.session = false;
                self.block = None;
                vec![0]
            }
            _ => vec![2],
        }
    }
}

/// The fake radio, shared so the test keeps a handle.
#[derive(Clone, Default)]
struct Radio(Rc<RefCell<Engine>>);

impl Radio {
    fn new() -> Self {
        let r = Self::default();
        r.0.borrow_mut().end_range = 0x80_0000;
        r
    }
    fn ops(&self) -> Vec<u8> {
        self.0.borrow().requests.iter().map(|p| p[0]).collect()
    }
    fn drop_answer(&self, op: u8, nth: usize) {
        self.0.borrow_mut().faults.drop_answer.push((op, nth));
    }
    fn noise(&self, op: u8, nth: usize, bytes: &[u8]) {
        self.0
            .borrow_mut()
            .faults
            .noise
            .push((op, nth, bytes.to_vec()));
    }
}

impl TestTransport for Radio {}

impl Transport for Radio {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let mut e = self.0.borrow_mut();
        let before = e.unread.len();
        e.raw.push(bytes.to_vec());
        e.dec.feed(bytes);
        let mut n = 0;
        while let Some(f) = e.dec.next_frame() {
            let f = f.expect("the host sends whole, valid frames");
            assert_eq!(f.cmd, 0x1C, "only CODEPLUG frames reach the fake radio");
            n += 1;
            let mut whole = encode(f.cmd, f.seq, &f.payload).unwrap();
            assert!(
                stream_hazard(&whole).is_none(),
                "a frame with a hazard went out: {whole:02X?}"
            );
            e.frames.push(std::mem::take(&mut whole));
            e.requests.push(f.payload.clone());
            let op = f.payload[0];
            let count = {
                let c = e.faults.seen.entry(op).or_insert(0);
                *c += 1;
                *c
            };
            let ans = e.op(&f.payload);
            if !e.faults.drop_answer.contains(&(op, count)) {
                let r = reply(0x9C, f.seq, &ans);
                e.unread.push_back(r.len());
                e.out.extend(r);
            }
            let noise: Vec<u8> = e
                .faults
                .noise
                .iter()
                .filter(|(o, n, _)| (*o, *n) == (op, count))
                .flat_map(|(_, _, b)| b.clone())
                .collect();
            e.out.extend(noise);
        }
        // every request of this write is outstanding until the host has read its answer
        e.max_outstanding = e.max_outstanding.max(before + n);
        e.writes.push((Instant::now(), n));
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8], _timeout: Duration) -> std::io::Result<usize> {
        let mut e = self.0.borrow_mut();
        let n = buf.len().min(e.out.len());
        buf[..n].copy_from_slice(&e.out[..n]);
        e.out.drain(..n);
        let mut got = e.read_into_first + n;
        while let Some(&l) = e.unread.front() {
            if got < l {
                break;
            }
            got -= l;
            e.unread.pop_front();
        }
        e.read_into_first = got;
        Ok(n)
    }
}

/// The radio's own bytes for blocks wholly inside the plan's ranges (none of them is looked at).
const BLANK: [u8; BLOCK] = [0xFF; BLOCK];

/// A plan's ranges covering every editor byte of `blocks` (each editor region's part of the block, KEEP_OUT cut out),
/// as stage 4's planner would hand them over for whole-block edits.
fn codeplug(blocks: &[u32]) -> Purpose {
    let mut ranges = Vec::new();
    for &b in blocks {
        for &(s, e) in &EDITOR_REGIONS {
            let (lo, hi) = ((s as u32).max(b), (e as u32).min(b + 4096));
            let mut cuts = vec![(lo, hi)];
            for &(ks, ke) in &KEEP_OUT {
                cuts = cuts
                    .into_iter()
                    .flat_map(|(a, z)| [(a, z.min(ks as u32)), (a.max(ke as u32), z)])
                    .collect();
            }
            ranges.extend(
                cuts.into_iter()
                    .filter(|(a, z)| a < z)
                    .map(|(a, z)| (a, z - a)),
            );
        }
    }
    Purpose::Codeplug { ranges }
}

fn guard(r: &Radio, p: Purpose) -> FastWriteGuard<Radio> {
    FastWriteGuard::new_for_test(ReadOnlyGuard::new(r.clone()), TestGates, p)
        .expect("purpose accepted")
        .with_reply_timeout(T)
}

// --- reads: exact frames and the allowlist ---

#[test]
fn read_ops_exact_frames_on_the_allowlist() {
    assert_eq!(CMD_CODEPLUG, 0x1C);
    // SUMS 0x3000, 2 blocks; READ 0x3000 offset 1000; STATUS; INFO
    for p in [
        &[1, 0x00, 0x30, 0, 0, 2][..],
        &[2, 0x00, 0x30, 0, 0, 0xE8, 0x03],
        &[8],
        &[0],
    ] {
        let (_, f) = req(0x41, p);
        assert!(allowed(&f), "{p:02X?}");
    }
    // anything else: wrong lengths, counts outside 1..16, misaligned blocks, and every write op
    for p in [
        &[1, 0x00, 0x30, 0, 0][..],
        &[1, 0x00, 0x30, 0, 0, 0],
        &[1, 0x00, 0x30, 0, 0, 17],
        &[1, 0x01, 0x30, 0, 0, 1],
        &[2, 0x00, 0x30, 0, 0, 0],
        &[2, 0x00, 0x30, 0, 0, 0, 0, 0],
        &[2, 0x10, 0x30, 0, 0, 0, 0],
        &[8, 0],
        &[3, 0],
        &[4, 0, 0x30, 0, 0, 1, 1, 0, 0, 0, 0, 0],
        &[5, 0, 0, 0xAA],
        &[6],
        &[7],
        &[9],
        &[10],
    ] {
        let (_, f) = req(0x41, p);
        assert!(
            !allowed(&f),
            "{p:02X?} must not be on the read-only allowlist"
        );
    }
    // a seq that makes the frame hazardous is refused whatever the op
    let f = encode(0x1C, 0x58, &[8]).unwrap(); // seq 58, length 01: `58 01`
    assert!(stream_hazard(&f).is_some());
    assert!(!allowed(&f));
}

#[test]
fn fast_info_sums_status_exact_frames() {
    let sh = Sh::default();
    let mut t = sh.0.borrow_mut();
    let (s1, f1) = req(0x41, &[0]);
    let mut info = vec![0, 1, 2];
    info.extend(4096u16.to_le_bytes());
    info.extend([16, 61]);
    info.extend(1000u16.to_le_bytes());
    for v in [0x1_0000u32, 0x2_0000, 0x80_0000, 0x70_0000] {
        info.extend(v.to_le_bytes());
    }
    info.extend(0u16.to_le_bytes());
    t.on(&f1, &reply(0x9C, s1, &info));
    let (s2, f2) = req(s1.wrapping_add(1), &[1, 0x00, 0x30, 0, 0, 2]);
    let mut sums = vec![0, 0x00, 0x30, 0, 0, 2, 0b10, 0];
    sums.extend(0x0507_DD15u32.to_le_bytes());
    sums.extend(BLANK_CRC.to_le_bytes());
    t.on(&f2, &reply(0x9C, s2, &sums));
    let (s3, f3) = req(s2.wrapping_add(1), &[8]);
    t.on(&f3, &reply(0x9C, s3, &[0, 1, 0, 3, 0, 0, 0, 0]));
    drop(t);
    let mut ro = ReadOnlyGuard::new(sh.clone());
    let mut link = FastLink::new(&mut ro, T).with_seq(0x41);
    let i = fast_info(&mut link).unwrap();
    assert_eq!((i.data_max, i.read_max, i.sums_max), (61, 1000, 16));
    assert_eq!(i.end, 0x80_0000);
    assert_eq!(i.stage_max, 0);
    let s = fast_sums(&mut link, 0x3000, 2).unwrap();
    assert_eq!(s.crcs, vec![0x0507_DD15, BLANK_CRC]);
    assert_eq!(s.blank_mask, 0b10);
    let st = fast_status(&mut link).unwrap();
    assert_eq!((st.state, st.blocks), (1, 3));
    // nothing but these three frames went out, and the consecutive CODEPLUG frames waited out no 120 ms gap
    drop(link);
    let t = sh.0.borrow();
    assert_eq!(t.written(), &[f1, f2, f3]);
    let w = t.write_times();
    assert!(w[2] - w[0] < MIN_WRITE_GAP, "fast frames need no CPS gap");
}

#[test]
fn fast_sums_checks_its_arguments_before_sending() {
    let mut t = ScriptedTransport::new();
    let mut link = FastLink::new(&mut t, T);
    for (addr, n) in [(0x3000, 0), (0x3000, 17), (0x3001, 1)] {
        assert!(matches!(
            fast_sums(&mut link, addr, n),
            Err(FastError::BadArgument { .. })
        ));
    }
    drop(link);
    assert!(t.written().is_empty());
}

#[test]
fn fast_read_block_assembles_windows_and_checks_the_crc() {
    let r = Radio::new();
    let block = random(7); // incompressible: a stream over 4096 bytes, 5 windows
    r.0.borrow_mut().flash.insert(0x3000, block);
    r.0.borrow_mut().flash.insert(0x4000, records(56, 40, 3));
    let mut ro = ReadOnlyGuard::new(r.clone());
    let mut link = FastLink::new(&mut ro, T);
    assert_eq!(fast_read_block(&mut link, 0x3000).unwrap(), block);
    assert_eq!(
        fast_read_block(&mut link, 0x4000).unwrap(),
        records(56, 40, 3)
    );
    assert_eq!(fast_read_block(&mut link, 0x5000).unwrap(), [0xFF; BLOCK]);
    drop(link);
    let offs: Vec<u16> =
        r.0.borrow()
            .requests
            .iter()
            .filter(|p| p[0] == 2 && p[1..5] == [0, 0x30, 0, 0])
            .map(|p| u16::from_le_bytes([p[5], p[6]]))
            .collect();
    assert_eq!(offs, vec![0, 1000, 2000, 3000, 4000]);
}

/// A block whose CRC or length changes between two windows changed meanwhile: it is read again from offset 0.
#[test]
fn fast_read_block_rereads_a_block_that_changed() {
    let mut t = ScriptedTransport::new();
    let old = random(1);
    let new = random(2);
    let window = |b: &[u8; BLOCK], off: usize| {
        let s = lz4_encode_radio(b);
        let n = (s.len() - off).min(1000);
        let mut o = vec![0, 0, 0x30, 0, 0, 1];
        o.extend((s.len() as u16).to_le_bytes());
        o.extend(crc32(b).to_le_bytes());
        o.extend((off as u16).to_le_bytes());
        o.push(0);
        o.extend(&s[off..off + n]);
        o
    };
    let mut seq = 0x41u8;
    let mut script = |t: &mut ScriptedTransport, off: u16, n: usize, body: Vec<u8>| {
        let mut p = vec![2, 0, 0x30, 0, 0];
        p.extend(off.to_le_bytes());
        let (s, f) = req(seq, &p);
        seq = s.wrapping_add(1);
        t.on_nth(&f, n, &reply(0x9C, s, &body));
    };
    // first pass: window 0 of the old block, window 1000 of the new one; then the new block from 0
    script(&mut t, 0, 1, window(&old, 0));
    script(&mut t, 1000, 1, window(&new, 1000));
    for off in [0u16, 1000, 2000, 3000, 4000] {
        script(&mut t, off, 1, window(&new, off as usize));
    }
    let mut link = FastLink::new(&mut t, T).with_seq(0x41);
    assert_eq!(fast_read_block(&mut link, 0x3000).unwrap(), new);
}

#[test]
fn fast_read_block_refuses_a_bad_crc() {
    let mut t = ScriptedTransport::new();
    let b = records(24, 30, 1);
    let s = lz4_encode_radio(&b);
    assert!(s.len() <= 1000, "one window");
    let mut o = vec![0, 0, 0x30, 0, 0, 1];
    o.extend((s.len() as u16).to_le_bytes());
    o.extend((crc32(&b) ^ 1).to_le_bytes());
    o.extend(0u16.to_le_bytes());
    o.push(0);
    o.extend(&s);
    for k in 0..4u8 {
        let (sq, f) = req(0x41 + k, &[2, 0, 0x30, 0, 0, 0, 0]);
        t.on(&f, &reply(0x9C, sq, &o));
    }
    let mut link = FastLink::new(&mut t, T).with_seq(0x41);
    assert!(matches!(
        fast_read_block(&mut link, 0x3000),
        Err(FastError::CrcMismatch { addr: 0x3000, .. })
    ));
}

// --- refusals ---

#[test]
fn refusal_mapping() {
    for (b, r) in [
        (1, Reason::Range),
        (2, Reason::Storage),
        (3, Reason::NoStaging),
        (4, Reason::StageFull),
        (5, Reason::StageBusy),
        (6, Reason::State),
        (7, Reason::Crc),
        (8, Reason::Stream),
        (9, Reason::Flash),
        (42, Reason::Other(42)),
    ] {
        assert_eq!(Reason::from_byte(b), r);
        assert!(!r.to_string().is_empty());
    }
    // a SUMS refused for its range is FastError::Refused with the reason
    let mut t = ScriptedTransport::new();
    let (s, f) = req(0x41, &[1, 0, 0, 0x10, 0, 1]);
    t.on(&f, &reply(0x9C, s, &[7, 1]));
    let mut link = FastLink::new(&mut t, T).with_seq(0x41);
    let e = fast_sums(&mut link, 0x10_0000, 1).unwrap_err();
    assert!(
        matches!(
            e,
            FastError::Refused {
                op: Op::Sums,
                reason: Reason::Range
            }
        ),
        "{e}"
    );
    // status 4: built without the protocol
    let mut t = ScriptedTransport::new();
    let (s, f) = req(0x41, &[0]);
    t.on(&f, &reply(0x9C, s, &[4]));
    let mut link = FastLink::new(&mut t, T).with_seq(0x41);
    assert!(matches!(
        fast_info(&mut link),
        Err(FastError::Status { op: Op::Info, .. })
    ));
}

// --- the write guard ---

#[test]
fn guard_refuses_blocks_outside_purpose() {
    let r = Radio::new();
    let mut g = guard(&r, codeplug(&[0x3000, 0x8000]));
    let b = records(56, 40, 1);
    // a block the purpose doesn't hold, a misaligned one
    assert!(matches!(
        g.preflight(&[(0x9000, &b, Some(&BLANK))]),
        Err(FastError::NotInPurpose { addr: 0x9000 })
    ));
    assert!(matches!(
        g.preflight(&[(0x3010, &b, Some(&BLANK))]),
        Err(FastError::NotABlock { addr: 0x3010 })
    ));
    assert!(matches!(
        g.write_block(0x3000),
        Err(FastError::NotPreflighted { addr: 0x3000 })
    ));
    assert!(r.0.borrow().requests.is_empty(), "nothing was sent");
    // a plan range stage 4's WriteGuard would refuse is refused when the guard is built: outside every editor
    // region, overlapping KEEP_OUT, crossing a sector, empty
    for bad in [
        (0x1_0000u32, 16u32),
        (0x7_0000, 16),
        (0x6040, 0x10),
        (0x3FF0, 0x20),
        (0x3000, 0),
    ] {
        assert!(
            FastWriteGuard::new_for_test(
                ReadOnlyGuard::new(r.clone()),
                TestGates,
                Purpose::Codeplug { ranges: vec![bad] }
            )
            .is_err(),
            "{bad:X?}"
        );
    }
    // the database purpose: database pages only, never a codeplug block
    let area = IddbArea {
        openfw_end_phys: 0xF0_0000,
    };
    let mut d = guard(&r, Purpose::Iddb { area });
    let page = dm32_proto::guard::IDDB_AREA1_PHYS.start - 0x70_0000; // area 1's first page, image offset
    d.preflight(&[(page, &b, Some(&BLANK))]).unwrap();
    for bad in [0x3000u32, 0x2_0000, 0x80_0000] {
        assert!(matches!(
            d.preflight(&[(bad, &b, Some(&BLANK))]),
            Err(FastError::NotInPurpose { .. })
        ));
    }
    assert!(r.0.borrow().requests.is_empty());
}

/// Only the plan's ranges may differ from the fresh read: an editor byte the plan didn't touch (one the radio may have
/// changed since the image was read), KEEP_OUT, and bytes outside the editor regions must all be `have`'s, and
/// `have` is required for every codeplug block. Each refusal sends nothing.
#[test]
fn keep_out_bytes_must_match_have() {
    let r = Radio::new();
    let have = records(24, 170, 9);
    // the plan changes 0x6010..0x6020 and 0x3100..0x3110 only
    let mut g = guard(
        &r,
        Purpose::Codeplug {
            ranges: vec![(0x6010, 0x10), (0x3100, 0x10)],
        },
    );
    let mut want = have;
    want[0x10..0x20].fill(0xAA); // inside the plan: fine
    assert!(matches!(
        g.preflight(&[(0x6000, &want, None)]),
        Err(FastError::HaveMissing { addr: 0x6000 })
    ));
    for (at, what) in [
        (0x6020u32, "an editor byte the plan didn't change"),
        (0x6000, "an editor byte before the range"),
        (0x604B, "KEEP_OUT"),
        (0x6800, "outside every editor region"),
    ] {
        let mut w = want;
        w[(at - 0x6000) as usize] ^= 1;
        let e = g.preflight(&[(0x6000, &w, Some(&have))]).unwrap_err();
        assert!(
            matches!(e, FastError::UnplannedByteChanged { addr: 0x6000, at: a } if a == at),
            "{what}: {e}"
        );
    }
    // a block wholly inside an editor region needs have too, and its unplanned bytes are checked the same way
    let mut w3 = have;
    w3[0x100] ^= 1; // 0x3100: planned
    assert!(matches!(
        g.preflight(&[(0x3000, &w3, None)]),
        Err(FastError::HaveMissing { addr: 0x3000 })
    ));
    let mut stale = w3;
    stale[0x200] ^= 1; // 0x3200: a channel the radio changed after the read, which a stale image would revert
    assert!(matches!(
        g.preflight(&[(0x3000, &stale, Some(&have))]),
        Err(FastError::UnplannedByteChanged {
            addr: 0x3000,
            at: 0x3200
        })
    ));
    assert!(matches!(g.begin(), Err(FastError::NoPlan)));
    assert!(r.0.borrow().requests.is_empty(), "nothing sent");
    // with every unplanned byte the radio's, it goes
    g.preflight(&[(0x6000, &want, Some(&have)), (0x3000, &w3, Some(&have))])
        .unwrap();
    g.begin().unwrap();
    g.write_block(0x6000).unwrap();
    g.write_block(0x3000).unwrap();
    g.commit().unwrap();
    assert_eq!(r.0.borrow().get(0x6000), want);
    assert_eq!(r.0.borrow().get(0x3000), w3);
    assert_eq!(r.0.borrow().commits, 1);
}

#[test]
fn write_session_exact_frames() {
    let r = Radio::new();
    let mut g = guard(&r, codeplug(&[0x3000, 0x4000]));
    let b = records(56, 60, 4);
    g.preflight(&[
        (0x3000, &b, Some(&BLANK)),
        (0x4000, &[0xFF; BLOCK], Some(&BLANK)),
    ])
    .unwrap();
    g.begin().unwrap();
    g.write_block(0x3000).unwrap();
    g.write_block(0x4000).unwrap();
    g.commit().unwrap();
    let e = r.0.borrow();
    let reqs = &e.requests;
    assert_eq!(reqs[0], vec![3, 0], "BEGIN direct");
    // BLOCK 0x3000 LZ4 length crc
    let mut stream = Vec::new();
    let mut i = 1;
    let blk = &reqs[i];
    assert_eq!(blk[0], 4);
    assert_eq!(&blk[1..6], &[0, 0x30, 0, 0, 1]);
    let len = u16::from_le_bytes([blk[6], blk[7]]) as usize;
    assert_eq!(
        u32::from_le_bytes(blk[8..12].try_into().unwrap()),
        crc32(&b)
    );
    i += 1;
    while reqs[i][0] == 5 {
        let off = u16::from_le_bytes([reqs[i][1], reqs[i][2]]) as usize;
        assert_eq!(off, stream.len(), "DATA offsets in order");
        assert!((1..=DATA_MAX).contains(&(reqs[i].len() - 3)));
        stream.extend(&reqs[i][3..]);
        i += 1;
    }
    assert_eq!(stream.len(), len);
    assert_eq!(lz4_decode_block(&stream).unwrap(), b);
    assert_eq!(reqs[i], vec![6], "END");
    // the blank block: format 2, length 0, the blank CRC, no DATA
    let mut blank = vec![4, 0, 0x40, 0, 0, 2, 0, 0];
    blank.extend(BLANK_CRC.to_le_bytes());
    assert_eq!(reqs[i + 1], blank);
    assert_eq!(reqs[i + 2], vec![6]);
    assert_eq!(reqs[i + 3], vec![7], "COMMIT");
    assert_eq!(reqs.len(), i + 4);
    assert_eq!(e.get(0x3000), b);
}

/// Up to 8 DATA go out before their answers are read (one write each, in order), never more; BLOCK and END alone.
#[test]
fn pipelining_limit() {
    let r = Radio::new();
    let mut g = guard(&r, codeplug(&[0x3000]));
    let b = random(3); // ~4.1 KB of stream: 68 DATA
    g.preflight(&[(0x3000, &b, Some(&BLANK))]).unwrap();
    g.begin().unwrap();
    g.write_block(0x3000).unwrap();
    let e = r.0.borrow();
    assert!(e.requests.iter().filter(|p| p[0] == 5).count() > 2 * WINDOW);
    assert_eq!(WINDOW, 8);
    assert_eq!(e.max_outstanding, WINDOW, "windows of 8, never more");
    // a write of more than one frame holds DATA only: BLOCK and END go alone
    let mut k = 0;
    for &(_, n) in &e.writes {
        if n > 1 {
            assert!(e.requests[k..k + n].iter().all(|p| p[0] == 5));
        }
        k += n;
    }
    assert_eq!(e.get(0x3000), b);
}

/// A lost DATA answer in a window: the block is sent again from BLOCK, one DATA at a time, and converges.
#[test]
fn lost_data_answer_resends_the_block_one_at_a_time() {
    let r = Radio::new();
    r.drop_answer(5, 3);
    let mut g = guard(&r, codeplug(&[0x3000]));
    let b = records(80, 51, 5);
    g.preflight(&[(0x3000, &b, Some(&BLANK))]).unwrap();
    g.begin().unwrap();
    g.write_block(0x3000).unwrap();
    let ops = r.ops();
    assert_eq!(
        ops.iter().filter(|&&o| o == 4).count(),
        2,
        "BLOCK sent twice: {ops:?}"
    );
    assert_eq!(r.0.borrow().get(0x3000), b);
    // after the second BLOCK every DATA was written alone
    let e = r.0.borrow();
    let second = e.requests.iter().rposition(|p| p[0] == 4).unwrap();
    let data_after = e.requests[second..].iter().filter(|p| p[0] == 5).count();
    let writes_after: Vec<usize> = e
        .writes
        .iter()
        .rev()
        .take(data_after + 1)
        .map(|w| w.1)
        .collect();
    assert!(writes_after.iter().all(|&n| n == 1), "{writes_after:?}");
}

/// END's answer lost: END again is refused STATE (6), and the block is sent again from BLOCK.
#[test]
fn lost_end_answer_resends_the_block() {
    let r = Radio::new();
    r.drop_answer(6, 1);
    let mut g = guard(&r, codeplug(&[0x3000]));
    let b = records(24, 100, 6);
    g.preflight(&[(0x3000, &b, Some(&BLANK))]).unwrap();
    g.begin().unwrap();
    g.write_block(0x3000).unwrap();
    let ops = r.ops();
    assert_eq!(ops.iter().filter(|&&o| o == 4).count(), 2, "{ops:?}");
    assert_eq!(
        ops.iter().filter(|&&o| o == 6).count(),
        3,
        "END, END refused, END: {ops:?}"
    );
    assert_eq!(r.0.borrow().get(0x3000), b);
}

/// A refusal the block can't recover from (RANGE, FLASH) comes back typed, after one attempt.
#[test]
fn unrecoverable_refusal_is_typed() {
    let r = Radio::new();
    let mut g = guard(&r, codeplug(&[0x3000]));
    let b = records(24, 100, 6);
    g.preflight(&[(0x3000, &b, Some(&BLANK))]).unwrap();
    // no BEGIN: refused here, nothing sent
    assert!(matches!(g.write_block(0x3000), Err(FastError::NoSession)));
    assert!(r.0.borrow().requests.is_empty());
    // the radio ended the session (its 10 s time-out): BLOCK refused STATE, typed, after one attempt
    g.begin().unwrap();
    r.0.borrow_mut().session = false;
    let e = g.write_block(0x3000).unwrap_err();
    assert!(
        matches!(
            e,
            FastError::Refused {
                op: Op::Block,
                reason: Reason::State
            }
        ),
        "{e}"
    );
    assert_eq!(r.ops(), vec![3, 4]);
}

#[test]
fn begin_is_direct_only_and_staged_never_goes_out() {
    let r = Radio::new();
    let mut g = guard(&r, codeplug(&[0x3000]));
    assert!(
        matches!(g.begin(), Err(FastError::NoPlan)),
        "BEGIN only after a preflight"
    );
    g.preflight(&[(0x3000, &[0xFF; BLOCK], Some(&BLANK))])
        .unwrap();
    g.begin().unwrap();
    assert_eq!(r.0.borrow().requests, vec![vec![3, 0]]);
    // the raw path takes no write op, BEGIN staged included, and no other debug or CPS frame
    for p in [
        &[3u8, 1][..],
        &[3, 0],
        &[6],
        &[7],
        &[9],
        &[4, 0, 0x30, 0, 0, 2, 0, 0, 0x0A, 0x67, 0x54, 0xF1],
    ] {
        let (_, f) = req(0x41, p);
        assert!(g.write_all(&f).is_err(), "{p:02X?}");
    }
    for f in [
        b"PSEARCH".to_vec(),
        vec![0x52, 1, 0, 0, 0, 0, 0, 0x20],
        encode(0x02, 0x41, &[]).unwrap(),
    ] {
        assert!(g.write_all(&f).is_err(), "{f:02X?}");
    }
    // a fast read passes (verify by SUMS on the same port)
    let (_, f) = req(0x41, &[1, 0, 0x30, 0, 0, 1]);
    g.write_all(&f).unwrap();
    assert_eq!(r.0.borrow().requests.len(), 2);
}

// --- stream hazards ---

/// A stream holding a hazard pair is cut between its two bytes (no DATA frame holds one); a chunk boundary forced
/// onto an offset whose own bytes form a pair is unframable, and preflight refuses the block with nothing sent.
#[test]
fn hazard_in_stream_is_chunked_or_refused() {
    // a stream with `58 01` at 100 and `43 06` at 200
    let mut s: Vec<u8> = (0..300u32).map(|i| (i * 7 % 64) as u8 + 0x80).collect();
    s[100] = 0x58;
    s[101] = 0x01;
    s[200] = 0x43;
    s[201] = 0x06;
    let chunks = plan_chunks(&s).expect("framable");
    let mut at = 0;
    for &(off, len) in &chunks {
        assert_eq!(off, at);
        assert!((1..=DATA_MAX).contains(&len));
        let mut p = vec![5];
        p.extend((off as u16).to_le_bytes());
        p.extend(&s[off..off + len]);
        assert!(
            (0..=255u8).any(|q| stream_hazard(&encode(0x1C, q, &p).unwrap()).is_none()),
            "chunk {off}+{len} can be sent"
        );
        at += len;
    }
    assert_eq!(at, s.len());
    assert!(
        chunks.iter().any(|&(o, _)| o == 101),
        "cut between 58 and 01"
    );
    assert!(
        chunks.iter().any(|&(o, _)| o == 201),
        "cut between 43 and 06"
    );

    // `58 01` at offset 0x157: the cut must start a chunk at 0x158, whose offset bytes are `58 01`
    let mut bad: Vec<u8> = (0..0x200u32).map(|i| (i % 32) as u8 + 0x80).collect();
    bad[0x157] = 0x58;
    bad[0x158] = 0x01;
    assert!(plan_chunks(&bad).is_none());

    // a whole block: random bytes (no 4-byte match, so every encoder's stream is all literals, the 4096 bytes from
    // stream offset 18 on) with `58 01` placed at stream offsets 0x157..0x159. No encoding moves it, so preflight
    // refuses the block before anything is sent
    let mut blk = random(11);
    blk[0x157 - 18] = 0x58;
    blk[0x158 - 18] = 0x01;
    for s in [
        lz4_encode_radio(&blk),
        dm32_proto::lz4::lz4_encode_block(&blk),
    ] {
        assert_eq!(&s[0x157..0x159], &[0x58, 0x01]);
    }
    assert!(matches!(
        preflight(&[(0x3000, &blk)]),
        Err(FastError::Unframable { addr: 0x3000, .. })
    ));
    let r = Radio::new();
    let mut g = guard(&r, codeplug(&[0x3000]));
    assert!(matches!(
        g.preflight(&[(0x3000, &blk, Some(&BLANK))]),
        Err(FastError::Unframable { addr: 0x3000, .. })
    ));
    assert!(
        matches!(g.begin(), Err(FastError::NoPlan)),
        "a refused plan is no plan"
    );
    assert!(r.0.borrow().requests.is_empty(), "nothing went out");
}

/// Every frame the guard sends during a whole session, on blocks rich in hazard pairs, is hazard-free (the fake
/// radio asserts it per frame).
#[test]
fn every_frame_of_a_session_is_hazard_free() {
    let r = Radio::new();
    let addrs: Vec<u32> = vec![0x3000, 0x4000, 0x5000, 0x8000, 0x9000, 0xA000];
    let mut g = guard(&r, codeplug(&addrs));
    let mut blocks = Vec::new();
    for (k, _) in addrs.iter().enumerate() {
        let mut b = records(24, 170, 100 + k as u64);
        for j in (0..BLOCK - 1).step_by(97) {
            b[j] = [0x58, 0x43][j % 2];
            b[j + 1] = [0x01, 0x06][j % 2];
        }
        blocks.push(b);
    }
    let plan: Vec<_> = addrs
        .iter()
        .zip(&blocks)
        .map(|(&a, b)| (a, b, Some(&BLANK)))
        .collect();
    g.preflight(&plan).unwrap();
    g.begin().unwrap();
    for &a in &addrs {
        g.write_block(a).unwrap();
    }
    g.commit().unwrap();
    for (a, b) in addrs.iter().zip(&blocks) {
        assert_eq!(&r.0.borrow().get(*a), b);
    }
}

/// How often a block can't be framed, on random and codeplug-like blocks: printed (run with --nocapture) for the
/// report, and bounded. Two causes: a hazard pair in the block's own CRC-32 (the BLOCK frame carries it; no
/// encoding changes it), or, in every encoding, a hazard pair whose cut must start a DATA at an offset whose own
/// bytes form one (0x158, 0x258, 0x358, 0x643).
#[test]
fn hazard_chunking_statistics() {
    // (blocks, streams with a hazard pair, CRC-32 with one, unframable)
    let mut stats = BTreeMap::<&str, (usize, usize, usize, usize)>::new();
    let mut count = |name: &'static str, b: &[u8; BLOCK]| {
        let s = dm32_proto::lz4::lz4_encode_block(b);
        let has = s.windows(2).any(|w| matches!(w, [0x58, 1..=3] | [0x43, 6]));
        let c = crc32(b).to_le_bytes();
        let crc_has = c.windows(2).any(|w| matches!(w, [0x58, 1..=3] | [0x43, 6]));
        let e = stats.entry(name).or_default();
        e.0 += 1;
        e.1 += usize::from(has);
        e.2 += usize::from(crc_has);
        let bad = preflight(&[(0x3000, b)]).is_err();
        e.3 += usize::from(bad);
        assert!(!bad || crc_has || has, "{name}: refused without a hazard");
    };
    for seed in 0..500u64 {
        count("random", &random(seed));
        count("records24", &records(24, 60 + (seed as usize % 110), seed));
        count("records56", &records(56, 10 + (seed as usize % 63), seed));
        let mut pairs = records(80, 5 + (seed as usize % 46), seed);
        // codeplug data that holds the pairs (6.25 kHz UHF `75 43 06 4x`, BCD IDs `58 01`)
        for j in (0..BLOCK - 1).step_by(61 + (seed as usize % 50)) {
            pairs[j] = [0x58, 0x43][j % 2];
            pairs[j + 1] = [0x01, 0x06][j % 2];
        }
        count("records80+pairs", &pairs);
    }
    let mut total = (0, 0);
    for (k, (n, h, c, u)) in &stats {
        println!(
            "hazard chunking: {k}: {n} blocks, {h} streams with a hazard pair, {c} CRC-32s with one, {u} unframable"
        );
        total.0 += n;
        total.1 += u;
    }
    // unframable only through the CRC-32 (~1.8e-4 per block) or a pair at one of 4 offsets in every encoding
    assert!(
        total.1 * 1000 < total.0,
        "{total:?}: more than 0.1 % unframable"
    );
}

// --- the gap ---

/// Fast frames go out back to back: no 120 ms CPS gap between them (only before the guard's first frame, and after
/// a failure).
#[test]
fn fast_frames_wait_no_cps_gap() {
    let r = Radio::new();
    let mut g = guard(&r, codeplug(&[0x3000, 0x4000]));
    let b = records(56, 60, 4);
    g.preflight(&[(0x3000, &b, Some(&BLANK)), (0x4000, &b, Some(&BLANK))])
        .unwrap();
    let t0 = Instant::now();
    g.begin().unwrap();
    g.write_block(0x3000).unwrap();
    g.write_block(0x4000).unwrap();
    g.commit().unwrap();
    assert!(t0.elapsed() < MIN_WRITE_GAP, "{:?}", t0.elapsed());
}

/// The read-only guard skips the gap only between two CODEPLUG frames: the first one after any other frame (here a
/// VERSION) waits it out, and so does any other frame after a CODEPLUG one.
#[test]
fn read_only_guard_keeps_the_gap_around_other_frames() {
    let sh = Sh::default();
    let mut ro = ReadOnlyGuard::new(sh.clone());
    let version = encode(0x02, 0x41, &[]).unwrap();
    let (_, info) = req(0x42, &[0]);
    let (_, status) = req(0x43, &[8]);
    for f in [&version, &info, &status, &version] {
        ro.write_all(f).unwrap();
    }
    let w = sh.0.borrow().write_times().to_vec();
    assert!(
        w[1] - w[0] >= MIN_WRITE_GAP,
        "the first CODEPLUG frame after another waits"
    );
    assert!(
        w[2] - w[1] < MIN_WRITE_GAP,
        "CODEPLUG after CODEPLUG does not"
    );
    assert!(
        w[3] - w[2] >= MIN_WRITE_GAP,
        "any other frame after CODEPLUG waits"
    );
}

/// COMMIT's answer lost: COMMIT again (repeat-safe, cps-fast.md 3.4); refused STATE as the session ended, STATUS
/// says done.
#[test]
fn lost_commit_answer_is_resent_then_settled_by_status() {
    let r = Radio::new();
    r.drop_answer(7, 1);
    let mut g = guard(&r, codeplug(&[0x3000]));
    let b = records(24, 100, 6);
    g.preflight(&[(0x3000, &b, Some(&BLANK))]).unwrap();
    g.begin().unwrap();
    g.write_block(0x3000).unwrap();
    g.commit().unwrap();
    let ops = r.ops();
    assert_eq!(
        &ops[ops.len() - 3..],
        &[7, 7, 8],
        "COMMIT, COMMIT again, STATUS: {ops:?}"
    );
    assert_eq!(r.0.borrow().commits, 1);
}

/// A verify read after a failed step waits out the fault gap (longer than the radio's 200 ms half-frame time-out)
/// and drains first; reads through `reads` share the guard's seq counter, so they never reuse a recent seq.
#[test]
fn reads_after_a_failure_wait_and_share_the_seq_counter() {
    assert!(FAULT_GAP > Duration::from_millis(200));
    let r = Radio::new();
    r.drop_answer(3, 1);
    r.drop_answer(8, 1); // BEGIN unanswered, and the STATUS that would settle it
    let mut g = guard(&r, codeplug(&[0x3000]));
    g.preflight(&[(0x3000, &records(24, 50, 1), Some(&BLANK))])
        .unwrap();
    assert!(g.begin().is_err());
    let sums = g.reads(|l| fast_sums(l, 0x3000, 1)).unwrap();
    assert_eq!(sums.crcs, vec![BLANK_CRC]);
    let e = r.0.borrow();
    let (t_sums, _) = *e.writes.last().unwrap();
    let (t_prev, _) = e.writes[e.writes.len() - 2];
    assert!(
        t_sums - t_prev >= FAULT_GAP,
        "the read after a failure waited {:?}",
        t_sums - t_prev
    );
    // seqs: every frame the guard and its reads sent has a distinct seq
    let seqs: Vec<u8> = e.frames.iter().map(|f| f[3]).collect();
    let mut uniq = seqs.clone();
    uniq.sort_unstable();
    uniq.dedup();
    assert_eq!(uniq.len(), seqs.len(), "{seqs:02X?}");
}

/// A read through `reads` that fails owes the next frame [`FAULT_GAP`], as the guard's own steps do: the read's own
/// retry waits it out, and so does the guard's next step after a read that failed for good. And the quiet's reset
/// reaches the link's decoder: a half frame a failed step left in it (noise whose header promises a long answer) would
/// otherwise swallow the read's answer.
#[test]
fn read_failure_waits_fault_gap() {
    assert!(
        T < FAULT_GAP,
        "the reply time-out alone must not cover the gap"
    );
    let gap = |w: &[(Instant, usize)], i: usize| w[i].0 - w[i - 1].0;
    // 1. a STATUS through `reads` unanswered once: asked again, after the gap
    let r = Radio::new();
    r.drop_answer(8, 1);
    let mut g = guard(&r, codeplug(&[0x3000]));
    assert_eq!(g.reads(fast_status).unwrap().state, 0);
    assert_eq!(r.ops(), vec![8, 8]);
    let w = r.0.borrow().writes.clone();
    assert!(gap(&w, 1) >= FAULT_GAP, "the retry waited {:?}", gap(&w, 1));
    // 2. a SUMS unanswered on every try: the read fails, and the guard's next frame (BEGIN) waits the gap too
    let r = Radio::new();
    for k in 1..=3 {
        r.drop_answer(1, k);
    }
    let mut g = guard(&r, codeplug(&[0x3000]));
    g.preflight(&[(0x3000, &records(24, 50, 1), Some(&BLANK))])
        .unwrap();
    assert!(matches!(
        g.reads(|l| fast_sums(l, 0x3000, 1)),
        Err(FastError::NoAnswer { op: Op::Sums })
    ));
    g.begin().unwrap();
    assert_eq!(r.ops(), vec![1, 1, 1, 3]);
    let w = r.0.borrow().writes.clone();
    for i in 1..4 {
        assert!(gap(&w, i) >= FAULT_GAP, "frame {i} waited {:?}", gap(&w, i));
    }
    // 3. a failed STATUS leaves the header of a long answer in the decoder: the read after it is answered at once
    let r = Radio::new();
    r.drop_answer(8, 1);
    r.noise(8, 1, &[0xA5, 0x5A, 0x9C, 0x00, 0xE8, 0x03]);
    let mut g = guard(&r, codeplug(&[0x3000]));
    assert!(g.status().is_err());
    assert_eq!(g.reads(fast_status).unwrap().state, 0);
    assert_eq!(r.ops(), vec![8, 8], "the read's first answer was taken");
}

/// The blocks a fast session can't frame go on the X path in the same gated run: the fast guard becomes a stage 4
/// `WriteGuard` with exactly its own purpose (no second permit), only with no session open, after any fault gap.
#[test]
fn into_x_guard_keeps_the_purpose_and_needs_no_session() {
    let r = Radio::new();
    let mut g = guard(&r, codeplug(&[0x3000]));
    g.preflight(&[(0x3000, &records(24, 50, 1), Some(&BLANK))])
        .unwrap();
    g.begin().unwrap();
    // a session open: refused, the guard handed back as it was
    let mut g = match g.into_x_guard() {
        Ok(_) => panic!("converted with a session open"),
        Err(g) => g,
    };
    g.write_block(0x3000).unwrap();
    g.commit().unwrap();
    let mut x = g.into_x_guard().ok().expect("no session: converted");
    // the codeplug purpose: a sector outside the plan's ranges is refused, nothing sent
    let before = r.0.borrow().raw.len();
    assert!(matches!(
        x.prepare(0x4000),
        Err(dm32_proto::guard::GuardError::SectorNotApproved { sector: 0x4000 })
    ));
    assert_eq!(r.0.borrow().raw.len(), before, "nothing sent");
    // the planned sector: X 1 goes out (the fake radio does not answer CPS)
    assert!(x.prepare(0x3000).is_err());
    let raw = r.0.borrow().raw.clone();
    assert_eq!(raw.len(), before + 1);
    assert_eq!(&raw[before][..2], b"X\x01");
    // the database purpose: database pages only
    let area = IddbArea {
        openfw_end_phys: 0xF0_0000,
    };
    let mut x = guard(&r, Purpose::Iddb { area })
        .into_x_guard()
        .ok()
        .expect("no session");
    assert!(matches!(
        x.prepare(0x3000),
        Err(dm32_proto::guard::GuardError::SectorNotApproved { sector: 0x3000 })
    ));
}
