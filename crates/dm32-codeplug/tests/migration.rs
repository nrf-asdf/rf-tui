//! Image family detection (reference §1.3) and the fork-upstream migration check (reference §8.3, spec §8.7), on
//! images built record by record.

use dm32_codeplug::Family;
use dm32_codeplug::family::{Hit, HitClass, ImageFamily, image_family, migration_check};
use dm32_codeplug::fields::{freq_encode, name_encode};
use dm32_codeplug::image::Image;
use dm32_codeplug::keyring::{Key, KeyAlg};
use dm32_codeplug::kv::{AreaState, KV_ADDR, KV_SIZE, KvArea, encode_area};
use dm32_codeplug::model::decode;
use dm32_codeplug::records::{
    APRS_BASE, APRS_SIZE, CH_SIZE, Channel, ZONE_BITMAP, ZONE_DATA, blank_channel, channel_offset,
    encode_channel,
};
use dm32_codeplug::tags::name_check;

const MHZ: u32 = 1_000_000;
/// The fork's privacy markers at record 0x34.
const AES256: u16 = 0x5AA5;
const BASIC: u16 = 0x5AA6;
const ENHANCED: u16 = 0x5AA7;
const OFF: u16 = 0x5AA8;
const AES128_RX: u16 = 0x5AA9;

/// An image under construction: channel records written in place, settings-area entries collected and written by
/// [`B::image`].
struct B {
    img: Image,
    kv: Vec<(u16, Vec<u8>)>,
}

impl B {
    fn new() -> B {
        B {
            img: Image::blank(),
            kv: Vec::new(),
        }
    }

    /// Channel `n`: a plain FM (or DMR) channel on `mhz` with nothing else set.
    fn chan(&mut self, n: u16, name: &str, dmr: bool, hz: u32) -> &mut B {
        let mut c = Channel::new_js();
        c.name = name.to_string();
        c.dmr = dmr;
        c.rx_hz = hz;
        c.tx_hz = hz;
        let r = encode_channel(&c, &blank_channel(), Family::Fork);
        let (bm, bit, off) = channel_offset(n);
        let b = self.img.bytes_mut();
        b[off..off + CH_SIZE].copy_from_slice(&r);
        b[bm] |= 1 << bit;
        self
    }

    fn patch(&mut self, n: u16, at: usize, bytes: &[u8]) -> &mut B {
        let off = channel_offset(n).2 + at;
        self.img.bytes_mut()[off..off + bytes.len()].copy_from_slice(bytes);
        self
    }

    fn privacy(&mut self, n: u16, marker: u16) -> &mut B {
        self.patch(n, 0x34, &marker.to_le_bytes())
    }

    /// A live tag of `kind` on channel `n` (the base record stands on its own), `flags` added.
    fn tag(&mut self, n: u16, kind: u8, flags: u8, params: &[u8]) -> &mut B {
        let off = channel_offset(n).2;
        let name: [u8; 16] = self.img.bytes()[off..off + 16].try_into().unwrap();
        let mut v = vec![kind, 0xFF];
        v.extend(name_check(&name).to_le_bytes());
        v.push(0x02 | flags);
        v.extend(params);
        self.kv(0x0400 + n - 1, v)
    }

    fn kv(&mut self, key: u16, v: Vec<u8>) -> &mut B {
        self.kv.push((key, v));
        self
    }

