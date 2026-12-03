//! The sim's flash side (`stubsim.rs`): the debug link's STUB command as the firmware runs it (`stub_load.c`,
//! `stub_entry.c`, the golden frames of `tests/host/stubLinkTest.c`), the boot ROM, the RAM stub over both flash chips,
//! the fault modes of `fakec7000.js`, and a power cut during a write. The host side is `dm32-flash`'s own code
//! (`handoff::enter`, `StubLink`, `StubWriter`), driven against the sim as it will drive a radio.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

use dm32_flash::handoff::{self, Entry, QuietPrompt, Refusal, dl};
use dm32_flash::permit::FlashPermit;
use dm32_flash::stub::{
    BoardProfile, Mem, SECTOR, StubError, StubLink, StubWriter, Timing, frame, sum8,
};
use dm32_proto::debuglink::{CMD_VERSION, Decoder, encode};
use dm32_proto::lz4::crc32;
use dm32_proto::transport::Transport;
use dm32_sim::{
    BadWrite, Line, RomTiming, SimConfig, SimHandle, SimRadio, synthetic_app, synthetic_codec_slot,
    synthetic_program_flash,
};

const APP: usize = 0xC000;
const SLOT: usize = 0xE8000;

/// The host's waits, shortened where the sim answers at once; the hand-off's still allow the radio's 100 ms
/// (`STUB_ENTER_DELAY_MS`) before the stub runs.
fn quick() -> Timing {
    Timing {
        header: Duration::from_millis(1000),
        body_base: Duration::from_millis(1000),
        tries: 3,
        retry_pause: Duration::from_millis(1),
        read_first: Duration::from_millis(1000),
        read_next: Duration::from_millis(1000),
        drain_quiet: Duration::from_millis(5),
        drain_limit: Duration::from_millis(200),
        timer_span: Duration::from_millis(60),
        sums_base: Duration::from_millis(1000),
        sums_per: Duration::from_millis(5),
        write_base: Duration::from_millis(1000),
        dl_reply: Duration::from_millis(1000),
        dl_tries: 4,
        after_enter: Duration::from_millis(1),
        enter_drain: Duration::from_millis(5),
        hello_within: Duration::from_millis(3000),
        attach_drain: Duration::from_millis(5),
        rom_wait: Duration::from_millis(5000),
        rom_ack: Duration::from_millis(1000),
        rom_repeat: None,
        rom_repeat_after: Duration::from_millis(150),
    }
}

/// The boot ROM's greeting, window and the firmware's start, short (the window is the measured 48 ms).
const ROM: RomTiming = RomTiming {
    greet_ms: 30,
    window_ms: 48,
    boot_ms: 60,
};

fn cfg() -> SimConfig {
    let mut c = SimConfig::firmware_dm32();
    c.rom = ROM;
    c
}

fn radio(c: SimConfig) -> (SimRadio, SimHandle) {
    let r = SimRadio::new(c);
    let h = r.handle();
    (r, h)
}

/// What arrives until the line has been quiet for `quiet`.
fn drain(r: &mut SimRadio, quiet: Duration) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    let mut last = Instant::now();
    while last.elapsed() < quiet {
        let n = r.read(&mut buf, Duration::from_millis(2)).unwrap();
        if n > 0 {
            out.extend_from_slice(&buf[..n]);
            last = Instant::now();
        }
    }
    out
}

/// One debug-link request: its reply payload (status first), or None when nothing answers within 1 s.
fn dl_req(r: &mut SimRadio, seq: u8, cmd: u8, payload: &[u8]) -> Option<Vec<u8>> {
    r.write_all(&encode(cmd, seq, payload).unwrap()).unwrap();
    let mut d = Decoder::new();
    let until = Instant::now() + Duration::from_millis(1000);
    let mut buf = [0u8; 4096];
    while Instant::now() < until {
        let n = r.read(&mut buf, Duration::from_millis(2)).unwrap();
        d.feed(&buf[..n]);
        while let Some(f) = d.next_frame() {
            if let Ok(f) = f
                && f.seq == seq
            {
                return Some(f.payload);
            }
        }
    }
    None
}

fn version(r: &mut SimRadio) -> Option<dm32_proto::version::VersionInfo> {
    let p = dl_req(r, 0x41, CMD_VERSION, &[])?;
    Some(dm32_proto::version::parse(std::str::from_utf8(&p[1..]).unwrap()).unwrap())
}

fn version_git(r: &mut SimRadio) -> Option<String> {
    version(r).map(|v| v.git)
}

/// One stub request, raw: (status, body), or None when no whole reply comes within 1 s.
fn stub_req(r: &mut SimRadio, op: u8, payload: &[u8]) -> Option<(u8, Vec<u8>)> {
    r.write_all(&frame(op, payload)).unwrap();
    let mut got = Vec::new();
    let until = Instant::now() + Duration::from_millis(1000);
    let mut buf = [0u8; 8192];
    while Instant::now() < until {
        let n = r.read(&mut buf, Duration::from_millis(2)).unwrap();
        got.extend_from_slice(&buf[..n]);
        if got.len() >= 6 {
            let len = usize::from(u16::from_be_bytes([got[2], got[3]]));
            if got.len() >= 6 + len {
                return Some((got[1], got[6..6 + len].to_vec()));
            }
        }
    }
    None
}

fn prog_args() -> Vec<u8> {
    let mut p = dm32_flash::stub::SSI_PROG.to_be_bytes().to_vec();
    p.extend_from_slice(&[1, 0]);
    p
}

fn spi(r: &mut SimRadio, tx: &[u8], rx: u16) -> (u8, Vec<u8>) {
    let mut p = prog_args();
    p.extend_from_slice(&(tx.len() as u16).to_be_bytes());
    p.extend_from_slice(&rx.to_be_bytes());
    p.extend_from_slice(tx);
    stub_req(r, 0x05, &p).expect("the stub answers SPI")
}

fn write_frame(addr: u32, data: &[u8]) -> Vec<u8> {
    let mut p = prog_args();
    p.extend_from_slice(&addr.to_be_bytes());
    p.extend_from_slice(data);
    frame(0x0E, &p)
}

/// RadioFoundry hands over to the stub through the debug link; the link is dropped, the stub left running.
fn into_stub(r: &mut SimRadio) {
    let link =
        handoff::enter_with(r, Entry::DebugLink, quick(), &mut QuietPrompt).expect("the hand-off");
    drop(link);
}

/// The stub entered and sent CONFIG for the DM-32, as the host does before any write; the link dropped.
fn into_configured_stub(r: &mut SimRadio) {
    let mut link =
        handoff::enter_with(r, Entry::DebugLink, quick(), &mut QuietPrompt).expect("the hand-off");
    link.config(&BoardProfile::DM32)
        .expect("CONFIG and its echo");
}

fn configured(r: &mut SimRadio, how: Entry) -> StubLink<'_> {
    let mut link = handoff::enter_with(r, how, quick(), &mut QuietPrompt).expect("the hand-off");
    link.config(&BoardProfile::DM32)
        .expect("CONFIG and its echo");
    link
}

fn sector(b: &[u8], at: usize) -> [u8; SECTOR] {
    b[at..at + SECTOR].try_into().unwrap()
}

