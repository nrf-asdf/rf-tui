//! The stub link's frames and rules (`stub.js`, `stubLinkTest.c`), the embedded stub, and the writer's gate.
//!
//! Live check, skipped (with a message) when its input is absent: `stub_matches_pinned_stubtool` needs the firmware
//! tree at UPSTREAM.lock's `[radiofoundry]` commit and `python3`; it runs `conformance/flash-stub.sh --check`.

mod common;

use common::{Fake, fast};
use dm32_flash::handoff::{
    self, CHUNK_MAX, DL_STUB, Entry, QuietPrompt, STUB_MAGIC, dl, parse_info, parse_received,
};
use dm32_flash::stub::{self, BoardProfile, Mem, SECTOR, StubError, frame, op, sum8};
use dm32_flash::stub_bin::{self, STUB, STUB_SHA256};
use dm32_proto::debuglink::{Decoder, encode};
use dm32_proto::lz4::crc32;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::process::Command;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn hex_of(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---- the embedded stub

#[test]
fn embedded_stub_hashes_to_stubtool_sha256() {
    let got = hex_of(&Sha256::digest(STUB));
    assert_eq!(got, STUB_SHA256);
    // stubtool.py's STUB_UNIV_SHA256, written out in full here as well
    assert_eq!(
        STUB_SHA256,
        "eae5b98615d67ba465061c84a5fb209a902333dc700671ce4ca69a05eb4aaee9"
    );
    assert_eq!(STUB.len(), 7784, "stub/README.md: 7,784 bytes");
}

#[test]
fn embedded_stub_layout_and_led_pins() {
    // linked to run at 0x30000 (stub/README.md), RAM to 0x37C90
    assert_eq!(stub_bin::univ_layout(STUB), Some((0x30000, 0x37C90)));
    // its own LED pins are the DM-32's (PTB1 red 33, PTB0 green 32): the board's image is the embedded one, unchanged
    assert_eq!(&STUB[0xA8..0xB0], &[33, 0, 0, 0, 32, 0, 0, 0]);
    assert_eq!(handoff::stub_image(), STUB);
    // and a patch lands where stubtool.py puts it
    let other = stub_bin::univ_for_board(STUB, 7, 9);
    assert_eq!(&other[0xA8..0xB0], &[7, 0, 0, 0, 9, 0, 0, 0]);
    assert_eq!(&other[..0xA8], &STUB[..0xA8]);
    assert_eq!(&other[0xB0..], &STUB[0xB0..]);
}

#[test]
fn stub_fits_both_spans_the_tree_names_and_the_boot_rom() {
    // hardware-dm32.md 17.2 (0x44000, 80 KB) and stubtool.py's legacy table (0x17000): either is taken when INFO says it
    assert_eq!(
        stub_bin::check_univ_load(STUB, 0x44000, Some((0x44000, 0x14000))),
        Ok((0x30000, 0x37C90))
    );
    assert!(stub_bin::check_univ_load(STUB, 0x17000, Some((0x17000, 0x19000))).is_ok());
    assert!(stub_bin::check_univ_load(STUB, stub_bin::BOOT_ROM_LOAD, None).is_ok());
    // a span too small, a load overlapping the run copy, outside SRAM, unaligned: refused
    assert!(matches!(
        stub_bin::check_univ_load(STUB, 0x44000, Some((0x44000, 0x1000))),
        Err(stub_bin::FitError::OutsideWindow { .. })
    ));
    assert!(matches!(
        stub_bin::check_univ_load(STUB, 0x30800, None),
        Err(stub_bin::FitError::OverlapsRun { .. })
    ));
    assert!(matches!(
        stub_bin::check_univ_load(STUB, 0x57000, None),
        Err(stub_bin::FitError::BadLoad { .. })
    ));
    assert!(matches!(
        stub_bin::check_univ_load(STUB, 0x44002, None),
        Err(stub_bin::FitError::BadLoad { .. })
    ));
    assert_eq!(
        stub_bin::check_univ_load(&STUB[..0x80], 0x44000, None),
        Err(stub_bin::FitError::NotUniversal)
    );
}

#[test]
fn stub_matches_pinned_stubtool() {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance/flash-stub.sh");
    let out = Command::new("bash")
        .arg(script)
        .arg("--check")
        .output()
        .unwrap();
    if out.status.code() == Some(3) {
        eprintln!(
            "skipping stub_matches_pinned_stubtool: no pinned firmware tree or python3: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return;
    }
    assert_eq!(
        out.status.code(),
        Some(0),
        "stub/c7000-stub.bin differs from the pinned stubtool.py's: run conformance/flash-stub.sh\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// ---- the debug link's STUB frames: tests/host/stubLinkTest.c:134-146, byte for byte

/// The golden test's image: 40 bytes, byte i = 7i + 1, into a 256-byte span at 0x30000.
fn golden_image() -> Vec<u8> {
    (0..40u32).map(|i| (7 * i + 1) as u8).collect()
}

fn reply_frame(bytes: &[u8]) -> dm32_proto::debuglink::Frame {
    let mut d = Decoder::new();
    d.feed(bytes);
    d.next_frame().expect("a whole frame").expect("a good CRC")
}

#[test]
fn golden_frames_match_stublinktest_c() {
    let img = golden_image();
    let crc = crc32(&img);
    assert_eq!(crc, 0xC548_D33E, "the golden BEGIN's crc32 field");
    let bad_magic = |mut p: Vec<u8>, magic: u32| {
        p[1..5].copy_from_slice(&magic.to_le_bytes());
        p
    };
    // (what, seq, our payload, the golden request, the golden reply)
    let golden: [(&str, u8, Vec<u8>, &str, &str); 11] = [
        (
            "INFO",
            1,
            dl::info(),
            "a55a1a010100007c12",
            "a55a9a011400004337534200000300000100003b0000000000009159",
        ),
        (
            "ENTER unarmed",
            2,
            dl::enter(),
            "a55a1a0205000343375342d83a",
            "a55a9a02010002328b",
        ),
        (
            "BEGIN bad magic",
            3,
            bad_magic(dl::begin(40, crc, 0x30000), 0x4253_3742),
            "a55a1a0311000142375342280000003ed348c500000300a8ac",
            "a55a9a0301000723ad",
        ),
        (
            "BEGIN",
            4,
            dl::begin(40, crc, 0x30000),
            "a55a1a0411000143375342280000003ed348c500000300958c",
            "a55a9a04050000000000006c6d",
        ),
        (
            "DATA 0",
            5,
            dl::data(0, &img[..30]),
            "a55a1a052300020000000001080f161d242b323940474e555c636a71787f868d949ba2a9b0b7bec5cc6cac",
            "a55a9a050500001e0000004293",
        ),
        (
            "DATA 30",
            6,
            dl::data(30, &img[30..]),
            "a55a1a060f00021e000000d3dae1e8eff6fd040b12d15a",
            "a55a9a06050000280000004750",
        ),
        (
            "INFO armed",
            7,
            dl::info(),
            "a55a1a07010000e535",
            "a55a9a071400004337534200000300000100003b000128000000560f",
        ),
        (
            "ENTER on air",
            8,
            dl::enter(),
            "a55a1a0805000343375342a4ab",
            "a55a9a08010003b8f3",
        ),
        (
            "ENTER bad magic",
            9,
            bad_magic(dl::enter(), 0x4253_37bc),
            "a55a1a09050003bc375342d4a7",
            "a55a9a0901000788c5",
        ),
        (
            "ENTER",
            10,
            dl::enter(),
            "a55a1a0a050003433753420224",
            "a55a9a0a010000b32e",
        ),
        (
            "bad op",
            11,
            vec![9],
            "a55a1a0b010009feeb",
            "a55a9a0b0100024578",
        ),
    ];
    for (what, seq, payload, req, reply) in &golden {
        assert_eq!(
            hex_of(&encode(DL_STUB, *seq, payload).unwrap()),
            *req,
            "{what}: the request"
        );
        let f = reply_frame(&hex(reply));
        assert_eq!(
            (f.cmd, f.seq),
            (DL_STUB | 0x80, *seq),
            "{what}: the reply's cmd and seq"
        );
    }
    // the replies, read as the hand-off reads them (status byte, then the fields)
    let status = |i: usize| reply_frame(&hex(golden[i].4)).payload[0];
    let after = |i: usize| reply_frame(&hex(golden[i].4)).payload[1..].to_vec();
    let info = parse_info(&after(0)).expect("INFO parses");
    assert_eq!(
        (
            info.load,
            info.size,
            info.max_chunk,
            info.armed,
            info.received
        ),
        (0x30000, 256, 59, false, 0)
    );
    assert_eq!(info.chunk(), CHUNK_MAX);
    assert_eq!(status(1), 2, "ENTER unarmed: bad argument");
    assert_eq!(status(2), 7, "BEGIN bad magic: refused");
    assert_eq!(parse_received(&after(3)), Some(0), "BEGIN: received 0");
    assert_eq!(parse_received(&after(4)), Some(30), "DATA 0: received 30");
    assert_eq!(parse_received(&after(5)), Some(40), "DATA 30: received 40");
    let armed = parse_info(&after(6)).unwrap();
    assert!(armed.armed && armed.received == 40, "INFO armed: {armed:?}");
    assert_eq!(status(7), 3, "ENTER on air: busy");
    assert_eq!(status(8), 7, "ENTER bad magic: refused");
    assert_eq!(status(9), 0, "ENTER: ok");
    assert_eq!(status(10), 2, "bad op: bad argument");
    assert_eq!(STUB_MAGIC, u32::from_le_bytes(*b"C7SB"));
}

#[test]
fn data_frames_are_hazard_free_and_cover_the_stub() {
    let img = handoff::stub_image();
    let plan = handoff::plan_data(&img, CHUNK_MAX).expect("the embedded stub can be framed");
    let mut at = 0;
    for &(off, len) in &plan {
        assert_eq!(off, at);
        assert!((1..=CHUNK_MAX).contains(&len));
        at += len;
    }
    assert_eq!(at, img.len());
    // a pair the CPS shim reads as a write or reboot, inside the image: the frames are cut between its two bytes
    let mut img = vec![0x11u8; 200];
    img[50] = 0x58;
    img[51] = 0x01;
    img[120] = 0x43;
    img[121] = 0x06;
    let plan = handoff::plan_data(&img, CHUNK_MAX).unwrap();
    assert!(plan.iter().any(|&(off, _)| off == 51), "{plan:?}");
    assert!(plan.iter().any(|&(off, _)| off == 121), "{plan:?}");
    for &(off, len) in &plan {
        let p = dl::data(off as u32, &img[off..off + len]);
        assert!(
            (0..=255u8).any(
                |s| dm32_proto::cps::stream_hazard(&encode(DL_STUB, s, &p).unwrap()).is_none()
            ),
            "frame at {off} has no clean seq"
        );
    }
}

// ---- the stub's own frames

#[test]
fn stub_frame_layout_and_checksum() {
    assert_eq!(frame(op::HELLO, &[]), [0x02, 0x01, 0x00, 0x00, 0x00, 0x03]);
    // sum8 wraps; the length is big endian
    let p = vec![0xFFu8; 0x102];
    let f = frame(op::PEEK, &p);
    assert_eq!(&f[..6], &[0x02, 0x02, 0x01, 0x02, sum8(&p), 0x03]);
    assert_eq!(sum8(&p), (0x102u32 * 0xFF % 256) as u8);
    assert_eq!(&f[6..], &p[..]);
}

fn link_on(fake: &mut Fake) -> dm32_flash::stub::StubLink<'_> {
    handoff::enter_with(fake, Entry::AlreadyRunning, fast(), &mut QuietPrompt)
        .expect("the stub answers")
}

#[test]
fn ok_reply_returns_its_body() {
    let mut fake = Fake::stub();
    let mut link = link_on(&mut fake);
    assert_eq!(link.peek(0x2000_0000, 4).unwrap(), vec![0; 4]);
    assert_eq!(link.retried(), 0);
}

#[test]
fn damaged_reply_is_asked_again() {
    let mut fake = Fake::stub();
    // reply 0 is HELLO's; reply 1 (the first PEEK's) is damaged: its checksum fails
    fake.faults.flip = vec![1];
    let mut link = link_on(&mut fake);
    assert_eq!(link.peek(0x2000_0000, 4).unwrap(), vec![0; 4]);
    assert_eq!(link.retried(), 1);
    drop(link);
    assert_eq!(fake.ops(op::PEEK).len(), 2);
}

#[test]
fn badsum_status_is_asked_again() {
    let mut fake = Fake::stub();
    fake.faults.badsum = (op::PEEK, 2);
    let mut link = link_on(&mut fake);
    assert_eq!(link.peek(0x2000_0000, 2).unwrap(), vec![0; 2]);
    assert_eq!(link.retried(), 2);
    drop(link);
    assert_eq!(fake.ops(op::PEEK).len(), 3);
}

#[test]
fn other_status_stops_at_once() {
    for st in [
        stub::status::BADOP,
        stub::status::SPITIMEOUT,
        stub::status::TOOLONG,
        stub::status::NOWEL,
    ] {
        let mut fake = Fake::stub();
        fake.faults.status = Some((op::PEEK, st));
        let mut link = link_on(&mut fake);
        match link.peek(0x2000_0000, 4) {
            Err(StubError::Status { op: o, status }) => assert_eq!((o, status), (op::PEEK, st)),
            other => panic!("{other:?}"),
        }
        drop(link);
        assert_eq!(
            fake.ops(op::PEEK).len(),
            1,
            "status 0x{st:02x} is not asked again"
        );
    }
}

#[test]
fn seven_tries_then_no_clean_reply() {
    let mut fake = Fake::stub();
    fake.faults.drop = (op::PEEK, 100);
    let mut link = link_on(&mut fake);
    match link.peek(0x2000_0000, 4) {
        Err(StubError::NoCleanReply { op: o, tries, why }) => {
            assert_eq!((o, tries), (op::PEEK, 7));
            assert!(why.contains("header"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    drop(link);
    assert_eq!(fake.ops(op::PEEK).len(), 7);
    // six missing, the seventh answered: taken
    let mut fake = Fake::stub();
    fake.faults.drop = (op::PEEK, 6);
    let mut link = link_on(&mut fake);
    assert!(link.peek(0x2000_0000, 4).is_ok());
}

// ---- CONFIG, the chips, and the writer's gate

#[test]
fn config_sends_the_dm32_profile_and_checks_the_echo() {
    let mut fake = Fake::stub();
    let mut link = link_on(&mut fake);
    link.config(&BoardProfile::DM32).unwrap();
    assert_eq!(link.configured(), Some(&BoardProfile::DM32));
    let j = link.jedec().unwrap().clone();
    assert_eq!((j.prog.as_str(), j.data.as_str()), ("c84014", "c84018"));
    drop(link);
    assert_eq!(fake.configs.len(), 1);
    let c = &fake.configs[0];
    // clock twice (measured, whole MHz: the fake's timer runs at 24 MHz), latch, key, red, green, id, nand, uart, 0
    let hz = u32::from_be_bytes(c[..4].try_into().unwrap());
    assert_eq!(&c[..4], &c[4..8]);
    assert_eq!(hz % 1_000_000, 0);
    assert!((23_000_000..=25_000_000).contains(&hz), "{hz}");
    assert_eq!(&c[8..], &[255, 255, 33, 32, 1, 0, 3, 0]);
    // the order: two timer peeks, CONFIG, HELLO (the echo), then the JEDEC ID of both chips
    let ops: Vec<u8> = fake.requests.iter().map(|(o, _)| *o).collect();
    assert_eq!(
        ops,
        [
            op::HELLO,
            op::PEEK,
            op::PEEK,
            op::CONFIG,
            op::HELLO,
            op::SPI,
            op::SPI
        ]
    );
    let spi = fake.ops(op::SPI);
    assert_eq!(
        &spi[0][..6],
        &[0x04, 0, 0, 0, 1, 0],
        "program flash: SSI_PROG, flags 1, no cs"
    );
    assert_eq!(
        &spi[1][..6],
        &[0x14, 0x0A, 0, 0, 3, 18],
        "data flash: SSI_DATA, flags 3, cs 18"
    );
    assert_eq!(&spi[0][6..], &[0, 1, 0, 3, 0x9F]);
}

#[test]
fn a_stub_configured_already_gets_no_second_config_but_its_chips_are_checked() {
    let mut fake = Fake::configured_stub();
    let mut link = link_on(&mut fake);
    link.config(&BoardProfile::DM32).unwrap();
    drop(link);
    assert!(fake.configs.is_empty());
    assert_eq!(fake.ops(op::SPI).len(), 2);
}

#[test]
fn config_echo_required_before_write() {
    use dm32_flash::permit::FlashPermit;
    use dm32_flash::stub::StubWriter;
    // no CONFIG yet: no writer, no checksum, no read
    let mut fake = Fake::stub();
    let mut link = link_on(&mut fake);
    assert!(matches!(
        StubWriter::new(&mut link, FlashPermit::for_test()),
        Err(StubError::NotConfigured)
    ));
    assert!(matches!(
        link.sums(Mem::Prog, 0, 1),
        Err(StubError::NotConfigured)
    ));
    assert!(matches!(
        link.read(Mem::Prog, 0, 1),
        Err(StubError::NotConfigured)
    ));
    drop(link);
    assert!(fake.ops(op::SUMS).is_empty() && fake.ops(op::READ).is_empty());

    // a stub that ignores CONFIG: its HELLO does not echo the board, and nothing is written
    let mut fake = Fake::stub();
    fake.faults.ignore_config = true;
    let mut link = link_on(&mut fake);
    match link.config(&BoardProfile::DM32) {
        Err(StubError::ConfigNotTaken {
            board, want_board, ..
        }) => assert_eq!((board, want_board), (0, 1)),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        StubWriter::new(&mut link, FlashPermit::for_test()),
        Err(StubError::NotConfigured)
    ));
    drop(link);
    assert_eq!(fake.flash_writes, 0);

    // chips that do not answer: CONFIG took, but the link is still not ready
    let mut fake = Fake::stub();
    fake.faults.jedec_silent = true;
    let mut link = link_on(&mut fake);
    assert!(matches!(
        link.config(&BoardProfile::DM32),
        Err(StubError::ChipSilent { .. })
    ));
    assert!(matches!(
        StubWriter::new(&mut link, FlashPermit::for_test()),
        Err(StubError::NotConfigured)
    ));

    // an older stub (protocol 6): no WRITE, so no writer
    let mut fake = Fake::stub();
    fake.version = 6;
    let mut link = link_on(&mut fake);
    assert!(matches!(
        link.config(&BoardProfile::DM32),
        Err(StubError::OldStub { version: 6 })
    ));

    // configured and checked: the writer is built
    let mut fake = Fake::stub();
    let mut link = link_on(&mut fake);
    link.config(&BoardProfile::DM32).unwrap();
    let mut w = StubWriter::new(&mut link, FlashPermit::for_test()).unwrap();
    let sec = [0x5Au8; SECTOR];
    assert_eq!(w.write_sector(0xC000, &sec).unwrap(), crc32(&sec));
    drop(link);
    assert_eq!(fake.flash_writes, 1);
    assert_eq!(&fake.prog[0xC000..0xD000], &sec[..]);
}

#[test]
fn writer_refuses_the_bootloader_and_partial_sectors() {
    use dm32_flash::permit::FlashPermit;
    use dm32_flash::stub::StubWriter;
    let mut fake = Fake::stub();
    let mut link = link_on(&mut fake);
    link.config(&BoardProfile::DM32).unwrap();
    let mut w = StubWriter::new(&mut link, FlashPermit::for_test()).unwrap();
    let sec = [0u8; SECTOR];
    for addr in [0, 0x1000, 0xB000, 0xC001, 0x10_0000, 0xFFFF_F000] {
        assert!(
            matches!(
                w.write_sector(addr, &sec),
                Err(StubError::WriteOutside { .. })
            ),
            "0x{addr:x}"
        );
    }
    // the codec slot's last sector and the first application sector are writable
    assert!(w.write_sector(0xFF000, &sec).is_ok());
    // a blank sector goes without data: 10 bytes of payload
    assert_eq!(
        w.write_sector(0xD000, &[0xFF; SECTOR]).unwrap(),
        crc32(&[0xFF; SECTOR])
    );
    drop(link);
    let writes = fake.ops(0x0E);
    assert_eq!(writes.len(), 2, "nothing went out for a refused address");
    assert_eq!(writes[0].len(), 10 + SECTOR);
    assert_eq!(writes[1].len(), 10);
    assert_eq!(&writes[1][..10], &[0x04, 0, 0, 0, 1, 0, 0, 0, 0xD0, 0]);
}

#[test]
fn write_status_bytes_name_the_fault() {
    use dm32_flash::permit::FlashPermit;
    use dm32_flash::stub::StubWriter;
    for (st, want) in [
        (stub::status::NOWEL, "write-protected"),
        (stub::status::SPITIMEOUT, "stayed busy"),
    ] {
        let mut fake = Fake::stub();
        fake.faults.status = Some((0x0E, st));
        let mut link = link_on(&mut fake);
        link.config(&BoardProfile::DM32).unwrap();
        let mut w = StubWriter::new(&mut link, FlashPermit::for_test()).unwrap();
        let e = w.write_sector(0xC000, &[0; SECTOR]).unwrap_err();
        assert!(e.to_string().contains(want), "{e}");
    }
}

/// The writer is the only way to send op 0x0E, and it takes a FlashPermit: the op is a private const of stub.rs,
/// named only in its definition, the request path's refusal and the writer's impl; the writer's one constructor
/// consumes a permit; nothing builds a writer or a permit by hand. (Who may mint a permit is
/// dm32-proto/tests/permit_callers.rs's `only_the_flash_gate_mints_a_flash_permit`.)
#[test]
fn writer_needs_permit() {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let stub = std::fs::read_to_string(src.join("stub.rs")).unwrap();
    let code: Vec<&str> = stub
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect();
    let flat = code.join("\n");
    assert!(
        flat.contains("\nconst OP_WRITE: u8 = 0x0E;"),
        "OP_WRITE is a private const"
    );
    assert!(!flat.contains("pub const OP_WRITE"));
    let writer_at = flat
        .find("impl<'l, 't> StubWriter<'l, 't> {")
        .expect("the writer's impl");
    for (i, _) in flat.match_indices("OP_WRITE") {
        let line_start = flat[..i].rfind('\n').map_or(0, |k| k + 1);
        let line = &flat[line_start..flat[i..].find('\n').map_or(flat.len(), |k| i + k)];
        assert!(
            i > writer_at
                || line.contains("const OP_WRITE")
                || line.contains("assert_ne!(op, OP_WRITE"),
            "OP_WRITE used outside the writer: {line}"
        );
    }
    assert!(flat.contains(
        "pub fn new(link: &'l mut StubLink<'t>, permit: FlashPermit) -> Result<Self, StubError> {"
    ));
    assert_eq!(
        flat.matches("Ok(Self { link })").count(),
        1,
        "one constructor builds the writer"
    );
    // no other file of the crate builds a writer, names op 0x0E, or makes a permit by hand
    for e in std::fs::read_dir(&src).unwrap().flatten() {
        let f = e.file_name().into_string().unwrap();
        let text = std::fs::read_to_string(e.path()).unwrap();
        if f != "stub.rs" {
            assert!(!text.contains("StubWriter {"), "{f} builds a StubWriter");
            assert!(!text.contains("OP_WRITE"), "{f} names OP_WRITE");
        }
        if f != "permit.rs" {
            assert!(
                !text.contains("FlashPermit {"),
                "{f} builds a FlashPermit by hand"
            );
        }
    }
    // and the permit has no way in but the gates' proof and the test-only token
    let permit = std::fs::read_to_string(src.join("permit.rs")).unwrap();
    assert!(permit.contains("pub unsafe trait FlashGatesPassed {}"));
    assert!(permit.contains("pub fn new<G: FlashGatesPassed>(proof: G) -> Self {"));
    assert!(permit.contains("#[cfg(feature = \"test-util\")]\n    pub fn for_test() -> Self {"));
    assert!(
        !permit.contains("derive("),
        "no derived Clone, Copy or Default"
    );
}

// ---- reads and checksums

#[test]
fn sums_and_read_match_the_flash() {
    let mut fake = Fake::stub();
    let want = fake.prog.clone();
    let mut link = link_on(&mut fake);
    link.config(&BoardProfile::DM32).unwrap();
    let sums = link.sums(Mem::Prog, 0x20000, 16).unwrap();
    for (i, s) in sums.iter().enumerate() {
        let a = 0x20000 + i * SECTOR;
        assert_eq!(s.crc, crc32(&want[a..a + SECTOR]));
    }
    // 40 sectors: three READ requests (16, 16, 8), raw, LZ4 and blank records alike
    let got = link.read(Mem::Prog, 0x3C000, 40).unwrap();
    for (i, sec) in got.iter().enumerate() {
        let a = 0x3C000 + i * SECTOR;
        assert_eq!(&sec[..], &want[a..a + SECTOR], "sector 0x{a:x}");
    }
    assert!(matches!(
        link.sums(Mem::Prog, 0, 17),
        Err(StubError::Range { .. })
    ));
    assert!(matches!(
        link.read(Mem::Prog, 0xFF000, 2),
        Err(StubError::Range { .. })
    ));
    assert!(matches!(
        link.read(Mem::Prog, 0x800, 1),
        Err(StubError::Range { .. })
    ));
    let d = link.read(Mem::Data, 0x1000, 1).unwrap();
    assert!(d[0].iter().all(|&b| b == 0x22));
    drop(link);
    let reads = fake.ops(op::READ);
    assert_eq!(reads.len(), 4);
    let counts: Vec<u8> = reads[..3].iter().map(|p| p[10]).collect();
    assert_eq!(counts, [16, 16, 8]);
    assert!(
        reads[..3].iter().all(|p| p[11] == 1),
        "compressed by default"
    );
    assert_eq!(&reads[3][..6], &[0x14, 0x0A, 0, 0, 3, 18]);
}

#[test]
fn read_resumes_where_the_damaged_frame_stopped() {
    let mut fake = Fake::stub();
    let want = fake.prog.clone();
    // replies: 0 HELLO, 1-2 PEEK, 3 CONFIG, 4 HELLO, 5-6 SPI; then the first READ's six sector frames, 7-12: damage
    // the third (9; the three after it are drained); then the resumed read's first frame (13), the same sector again
    fake.faults.flip = vec![9, 13];
    let mut link = link_on(&mut fake);
    link.config(&BoardProfile::DM32).unwrap();
    let got = link.read(Mem::Prog, 0x20000, 6).unwrap();
    for (i, sec) in got.iter().enumerate() {
        let a = 0x20000 + i * SECTOR;
        assert_eq!(&sec[..], &want[a..a + SECTOR]);
    }
    drop(link);
    let reads = fake.ops(op::READ);
    let starts: Vec<(u32, u8, u8)> = reads
        .iter()
        .map(|p| {
            (
                u32::from_be_bytes(p[6..10].try_into().unwrap()),
                p[10],
                p[11],
            )
        })
        .collect();
    // the first read stops at the third sector; it resumes there, compressed after one failure, uncompressed after two
    assert_eq!(
        starts,
        [(0x20000, 6, 1), (0x22000, 4, 1), (0x22000, 4, 0)],
        "{starts:x?}"
    );
}

#[test]
fn a_misplaced_sector_is_caught_by_sums_and_read_again() {
    let mut fake = Fake::stub();
    let want = fake.prog.clone();
    // the record for 0x21000 carries the next sector, with that sector's own CRC: it passes the record check
    fake.faults.misplace = vec![0x21000];
    let mut link = link_on(&mut fake);
    link.config(&BoardProfile::DM32).unwrap();
    let got = link.read(Mem::Prog, 0x20000, 3).unwrap();
    assert_eq!(&got[1][..], &want[0x21000..0x22000]);
    assert_eq!(link.retried(), 1);
    drop(link);
    let reads = fake.ops(op::READ);
    assert_eq!(reads.len(), 2);
    assert_eq!(
        &reads[1][6..],
        &[0, 2, 0x10, 0, 1, 0],
        "the one sector again, uncompressed"
    );
}

#[test]
fn read_gives_up_after_seven_failures_in_a_row() {
    let mut fake = Fake::stub();
    fake.faults.flip = (7..40).collect();
    let mut link = link_on(&mut fake);
    link.config(&BoardProfile::DM32).unwrap();
    match link.read(Mem::Prog, 0x20000, 2) {
        Err(StubError::Read { addr, tries, .. }) => assert_eq!((addr, tries), (0x20000, 7)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn read_status_badop_or_toolong_stops() {
    for st in [stub::status::BADOP, stub::status::TOOLONG] {
        let mut fake = Fake::stub();
        let mut link = link_on(&mut fake);
        link.config(&BoardProfile::DM32).unwrap();
        drop(link);
        fake.faults.status = Some((op::READ, st));
        let mut link = link_on(&mut fake);
        link.config(&BoardProfile::DM32).unwrap();
        assert!(
            matches!(link.read(Mem::Prog, 0, 1), Err(StubError::Status { status, .. }) if status == st)
        );
        drop(link);
        assert_eq!(fake.ops(op::READ).len(), 1);
    }
}

#[test]
fn restart_is_the_stub_js_poke_sequence() {
    let mut fake = Fake::configured_stub();
    let link = link_on(&mut fake);
    link.restart().unwrap();
    assert!(fake.reset);
    let le = |v: u32| v.to_le_bytes().to_vec();
    assert_eq!(
        fake.pokes,
        [
            (stub::CRASH_SOFT_MARK, le(stub::CRASH_BOOT_SOFT)),
            (stub::WDT_LOCK, le(stub::WDT_KEY)),
            (stub::WDT_EN, le(0)),
            (stub::WDT_LOCK, le(0)),
            (stub::QUAD_ENABLE, le(0)),
            (stub::LCSFC_BAUDR, le(4)),
            (stub::SYS_SOFT_RSTN, le(0)),
        ]
    );
}

#[test]
fn a_writer_whose_link_was_reconfigured_and_failed_refuses_to_write() {
    use dm32_flash::permit::FlashPermit;
    use dm32_flash::stub::StubWriter;
    let mut fake = Fake::stub();
    // the first CONFIG is taken, a second one ignored (HELLO keeps echoing the first)
    fake.faults.configs_taken = Some(1);
    let mut link = link_on(&mut fake);
    link.config(&BoardProfile::DM32).unwrap();
    let mut w = StubWriter::new(&mut link, FlashPermit::for_test()).unwrap();
    let other = BoardProfile {
        id: 2,
        ..BoardProfile::DM32
    };
    assert!(matches!(
        w.link().config(&other),
        Err(StubError::ConfigNotTaken { .. })
    ));
    assert!(matches!(
        w.write_sector(0xC000, &[0x5A; SECTOR]),
        Err(StubError::NotConfigured)
    ));
    drop(link);
    assert!(fake.ops(0x0E).is_empty(), "no WRITE went out");
    assert_eq!(fake.flash_writes, 0);
}

#[test]
fn timing_default_is_the_trees() {
    use std::time::Duration;
    let t = dm32_flash::stub::Timing::default();
    let ms = Duration::from_millis;
    assert_eq!(
        (t.header, t.body_base, t.tries, t.retry_pause),
        (ms(1000), ms(500), 7, ms(20))
    );
    // the body's wait is 500 ms + 0.2 ms a byte: 4106 bytes (a WRITE's frame) 1321.2 ms
    assert_eq!(
        t.body_wait(4106),
        Duration::from_micros(500_000 + 200 * 4106)
    );
    assert_eq!(t.body_wait(0), ms(500));
    assert_eq!((t.dl_reply, t.dl_tries), (ms(1000), 4));
    assert_eq!(
        (t.after_enter, t.enter_drain, t.hello_within),
        (ms(300), ms(300), ms(3000))
    );
    assert_eq!((t.read_first, t.read_next), (ms(3000), ms(1500)));
    assert_eq!((t.drain_quiet, t.drain_limit), (ms(400), ms(8000)));
    assert_eq!(
        (t.sums_base, t.sums_per, t.write_base),
        (ms(1000), ms(150), ms(4000))
    );
    assert_eq!(
        (t.timer_span, t.attach_drain, t.rom_ack),
        (ms(300), ms(300), ms(1000))
    );
}

/// The observer hears only outermost operations: READ's SUMS verify and CONFIG's HELLO are inside them; a top-level
/// SUMS or HELLO is its own record.
#[test]
fn observer_reports_only_outermost_ops() {
    use std::cell::RefCell;
    use std::rc::Rc;
    let mut fake = Fake::stub();
    let mut link = link_on(&mut fake);
    let seen: Rc<RefCell<Vec<&'static str>>> = Rc::default();
    let s2 = Rc::clone(&seen);
    link.set_observer(Box::new(move |r| s2.borrow_mut().push(r.op)));
    link.config(&BoardProfile::DM32).unwrap();
    assert_eq!(*seen.borrow(), ["INFO"], "no HELLO from inside CONFIG");
    seen.borrow_mut().clear();
    link.read(Mem::Prog, 0x20000, 3).unwrap();
    assert_eq!(*seen.borrow(), ["READ"], "no SUMS from inside READ");
    seen.borrow_mut().clear();
    link.sums(Mem::Prog, 0x20000, 2).unwrap();
    link.hello().unwrap();
    assert_eq!(*seen.borrow(), ["SUMS", "HELLO"]);
}
