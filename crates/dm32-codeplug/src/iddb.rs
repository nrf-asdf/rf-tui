//! The DMR ID database in format C (the firmware tree's `docs/spec/iddb-compact.md`), written fresh (4.1): a name
//! for each DMR ID, in 4 KB pages that the radio finds through an index, the repeated names and towns coded through a
//! dictionary. Texts cleaned as the web editor's `iddb.js` `clean`; for the same cleaned texts, byte-identical to the
//! firmware tree's own encoder (`tools/iddb_write.py` `encode_c`, `prepare`) and to `iddb.js`; read back as the radio
//! reads it (`core/codeplug/dmr_iddb.c`): format C, and
//! formats N / n / BCD for `iddb show` on a radio that holds one of those.
//!
//! Addresses are image addresses as everywhere in this crate ([`crate::image`]): the STM32 wire address, the flash
//! image plus 0x20000; the DM-32UV adds [`DM32_PHYS_BASE`] on the wire. The database space is area 1 ([`AREA1`],
//! 256 KB) and then area 2 ([`AREA2`]) up to the radio's `openfw_end`; database offset `o` is `AREA1 + o` below
//! [`AREA1_SIZE`] and `AREA2 + o - AREA1_SIZE` from there on (iddb-compact.md 2, open-firmware-cps.md 7.5).
//!
//! Two divergences in the firmware tree, measured against its pinned commit:
//! - `encode_c` writes a section (index, table, strings) that runs past database offset 0x40000 on into image
//!   0x90000.. instead of area 2. Here every page goes where the spec, the web editor (`iddb.js`) and the radio's
//!   reader (`c_read`) put it. They agree whenever the sections end inside area 1, as with RadioID's worldwide list.
//! - `iddb_write.clean` turns letters without a decomposition into spaces and drops every combining mark; the web
//!   editor's `clean`, followed here (the controller's ruling), spells them in Latin first (ø → o, ß → ss, ł → l)
//!   and drops only U+0300..U+036F (other marks become spaces). 384 of RadioID's 318,916 texts differ between the two
//!   (2026-12-01). `encode_c` cleans again, which leaves an `iddb.js`-cleaned text unchanged.

use crate::image::{DM32_PHYS_BASE, FLASH_IMAGE_BASE};
use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;

mod radioid;
pub use radioid::{CsvError, records_from_radioid_csv, records_from_radioid_csv_in};

/// A database page, and a flash block.
pub const PAGE: usize = 4096;
/// Area 1: the header and the database's first 256 KB (image address).
pub const AREA1: u32 = FLASH_IMAGE_BASE as u32 + 0x30000;
pub const AREA1_SIZE: u32 = 0x40000;
/// Area 2: the rest, up to the radio's `openfw_end`.
pub const AREA2: u32 = FLASH_IMAGE_BASE as u32 + 0xB8000;
/// Format `n`'s area 2, in the voice prompt area (open-firmware-cps.md 7.5).
const AREA2_VP: u32 = FLASH_IMAGE_BASE as u32 + 0x8F400;
/// The DM-32UV's `openfw_end` (physical, `boards/dm32/board.c`). The radio's STORAGE info is the authority at run
/// time; this is the default for [`decode`].
pub const DM32_OPENFW_END: u32 = 0xF00000;
/// The longest text the radio keeps (`DMR_IDDB_TEXT_MAX`).
pub const TEXT_MAX: usize = 48;

const ALPHABET: &[u8; 64] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz.";
const C_HEADER: usize = 32;
/// A fresh record page is closed at 90 % (4.1 rule 3).
const PAGE_FILL: usize = 3686;
const DICT_MAX: usize = 16512;
const EMPTY: u8 = 0xC0;
/// Format N's header; its longest record the radio reads (`DMR_IDDB_RECORD_MAX`).
const N_HEADER: u32 = 12;
const RECORD_MAX: u32 = 4 + 3 * TEXT_MAX as u32 / 4 + 8;
const COUNT_MAX: u32 = 0x400000;