/// Wait (real time, which the sim's clock follows) until `line` or `ms` pass.
fn wait_line(r: &mut SimRadio, h: &SimHandle, line: Line, ms: u64) -> bool {
    let until = Instant::now() + Duration::from_millis(ms);
    let mut buf = [0u8; 256];
    while Instant::now() < until {
        if h.line() == line {
            return true;
        }
        let _ = r.read(&mut buf, Duration::from_millis(5)).unwrap();
    }
    h.line() == line
}

// ---- the chips as built

#[test]
fn synthetic_program_flash_passes_the_host_checks() {
    let pf = synthetic_program_flash("0a1b2c3d");
    assert_eq!(pf.len(), 0x10_0000);
    // the Dahua flag the boot ROM looks for at flash 0 (hardware-dm32.md 1.2)
    assert_eq!(&pf[..4], &[0x74, 0x68, 0x64, 0x0C]);
    let slot = dm32_flash::slot::parse_slot(&pf[SLOT..]).expect("a slot the host would keep");
    assert_eq!(
        slot.tag, 48,
        "the codec the real radio's VERSION names (dm32-048)"
    );
    assert_eq!(
        synthetic_codec_slot(),
        pf[SLOT..SLOT + synthetic_codec_slot().len()]
    );
    let app = &pf[APP..SLOT];
    assert_eq!(
        dm32_flash::image::git_of_image(app).as_deref(),
        Some("0a1b2c3d")
    );
    dm32_flash::image::board_check(app).unwrap();

    let img = synthetic_app("deadbee1", 0x2_0000, 7);
    assert_eq!(img.len(), 0x2_0000);
    let checked =
        dm32_flash::image::check_image(&img, None).expect("an image the host would write");
    assert_eq!(checked.git.as_deref(), Some("deadbee1"));
    assert_ne!(
        synthetic_app("deadbee1", 0x2_0000, 8),
        img,
        "the seed shapes the bytes"
    );
}

#[test]
fn firmware_dm32_carries_both_chips() {
    let c = SimConfig::firmware_dm32();
    assert!(c.stub_entry);
    assert!(!c.boot_rom);
    assert_eq!(c.stub_span, (0x44000, 0x14000), "platform.h 307-311");
    // the program flash runs the firmware VERSION names
    assert_eq!(c.program_flash, synthetic_program_flash("144fc773"));
    assert!(c.version_text.contains("git=144fc773\n"));
    // the calibration: the page with id 2 in 0x1000-0xC8FFF (c7000.js findCalibration), nothing at the fallback
    let cal: Vec<usize> = (0x1000..0xC9000)
        .step_by(0x1000)
        .filter(|a| c.spi[a + 0xFFF] == 2)
        .collect();
    assert_eq!(cal.len(), 1, "one calibration page");
    assert!(c.spi[cal[0]..cal[0] + 0xFFF].iter().any(|&b| b != 0xFF));
    // no decoded copy at 0x710000 (hardware-dm32.md 1278: its header 00 40 00 47 FF FF FF FF)
    const DECODED: [u8; 8] = [0x00, 0x40, 0x00, 0x47, 0xFF, 0xFF, 0xFF, 0xFF];
    assert_ne!(c.spi[0x71_0000..0x71_0008], DECODED);
    // a radio with only the decoded copy
    let f = SimConfig::firmware_dm32().calibration_fallback_only();
    assert!(
        (0x1000..0xC9000)
            .step_by(0x1000)
            .all(|a| f.spi[a + 0xFFF] != 2)
    );
    assert_eq!(f.spi[0x71_0000..0x71_0008], DECODED);
    assert_eq!(f.spi[0x71_0000 + 0x175..0x71_1000], [0xFF; 0x1000 - 0x175]);
    // the JS fake has neither STUB nor the boot ROM
    assert!(!SimConfig::jsfake_dm32().stub_entry);
}

// ---- the STUB command, as the firmware runs it

/// `tests/host/stubLinkTest.c` `golden`: request frame in, reply frame out, byte for byte (a 40-byte image, byte i =
/// 7i + 1, into a 256-byte span at 0x30000). The last two share one write, as the firmware's parser takes a buffer
/// whole before `stub_entry_service` runs.
#[test]
fn golden_frames_of_stub_link_test() {
    const GOLDEN: [(&str, &str, &str, bool); 11] = [
        (
            "INFO",
            "a55a1a010100007c12",
            "a55a9a011400004337534200000300000100003b0000000000009159",
            false,
        ),
        (
            "ENTER unarmed",
            "a55a1a0205000343375342d83a",
            "a55a9a02010002328b",
            false,
        ),
        (
            "BEGIN bad magic",
            "a55a1a0311000142375342280000003ed348c500000300a8ac",
            "a55a9a0301000723ad",
            false,
        ),
        (
            "BEGIN",
            "a55a1a0411000143375342280000003ed348c500000300958c",
            "a55a9a04050000000000006c6d",
            false,
        ),
        (
            "DATA 0",
            "a55a1a052300020000000001080f161d242b323940474e555c636a71787f868d949ba2a9b0b7bec5cc6cac",
            "a55a9a050500001e0000004293",
            false,
        ),
        (
            "DATA 30",
            "a55a1a060f00021e000000d3dae1e8eff6fd040b12d15a",
            "a55a9a06050000280000004750",
            false,
        ),
        (
            "INFO armed",
            "a55a1a07010000e535",
            "a55a9a071400004337534200000300000100003b000128000000560f",
            false,
        ),
        (
            "ENTER on air",
            "a55a1a0805000343375342a4ab",
            "a55a9a08010003b8f3",
            true,
        ),
        (
            "ENTER bad magic",
            "a55a1a09050003bc375342d4a7",
            "a55a9a0901000788c5",
            false,
        ),
        (
            "ENTER",
            "a55a1a0a050003433753420224",
            "a55a9a0a010000b32e",
            false,
        ),
        ("bad op", "a55a1a0b010009feeb", "a55a9a0b0100024578", false),
    ];
    let unhex = |s: &str| -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    };
    let hex = |b: &[u8]| -> String { b.iter().map(|x| format!("{x:02x}")).collect() };
    let mut c = cfg();
    c.stub_span = (0x30000, 0x100);
    let (mut r, h) = radio(c);
    assert!(!h.codec_parked());
    for (what, req, want, on_air) in &GOLDEN[..9] {
        h.set_on_air(*on_air);
        r.write_all(&unhex(req)).unwrap();
        assert_eq!(
            hex(&drain(&mut r, Duration::from_millis(20))),
            *want,
            "{what}"
        );
        assert!(
            h.codec_parked(),
            "{what}: the first STUB request parks the codec"
        );
        assert_eq!(h.line(), Line::Firmware, "{what}: not entered");
    }
    h.set_on_air(false);
    let both = [unhex(GOLDEN[9].1), unhex(GOLDEN[10].1)].concat();
    r.write_all(&both).unwrap();
    let got = hex(&drain(&mut r, Duration::from_millis(20)));
    assert_eq!(
        got,
        format!("{}{}", GOLDEN[9].2, GOLDEN[10].2),
        "ENTER, bad op"
    );
    // entered: the jump comes STUB_ENTER_DELAY_MS later; 40 bytes of 7i + 1 are no stub, so nothing answers then
    assert!(matches!(h.line(), Line::EnterPending | Line::Dark));
    assert!(wait_line(&mut r, &h, Line::Dark, 3000), "the jump happened");
    assert_eq!(h.settings_flushes(), 1, "settings flushed before the jump");
    assert!(dl_req(&mut r, 0x41, CMD_VERSION, &[]).is_none());
}

