//! `cps::make_framable`: the Rust-only post-pass over the web-app-equal plan. A run whose start address cannot start an
//! `X 2` frame (`frame_start_ok`) is extended backward over unchanged bytes of `want` (which equal `have`'s) until its
//! start can, so flash ends up identical and `preflight` no longer refuses the start. It never crosses a 4 KB sector,
//! a region edge or KEEP_OUT, nor reaches the run before it.
use dm32_codeplug::image::Image;
use dm32_codeplug::plan::{PlanOpts, Run, plan, write_ranges};
use dm32_proto::cps::{
    PreflightError, frame_start_ok, make_framable, make_framable_with, preflight,
};
use serde_json::Value;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const CASES: &str = include_str!("../../../conformance/codeplug/plan-cases.json");
const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

fn check(runs: &[Run]) -> Result<(), PreflightError> {
    let v: Vec<(u32, &[u8])> = runs.iter().map(|r| (r.addr, r.bytes.as_slice())).collect();
    preflight(&v)
}

/// `have` with the runs applied.
fn apply(have: &Image, runs: &[Run]) -> Vec<u8> {
    let mut b = have.bytes().to_vec();
    for r in runs {
        b[r.addr as usize..r.addr as usize + r.bytes.len()].copy_from_slice(&r.bytes);
    }
    b
}

fn flipped(addrs: &[usize]) -> (Image, Image) {
    let have = Image::from_bytes(CORPUS);
    let mut want = have.clone();
    for &a in addrs {
        want.bytes_mut()[a] ^= 0x55;
    }
    (have, want)
}

#[test]
fn a_run_at_a_hazard_address_is_refused_before_and_framable_after() {
    for (start, back) in [
        (0x5801, 1),
        (0x5802, 2),
        (0x5803, 3),
        (0x4306, 1),
        (0xA5801, 1),
        (0xA4306, 1),
    ] {
        let (have, want) = flipped(&[start, start + 1]);
        let js = plan(&have, &want, &PlanOpts::default());
        assert_eq!(js.len(), 1);
        assert_eq!(js[0].addr as usize, start);
        assert!(!frame_start_ok(js[0].addr), "{start:#x}");
        assert!(
            matches!(check(&js), Err(PreflightError::Hazard(h)) if h.addr == js[0].addr),
            "{start:#x}"
        );

        let fixed = make_framable(&js, &have);
        assert_eq!(fixed.len(), 1);
        assert_eq!(fixed[0].addr as usize, start - back, "{start:#x}");
        assert_eq!(fixed[0].bytes.len(), js[0].bytes.len() + back);
        assert!(frame_start_ok(fixed[0].addr));
        // the bytes in front are want's, which are have's there: flash is the same
        assert_eq!(&fixed[0].bytes[..back], &have.bytes()[start - back..start]);
        assert_eq!(apply(&have, &fixed), apply(&have, &js));
        assert_eq!(check(&fixed), Ok(()), "{start:#x}");
    }
}

#[test]
fn runs_that_can_start_a_frame_are_returned_unchanged() {
    let (have, want) = flipped(&[0x3790, 0x7700, 0x7720, 0x4000]);
    let js = plan(&have, &want, &PlanOpts::default());
    assert_eq!(make_framable(&js, &have), js);
    assert!(make_framable(&[], &have).is_empty());
}

#[test]
fn a_run_with_a_previous_run_ending_at_its_start_is_left_for_preflight() {
    // not reachable from plan() (runs sit 16 or more apart inside a sector), but the pass must not overwrite a
    // neighbour: it leaves the run, and preflight refuses it
    let (have, want) = flipped(&[0x5801]);
    let first = Run {
        addr: 0x57F0,
        bytes: want.bytes()[0x57F0..0x5801].to_vec(),
    };
    let second = Run {
        addr: 0x5801,
        bytes: vec![want.bytes()[0x5801]],
    };
    let out = make_framable(&[first.clone(), second.clone()], &have);
    assert_eq!(out, vec![first, second]);
    assert!(matches!(check(&out), Err(PreflightError::Hazard(h)) if h.addr == 0x5801));
    let _ = have;
}