/// One DMR ID and its text. As read from RadioID: `CALLSIGN FIRST_NAME CITY`, raw; [`encode_c`] cleans it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub id: u32,
    pub text: String,
}

#[derive(Debug)]
pub enum IddbError {
    /// No record with an ID the radio takes (1 to 2^24 - 1).
    NoRecords,
    /// The database is `size` bytes, the radio has `room`: the lowest `fit` IDs would fit. Nothing is cut silently.
    TooBig {
        fit: usize,
        size: usize,
        room: usize,
    },
    /// A read gave fewer bytes than asked.
    ShortRead { addr: u32, want: usize, got: usize },
    /// A record page the radio would stop at (`records` reads every page; `lookup` answers None as the radio does).
    Corrupt { page: u32, at: usize },
}

impl std::fmt::Display for IddbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IddbError::NoRecords => write!(f, "no records with a DMR ID from 1 to 16777215"),
            IddbError::TooBig { fit, size, room } => write!(
                f,
                "the database is {size} bytes and the radio has room for {room}: {fit} users (the lowest IDs) would fit"
            ),
            IddbError::ShortRead { addr, want, got } => {
                write!(f, "read {got} of {want} bytes at {addr:#x}")
            }
            IddbError::Corrupt { page, at } => {
                write!(f, "database page {page}: unreadable at byte {at}")
            }
        }
    }
}

impl std::error::Error for IddbError {}

/// A format C database: `pages[p]` is the 4096 bytes at database offset `p * PAGE`, page 0 the header.
pub struct Database {
    pub pages: Vec<[u8; PAGE]>,
    /// The records as written: cleaned, cut, sorted by ID, the first of each ID.
    records: Vec<Record>,
}

/// A summary: the records name people.
impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Database {{ {} pages, {} records }}",
            self.pages.len(),
            self.records.len()
        )
    }
}

impl Database {
    /// Bytes: where the database ends (header field `size`).
    pub fn size(&self) -> usize {
        self.pages.len() * PAGE
    }

    pub fn count(&self) -> usize {
        self.records.len()
    }

    /// The records as written (cleaned, cut to 48, sorted by ID, the first of each ID kept).
    pub fn records(&self) -> &[Record] {
        &self.records
    }
}

/// The letters without a decomposed form that `fields.js` `foldLetters` spells in plain Latin (its `FOLD` table).
const FOLD: [(char, &str); 18] = [
    ('Ł', "L"),
    ('ł', "l"),
    ('Đ', "D"),
    ('đ', "d"),
    ('Ħ', "H"),
    ('ħ', "h"),
    ('ı', "i"),
    ('Œ', "OE"),
    ('œ', "oe"),
    ('Æ', "AE"),
    ('æ', "ae"),
    ('Ø', "O"),
    ('ø', "o"),
    ('ß', "ss"),
    ('Þ', "Th"),
    ('þ', "th"),
    ('Ð', "D"),
    ('ð', "d"),
];

/// Text the alphabet holds, as the web editor's `iddb.js` `clean` (the controller's ruling, 2026-12-01): the letters
/// of [`FOLD`] spelled in Latin (ø → o, ß → ss, ł → l), NFD, the combining marks U+0300..U+036F dropped, anything else
/// outside space, `0-9`, `A-Z`, `a-z` and `.` (other marks included) a space, spaces collapsed and trimmed.
pub fn clean(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for c in text.chars() {
        match FOLD.iter().find(|(f, _)| *f == c) {
            Some((_, latin)) => folded.push_str(latin),
            None => folded.push(c),
        }
    }
    let mapped: String = folded
        .nfd()
        .filter(|c| !('\u{0300}'..='\u{036F}').contains(c))
        .map(|c| {
            if c.is_ascii() && ALPHABET.contains(&(c as u8)) {
                c
            } else {
                ' '
            }
        })
        .collect();
    mapped
        .split(' ')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `iddb_write.prepare` / `iddb.js` `prepare`: IDs 1 to 2^24 - 1, the first of each ID kept (input order), texts cleaned and cut to 48
/// characters, sorted by ID.
fn prepare(records: &[Record]) -> Vec<Record> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<Record> = records
        .iter()
        .filter(|r| (1..=0xFFFFFF).contains(&r.id) && seen.insert(r.id))
        .map(|r| {
            let mut t = clean(&r.text);
            t.truncate(TEXT_MAX); // ASCII after clean
            Record {
                id: r.id,
                text: t.trim_matches(' ').to_string(),
            }
        })
        .collect();
    out.sort_by_key(|r| r.id);
    out
}