fn le(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}

fn status(r: &mut SimRadio, payload: &[u8]) -> u8 {
    dl_req(r, 0x42, 0x1A, payload).expect("STUB answers")[0]
}

/// `stub_load.c` 53-125 and `stub_entry.c` 98-104 with the DM-32's span: lengths, magic, total within the span,
/// entry inside the image, DATA inside the total, ENTER only when every byte came and the CRC-32 matches (a bad CRC is
/// status 2, not `fakec7000.js`'s 4), busy while on air with the image kept.
#[test]
fn enter_checks_as_firmware() {
    let (mut r, h) = radio(cfg());
    let (base, size) = (0x44000u32, 0x14000u32);
    let info = dl_req(&mut r, 0x42, 0x1A, &dl::info()).unwrap();
    assert_eq!(info.len(), 20);
    let offer = handoff::parse_info(&info[1..]).unwrap();
    assert_eq!(
        (offer.load, offer.size, offer.max_chunk, offer.armed),
        (base, size, 59, false)
    );
    // BEGIN: length, magic, total, entry
    assert_eq!(status(&mut r, &[1, 0, 0]), 2, "BEGIN short");
    let mut bad = dl::begin(16, 0, base);
    bad[1] ^= 1;
    assert_eq!(status(&mut r, &bad), 7, "BEGIN bad magic: refused");
    assert_eq!(status(&mut r, &dl::begin(0, 0, base)), 2, "total 0");
    assert_eq!(
        status(&mut r, &dl::begin(size + 1, 0, base)),
        2,
        "total past the span"
    );
    assert_eq!(
        status(&mut r, &dl::begin(16, 0, base - 4)),
        2,
        "entry below the image"
    );
    assert_eq!(
        status(&mut r, &dl::begin(16, 0, base + 16)),
        2,
        "entry past the image"
    );
    // DATA before BEGIN is refused
    assert_eq!(status(&mut r, &dl::data(0, &[1, 2, 3])), 2, "DATA unarmed");
    let img: Vec<u8> = (0..100u32).map(|i| (i * 3 + 5) as u8).collect();
    assert_eq!(
        status(&mut r, &dl::begin(size, 0, base)),
        0,
        "the whole span"
    );
    assert_eq!(status(&mut r, &dl::begin(100, crc32(&img), base)), 0);
    assert!(
        encode(0x1A, 0x42, &dl::data(0, &[0u8; 60])).is_err(),
        "a chunk over 59 does not fit a request (DL_REQ_MAX 64)"
    );
    assert_eq!(status(&mut r, &dl::data(0, &[])), 2, "an empty chunk");
    assert_eq!(
        status(&mut r, &dl::data(90, &img[..11])),
        2,
        "past the total"
    );
    let got = dl_req(&mut r, 0x42, 0x1A, &dl::data(0, &img[..59])).unwrap();
    assert_eq!(got, [vec![0], le(59).to_vec()].concat(), "received so far");
    assert_eq!(
        status(&mut r, &dl::enter()),
        2,
        "ENTER before every byte came"
    );
    // a resend is safe: each DATA names its offset
    assert_eq!(status(&mut r, &dl::data(0, &img[..59])), 0);
    assert_eq!(status(&mut r, &dl::data(59, &img[59..])), 0);
    let mut wrong = dl::enter();
    wrong[2] ^= 1;
    assert_eq!(status(&mut r, &wrong), 7, "ENTER bad magic");
    assert_eq!(status(&mut r, &[3, 0, 0]), 2, "ENTER short");
    // on air: busy before anything else is looked at, and the image stays loaded
    h.set_on_air(true);
    assert_eq!(status(&mut r, &dl::enter()), 3, "busy while transmitting");
    h.set_on_air(false);
    // a bad CRC: the region is zeroed at BEGIN, so a byte never sent fails it (status 2 from the firmware)
    assert_eq!(status(&mut r, &dl::begin(100, crc32(&img) ^ 1, base)), 0);
    assert_eq!(status(&mut r, &dl::data(0, &img[..59])), 0);
    assert_eq!(status(&mut r, &dl::data(59, &img[59..])), 0);
    assert_eq!(status(&mut r, &dl::enter()), 2, "CRC-32 mismatch");
    assert_eq!(status(&mut r, &dl::begin(100, crc32(&img), base)), 0);
    assert_eq!(status(&mut r, &dl::data(0, &img[..59])), 0);
    assert_eq!(status(&mut r, &dl::data(59, &img[59..])), 0);
    let info = dl_req(&mut r, 0x42, 0x1A, &dl::info()).unwrap();
    let offer = handoff::parse_info(&info[1..]).unwrap();
    assert!(offer.armed);
    assert_eq!(offer.received, 100);
    assert_eq!(status(&mut r, &dl::enter()), 0);
    assert_eq!(h.line(), Line::EnterPending);
    assert_eq!(h.settings_flushes(), 0, "not before the 100 ms");
    // 100 bytes of a pattern are not a stub: after the jump nothing answers
    assert!(wait_line(&mut r, &h, Line::Dark, 3000));
    assert_eq!(h.settings_flushes(), 1);
}

/// `stub_entry.c` 142-146: ENTER accepted, then PTT goes down before the 100 ms are up: the jump is dropped and
/// RadioFoundry keeps answering; the host says so.
#[test]
fn ptt_down_in_the_enter_delay_drops_the_jump() {
    let mut c = cfg();
    c.faults.ptt_after_enter = true;
    let (mut r, h) = radio(c);
    let e = handoff::enter_with(&mut r, Entry::DebugLink, quick(), &mut QuietPrompt)
        .err()
        .expect("refused");
    assert!(matches!(e.refusal, Refusal::PttDown), "{e}");
    assert!(e.codec_parked);
    assert_eq!(h.line(), Line::Firmware);
    assert_eq!(
        h.settings_flushes(),
        0,
        "no flush: the jump was dropped first"
    );
    assert_eq!(version_git(&mut r).as_deref(), Some("144fc773"));
}

/// Built without `CONFIG_STUB_ENTRY`: every STUB request answers unavailable (`stub_entry.h` 42-48) and the codec is
/// never parked.
#[test]
fn stub_less_firmware_answers_unavailable() {
    let mut c = cfg();
    c.stub_entry = false;
    let (mut r, h) = radio(c);
    assert_eq!(status(&mut r, &dl::info()), 4);
    assert_eq!(status(&mut r, &dl::enter()), 4);
    assert!(!h.codec_parked());
    let e = handoff::enter_with(&mut r, Entry::DebugLink, quick(), &mut QuietPrompt)
        .err()
        .expect("refused");
    assert!(matches!(e.refusal, Refusal::StubLess { .. }), "{e}");
}

// ---- the stub over both chips

