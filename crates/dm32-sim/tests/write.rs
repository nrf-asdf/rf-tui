//! The firmware profile's write path (core/cps/cps_openfw.c, core/storage/storage.c, core/codeplug/codeplug_kv.c),
//! driven through the real `WriteGuard` where the guard would send it, and with raw frames where it would not.

use std::time::Duration;

use dm32_proto::cps::ProtoError;
use dm32_proto::cps::{close_c5, read_request, x_commit, x_merge, x_prepare};
use dm32_proto::debuglink::{Decoder, encode};
use dm32_proto::guard::{GuardError, ReadOnlyGuard, WriteGuard};
use dm32_proto::testutil::TestGates;
use dm32_proto::transport::Transport;
use dm32_sim::journal::crc32;
use dm32_sim::{JournalStep, PowerCut, SimConfig, SimHandle, SimRadio, VfoSettings};

const BASE: u32 = 0x70_0000;
const HOTSPOT: [u8; 6] = [0x75, 0x27, 0x43, 0x00, 0x75, 0x27];

fn ask(r: &mut impl Transport, req: &[u8]) -> Vec<u8> {
    r.write_all(req).unwrap();
    drain(r)
}

fn drain(r: &mut impl Transport) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        // no wait: an empty read with a timeout lets that much virtual time pass (see `quiet_reads_count`)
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

/// The shim's clock moves only when the test moves it.
fn fw_manual() -> (SimRadio, SimHandle) {
    let mut c = SimConfig::firmware_dm32();
    c.auto_clock = false;
    let r = SimRadio::new(c);
    let h = r.handle();
    (r, h)
}

fn guard(r: SimRadio, ranges: &[(u32, u32)]) -> WriteGuard<SimRadio> {
    WriteGuard::new_for_test(ReadOnlyGuard::new(r), TestGates, ranges).unwrap()
}

/// `X 1` for the image sector at `img` (4 KB aligned).
fn x1(img: u32) -> [u8; 5] {
    x_prepare((BASE + img) / 4096)
}

fn x2(img: u32, data: &[u8]) -> Vec<u8> {
    x_merge(BASE + img, data).unwrap()
}

/// GET_VIEW section `s`: (next section, text).
fn view(r: &mut SimRadio, s: u8) -> (u8, String) {
    let reply = ask(r, &encode(0x09, 3, &[s]).unwrap());
    let mut d = Decoder::new();
    d.feed(&reply);
    let f = d.next_frame().unwrap().unwrap();
    assert_eq!((f.cmd, f.payload[0]), (0x89, 0));
    (
        f.payload[5],
        String::from_utf8(f.payload[6..].to_vec()).unwrap(),
    )
}

fn key(text: &str, k: &str) -> String {
    text.lines()
        .find_map(|l| l.strip_prefix(&format!("{k}=")))
        .unwrap_or_else(|| panic!("no {k} in {text}"))
        .to_string()
}

/// A flash snapshot without the journal's two sectors (which every journaled rewrite changes).
fn no_journal(flash: &[u8]) -> Vec<u8> {
    let mut f = flash.to_vec();
    f[0x71_9000..0x71_B000].fill(0);
    f
}

/// The same for an image snapshot (physical 0x700000 on).
fn img_no_journal(img: &[u8]) -> Vec<u8> {
    let mut f = img.to_vec();
    f[0x1_9000..0x1_B000].fill(0);
    f
}

/// Physical sector `phys` of a flash snapshot.
fn sector(flash: &[u8], phys: u32) -> &[u8] {
    &flash[phys as usize..phys as usize + 4096]
}

// --- the guard's real write path ---

#[test]
fn hotspot_run_written_through_the_guard() {
    let (r, h) = fw();
    let before = h.image();
    let mut g = guard(r, &[(0x37A1, 6)]);
    g.prepare(0x3000).unwrap();
    g.merge(0x37A1, &HOTSPOT).unwrap();
    assert_eq!(g.commit().unwrap(), 0x3000);
    assert_eq!(h.commits(), 1);
    assert_eq!(h.storage_stats().sector_writes, 1);
    assert_eq!(h.sector_skips(), 0);
    // through R: the run reads back, and every other byte of the image is as it was
    let r = ask(&mut g, &read_request(2, 0x37A1, 6));
    assert_eq!(r, [&[0x52, 0, 6][..], &HOTSPOT].concat());
    let mut want = before.clone();
    want[0x37A1..0x37A7].copy_from_slice(&HOTSPOT);
    for (a, len) in [(0u32, 0x8000u16), (0x8000, 0x8000)] {
        let got = ask(&mut g, &read_request(2, a, len));
        let mut w = want[a as usize..a as usize + len as usize].to_vec();
        // a live VFO is overlaid on reads (cps_openfw.c read_flash); the default settings hold none
        if let (0, Some(live)) = (a, h.live_vfo()) {
            w[0x7590..0x7590 + 56].copy_from_slice(&live);
        }
        assert_eq!(&got[3..], &w[..], "R 2 0x{a:X}");
    }
    assert!(img_no_journal(&h.image()) == img_no_journal(&want));
    // the journal's done byte is set: nothing left to replay
    assert_eq!(h.flash()[0x71_9000 + 16], 0);
    g.close().unwrap();
    assert_eq!(h.reloads(), 1);
}

#[test]
fn idempotent_touch_skips_the_identical_sector() {
    let (r, h) = fw();
    let before = h.flash();
    let mut g = guard(r, &[(0x37A1, 6)]);
    g.prepare(0x3000).unwrap();
    g.commit().unwrap();
    assert_eq!(h.sector_skips(), 1);
    assert_eq!(h.commits(), 1);
    assert_eq!(h.storage_stats().sector_writes, 0);
    assert!(
        h.flash() == before,
        "an identical sector is not erased or programmed"
    );
}