/// A text's three tokens: split at its first two spaces (`_slots`, iddb-compact.md 3.4).
fn slots(text: &str) -> [&str; 3] {
    let mut it = text.splitn(3, ' ');
    [
        it.next().unwrap_or(""),
        it.next().unwrap_or(""),
        it.next().unwrap_or(""),
    ]
}

/// Bytes of a literal, or of a dictionary string: the length byte and the characters at 6 bits.
fn lit(s: &str) -> usize {
    1 + (6 * s.len()).div_ceil(8)
}

/// 6 bits per character, most significant first, the last byte padded with zero bits.
fn pack6(s: &str, out: &mut Vec<u8>) {
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let k = ALPHABET.iter().position(|&a| a == c).expect("cleaned text") as u32;
        acc = (acc << 6 | k) & 0xFFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    if bits > 0 {
        out.push((acc << (8 - bits)) as u8);
    }
}

fn leb(mut v: u32, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push((v & 0x7F) as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn token(s: &str, codes: &HashMap<&str, usize>, out: &mut Vec<u8>) {
    if s.is_empty() {
        out.push(EMPTY);
    } else if let Some(&k) = codes.get(s) {
        if k < 128 {
            out.push(k as u8);
        } else {
            out.push(0x80 + ((k - 128) >> 8) as u8);
            out.push(((k - 128) & 0xFF) as u8);
        }
    } else {
        out.push(EMPTY + s.len() as u8);
        pack6(s, out);
    }
}

fn record(
    id: u32,
    prev: Option<u32>,
    sl: &[&str; 3],
    codes: &HashMap<&str, usize>,
    out: &mut Vec<u8>,
) {
    leb(prev.map_or(id, |p| id - p), out);
    for s in sl {
        token(s, codes, out);
    }
}

/// Whole pages for a section of n bytes and a quarter spare (4.1 rule 4): max(1, ceil(n * 1.25 / 4096)).
fn pages_for(n: usize) -> usize {
    (5 * n).div_ceil(4 * PAGE).max(1)
}

/// Format C written fresh (iddb-compact.md 4.1), byte-identical to `iddb_write.encode_c`.
pub fn encode_c(records: &[Record]) -> Result<Database, IddbError> {
    let recs = prepare(records);
    if recs.is_empty() {
        return Err(IddbError::NoRecords);
    }
    let pages = encode_prepared(&recs);
    Ok(Database {
        pages,
        records: recs,
    })
}

fn encode_prepared(recs: &[Record]) -> Vec<[u8; PAGE]> {
    let sl: Vec<[&str; 3]> = recs.iter().map(|r| slots(&r.text)).collect();
    // the dictionary (4.1 rule 2): an entry when its uses as a code plus the string once cost less than as literals
    // (2-byte codes counted); the most used first, then by string
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for s in sl.iter().flatten().filter(|s| !s.is_empty()) {
        *uses.entry(*s).or_default() += 1;
    }
    let mut words: Vec<&str> = uses
        .iter()
        .filter(|&(s, &n)| n * lit(s) > n * 2 + lit(s) + 3)
        .map(|(&s, _)| s)
        .collect();
    words.sort_by(|a, b| uses[b].cmp(&uses[a]).then(a.cmp(b)));
    words.truncate(DICT_MAX);
    let codes: HashMap<&str, usize> = words.iter().enumerate().map(|(k, &s)| (s, k)).collect();

    // records into pages in ID order, a page closed when the next record would take it past PAGE_FILL
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let (mut cur, mut used) = (Vec::new(), 2usize);
    let mut buf = Vec::new();
    for (i, r) in recs.iter().enumerate() {
        buf.clear();
        record(
            r.id,
            cur.last().map(|&j: &usize| recs[j].id),
            &sl[i],
            &codes,
            &mut buf,
        );
        if !cur.is_empty() && used + buf.len() > PAGE_FILL {
            groups.push(std::mem::take(&mut cur));
            buf.clear();
            record(r.id, None, &sl[i], &codes, &mut buf);
            used = 2 + buf.len();
        } else {
            used += buf.len();
        }
        cur.push(i);
    }
    groups.push(cur);

    let mut strings = Vec::new();
    let mut table = Vec::new();
    for s in &words {
        table.extend_from_slice(&(strings.len() as u32).to_le_bytes()[..3]);
        strings.push(s.len() as u8);
        pack6(s, &mut strings);
    }
    let at_index = 1;
    let at_table = at_index + pages_for(5 * groups.len());
    let at_strings = at_table + pages_for(table.len());
    let first = at_strings + pages_for(strings.len());
    let total = first + groups.len();
    let mut pages = vec![[0xFFu8; PAGE]; total];
    let put = |pages: &mut Vec<[u8; PAGE]>, at: usize, data: &[u8]| {
        for (k, chunk) in data.chunks(PAGE).enumerate() {
            pages[at + k][..chunk.len()].copy_from_slice(chunk);
        }
    };

    let mut index = Vec::with_capacity(5 * groups.len());
    for (k, g) in groups.iter().enumerate() {
        index.extend_from_slice(&recs[g[0]].id.to_le_bytes()[..3]);
        index.extend_from_slice(&((first + k) as u16).to_le_bytes());
        let mut b = Vec::with_capacity(PAGE);
        b.extend_from_slice(&(g.len() as u16).to_le_bytes());
        let mut prev = None;
        for &i in g {
            record(recs[i].id, prev, &sl[i], &codes, &mut b);
            prev = Some(recs[i].id);
        }
        put(&mut pages, first + k, &b);
    }
    put(&mut pages, at_index, &index);
    put(&mut pages, at_table, &table);
    put(&mut pages, at_strings, &strings);

    let h = &mut pages[0];
    h[..4].copy_from_slice(b"IdC\0");
    h[4] = 1;
    h[5] = recs.iter().map(|r| r.text.len()).max().unwrap_or(0) as u8;
    h[6..8].copy_from_slice(&(first as u16).to_le_bytes());
    h[8..12].copy_from_slice(&(recs.len() as u32).to_le_bytes());
    h[12..16].copy_from_slice(&((total * PAGE) as u32).to_le_bytes());
    h[16..20].copy_from_slice(&((at_index * PAGE) as u32).to_le_bytes());
    h[20..22].copy_from_slice(&(groups.len() as u16).to_le_bytes());
    h[22..24].copy_from_slice(&(words.len() as u16).to_le_bytes());
    h[24..28].copy_from_slice(&((at_table * PAGE) as u32).to_le_bytes());
    h[28..32].copy_from_slice(&((at_strings * PAGE) as u32).to_le_bytes());
    debug_assert!(h[C_HEADER..].iter().all(|&b| b == 0xFF));
    pages
}

/// Image address of a database offset (iddb-compact.md 2).
fn db_addr(off: u32) -> u32 {
    if off < AREA1_SIZE {
        AREA1 + off
    } else {
        AREA2 + (off - AREA1_SIZE)
    }
}

/// The database space a radio with this `openfw_end` (physical) has, in bytes, as the radio's `room()` counts it
/// (area 1, then area 2 up to the end), rounded down to whole pages.
pub fn room(openfw_end_phys: u32) -> usize {
    let end = openfw_end_phys.saturating_sub(DM32_PHYS_BASE);
    let r = if end > AREA2 {
        AREA1_SIZE + (end - AREA2)
    } else if end <= AREA1 {
        0
    } else {
        (end - AREA1).min(AREA1_SIZE)
    };
    r as usize / PAGE * PAGE
}

/// Each page at its image address (physical = image + [`DM32_PHYS_BASE`]), page 0 (the header) first. A database
/// that doesn't fit the radio's room is refused with the number of records (the lowest IDs) that would.
pub fn place(db: &Database, openfw_end_phys: u32) -> Result<Vec<(u32, [u8; PAGE])>, IddbError> {
    let room = room(openfw_end_phys);
    if db.size() > room {
        // the largest prefix that fits (4.1 rule 5 drops from the top of the ID range), by binary search. It assumes
        // the size grows with the prefix, which the dictionary can bend slightly; a reported fit is still always valid
        // (`lo` only ever moves to a prefix that was encoded and fits), at worst a few records short of the largest
        let (mut lo, mut hi) = (0, db.records.len());
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if encode_prepared(&db.records[..mid]).len() * PAGE <= room {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        return Err(IddbError::TooBig {
            fit: lo,
            size: db.size(),
            room,
        });
    }
    Ok(db
        .pages
        .iter()
        .enumerate()
        .map(|(p, page)| (db_addr((p * PAGE) as u32), *page))
        .collect())
}

// --- reading, as the radio does (dmr_iddb.c) ---

fn le(b: &[u8]) -> u32 {
    b.iter().rev().fold(0, |v, &x| v << 8 | x as u32)
}

fn unpack6(c: u8) -> char {
    ALPHABET[(c & 0x3F) as usize] as char
}

/// A format C header that passed the radio's checks (`compact_init`).
#[derive(Debug, Clone, Copy)]
struct Compact {
    size: u32,
    index: u32,
    pages: u32,
    dict: u32,
    table: u32,
    strings: u32,
}

/// Format N / n / BCD (`dmr_iddb_init`).
#[derive(Debug, Clone, Copy)]
struct Plain {
    packed: bool,
    rec: u32,
    per_area1: u32,
    area2: u32,
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    None,
    Compact(Compact),
    Plain(Plain),
}

/// The database a radio holds, as its reader sees it: format letter and count (both "none" for a header the radio
/// rejects), lookups through the read callback.
pub struct Decoded<F> {
    read: F,
    format: Option<char>,
    count: u32,
    kind: Kind,
}

impl<F> std::fmt::Debug for Decoded<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Decoded {{ format: {:?}, count: {} }}",
            self.format, self.count
        )
    }
}