/// The real `handoff::enter` and `StubLink` against the sim: the debug link hand-off, CONFIG and its HELLO echo, the
/// JEDEC IDs of both chips (GD25Q80 / GD25Q128, hardware-dm32.md 95, 1251-1253), reads of both that match the chips.
#[test]
fn host_enters_from_debug_link_and_reads_both_chips() {
    let (mut r, h) = radio(cfg());
    let prog = h.program_flash();
    let data = h.flash();
    let mut link = handoff::enter_with(&mut r, Entry::DebugLink, quick(), &mut QuietPrompt)
        .expect("the hand-off");
    let v6 = link.last_hello().v6.expect("the universal stub");
    assert_eq!(link.last_hello().version, 7);
    assert_eq!(
        (v6.load, v6.run, v6.board, v6.flags),
        (0x44000, 0x30000, 0, 0)
    );
    assert_eq!(v6.image as usize, handoff::stub_image().len());
    assert_eq!(
        v6.stack_used, 168,
        "the measured stack use (hardware-dm32.md 17.2)"
    );
    assert_eq!(link.origin().version.as_ref().unwrap().git, "144fc773");
    // nothing read before CONFIG
    assert!(matches!(
        link.sums(Mem::Prog, 0, 1),
        Err(StubError::NotConfigured)
    ));
    link.config(&BoardProfile::DM32)
        .expect("CONFIG and its echo");
    let j = link.jedec().unwrap().clone();
    assert_eq!((j.prog.as_str(), j.data.as_str()), ("c84014", "c84018"));
    let got = link.read(Mem::Prog, 0, 32).unwrap();
    assert_eq!(got.concat(), prog[..32 * SECTOR]);
    let slot = link.read(Mem::Prog, SLOT as u32, 24).unwrap();
    assert_eq!(slot.concat(), prog[SLOT..]);
    let low = link.read(Mem::Data, 0x1000, 16).unwrap().concat();
    assert_eq!(low, data[0x1000..0x11000]);
    assert_eq!(h.line(), Line::Stub);
    assert_eq!(h.settings_flushes(), 1);
    drop(link);
    // the stub frames as the stub took them: HELLO first, CONFIG with the board's 16 bytes
    let ops: Vec<u8> = h.stub_frames().iter().map(|f| f.op).collect();
    assert_eq!(ops[0], 0x01);
    let config = h.stub_frames().into_iter().find(|f| f.op == 0x0D).unwrap();
    assert_eq!(
        (config.payload.len(), config.payload[12], config.status),
        (16, 1, Some(0x05))
    );
}

/// Erase sets a sector to 0xFF, a page program only clears bits, and both need write enable (the SPI path, op 0x05,
/// as `fakec7000.js` 688-699; GD25Q80: a page program wraps inside its 256-byte page).
#[test]
fn erase_and_program_semantics() {
    let (mut r, h) = radio(cfg());
    into_configured_stub(&mut r);
    let a = 0x20000u32;
    let at = |a: u32| [(a >> 16) as u8, (a >> 8) as u8, a as u8];
    // no write enable: nothing happens
    spi(&mut r, &[&[0x20][..], &at(a)].concat(), 0);
    assert_ne!(
        h.program_flash()[a as usize..a as usize + SECTOR],
        [0xFF; SECTOR]
    );
    assert_eq!(spi(&mut r, &[0x06], 0).0, 0x05);
    assert_eq!(spi(&mut r, &[0x05], 1).1, [2], "WEL set");
    spi(&mut r, &[&[0x20][..], &at(a)].concat(), 0);
    assert_eq!(spi(&mut r, &[0x05], 1).1, [0], "WEL cleared by the erase");
    assert_eq!(
        h.program_flash()[a as usize..a as usize + SECTOR],
        [0xFF; SECTOR]
    );
    for v in [0xF0u8, 0x3C] {
        spi(&mut r, &[0x06], 0);
        spi(&mut r, &[&[0x02][..], &at(a), &[v, v]].concat(), 0);
    }
    assert_eq!(
        &h.program_flash()[a as usize..a as usize + 3],
        &[0x30, 0x30, 0xFF],
        "bits only clear"
    );
    // a program past the page's end wraps to its start
    spi(&mut r, &[0x06], 0);
    spi(
        &mut r,
        &[&[0x02][..], &at(a + 0xFF), &[0x11, 0x22]].concat(),
        0,
    );
    let p = h.program_flash();
    assert_eq!((p[a as usize + 0xFF], p[a as usize]), (0x11, 0x30 & 0x22));
    assert_eq!(p[a as usize + 0x100], 0xFF);
    // a read (03) gives the chip's bytes
    assert_eq!(
        spi(&mut r, &[&[0x03][..], &at(a)].concat(), 2).1,
        p[a as usize..a as usize + 2]
    );
    // WRITE (0x0E): erase then program, so the sector reads back as sent, its CRC-32 the reply
    let data: Vec<u8> = (0..SECTOR).map(|i| (i % 251) as u8).collect();
    r.write_all(&write_frame(a, &data)).unwrap();
    let rep = drain(&mut r, Duration::from_millis(20));
    assert_eq!(&rep[..6], &[0x02, 0x05, 0, 4, sum8(&rep[6..]), 0x03]);
    assert_eq!(rep[6..], crc32(&data).to_be_bytes());
    assert_eq!(h.program_flash()[a as usize..a as usize + SECTOR], data[..]);
    // a WRITE with no data erases
    r.write_all(&write_frame(a, &[])).unwrap();
    drain(&mut r, Duration::from_millis(20));
    assert_eq!(
        h.program_flash()[a as usize..a as usize + SECTOR],
        [0xFF; SECTOR]
    );
    // the stub's checks: whole sectors, 0 or 4096 bytes, known flags
    assert_eq!(
        stub_req(
            &mut r,
            0x0E,
            &[&prog_args()[..], &(a + 1).to_be_bytes()].concat()
        )
        .unwrap()
        .0,
        0x0B
    );
    assert_eq!(
        stub_req(
            &mut r,
            0x0E,
            &[&prog_args()[..], &a.to_be_bytes(), &[0; 5]].concat()
        )
        .unwrap()
        .0,
        0x0B
    );
    let mut nosel = prog_args();
    nosel[4] = 0;
    assert_eq!(
        stub_req(&mut r, 0x0E, &[&nosel[..], &a.to_be_bytes()].concat())
            .unwrap()
            .0,
        0x0F
    );
    assert_eq!(h.writes_below_app(), 0);
}

/// A write below 0x0300C000 panics the sim (`fakec7000.js` 642, 692): through WRITE, and through SPI erase or program
/// with write enable set.
#[test]
fn bootloader_write_traps() {
    let (mut r, h) = radio(cfg());
    into_stub(&mut r);
    let before = h.program_flash();
    let trapped = catch_unwind(AssertUnwindSafe(|| {
        r.write_all(&write_frame(0xB000, &[0x55; SECTOR]))
    }));
    assert!(trapped.is_err(), "WRITE at 0xB000 must panic");
    assert_eq!(h.writes_below_app(), 1);
    let mut r2 = SimRadio::new(cfg());
    let h2 = r2.handle();
    into_stub(&mut r2);
    spi(&mut r2, &[0x06], 0);
    let erase = {
        let mut p = prog_args();
        p.extend_from_slice(&4u16.to_be_bytes());
        p.extend_from_slice(&0u16.to_be_bytes());
        p.extend_from_slice(&[0x20, 0x00, 0x80, 0x00]);
        frame(0x05, &p)
    };
    assert!(catch_unwind(AssertUnwindSafe(|| r2.write_all(&erase))).is_err());
    assert_eq!(h2.writes_below_app(), 1);
    // the bootloader as it was: the trap fires before anything changes
    assert_eq!(h.program_flash()[..APP], before[..APP]);
    assert_eq!(h2.program_flash()[..APP], before[..APP]);
}

fn new_prog(git: &str, sectors: usize) -> Vec<u8> {
    let mut p = synthetic_program_flash("144fc773");
    let app = synthetic_app(git, sectors * SECTOR, 11);
    p[APP..APP + app.len()].copy_from_slice(&app);
    p
}