#[test]
fn dry_run_sends_no_x() {
    let (r, h) = fw();
    let mut g = guard(r, &[(0x37A1, 6)]);
    ask(&mut g, &read_request(2, 0x3000, 0x1000));
    assert_eq!(h.x_requests(), 0);
    assert_eq!(h.log().len(), 1);
}

// --- exact echoes and the X state machine (cps_openfw.c :390-476) ---

#[test]
fn exact_echoes() {
    let (mut r, h) = fw();
    assert_eq!(ask(&mut r, &x1(0x3000)), [0x58, 0x01]);
    assert_eq!(h.pending(), Some(0x70_3000));
    assert_eq!(ask(&mut r, &x2(0x37A1, &HOTSPOT)), [0x58, 0x02]);
    assert_eq!(ask(&mut r, &x_commit()), [0x58, 0x03]);
    assert_eq!(ask(&mut r, &close_c5()), [0x2D]);
    assert_eq!(ask(&mut r, &[0x58, 0x04, 0, 0, 0, 0, 0, 0]), [0x58, 0x04]);
    assert_eq!(ask(&mut r, &[b'W', 0x01]), [b'W', 0x01]);
    assert_eq!(ask(&mut r, &[b'W', 0x05]), [0x2D]);
    assert_eq!(ask(&mut r, &[b'D', 0x07]), [b'D', 0x07, 0]);
}

#[test]
fn x1_while_pending_refuses_and_drops() {
    let (mut r, h) = fw();
    assert_eq!(ask(&mut r, &x1(0x3000)), [0x58, 0x01]);
    assert_eq!(ask(&mut r, &x1(0x4000)), [0x2D]);
    assert_eq!(h.pending(), None, "the refusal dropped the pending sector");
    assert_eq!(ask(&mut r, &x_commit()), [0x2D]);
    assert_eq!(ask(&mut r, &x2(0x3000, &[0])), [0x2D]);
    assert_eq!(h.commits(), 0);
}

#[test]
fn x2_outside_the_pending_sector_is_acked_and_ignored() {
    let (mut r, h) = fw();
    let before = h.flash();
    assert_eq!(ask(&mut r, &x1(0x3000)), [0x58, 0x01]);
    assert_eq!(ask(&mut r, &x2(0x4000, &[1, 2, 3])), [0x58, 0x02]);
    // straddling the sector's end: the part inside is merged
    assert_eq!(
        ask(&mut r, &x2(0x3FFE, &[0xA1, 0xA2, 0xA3, 0xA4])),
        [0x58, 0x02]
    );
    assert_eq!(ask(&mut r, &x_commit()), [0x58, 0x03]);
    let after = h.flash();
    let mut want = before.clone();
    want[0x70_3FFE] = 0xA1;
    want[0x70_3FFF] = 0xA2;
    assert!(
        no_journal(&after) == no_journal(&want),
        "only the two bytes inside the sector changed"
    );
}

#[test]
fn x2_and_x3_without_pending_refuse() {
    let (mut r, h) = fw();
    assert_eq!(ask(&mut r, &x2(0x3000, &[0])), [0x2D]);
    assert_eq!(ask(&mut r, &x_commit()), [0x2D]);
    assert_eq!(h.cps_stats().refused, 2);
    // an unknown X sub drops the pending sector
    ask(&mut r, &x1(0x3000));
    assert_eq!(ask(&mut r, &[0x58, 0x07, 0, 0, 0, 0, 0, 0]), [0x2D]);
    assert_eq!(h.pending(), None);
}

#[test]
fn writable_follows_the_flash_map() {
    let refused = [
        0x6FF_000u32 >> 12, // below the write floor / the image
        0x710,              // the calibration copy (0x710000..0x71FFFF is neither image)
        0x711,              // settings
        0x718,
        0x719, // journal J0
        0x71A, // journal J1
        0x71B,
        0x71F,
        0xF00, // native
        0xFFF,
        0x1000, // past the chip
    ];
    for s in refused {
        let (mut r, h) = fw();
        assert_eq!(ask(&mut r, &x_prepare(s)), [0x2D], "sector 0x{s:X}");
        assert_eq!(h.pending(), None);
    }
    for s in [0x700u32, 0x70F, 0x720, 0x9B0, 0xEFF] {
        let (mut r, _) = fw();
        assert_eq!(ask(&mut r, &x_prepare(s)), [0x58, 0x01], "sector 0x{s:X}");
    }
}

#[test]
fn foreign_region_and_no_map_refuse_every_x1() {
    for cfg in [
        SimConfig::firmware_dm32().foreign_region(),
        SimConfig::firmware_dm32().no_flash_map(),
    ] {
        let mut r = SimRadio::new(cfg);
        let h = r.handle();
        let before = h.flash();
        assert_eq!(ask(&mut r, &x1(0x3000)), [0x2D]);
        assert_eq!(ask(&mut r, &x_commit()), [0x2D]);
        assert!(h.flash() == before);
    }
    // reads still work on a foreign region
    let mut r = SimRadio::new(SimConfig::firmware_dm32().foreign_region());
    assert_eq!(ask(&mut r, &read_request(1, 0x70_0000, 4)).len(), 7);
}

#[test]
fn request_over_2048_bytes_overflows() {
    let (mut r, h) = fw_manual();
    assert_eq!(ask(&mut r, &x1(0x3000)), [0x58, 0x01]);
    // a header asking for 8 + 2041 = 2049 bytes: held until the gap, then '-'
    r.write_all(&[0x58, 0x02, 0, 0x70, 0x30, 0, 0x07, 0xF9])
        .unwrap();
    assert!(drain(&mut r).is_empty());
    h.advance(3);
    assert_eq!(drain(&mut r), [0x2D]);
    assert_eq!(h.cps_stats().overflows, 1);
    // the most that fits: 8 + 2040
    // (built by hand: `x_merge` caps a frame at 1024 data bytes, the guard's limit)
    let mut frame = vec![0x58, 0x02, 0x00, 0x70, 0x30, 0x00, 0x07, 0xF8];
    frame.extend_from_slice(&[0x11; 2040]);
    assert_eq!(frame.len(), 2048);
    assert_eq!(ask(&mut r, &frame), [0x58, 0x02]);
    // more than 2048 bytes in the buffer at once also overflows
    h.advance(3);
    r.write_all(&[0x52; 2049]).unwrap();
    h.advance(3);
    assert_eq!(drain(&mut r), [0x2D]);
    assert_eq!(h.cps_stats().overflows, 2);
}

