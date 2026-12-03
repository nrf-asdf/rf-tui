//! The hand-off into the stub: from the debug link (`DL_STUB`), from a stub already running, and from the boot ROM,
//! against a scripted radio (`common`). The refusals are Review Focus 5.

mod common;

use common::{Fake, Mode, fast};
use dm32_flash::handoff::{
    self, CHUNK_MAX, DL_STUB, EnterError, Entry, QuietPrompt, ROM_REPLY, Refusal, RomFailure,
    enter_with, rom_frames,
};
use dm32_flash::stub::{BoardProfile, Mem, op};
use dm32_flash::stub_bin::{self, STUB};
use dm32_proto::cps::stream_hazard;
use dm32_proto::lz4::crc32;

/// The refusal; and nothing reached the radio's flash on the way (no stub WRITE, no write counted).
fn refused(fake: &mut Fake, how: Entry) -> EnterError {
    let e = match enter_with(fake, how, fast(), &mut QuietPrompt) {
        Ok(_) => panic!("the hand-off went through"),
        Err(e) => e,
    };
    assert_eq!(fake.flash_writes, 0);
    assert!(fake.ops(0x0E).is_empty());
    e
}

/// The STUB ops the radio took, by op byte (0 INFO, 1 BEGIN, 2 DATA, 3 ENTER).
fn stub_ops(fake: &Fake) -> Vec<u8> {
    fake.stub_ops.iter().map(|(o, _)| *o).collect()
}

#[test]
fn debug_link_hands_over_and_the_stub_answers() {
    let mut fake = Fake::firmware();
    let link = enter_with(&mut fake, Entry::DebugLink, fast(), &mut QuietPrompt).unwrap();
    let o = link.origin().clone();
    assert_eq!(o.how, Entry::DebugLink);
    assert_eq!(o.version.as_ref().unwrap().board, "DM-32UV");
    assert_eq!(o.chip_uid, Some([0x1122_3344, 0, 0]));
    let offer = o.offer.unwrap();
    assert_eq!((offer.load, offer.size), (0x44000, 0x14000));
    assert_eq!(link.last_hello().version, 7);
    drop(link);
    assert_eq!(fake.mode, Mode::Stub);
    // INFO, BEGIN, the DATA chunks, ENTER: in that order, once each
    let ops = stub_ops(&fake);
    assert_eq!(ops.first(), Some(&0));
    assert_eq!(ops[1], 1);
    assert_eq!(ops.last(), Some(&3));
    assert!(ops[2..ops.len() - 1].iter().all(|&o| o == 2));
    // BEGIN carries the image's length, CRC-32 and INFO's load address as the entry
    let begin = &fake.stub_ops[1].1;
    let g = |o: usize| u32::from_le_bytes(begin[o..o + 4].try_into().unwrap());
    assert_eq!(
        (g(1), g(5), g(9), g(13)),
        (handoff::STUB_MAGIC, STUB.len() as u32, crc32(STUB), 0x44000)
    );
    // the radio holds the stub byte for byte
    let mut loaded = vec![0u8; STUB.len()];
    for (_, p) in fake.stub_ops.iter().filter(|(o, _)| *o == 2) {
        let off = u32::from_le_bytes(p[1..5].try_into().unwrap()) as usize;
        loaded[off..off + p.len() - 5].copy_from_slice(&p[5..]);
    }
    assert_eq!(loaded, STUB);
}

#[test]
fn every_debug_link_frame_is_hazard_free() {
    let mut fake = Fake::firmware();
    enter_with(&mut fake, Entry::DebugLink, fast(), &mut QuietPrompt).unwrap();
    assert!(fake.dl_frames.len() > 100);
    for f in &fake.dl_frames {
        assert_eq!(stream_hazard(f), None, "{f:02x?}");
    }
}

#[test]
fn chunk_clamped_to_59() {
    for (offered, want) in [(200u16, CHUNK_MAX), (64, CHUNK_MAX), (59, 59), (30, 30)] {
        let mut fake = Fake::firmware();
        fake.info_chunk = offered;
        enter_with(&mut fake, Entry::DebugLink, fast(), &mut QuietPrompt).unwrap();
        let data: Vec<usize> = fake
            .stub_ops
            .iter()
            .filter(|(o, _)| *o == 2)
            .map(|(_, p)| p.len() - 5)
            .collect();
        assert!(
            data.iter().all(|&n| (1..=want).contains(&n)),
            "offered {offered}: {data:?}"
        );
        assert_eq!(
            data.iter().max(),
            Some(&want),
            "offered {offered}: the chunk is used"
        );
        assert_eq!(data.iter().sum::<usize>(), STUB.len());
    }
}

