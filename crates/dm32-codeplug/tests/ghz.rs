//! The fork's channels at 1 GHz and above (fork firmware `core/codeplug/codeplug.c` `freq` / `put_freq`, its site's
//! `fields.js` `getFreq` / `putFreq`, `open-firmware-cps.md` 0x10): the low seven BCD digits keep the 10 Hz units and
//! the top nibble is 0xA or 0xB, adding 1000 or 1100 MHz, up to 1199.99999 MHz. A fork codeplug keeps such a channel
//! through decode, edit and encode; upstream reads the word as malformed BCD and skips the channel, as its firmware
//! does.

use dm32_codeplug::Family;
use dm32_codeplug::csv::{export_all, import_table};
use dm32_codeplug::fields::{FREQ_MAX, freq_decode, freq_decode_fork, freq_encode, freq_max};
use dm32_codeplug::image::Image;
use dm32_codeplug::model::{decode, encode};
use dm32_codeplug::records::{CH_SIZE, Channel, blank_channel, channel_offset, encode_channel};
use dm32_codeplug::validate::{ValidateOpts, validate};

const MHZ: u32 = 1_000_000;

#[test]
fn fork_words_decode_as_the_fork_firmware_reads_them() {
    // open-firmware-cps.md's own example: 1120.00000 MHz is bytes 00 00 00 B2
    assert_eq!(freq_decode_fork([0, 0, 0, 0xB2]), Some(1120 * MHZ));
    assert_eq!(freq_decode_fork([0, 0, 0, 0xA0]), Some(1000 * MHZ));
    assert_eq!(freq_decode_fork([0x99, 0x99, 0x99, 0xB9]), Some(FREQ_MAX));
    assert_eq!(
        freq_decode_fork([0x50, 0x12, 0x96, 0xA2]),
        Some(1_029_612_500)
    );
    // below 1 GHz the word is plain BCD, in both families
    assert_eq!(freq_decode_fork([0, 0, 0x85, 0x43]), Some(438_500_000));
    assert_eq!(freq_decode([0, 0, 0x85, 0x43]), Some(438_500_000));
    // a marker above 0xB, or a non-BCD digit below the marker, is malformed
    assert_eq!(freq_decode_fork([0, 0, 0, 0xC0]), None);
    assert_eq!(freq_decode_fork([0x0A, 0, 0, 0xA0]), None);
    assert_eq!(freq_decode_fork([0, 0, 0, 0]), None);
    // upstream reads the marker as malformed BCD
    assert_eq!(freq_decode([0, 0, 0, 0xB2]), None);
}

#[test]
fn encode_writes_the_fork_marker_at_1_ghz_and_above() {
    assert_eq!(freq_encode(1120 * MHZ), [0, 0, 0, 0xB2]);
    assert_eq!(freq_encode(1000 * MHZ), [0, 0, 0, 0xA0]);
    assert_eq!(freq_encode(FREQ_MAX), [0x99, 0x99, 0x99, 0xB9]);
    assert_eq!(freq_encode(1_029_612_500), [0x50, 0x12, 0x96, 0xA2]);
    assert_eq!(freq_encode(438_500_000), [0, 0, 0x85, 0x43]);
    for hz in [1000 * MHZ, 1_029_612_500, 1_100_000_010, FREQ_MAX] {
        assert_eq!(freq_decode_fork(freq_encode(hz)), Some(hz), "{hz}");
    }
    assert_eq!(freq_max(Family::Fork), FREQ_MAX);
    assert_eq!(freq_max(Family::Upstream), 999_999_990);
}

/// Channel 1 "Simplex" on 446 MHz and channel 7 "Microwave" (the fork's top is 1199.99999 MHz):
/// 1120 MHz receive, 1100.5 MHz transmit.
fn image() -> Image {
    let mut img = Image::blank();
    for (n, name, rx, tx) in [
        (1u16, "Simplex", 446 * MHZ, 446 * MHZ),
        (7, "Microwave", 1120 * MHZ, 1_100_500_000),
    ] {
        let mut c = Channel::new_js();
        c.name = name.to_string();
        c.rx_hz = rx;
        c.tx_hz = tx;
        let r = encode_channel(&c, &blank_channel(), Family::Fork);
        let (bm, bit, off) = channel_offset(n);
        let b = img.bytes_mut();
        b[off..off + CH_SIZE].copy_from_slice(&r);
        b[bm] |= 1 << bit;
    }
    img
}

fn record(img: &Image, n: u16) -> Vec<u8> {
    let off = channel_offset(n).2;
    img.bytes()[off..off + CH_SIZE].to_vec()
}