#[test]
fn session_timeout_drops_the_pending_sector() {
    let (mut r, h) = fw_manual();
    assert_eq!(ask(&mut r, &x1(0x3000)), [0x58, 0x01]);
    h.advance(10_000);
    assert_eq!(h.pending(), Some(0x70_3000), "exactly 10 s: not yet");
    h.advance(1);
    assert_eq!(h.pending(), None);
    assert!(!h.cps_stats().session);
    assert_eq!(ask(&mut r, &x2(0x37A1, &HOTSPOT)), [0x2D]);
}

#[test]
fn session_timeout_through_the_guard() {
    let (r, h) = fw();
    let mut g = guard(r, &[(0x37A1, 6)]);
    g.prepare(0x3000).unwrap();
    h.advance(10_001);
    // the guard's own clock is real time, so it still believes the sector pending; the radio refuses
    let e = g.merge(0x37A1, &HOTSPOT).unwrap_err();
    assert!(
        matches!(
            e,
            GuardError::Proto {
                source: ProtoError::Refused { .. },
                ..
            }
        ),
        "{e}"
    );
    assert_eq!(h.commits(), 0);
}

#[test]
fn session_end_after_a_commit_reloads() {
    let (mut r, h) = fw_manual();
    ask(&mut r, &x1(0x3000));
    ask(&mut r, &x_commit());
    h.advance(10_001);
    assert_eq!(h.reloads(), 1);
    // C 5 with nothing committed since: no reload
    assert_eq!(ask(&mut r, &close_c5()), [0x2D]);
    assert_eq!(h.reloads(), 1);
}

#[test]
fn stall_flush_after_50ms() {
    let (mut r, h) = fw_manual();
    r.write_all(&[0x52, 0x01, 0x00, 0x70]).unwrap();
    h.advance(49);
    assert!(
        drain(&mut r).is_empty(),
        "short of its header's length: waits for the stall"
    );
    h.advance(1);
    // handled as what came: R 1 at 0x00700000 of length 0, refused
    assert_eq!(drain(&mut r), [0x2D]);
    assert_eq!(h.log(), [vec![0x52, 0x01, 0x00, 0x70]]);
}

#[test]
fn junk_before_a_request_is_dropped_unanswered() {
    let (mut r, h) = fw();
    let req = [&[0xFC, 0xFE, 0xFC][..], &x1(0x3000)].concat();
    assert_eq!(ask(&mut r, &req), [0x58, 0x01]);
    assert_eq!(h.cps_stats().junk, 3);
    // PSEARCH: P S E A are junk, "RCH" is a short R taken at the stall, area 'C' refused
    assert_eq!(ask(&mut r, b"PSEARCH"), [0x2D]);
}

#[test]
fn two_requests_in_one_write_are_both_handled() {
    let (mut r, h) = fw();
    let both = [&x1(0x3000)[..], &x2(0x37A1, &HOTSPOT), &x_commit()].concat();
    assert_eq!(ask(&mut r, &both), [0x58, 0x01, 0x58, 0x02, 0x58, 0x03]);
    assert_eq!(h.commits(), 1);
    assert_eq!(&h.image()[0x37A1..0x37A7], &HOTSPOT);
}

/// cps_openfw.c :437-439 is a firmware bug, modelled as it is: `req_len - 8u` on a size_t wraps for a request taken
/// with fewer than 8 bytes, so the clip does nothing and the header's length (missing bytes read as the cleared 0)
/// is merged from the zeroed buffer, and past it from whatever RAM follows.
#[test]
fn x2_length_underflow_firmware_bug() {
    // normal clip: 10 bytes came of a frame declaring 6 data bytes, 2 merged
    let (mut r, h) = fw_manual();
    let orig = h.image();
    ask(&mut r, &x1(0x3000));
    let f = x2(0x37A1, &HOTSPOT);
    r.write_all(&f[..10]).unwrap();
    h.advance(50);
    assert_eq!(drain(&mut r), [0x58, 0x02]);
    ask(&mut r, &x_commit());
    let img = h.image();
    assert_eq!(&img[0x37A1..0x37A3], &HOTSPOT[..2]);
    assert_eq!(&img[0x37A3..0x37A7], &orig[0x37A3..0x37A7]);

    // 6 bytes came (no length): the wrapped clip leaves length be16(0, 0) = 0, acknowledged, nothing merged
    let (mut r, h) = fw_manual();
    let before = h.flash();
    ask(&mut r, &x1(0x7000));
    r.write_all(&[0x58, 0x02, 0x00, 0x70, 0x75, 0x90]).unwrap();
    h.advance(50);
    assert_eq!(drain(&mut r), [0x58, 0x02]);
    ask(&mut r, &x_commit());
    assert!(h.flash() == before);

    // 7 bytes came: length 0x0100 from req[6] and the cleared req[7]; 256 zeros merged at 0x707590
    let (mut r, h) = fw_manual();
    ask(&mut r, &x1(0x7000));
    r.write_all(&[0x58, 0x02, 0x00, 0x70, 0x75, 0x90, 0x01])
        .unwrap();
    h.advance(50);
    assert_eq!(
        drain(&mut r),
        [0x58, 0x02],
        "acknowledged as if it were whole"
    );
    ask(&mut r, &x_commit());
    assert_eq!(&h.image()[0x7590..0x7690], &[0u8; 256][..]);
    assert_eq!(h.x2_overread(), 0);

    // 7 bytes with req[6] = 0xFF: length 0xFF00 runs past the 2048-byte buffer
    let (mut r, h) = fw_manual();
    ask(&mut r, &x1(0x7000));
    r.write_all(&[0x58, 0x02, 0x00, 0x70, 0x70, 0x00, 0xFF])
        .unwrap();
    h.advance(50);
    assert_eq!(drain(&mut r), [0x58, 0x02]);
    assert_eq!(h.x2_overread(), 0xFF00 - (2048 - 8));
}