#[test]
fn the_span_is_infos_and_a_stub_that_does_not_fit_is_not_sent() {
    // the other span the tree names: taken, because the radio says it
    let mut fake = Fake::firmware();
    fake.span = (0x17000, 0x19000);
    let link = enter_with(&mut fake, Entry::DebugLink, fast(), &mut QuietPrompt).unwrap();
    assert_eq!(link.origin().offer.unwrap().load, 0x17000);
    drop(link);
    let begin = &fake.stub_ops[1].1;
    assert_eq!(
        u32::from_le_bytes(begin[13..17].try_into().unwrap()),
        0x17000
    );
    // a span too small, or overlapping the stub's run copy: refused after INFO, nothing more sent
    for span in [(0x44000, 0x1000), (0x30800, 0x10000)] {
        let mut fake = Fake::firmware();
        fake.span = span;
        let e = refused(&mut fake, Entry::DebugLink);
        assert!(
            matches!(e.refusal, Refusal::DoesNotFit(_)),
            "{span:x?}: {e}"
        );
        assert!(e.codec_parked, "INFO went out");
        assert_eq!(stub_ops(&fake), [0], "{span:x?}: INFO only");
        assert_eq!(fake.mode, Mode::Firmware);
    }
}

/// Review Focus 5: a radio that refuses ENTER (transmitting, PTT down, stub-less firmware), or that does not answer
/// at all: a clear message, nothing written, and the codec warning only when a STUB request was sent.
#[test]
fn enter_refused_messages() {
    // stub-less: INFO answered unavailable
    let mut fake = Fake::firmware();
    fake.stub_entry = false;
    let e = refused(&mut fake, Entry::DebugLink);
    assert!(matches!(e.refusal, Refusal::StubLess { .. }), "{e:?}");
    assert!(e.codec_parked);
    let m = e.to_string();
    assert!(
        m.contains("CONFIG_STUB_ENTRY") && m.contains("boot ROM"),
        "{m}"
    );
    assert!(m.contains("Nothing was written"), "{m}");
    assert!(m.contains("DMR voice needs a restart"), "{m}");
    assert_eq!(stub_ops(&fake), [0], "INFO only");

    // transmitting: ENTER busy; the image stays loaded, nothing jumps
    let mut fake = Fake::firmware();
    fake.transmitting = true;
    let e = refused(&mut fake, Entry::DebugLink);
    assert!(matches!(e.refusal, Refusal::Transmitting), "{e:?}");
    assert!(e.codec_parked);
    let m = e.to_string();
    assert!(
        m.contains("transmitting") && m.contains("release PTT"),
        "{m}"
    );
    assert!(m.contains("DMR voice needs a restart"), "{m}");
    assert_eq!(fake.mode, Mode::Firmware);
    assert_eq!(stub_ops(&fake).last(), Some(&3));
    assert_eq!(
        stub_ops(&fake).iter().filter(|&&o| o == 3).count(),
        1,
        "a busy ENTER is not sent again"
    );

    // PTT down after ENTER was accepted: the jump is dropped, RadioFoundry still answers
    let mut fake = Fake::firmware();
    fake.ptt_down = true;
    let e = refused(&mut fake, Entry::DebugLink);
    assert!(matches!(e.refusal, Refusal::PttDown), "{e:?}");
    assert!(e.codec_parked);
    let m = e.to_string();
    assert!(
        m.contains("PTT went down") && m.contains("release PTT"),
        "{m}"
    );
    assert_eq!(fake.mode, Mode::Firmware);

    // no answer at all: no STUB request went out, so no codec warning
    let mut fake = Fake::off();
    let e = refused(&mut fake, Entry::DebugLink);
    assert!(matches!(e.refusal, Refusal::NoAnswer { .. }), "{e:?}");
    assert!(!e.codec_parked);
    let m = e.to_string();
    assert!(m.contains("nothing answers") && !m.contains("DMR"), "{m}");

    // another radio: refused on VERSION, before any STUB request
    let mut fake = Fake::firmware();
    fake.board = "MD-UV380".into();
    let e = refused(&mut fake, Entry::DebugLink);
    assert!(matches!(e.refusal, Refusal::WrongBoard { .. }), "{e:?}");
    assert!(!e.codec_parked);
    assert!(e.to_string().contains("MD-UV380"));
    assert!(fake.stub_ops.is_empty());
}