#[test]
fn the_pass_stops_at_a_sector_a_region_edge_and_keep_out() {
    let (want, _) = flipped(&[]);
    let run = |addr: u32| Run {
        addr,
        bytes: vec![0x11, 0x22],
    };
    // a test seam: every address but the first of a sector, of a region, or past KEEP_OUT is "bad", so the pass
    // walks back until something stops it
    let bad_everywhere = |_: u32| false;
    for (start, stops_at) in [
        (0x5003u32, 0x5000u32), // the sector's start, inside the region 0x80..0x604B
        (0x7503, 0x7500),       // a region's start, mid-sector
        (0xE00C, 0xE000),       // a sector and a region start
    ] {
        let out = make_framable_with(&[run(start)], &want, bad_everywhere);
        assert_eq!(out[0].addr, stops_at, "{start:#x}");
        assert_eq!(out[0].bytes.len(), (start - stops_at) as usize + 2);
        assert_eq!(&out[0].bytes[(start - stops_at) as usize..], &[0x11, 0x22]);
    }
    // the first region starts at 0x80, mid-sector
    let out = make_framable_with(&[run(0x83)], &want, bad_everywhere);
    assert_eq!(out[0].addr, 0x80);
    // KEEP_OUT 0x604B..0x6060 is never covered: a run right after it (not one plan() makes, but the pass must hold)
    // does not walk back into it, nor does a run outside every region move at all
    for start in [0x6060u32, 0x6062] {
        let r = Run {
            addr: start,
            bytes: vec![1],
        };
        assert_eq!(
            make_framable_with(std::slice::from_ref(&r), &want, bad_everywhere),
            vec![r]
        );
    }
    // and one that ends at its edge extends up to it, no further
    let out = make_framable_with(
        &[Run {
            addr: 0x604A,
            bytes: vec![1],
        }],
        &want,
        |a| a == 0x6040,
    );
    assert_eq!((out[0].addr, out[0].end()), (0x6040, 0x604B));
    // the pass never walks into a sector below
    let out = make_framable_with(&[run(0x8000)], &want, bad_everywhere);
    assert_eq!(out[0].addr, 0x8000);
}

// ---- property tests ----

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Random edits, many starting at or just before an address that cannot start a frame, and some holding a hazard pair
/// inside their data (so `preflight` still refuses for a split the data forces).
fn random_pair(rng: &mut Rng) -> (Image, Image) {
    let have = Image::from_bytes(CORPUS);
    let mut want = have.clone();
    let hot = [
        0x5801usize,
        0x5802,
        0x5803,
        0x4306,
        0xA5801,
        0xA4306,
        0x7F,
        0x80,
        0x7500,
        0xE000,
        0x3FFF,
    ];
    for _ in 0..1 + rng.below(6) {
        let at = match rng.below(3) {
            0 => hot[rng.below(hot.len())] - rng.below(2),
            1 => [
                0x80 + rng.below(0x5FE0),
                0x7500 + rng.below(0x3B00),
                0xE000 + rng.below(0x1000),
                0x20000 + rng.below(0x11A0),
                0x9B000 + rng.below(0x3E60),
            ][rng.below(5)],
            _ => 0x5800 + rng.below(8),
        };
        let len = [1, 2, 5, 40, 3000][rng.below(5)];
        for i in 0..len {
            if let Some(b) = want.bytes_mut().get_mut(at + i) {
                *b = match rng.below(12) {
                    0 => 0x58, // sprinkles hazard pairs (58 01, 58 02 ...) into the data
                    1 => 0x01,
                    2 => 0x43,
                    _ => rng.next() as u8,
                };
            }
        }
    }
    // a hazard pair whose second byte sits at an address no frame can start at: the split it forces is unframable
    if rng.below(3) == 0 {
        let (a, b, at) = [
            (0x58, 0x01, 0x5801),
            (0x58, 0x02, 0x5802),
            (0x58, 0x03, 0x5803),
            (0x43, 0x06, 0x4306),
            (0x58, 0x01, 0xA5801),
        ][rng.below(5)];
        let w = want.bytes_mut();
        for b in &mut w[at - 3..at] {
            *b ^= 0x5A;
        }
        w[at - 1] = a;
        w[at] = b;
    }
    (have, want)
}

