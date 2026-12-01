//! The fast codeplug protocol's block hash and compression (the firmware's `docs/spec/cps-fast.md` 4 and 5): CRC-32
//! (the zlib `crc32`) and LZ4 blocks (the public LZ4 block format, one 4096-byte block per stream, no frame).
//!
//! - [`lz4_encode_block`]: our encoder, for the blocks the host sends. It follows the format's end rules (the last 5
//!   bytes literals, no match starting in the last 12), so the radio's decoder takes its streams, and is never longer
//!   than the radio's own encoder on the same block.
//! - [`lz4_encode_radio`]: the radio's encoder, `cps_lz4_encode` of `core/cps/cps_lz4.c` (greedy, a 64-entry hash
//!   table), byte for byte: the streams READ sends. Ported from the firmware, MIT, Copyright (c) 2026 The RadioFoundry
//!   Authors (see NOTICE).
//! - [`Lz4Stream`]: the radio's streaming decoder (`cps_lz4_dec_*`), which takes the stream in any pieces (DATA by
//!   DATA) and refuses exactly what the radio refuses, at the same piece; [`lz4_decode_block`] decodes a whole stream
//!   as BLOCK + DATA + END would, the BLOCK length gate ([`MAX_STREAM`]) included.

/// The fast protocol's block: 4096 bytes of the image.
pub const BLOCK: usize = 4096;

/// The longest stream BLOCK takes: 4096 + 4096 / 255 + 16 (cps-fast.md 5.2; `LZ4_MAX` in `cps_fast.c`). A length gate
/// only: a stream that decodes to 4096 bytes is at most 4114 bytes long (all literals, one sequence).
pub const MAX_STREAM: usize = BLOCK + BLOCK / 255 + 16;

/// CRC-32 of a blank block, 4096 bytes of 0xFF (cps-fast.md 4).
pub const BLANK_CRC: u32 = 0xF154_670A;

const MIN_MATCH: usize = 4;
const LAST_LITERALS: usize = 5; // the block's last 5 bytes are literals
const MF_LIMIT: usize = 12; // no match starts in the block's last 12 bytes

// --- CRC-32 ---

const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

/// CRC-32 (IEEE 802.3, reflected, init and final XOR 0xFFFFFFFF): the zlib `crc32` and the radio's `storage_crc32`.
/// Check value of `b"123456789"` is 0xCBF43926.
pub fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, &b| {
        CRC_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8)
    })
}

// --- encoders ---

fn put_len(out: &mut Vec<u8>, mut v: usize) {
    while v >= 255 {
        out.push(255);
        v -= 255;
    }
    out.push(v as u8);
}

/// One sequence: literals, then a match of `ml` bytes at `off` back (`ml` 0: the last sequence, literals only)
fn sequence(out: &mut Vec<u8>, lit: &[u8], off: usize, ml: usize) {
    let nlit = lit.len();
    let mut tok = (nlit.min(15) as u8) << 4;
    if ml != 0 {
        tok |= (ml - MIN_MATCH).min(15) as u8;
    }
    out.push(tok);
    if nlit >= 15 {
        put_len(out, nlit - 15);
    }
    out.extend_from_slice(lit);
    if ml != 0 {
        out.extend_from_slice(&(off as u16).to_le_bytes());
        if ml - MIN_MATCH >= 15 {
            put_len(out, ml - MIN_MATCH - 15);
        }
    }
}

fn read32(s: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([s[i], s[i + 1], s[i + 2], s[i + 3]])
}