/// `stub_entry.c:181-184` (a build with a startup PIN refuses every request but PING and VERSION until programming is
/// allowed) and `stub_load.c:117-120` (ENTER refused with reason 1: the loader does not feed the watchdog): each has
/// its own message, not "built without CONFIG_STUB_ENTRY".
#[test]
fn info_refused_and_enter_refused_have_their_own_messages() {
    let mut fake = Fake::firmware();
    fake.faults.dl_reply = Some((0, vec![7]));
    let e = refused(&mut fake, Entry::DebugLink);
    assert!(matches!(e.refusal, Refusal::ProgrammingLocked), "{e:?}");
    let m = e.to_string();
    assert!(
        m.contains("startup PIN") && !m.contains("CONFIG_STUB_ENTRY"),
        "{m}"
    );
    assert!(m.contains("Nothing was written"), "{m}");
    assert_eq!(stub_ops(&fake), [0], "INFO only");

    let mut fake = Fake::firmware();
    fake.faults.dl_reply = Some((3, vec![7, 1]));
    let e = refused(&mut fake, Entry::DebugLink);
    assert!(matches!(e.refusal, Refusal::Watchdog), "{e:?}");
    let m = e.to_string();
    assert!(
        m.contains("watchdog") && !m.contains("CONFIG_STUB_ENTRY"),
        "{m}"
    );
    assert_eq!(fake.mode, Mode::Firmware, "nothing jumped");
}

/// `stubtool.py` `--wait` (120 s): the operator has two minutes to switch the radio on.
#[test]
fn the_boot_rom_wait_is_two_minutes() {
    assert_eq!(
        dm32_flash::stub::Timing::default().rom_wait,
        std::time::Duration::from_secs(120)
    );
}

#[test]
fn the_stub_silent_after_the_jump_says_power_cycle() {
    // the radio jumps (RadioFoundry goes quiet) but no stub answers
    struct Mute(Fake);
    impl dm32_proto::transport::Transport for Mute {
        fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
            if self.0.mode == Mode::Stub {
                self.0.mode = Mode::Off;
            }
            self.0.write_all(b)?;
            if self.0.mode == Mode::Stub {
                self.0.mode = Mode::Off;
            }
            Ok(())
        }
        fn read(&mut self, buf: &mut [u8], t: std::time::Duration) -> std::io::Result<usize> {
            self.0.read(buf, t)
        }
    }
    let mut m = Mute(Fake::firmware());
    let e = match enter_with(&mut m, Entry::DebugLink, fast(), &mut QuietPrompt) {
        Ok(_) => panic!("went through"),
        Err(e) => e,
    };
    assert!(matches!(e.refusal, Refusal::StubSilent), "{e:?}");
    assert!(e.to_string().contains("switch the radio off and on"));
    assert!(e.codec_parked);
}

#[test]
fn a_stub_already_running_is_met_with_one_hello() {
    let mut fake = Fake::configured_stub();
    let mut link = enter_with(&mut fake, Entry::AlreadyRunning, fast(), &mut QuietPrompt).unwrap();
    assert_eq!(link.origin().how, Entry::AlreadyRunning);
    assert_eq!(link.last_hello().v6.unwrap().board, 1);
    link.config(&BoardProfile::DM32).unwrap();
    drop(link);
    assert_eq!(fake.ops(op::HELLO).len(), 1);

    let mut fake = Fake::firmware();
    let e = refused(&mut fake, Entry::AlreadyRunning);
    assert!(matches!(e.refusal, Refusal::NoAnswer { .. }));
    assert!(!e.codec_parked);
    assert!(
        fake.stub_ops.is_empty(),
        "no STUB request on the attach path"
    );
}