// --- the journal and power cuts (storage.c :471-513, :215-247) ---

/// Writes `data` at image `img` (one sector) with raw frames; returns the X 3 reply.
fn write_sector(r: &mut SimRadio, img: u32, data: &[u8]) -> Vec<u8> {
    assert_eq!(ask(r, &x1(img & !0xFFF)), [0x58, 0x01]);
    for (i, c) in data.chunks(1024).enumerate() {
        assert_eq!(ask(r, &x2(img + 1024 * i as u32, c)), [0x58, 0x02]);
    }
    ask(r, &x_commit())
}

#[test]
fn power_cut_at_every_step_leaves_old_or_new() {
    let new = vec![0x5A; 4096];
    for step in JournalStep::ALL {
        let (mut r, h) = fw();
        let old = sector(&h.flash(), 0x70_3000).to_vec();
        h.power_cut_at(Some(PowerCut {
            step,
            nth_sector: 1,
        }));
        assert!(
            write_sector(&mut r, 0x3000, &new).is_empty(),
            "{step:?}: no reply"
        );
        assert!(!h.powered());
        assert!(
            ask(&mut r, &read_request(2, 0, 4)).is_empty(),
            "dead until boot"
        );
        h.power_cut_at(None);
        h.boot();
        let s = sector(&h.flash(), 0x70_3000).to_vec();
        // a cut before the header is whole leaves the old sector; from the target's erase on, replay finishes it
        let want_new = matches!(
            step,
            JournalStep::EraseTarget
                | JournalStep::ProgramTarget
                | JournalStep::CompareTarget
                | JournalStep::ProgramDone
        );
        assert!(s == old || s == new, "{step:?}: torn sector");
        assert_eq!(s == new, want_new, "{step:?}");
        assert_eq!(h.storage_stats().replays, u32::from(want_new), "{step:?}");
        // a second boot changes nothing (the done byte is set, or there was nothing to replay)
        let f = h.flash();
        h.boot();
        assert!(h.flash() == f, "{step:?}: replay is idempotent");
        // and the radio writes again
        assert_eq!(write_sector(&mut r, 0x3000, &new), [0x58, 0x03], "{step:?}");
        assert_eq!(sector(&h.flash(), 0x70_3000), &new[..]);
    }
}

#[test]
fn power_cut_in_the_second_sector_keeps_the_first() {
    for step in JournalStep::ALL {
        let (mut r, h) = fw();
        let old2 = sector(&h.flash(), 0x70_4000).to_vec();
        let (a, b) = (vec![0x11; 4096], vec![0x22; 4096]);
        h.power_cut_at(Some(PowerCut {
            step,
            nth_sector: 2,
        }));
        assert_eq!(write_sector(&mut r, 0x3000, &a), [0x58, 0x03]);
        assert!(write_sector(&mut r, 0x4000, &b).is_empty());
        h.power_cut_at(None);
        h.boot();
        let f = h.flash();
        assert_eq!(
            sector(&f, 0x70_3000),
            &a[..],
            "{step:?}: the committed sector stays"
        );
        let s2 = sector(&f, 0x70_4000);
        assert!(
            s2 == &old2[..] || s2 == &b[..],
            "{step:?}: torn second sector"
        );
    }
}

#[test]
fn power_cut_through_the_guard() {
    let (r, h) = fw();
    let old = h.image();
    h.power_cut_at(Some(PowerCut {
        step: JournalStep::ProgramTarget,
        nth_sector: 1,
    }));
    let mut g = guard(r, &[(0x37A1, 6)]).with_reply_timeout(Duration::from_millis(50));
    g.prepare(0x3000).unwrap();
    g.merge(0x37A1, &HOTSPOT).unwrap();
    let e = g.commit().unwrap_err();
    assert!(matches!(e, GuardError::NoAnswer { .. }), "{e}");
    h.power_cut_at(None);
    h.boot();
    let mut want = old;
    want[0x37A1..0x37A7].copy_from_slice(&HOTSPOT);
    assert!(
        img_no_journal(&h.image()) == img_no_journal(&want),
        "replay finished the sector"
    );
}

// --- the settings-area keep rule (codeplug_kv.c :229-245) ---

/// A settings area sector (codeplug_kv.h: "RFKV", version, header 16, length, CRC) with one entry.
fn kv_sector(version: u8, value: u8) -> Vec<u8> {
    let data = [0x01, 0x00, 0x01, 0x00, value];
    let mut s = vec![0xFF; 4096];
    s[0..4].copy_from_slice(b"RFKV");
    s[4] = version;
    s[5] = 16;
    s[6..8].copy_from_slice(&(data.len() as u16).to_le_bytes());
    s[8..12].copy_from_slice(&crc32(0, &data).to_le_bytes());
    s[16..16 + data.len()].copy_from_slice(&data);
    s
}