/// [`decode_in`] for the DM-32UV's `openfw_end`.
pub fn decode<F: Fn(u32, usize) -> Vec<u8>>(read: F) -> Result<Decoded<F>, IddbError> {
    decode_in(read, DM32_OPENFW_END)
}

/// The database through `read(image address, n)`, with the radio's header checks for a radio whose `openfw_end` is
/// `openfw_end_phys` (its room bounds the sections). Reads the header only.
pub fn decode_in<F: Fn(u32, usize) -> Vec<u8>>(
    read: F,
    openfw_end_phys: u32,
) -> Result<Decoded<F>, IddbError> {
    let mut d = Decoded {
        read,
        format: None,
        count: 0,
        kind: Kind::None,
    };
    let end = openfw_end_phys.saturating_sub(DM32_PHYS_BASE);
    let radio_room = |area2: u32| -> u32 {
        if end > area2 {
            AREA1_SIZE + (end - area2)
        } else if end <= AREA1 {
            0
        } else {
            (end - AREA1).min(AREA1_SIZE)
        }
    };
    if radio_room(AREA2) < N_HEADER {
        return Ok(d);
    }
    let h = d.get(AREA1, C_HEADER)?;
    if &h[..2] != b"Id" {
        return Ok(d);
    }
    if h[2] == b'C' && h[3] == 0 {
        let space = radio_room(AREA2);
        let (count, size, index, table) = (
            le(&h[8..12]),
            le(&h[12..16]),
            le(&h[16..20]),
            le(&h[24..28]),
        );
        let (strings, pages, dict) = (le(&h[28..32]), le(&h[20..22]), le(&h[22..24]));
        let p = PAGE as u32;
        let bad = space < C_HEADER as u32
            || h[4] != 1
            || count == 0
            || count > COUNT_MAX
            || pages == 0
            || dict > DICT_MAX as u32
            || size > space
            || size % p != 0
            || index < p
            || index > size
            || 5 * pages > size - index
            || table < p
            || table > size
            || 3 * dict > size - table
            || strings < p
            || strings > size;
        if !bad {
            d.format = Some('C');
            d.count = count;
            d.kind = Kind::Compact(Compact {
                size,
                index,
                pages,
                dict,
                table,
                strings,
            });
        }
        return Ok(d);
    }
    if h[3] < 0x4A {
        return Ok(d); // format C to a build without it, or garbage: no database
    }
    let packed = h[2] == b'N' || h[2] == b'n';
    let rec = (h[3] - 0x4A) as u32;
    let count = le(&h[8..12]);
    let id_len = if packed { 3 } else { 4 };
    if rec <= id_len || rec > RECORD_MAX || count == 0 || count > COUNT_MAX {
        return Ok(d);
    }
    let per_area1 = (AREA1_SIZE - N_HEADER) / rec;
    let area2 = if h[2] == b'n' { AREA2_VP } else { AREA2 };
    let space = radio_room(area2);
    let fits = if count <= per_area1 {
        N_HEADER + count * rec <= space
    } else {
        space > AREA1_SIZE && (count - per_area1) * rec <= space - AREA1_SIZE
    };
    if fits {
        d.format = Some(h[2] as char);
        d.count = count;
        d.kind = Kind::Plain(Plain {
            packed,
            rec,
            per_area1,
            area2,
        });
    }
    Ok(d)
}

