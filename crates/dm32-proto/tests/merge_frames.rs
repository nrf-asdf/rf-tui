//! `cps::merge_frames` and `cps::preflight`: X 2 framing with no byte-stream hazard in any frame, headers included,
//! that carries each run's bytes exactly, at most 255 data bytes a frame (the controller's stage 4 ruling), and matches
//! the web app's framing wherever a run is at most 255 bytes and its framing is already clean.

use dm32_codeplug::fields::{bcd_id_encode, freq_encode};
use dm32_proto::cps::{
    HazardError, MERGE_FRAME_MAX, PreflightError, X_MERGE_MAX, frame_start_ok, merge_frames,
    parse_merge, preflight, stream_hazard, x_merge,
};

const PHYS: u32 = 0x700000;

/// Every frame clean, at most 255 bytes (so its length's high byte is 0), contiguous from `addr`, together exactly
/// `data`.
fn check(addr: u32, data: &[u8], frames: &[Vec<u8>]) {
    let mut at = addr + PHYS;
    let mut got = Vec::new();
    for f in frames {
        assert_eq!(stream_hazard(f), None, "0x{addr:X}: frame {f:02X?}");
        let (a, d) = parse_merge(f).expect("a well-formed X 2");
        assert!(!d.is_empty() && d.len() <= MERGE_FRAME_MAX);
        assert_eq!(f[6], 0, "0x{addr:X}: length high byte");
        assert_eq!(a, at, "0x{addr:X}: frames not contiguous");
        at += d.len() as u32;
        got.extend_from_slice(d);
    }
    assert_eq!(got, data, "0x{addr:X}: frames do not reassemble the run");
}

/// The web app's framing: 1024-byte chunks from the run's start.
fn js(addr: u32, data: &[u8]) -> Vec<Vec<u8>> {
    data.chunks(X_MERGE_MAX)
        .enumerate()
        .map(|(i, c)| x_merge(addr + PHYS + (i * X_MERGE_MAX) as u32, c).unwrap())
        .collect()
}

/// Clean 255-byte chunks from the run's start: what `merge_frames` returns when no hazard forces a split.
fn chunks255(addr: u32, data: &[u8]) -> Vec<Vec<u8>> {
    data.chunks(MERGE_FRAME_MAX)
        .enumerate()
        .map(|(i, c)| x_merge(addr + PHYS + (i * MERGE_FRAME_MAX) as u32, c).unwrap())
        .collect()
}

fn frames(addr: u32, data: &[u8]) -> Vec<Vec<u8>> {
    let f = merge_frames(addr, data).unwrap_or_else(|e| panic!("{e}"));
    check(addr, data, &f);
    f
}

#[test]
fn clean_runs_frame_exactly_as_the_web_app() {
    // the hotspot edit: RX and TX 432.775 MHz, one frame, byte for byte link.js
    let mut hotspot = freq_encode(432_775_000).to_vec();
    hotspot.extend_from_slice(&freq_encode(432_775_000));
    assert_eq!(hotspot, [0x00, 0x75, 0x27, 0x43, 0x00, 0x75, 0x27, 0x43]);
    for addr in [0x8010, 0x80, 0x9B000] {
        assert_eq!(frames(addr, &hotspot), js(addr, &hotspot));
    }
    // a clean run of exactly 255 bytes is still one frame, as JS sends it
    let d = vec![0x11; 255];
    assert_eq!(frames(0x8000, &d), js(0x8000, &d));
    // a whole clean sector: 17 frames of at most 255 bytes, where JS sends four of 1024 (the flash effect is the same)
    let sector = vec![0xFF; 4096];
    let f = frames(0x8000, &sector);
    assert_eq!(f, chunks255(0x8000, &sector));
    assert_eq!(f.len(), 17);
    assert_ne!(f, js(0x8000, &sector));
    assert_eq!(merge_frames(0x8000, &[]).unwrap(), Vec::<Vec<u8>>::new());
}