    /// System `number` of `type_id`, header flags `flags`, with `block` after the 28-byte header.
    fn system(&mut self, number: u8, type_id: u8, flags: u8, name: &str, block: &[u8]) -> &mut B {
        let mut v = vec![type_id, flags, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        v.extend(name_encode(name, 16, Family::Fork));
        v.extend(block);
        self.kv(0x0100 + number as u16 - 1, v)
    }

    /// Zone slot 0 named `name`, holding channel 1.
    fn zone(&mut self, name: &str) -> &mut B {
        let b = self.img.bytes_mut();
        b[ZONE_BITMAP] |= 1;
        b[ZONE_DATA..ZONE_DATA + 16].copy_from_slice(&name_encode(name, 16, Family::Fork));
        b[ZONE_DATA + 16..ZONE_DATA + 18].copy_from_slice(&1u16.to_le_bytes());
        self
    }

    /// APRS configuration 1 named `name`, its frequency at +0x37.
    fn aprs(&mut self, name: &str, hz: u32) -> &mut B {
        let mut r = [0u8; APRS_SIZE];
        r[..8].copy_from_slice(&name_encode(name, 8, Family::Fork));
        r[0x37..0x3B].copy_from_slice(&freq_encode(hz));
        r[0x3E..0x40].copy_from_slice(&0x4153u16.to_le_bytes());
        self.img.bytes_mut()[APRS_BASE..APRS_BASE + APRS_SIZE].copy_from_slice(&r);
        self
    }

    fn image(&self) -> Image {
        let mut img = self.img.clone();
        if !self.kv.is_empty() {
            let stored: [u8; KV_SIZE] = img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap();
            let a = KvArea {
                state: AreaState::Valid,
                header: Vec::new(),
                entries: self.kv.clone(),
            };
            let s = encode_area(&a, &stored).unwrap();
            img.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&s);
        }
        img
    }
}

/// One plain FM channel 1 "Simplex" on 446 MHz.
fn plain() -> B {
    let mut b = B::new();
    b.chan(1, "Simplex", false, 446 * MHZ);
    b
}

fn fork_only(b: &B, markers: usize) {
    assert_eq!(image_family(&b.image()), ImageFamily::Fork { markers });
}

fn upstream_only(b: &B, markers: usize) {
    assert_eq!(image_family(&b.image()), ImageFamily::Upstream { markers });
}

// --- markers (reference §1.3) ---

#[test]
fn marker_kind6_fork() {
    for kind in 6..=9 {
        let mut b = plain();
        b.tag(1, kind, 0, &[0; 4]);
        fork_only(&b, 1);
    }
}

/// Upstream's YSF is kind 103 (the fork's is 6): a marker of upstream, one per channel.
#[test]
fn marker_kind103_upstream() {
    let mut b = plain();
    b.tag(1, 103, 0x01, &[10, 20, 0x01]);
    upstream_only(&b, 1);
    // beside the fork's YSF on another channel: mixed
    b.chan(2, "Fork YSF", false, 145 * MHZ)
        .tag(2, 6, 0, &[0x04, 0, 0]);
    assert_eq!(
        image_family(&b.image()),
        ImageFamily::Mixed {
            fork: 1,
            upstream: 1
        }
    );
}

#[test]
fn marker_kind5_am_fork() {
    let mut b = plain();
    b.tag(1, 5, 0, &[]);
    fork_only(&b, 1);
}

#[test]
fn marker_kind5_aes_upstream() {
    for params in [&[0x25, 7][..], &[0, 0][..]] {
        let mut b = plain();
        b.tag(1, 5, 0, params);
        upstream_only(&b, 1);
    }
}

#[test]
fn marker_system_type4_upstream() {
    for ty in [4, 5] {
        let mut b = plain();
        b.system(1, ty, 0x02, "Net", &[0]);
        upstream_only(&b, 1);
    }
}

#[test]
fn marker_keyring_fork() {
    let mut b = plain();
    b.kv(0x1900, vec![0xFF, 0x25, 1, 0, 0]);
    fork_only(&b, 1);
}

#[test]
fn marker_traffic_key_upstream() {
    let mut b = plain();
    b.system(1, 4, 0x02, "NX", &[])
        .kv(0x1900, vec![0, 1, 3, 0, 0, 1, 0]);
    // the system and its key
    upstream_only(&b, 2);
}

#[test]
fn marker_zone_priority_fork() {
    for key in [0x1E00, 0x1E43, 0x2000] {
        let mut b = plain();
        b.kv(key, vec![1, 0]);
        fork_only(&b, 1);
    }
}

#[test]
fn marker_splash_fork() {
    let mut b = plain();
    b.img.bytes_mut()[0xB000..0xB004].copy_from_slice(b"RFB1");
    fork_only(&b, 1);
}