fn write_sectors(
    link: &mut StubLink<'_>,
    want: &[u8],
    from: usize,
    n: usize,
) -> Result<(), StubError> {
    let mut w = StubWriter::new(link, FlashPermit::for_test())?;
    for k in from..from + n {
        let a = APP + k * SECTOR;
        let crc = w.write_sector(a as u32, &sector(want, a))?;
        assert_eq!(crc, crc32(&want[a..a + SECTOR]), "sector 0x{a:x} read back");
    }
    Ok(())
}

/// WRITE through the real `StubWriter`, the stub's restart (`stub.js` `resetChip`), then the boot ROM's window, the
/// firmware from the new program flash, and VERSION's `git=` read from the image just written.
#[test]
fn write_then_restart_reports_the_new_git() {
    let (mut r, h) = radio(cfg());
    let want = new_prog("deadbee1", 4);
    let mut link = configured(&mut r, Entry::DebugLink);
    write_sectors(&mut link, &want, 0, 4).unwrap();
    assert_eq!(h.program_flash(), want);
    link.restart().unwrap();
    // the restart sequence's POKEs, in order (stub.js 908-916), the last unanswered
    let pokes: Vec<_> = h
        .stub_frames()
        .into_iter()
        .filter(|f| f.op == 0x03)
        .collect();
    let addrs: Vec<u32> = pokes
        .iter()
        .map(|f| u32::from_be_bytes(f.payload[..4].try_into().unwrap()))
        .collect();
    assert_eq!(
        addrs,
        [
            0x1800_7EF4,
            0x1401_0000,
            0x1401_0010,
            0x1401_0000,
            0x1100_005C,
            0x1100_0030,
            0x1100_0000
        ]
    );
    assert_eq!(pokes.last().unwrap().status, None);
    assert!(wait_line(&mut r, &h, Line::Firmware, 3000));
    let v = version(&mut r).unwrap();
    assert_eq!(v.git, "deadbee1");
    // vocoder.c 237-266 profile(): the board id and the slot's stock tag in three digits
    assert_eq!(v.codec.as_deref(), Some("dm32-048"));
    assert!(!h.codec_parked(), "a restart brings the codec back");
    assert_eq!(h.writes_below_app(), 0);
}

/// The boot ROM after a power cycle: the greeting, the answer within the window, the stub loaded at 0x10000 in
/// 256-byte blocks, then the same stub protocol (`hardware-dm32.md` 13.3).
#[test]
fn boot_rom_entry_after_power_cycle() {
    let (mut r, h) = radio(cfg());
    h.power_cycle();
    assert_eq!(h.line(), Line::Rom);
    let mut link = configured(&mut r, Entry::BootRom);
    let v6 = link.last_hello().v6.unwrap();
    assert_eq!((v6.load, v6.run, v6.board), (0x10000, 0x30000, 1));
    assert_eq!(
        link.read(Mem::Prog, 0, 4).unwrap().concat(),
        h.program_flash()[..4 * SECTOR]
    );
    drop(link);
    assert_eq!(h.line(), Line::Stub);
    // the radio started with the cable in (SimConfig::boot_rom) is the same
    let mut c = cfg();
    c.boot_rom = true;
    let (mut r, h) = radio(c);
    assert_eq!(h.line(), Line::Rom);
    handoff::enter_with(&mut r, Entry::BootRom, quick(), &mut QuietPrompt)
        .expect("the boot ROM load");
    // no answer: the ROM signs off and starts the firmware
    h.power_cycle();
    let signed = drain(&mut r, Duration::from_millis(150));
    assert!(
        signed.windows(4).any(|w| w == [0x02, 0x24, 0x00, 0x03]),
        "the greeting"
    );
    assert!(
        signed.windows(4).any(|w| w == [0x00, 0x10, 0x00, 0x03]),
        "the sign-off"
    );
    assert!(wait_line(&mut r, &h, Line::Firmware, 3000));
    assert_eq!(version_git(&mut r).as_deref(), Some("144fc773"));
}

// ---- the faults

/// The whole reply to one raw stub request, as it arrives.
fn stub_raw(r: &mut SimRadio, op: u8, payload: &[u8]) -> Vec<u8> {
    r.write_all(&frame(op, payload)).unwrap();
    drain(r, Duration::from_millis(20))
}

fn set(h: &SimHandle, f: impl FnOnce(&mut dm32_sim::Faults)) {
    let mut faults = h.faults();
    f(&mut faults);
    h.set_faults(faults);
}

#[test]
fn flip_damages_a_reply_and_the_host_reads_on() {
    let (mut r, h) = radio(cfg());
    into_stub(&mut r);
    let clean = stub_raw(&mut r, 0x01, &[]);
    assert_eq!(sum8(&clean[6..]), clean[4]);
    set(&h, |f| f.flip = vec![h.stub_replies()]);
    let hit = stub_raw(&mut r, 0x01, &[]);
    assert_eq!(hit.len(), clean.len());
    assert_ne!(sum8(&hit[6..]), hit[4], "the body arrives damaged");
    let mid = 6 + (hit.len() - 6) / 2;
    assert_eq!(
        hit[mid],
        clean[mid] ^ 0x10,
        "fakec7000.js reply: the middle byte"
    );
    assert_eq!(stub_raw(&mut r, 0x01, &[]), clean, "once");
    // the host asks again and reads on: a damaged READ frame resumes where it stopped
    let mut link =
        handoff::enter_with(&mut r, Entry::AlreadyRunning, quick(), &mut QuietPrompt).unwrap();
    link.config(&BoardProfile::DM32).unwrap();
    set(&h, |f| f.flip = vec![h.stub_replies() + 1]);
    let got = link.read(Mem::Prog, APP as u32, 4).unwrap().concat();
    assert_eq!(got, h.program_flash()[APP..APP + 4 * SECTOR]);
    assert!(link.retried() > 0);
}

/// `fakec7000.js` `misplace`: a sector's SUMS entry or READ record carries the next sector, once.
#[test]
fn misplace_answers_the_next_sector_once() {
    let (mut r, h) = radio(cfg());
    into_stub(&mut r);
    let prog = h.program_flash();
    set(&h, |f| f.misplace = vec![APP as u32]);
    let mut p = prog_args();
    p.extend_from_slice(&(APP as u32).to_be_bytes());
    p.extend_from_slice(&2u16.to_be_bytes());
    let (st, body) = stub_req(&mut r, 0x07, &p).unwrap();
    assert_eq!(st, 0x05);
    let crc = |a: usize| crc32(&prog[a..a + SECTOR]).to_be_bytes();
    assert_eq!(&body[..4], &crc(APP + SECTOR), "the next sector's");
    assert_eq!(&body[5..9], &crc(APP + SECTOR));
    let (_, body) = stub_req(&mut r, 0x07, &p).unwrap();
    assert_eq!(&body[..4], &crc(APP), "once");
    // a READ record too, which the host catches by SUMS and reads again
    let mut link =
        handoff::enter_with(&mut r, Entry::AlreadyRunning, quick(), &mut QuietPrompt).unwrap();
    link.config(&BoardProfile::DM32).unwrap();
    set(&h, |f| f.misplace = vec![APP as u32 + SECTOR as u32]);
    let got = link.read(Mem::Prog, APP as u32, 3).unwrap().concat();
    assert_eq!(got, prog[APP..APP + 3 * SECTOR]);
    assert!(link.retried() > 0);
}