#[test]
fn the_reviewers_two_refused_frames_now_frame_clean() {
    // 1. a 6.25 kHz UHF frequency: 430.64375 MHz is BCD 43064375, stored `75 43 06 43`
    let mut ch = vec![0x20u8; 16];
    ch.extend_from_slice(&freq_encode(430_643_750));
    ch.extend_from_slice(&freq_encode(440_643_750));
    assert_eq!(&ch[16..20], &[0x75, 0x43, 0x06, 0x43]);
    assert!(js(0x8010, &ch).iter().any(|f| stream_hazard(f).is_some()));
    let f = frames(0x8010, &ch);
    assert!(f.len() >= 2);
    // the pair is split between its bytes: a frame ends on the 43, the next starts on the 06
    let (a1, d1) = parse_merge(&f[1]).unwrap();
    assert_eq!(a1 - PHYS, 0x8010 + 18);
    assert_eq!(d1[0], 0x06);
    // 2. a header: run at 0x8058, 300 bytes: `58 02 00 70 80 58 01 2C`
    let data = vec![0x11u8; 300];
    assert_eq!(
        &js(0x8058, &data)[0][..8],
        &[0x58, 0x02, 0x00, 0x70, 0x80, 0x58, 0x01, 0x2C]
    );
    frames(0x8058, &data);
}

/// The 255-byte cap: a frame's length high byte is always 0, so an `X 2` cut to 7 bytes by a stall (cps_openfw.c
/// :437 underflow: the length is read from `req[6]` and the cleared `req[7]`) merges 0 bytes, never a run of zeros.
#[test]
fn the_255_byte_cap_keeps_every_length_high_byte_zero() {
    for (addr, len) in [
        (0x8000u32, 4096usize),
        (0x9B000, 1024),
        (0x8010, 256),
        (0x21000, 0x1A0),
    ] {
        let d: Vec<u8> = (0..len).map(|i| (i * 7) as u8).collect();
        for f in frames(addr, &d) {
            assert_eq!(f[6], 0, "0x{addr:X}+{len}");
            assert!(f.len() - 8 <= MERGE_FRAME_MAX);
        }
    }
    assert_eq!(MERGE_FRAME_MAX, 255);
    const { assert!(MERGE_FRAME_MAX < X_MERGE_MAX) };
}

#[test]
fn bcd_ids_holding_hazard_pairs() {
    for id in [4306u32, 5801, 5802, 5803, 430_601, 1_234_306, 580_158] {
        let mut d = vec![0u8; 8];
        d.extend_from_slice(&bcd_id_encode(id));
        d.extend_from_slice(&[0xFF; 20]);
        frames(0xE100, &d);
    }
    assert_eq!(bcd_id_encode(4306), [0x00, 0x00, 0x43, 0x06]);
}

#[test]
fn header_hazards_are_framed_around() {
    // a length whose low byte is 58 or 43 against a first data byte that completes a pair
    for (len, first) in [
        (0x158usize, 0x03u8),
        (0x58, 0x01),
        (0x243, 0x06),
        (0x43, 0x06),
    ] {
        let mut d = vec![0x00; len];
        d[0] = first;
        assert!(stream_hazard(&js(0x8000, &d)[0]).is_some());
        frames(0x8000, &d);
    }
    // an address low byte of 58 against a length high byte of 1..3
    let d = vec![0x00; 0x200];
    assert!(stream_hazard(&js(0x8058, &d)[0]).is_some());
    frames(0x8058, &d);
    // a frame that has to start at such an address only because the data forces a split there: refused, named
    let mut d = vec![0x00; 0x20];
    d[0x10] = 0x58;
    d[0x11] = 0x03; // split between them: a frame must start at 0x57F0 + 0x11 = 0x5801, `58 01` in its header
    let e = merge_frames(0x57F0, &d);
    assert_eq!(
        e,
        Err(HazardError {
            run: 0x57F0,
            addr: 0x5801
        })
    );
}

#[test]
fn a_run_starting_at_an_unframeable_address_is_refused_by_preflight() {
    for addr in [0x5801u32, 0x5802, 0x5803, 0x4306, 0xA5801, 0xA4306] {
        let e = merge_frames(addr, &[0x00; 4]).unwrap_err();
        assert_eq!(e, HazardError { run: addr, addr });
    }
    let good: &[u8] = &[0; 4];
    assert!(preflight(&[(0x8000, good), (0x9000, good)]).is_ok());
    let e = preflight(&[(0x8000, good), (0x4306, good)]).unwrap_err();
    assert_eq!(
        e,
        PreflightError::Hazard(HazardError {
            run: 0x4306,
            addr: 0x4306
        })
    );
    // the message says where, and what the user can do
    let m = e.to_string();
    assert!(
        m.contains("can't be sent safely over the CPS shim at 0x04306"),
        "{m}"
    );
    assert!(m.contains("Change the value, or report it"), "{m}");
}