#[test]
fn marker_privacy_fork() {
    for m in 0x5AA5..=0x5AAA {
        let mut b = B::new();
        b.chan(1, "DMR", true, 438 * MHZ).privacy(1, m);
        fork_only(&b, 1);
    }
    // the same bytes on an FM channel are the VFO-style offset, not a marker
    let mut b = plain();
    b.privacy(1, AES256);
    assert_eq!(image_family(&b.image()), ImageFamily::Neutral);
}

#[test]
fn marker_ghz_fork() {
    let mut b = plain();
    b.patch(1, 0x10, &[0, 0, 0, 0xA0])
        .patch(1, 0x14, &[0, 0, 0, 0xA0]);
    fork_only(&b, 1);
}

#[test]
fn marker_ani_fork() {
    let mut b = plain();
    b.patch(1, 0x26, &[0x80, 0x81]);
    fork_only(&b, 1);
}

#[test]
fn marker_squelch22_fork() {
    let mut b = plain();
    b.patch(1, 0x37, &[22]);
    fork_only(&b, 1);
}

#[test]
fn marker_nxdn_type_c_fork() {
    let mut b = plain();
    b.tag(1, 4, 0, &[0; 12]);
    fork_only(&b, 1);
    let mut b = plain();
    b.tag(1, 4, 0, &[0, 0, 0, 0, 0, 1]);
    fork_only(&b, 1);
    // upstream's 5-byte block is no marker
    let mut b = plain();
    b.tag(1, 4, 0, &[0, 0, 0, 1, 3]);
    assert_eq!(image_family(&b.image()), ImageFamily::Neutral);
}

#[test]
fn marker_p25_block8_fork() {
    let mut b = plain();
    b.tag(1, 2, 0, &[0; 8]);
    fork_only(&b, 1);
    let mut b = plain();
    b.tag(1, 2, 0, &[0; 5]);
    assert_eq!(image_family(&b.image()), ImageFamily::Neutral);
}

#[test]
fn marker_p25t_rx_key_fork() {
    for byte0 in [0x02, 0x04, 0x07] {
        let mut b = plain();
        b.tag(1, 3, 0, &[byte0, 1, 0]);
        fork_only(&b, 1);
    }
}

/// Reference §1.3 lists T3 options 0x0008 / 0x0010 as an upstream marker, but the fork's web app writes them too
/// (the fork's modes corpus has them): not counted.
#[test]
fn marker_t3_options_not_counted() {
    for opt in [0x0008u16, 0x0010] {
        let mut block = vec![0u8; 39];
        block[5..7].copy_from_slice(&opt.to_le_bytes());
        let mut b = plain();
        b.system(1, 1, 0x02, "T3", &block);
        assert_eq!(image_family(&b.image()), ImageFamily::Neutral);
    }
}

/// The conformance corpora: the fork's two read as the fork's; upstream's (which holds a fork keyring key and a kind
/// 6-9 tag on purpose) as mixed, mostly upstream.
#[test]
fn corpora_families() {
    let fam = |b: &[u8]| image_family(&Image::from_bytes(b));
    assert_eq!(
        fam(include_bytes!("../../../conformance/codeplug/corpus.bin")),
        ImageFamily::Fork { markers: 5 }
    );
    assert_eq!(
        fam(include_bytes!(
            "../../../conformance/codeplug/modes-corpus.bin"
        )),
        ImageFamily::Fork { markers: 17 }
    );
    assert_eq!(
        fam(include_bytes!(
            "../../../conformance/codeplug-upstream/corpus.bin"
        )),
        ImageFamily::Mixed {
            fork: 2,
            upstream: 16
        }
    );
}

#[test]
fn marker_utf8_name_upstream() {
    let mut b = plain();
    b.patch(1, 0, &[0xE4, 0xB8, 0xAD, 0xE6, 0x96, 0x87, 0, 0]);
    upstream_only(&b, 1);
}

#[test]
fn mixed_image() {
    let mut b = plain();
    b.patch(1, 0x37, &[22]).system(1, 5, 0x02, "AES", &[1]);
    assert_eq!(
        image_family(&b.image()),
        ImageFamily::Mixed {
            fork: 1,
            upstream: 1
        }
    );
}

#[test]
fn neutral_image() {
    assert_eq!(image_family(&Image::blank()), ImageFamily::Neutral);
    let mut b = plain();
    b.chan(2, "DMR", true, 438 * MHZ).patch(1, 0x19, &[3]);
    assert_eq!(image_family(&b.image()), ImageFamily::Neutral);
}