#[test]
fn random_plans_stay_the_same_flash_and_every_start_can_frame() {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    let ranges = write_ranges();
    let (mut extended, mut forced) = (0, 0);
    for round in 0..250 {
        let (have, want) = random_pair(&mut rng);
        let opts = PlanOpts {
            keep_identity: round % 3 == 0,
        };
        let js = plan(&have, &want, &opts);
        let fixed = make_framable(&js, &have);

        assert_eq!(fixed.len(), js.len(), "round {round}");
        // the same flash
        assert_eq!(apply(&have, &fixed), apply(&have, &js), "round {round}");
        let mut prev_end = 0;
        for (f, j) in fixed.iter().zip(&js) {
            // a run only grows at its front, by want's own (unchanged) bytes
            let back = (j.addr - f.addr) as usize;
            assert_eq!(&f.bytes[back..], &j.bytes[..], "round {round}");
            assert_eq!(
                &f.bytes[..back],
                &have.bytes()[f.addr as usize..j.addr as usize],
                "round {round}"
            );
            assert!(back <= 3, "round {round}: extended {back}");
            extended += (back > 0) as usize;
            // still one sector, inside one write range (so never KEEP_OUT or outside a region), after the last run
            assert_eq!(f.addr / 4096, (f.end() - 1) / 4096, "round {round}");
            assert!(
                ranges
                    .iter()
                    .any(|&(s, e)| f.addr as usize >= s && f.end() as usize <= e),
                "round {round}: {:#x}",
                f.addr
            );
            assert!(f.addr >= prev_end, "round {round}");
            prev_end = f.end();
            // the start can frame
            assert!(frame_start_ok(f.addr), "round {round}: {:#x}", f.addr);
        }
        // preflight accepts the plan, except runs with a forced split inside their data
        for f in &fixed {
            match check(std::slice::from_ref(f)) {
                Ok(()) => {}
                Err(PreflightError::Hazard(h)) => {
                    forced += 1;
                    assert_ne!(
                        h.addr, f.addr,
                        "round {round}: a start the pass should have fixed"
                    );
                    assert!(h.addr > f.addr && h.addr < f.end(), "round {round}");
                }
                Err(e) => panic!("round {round}: {e}"),
            }
        }
    }
    // the generator really exercises both
    assert!(extended > 50, "only {extended} extended runs");
    assert!(forced > 20, "only {forced} forced splits");
}

fn case_images(name: &str) -> (Image, Image, PlanOpts) {
    let all: Value = serde_json::from_str(CASES).unwrap();
    let c = all["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no case {name}"));
    let base = Image::from_bytes(CORPUS);
    let patch = |p: &Value| {
        let mut img = base.clone();
        for r in p.as_array().unwrap() {
            let off = r[0].as_u64().unwrap() as usize;
            let s = r[1].as_str().unwrap();
            for i in 0..s.len() / 2 {
                img.bytes_mut()[off + i] = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap();
            }
        }
        img
    };
    let opts = PlanOpts {
        keep_identity: c["opts"]["keep_identity"].as_bool().unwrap(),
    };
    (patch(&c["have_patch"]), patch(&c["want_patch"]), opts)
}