#[test]
fn a_fork_ghz_channel_is_decoded_and_survives_an_edit_elsewhere() {
    let img = image();
    assert_eq!(
        &record(&img, 7)[0x10..0x18],
        &[0, 0, 0, 0xB2, 0, 0, 0x05, 0xB0]
    );
    let mut cp = decode(&img, Family::Fork);
    let ch = cp
        .channels()
        .iter()
        .find(|e| e.channel.number() == 7)
        .expect("the GHz channel is in the model");
    assert_eq!(
        (ch.channel.rx_hz, ch.channel.tx_hz),
        (1120 * MHZ, 1_100_500_000)
    );
    assert_eq!(
        encode(&cp).unwrap().bytes(),
        img.bytes(),
        "unedited: byte for byte"
    );
    // an edit to another channel re-encodes the whole table: channel 7 stays as it was
    cp.edit_channel(1, |c| c.name = "Renamed".into()).unwrap();
    let out = encode(&cp).unwrap();
    assert_eq!(record(&out, 7), record(&img, 7));
    assert!(
        decode(&out, Family::Fork)
            .channels()
            .iter()
            .any(|e| e.channel.number() == 7)
    );
}

#[test]
fn upstream_skips_a_ghz_channel_as_its_firmware_does() {
    let cp = decode(&image(), Family::Upstream);
    let numbers: Vec<u16> = cp.channels().iter().map(|e| e.channel.number()).collect();
    assert_eq!(numbers, [1]);
}

fn bad_freq(cp: &dm32_codeplug::model::Codeplug) -> usize {
    validate(cp, &ValidateOpts::dm32_default())
        .iter()
        .filter(|p| p.code == "bad_freq")
        .count()
}

#[test]
fn validation_takes_the_fork_up_to_1199_99999_mhz_and_upstream_below_1_ghz() {
    let mut cp = decode(&image(), Family::Fork);
    assert_eq!(bad_freq(&cp), 0);
    cp.edit_channel(7, |c| c.rx_hz = FREQ_MAX).unwrap();
    assert_eq!(bad_freq(&cp), 0);
    cp.edit_channel(7, |c| c.rx_hz = 1200 * MHZ).unwrap();
    assert_eq!(bad_freq(&cp), 1);
    let mut up = decode(&image(), Family::Upstream);
    up.edit_channel(1, |c| c.rx_hz = 1000 * MHZ).unwrap();
    assert_eq!(bad_freq(&up), 1);
}

#[test]
fn a_fork_csv_carries_a_ghz_channel_and_upstream_refuses_one() {
    let cp = decode(&image(), Family::Fork);
    let csv = export_all(&cp)
        .into_iter()
        .find(|f| f.name == "channels.csv")
        .expect("a channels file")
        .bytes;
    let csv = String::from_utf8(csv).unwrap();
    assert!(csv.contains("1120"), "{csv}");
    let mut back = decode(&Image::blank(), Family::Fork);
    let r = import_table(&mut back, &csv, None).expect("imports");
    assert!(r.problems.is_empty(), "{:?}", r.problems);
    let ch = back
        .channels()
        .iter()
        .find(|e| e.channel.name == "Microwave")
        .expect("the GHz channel came back");
    assert_eq!(
        (ch.channel.rx_hz, ch.channel.tx_hz),
        (1120 * MHZ, 1_100_500_000)
    );
    let mut up = decode(&Image::blank(), Family::Upstream);
    let line = "No.,Channel Name,Receive Frequency,Transmit Frequency\n1,Microwave,1120.00000,1120.00000\n";
    let r = import_table(&mut up, line, None);
    assert!(
        r.map_or(true, |r| !r.problems.is_empty()),
        "upstream refuses a GHz frequency"
    );
}

/// Moving a fork codeplug to upstream warns of its GHz channels (B10), and only of those it still holds.
#[test]
fn the_move_to_upstream_names_the_ghz_channels_it_still_holds() {
    use dm32_codeplug::family::migration_check;
    let b10 = |cp: &dm32_codeplug::model::Codeplug| -> Vec<String> {
        migration_check(cp, Family::Upstream)
            .into_iter()
            .filter(|h| h.id == "B10")
            .map(|h| h.item)
            .collect()
    };
    let mut cp = decode(&image(), Family::Fork);
    assert_eq!(b10(&cp), ["channel 7 \"Microwave\""]);
    cp.remove_channel(7).unwrap();
    assert!(b10(&cp).is_empty(), "a deleted GHz channel is not written");
}