/// Bytes of a database read in order through a 32-byte window, nothing at or past `end` (the radio's `reader_t`).
struct Cursor<'a, F> {
    d: &'a Decoded<F>,
    /// The offset of the next byte.
    off: u32,
    end: u32,
    /// The window: bytes from `win_off`.
    win: Vec<u8>,
    win_off: u32,
}

impl<'a, F: Fn(u32, usize) -> Vec<u8>> Cursor<'a, F> {
    fn new(d: &'a Decoded<F>, off: u32, end: u32) -> Self {
        Cursor {
            d,
            off,
            end,
            win: Vec::new(),
            win_off: 0,
        }
    }

    fn next(&mut self) -> Option<u8> {
        if self.off >= self.end {
            return None;
        }
        let k = self.off.wrapping_sub(self.win_off) as usize;
        if self.off < self.win_off || k >= self.win.len() {
            self.win = self
                .d
                .db_bytes(self.off, (self.end - self.off).min(32) as usize)
                .ok()?;
            self.win_off = self.off;
        }
        let b = self.win[(self.off - self.win_off) as usize];
        self.off += 1;
        Some(b)
    }
}

/// A token: a dictionary code, a literal (its characters and where they start), or empty.
enum Token {
    Empty,
    Code(u32),
    Literal { at: u32, chars: u32 },
}

