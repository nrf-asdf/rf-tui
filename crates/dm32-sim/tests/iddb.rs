//! The DMR ID database on the firmware profile: X writes beyond the codeplug image (cps_openfw.c `writable`
//! :359-377), the CODEPLUG INFO reply (cps_fast.c `op_info` :303-320) and the IDDB command (debuglink_iddb.c,
//! dmr_iddb.c), with the reader's cache that follows `codeplug_serial()` (dmr_iddb.c:398-404).

use std::time::Duration;

use dm32_codeplug::iddb::{self, Record};
use dm32_proto::cps::{close_c5, x_commit, x_merge, x_prepare};
use dm32_proto::debuglink::{Decoder, encode};
use dm32_proto::iddb::{Lookup, parse_lookup};
use dm32_proto::transport::Transport;
use dm32_sim::{JournalStep, PowerCut, SimConfig, SimHandle, SimRadio};

const BASE: u32 = 0x70_0000;
const PAGE: usize = 4096;

fn ask(r: &mut impl Transport, req: &[u8]) -> Vec<u8> {
    r.write_all(req).unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = r.read(&mut buf, Duration::ZERO).unwrap();
        if n == 0 {
            return out;
        }
        out.extend_from_slice(&buf[..n]);
    }
}

fn fw() -> (SimRadio, SimHandle) {
    let r = SimRadio::new(SimConfig::firmware_dm32());
    let h = r.handle();
    (r, h)
}

/// A debug-link request: (reply cmd, payload).
fn debug(r: &mut SimRadio, cmd: u8, payload: &[u8]) -> (u8, Vec<u8>) {
    let reply = ask(r, &encode(cmd, 9, payload).unwrap());
    let mut d = Decoder::new();
    d.feed(&reply);
    let f = d.next_frame().expect("a frame").expect("valid");
    assert_eq!(f.seq, 9);
    (f.cmd, f.payload)
}

/// IDDB for `id`: the parsed reply after status 0.
fn lookup(r: &mut SimRadio, id: u32) -> Lookup {
    let (cmd, p) = debug(r, 0x1F, &id.to_le_bytes());
    assert_eq!((cmd, p[0]), (0x9F, 0), "status");
    parse_lookup(&p[1..]).unwrap()
}

fn none() -> Lookup {
    Lookup {
        format: 0,
        records: 0,
        found: false,
        text: String::new(),
    }
}

/// Synthetic users (never RadioID data): IDs 3100001.., a few repeated names and towns.
fn users(n: u32) -> Vec<Record> {
    let first = ["Alice", "Bob", "Carol", "Dave", "Erin"];
    let town = ["Springfield", "Shelbyville", "Ogdenville"];
    (0..n)
        .map(|i| Record {
            id: 3_100_001 + i * 7,
            text: format!(
                "ZZ{}T{} {} {}",
                i % 10,
                i,
                first[(i % 5) as usize],
                town[(i % 3) as usize]
            ),
        })
        .collect()
}

/// Every page of `recs`' database at its image address, page 0 first (`place`).
fn pages(recs: &[Record]) -> Vec<(u32, [u8; PAGE])> {
    iddb::place(&iddb::encode_c(recs).unwrap(), 0xF0_0000).unwrap()
}

/// One page written with raw frames at image `img`; returns the X 3 reply.
fn write_page(r: &mut SimRadio, img: u32, data: &[u8]) -> Vec<u8> {
    assert_eq!(ask(r, &x_prepare((BASE + img) / 4096)), [0x58, 0x01]);
    for (i, c) in data.chunks(1024).enumerate() {
        assert_eq!(
            ask(r, &x_merge(BASE + img + 1024 * i as u32, c).unwrap()),
            [0x58, 0x02]
        );
    }
    ask(r, &x_commit())
}

/// The database written in the order a host writes it (iddb-compact.md 4.3): page 0 last. No `C 5`.
fn write_db(r: &mut SimRadio, pages: &[(u32, [u8; PAGE])]) {
    for (a, p) in pages.iter().skip(1).chain(pages.iter().take(1)) {
        assert_eq!(write_page(r, *a, p), [0x58, 0x03], "page at {a:#x}");
    }
}