// --- hits ---

/// The one hit `id` of moving `b`'s image (read as `from`) to the other family.
fn hit(b: &B, from: Family, id: &str) -> Hit {
    let hits = migration_check(&decode(&b.image(), from), from.other());
    let mine: Vec<&Hit> = hits.iter().filter(|h| h.id == id).collect();
    assert_eq!(mine.len(), 1, "one {id} hit in {hits:#?}");
    mine[0].clone()
}

fn check(b: &B, from: Family, id: &str, class: HitClass, item: &str) {
    let h = hit(b, from, id);
    assert_eq!(h.class, class, "{h:?}");
    assert_eq!(h.item, item, "{h:?}");
    assert!(!h.message.is_empty());
}

fn fork_hit(b: &B, id: &str, class: HitClass, item: &str) {
    check(b, Family::Fork, id, class, item);
}

fn up_hit(b: &B, id: &str, class: HitClass, item: &str) {
    check(b, Family::Upstream, id, class, item);
}

fn dmr(marker: u16) -> B {
    let mut b = B::new();
    b.chan(3, "Secure", true, 438 * MHZ).privacy(3, marker);
    b
}

const SECURE: &str = "channel 3 \"Secure\"";
const SIMPLEX: &str = "channel 1 \"Simplex\"";

#[test]
fn hit_a1_dmr_aes_or_enhanced() {
    fork_hit(&dmr(AES256), "A1", HitClass::A, SECURE);
    fork_hit(&dmr(ENHANCED), "A1", HitClass::A, SECURE);
}

#[test]
fn hit_a2_dmr_basic() {
    fork_hit(&dmr(BASIC), "A2", HitClass::A, SECURE);
}

#[test]
fn hit_a3_p25_encrypted() {
    let mut b = plain();
    b.tag(1, 2, 0x01, &[0, 0x93, 0x02, 0x93, 0x02, 0x01, 1, 0]);
    fork_hit(&b, "A3", HitClass::A, SIMPLEX);
}

#[test]
fn hit_a4_p25t_rx_key_tx() {
    let mut b = plain();
    b.tag(1, 3, 0x01, &[0x02, 5, 0]);
    fork_hit(&b, "A4", HitClass::A, SIMPLEX);
}

/// A4 reads the model: a channel made receive only, or with its rx key removed, no longer counts; a moved channel's
/// hit follows it and its old number's new occupant has none.
#[test]
fn a4_follows_the_model() {
    use dm32_codeplug::model::Table;
    use dm32_codeplug::modes::Params;
    let mut b = plain();
    b.tag(1, 3, 0x01, &[0x02, 5, 0]);
    let img = b.image();
    let a4 = |cp: &dm32_codeplug::model::Codeplug| {
        migration_check(cp, Family::Upstream)
            .into_iter()
            .filter(|h| h.id == "A4")
            .map(|h| h.item)
            .collect::<Vec<_>>()
    };
    // receive only
    let mut cp = decode(&img, Family::Fork);
    dm32_codeplug::raw::set_tag_tx(&mut cp, 1, false);
    assert!(a4(&cp).is_empty());
    // rx key removed
    let mut cp = decode(&img, Family::Fork);
    let Some(Params::P25t { follow_all, .. }) = cp.params(1).cloned() else {
        panic!("a P25T channel")
    };
    cp.set_params(
        1,
        Params::P25t {
            follow_all,
            aes: false,
            des: false,
            key_id: 0,
        },
    )
    .unwrap();
    assert!(a4(&cp).is_empty());
    // moved to 5, and a new channel at 1
    let mut cp = decode(&img, Family::Fork);
    cp.renumber(Table::Channels, 1, 5).unwrap();
    let mut c = dm32_codeplug::records::Channel::new_js();
    c.name = "New".into();
    let n = cp.add_channel(c).unwrap();
    assert_eq!(n, 1);
    assert_eq!(a4(&cp), ["channel 5 \"Simplex\""]);
}