#[test]
fn boot_rom_loads_the_stub_and_starts_it() {
    let mut fake = Fake::rom();
    let mut link = enter_with(&mut fake, Entry::BootRom, fast(), &mut QuietPrompt).unwrap();
    assert_eq!(link.origin().how, Entry::BootRom);
    link.config(&BoardProfile::DM32).unwrap();
    assert_eq!(link.read(Mem::Prog, 0, 1).unwrap().len(), 1);
    drop(link);
    // 31 blocks of 256 at 0x10000 (7784 bytes padded with 0xFF), then the start, as rom_frames makes them
    let want = rom_frames(STUB, stub_bin::BOOT_ROM_LOAD);
    assert_eq!(want.len(), 32);
    assert_eq!(fake.rom_frames, want);
    let mut img = Vec::new();
    for (i, (addr, block)) in fake.rom_loaded.iter().enumerate() {
        assert_eq!(*addr, 0x10000 + 256 * i as u32);
        img.extend_from_slice(block);
    }
    assert_eq!(&img[..STUB.len()], STUB);
    assert!(img[STUB.len()..].iter().all(|&b| b == 0xFF));
    // the block frame: 02 18 sum 03, address BE, 00 00 00 40, the block
    assert_eq!(
        &want[0][..4],
        &[0x02, 0x18, dm32_flash::stub::sum8(&want[0][4..]), 0x03]
    );
    assert_eq!(&want[0][4..12], &[0, 1, 0, 0, 0, 0, 0, 0x40]);
    assert_eq!(want[31], [0x02, 0x1B, 0x01, 0x03, 0, 1, 0, 0]);
}

#[test]
fn boot_rom_through_an_echoing_cable_and_a_nak() {
    let mut fake = Fake::rom();
    fake.faults.echo = true;
    fake.faults.rom_nak = 2;
    enter_with(&mut fake, Entry::BootRom, fast(), &mut QuietPrompt).unwrap();
    // the two NAKed blocks were sent again
    assert_eq!(fake.rom_frames.len(), 32 + 2);
    assert_eq!(fake.rom_frames[0], fake.rom_frames[1]);
}

