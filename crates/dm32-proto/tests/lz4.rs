//! The fast codeplug protocol's CRC-32 and LZ4 block codec (`dm32_proto::lz4`, cps-fast.md 4 and 5) against the
//! radio's rules: known CRC vectors and the blank block's; round trips on synthetic codeplug-like blocks; every
//! decoder refusal of `core/cps/cps_lz4.c`, one test each; and, through `conformance/lz4-oracle.sh` (the firmware
//! tree at UPSTREAM.lock's `[radiofoundry]` commit, staged from the commit), cross-checks against the radio's own C
//! codec compiled here and against the Python codec of `stub/stubtool.py` / `tools/cps_fast.py`. The oracle tests skip
//! with a message when the tree, `cc` or `python3` isn't there or isn't pinned. SYNTHETIC blocks only.

use dm32_proto::lz4::{
    BLANK_CRC, BLOCK, Lz4Error, Lz4Stream, MAX_STREAM, crc32, lz4_decode_block, lz4_encode_block,
    lz4_encode_radio,
};
use std::path::PathBuf;
use std::process::{Command, Stdio};

// --- synthetic blocks ---

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn byte(&mut self) -> u8 {
        (self.next() >> 56) as u8
    }
}

/// Records of `size` bytes as a codeplug holds them: a name (ASCII, space-padded), a number, frequencies that differ
/// in a digit or two, flag bytes mostly the same, then 0xFF padding after `count` records.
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
        for x in rec.iter_mut().take(16.min(size)).skip(n) {
            *x = b' ';
        }
        if size >= 24 {
            rec[16..20].copy_from_slice(&(43_812_500u32 + 1250 * (k as u32 % 9)).to_le_bytes());
            rec[20] = (k % 3) as u8;
            rec[21] = 0x40 | (k % 2) as u8;
            rec[22] = r.byte() & 0x03;
            rec[23] = 0x01;
        }
        if size >= 56 {
            rec[24..28].copy_from_slice(&(44_312_500u32 + 1250 * (k as u32 % 9)).to_le_bytes());
            rec[28..32].copy_from_slice(&(k as u32 + 1).to_le_bytes());
            rec[40..56].fill(0xFF);
        }
        if size >= 80 {
            rec[56..60].copy_from_slice(&(2_300_000u32 + k as u32).to_le_bytes());
            rec[64] = r.byte();
        }
    }
    b
}

fn random(seed: u64) -> [u8; BLOCK] {
    let mut r = Rng(seed);
    let mut b = [0u8; BLOCK];
    b.iter_mut().for_each(|x| *x = r.byte());
    b
}

/// The synthetic set: codeplug-like blocks and the corner shapes, named
fn blocks() -> Vec<(&'static str, [u8; BLOCK])> {
    let mut v = vec![
        ("all-ff", [0xFF; BLOCK]),
        ("all-00", [0x00; BLOCK]),
        ("random", random(1)),
        ("rec24-full", records(24, 170, 2)),
        ("rec56-full", records(56, 73, 3)),
        ("rec80-full", records(80, 51, 4)),
        ("rec24-half", records(24, 80, 5)),
        ("rec56-3", records(56, 3, 6)),
        ("rec80-20", records(80, 20, 7)),
    ];
    let mut runs = [0u8; BLOCK];
    runs.iter_mut()
        .enumerate()
        .for_each(|(i, x)| *x = (i / 300) as u8);
    v.push(("runs-300", runs));
    let mut period = [0u8; BLOCK];
    period
        .iter_mut()
        .enumerate()
        .for_each(|(i, x)| *x = (i % 7) as u8);
    v.push(("period-7", period));
    let mut padded = random(8);
    padded[1000..3000].fill(0xFF);
    v.push(("random-ff-pad", padded));
    let mut tail = [0xFFu8; BLOCK];
    tail[4090..].copy_from_slice(b"abcdef");
    v.push(("ff-then-tail", tail));
    let mut mixed = records(56, 40, 9);
    mixed[2400..2600].copy_from_slice(&random(10)[..200]);
    v.push(("rec56-noise", mixed));
    v
}

// --- the radio's end rules, checked apart from the decoder ---