fn close(r: &mut SimRadio) {
    // C 5 is answered '-' (cps_openfw.c:478-489 `cmd_control`)
    assert_eq!(ask(r, &close_c5()), [0x2D]);
}

fn sector(flash: &[u8], phys: u32) -> &[u8] {
    &flash[phys as usize..phys as usize + PAGE]
}

// --- X writes beyond the codeplug image (cps_openfw.c:359-377) ---

#[test]
fn x_writes_land_beyond_the_codeplug_image() {
    let (mut r, h) = fw();
    let before = h.flash();
    let targets = [0x75_0000u32, 0x78_F000, 0x7D_8000, 0x82_0000, 0xEF_F000];
    for (k, &phys) in targets.iter().enumerate() {
        let data: Vec<u8> = (0..PAGE).map(|i| (i as u8) ^ (k as u8 + 1)).collect();
        assert_eq!(write_page(&mut r, phys - BASE, &data), [0x58, 0x03]);
        assert_eq!(sector(&h.flash(), phys), &data[..], "{phys:#x}");
    }
    // through the journal, one sector rewrite each (storage.c :471-513)
    assert_eq!(h.storage_stats().sector_writes, targets.len() as u32);
    assert_eq!(h.commits(), targets.len() as u32);
    // nothing else moved: the codeplug image and everything between the targets is as it was
    let after = h.flash();
    for (i, (a, b)) in before.iter().zip(&after).enumerate() {
        let a_phys = i as u32;
        let journal = (0x71_9000..0x71_B000).contains(&a_phys);
        if !journal
            && !targets
                .iter()
                .any(|&t| (t..t + PAGE as u32).contains(&a_phys))
        {
            assert_eq!(a, b, "byte {a_phys:#x} changed");
        }
    }
}

#[test]
fn x_writes_beyond_the_image_survive_power_cuts() {
    let new = vec![0x5A; PAGE];
    for (k, step) in JournalStep::ALL.into_iter().enumerate() {
        let (mut r, h) = fw();
        let old = sector(&h.flash(), 0x7D_8000).to_vec();
        h.power_cut_at(Some(PowerCut {
            step,
            nth_sector: 1,
        }));
        assert!(write_page(&mut r, 0xD_8000, &new).is_empty(), "{step:?}");
        assert!(!h.powered());
        h.power_cut_at(None);
        h.boot();
        let got = sector(&h.flash(), 0x7D_8000).to_vec();
        assert!(got == old || got == new, "{step:?}: neither old nor new");
        // before the journal header is whole (the first five steps) the boot finds no record: the old sector. From
        // the target's erase on the header is whole, and the boot's replay finishes the rewrite: the new sector
        let want = if k < 5 { &old } else { &new };
        assert_eq!(&got, want, "{step:?}: what the boot leaves");
    }
}

#[test]
fn x1_refused_outside_writable() {
    // cps_openfw.c:366-370 the settings ring, the journal and the native codeplug; :375-376 neither image (the
    // calibration copy at 0x710000, the satellite and stub sectors), past the chip (:363)
    let refused = [
        0x710u32, 0x711, 0x718, 0x719, 0x71A, 0x71B, 0x71F, 0xF00, 0xFFF, 0x1000,
    ];
    for s in refused {
        let (mut r, h) = fw();
        assert_eq!(ask(&mut r, &x_prepare(s)), [0x2D], "sector {s:#X}");
        assert_eq!(h.pending(), None);
    }
    // the database areas: area 1 0x750000..0x790000, area 2 0x7D8000..openfw_end
    for s in [0x750u32, 0x78F, 0x7D8, 0xEFF] {
        let (mut r, _) = fw();
        assert_eq!(ask(&mut r, &x_prepare(s)), [0x58, 0x01], "sector {s:#X}");
    }
    // the map's openfw_end bounds it (:376), not the chip
    let mut c = SimConfig::firmware_dm32();
    c.flash_map.as_mut().unwrap().openfw_end = 0xE0_0000;
    let mut r = SimRadio::new(c);
    assert_eq!(ask(&mut r, &x_prepare(0xE00)), [0x2D]);
    assert_eq!(ask(&mut r, &x_prepare(0xDFF)), [0x58, 0x01]);
}

// --- CODEPLUG INFO (cps_fast.c :303-320, :603-659; debuglink.c:893-898) ---