#[test]
fn the_real_hotspot_edit_plans_six_bytes_and_the_post_pass_is_a_no_op() {
    // 438.600 -> 432.775 MHz: the first and last frequency bytes are equal, so the plan starts at record+0x11
    for (name, addr, bytes) in [
        (
            "hotspot_real_438600",
            0x37A1u32,
            vec![0x75, 0x27, 0x43, 0x00, 0x75, 0x27],
        ),
        ("hotspot_real_rx_only", 0x37A1, vec![0x75, 0x27]),
        ("hotspot_real_tx_only", 0x37A5, vec![0x75, 0x27]),
    ] {
        let (have, want, opts) = case_images(name);
        let runs = plan(&have, &want, &opts);
        assert_eq!(runs, vec![Run { addr, bytes }], "{name}");
        assert_eq!(check(&runs), Ok(()), "{name}");
        let fixed = make_framable(&runs, &have);
        assert_eq!(
            fixed, runs,
            "{name}: the post-pass must not touch a frequency run"
        );
        assert_eq!(check(&fixed), Ok(()), "{name}");
    }
}

#[test]
fn a_channel_record_across_a_sector_is_split_and_preflights() {
    for (name, boundary) in [
        ("straddle_channel_194", 0x9C000u32),
        ("straddle_channel_39", 0x4000),
    ] {
        let (have, want, opts) = case_images(name);
        let runs = plan(&have, &want, &opts);
        assert!(
            runs.iter().any(|r| r.addr < boundary) && runs.iter().any(|r| r.end() > boundary),
            "{name}"
        );
        assert!(
            runs.iter().all(|r| r.addr / 4096 == (r.end() - 1) / 4096),
            "{name}"
        );
        let fixed = make_framable(&runs, &have);
        assert_eq!(apply(&have, &fixed), apply(&have, &runs), "{name}");
        assert_eq!(check(&fixed), Ok(()), "{name}");
    }
}

#[test]
fn keep_identity_prepends_the_radios_bytes_not_the_files() {
    // want's identity (0xE0..0xEC) differs from have's; with keep_identity the plan treats those bytes as have's. A
    // run at 0xED that the (seam) start test refuses extends back over them: it must carry have's bytes
    let have = Image::from_bytes(CORPUS);
    let mut want = have.clone();
    for b in &mut want.bytes_mut()[0xE0..0xEC] {
        *b ^= 0x77;
    }
    want.bytes_mut()[0xED] ^= 0x55;
    let opts = PlanOpts {
        keep_identity: true,
    };
    let runs = plan(&have, &want, &opts);
    assert_eq!(
        runs.iter()
            .map(|r| (r.addr, r.bytes.len()))
            .collect::<Vec<_>>(),
        vec![(0xED, 1)]
    );
    let fixed = make_framable_with(&runs, &have, |a| a < 0xE8);
    assert_eq!(fixed[0].addr, 0xE7);
    assert_eq!(&fixed[0].bytes[..6], &have.bytes()[0xE7..0xED]);
    assert_ne!(
        &fixed[0].bytes[1..6],
        &want.bytes()[0xE8..0xED],
        "the file's identity must not reach the radio"
    );
    // the same flash as the plan itself
    assert_eq!(apply(&have, &fixed), apply(&have, &runs));
}

#[test]
fn the_hotspot_frequency_edit_passes_preflight_with_nothing_extended() {
    let all: Value = serde_json::from_str(CASES).unwrap();
    let c = all["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "hotspot_freq_only")
        .unwrap();
    let base = Image::from_bytes(CORPUS);
    let patch = |p: &Value| {
        let mut img = base.clone();
        for r in p.as_array().unwrap() {
            let off = r[0].as_u64().unwrap() as usize;
            let s = r[1].as_str().unwrap();
            for i in 0..s.len() / 2 {
                img.bytes_mut()[off + i] = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap();
            }
        }
        img
    };
    let (have, want) = (patch(&c["have_patch"]), patch(&c["want_patch"]));
    let runs = plan(&have, &want, &PlanOpts::default());
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].addr, 0x37A0);
    assert_eq!(
        runs[0].bytes,
        [0x00, 0x75, 0x27, 0x43, 0x00, 0x75, 0x27, 0x43]
    );
    assert_eq!(check(&runs), Ok(()));
    assert_eq!(make_framable(&runs, &have), runs);
    let _ = MODES;
}