/// `fakec7000.js` `badWrite`: WRITEs after `after` good ones leave a bit wrong (byte 100, `^ 0x10`) and say so in the
/// read-back CRC.
#[test]
fn bad_write_leaves_a_bit_and_its_crc_says_so() {
    let (mut r, h) = radio(cfg());
    let want = new_prog("deadbee1", 3);
    let mut link = configured(&mut r, Entry::DebugLink);
    let mut w = StubWriter::new(&mut link, FlashPermit::for_test()).unwrap();
    // a WRITE before arming does not count: the fault counts WRITE requests from when it is armed
    w.write_sector(0x80000, &[0xFF; SECTOR]).unwrap();
    h.arm_bad_writes(BadWrite { after: 1, count: 1 });
    let crcs: Vec<u32> = (0..3)
        .map(|k| {
            let a = APP + k * SECTOR;
            w.write_sector(a as u32, &sector(&want, a)).unwrap()
        })
        .collect();
    let a1 = APP + SECTOR;
    assert_eq!(crcs[0], crc32(&want[APP..APP + SECTOR]));
    let mut bad = want[a1..a1 + SECTOR].to_vec();
    bad[100] ^= 0x10;
    assert_eq!(
        crcs[1],
        crc32(&bad),
        "the read-back CRC is of what the flash holds"
    );
    assert_eq!(h.program_flash()[a1..a1 + SECTOR], bad[..]);
    assert_eq!(
        crcs[2],
        crc32(&want[a1 + SECTOR..a1 + 2 * SECTOR]),
        "count 1: only one"
    );
    // written again, it takes
    assert_eq!(
        w.write_sector(a1 as u32, &sector(&want, a1)).unwrap(),
        crc32(&want[a1..a1 + SECTOR])
    );
}

/// `fakec7000.js` `writeStatus`: every WRITE answers that status instead, nothing written; the host names it.
#[test]
fn write_status_refuses_and_writes_nothing() {
    for (st, want_enable) in [(0x0F, true), (0x0C, false)] {
        let mut c = cfg();
        c.faults.write_status = Some(st);
        let (mut r, h) = radio(c);
        let before = h.program_flash();
        let want = new_prog("deadbee1", 1);
        let mut link = configured(&mut r, Entry::DebugLink);
        let mut w = StubWriter::new(&mut link, FlashPermit::for_test()).unwrap();
        let e = w.write_sector(APP as u32, &sector(&want, APP)).unwrap_err();
        if want_enable {
            assert!(matches!(e, StubError::WriteEnable { .. }), "{e}");
        } else {
            assert!(matches!(e, StubError::WriteTimeout { .. }), "{e}");
        }
        assert_eq!(h.program_flash(), before);
    }
}

/// `fakec7000.js` `silentAfterReset`: after the stub's soft reset RadioFoundry runs, its host link silent until a
/// power cycle.
#[test]
fn silent_after_reset_until_a_power_cycle() {
    let mut c = cfg();
    c.faults.silent_after_reset = true;
    let (mut r, h) = radio(c);
    configured(&mut r, Entry::DebugLink).restart().unwrap();
    assert!(wait_line(&mut r, &h, Line::SilentFirmware, 3000));
    assert_eq!(version_git(&mut r), None, "no answer after the soft reset");
    h.power_cycle();
    assert!(wait_line(&mut r, &h, Line::Firmware, 3000));
    assert_eq!(
        version_git(&mut r).as_deref(),
        Some("144fc773"),
        "answers after the power cycle"
    );
}

/// `fakec7000.js` `slowCable`: the answer to the greeting reaches the ROM after its 48 ms window
/// (hardware-dm32.md 13.3): it signs off and starts the firmware; the host says the cable is too slow.
#[test]
fn slow_cable_misses_the_rom_window() {
    let mut c = cfg();
    c.faults.slow_cable = 100;
    let (mut r, h) = radio(c);
    h.power_cycle();
    let e = handoff::enter_with(&mut r, Entry::BootRom, quick(), &mut QuietPrompt)
        .err()
        .expect("too slow");
    assert!(matches!(e.refusal, Refusal::BootRom { .. }), "{e}");
    assert!(e.to_string().contains("too slowly"), "{e}");
    assert!(wait_line(&mut r, &h, Line::Firmware, 3000));
    // a cable inside the window loads
    set(&h, |f| f.slow_cable = 20);
    h.power_cycle();
    handoff::enter_with(&mut r, Entry::BootRom, quick(), &mut QuietPrompt).expect("in time");
}

/// `fakec7000.js` `deafCable`: nothing written reaches the radio, which is still heard.
#[test]
fn deaf_cable_reaches_nothing() {
    let mut c = cfg();
    c.faults.deaf_cable = true;
    let (mut r, h) = radio(c);
    let e = handoff::enter_with(&mut r, Entry::DebugLink, quick(), &mut QuietPrompt)
        .err()
        .unwrap();
    assert!(matches!(e.refusal, Refusal::NoAnswer { .. }), "{e}");
    assert!(!h.codec_parked());
    h.power_cycle();
    let e = handoff::enter_with(&mut r, Entry::BootRom, quick(), &mut QuietPrompt)
        .err()
        .unwrap();
    assert!(
        matches!(e.refusal, Refusal::BootRom { .. }),
        "the greeting was heard: {e}"
    );
}

/// `fakec7000.js` `romEcho` (the host drops the echo) and `romNak` (the load is refused).
#[test]
fn rom_echo_and_rom_nak() {
    let mut c = cfg();
    c.faults.rom_echo = true;
    let (mut r, h) = radio(c);
    h.power_cycle();
    handoff::enter_with(&mut r, Entry::BootRom, quick(), &mut QuietPrompt)
        .expect("an echoing cable loads");
    let mut c = cfg();
    c.faults.rom_nak = true;
    let (mut r, h) = radio(c);
    h.power_cycle();
    let e = handoff::enter_with(&mut r, Entry::BootRom, quick(), &mut QuietPrompt)
        .err()
        .unwrap();
    assert!(e.to_string().contains("not acknowledged"), "{e}");
}

