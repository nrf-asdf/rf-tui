//! The write planner (stage 4 Task 3): `plan(have, want, opts)` must equal the web app's plan (transport.js
//! `changes` over `writeRanges`, with `keepIdentity`) for the same images. The cases are conformance/plan-cases.json,
//! made by the web app's own planner functions (conformance/plan-cases.mjs, via regen.sh): never edit a golden.
//!
//! The corpora hold fake data only.
use dm32_codeplug::image::{EDITOR_REGIONS, Image, KEEP_OUT};
use dm32_codeplug::plan::{PlanOpts, Run, plan, sectors, write_ranges};
use serde_json::Value;

const CASES: &str = include_str!("../../../conformance/codeplug/plan-cases.json");
const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn patched(base: &Image, patch: &Value) -> Image {
    let mut img = base.clone();
    for r in patch.as_array().unwrap() {
        let (off, d) = (
            r[0].as_u64().unwrap() as usize,
            unhex(r[1].as_str().unwrap()),
        );
        img.bytes_mut()[off..off + d.len()].copy_from_slice(&d);
    }
    img
}

fn base_of(name: &str) -> Image {
    match name {
        "blank" => Image::blank(),
        "corpus" => Image::from_bytes(CORPUS),
        "modes-corpus" => Image::from_bytes(MODES),
        n => panic!("unknown base {n}"),
    }
}

fn cases() -> Vec<Value> {
    let all: Value = serde_json::from_str(CASES).unwrap();
    all["cases"].as_array().unwrap().clone()
}

/// A case's images and options.
fn load(c: &Value) -> (Image, Image, PlanOpts) {
    let base = base_of(c["base"].as_str().unwrap());
    (
        patched(&base, &c["have_patch"]),
        patched(&base, &c["want_patch"]),
        PlanOpts {
            keep_identity: c["opts"]["keep_identity"].as_bool().unwrap(),
        },
    )
}

fn golden_runs(c: &Value) -> Vec<(u32, String)> {
    c["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r[0].as_u64().unwrap() as u32,
                r[1].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn as_pairs(runs: &[Run]) -> Vec<(u32, String)> {
    runs.iter().map(|r| (r.addr, hex(&r.bytes))).collect()
}

#[test]
fn every_golden_case_plans_exactly_as_the_web_app_did() {
    let cs = cases();
    assert!(cs.len() >= 60, "the golden has {} cases", cs.len());
    for c in &cs {
        let (have, want, opts) = load(c);
        let got = plan(&have, &want, &opts);
        assert_eq!(
            as_pairs(&got),
            golden_runs(c),
            "case {}",
            c["name"].as_str().unwrap()
        );
    }
}

#[test]
fn the_goldens_cover_every_planner_boundary() {
    // a golden that stopped exercising a boundary would let a mutation of it through
    let cs = cases();
    let get = |n: &str| {
        cs.iter()
            .find(|c| c["name"] == n)
            .unwrap_or_else(|| panic!("no case {n}"))
            .clone()
    };
    assert!(golden_runs(&get("identical")).is_empty());
    assert_eq!(golden_runs(&get("gap_offset_16")).len(), 1);
    assert_eq!(golden_runs(&get("gap_offset_17")).len(), 2);
    assert_eq!(golden_runs(&get("cross_0x4000")).len(), 2);
    assert!(golden_runs(&get("keep_out_inside")).is_empty());
    assert!(!golden_runs(&get("identity_off")).is_empty());
    assert!(golden_runs(&get("identity_on")).is_empty());
}

#[test]
fn a_frequency_only_edit_of_the_hotspot_channel_is_one_run_of_eight_bytes() {
    let cs = cases();
    let c = cs
        .iter()
        .find(|c| c["name"] == "hotspot_freq_only")
        .unwrap();
    let (have, want, opts) = load(c);
    // channel 1 (bank 0 at 0x3790, frequencies at 0x37A0) at 432.775 MHz, receive and transmit
    assert_eq!(
        &want.bytes()[0x37A0..0x37A8],
        &[0x00, 0x75, 0x27, 0x43, 0x00, 0x75, 0x27, 0x43]
    );
    let got = plan(&have, &want, &opts);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].addr, 0x37A0);
    assert_eq!(
        got[0].bytes,
        [0x00, 0x75, 0x27, 0x43, 0x00, 0x75, 0x27, 0x43]
    );
    assert_eq!(sectors(&got), vec![0x3000]);
}

#[test]
fn sectors_lists_each_touched_sector_once_in_order() {
    let r = |addr: u32, n: usize| Run {
        addr,
        bytes: vec![0; n],
    };
    assert!(sectors(&[]).is_empty());
    assert_eq!(
        sectors(&[r(0x3FFE, 2), r(0x4000, 3), r(0x4800, 1), r(0x9000, 1)]),
        vec![0x3000, 0x4000, 0x9000]
    );
}