#[test]
fn boot_rom_failures_name_the_case() {
    // no greeting
    let mut fake = Fake::off();
    let e = refused(&mut fake, Entry::BootRom);
    assert!(
        matches!(
            e.refusal,
            Refusal::BootRom {
                failure: RomFailure::Silent,
                ..
            }
        ),
        "{e:?}"
    );
    assert!(e.to_string().contains("boot ROM did not answer"));
    assert!(!e.codec_parked);
    // the ROM's sign-off and a quiet line: it started the firmware instead
    struct SignOff(bool);
    impl dm32_proto::transport::Transport for SignOff {
        fn write_all(&mut self, _: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn read(&mut self, buf: &mut [u8], t: std::time::Duration) -> std::io::Result<usize> {
            // switched on once the host waits: the ROM's sign-off (it started the firmware), then nothing
            if self.0 || t.is_zero() {
                return Ok(0);
            }
            self.0 = true;
            buf[..4].copy_from_slice(&[0x00, 0x10, 0x00, 0x03]);
            Ok(4)
        }
    }
    let e = match enter_with(
        &mut SignOff(false),
        Entry::BootRom,
        fast(),
        &mut QuietPrompt,
    ) {
        Ok(_) => panic!(),
        Err(e) => e,
    };
    assert!(e.to_string().contains("started its firmware"), "{e}");
    // every block refused: named
    let mut fake = Fake::rom();
    fake.faults.rom_nak = 100;
    let e = refused(&mut fake, Entry::BootRom);
    assert!(
        e.to_string().contains("stub block 0 was not acknowledged"),
        "{e}"
    );
    assert_eq!(fake.rom_frames.len(), 3, "three tries");
    assert_eq!(ROM_REPLY, [0x02, 0x14, 0x00, 0x03]);
}

#[test]
fn every_stub_request_is_dl_stub() {
    // the hand-off sends VERSION, INFO_CHIP and DL_STUB only; the STUB command is 0x1A
    let mut fake = Fake::firmware();
    enter_with(&mut fake, Entry::DebugLink, fast(), &mut QuietPrompt).unwrap();
    let cmds: std::collections::BTreeSet<u8> = fake.dl_frames.iter().map(|f| f[2]).collect();
    assert_eq!(cmds.into_iter().collect::<Vec<_>>(), [0x02, 0x0B, DL_STUB]);
}

// ---- the debug link's 4-try rule (stub.js enterFromRFoundry `dl`: 4 tries on no answer or a damaged frame)

/// How many times the radio took each STUB op.
fn count(fake: &Fake, op: u8) -> usize {
    fake.stub_ops.iter().filter(|(o, _)| *o == op).count()
}

#[test]
fn stub_requests_answered_on_the_fourth_try_and_no_fifth() {
    // INFO (0), BEGIN (1), DATA (2): three replies lost, the fourth answered
    for sop in [0u8, 1, 2] {
        let mut fake = Fake::firmware();
        fake.faults.dl_lost = (sop, 3);
        enter_with(&mut fake, Entry::DebugLink, fast(), &mut QuietPrompt)
            .unwrap_or_else(|e| panic!("op {sop}: {e}"));
        let want = if sop == 2 {
            handoff::plan_data(STUB, CHUNK_MAX).unwrap().len() + 3
        } else {
            4
        };
        assert_eq!(count(&fake, sop), want, "op {sop}: three resends, then on");
    }
    // damaged replies count the same as lost ones
    let mut fake = Fake::firmware();
    fake.faults.dl_damaged = (1, 3);
    enter_with(&mut fake, Entry::DebugLink, fast(), &mut QuietPrompt).unwrap();
    assert_eq!(count(&fake, 1), 4);
    // four lost: refused, and a fifth is never sent
    for sop in [0u8, 1, 2] {
        let mut fake = Fake::firmware();
        fake.faults.dl_lost = (sop, 4);
        let e = refused(&mut fake, Entry::DebugLink);
        assert!(
            matches!(e.refusal, Refusal::NoAnswer { .. }),
            "op {sop}: {e:?}"
        );
        assert!(e.codec_parked);
        assert_eq!(count(&fake, sop), 4, "op {sop}: no fifth try");
        assert_eq!(count(&fake, 3), 0, "op {sop}: no ENTER");
    }
    // a status is not asked again: one INFO when it is refused
    let mut fake = Fake::firmware();
    fake.stub_entry = false;
    refused(&mut fake, Entry::DebugLink);
    assert_eq!(count(&fake, 0), 1);
}

#[test]
fn a_data_resend_lands_the_same_bytes() {
    let mut fake = Fake::firmware();
    // the first DATA's reply is lost twice: the radio takes the same chunk three times
    fake.faults.dl_lost = (2, 2);
    enter_with(&mut fake, Entry::DebugLink, fast(), &mut QuietPrompt).unwrap();
    let data: Vec<&Vec<u8>> = fake
        .stub_ops
        .iter()
        .filter(|(o, _)| *o == 2)
        .map(|(_, p)| p)
        .collect();
    assert_eq!(data[0], data[1]);
    assert_eq!(data[1], data[2]);
    assert_eq!(u32::from_le_bytes(data[0][1..5].try_into().unwrap()), 0);
    assert_ne!(data[2], data[3], "then the next chunk");
    // the radio jumped (ENTER's CRC-32 over the region passed): it holds the stub
    assert_eq!(fake.mode, Mode::Stub);
}

#[test]
fn enter_reply_lost_after_the_jump_still_reaches_hello() {
    let mut fake = Fake::firmware();
    fake.faults.dl_lost = (3, 1);
    let link = enter_with(&mut fake, Entry::DebugLink, fast(), &mut QuietPrompt).unwrap();
    assert_eq!(link.last_hello().version, 7);
    drop(link);
    assert_eq!(count(&fake, 3), 1, "the radio jumped on the first ENTER");
}

#[test]
fn enter_unanswered_and_radiofoundry_still_running_is_not_ptt_down() {
    // every ENTER reply lost and the radio never jumped (ENTER refused on air with the reply lost, say): the radio
    // still answers VERSION
    let mut fake = Fake::firmware();
    fake.transmitting = true;
    fake.faults.dl_lost = (3, 4);
    let e = refused(&mut fake, Entry::DebugLink);
    assert!(matches!(e.refusal, Refusal::EnterUnanswered), "{e:?}");
    let m = e.to_string();
    assert!(
        m.contains("did not answer") && !m.contains("accepted"),
        "{m}"
    );
    assert_eq!(count(&fake, 3), 4);
}