#[test]
fn codeplug_info_reports_openfw_end() {
    let (mut r, _) = fw();
    let (cmd, p) = debug(&mut r, 0x1C, &[0]);
    assert_eq!(cmd, 0x9C);
    let mut want = vec![0u8, 1, 2]; // OK, version 1, flags: storage ready, no staging (board.c has no staging area)
    want.extend_from_slice(&4096u16.to_le_bytes());
    want.extend_from_slice(&[16, 61]);
    want.extend_from_slice(&1000u16.to_le_bytes());
    for v in [0x1_0000u32, 0x2_0000, 0x80_0000, 0x70_0000] {
        want.extend_from_slice(&v.to_le_bytes());
    }
    want.extend_from_slice(&0u16.to_le_bytes());
    assert_eq!(p, want);
    assert_eq!(p.len(), 27);
    assert_eq!(
        u32::from_le_bytes(p[17..21].try_into().unwrap()) + 0x70_0000,
        0xF0_0000
    );

    // another map's openfw_end
    let mut c = SimConfig::firmware_dm32();
    c.flash_map.as_mut().unwrap().openfw_end = 0xE0_0000;
    let mut r = SimRadio::new(c);
    let (_, p) = debug(&mut r, 0x1C, &[0]);
    assert_eq!(&p[17..21], &0x70_0000u32.to_le_bytes());

    // a foreign region: flags without bit 1
    let mut r = SimRadio::new(SimConfig::firmware_dm32().foreign_region());
    assert_eq!(debug(&mut r, 0x1C, &[0]).1[2], 0);
}

#[test]
fn codeplug_info_refusals() {
    // built without CONFIG_CPS_FAST: status 4 (debuglink.c:896-897)
    let mut c = SimConfig::firmware_dm32();
    c.cps_fast = false;
    let mut r = SimRadio::new(c);
    assert_eq!(debug(&mut r, 0x1C, &[0]), (0x9C, vec![4]));
    // no flash map: status 4 (cps_fast.c:621-623)
    let mut r = SimRadio::new(SimConfig::firmware_dm32().no_flash_map());
    assert_eq!(debug(&mut r, 0x1C, &[0]), (0x9C, vec![4]));
    // no operation: status 2 (:618-620)
    let (mut r, _) = fw();
    assert_eq!(debug(&mut r, 0x1C, &[]), (0x9C, vec![2]));
    // an unknown operation: status 2 (:656-657)
    assert_eq!(debug(&mut r, 0x1C, &[11]), (0x9C, vec![2]));
    // the programming lock closed: refused (:614-616)
    let mut c = SimConfig::firmware_dm32();
    c.programming_locked = true;
    let mut r = SimRadio::new(c);
    assert_eq!(debug(&mut r, 0x1C, &[0]), (0x9C, vec![7]));
    // the web app's fake has no such command: status 1
    let mut r = SimRadio::new(SimConfig::jsfake_dm32());
    assert_eq!(debug(&mut r, 0x1C, &[0]), (0x9C, vec![1]));
}

// --- IDDB (debuglink_iddb.c, dmr_iddb.c) ---

#[test]
fn lookup_none_then_written() {
    let recs = users(400);
    let pages = pages(&recs);
    assert!(pages.len() >= 3);
    let (mut r, _) = fw();
    assert_eq!(lookup(&mut r, recs[0].id), none());
    assert_eq!(lookup(&mut r, 0), none());

    write_db(&mut r, &pages);
    close(&mut r);

    let n = recs.len() as u32;
    for rec in [&recs[0], &recs[123], &recs[399]] {
        let l = lookup(&mut r, rec.id);
        assert_eq!((l.format, l.records, l.found), (b'C', n, true));
        assert_eq!(l.text, iddb::clean(&rec.text));
    }
    // an ID between two records, and 0 (the database only): format and count, nothing found
    let miss = lookup(&mut r, recs[5].id + 1);
    assert_eq!((miss.format, miss.records, miss.found), (b'C', n, false));
    assert!(miss.text.is_empty());
    let zero = lookup(&mut r, 0);
    assert_eq!((zero.format, zero.records, zero.found), (b'C', n, false));
}

