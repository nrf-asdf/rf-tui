use dm32_codeplug::Family;
use dm32_codeplug::fields::*;
use dm32_codeplug::image::*;

#[test]
fn freq_roundtrip() {
    assert_eq!(freq_decode([0x00, 0x00, 0x85, 0x43]), Some(438_500_000));
    assert_eq!(freq_decode([0, 0, 0, 0]), None);
    assert_eq!(freq_decode([0x0A, 0, 0, 0]), None);
    assert_eq!(freq_encode(438_500_000), [0, 0, 0x85, 0x43]);
    assert_eq!(freq_encode(446_006_250), [0x25, 0x06, 0x60, 0x44]);
    assert_eq!(freq_decode(freq_encode(446_006_250)), Some(446_006_250));
}

#[test]
fn tones() {
    assert_eq!(tone_decode(0x0670), Tone::Ctcss(670));
    assert_eq!(
        tone_decode(0x8023),
        Tone::Dcs {
            code: 0o023,
            inverted: false
        }
    );
    assert_eq!(
        tone_decode(0xC023),
        Tone::Dcs {
            code: 0o023,
            inverted: true
        }
    );
    for w in [0, 0xFFFF, 0x4023, 0x0299, 0x3001, 0x8823, 0x0A00] {
        assert_eq!(tone_decode(w), Tone::None, "{w:#x}");
    }
    assert_eq!(tone_decode(0x0300), Tone::Ctcss(300));
    assert_eq!(tone_decode(0x3000), Tone::Ctcss(3000));
    assert_eq!(tone_encode(&Tone::Ctcss(670)), 0x0670);
    assert_eq!(
        tone_encode(&Tone::Dcs {
            code: 0o023,
            inverted: false
        }),
        0x8023
    );
    assert_eq!(
        tone_encode(&Tone::Dcs {
            code: 0o023,
            inverted: true
        }),
        0xC023
    );
    assert_eq!(tone_encode(&Tone::None), 0xFFFF);
    assert_eq!(tone_encode(&Tone::Ctcss(299)), 0xFFFF);
    assert_eq!(
        tone_encode(&Tone::Dcs {
            code: 0o1000,
            inverted: false
        }),
        0xFFFF
    );
    assert_eq!(Tone::Ctcss(670).to_string(), "67.0");
    assert_eq!(Tone::Ctcss(2503).to_string(), "250.3");
    assert_eq!(
        Tone::Dcs {
            code: 0o023,
            inverted: false
        }
        .to_string(),
        "D023N"
    );
    assert_eq!(
        Tone::Dcs {
            code: 0o023,
            inverted: true
        }
        .to_string(),
        "D023I"
    );
    assert_eq!(Tone::None.to_string(), "");
}

#[test]
fn names() {
    assert_eq!(
        name_decode(&[0x43, 0x48, 0x31, 0xFF, 0xFF], Family::Fork),
        "CH1"
    );
    assert_eq!(name_decode(&[0x41, 0xE9, 0x00, 0x42], Family::Fork), "Aé");
    assert_eq!(name_decode(&[0x41; 16], Family::Fork).chars().count(), 16);
    assert_eq!(
        name_encode("CH1", 6, Family::Fork),
        [0x43, 0x48, 0x31, 0xFF, 0xFF, 0xFF]
    );
    assert_eq!(name_encode("é", 3, Family::Fork), [0xE9, 0xFF, 0xFF]);
    // 0xFF (ÿ) and non-Latin-1 become '?'; astral chars are two UTF-16 units, so two '?'
    assert_eq!(name_encode("ÿ€", 3, Family::Fork), [0x3F, 0x3F, 0xFF]);
    assert_eq!(
        name_encode("\u{1F600}", 4, Family::Fork),
        [0x3F, 0x3F, 0xFF, 0xFF]
    );
    assert_eq!(name_encode("toolong", 4, Family::Fork), b"tool");
}

#[test]
fn bcd_ids() {
    assert_eq!(bcd_id_decode([0x01, 0x23, 0x45, 0x67]), Some(1_234_567));
    assert_eq!(bcd_id_decode([0x99, 0x99, 0x99, 0x99]), None);
    assert_eq!(bcd_id_decode([0x0A, 0, 0, 0]), None);
    assert_eq!(bcd_id_encode(1_234_567), [1, 0x23, 0x45, 0x67]);
    assert_eq!(bcd_id_encode(123_456_789), [0x23, 0x45, 0x67, 0x89]);
}

#[test]
fn mhz_text() {
    assert_eq!(mhz(438_500_000), "438.500");
    assert_eq!(mhz(146_520_000), "146.520");
    assert_eq!(mhz(145_612_500), "145.6125");
    assert_eq!(mhz(446_006_250), "446.00625");
    assert_eq!(mhz(0), "0.000");
}

#[test]
fn image_layout() {
    assert_eq!(CODEPLUG_SPAN, 0x120000);
    assert_eq!(
        EDITOR_REGIONS,
        [
            (0x80, 0x6060),
            (0x7500, 0xB000),
            (0xE000, 0xF000),
            (0x20000, 0x211A0),
            (0x9B000, 0xAEE60)
        ]
    );
    let a = Image::from_bytes(&[1, 2, 3]);
    assert_eq!(a.bytes().len(), CODEPLUG_SPAN);
    assert_eq!(&a.bytes()[..4], &[1, 2, 3, 0xFF]);
    // bytes past the span are kept (CodeplugImage.from grows for a large ID DB)
    let big = Image::from_bytes(&vec![7; CODEPLUG_SPAN + 5]);
    assert_eq!(big.bytes().len(), CODEPLUG_SPAN + 5);
    assert!(big.bytes().iter().all(|&x| x == 7));
}

#[test]
fn blank_image() {
    let img = Image::blank();
    let b = img.bytes();
    assert_eq!(b.len(), CODEPLUG_SPAN);
    assert!(b[0x3780..0x3790].iter().all(|&x| x == 0));
    assert_eq!(b[0x377F], 0xFF);
    assert_eq!(b[0x3790], 0xFF);
    for bank in 1..8 {
        let a = 0x20000 + 0x7B1B0 + (bank - 1) * 0x1C10;
        assert!(b[a..a + 16].iter().all(|&x| x == 0));
        assert_eq!(b[a + 16], 0xFF);
        assert_eq!(b[a - 1], 0xFF);
    }
    let z = 0x8010..0x8030 + 68 * 0xB0;
    assert!(b[z.clone()].iter().all(|&x| x == 0));
    assert_eq!(b[z.end], 0xFF);
    assert_eq!(b[0x8010 - 1], 0xFF);
    let l = 0x20000 + 0x8D620;
    assert!(b[l..l + 76].iter().all(|&x| x == 0));
    assert_eq!(b[l + 76], 0xFF);
    assert_eq!(b[l - 1], 0xFF);
}