#[test]
fn keep_rule_acks_and_writes_nothing() {
    // stored area valid, the CPS's copy blank (a tool without the area): kept
    let (r, h) = fw();
    h.poke(0x70_E000, &kv_sector(1, 7));
    let before = h.flash();
    let mut g = guard(r, &[(0xE000, 16)]);
    g.prepare(0xE000).unwrap();
    g.merge(0xE000, &[0xFF; 16]).unwrap();
    g.commit().unwrap();
    assert_eq!(h.commits(), 1, "acknowledged and counted as a commit");
    assert_eq!(h.kv_kept(), 1);
    assert_eq!(h.storage_stats().sector_writes, 0);
    assert!(h.flash() == before, "nothing written");

    // stored area from a newer firmware: kept even against a valid copy
    let (mut r, h) = fw();
    h.poke(0x70_E000, &kv_sector(2, 7));
    let before = h.flash();
    assert_eq!(write_sector(&mut r, 0xE000, &kv_sector(1, 9)), [0x58, 0x03]);
    assert!(h.flash() == before);

    // a valid copy over a valid area: written
    let (mut r, h) = fw();
    h.poke(0x70_E000, &kv_sector(1, 7));
    assert_eq!(write_sector(&mut r, 0xE000, &kv_sector(1, 9)), [0x58, 0x03]);
    assert_eq!(sector(&h.flash(), 0x70_E000), &kv_sector(1, 9)[..]);
    assert_eq!(h.kv_kept(), 0);

    // a foreign codeplug: area_addr fails, written as it comes
    let mut c = SimConfig::firmware_dm32();
    c.codeplug_foreign = true;
    let mut r = SimRadio::new(c);
    let h = r.handle();
    h.poke(0x70_E000, &kv_sector(2, 7));
    assert_eq!(write_sector(&mut r, 0xE000, &[0xFF; 4096]), [0x58, 0x03]);
    assert_eq!(sector(&h.flash(), 0x70_E000), &[0xFF; 4096][..]);
}

// --- the VFO (cps_openfw.c :154-189) ---

/// A VFO A record whose frequencies decode (BCD 10 Hz units at 0x10 and 0x14).
fn vfo_record(mhz_bcd: u32) -> Vec<u8> {
    let mut r = vec![0u8; 56];
    r[0x10..0x14].copy_from_slice(&mhz_bcd.to_le_bytes());
    r[0x14..0x18].copy_from_slice(&mhz_bcd.to_le_bytes());
    r
}

/// A full record a CPS might write: a named DMR channel at 145.200 MHz with fields the VFO does not keep.
fn rich_vfo_record() -> Vec<u8> {
    let mut r = vfo_record(0x1452_0000);
    r[..4].copy_from_slice(b"CHAN");
    r[0x18] = 1; // DMR
    r[0x19] = 2; // power byte 2
    r[0x1B] = 4; // TOT 60 s
    r[0x26] = 0x80 | 0x40; // DMR ID present, no beep
    r[0x27..0x2A].copy_from_slice(&[0x12, 0x34, 0x56]); // DMR ID
    r[0x2B] = 3; // listen list
    r[0x2C] = 7; // colour code
    r[0x2E..0x30].copy_from_slice(&0x1234u16.to_le_bytes()); // contact
    r[0x30] = 0x0A; // talker alias bits
    r[0x31] = 0x40; // TS2
    r[0x37] = 5; // squelch
    r
}

/// The record the firmware shows after taking `rich_vfo_record()` into its settings, worked out by hand from
/// cps_openfw.c :110-129 and codeplug.c :753-807 (not with the sim's encoder).
fn rich_vfo_reencoded() -> Vec<u8> {
    let mut r = rich_vfo_record();
    r[..16].copy_from_slice(b"VFO A\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF");
    // power byte 2 -> level (1 * 4 + 4) / 9 = 0 -> byte (0 * 9 + 2) / 4 + 1 = 1 (5 levels)
    r[0x19] = 1;
    r[0x1B] = 0; // TOT
    r[0x20..0x24].copy_from_slice(&[0xFF; 4]); // tones 0 read as none, written as FFFF
    r[0x26] = 0; // ID and no-beep cleared
    r[0x27..0x2A].copy_from_slice(&[0x00, 0x16, 0x00]); // no DMR ID
    r[0x2B] = 0;
    r[0x2E..0x30].copy_from_slice(&[0, 0]);
    r[0x30] = 0;
    r[0x37] = 0;
    r
}

/// The realistic case Task 7's overlay rule exists for: the radio's VFO is set (on the keypad) and differs from the
/// stored record. A write-back of sector 0x7000 carrying the stored bytes (a plan touching any other byte of the
/// sector, with *have* read without the overlay) fires the side effect: the VFO becomes the stored record.
#[test]
fn committing_sector_7000_gives_the_vfo_the_stored_record() {
    let mut r = SimRadio::new(SimConfig::firmware_dm32().with_vfo(VfoSettings::example()));
    let h = r.handle();
    let stored = vfo_record(0x1452_0000);
    h.poke(0x70_7590, &stored);
    let live = h.live_vfo().unwrap();
    assert_eq!(&live[..5], b"VFO A");
    assert_eq!(
        &live[0x10..0x14],
        &0x1455_0000u32.to_le_bytes(),
        "145.500 MHz"
    );
    // R shows the live VFO, not the stored bytes
    assert_eq!(&ask(&mut r, &read_request(2, 0x7590, 56))[3..], &live[..]);
    // X 1 / X 3 of the sector, the stored bytes written back: they differ from the live record and decode
    assert_eq!(write_sector(&mut r, 0x7000, &[]), [0x58, 0x03]);
    assert_eq!(h.vfo_settings_writes(), 1);
    let after = h.live_vfo().unwrap();
    assert_ne!(after, live);
    assert_eq!(&after[..5], b"VFO A", "re-encoded from the settings");
    assert_eq!(
        &after[0x10..0x18],
        &stored[0x10..0x18],
        "the VFO took the stored 145.200 MHz"
    );
    assert_eq!(&ask(&mut r, &read_request(2, 0x7590, 56))[3..], &after[..]);
}

/// The same sector written back with the overlaid bytes R gave (Task 7's rule): unchanged, the VFO stays.
#[test]
fn writing_back_the_overlaid_vfo_leaves_it() {
    let mut r = SimRadio::new(SimConfig::firmware_dm32().with_vfo(VfoSettings::example()));
    let h = r.handle();
    h.poke(0x70_7590, &vfo_record(0x1452_0000));
    let shown = ask(&mut r, &read_request(2, 0x7590, 56))[3..].to_vec();
    assert_eq!(write_sector(&mut r, 0x7590, &shown), [0x58, 0x03]);
    assert_eq!(h.vfo_settings_writes(), 0);
    assert_eq!(h.live_vfo().unwrap(), shown);
}