/// The radio's encoder, `cps_lz4_encode` (`core/cps/cps_lz4.c`): greedy, a 64-entry hash table of the last position
/// of each 4-byte hash, a match taken whenever the table's candidate equals the next 4 bytes. Byte for byte its
/// stream, for any input of at most 65535 bytes (the radio's limit; longer panics).
pub fn lz4_encode_radio(src: &[u8]) -> Vec<u8> {
    const HASH_BITS: u32 = 6;
    const EMPTY: u16 = 0xFFFF;
    let n = src.len();
    assert!(n <= 0xFFFF, "the radio's encoder takes at most 65535 bytes");
    let mut table = [EMPTY; 1 << HASH_BITS];
    let mut out = Vec::with_capacity(n + n / 255 + 16);
    let (mut ip, mut anchor) = (0usize, 0usize);
    while n > MF_LIMIT && ip + MF_LIMIT <= n {
        let v = read32(src, ip);
        let h = (v.wrapping_mul(2_654_435_761) >> (32 - HASH_BITS)) as usize;
        let r = table[h];
        table[h] = ip as u16;
        if r != EMPTY && read32(src, r as usize) == v {
            let r = r as usize;
            let mut ml = MIN_MATCH;
            while ip + ml < n - LAST_LITERALS && src[r + ml] == src[ip + ml] {
                ml += 1;
            }
            sequence(&mut out, &src[anchor..ip], ip - r, ml);
            ip += ml;
            anchor = ip;
            continue;
        }
        ip += 1;
    }
    sequence(&mut out, &src[anchor..], 0, 0);
    out
}

/// Hash chains over every earlier position: the longest match at `ip` (ties: the nearest), with one step of lazy
/// matching. Same end rules as the radio's encoder.
fn encode_chain(src: &[u8]) -> Vec<u8> {
    const HASH_BITS: u32 = 12;
    const DEPTH: usize = 1024; // candidates tried per position; a 4 KB block rarely has more
    const NONE: u32 = u32::MAX;
    let n = src.len();
    let mut out = Vec::with_capacity(n + n / 255 + 16);
    if n <= MF_LIMIT {
        sequence(&mut out, src, 0, 0);
        return out;
    }
    let hash = |i: usize| (read32(src, i).wrapping_mul(2_654_435_761) >> (32 - HASH_BITS)) as usize;
    let mut head = vec![NONE; 1 << HASH_BITS];
    let mut prev = vec![NONE; n];
    let mut inserted = 0usize; // positions below this are in the chains
    let last_start = n - MF_LIMIT; // the last position a match may start at
    let match_end = n - LAST_LITERALS; // matches end at or before this

    // Longest match at ip (length, offset); 0 when none of MIN_MATCH or more. Every position before ip is inserted
    let mut best = |ip: usize, head: &mut Vec<u32>, prev: &mut Vec<u32>| -> (usize, usize) {
        while inserted < ip {
            let h = hash(inserted);
            prev[inserted] = head[h];
            head[h] = inserted as u32;
            inserted += 1;
        }
        let (mut bl, mut bo) = (0usize, 0usize);
        let mut c = head[hash(ip)];
        let mut tries = 0;
        while c != NONE && tries < DEPTH {
            let r = c as usize;
            if ip - r > 0xFFFF {
                break;
            }
            let mut ml = 0;
            while ip + ml < match_end && src[r + ml] == src[ip + ml] {
                ml += 1;
            }
            if ml >= MIN_MATCH && ml > bl {
                bl = ml;
                bo = ip - r;
            }
            c = prev[r];
            tries += 1;
        }
        (bl, bo)
    };

    let (mut ip, mut anchor) = (0usize, 0usize);
    while ip <= last_start {
        let (ml, off) = best(ip, &mut head, &mut prev);
        if ml == 0 {
            ip += 1;
            continue;
        }
        if ip < last_start {
            let (ml2, _) = best(ip + 1, &mut head, &mut prev);
            if ml2 > ml + 1 {
                ip += 1; // a longer match one byte on: this byte goes as a literal
                continue;
            }
        }
        sequence(&mut out, &src[anchor..ip], off, ml);
        ip += ml;
        anchor = ip;
    }
    sequence(&mut out, &src[anchor..], 0, 0);
    out
}