impl<F: Fn(u32, usize) -> Vec<u8>> Decoded<F> {
    /// The header's letter (`C`, `N`, `n`, another for a BCD database) when the radio takes it, else None.
    pub fn format(&self) -> Option<char> {
        self.format
    }

    /// Records the header counts (0 without a database).
    pub fn count(&self) -> u32 {
        self.count
    }

    fn get(&self, addr: u32, n: usize) -> Result<Vec<u8>, IddbError> {
        let b = (self.read)(addr, n);
        if b.len() < n {
            return Err(IddbError::ShortRead {
                addr,
                want: n,
                got: b.len(),
            });
        }
        Ok(b)
    }

    /// n bytes at a database offset; they may run from area 1 into area 2 (`c_read`).
    fn db_bytes(&self, mut off: u32, mut n: usize) -> Result<Vec<u8>, IddbError> {
        let mut out = Vec::with_capacity(n);
        while n > 0 {
            let k = if off < AREA1_SIZE {
                n.min((AREA1_SIZE - off) as usize)
            } else {
                n
            };
            out.extend(self.get(db_addr(off), k)?);
            off += k as u32;
            n -= k;
        }
        Ok(out)
    }

    /// The text the radio shows for `id` (`dmr_iddb_lookup`, without the cut to the screen's name length), or None:
    /// not in the database, no database, or anything the radio stops at on the way.
    pub fn lookup(&self, id: u32) -> Option<String> {
        if id == 0 || self.count == 0 {
            return None;
        }
        match self.kind {
            Kind::None => None,
            Kind::Compact(c) => self.compact_lookup(&c, id),
            Kind::Plain(p) => self.plain_lookup(&p, id),
        }
    }