#[test]
fn page0_invalid_reads_as_no_database() {
    let recs = users(400);
    let pages = pages(&recs);
    let (mut r, h) = fw();
    write_db(&mut r, &pages);
    close(&mut r);
    assert!(lookup(&mut r, recs[7].id).found);

    // page 0 invalidated (erased), every other page left: no database (dmr_iddb.c:363-366, no 'Id')
    assert_eq!(write_page(&mut r, pages[0].0, &[0xFF; PAGE]), [0x58, 0x03]);
    close(&mut r);
    assert_eq!(lookup(&mut r, recs[7].id), none());
    assert_eq!(sector(&h.flash(), BASE + pages[1].0), &pages[1].1[..]);

    // an 'Id' header the reader rejects: a format C version other than 1 (:150)
    let mut bad = pages[0].1;
    bad[4] = 2;
    assert_eq!(write_page(&mut r, pages[0].0, &bad), [0x58, 0x03]);
    close(&mut r);
    assert_eq!(lookup(&mut r, recs[7].id), none());

    // the real header again: the database is back
    assert_eq!(write_page(&mut r, pages[0].0, &pages[0].1), [0x58, 0x03]);
    close(&mut r);
    assert!(lookup(&mut r, recs[7].id).found);
}

#[test]
fn lookup_cache_follows_the_codeplug_serial() {
    let recs = users(400);
    let pages = pages(&recs);
    let id = recs[42].id;

    // checked once with no database: the answer is kept until codeplug_serial() moves (dmr_iddb.c:398-404), which a
    // session that committed does at its end (cps_openfw.c:98-106 `codeplug_written`)
    let (mut r, _) = fw();
    assert_eq!(lookup(&mut r, id), none());
    write_db(&mut r, &pages);
    assert_eq!(lookup(&mut r, id), none(), "before C 5: the old header");
    close(&mut r);
    assert!(lookup(&mut r, id).found, "after C 5: re-read");

    // the session's 10 s time-out ends it too (cps_openfw.c:697-700)
    let (mut r, h2) = fw();
    assert_eq!(lookup(&mut r, id), none());
    write_db(&mut r, &pages);
    assert_eq!(lookup(&mut r, id), none());
    h2.advance(10_001);
    assert!(lookup(&mut r, id).found, "after the session time-out");

    // never checked before the write: the first lookup reads the header as it is now, C 5 or not
    let (mut r, h) = fw();
    write_db(&mut r, &pages);
    assert!(lookup(&mut r, id).found);
    close(&mut r);
    assert!(lookup(&mut r, id).found);

    // the header is cached, the records are not (compact_lookup reads the flash each time, dmr_iddb.c:294-352): page 0
    // erased behind the reader's back still answers from the old header ...
    h.poke(BASE + pages[0].0, &[0xFF; PAGE]);
    assert!(lookup(&mut r, id).found);
    // ... a session that commits nothing does not move the serial (cps_openfw.c:98-106) ...
    close(&mut r);
    assert!(lookup(&mut r, id).found);
    // ... and a record page erased now is read as it is now
    for (a, _) in &pages[1..] {
        h.poke(BASE + a, &[0xFF; PAGE]);
    }
    let l = lookup(&mut r, id);
    assert_eq!((l.format, l.found), (b'C', false));

    // a restart clears the RAM cache (`db` is a static)
    let (mut r, h) = fw();
    assert_eq!(lookup(&mut r, id), none());
    write_db(&mut r, &pages);
    assert_eq!(lookup(&mut r, id), none());
    h.restart();
    assert!(lookup(&mut r, id).found);
}

#[test]
fn iddb_refusals() {
    // a payload other than the u32 ID: status 2 (debuglink_iddb.c:17-20)
    let (mut r, _) = fw();
    assert_eq!(debug(&mut r, 0x1F, &[1, 2, 3]), (0x9F, vec![2]));
    assert_eq!(debug(&mut r, 0x1F, &[1, 2, 3, 4, 5]), (0x9F, vec![2]));
    // the programming lock closed: refused before the command (debuglink.c:819-821)
    let mut c = SimConfig::firmware_dm32();
    c.programming_locked = true;
    let mut r = SimRadio::new(c);
    assert_eq!(debug(&mut r, 0x1F, &[1, 0, 0, 0]), (0x9F, vec![7]));
}