/// Encode a block for BLOCK + DATA: deterministic, the format's end rules followed (any LZ4 decoder, and the radio's,
/// takes it), and never longer than the radio's own encoder ([`lz4_encode_radio`]) on the same block: the shorter
/// of a hash-chain longest-match stream and the radio's (the radio's on a tie). At most [`MAX_STREAM`] bytes.
pub fn lz4_encode_block(block: &[u8; BLOCK]) -> Vec<u8> {
    let radio = lz4_encode_radio(block);
    let chain = encode_chain(block);
    if chain.len() < radio.len() {
        chain
    } else {
        radio
    }
}

// --- decoder ---

/// Why a stream is refused: the radio's decoder rules (cps-fast.md 5.2, `cps_lz4.c`), one variant each, and the
/// BLOCK length gate. The radio answers every one with STREAM (or BAD_ARG for [`Lz4Error::TooLong`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Lz4Error {
    #[error("LZ4 stream of {len} bytes: BLOCK takes at most {MAX_STREAM}")]
    TooLong { len: usize },
    #[error("LZ4 match with offset 0")]
    ZeroOffset,
    #[error("LZ4 match offset {offset} reaches before the block's start ({decoded} bytes decoded)")]
    OffsetBeforeStart { offset: u16, decoded: usize },
    #[error("LZ4 literal run past the end of the block")]
    LiteralsPastEnd,
    #[error("LZ4 match past the end of the block")]
    MatchPastEnd,
    #[error("LZ4 stream has bytes after the end of the block")]
    BytesAfterEnd,
    #[error("LZ4 stream ends with a match: the last sequence must be literals only")]
    NoFinalLiterals,
    #[error("LZ4 stream cut short inside a sequence")]
    Truncated,
    #[error("LZ4 stream decodes to {decoded} bytes, short of the block")]
    Short { decoded: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Token,
    LitLen,
    Lit,
    Off0,
    Off1,
    MLen,
}

/// The radio's streaming decoder (`cps_lz4_dec_init` / `_feed` / `_done`): the stream in any pieces, straight into
/// the output block; matches copy from what is already decoded, byte by byte (an overlapping match is a run). A piece
/// is refused exactly when the radio's `cps_lz4_dec_feed` returns false for it (a DATA answered STREAM), and
/// [`Lz4Stream::finish`] accepts exactly when `cps_lz4_dec_done` does (END). Once refused, it stays refused.
#[derive(Debug, Clone)]
pub struct Lz4Stream {
    out: Vec<u8>,
    o: usize,     // bytes decoded so far
    seq_o: usize, // o when the current sequence's token came: which rule a refused literal run broke
    lit: usize,   // literals still to copy (while LitLen: the length being assembled)
    ml: usize,    // match length being assembled, less MIN_MATCH
    off: u16,
    state: State,
    err: Option<Lz4Error>,
}

impl Lz4Stream {
    /// A decoder for a block of `size` bytes ([`BLOCK`] for the fast protocol).
    pub fn new(size: usize) -> Self {
        Self {
            out: vec![0; size],
            o: 0,
            seq_o: 0,
            lit: 0,
            ml: 0,
            off: 0,
            state: State::Token,
            err: None,
        }
    }

    /// Bytes decoded so far.
    pub fn decoded(&self) -> usize {
        self.o
    }

    fn size(&self) -> usize {
        self.out.len()
    }

    /// A refusal: past the block's end it is the bytes after the end, whatever rule caught them
    fn refuse(&mut self, e: Lz4Error) {
        let at_end = self.o == self.size();
        self.err = Some(if at_end { Lz4Error::BytesAfterEnd } else { e });
    }

    fn copy_match(&mut self) {
        let ml = self.ml + MIN_MATCH;
        let off = usize::from(self.off);
        if off == 0 {
            self.refuse(Lz4Error::ZeroOffset);
        } else if off > self.o {
            self.refuse(Lz4Error::OffsetBeforeStart {
                offset: self.off,
                decoded: self.o,
            });
        } else if ml > self.size() - self.o {
            self.refuse(Lz4Error::MatchPastEnd);
        } else {
            for _ in 0..ml {
                self.out[self.o] = self.out[self.o - off];
                self.o += 1;
            }
            self.state = State::Token;
        }
    }