#[test]
fn vfo_read_back_is_the_reencoded_record() {
    let (mut r, h) = fw();
    let written = rich_vfo_record();
    assert_eq!(write_sector(&mut r, 0x7590, &written), [0x58, 0x03]);
    assert_eq!(h.vfo_settings_writes(), 1);
    // the flash holds what was written; R shows the record rebuilt from the settings
    assert_eq!(&h.image()[0x7590..0x7590 + 56], &written[..]);
    let back = ask(&mut r, &read_request(2, 0x7590, 56));
    assert_eq!(&back[3..], &rich_vfo_reencoded()[..]);
    assert_ne!(&back[3..], &written[..]);
    // writing back what was read is "unchanged": no side effect
    assert_eq!(write_sector(&mut r, 0x7590, &back[3..]), [0x58, 0x03]);
    assert_eq!(h.vfo_settings_writes(), 1);
    assert_eq!(
        &ask(&mut r, &read_request(2, 0x7590, 56))[3..],
        &rich_vfo_reencoded()[..]
    );
}

#[test]
fn vfo_from_settings_config() {
    let mut c = SimConfig::firmware_dm32();
    c.vfo_settings = VfoSettings {
        rx_hz: 446_006_250,
        tx_hz: 0,
        mode: 0,
        bw_25k: false,
        rx_tone: Default::default(),
        tx_tone: Default::default(),
        power: 0xFF,
        color_code: 1,
        timeslot: 1,
    };
    let mut r = SimRadio::new(c);
    let back = ask(&mut r, &read_request(2, 0x7590, 56));
    let rec = &back[3..];
    assert_eq!(&rec[..5], b"VFO A");
    // 446.00625 MHz = 44600625 tens of Hz, BCD, little-endian; TX the same as RX
    assert_eq!(&rec[0x10..0x14], &[0x25, 0x06, 0x60, 0x44]);
    assert_eq!(&rec[0x14..0x18], &[0x25, 0x06, 0x60, 0x44]);
    assert_eq!((rec[0x18], rec[0x19], rec[0x2C]), (0, 0, 1));
    assert_eq!(&rec[0x27..0x2A], &[0x00, 0x16, 0x00]);
}

#[test]
fn an_invalid_vfo_record_leaves_the_vfo() {
    let (mut r, h) = fw();
    h.poke(0x70_7590, &[0xFF; 56]); // 0xFFFFFFFF: not a frequency
    let live = h.live_vfo();
    write_sector(&mut r, 0x7000, &[]);
    assert_eq!(h.live_vfo(), live);
    assert_eq!(h.vfo_settings_writes(), 0);
    // another sector never touches the VFO
    h.poke(0x70_7590, &vfo_record(0x4300_0000));
    write_sector(&mut r, 0x6000, &[]);
    assert_eq!(h.vfo_settings_writes(), 0);
}

// --- counters, C, and GET_VIEW ---

#[test]
fn counters_through_get_view() {
    let (mut r, h) = fw();
    write_sector(&mut r, 0x3000, &HOTSPOT);
    write_sector(&mut r, 0x4000, &[]);
    ask(&mut r, &close_c5());
    let (next, t) = view(&mut r, 27);
    assert_eq!(next, 28);
    assert!(t.starts_with("section=cps\n"), "{t}");
    assert_eq!(key(&t, "cps.commits"), "2");
    assert_eq!(key(&t, "cps.openfw_eeprom"), "0x700000");
    assert_eq!(key(&t, "cps.pending"), "0");
    assert_eq!(key(&t, "cps.session"), "0");
    let (next, t) = view(&mut r, 9);
    assert_eq!(next, 10);
    assert_eq!(key(&t, "storage.sector_skips"), "1");
    assert_eq!(key(&t, "storage.sector_writes"), "1");
    assert_eq!(key(&t, "storage.region"), "ours");
    assert_eq!(key(&t, "codeplug.serial"), "1");
    assert_eq!(h.reloads(), 1);
    // the last section points at none; past it is a bad argument
    assert_eq!(view(&mut r, 40).0, 0xFF);
    let reply = ask(&mut r, &encode(0x09, 4, &[41]).unwrap());
    let mut d = Decoder::new();
    d.feed(&reply);
    assert_eq!(d.next_frame().unwrap().unwrap().payload, [2]);
}

#[test]
fn programming_lock_refuses_everything() {
    let mut c = SimConfig::firmware_dm32();
    c.programming_locked = true;
    let mut r = SimRadio::new(c);
    let h = r.handle();
    assert_eq!(ask(&mut r, &x1(0x3000)), [0x2D]);
    assert_eq!(ask(&mut r, &read_request(2, 0, 4)), [0x2D]);
    assert_eq!(h.cps_stats().refused, 2);
    assert_eq!(h.pending(), None);
}

#[test]
fn c6_reboots_only_after_c0() {
    let (mut r, h) = fw();
    assert_eq!(ask(&mut r, &[0x43, 0x06, 0x01]), [0x2D]);
    assert!(h.reboots().is_empty());
    assert_eq!(h.cps_stats().reboots_ignored, 1);
    write_sector(&mut r, 0x3000, &HOTSPOT);
    assert_eq!(ask(&mut r, &[0x43, 0x00]), [0x2D]);
    assert_eq!(ask(&mut r, &[0x43, 0x06, 0x00]), [0x2D]);
    assert_eq!(h.reboots(), [true]);
    assert_eq!(h.reloads(), 1, "the session ended first");
    assert_eq!(h.commits(), 0, "RAM counters start again after the reboot");
    // programming is not armed any more
    assert_eq!(ask(&mut r, &[0x43, 0x06, 0x01]), [0x2D]);
    assert_eq!(h.reboots(), [true]);
}