    fn compact_lookup(&self, c: &Compact, id: u32) -> Option<String> {
        let entry = |i: u32| self.db_bytes(c.index + 5 * i, 5).ok();
        let (mut lo, mut hi) = (0, c.pages);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if le(&entry(mid)?[..3]) <= id {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return None;
        }
        let at = le(&entry(lo - 1)?[3..]) * PAGE as u32;
        if at < PAGE as u32 || at + PAGE as u32 > c.size {
            return None;
        }
        let mut r = Cursor::new(self, at, at + PAGE as u32);
        let count = r.next()? as u32 | (r.next()? as u32) << 8;
        let mut rid = 0u32;
        for i in 0..count {
            let v = leb_read(&mut r)?;
            rid = if i == 0 { v } else { rid.wrapping_add(v) };
            let t = [
                token_read(&mut r)?,
                token_read(&mut r)?,
                token_read(&mut r)?,
            ];
            if rid == id {
                return self.compact_text(c, &t);
            }
            if rid > id {
                return None;
            }
        }
        None
    }

    /// `compact_text`: each token's characters, a space between, cut to 48, trailing spaces trimmed.
    fn compact_text(&self, c: &Compact, t: &[Token; 3]) -> Option<String> {
        let mut out = String::new();
        for tok in t {
            let (mut r, chars) = match *tok {
                Token::Empty => continue,
                Token::Literal { at, chars } => (Cursor::new(self, at, c.size), chars),
                Token::Code(k) => {
                    if k >= c.dict {
                        return None;
                    }
                    let e = self.db_bytes(c.table + 3 * k, 3).ok()?;
                    let mut r = Cursor::new(self, c.strings + le(&e), c.size);
                    let n = r.next()?;
                    if n == 0 || n as usize > TEXT_MAX {
                        return None;
                    }
                    (r, n as u32)
                }
            };
            if !out.is_empty() && out.len() < TEXT_MAX {
                out.push(' ');
            }
            let (mut acc, mut bits) = (0u32, 0u32);
            for _ in 0..chars {
                while bits < 6 {
                    acc = (acc << 8 | r.next()? as u32) & 0xFFFF;
                    bits += 8;
                }
                bits -= 6;
                if out.len() < TEXT_MAX {
                    out.push(unpack6((acc >> bits) as u8));
                }
            }
        }
        Some(out.trim_end_matches(' ').to_string())
    }

    fn plain_addr(&self, p: &Plain, i: u32) -> u32 {
        if i < p.per_area1 {
            AREA1 + N_HEADER + i * p.rec
        } else {
            p.area2 + (i - p.per_area1) * p.rec
        }
    }

    fn plain_record(&self, p: &Plain, i: u32) -> Option<(u32, String)> {
        let r = self.get(self.plain_addr(p, i), p.rec as usize).ok()?;
        let id = if p.packed {
            le(&r[..3])
        } else {
            // 8 BCD digits in a LE word; 0 if malformed
            let w = le(&r[..4]);
            let mut v = 0u32;
            for k in (0..8).rev() {
                let d = (w >> (4 * k)) & 0xF;
                if d > 9 {
                    return Some((0, String::new()));
                }
                v = v * 10 + d;
            }
            v
        };
        let mut s = String::new();
        if p.packed {
            let t = &r[3..];
            let chars = (p.rec - 3) * 4 / 3;
            for j in 0..chars.min(TEXT_MAX as u32) {
                let bit = 6 * j;
                let hi = t[(bit / 8) as usize] as u16;
                let lo = t.get((bit / 8 + 1) as usize).copied().unwrap_or(0) as u16;
                s.push(unpack6(((hi << 8 | lo) >> (10 - bit % 8)) as u8));
            }
        } else {
            for &c in r[4..].iter().take(TEXT_MAX) {
                if c == 0 || c == 0xFF {
                    break;
                }
                s.push(if (0x20..0x7F).contains(&c) {
                    c as char
                } else {
                    '?'
                });
            }
        }
        Some((id, s.trim_end_matches(' ').to_string()))
    }