/// Walk a stream: every match must start at least 12 bytes before the end of the block and end at least 5 before it
fn end_rules_hold(s: &[u8]) -> bool {
    let (mut i, mut o) = (0usize, 0usize);
    loop {
        let tok = s[i];
        i += 1;
        let mut lit = (tok >> 4) as usize;
        if lit == 15 {
            loop {
                let b = s[i];
                i += 1;
                lit += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        i += lit;
        o += lit;
        if i == s.len() {
            return o == BLOCK;
        }
        i += 2;
        let mut ml = (tok & 15) as usize;
        if ml == 15 {
            loop {
                let b = s[i];
                i += 1;
                ml += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        ml += 4;
        if o + 12 > BLOCK || o + ml + 5 > BLOCK {
            return false;
        }
        o += ml;
    }
}

/// The property set: `count` seeded blocks of mixed shapes (random, low-entropy alphabets, 0xFF with noise, copies of
/// random spans, constant tails of 0..=39 bytes, periodic data up to the end), to hold the end rules and round trips
/// beyond the fixed set
fn property_blocks(count: usize) -> Vec<[u8; BLOCK]> {
    let mut r = Rng(0x5EED_1234);
    (0..count)
        .map(|k| {
            let mut b = [0u8; BLOCK];
            match k % 6 {
                0 => b.iter_mut().for_each(|x| *x = r.byte()),
                1 => {
                    let alpha = 1 + (r.next() % 4) as u8;
                    b.iter_mut().for_each(|x| *x = r.byte() % alpha);
                }
                2 => {
                    b.fill(0xFF);
                    for _ in 0..(r.next() % 64) {
                        let i = (r.next() % BLOCK as u64) as usize;
                        b[i] = r.byte();
                    }
                }
                3 => {
                    b.iter_mut().for_each(|x| *x = r.byte());
                    for _ in 0..(1 + r.next() % 40) {
                        let len = 4 + (r.next() % 200) as usize;
                        let from = (r.next() % (BLOCK - len) as u64) as usize;
                        let to = (r.next() % (BLOCK - len) as u64) as usize;
                        b.copy_within(from..from + len, to);
                    }
                }
                4 => {
                    b.iter_mut().for_each(|x| *x = r.byte());
                    let tail = (r.next() % 40) as usize;
                    let v = r.byte();
                    b[BLOCK - tail..].fill(v);
                }
                _ => {
                    let period = 1 + (r.next() % 90) as usize;
                    let start = BLOCK - 13 - (r.next() % 600) as usize;
                    b.iter_mut().for_each(|x| *x = r.byte());
                    let pat: Vec<u8> = (0..period).map(|_| r.byte()).collect();
                    for (i, x) in b[start..].iter_mut().enumerate() {
                        *x = pat[i % period];
                    }
                }
            }
            b
        })
        .collect()
}

// --- CRC-32 ---

#[test]
fn crc32_known_vectors() {
    assert_eq!(crc32(b""), 0);
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32(b"a"), 0xE8B7_BE43);
    assert_eq!(
        crc32(b"The quick brown fox jumps over the lazy dog"),
        0x414F_A339
    );
    assert_eq!(crc32(&[0u8; 32]), 0x190A_55AD);
}

#[test]
fn crc32_of_the_blank_block() {
    assert_eq!(BLANK_CRC, 0xF154_670A);
    assert_eq!(crc32(&[0xFF; BLOCK]), BLANK_CRC);
}

// --- encoder ---

#[test]
fn round_trip_on_the_synthetic_set() {
    for (name, b) in blocks() {
        let s = lz4_encode_block(&b);
        assert!(s.len() <= MAX_STREAM, "{name}: {} bytes", s.len());
        assert_eq!(lz4_decode_block(&s).as_ref(), Ok(&b), "{name}");
        assert!(end_rules_hold(&s), "{name}: a match breaks the end rules");
        let r = lz4_encode_radio(&b);
        assert_eq!(lz4_decode_block(&r).as_ref(), Ok(&b), "{name} (radio)");
        assert!(end_rules_hold(&r), "{name} (radio)");
    }
}

#[test]
fn property_end_rules_and_round_trips_on_seeded_blocks() {
    for (k, b) in property_blocks(600).iter().enumerate() {
        let (ours, radio) = (lz4_encode_block(b), lz4_encode_radio(b));
        for (who, s) in [("ours", &ours), ("radio", &radio)] {
            assert!(
                end_rules_hold(s),
                "block {k} ({who}): a match breaks the end rules"
            );
            assert_eq!(lz4_decode_block(s).as_ref(), Ok(b), "block {k} ({who})");
        }
        assert!(
            ours.len() <= radio.len(),
            "block {k}: {} > {}",
            ours.len(),
            radio.len()
        );
    }
}

#[test]
fn encoder_is_deterministic() {
    for (name, b) in blocks() {
        assert_eq!(lz4_encode_block(&b), lz4_encode_block(&b), "{name}");
    }
}

#[test]
fn encoder_never_worse_than_the_radios_64_entry_table() {
    let (mut ours, mut radio) = (0, 0);
    for (name, b) in blocks() {
        let (a, r) = (lz4_encode_block(&b).len(), lz4_encode_radio(&b).len());
        assert!(a <= r, "{name}: {a} bytes, the radio's encoder {r}");
        ours += a;
        radio += r;
    }
    eprintln!("synthetic set: ours {ours} bytes, the radio's encoder {radio}");
}

#[test]
fn codeplug_blocks_compress_well() {
    assert!(lz4_encode_block(&[0xFF; BLOCK]).len() < 40);
    assert!(lz4_encode_block(&records(56, 73, 3)).len() < BLOCK / 2);
    // incompressible: no longer than all literals in one sequence (token, 17 length bytes, the block)
    assert!(lz4_encode_block(&random(1)).len() <= 1 + 17 + BLOCK);
}

#[test]
fn radio_encoder_short_inputs_are_all_literals() {
    for len in 0..40usize {
        let src = vec![0x55u8; len];
        let s = lz4_encode_radio(&src);
        let mut d = Lz4Stream::new(len);
        d.feed(&s).unwrap();
        assert_eq!(d.finish().unwrap(), src, "len {len}");
        if len <= 12 {
            assert_eq!(s.len(), 1 + len, "len {len}: a token and the literals");
        }
    }
}

// --- decoder: accepted streams ---

/// A stream of literals only: `data`, in one sequence
fn literals(data: &[u8]) -> Vec<u8> {
    let mut s = Vec::new();
    let n = data.len();
    s.push((n.min(15) as u8) << 4);
    if n >= 15 {
        let mut v = n - 15;
        while v >= 255 {
            s.push(255);
            v -= 255;
        }
        s.push(v as u8);
    }
    s.extend_from_slice(data);
    s
}

#[test]
fn overlapping_match_repeats_what_it_just_wrote() {
    // 'a', then a match at offset 1 of 4091 bytes (a run), then 4 literals
    let mut s = vec![0x1F, b'a', 0x01, 0x00];
    let mut v = 4091 - 4 - 15;
    while v >= 255 {
        s.push(255);
        v -= 255;
    }
    s.push(v as u8);
    s.extend_from_slice(&[0x40, b'w', b'x', b'y', b'z']);
    let out = lz4_decode_block(&s).unwrap();
    assert!(out[..4092].iter().all(|&b| b == b'a'));
    assert_eq!(&out[4092..], b"wxyz");
    // a period of 3 by an overlapping match at offset 3
    let mut s = vec![0x3F, 1, 2, 3, 0x03, 0x00];
    let mut v = 4093 - 4 - 15;
    while v >= 255 {
        s.push(255);
        v -= 255;
    }
    s.push(v as u8);
    s.push(0x00); // a last sequence with no literals: the block is already whole
    let out = lz4_decode_block(&s).unwrap();
    assert!(out.iter().enumerate().all(|(i, &b)| b == (i % 3) as u8 + 1));
}

#[test]
fn match_reaching_back_to_the_block_start() {
    // 8 literals, a match of 8 at offset 8 (the block's first byte), then the rest literals
    let mut s = vec![0x84, 1, 2, 3, 4, 5, 6, 7, 8, 0x08, 0x00];
    let rest = vec![9u8; BLOCK - 16];
    s.extend(literals(&rest));
    let out = lz4_decode_block(&s).unwrap();
    assert_eq!(
        &out[..16],
        &[1, 2, 3, 4, 5, 6, 7, 8, 1, 2, 3, 4, 5, 6, 7, 8]
    );
}

#[test]
fn last_token_match_nibble_is_ignored() {
    // as the radio: the last sequence's token may carry any match length, no offset follows
    let mut s = literals(&[7u8; BLOCK]);
    s[0] |= 0x0A;
    assert_eq!(lz4_decode_block(&s).unwrap(), [7u8; BLOCK]);
}

#[test]
fn match_ending_the_block_then_an_empty_last_sequence() {
    let mut s = vec![0x1F, 0xAA, 0x01, 0x00];
    let mut v = BLOCK - 1 - 4 - 15;
    while v >= 255 {
        s.push(255);
        v -= 255;
    }
    s.push(v as u8);
    s.push(0x00);
    assert_eq!(lz4_decode_block(&s).unwrap(), [0xAA; BLOCK]);
}

#[test]
fn longest_valid_stream_is_4114_and_accepted() {
    // all literals: token, 17 length bytes, 4096 bytes. No stream that decodes to 4096 bytes is longer (every other
    // sequence costs at most what it decodes to), so MAX_STREAM (4128, the spec's bound) is a length gate only
    let s = literals(&random(11));
    assert_eq!(s.len(), 4114);
    assert_eq!(lz4_decode_block(&s).unwrap(), random(11));
}

#[test]
fn stream_of_4128_bytes_passes_the_length_gate_4129_is_refused() {
    assert_eq!(MAX_STREAM, 4128);
    let mut s = literals(&random(12));
    s.resize(MAX_STREAM, 0);
    let e = lz4_decode_block(&s).unwrap_err();
    assert_ne!(
        e,
        Lz4Error::TooLong { len: MAX_STREAM },
        "4128 is within BLOCK's limit"
    );
    assert_eq!(
        e,
        Lz4Error::BytesAfterEnd,
        "refused by the decoder, for its trailing bytes"
    );
    s.push(0);
    assert_eq!(
        lz4_decode_block(&s),
        Err(Lz4Error::TooLong {
            len: MAX_STREAM + 1
        })
    );
}

// --- decoder: every refusal of cps_lz4.c, one test each ---

#[test]
fn refuses_offset_zero() {
    // cpsFastTest.c's zero_off, a 13-byte block
    let s = [0x14, b'a', 0x00, 0x00, 0x50, b'a', b'a', b'a', b'a', b'a'];
    let mut d = Lz4Stream::new(13);
    assert_eq!(d.feed(&s), Err(Lz4Error::ZeroOffset));
    assert_eq!(d.finish(), Err(Lz4Error::ZeroOffset));
}

#[test]
fn refuses_offset_before_the_start() {
    let s = [0x14, b'a', 0x05, 0x00, 0x50, b'a', b'a', b'a', b'a', b'a'];
    let mut d = Lz4Stream::new(13);
    assert_eq!(
        d.feed(&s),
        Err(Lz4Error::OffsetBeforeStart {
            offset: 5,
            decoded: 1
        })
    );
}

#[test]
fn refuses_literal_length_longer_than_the_block() {
    // cpsFastTest.c's too_long: 15 + 16 * 255 + 0x10 = 4111 literals declared
    let mut s = vec![0xF0];
    s.extend([0xFF; 16]);
    s.push(0x10);
    let mut d = Lz4Stream::new(BLOCK);
    assert_eq!(d.feed(&s), Err(Lz4Error::LiteralsPastEnd));
}

#[test]
fn refuses_a_literal_run_past_the_end() {
    // 4090 literals, a match of 4, then 10 literals where 2 fit
    let mut s = literals(&[3u8; 4090]);
    s.extend([0x01, 0x00]); // the token's match nibble is 0: a match of 4
    s.push(0xA0);
    s.extend([4u8; 10]);
    assert_eq!(lz4_decode_block(&s), Err(Lz4Error::LiteralsPastEnd));
    // the same run cut short where it would overflow: the decoder waits for literals that cannot fit
    s.truncate(s.len() - 8);
    assert_eq!(lz4_decode_block(&s), Err(Lz4Error::LiteralsPastEnd));
}

#[test]
fn refuses_a_match_past_the_end() {
    // cpsFastTest.c's long_match: 'a', a match of 19 + 16 * 255 = 4099 bytes
    let mut s = vec![0x1F, b'a', 0x01, 0x00];
    s.extend([0xFF; 16]);
    s.push(0x00);
    let mut d = Lz4Stream::new(BLOCK);
    assert_eq!(d.feed(&s), Err(Lz4Error::MatchPastEnd));
    // a short match that overruns by one
    let mut s = literals(&[1u8; 4093]);
    s.extend([0x01, 0x00]);
    assert_eq!(lz4_decode_block(&s), Err(Lz4Error::MatchPastEnd));
}

#[test]
fn refuses_a_match_length_longer_than_the_block() {
    let mut s = vec![0x1F, b'a', 0x01, 0x00];
    s.extend([0xFF; 17]);
    let mut d = Lz4Stream::new(BLOCK);
    assert_eq!(d.feed(&s), Err(Lz4Error::MatchPastEnd));
}

#[test]
fn refuses_bytes_after_the_end() {
    let good = lz4_encode_block(&records(56, 20, 13));
    for extra in [
        &[0x00][..],
        &[0x00, 0x00],
        &[0x10, b'x'],
        &[0x00, 0x01, 0x00],
    ] {
        let mut s = good.clone();
        s.extend_from_slice(extra);
        assert_eq!(
            lz4_decode_block(&s),
            Err(Lz4Error::BytesAfterEnd),
            "extra {extra:02x?}"
        );
    }
}

#[test]
fn refuses_a_stream_that_ends_with_a_match() {
    // the block is whole but the last sequence has a match: no literals-only sequence ends it
    let mut s = vec![0x1F, 0xAA, 0x01, 0x00];
    let mut v = BLOCK - 1 - 4 - 15;
    while v >= 255 {
        s.push(255);
        v -= 255;
    }
    s.push(v as u8);
    assert_eq!(lz4_decode_block(&s), Err(Lz4Error::NoFinalLiterals));
}

#[test]
fn refuses_a_truncated_stream() {
    let good = lz4_encode_block(&records(56, 20, 14));
    assert_eq!(
        lz4_decode_block(&good[..good.len() - 1]),
        Err(Lz4Error::Truncated)
    );
    // cut inside a match's offset
    let s = [0x40, 1, 2, 3, 4, 0x04];
    assert_eq!(lz4_decode_block(&s), Err(Lz4Error::Truncated));
}

#[test]
fn refuses_a_stream_that_decodes_short() {
    // cpsFastTest.c's short_out: 5 bytes for a 6-byte block
    let mut d = Lz4Stream::new(6);
    d.feed(&[0x50, b'a', b'b', b'c', b'd', b'e']).unwrap();
    assert_eq!(d.finish(), Err(Lz4Error::Short { decoded: 5 }));
    assert_eq!(lz4_decode_block(&[]), Err(Lz4Error::Short { decoded: 0 }));
}

#[test]
fn feed_fails_where_the_radio_s_feed_fails() {
    // the radio refuses a DATA whose bytes are known corrupt, and only at END a stream merely incomplete: a literal
    // run declared past the end is refused once its bytes overflow, not when its length is read
    let mut s = literals(&[3u8; 4090]);
    s.extend([0x01, 0x00, 0xA0]);
    let mut d = Lz4Stream::new(BLOCK);
    assert_eq!(d.feed(&s), Ok(()));
    assert_eq!(d.feed(&[4, 4]), Ok(()));
    assert_eq!(d.decoded(), BLOCK);
    assert_eq!(d.feed(&[4]), Err(Lz4Error::LiteralsPastEnd));
    assert_eq!(
        d.feed(&[4]),
        Err(Lz4Error::LiteralsPastEnd),
        "stays refused"
    );
}

#[test]
fn feeding_in_pieces_gives_the_same_verdict() {
    let mut streams: Vec<Vec<u8>> = blocks().iter().map(|(_, b)| lz4_encode_block(b)).collect();
    let base = streams.clone();
    for s in &base {
        for cut in [1, 2, 5, s.len() / 2, s.len() - 1] {
            streams.push(s[..cut].to_vec());
        }
        let mut x = s.clone();
        x.push(0x10);
        x.push(b'x');
        streams.push(x);
    }
    for s in &streams {
        let whole = lz4_decode_block(s);
        for piece in [1, 2, 3, 7, 61, 1000] {
            let mut d = Lz4Stream::new(BLOCK);
            for c in s.chunks(piece) {
                let _ = d.feed(c);
            }
            let got = d.finish().map(|v| <[u8; BLOCK]>::try_from(v).unwrap());
            assert_eq!(got, whole, "piece {piece}");
        }
    }
}

// --- oracles: the firmware tree's own codecs ---

/// Exit code of the conformance scripts when the firmware tree or a tool is missing or not pinned.
const UNAVAILABLE: i32 = 3;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// lz4-oracle.sh MODE over `lines` (hex each); None when the oracle is unavailable
fn oracle(mode: &str, lines: &[Vec<u8>]) -> Option<Vec<String>> {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance/lz4-oracle.sh");
    let mut input = String::new();
    for l in lines {
        input.push_str(&hex(l));
        input.push('\n');
    }
    let mut child = Command::new("bash")
        .arg(script)
        .arg(mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let w = std::thread::spawn(move || std::io::Write::write_all(&mut stdin, input.as_bytes()));
    let out = child.wait_with_output().unwrap();
    let _ = w.join().unwrap();
    if out.status.code() == Some(UNAVAILABLE) {
        eprintln!(
            "skipping the {mode} oracle: no pinned firmware tree, cc or python3 (see conformance/README.md)"
        );
        return None;
    }
    assert_eq!(out.status.code(), Some(0), "lz4-oracle.sh {mode} failed");
    let text = String::from_utf8(out.stdout).unwrap();
    let v: Vec<String> = text.lines().map(str::to_owned).collect();
    assert_eq!(v.len(), lines.len(), "one answer per line");
    Some(v)
}

#[test]
fn oracle_radio_encoder_streams_equal_ours_byte_for_byte_and_decode() {
    let set = blocks();
    let mut lines: Vec<Vec<u8>> = set.iter().map(|(_, b)| b.to_vec()).collect();
    lines.extend((0..40usize).map(|n| vec![0x55; n]));
    lines.push(records(24, 3, 15)[..1000].to_vec());
    let Some(radio) = oracle("c-enc", &lines) else {
        return;
    };
    for (l, r) in lines.iter().zip(&radio) {
        let r = unhex(r);
        assert_eq!(
            lz4_encode_radio(l),
            r,
            "the radio's stream, {} bytes in",
            l.len()
        );
        let mut d = Lz4Stream::new(l.len());
        d.feed(&r).unwrap();
        assert_eq!(&d.finish().unwrap(), l);
    }
    for ((name, b), r) in set.iter().zip(&radio) {
        assert_eq!(lz4_decode_block(&unhex(r)).as_ref(), Ok(b), "{name}");
    }
}

/// Valid streams and their corruptions: truncations, bytes appended, bytes flipped, garbage
fn stream_corpus() -> Vec<Vec<u8>> {
    let mut v: Vec<Vec<u8>> = Vec::new();
    let mut r = Rng(99);
    for (_, b) in blocks() {
        for s in [lz4_encode_block(&b), lz4_encode_radio(&b)] {
            v.push(s.clone());
            for cut in [
                0,
                1,
                2,
                3,
                4,
                17,
                s.len() / 3,
                s.len() / 2,
                s.len() - 6,
                s.len() - 1,
            ] {
                v.push(s[..cut.min(s.len())].to_vec());
            }
            for extra in [
                &[0x00][..],
                &[0x00, 0x00],
                &[0x0F],
                &[0x10, 0x41],
                &[0x00, 0x01, 0x00],
                &[0xFF],
            ] {
                let mut x = s.clone();
                x.extend_from_slice(extra);
                v.push(x);
            }
            for _ in 0..12 {
                let mut x = s.clone();
                let i = (r.next() % x.len() as u64) as usize;
                x[i] ^= 1 << (r.next() % 8);
                v.push(x);
            }
            for _ in 0..4 {
                let mut x = s.clone();
                let i = (r.next() % x.len() as u64) as usize;
                x[i] = r.byte();
                let j = (r.next() % x.len() as u64) as usize;
                x[j] = r.byte();
                v.push(x);
            }
        }
    }
    // a sample of the property set, both encoders, whole and with a byte flipped
    for b in property_blocks(600).iter().step_by(10) {
        for s in [lz4_encode_block(b), lz4_encode_radio(b)] {
            let mut x = s.clone();
            let i = (r.next() % x.len() as u64) as usize;
            x[i] ^= 1 << (r.next() % 8);
            v.push(s);
            v.push(x);
        }
    }
    for n in [1usize, 2, 5, 64, 300, 4128] {
        v.push((0..n).map(|_| r.byte()).collect());
    }
    // the hand-made cases of the tests above
    let mut s = vec![0x1F, 0xAA, 0x01, 0x00];
    let mut k = BLOCK - 1 - 4 - 15;
    while k >= 255 {
        s.push(255);
        k -= 255;
    }
    s.push(k as u8);
    v.push(s.clone()); // ends with a match
    s.push(0x00);
    v.push(s.clone()); // then an empty last sequence
    s.push(0x00);
    v.push(s); // and a byte after it
    let mut s = literals(&[7u8; BLOCK]);
    s[0] |= 0x0A;
    v.push(s);
    v.push(literals(&random(11)));
    let mut s = literals(&[3u8; 4090]);
    s.extend([0x01, 0x00, 0xA0]);
    v.push(s.clone());
    s.extend([4u8; 2]);
    v.push(s.clone());
    s.extend([4u8; 8]);
    v.push(s);
    v
}

#[test]
fn oracle_radio_decoder_agrees_on_every_stream_and_every_piece_size() {
    let corpus = stream_corpus();
    let Some(answers) = oracle("c-dec", &corpus) else {
        return;
    };
    let (mut accepted, mut refused) = (0, 0);
    for (s, a) in corpus.iter().zip(&answers) {
        let f: Vec<&str> = a.split(' ').collect();
        assert_eq!(f.len(), 5, "{a}");
        for (field, piece) in f[..4].iter().zip([s.len().max(1), 1, 7, 61]) {
            let p: Vec<&str> = field.split(':').collect();
            let (fail, done): (i64, bool) = (p[1].parse().unwrap(), p[2] == "1");
            let mut d = Lz4Stream::new(BLOCK);
            let mut ours = -1i64;
            for (idx, c) in s.chunks(piece).enumerate() {
                if d.feed(c).is_err() && ours < 0 {
                    ours = idx as i64;
                }
            }
            assert_eq!(
                ours,
                fail,
                "first refused piece of {piece}, stream {}",
                hex(s)
            );
            assert_eq!(
                d.finish().is_ok(),
                done,
                "verdict, piece {piece}, stream {}",
                hex(s)
            );
        }
        let ours = lz4_decode_block(s);
        if f[4] == "-" {
            assert!(ours.is_err(), "the radio refuses {}", hex(s));
            refused += 1;
        } else {
            assert_eq!(ours.unwrap().to_vec(), unhex(f[4]), "decoded {}", hex(s));
            accepted += 1;
        }
    }
    eprintln!("radio decoder: {accepted} streams accepted, {refused} refused, ours the same");
}

#[test]
fn oracle_python_decodes_our_streams() {
    let set = blocks();
    let ours: Vec<Vec<u8>> = set.iter().map(|(_, b)| lz4_encode_block(b)).collect();
    let Some(answers) = oracle("py-dec", &ours) else {
        return;
    };
    for ((name, b), a) in set.iter().zip(&answers) {
        let got = a
            .strip_prefix("ok ")
            .unwrap_or_else(|| panic!("{name}: {a}"));
        assert_eq!(unhex(got), b.to_vec(), "{name}");
    }
}

#[test]
fn oracle_python_streams_decode_with_ours() {
    let set = blocks();
    let lines: Vec<Vec<u8>> = set.iter().map(|(_, b)| b.to_vec()).collect();
    let Some(py) = oracle("py-enc", &lines) else {
        return;
    };
    let (mut ours_total, mut py_total, mut radio_total) = (0, 0, 0);
    for ((name, b), p) in set.iter().zip(&py) {
        let p = unhex(p);
        assert_eq!(lz4_decode_block(&p).as_ref(), Ok(b), "{name}");
        let (o, r) = (lz4_encode_block(b).len(), lz4_encode_radio(b).len());
        eprintln!(
            "{name:>14}: ours {o:>5}, python {:>5}, radio {r:>5}",
            p.len()
        );
        ours_total += o;
        py_total += p.len();
        radio_total += r;
    }
    eprintln!(
        "synthetic set of {} blocks ({} bytes): ours {ours_total}, python oracle {py_total}, radio {radio_total}",
        set.len(),
        set.len() * BLOCK
    );
}