#[test]
fn c0_arming_expires_after_10s_of_quiet() {
    let (mut r, h) = fw_manual();
    assert_eq!(ask(&mut r, &[0x43, 0x00]), [0x2D]);
    h.advance(10_001);
    assert_eq!(ask(&mut r, &[0x43, 0x06, 0x01]), [0x2D]);
    assert!(h.reboots().is_empty());
}

// --- faults ---

#[test]
fn lost_reply_still_executes() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.lose_reply_on_x = Some(3);
    let r = SimRadio::new(c);
    let h = r.handle();
    let mut g = guard(r, &[(0x37A1, 6)]).with_reply_timeout(Duration::from_millis(50));
    g.prepare(0x3000).unwrap();
    g.merge(0x37A1, &HOTSPOT).unwrap();
    let e = g.commit().unwrap_err();
    assert!(matches!(e, GuardError::NoAnswer { .. }), "{e}");
    assert_eq!(h.commits(), 1);
    assert_eq!(&h.image()[0x37A1..0x37A7], &HOTSPOT);
}

#[test]
fn refusal_on_the_nth_x() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.refuse_x = Some(2);
    let r = SimRadio::new(c);
    let h = r.handle();
    let before = h.flash();
    let mut g = guard(r, &[(0x37A1, 6)]);
    g.prepare(0x3000).unwrap();
    let e = g.merge(0x37A1, &HOTSPOT).unwrap_err();
    assert!(
        matches!(
            e,
            GuardError::Proto {
                source: ProtoError::Refused { .. },
                ..
            }
        ),
        "{e}"
    );
    assert_eq!(h.pending(), None);
    assert!(h.flash() == before);
}

#[test]
fn noise_before_a_reply_fails_the_step() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.noise_before_x = Some((1, vec![0x2D]));
    let r = SimRadio::new(c);
    let h = r.handle();
    let mut g = guard(r, &[(0x37A1, 6)]);
    // the X 1 executed, but its reply starts with 2D: the guard takes it as a refusal, never a guess
    let e = g.prepare(0x3000).unwrap_err();
    assert!(matches!(e, GuardError::Proto { .. }), "{e}");
    assert_eq!(h.pending(), Some(0x70_3000));
}

#[test]
fn late_byte_after_a_reply() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.late_byte_after_x = Some((1, 0xFC));
    let mut r = SimRadio::new(c.clone());
    assert_eq!(ask(&mut r, &x1(0x3000)), [0x58, 0x01, 0xFC]);
    // the guard drains the line before each step, so the late byte is not read as the next reply
    let r = SimRadio::new(c);
    let h = r.handle();
    let mut g = guard(r, &[(0x37A1, 6)]);
    g.prepare(0x3000).unwrap();
    g.merge(0x37A1, &HOTSPOT).unwrap();
    g.commit().unwrap();
    assert_eq!(&h.image()[0x37A1..0x37A7], &HOTSPOT);
}

#[test]
fn stray_byte_from_the_line_is_junk() {
    let (mut r, h) = fw();
    h.feed(&[0xFE]).unwrap();
    assert!(drain(&mut r).is_empty());
    assert_eq!(h.cps_stats().junk, 1);
}

/// A 50 ms stall 4 bytes into the hotspot run's X 2: `58 02 00 70` is taken as a short X 2 (merging nothing, the
/// underflow above) and acknowledged; the rest is a fresh stream where `37 A1 00 06 75 27` is junk and `43 00` is a
/// `C 0`. The guard sees an exact echo, the data never reached the sector: only verify catches this.
#[test]
fn stall_mid_frame() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.stall_in_x = Some((2, 4));
    let r = SimRadio::new(c);
    let h = r.handle();
    let before = h.image();
    let mut g = guard(r, &[(0x37A1, 6)]);
    g.prepare(0x3000).unwrap();
    g.merge(0x37A1, &HOTSPOT).unwrap();
    g.commit().unwrap();
    assert_eq!(h.image(), before, "nothing merged");
    assert_eq!(h.sector_skips(), 1);
    let log = h.log();
    assert_eq!(log[1], [0x58, 0x02, 0x00, 0x70]);
    assert_eq!(log[2], [0x43, 0x00]);
}

/// The underflow through the real guard: a stall after 7 bytes of a 1024-byte X 2 (`58 02 a a a a 04 | 00 data..`)
/// leaves length `0x04 << 8 | 0` = 1024, so 1024 zeros are merged at the frame's address and acknowledged exactly;
/// the rest of the frame is junk. The guard's commit then writes the zeros. Only verify can see it.
#[test]
fn stall_after_seven_bytes_commits_zeros() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.stall_in_x = Some((2, 7));
    let r = SimRadio::new(c);
    let h = r.handle();
    let mut g = guard(r, &[(0x9_B000, 1024)]);
    g.prepare(0x9_B000).unwrap();
    g.merge_raw(0x9_B000, &[0x11; 1024]).unwrap();
    g.commit().unwrap();
    assert_eq!(&h.image()[0x9_B000..0x9_B400], &[0u8; 1024][..]);
    assert_eq!(h.cps_stats().junk, 1 + 1024);
}

// --- review fixes: compare failure, quiet reads, GET_VIEW through the guard, the held buffer ---

/// storage.c :505-508: `same()` fails after the target's program, so the done byte is never set and X 3 answers
/// `2D`; the header is still pending, and the next boot's replay copies J1 over the target.
#[test]
fn compare_failure_refuses_then_replay_makes_it_new() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.fail_compare = Some(1);
    let mut r = SimRadio::new(c);
    let h = r.handle();
    let new = vec![0x5A; 4096];
    assert_eq!(write_sector(&mut r, 0x3000, &new), [0x2D]);
    assert_eq!(h.commits(), 0);
    assert_eq!(h.storage_stats().sector_writes, 0);
    let f = h.flash();
    assert_eq!(f[0x71_9000 + 16], 0xFF, "done byte still pending");
    assert_eq!(f[0x70_3FFF], 0xFF, "the target is one byte short");
    assert_eq!(h.pending(), None);
    h.boot();
    assert_eq!(sector(&h.flash(), 0x70_3000), &new[..]);
    assert_eq!(h.storage_stats().replays, 1);
    assert_eq!(h.flash()[0x71_9000 + 16], 0);
}