#[test]
fn frame_start_ok_is_exactly_the_clean_address_set() {
    for addr in [0x5801u32, 0x5802, 0x5803, 0x4306, 0xA5801, 0xA4306, 0x15803] {
        assert!(!frame_start_ok(addr), "0x{addr:X}");
    }
    for addr in [
        0x5800u32, 0x5804, 0x4305, 0x4307, 0x8000, 0x8058, 0x80, 0x9B000,
    ] {
        assert!(frame_start_ok(addr), "0x{addr:X}");
    }
    // agrees with the chunker: a run can start exactly where frame_start_ok says
    for low in 0..=0xFFFFu32 {
        let addr = 0x10000 + low;
        assert_eq!(
            merge_frames(addr, &[0x00]).is_ok(),
            frame_start_ok(addr),
            "0x{addr:X}"
        );
    }
}

#[test]
fn preflight_refuses_a_run_that_crosses_a_sector() {
    let d = [0u8; 0x20];
    assert_eq!(
        preflight(&[(0x8FF0, &d)]),
        Err(PreflightError::CrossesSector {
            addr: 0x8FF0,
            len: 0x20
        })
    );
    // a run that ends exactly at a sector's end is fine, as is one starting at the next
    assert!(preflight(&[(0x8FE0, &d), (0x9000, &d)]).is_ok());
    assert!(preflight(&[(0x8000, &[0u8; 4096][..])]).is_ok());
    assert!(preflight(&[(0x8001, &[0u8; 4096][..])]).is_err());
}

#[test]
fn a_pair_is_split_between_its_bytes_and_lone_58_or_43_endings_avoided() {
    let mut d = vec![0x00u8; 100];
    d[40] = 0x43;
    d[41] = 0x06;
    let f = frames(0x8000, &d);
    assert_eq!(f.len(), 2);
    assert_eq!(
        *f[0].last().unwrap(),
        0x43,
        "the split falls inside the pair"
    );
    // 1100 bytes of 58 with `58 03` at 40: the first frame must end on the forced 58 (41 bytes), and the other 1059
    // need five frames of at most 255; of their boundaries, one is put on the only byte that is not a lone 58 or 43
    let mut d = vec![0x58u8; 1100];
    d[41] = 0x03;
    d[500] = 0x00;
    let f = frames(0x8000, &d);
    assert_eq!(f.len(), 6);
    assert_eq!(parse_merge(&f[0]).unwrap().1.len(), 41);
    assert_eq!(f.iter().filter(|f| *f.last().unwrap() == 0x00).count(), 1);
    let d = vec![0x58u8; 2000]; // 58 58 .. holds no hazard pair: plain 255-byte chunks
    assert_eq!(frames(0x8000, &d), chunks255(0x8000, &d));
}

/// xorshift64*: deterministic, no dependency.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[test]
fn property_random_key_like_runs_frame_clean_or_name_an_unframeable_address() {
    let mut r = Rng(0x0D32_5EED_1234_5678);
    let regions = dm32_codeplug::image::EDITOR_REGIONS;
    let (mut ok, mut split, mut refused) = (0, 0, 0);
    for _ in 0..400 {
        let (ra, rb) = regions[r.below(regions.len() as u64) as usize];
        let addr = ra as u32 + r.below((rb - ra) as u64) as u32;
        let room = 4096 - addr % 4096;
        let len = 1 + r.below(u64::from(room.min((rb as u32) - addr))) as usize;
        // key-like bytes, with hazard bytes over-represented
        let data: Vec<u8> = (0..len)
            .map(|_| match r.below(8) {
                0 => 0x58,
                1 => 0x43,
                2 => [0x01, 0x02, 0x03, 0x06][r.below(4) as usize],
                _ => r.next() as u8,
            })
            .collect();
        match merge_frames(addr, &data) {
            Ok(f) => {
                check(addr, &data, &f);
                if f != js(addr, &data) {
                    split += 1;
                }
                ok += 1;
                assert!(preflight(&[(addr, &data)]).is_ok());
            }
            Err(e) => {
                assert_eq!(e.run, addr);
                assert!(
                    matches!(e.addr & 0xFFFF, 0x5801..=0x5803 | 0x4306),
                    "0x{addr:X}+{len}: refused at 0x{:X}, which a frame could start at",
                    e.addr
                );
                assert!(preflight(&[(addr, &data)]).is_err());
                refused += 1;
            }
        }
    }
    assert!(
        ok > 380 && split > 60,
        "ok {ok}, split {split}, refused {refused}"
    );
}