/// A power cut during the third WRITE: the two before stay written, the third is left erased and half programmed
/// (the chip erases, then programs; the cut comes halfway through the program), the rest as they were. The radio is
/// silent until a power cycle; then, with a half-written application, no firmware starts (the bootloader has no check
/// to refuse it, so it is modelled as nothing answering) while the boot ROM still loads the stub, and a rewrite and
/// restart bring the firmware back.
#[test]
fn power_cut_leaves_the_sectors_written_so_far() {
    let (mut r, h) = radio(cfg());
    let old = h.program_flash();
    let want = new_prog("deadbee1", 4);
    let mut link = configured(&mut r, Entry::DebugLink);
    // armed relative to now, counting WRITE requests: two go through, the third is cut
    h.arm_power_cut_after_writes(2);
    let e = write_sectors(&mut link, &want, 0, 4).unwrap_err();
    assert!(matches!(e, StubError::NoCleanReply { .. }), "{e}");
    drop(link);
    assert_eq!(h.line(), Line::Off);
    let now = h.program_flash();
    let s = |k: usize| APP + k * SECTOR;
    assert_eq!(now[s(0)..s(2)], want[s(0)..s(2)], "written before the cut");
    assert_eq!(
        now[s(2)..s(2) + SECTOR / 2],
        want[s(2)..s(2) + SECTOR / 2],
        "programmed up to the cut"
    );
    assert!(
        now[s(2) + SECTOR / 2..s(3)].iter().all(|&b| b == 0xFF),
        "erased past it"
    );
    assert_eq!(now[s(3)..], old[s(3)..], "not reached");
    assert_eq!(now[..APP], old[..APP], "the bootloader untouched");
    assert!(
        stub_req(&mut r, 0x01, &[]).is_none(),
        "silent until a power cycle"
    );
    assert!(dl_req(&mut r, 0x41, CMD_VERSION, &[]).is_none());
    // power on: the ROM's window passes, the bootloader starts a half-written application, nothing answers
    h.power_cycle();
    assert!(wait_line(&mut r, &h, Line::Dark, 3000));
    assert!(dl_req(&mut r, 0x41, CMD_VERSION, &[]).is_none());
    // recovery: the boot ROM, the rest of the image, the restart
    assert!(!h.power_cut_armed(), "a cut fires once");
    h.power_cycle();
    let mut link = configured(&mut r, Entry::BootRom);
    write_sectors(&mut link, &want, 2, 2).unwrap();
    link.restart().unwrap();
    assert_eq!(h.program_flash(), want);
    assert!(wait_line(&mut r, &h, Line::Firmware, 3000));
    assert_eq!(version_git(&mut r).as_deref(), Some("deadbee1"));
}

/// Wire time at 115200 baud (10 bits a byte) and the flash's own time (GD25Q80 typical: 4 KB erase 50 ms, page
/// program 0.7 ms, 16 pages a sector) move the virtual clock; nothing is slept. Timer 2 counts down at 84 MHz after a
/// debug-link entry, 24 MHz after the boot ROM's (hardware-dm32.md 17.2).
#[test]
fn wire_and_flash_time_on_the_virtual_clock() {
    let (mut r, h) = radio(cfg());
    into_configured_stub(&mut r);
    let m0 = h.radio_ms();
    r.write_all(&write_frame(APP as u32, &[0x5A; SECTOR]))
        .unwrap();
    drain(&mut r, Duration::from_millis(5));
    let wire_us = (6 + 10 + SECTOR + 6 + 4) as u64 * 10 * 1_000_000 / 115_200;
    let want = (wire_us + 50_000 + 16 * 700) / 1000;
    let got = u64::from(h.radio_ms() - m0);
    assert!(
        got.abs_diff(want) <= 1,
        "WRITE: {got} ms modelled, want {want}"
    );
    // not slept: ten WRITEs model 4.2 s of the radio's time and take far less real time, even under load
    let t0 = Instant::now();
    for k in 0..10u32 {
        r.write_all(&write_frame(
            APP as u32 + k * SECTOR as u32,
            &[0x5A; SECTOR],
        ))
        .unwrap();
        let mut buf = [0u8; 64];
        let mut got = 0;
        while got < 10 {
            got += r.read(&mut buf, Duration::from_millis(2)).unwrap();
        }
    }
    assert!(
        t0.elapsed() < Duration::from_millis(2000),
        "not slept: {:?}",
        t0.elapsed()
    );
    let peek = |r: &mut SimRadio| {
        let mut p = 0x1400_0018u32.to_be_bytes().to_vec();
        p.extend_from_slice(&4u16.to_be_bytes());
        u32::from_le_bytes(stub_req(r, 0x02, &p).unwrap().1.try_into().unwrap())
    };
    let t0 = Instant::now();
    let v0 = peek(&mut r);
    h.advance(100);
    let v1 = peek(&mut r);
    let real = t0.elapsed().as_secs_f64();
    let ticks = f64::from(v0.wrapping_sub(v1));
    // the 100 ms advanced, plus at most the real time the two PEEKs took and their wire time (2 ms): 84 MHz, bounds
    // that hold however the test thread is scheduled
    let (lo, hi) = (0.100 * 84e6, (0.100 + real + 0.002) * 84e6);
    assert!(
        ticks >= lo && ticks <= hi,
        "84 MHz: {ticks} ticks, want {lo}..={hi}"
    );
}

// ---- fix round 1

/// The boot ROM's window runs from when the greeting reaches the host (the read that returns it), so a reader the
/// scheduler ran late still gets its 48 ms; the greeting and the sign-off never come in one read.
#[test]
fn rom_window_counts_from_the_greetings_delivery() {
    let (mut r, h) = radio(cfg());
    h.power_cycle();
    // nobody reads for 200 ms: the greeting is due at 30 ms; timed from then, its window would have closed at 78 ms
    std::thread::sleep(Duration::from_millis(200));
    let mut buf = [0u8; 64];
    let n = r.read(&mut buf, Duration::from_millis(5)).unwrap();
    let got = &buf[..n];
    assert!(
        got.windows(4).any(|w| w == [0x02, 0x24, 0x00, 0x03]),
        "the greeting: {got:02x?}"
    );
    assert!(
        !got.windows(4).any(|w| w == [0x00, 0x10, 0x00, 0x03]),
        "no sign-off with it: {got:02x?}"
    );
    r.write_all(&[0x02, 0x14, 0x00, 0x03]).unwrap();
    assert_eq!(h.line(), Line::RomLoad, "answered inside the window");
}

/// A power cut in the codec slot leaves the application whole: RadioFoundry starts, its codec check fails
/// (`codec_slot.h` 72-115 `codec_slot_check`, `vocoder.c` 78-110), so VERSION says `codec=absent` (`hal_vocoder.h`
/// 62-75), and the STUB command still reaches the stub for a recovery over the debug link.
#[test]
fn power_cut_in_the_codec_slot_keeps_the_firmware() {
    let (mut r, h) = radio(cfg());
    let slot_sector = sector(&h.program_flash(), SLOT);
    let mut link = configured(&mut r, Entry::DebugLink);
    h.arm_power_cut_after_writes(0);
    let mut w = StubWriter::new(&mut link, FlashPermit::for_test()).unwrap();
    let mut changed = slot_sector;
    changed[0x200] ^= 0xFF;
    assert!(w.write_sector(SLOT as u32, &changed).is_err());
    drop(link);
    assert_eq!(h.line(), Line::Off);
    h.power_cycle();
    assert!(
        wait_line(&mut r, &h, Line::Firmware, 3000),
        "the application is whole: {:?}",
        h.line()
    );
    let v = version(&mut r).unwrap();
    assert_eq!(v.git, "144fc773");
    assert_eq!(v.codec.as_deref(), Some("absent"));
    assert_eq!(
        dl_req(&mut r, 0x42, 0x1A, &dl::info()).unwrap()[0],
        0,
        "STUB answers"
    );
    // and the hand-off works: the slot goes back through the debug link
    let mut link = configured(&mut r, Entry::DebugLink);
    let mut w = StubWriter::new(&mut link, FlashPermit::for_test()).unwrap();
    assert_eq!(
        w.write_sector(SLOT as u32, &slot_sector).unwrap(),
        crc32(&slot_sector)
    );
}

fn spi_frame(sel: &[u8], tx: &[u8]) -> Vec<u8> {
    let mut p = sel.to_vec();
    p.extend_from_slice(&(tx.len() as u16).to_be_bytes());
    p.extend_from_slice(&0u16.to_be_bytes());
    p.extend_from_slice(tx);
    frame(0x05, &p)
}