    fn plain_lookup(&self, p: &Plain, id: u32) -> Option<String> {
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let (rid, text) = self.plain_record(p, mid)?;
            if rid == id {
                return Some(text);
            }
            if rid < id {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        None
    }

    /// Every record, in index order (reads the whole database). Format C as `iddb_read.Database.records`: a page the
    /// radio would stop at is an error here.
    pub fn records(&self) -> Result<Vec<Record>, IddbError> {
        match self.kind {
            Kind::None => Ok(Vec::new()),
            Kind::Plain(p) => (0..self.count)
                .map(|i| {
                    self.plain_record(&p, i)
                        .map(|(id, text)| Record { id, text })
                        .ok_or(IddbError::Corrupt {
                            page: 0,
                            at: i as usize,
                        })
                })
                .collect(),
            Kind::Compact(c) => {
                let mut out = Vec::with_capacity(self.count as usize);
                for i in 0..c.pages {
                    let page = le(&self.db_bytes(c.index + 5 * i, 5)?[3..]);
                    self.compact_page(&c, page, &mut out)?;
                }
                Ok(out)
            }
        }
    }

    fn compact_page(&self, c: &Compact, page: u32, out: &mut Vec<Record>) -> Result<(), IddbError> {
        let at = page * PAGE as u32;
        let mut r = Cursor::new(self, at, at + PAGE as u32);
        let bad = |r: &Cursor<F>| IddbError::Corrupt {
            page,
            at: (r.off - at) as usize,
        };
        let count = match (r.next(), r.next()) {
            (Some(a), Some(b)) => a as u32 | (b as u32) << 8,
            _ => return Err(bad(&r)),
        };
        let mut rid = 0u32;
        for i in 0..count {
            let v = leb_read(&mut r).ok_or_else(|| bad(&r))?;
            rid = if i == 0 { v } else { rid.wrapping_add(v) };
            let t = [
                token_read(&mut r).ok_or_else(|| bad(&r))?,
                token_read(&mut r).ok_or_else(|| bad(&r))?,
                token_read(&mut r).ok_or_else(|| bad(&r))?,
            ];
            let text = self.compact_text(c, &t).ok_or_else(|| bad(&r))?;
            out.push(Record { id: rid, text });
        }
        Ok(())
    }
}

/// A LEB128 number of at most four bytes (the radio stops at a fifth).
fn leb_read<F: Fn(u32, usize) -> Vec<u8>>(r: &mut Cursor<F>) -> Option<u32> {
    let (mut v, mut shift) = (0u32, 0u32);
    loop {
        let b = r.next()?;
        if shift > 21 {
            return None;
        }
        v |= ((b & 0x7F) as u32) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            return Some(v);
        }
    }
}

fn token_read<F: Fn(u32, usize) -> Vec<u8>>(r: &mut Cursor<F>) -> Option<Token> {
    let b = r.next()?;
    Some(match b {
        0x00..=0x7F => Token::Code(b as u32),
        0x80..=0xBF => Token::Code(128 + (((b - 0x80) as u32) << 8) + r.next()? as u32),
        EMPTY => Token::Empty,
        0xC1..=0xF0 => {
            let chars = (b - EMPTY) as u32;
            let at = r.off;
            for _ in 0..(6 * chars).div_ceil(8) {
                r.next()?;
            }
            Token::Literal { at, chars }
        }
        _ => return None,
    })
}