    /// Take the next piece of the stream. Err once the stream is known to be corrupt (that piece, and every later).
    pub fn feed(&mut self, input: &[u8]) -> Result<(), Lz4Error> {
        let n = input.len();
        let mut i = 0;
        while i < n && self.err.is_none() {
            let b = input[i];
            match self.state {
                State::Token => {
                    i += 1;
                    self.seq_o = self.o;
                    self.lit = usize::from(b >> 4);
                    self.ml = usize::from(b & 15);
                    self.state = match self.lit {
                        15 => State::LitLen,
                        0 => State::Off0,
                        _ => State::Lit,
                    };
                }
                State::LitLen => {
                    i += 1;
                    self.lit += usize::from(b);
                    if self.lit > self.size() {
                        self.refuse(Lz4Error::LiteralsPastEnd);
                    } else if b != 255 {
                        self.state = State::Lit;
                    }
                }
                State::Lit => {
                    let k = (n - i).min(self.lit);
                    if k > self.size() - self.o {
                        // the radio's check, on the bytes at hand: refused once they overflow, whatever the pieces
                        self.err = Some(if self.seq_o == self.size() {
                            Lz4Error::BytesAfterEnd
                        } else {
                            Lz4Error::LiteralsPastEnd
                        });
                        break;
                    }
                    self.out[self.o..self.o + k].copy_from_slice(&input[i..i + k]);
                    self.o += k;
                    i += k;
                    self.lit -= k;
                    if self.lit == 0 {
                        self.state = State::Off0;
                    }
                }
                State::Off0 => {
                    i += 1;
                    self.off = u16::from(b);
                    self.state = State::Off1;
                }
                State::Off1 => {
                    i += 1;
                    self.off |= u16::from(b) << 8;
                    if self.ml == 15 {
                        self.state = State::MLen;
                    } else {
                        self.copy_match();
                    }
                }
                State::MLen => {
                    i += 1;
                    self.ml += usize::from(b);
                    if self.ml > self.size() {
                        self.refuse(Lz4Error::MatchPastEnd);
                    } else if b != 255 {
                        self.copy_match();
                    }
                }
            }
        }
        self.err.map_or(Ok(()), Err)
    }

    /// The stream ended: the block, when the stream was whole (it ended with a literals-only sequence) and decoded to
    /// exactly the block's size.
    pub fn finish(self) -> Result<Vec<u8>, Lz4Error> {
        if let Some(e) = self.err {
            return Err(e);
        }
        let full = self.o == self.size();
        match self.state {
            State::Off0 if full => Ok(self.out),
            State::Off0 => Err(Lz4Error::Short { decoded: self.o }),
            State::Token if full => Err(Lz4Error::NoFinalLiterals),
            State::Token => Err(Lz4Error::Short { decoded: self.o }),
            // a literal run declared past the end, its bytes cut where the block filled
            State::Lit if full && self.seq_o < self.o => Err(Lz4Error::LiteralsPastEnd),
            _ if full => Err(Lz4Error::BytesAfterEnd),
            _ => Err(Lz4Error::Truncated),
        }
    }
}

/// Decode a whole stream to its block, as the radio does a BLOCK (length gate [`MAX_STREAM`]), its DATA and END:
/// any valid LZ4 block stream (matches back to the block's start, overlapping, of any length), refused per
/// [`Lz4Error`].
pub fn lz4_decode_block(stream: &[u8]) -> Result<[u8; BLOCK], Lz4Error> {
    if stream.len() > MAX_STREAM {
        return Err(Lz4Error::TooLong { len: stream.len() });
    }
    let mut d = Lz4Stream::new(BLOCK);
    d.feed(stream)?;
    let out = d.finish()?;
    Ok(out.try_into().expect("the decoder's block is BLOCK bytes"))
}