/// Quiet counts toward the session: here through `advance` (11 s would be 11 s of real reads).
#[test]
fn quiet_counts_toward_the_session() {
    let (mut r, h) = fw();
    assert_eq!(ask(&mut r, &x1(0x3000)), [0x58, 0x01]);
    h.advance(9_000);
    assert_eq!(h.pending(), Some(0x70_3000));
    h.advance(2_000);
    assert_eq!(h.pending(), None, "11 s of quiet ended the session");
    assert_eq!(ask(&mut r, &x_commit()), [0x2D]);
}

/// An empty read really waits (at most 5 ms a call) and the radio's clock moves by exactly that: never a jump.
#[test]
fn reads_advance_the_clock_by_real_time_only() {
    let (mut r, h) = fw();
    let mut buf = [0u8; 8];
    assert_eq!(ask(&mut r, &x1(0x3000)), [0x58, 0x01]);
    let t0 = (h.now_ms(), std::time::Instant::now());
    assert_eq!(r.read(&mut buf, Duration::from_secs(10)).unwrap(), 0);
    let virt = h.now_ms() - t0.0;
    assert!(
        virt <= t0.1.elapsed().as_millis() as u32 + 1,
        "virtual {virt} ms ran ahead of real time"
    );
    assert!(virt < 100);
    assert_eq!(h.pending(), Some(0x70_3000));
    // a short request is taken at the 50 ms stall while the host waits in read, after >= 50 ms of real waiting
    let (mut r, h) = fw_manual();
    r.write_all(&[0x52, 0x01]).unwrap();
    let t0 = (h.now_ms(), std::time::Instant::now());
    let mut n = 0;
    while n == 0 {
        n = r.read(&mut buf, Duration::from_millis(100)).unwrap();
    }
    assert_eq!(buf[0], 0x2D);
    assert!(t0.1.elapsed() >= Duration::from_millis(50));
    let virt = h.now_ms() - t0.0;
    assert!((50..500).contains(&virt), "{virt}");
}

/// The reviewer's P5/P6: a lost X 2 reply through the real guard with its default timeouts (3 s). On the radio
/// 3 s is inside the 10 s session, so the sector is still pending, and the guard's re-prepare is refused
/// (cps_openfw.c :413-417), which also drops it.
#[test]
fn lost_merge_reply_keeps_the_sector_pending_and_reprepare_is_refused() {
    let mut c = SimConfig::firmware_dm32();
    c.faults.lose_reply_on_x = Some(2);
    let r = SimRadio::new(c);
    let h = r.handle();
    let mut g = guard(r, &[(0x37A1, 6)]);
    g.prepare(0x3000).unwrap();
    let e = g.merge(0x37A1, &HOTSPOT).unwrap_err();
    assert!(matches!(e, GuardError::NoAnswer { .. }), "{e}");
    assert!(h.now_ms() < 10_000, "virtual time {} ms", h.now_ms());
    assert_eq!(h.pending(), Some(0x70_3000), "still pending on the radio");
    let e = g.prepare(0x3000).unwrap_err();
    assert!(
        matches!(
            e,
            GuardError::Proto {
                source: ProtoError::Refused { .. },
                ..
            }
        ),
        "{e}"
    );
    assert_eq!(h.pending(), None);
    assert_eq!(h.commits(), 0);
}

#[test]
fn every_view_section_names_itself() {
    let (mut r, _) = fw();
    let names = [
        (0u8, "core"),
        (9, "storage"),
        (27, "cps"),
        (28, "board"),
        (40, "nxdn_trunk"),
    ];
    for (s, name) in names {
        let (_, t) = view(&mut r, s);
        assert_eq!(t.lines().next(), Some(format!("section={name}").as_str()));
    }
    let (_, t) = view(&mut r, 9);
    for k in [
        "settings.load",
        "settings.lang",
        "storage.job_busy",
        "storage.sector_skips",
        "codeplug.foreign",
        "codeplug.evidence",
        "zone.edits",
    ] {
        key(&t, k);
    }
    // the firmware's order: settings, then storage, then codeplug, then zone
    let at = |k: &str| t.find(&format!("\n{k}=")).unwrap();
    assert!(at("settings.ref_trim") < at("storage.job_busy"));
    assert!(at("storage.claim_pending") < at("codeplug.source"));
    assert!(at("codeplug.evidence") < at("zone.edits"));
}

/// Task 10 reads `cps.commits` and `storage.sector_skips` through a guarded port.
#[test]
fn counters_through_the_guard() {
    let (r, _) = fw();
    let mut g = guard(r, &[(0x37A1, 6)]);
    g.prepare(0x3000).unwrap();
    g.merge(0x37A1, &HOTSPOT).unwrap();
    g.commit().unwrap();
    g.prepare(0x3000).unwrap();
    g.commit().unwrap();
    let mut get = |s: u8| {
        let reply = ask(&mut g, &encode(0x09, 5, &[s]).unwrap());
        let mut d = Decoder::new();
        d.feed(&reply);
        String::from_utf8(d.next_frame().unwrap().unwrap().payload[6..].to_vec()).unwrap()
    };
    assert_eq!(key(&get(27), "cps.commits"), "2");
    let t = get(9);
    assert_eq!(key(&t, "storage.sector_skips"), "1");
    assert_eq!(key(&t, "storage.sector_writes"), "1");
}

#[test]
fn held_buffer_refuses_x1() {
    let mut c = SimConfig::firmware_dm32();
    c.buffer_held = true;
    let mut r = SimRadio::new(c);
    let h = r.handle();
    assert_eq!(ask(&mut r, &x1(0x3000)), [0x2D]);
    assert_eq!(h.pending(), None);
}