#[test]
fn write_ranges_cut_keep_out_out_of_the_editor_regions() {
    assert_eq!(
        write_ranges(),
        vec![
            (0x80, 0x604B),
            (0x7500, 0xB000),
            (0xE000, 0xF000),
            (0x20000, 0x211A0),
            (0x9B000, 0xAEE60),
        ]
    );
    assert_eq!(KEEP_OUT, [(0x604B, 0x6060)]);
    assert_eq!(EDITOR_REGIONS.len(), 5);
}

// ---- properties over random have/want pairs ----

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

/// A random edit: a handful of clusters of changed bytes anywhere in the image, many near the regions' edges.
fn random_pair(rng: &mut Rng) -> (Image, Image) {
    let have = Image::from_bytes(CORPUS);
    let mut want = have.clone();
    let edges = [
        0x7F, 0x80, 0x604A, 0x604B, 0x6060, 0x74FF, 0x7500, 0xAFFF, 0xB000, 0xDFFF, 0xE000, 0xEFFF,
        0xF000, 0x20000, 0x211A0, 0x9B000, 0xAEE5F, 0xAEE60, 0x3FFF, 0x4000, 0xE0, 0x7540,
    ];
    for _ in 0..1 + rng.below(8) {
        let at = if rng.below(3) == 0 {
            edges[rng.below(edges.len())]
        } else {
            [
                0x80 + rng.below(0x5FE0),
                0x7500 + rng.below(0x3B00),
                0xE000 + rng.below(0x1000),
                0x20000 + rng.below(0x11A0),
                0x9B000 + rng.below(0x3E60),
            ][rng.below(5)]
        };
        let len = 1 + [1, 3, 20, 40, 300, 5000][rng.below(6)];
        let start = at.saturating_sub(len / 2);
        for i in 0..len {
            if let Some(b) = want.bytes_mut().get_mut(start + i) {
                *b ^= 1 + rng.below(255) as u8;
            }
        }
    }
    (have, want)
}

/// `have` with the runs applied.
fn apply(have: &Image, runs: &[Run]) -> Vec<u8> {
    let mut b = have.bytes().to_vec();
    for r in runs {
        b[r.addr as usize..r.addr as usize + r.bytes.len()].copy_from_slice(&r.bytes);
    }
    b
}

fn in_write_ranges(a: usize) -> bool {
    write_ranges().iter().any(|&(s, e)| a >= s && a < e)
}

#[test]
fn random_plans_obey_the_planner_contract() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for round in 0..400 {
        let (have, want) = random_pair(&mut rng);
        let opts = PlanOpts {
            keep_identity: round % 2 == 0,
        };
        let runs = plan(&have, &want, &opts);
        let mut prev_end = 0u32;
        for r in &runs {
            assert!(!r.bytes.is_empty());
            // one sector each
            assert_eq!(
                r.addr / 4096,
                (r.addr + r.bytes.len() as u32 - 1) / 4096,
                "round {round}"
            );
            // inside the write ranges (never KEEP_OUT, never outside a region), in order, apart
            assert!(
                (r.addr as usize..r.addr as usize + r.bytes.len()).all(in_write_ranges),
                "round {round} run {:#x}",
                r.addr
            );
            assert!(
                r.addr >= prev_end,
                "round {round}: runs overlap or are out of order"
            );
            prev_end = r.addr + r.bytes.len() as u32;
            // a run starts and ends on a changed byte
            let (a, e) = (r.addr as usize, r.addr as usize + r.bytes.len());
            assert_ne!(have.bytes()[a], r.bytes[0]);
            assert_ne!(have.bytes()[e - 1], r.bytes[r.bytes.len() - 1]);
        }
        // applying the runs makes the radio hold want, in every writable byte (identity kept from have when asked)
        let after = apply(&have, &runs);
        let mut at = 0;
        for (s, e) in write_ranges() {
            assert_eq!(
                &after[at..s],
                &have.bytes()[at..s],
                "round {round}: bytes outside the regions changed"
            );
            #[allow(clippy::needless_range_loop)]
            for a in s..e {
                let id = opts.keep_identity
                    && ((0xE0..0xEC).contains(&a) || (0x7540..0x7560).contains(&a));
                let expect = if id { have.bytes()[a] } else { want.bytes()[a] };
                assert_eq!(after[a], expect, "round {round} byte {a:#x}");
            }
            at = e;
        }
        assert_eq!(
            &after[at..],
            &have.bytes()[at..],
            "round {round}: bytes after the regions changed"
        );
        // the runs are 16 or more unchanged bytes apart, unless a sector or a range edge separates them
        for w in runs.windows(2) {
            let (end, next) = (w[0].addr as usize + w[0].bytes.len(), w[1].addr as usize);
            if (end - 1) / 4096 == next / 4096
                && in_write_ranges(end)
                && (end..next).all(in_write_ranges)
            {
                assert!(
                    next - end >= 16,
                    "round {round}: {:#x}..{:#x} merged too little",
                    end,
                    next
                );
            }
        }
    }
}