#[test]
fn hit_b1_nxdn_aes() {
    let mut b = plain();
    b.tag(1, 4, 0x01, &[0, 1, 1, 1, 4]);
    fork_hit(&b, "B1", HitClass::B, SIMPLEX);
}

#[test]
fn hit_b2_nxdn_type_c() {
    let mut b = plain();
    b.tag(1, 4, 0x01, &[0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    fork_hit(&b, "B2", HitClass::B, SIMPLEX);
}

#[test]
fn hit_b3_am() {
    let mut b = plain();
    b.tag(1, 5, 0, &[]);
    fork_hit(&b, "B3", HitClass::B, SIMPLEX);
}

#[test]
fn hit_b4_parked_kinds() {
    for kind in 7..=9 {
        let mut b = plain();
        b.tag(1, kind, 0, &[0; 4]);
        fork_hit(&b, "B4", HitClass::B, SIMPLEX);
    }
}

/// The fork's YSF (kind 6) read by upstream: upstream's YSF is kind 103, so it parks the channel; class (b) as B4
/// (RF behaviour changes; YSF has no encryption to lose). B15, not B4.
#[test]
fn hit_b15_fork_ysf() {
    let mut b = plain();
    b.tag(1, 6, 0x01, &[0x04, 0, 0]);
    fork_hit(&b, "B15", HitClass::B, SIMPLEX);
    let hits = migration_check(&decode(&b.image(), Family::Fork), Family::Upstream);
    assert!(hits.iter().all(|h| h.id != "B4"), "{hits:#?}");
}

/// Upstream's YSF (kind 103) read by the fork: the fork's YSF is kind 6, so it runs the base record instead; class
/// (b) as U1 (a kind read as another, no encryption involved).
#[test]
fn hit_u9_upstream_ysf() {
    let mut b = plain();
    b.tag(1, 103, 0x01, &[10, 20, 0x01]);
    up_hit(&b, "U9", HitClass::B, SIMPLEX);
}

#[test]
fn hit_b5_privacy_off() {
    fork_hit(&dmr(OFF), "B5", HitClass::B, SECURE);
}

#[test]
fn hit_b6_aes128() {
    fork_hit(&dmr(AES128_RX), "B6", HitClass::B, SECURE);
    fork_hit(&dmr(0x5AAA), "B6", HitClass::B, SECURE);
}

#[test]
fn hit_b7_power() {
    let mut b = plain();
    b.patch(1, 0x19, &[5]);
    fork_hit(&b, "B7", HitClass::B, "channel 1");
}

#[test]
fn hit_b8_squelch() {
    let mut b = plain();
    b.patch(1, 0x37, &[22]);
    fork_hit(&b, "B8", HitClass::B, "channel 1");
}

/// Ruling R14: power and squelch are one hit each, the channels by number.
#[test]
fn b7_b8_one_hit_for_all_channels() {
    let mut b = plain();
    b.patch(1, 0x19, &[5])
        .patch(1, 0x37, &[3])
        .chan(4, "Four", false, 446 * MHZ)
        .chan(9, "Nine", false, 446 * MHZ)
        .patch(4, 0x19, &[2])
        .patch(9, 0x19, &[1])
        .patch(9, 0x37, &[22]);
    fork_hit(&b, "B7", HitClass::B, "channels 1, 4, 9");
    fork_hit(&b, "B8", HitClass::B, "channels 1, 9");
}

#[test]
fn hit_b9_ani() {
    let mut b = plain();
    b.patch(1, 0x26, &[0x80, 0x81]);
    fork_hit(&b, "B9", HitClass::B, SIMPLEX);
}

#[test]
fn hit_b10_ghz() {
    let mut b = plain();
    b.chan(7, "Microwave", false, 446 * MHZ)
        .patch(7, 0x10, &[0, 0, 0, 0xA0])
        .patch(7, 0x14, &[0, 0, 0, 0xA0]);
    fork_hit(&b, "B10", HitClass::B, "channel 7 \"Microwave\"");
}

#[test]
fn hit_b11_zone_priority() {
    let mut b = plain();
    b.zone("Local").kv(0x1E00, vec![1, 0]);
    fork_hit(&b, "B11", HitClass::B, "zone 0 \"Local\"");
}

#[test]
fn hit_b12_aprs_frequency() {
    let mut b = plain();
    b.aprs("Beacon", 144_800_000);
    fork_hit(&b, "B12", HitClass::B, "APRS 1 \"Beacon\"");
}

#[test]
fn hit_b13_p25_no_tx_range() {
    let mut block = vec![0u8; 16];
    block[..3].copy_from_slice(&[0x00, 0xEE, 0x0B]);
    block[3..5].copy_from_slice(&0x0123u16.to_le_bytes());
    let mut b = plain();
    b.system(1, 3, 0x02, "Test P25", &block);
    fork_hit(&b, "B13", HitClass::B, "system 1 \"Test P25\"");
    // SYSID 0x00A too
    let mut block = vec![0u8; 16];
    block[..3].copy_from_slice(&[0x01, 0x00, 0x00]);
    block[3..5].copy_from_slice(&0x000Au16.to_le_bytes());
    let mut b = plain();
    b.system(1, 3, 0x02, "Test P25", &block);
    fork_hit(&b, "B13", HitClass::B, "system 1 \"Test P25\"");
}

#[test]
fn hit_b14_listen_band_tx() {
    let mut b = B::new();
    b.chan(2, "Air", false, 120 * MHZ);
    fork_hit(&b, "B14", HitClass::B, "channel 2 \"Air\"");
    // receive only already: nothing changes
    let mut b = B::new();
    b.chan(2, "Air", false, 120 * MHZ).patch(2, 0x33, &[0x04]);
    let hits = migration_check(&decode(&b.image(), Family::Fork), Family::Upstream);
    assert!(hits.iter().all(|h| h.id != "B14"), "{hits:#?}");
}

#[test]
fn hit_c1_keyring() {
    let mut cp = decode(&plain().image(), Family::Fork);
    cp.add_key(Key::new(KeyAlg::Dmr, 1, 0, &"11".repeat(32)))
        .unwrap();
    let hits = migration_check(&cp, Family::Upstream);
    let h: Vec<&Hit> = hits.iter().filter(|h| h.id == "C1").collect();
    assert_eq!(h.len(), 1, "{hits:#?}");
    assert_eq!(h[0].class, HitClass::C);
    assert_eq!(h[0].item, "keyring key dmr 1");
    assert!(h[0].message.contains("type 5"), "{}", h[0].message);
}

#[test]
fn hit_c2_fork_extras() {
    let mut b = plain();
    b.kv(0x2000, vec![0; 1024]);
    fork_hit(&b, "C2", HitClass::C, "settings key 0x2000 (startup image)");
    let mut b = plain();
    b.img.bytes_mut()[0xB000..0xB004].copy_from_slice(b"RFB1");
    fork_hit(&b, "C2", HitClass::C, "EEPROM 0xB000 (colour splash)");
}

#[test]
fn hit_c3_c1_name_bytes() {
    let mut b = plain();
    b.patch(1, 0, &[b'A', 0x85, b'B', 0, 0, 0]);
    let h = hit(&b, Family::Fork, "C3");
    assert_eq!(h.class, HitClass::C);
    assert!(h.item.starts_with("channel 1 \"A"), "{h:?}");
}

#[test]
fn hit_u1_aes_becomes_am() {
    let mut b = plain();
    b.tag(1, 5, 0x01, &[0x25, 1]);
    up_hit(&b, "U1", HitClass::B, SIMPLEX);
}

#[test]
fn hit_u2_nxdn_scrambler_class_a() {
    let mut b = plain();
    b.system(1, 4, 0x02, "NX", &[])
        .kv(0x1900, vec![0, 1, 3, 0, 0, 1, 0])
        .tag(1, 4, 0x01, &[0, 1, 1, 1, 3]);
    // the tag's system: system 1 (index 0)
    let n = b.kv.len() - 1;
    b.kv[n].1[1] = 0;
    up_hit(&b, "U2", HitClass::A, SIMPLEX);
    // any odd cipher byte is AES on the fork (its bit 0)
    let mut b = plain();
    b.tag(1, 4, 0x01, &[0, 1, 1, 3, 3]);
    up_hit(&b, "U2", HitClass::A, SIMPLEX);
}

#[test]
fn hit_u8_nxdn_unknown_cipher() {
    // an even cipher upstream does not know: upstream refuses PTT, the fork reads no AES (clear)
    let mut b = plain();
    b.tag(1, 4, 0x01, &[0, 1, 1, 2, 3]);
    up_hit(&b, "U8", HitClass::B, SIMPLEX);
    let hits = migration_check(&decode(&b.image(), Family::Upstream), Family::Fork);
    assert!(hits.iter().all(|h| h.id != "U2"), "{hits:#?}");
}

#[test]
fn hit_u3_upstream_systems() {
    let mut b = plain();
    b.system(1, 4, 0x02, "NX", &[])
        .kv(0x1900, vec![0, 1, 3, 0, 0, 1, 0]);
    let h = hit(&b, Family::Upstream, "U3");
    assert_eq!((h.class, h.item.as_str()), (HitClass::B, "system 1 \"NX\""));
    assert!(h.message.contains("1 traffic key"), "{}", h.message);
    let mut b = plain();
    b.system(2, 5, 0x02, "AES net", &[1]);
    up_hit(&b, "U3", HitClass::B, "system 2 \"AES net\"");
}

#[test]
fn hit_u4_t3_options() {
    let mut block = vec![0u8; 39];
    block[5..7].copy_from_slice(&0x0008u16.to_le_bytes());
    let mut b = plain();
    b.system(1, 1, 0x02, "T3 net", &block);
    up_hit(&b, "U4", HitClass::C, "system 1 \"T3 net\"");
}

#[test]
fn hit_u5_squelch() {
    let mut b = plain();
    b.patch(1, 0x37, &[5]);
    up_hit(&b, "U5", HitClass::B, "channel 1");
}

#[test]
fn hit_u6_power() {
    let mut b = plain();
    b.patch(1, 0x19, &[2]);
    up_hit(&b, "U6", HitClass::B, "channel 1");
}

#[test]
fn hit_u7_utf8_name() {
    let mut b = plain();
    b.patch(1, 0, &[0xE4, 0xB8, 0xAD, 0xE6, 0x96, 0x87, 0, 0]);
    let h = hit(&b, Family::Upstream, "U7");
    assert_eq!(h.class, HitClass::C);
    assert_eq!(h.item, "channel 1 \"中文\"");
}

#[test]
fn same_family_no_hits() {
    let mut b = dmr(AES256);
    b.patch(3, 0x19, &[5]).patch(3, 0x37, &[22]);
    let img = b.image();
    for f in [Family::Fork, Family::Upstream] {
        assert!(migration_check(&decode(&img, f), f).is_empty());
    }
    // and the other way it is not empty
    assert!(!migration_check(&decode(&img, Family::Fork), Family::Upstream).is_empty());
}

#[test]
fn hits_by_class_then_row() {
    let mut b = dmr(AES256);
    b.patch(3, 0x19, &[5]).patch(3, 0, &[b'S', 0x85]);
    let hits = migration_check(&decode(&b.image(), Family::Fork), Family::Upstream);
    let ids: Vec<&str> = hits.iter().map(|h| h.id).collect();
    assert_eq!(ids, ["A1", "B7", "C3"], "{hits:#?}");
    let classes: Vec<HitClass> = hits.iter().map(|h| h.class).collect();
    let mut sorted = classes.clone();
    sorted.sort();
    assert_eq!(classes, sorted);
    assert_eq!(classes.first(), Some(&HitClass::A));
    assert_eq!(classes.last(), Some(&HitClass::C));
}

#[test]
fn edits_are_checked() {
    // an edit that adds a hit, and one that takes a hit away (the model is what a write sends)
    let mut cp = decode(&dmr(AES256).image(), Family::Fork);
    cp.edit_channel(3, |c| {
        c.power = 4;
        c.privacy = None;
    })
    .unwrap();
    let hits = migration_check(&cp, Family::Upstream);
    let ids: Vec<&str> = hits.iter().map(|h| h.id).collect();
    assert_eq!(ids, ["B7"], "{hits:#?}");
    // a renamed channel's hit names it as it is now
    let mut cp = decode(&dmr(AES256).image(), Family::Fork);
    cp.edit_channel(3, |c| c.name = "Renamed".into()).unwrap();
    let hits = migration_check(&cp, Family::Upstream);
    assert_eq!(hits.len(), 1, "{hits:#?}");
    assert_eq!(hits[0].item, "channel 3 \"Renamed\"");
    // a removed channel takes its hit with it
    let mut cp = decode(&dmr(AES256).image(), Family::Fork);
    cp.remove_channel(3).unwrap();
    assert!(migration_check(&cp, Family::Upstream).is_empty());
}

#[test]
fn rows_in_order_within_a_class() {
    // channel 1 Basic (A2), channel 2 AES (A1): listed A1 first
    let mut b = B::new();
    b.chan(1, "Basic", true, 438 * MHZ)
        .privacy(1, BASIC)
        .chan(2, "Aes", true, 438 * MHZ)
        .privacy(2, AES256)
        .chan(3, "Up", false, 446 * MHZ)
        .patch(3, 0x37, &[3])
        .patch(3, 0x19, &[1]);
    let hits = migration_check(&decode(&b.image(), Family::Fork), Family::Upstream);
    let ids: Vec<&str> = hits.iter().map(|h| h.id).collect();
    assert_eq!(ids, ["A1", "A2", "B7", "B8"], "{hits:#?}");
}

/// A mixed image read as its target family still holds the other family's records: they are checked as going from
/// that family (finding 3), and an unmixed image read as its target has nothing to check.
#[test]
fn mixed_image_is_always_checked() {
    use dm32_codeplug::family::migration_source;
    let up = Image::from_bytes(include_bytes!(
        "../../../conformance/codeplug-upstream/corpus.bin"
    ));
    let cp = decode(&up, Family::Fork);
    assert_eq!(migration_source(&cp, Family::Fork), Some(Family::Upstream));
    let hits = migration_check(&cp, Family::Fork);
    assert!(
        hits.iter().any(|h| h.id == "U2" && h.class == HitClass::A),
        "{hits:#?}"
    );
    let cp = decode(&up, Family::Upstream);
    assert_eq!(migration_source(&cp, Family::Upstream), Some(Family::Fork));
    let hits = migration_check(&cp, Family::Upstream);
    assert!(hits.iter().all(|h| !h.id.starts_with('U')), "{hits:#?}");
    assert!(hits.iter().any(|h| h.id == "C1"), "{hits:#?}");
    // not mixed: the same family has nothing to check
    let fork = decode(&dmr(AES256).image(), Family::Fork);
    assert_eq!(migration_source(&fork, Family::Fork), None);
    assert!(migration_check(&fork, Family::Fork).is_empty());
}

/// A record with several of a family's markers counts once; a UTF-8 zone or contact name is a marker too.
#[test]
fn markers_once_per_record() {
    let mut b = plain();
    b.patch(1, 0x37, &[22]).patch(1, 0x26, &[0x80, 0x81]);
    fork_only(&b, 1);
    let mut b = plain();
    b.zone("x");
    b.img.bytes_mut()[ZONE_DATA..ZONE_DATA + 6].copy_from_slice(&[0xE4, 0xB8, 0xAD, 0, 0, 0]);
    upstream_only(&b, 1);
}

/// Ruling R14 extended: U5 and U6 are one hit each, the channels by number, as B7/B8.
#[test]
fn u5_u6_one_hit_for_all_channels() {
    let mut b = plain();
    b.patch(1, 0x19, &[5])
        .patch(1, 0x37, &[3])
        .chan(4, "Four", false, 446 * MHZ)
        .chan(9, "Nine", false, 446 * MHZ)
        .patch(4, 0x19, &[2])
        .patch(9, 0x19, &[1])
        .patch(9, 0x37, &[7]);
    up_hit(&b, "U5", HitClass::B, "channels 1, 9");
    up_hit(&b, "U6", HitClass::B, "channels 1, 4, 9");
}

#[test]
fn family_name_and_other() {
    assert_eq!(Family::Fork.name(), "fork");
    assert_eq!(Family::Upstream.name(), "upstream");
    assert_eq!(Family::Fork.other(), Family::Upstream);
    assert_eq!(Family::Upstream.other(), Family::Fork);
}