fn erase_cmd(cmd: u8, a: u32) -> Vec<u8> {
    if cmd == 0x60 || cmd == 0xC7 {
        vec![cmd]
    } else {
        vec![cmd, (a >> 16) as u8, (a >> 8) as u8, a as u8]
    }
}

/// Block and chip erases (SPI 0x52 32 KB, 0xD8 64 KB, 0x60 / 0xC7 the chip) with write enable go through the same
/// trap: one that covers the bootloader panics the sim; elsewhere they erase their block, aligned down.
#[test]
fn block_and_chip_erases_trap_on_the_bootloader() {
    for (cmd, a) in [
        (0x52u8, 0x8000u32),
        (0xD8, 0x0),
        (0xD8, 0xFFFF),
        (0x60, 0),
        (0xC7, 0),
    ] {
        let (mut r, h) = radio(cfg());
        into_stub(&mut r);
        let before = h.program_flash();
        spi(&mut r, &[0x06], 0);
        let f = spi_frame(&prog_args(), &erase_cmd(cmd, a));
        let trapped = catch_unwind(AssertUnwindSafe(|| r.write_all(&f)));
        assert!(trapped.is_err(), "SPI 0x{cmd:02x} at 0x{a:x} must panic");
        assert_eq!(h.writes_below_app(), 1, "0x{cmd:02x}");
        assert_eq!(h.program_flash(), before, "0x{cmd:02x}: nothing erased");
    }
    for (cmd, a, len) in [
        (0x52u8, 0x2_1234u32, 0x8000usize),
        (0xD8, 0x3_0000, 0x1_0000),
    ] {
        let (mut r, h) = radio(cfg());
        into_stub(&mut r);
        let before = h.program_flash();
        spi(&mut r, &[0x06], 0);
        spi(&mut r, &erase_cmd(cmd, a), 0);
        let start = a as usize & !(len - 1);
        let now = h.program_flash();
        assert!(
            now[start..start + len].iter().all(|&b| b == 0xFF),
            "0x{cmd:02x}"
        );
        assert_eq!(now[..start], before[..start]);
        assert_eq!(now[start + len..], before[start + len..]);
        assert_eq!(h.writes_below_app(), 0);
    }
    // the data flash has no bootloader: its chip erase is taken, and counted
    let (mut r, h) = radio(cfg());
    into_stub(&mut r);
    let mut dsel = dm32_flash::stub::SSI_DATA.to_be_bytes().to_vec();
    dsel.extend_from_slice(&[3, 18]);
    for tx in [&[0x06u8][..], &[0xC7]] {
        r.write_all(&spi_frame(&dsel, tx)).unwrap();
        drain(&mut r, Duration::from_millis(20));
    }
    assert!(h.flash().iter().all(|&b| b == 0xFF));
    assert_eq!(h.data_flash_writes(), 1);
}

/// `SimConfig::strict` (on by default; stricter than `fakec7000.js`, which cannot confirm the real stub's limits):
/// SUMS and READ over 16 sectors answer TOOLONG, WRITE before CONFIG is refused and writes nothing.
#[test]
fn strict_stub_limits() {
    let (mut r, h) = radio(cfg());
    into_stub(&mut r);
    let before = h.program_flash();
    let mut p = prog_args();
    p.extend_from_slice(&(APP as u32).to_be_bytes());
    p.extend_from_slice(&17u16.to_be_bytes());
    assert_eq!(stub_req(&mut r, 0x07, &p).unwrap().0, 0x0E, "SUMS of 17");
    let mut p = prog_args();
    p.extend_from_slice(&(APP as u32).to_be_bytes());
    p.extend_from_slice(&[17, 0]);
    assert_eq!(stub_req(&mut r, 0x09, &p).unwrap().0, 0x0E, "READ of 17");
    r.write_all(&write_frame(APP as u32, &[0x11; SECTOR]))
        .unwrap();
    assert_eq!(
        drain(&mut r, Duration::from_millis(20))[1],
        0x0B,
        "WRITE before CONFIG refused"
    );
    assert_eq!(h.program_flash(), before);
    // not strict: as the web flasher's fake
    let mut c = cfg();
    c.strict = false;
    let (mut r, h) = radio(c);
    into_stub(&mut r);
    r.write_all(&write_frame(APP as u32, &[0x11; SECTOR]))
        .unwrap();
    assert_eq!(drain(&mut r, Duration::from_millis(20))[1], 0x05);
    assert_eq!(h.program_flash()[APP..APP + SECTOR], [0x11; SECTOR]);
    // a data-flash WRITE is counted (one erase, sixteen pages: one write op)
    let mut p = dm32_flash::stub::SSI_DATA.to_be_bytes().to_vec();
    p.extend_from_slice(&[3, 18]);
    p.extend_from_slice(&0x80_0000u32.to_be_bytes());
    assert_eq!(stub_req(&mut r, 0x0E, &p).unwrap().0, 0x05);
    assert_eq!(h.data_flash_writes(), 1);
}

/// `fakec7000.js` `stubWrite: false` (protocol 6: no WRITE) and a stub that does not take CONFIG: the host refuses
/// both before writing.
#[test]
fn old_stub_and_wrong_config_echo() {
    let mut c = cfg();
    c.faults.stub_protocol = Some(6);
    c.strict = false;
    let (mut r, h) = radio(c);
    let before = h.program_flash();
    let mut link =
        handoff::enter_with(&mut r, Entry::DebugLink, quick(), &mut QuietPrompt).unwrap();
    assert_eq!(link.last_hello().version, 6);
    let e = link.config(&BoardProfile::DM32).unwrap_err();
    assert!(matches!(e, StubError::OldStub { version: 6 }), "{e}");
    drop(link);
    r.write_all(&write_frame(APP as u32, &[0x11; SECTOR]))
        .unwrap();
    assert_eq!(
        drain(&mut r, Duration::from_millis(20))[1],
        0x0B,
        "no op 0x0E in protocol 6"
    );
    assert_eq!(h.program_flash(), before);
    let mut c = cfg();
    c.faults.wrong_config_echo = true;
    let (mut r, _h) = radio(c);
    let mut link =
        handoff::enter_with(&mut r, Entry::DebugLink, quick(), &mut QuietPrompt).unwrap();
    let e = link.config(&BoardProfile::DM32).unwrap_err();
    assert!(matches!(e, StubError::ConfigNotTaken { .. }), "{e}");
}

/// `SimHandle::restart` and `boot` bring RadioFoundry back whatever the flash side was doing; a power cycle drops
/// what was still queued for the host.
#[test]
fn restart_and_power_cycle_reset_the_line() {
    let (mut r, h) = radio(cfg());
    into_stub(&mut r);
    h.restart();
    assert_eq!(h.line(), Line::Firmware);
    assert!(version(&mut r).is_some());
    into_stub(&mut r);
    h.boot();
    assert_eq!(h.line(), Line::Firmware);
    assert!(version(&mut r).is_some());
    into_stub(&mut r);
    r.write_all(&frame(0x01, &[])).unwrap(); // its reply left unread
    h.power_cycle();
    let got = drain(&mut r, Duration::from_millis(60));
    assert!(got.len() >= 5, "{got:02x?}");
    assert_eq!(
        &got[..5],
        &[0x00, 0x02, 0x24, 0x00, 0x03],
        "the greeting first: {got:02x?}"
    );
}
