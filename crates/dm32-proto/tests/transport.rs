#![cfg(feature = "test-util")]

use dm32_proto::debuglink::encode;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::serial::{OpenErrorKind as K, Os, classify_open_error_for};
use dm32_proto::testutil::ScriptedTransport;
use dm32_proto::transport::{Transport, drain_bounded};
use std::io::ErrorKind;
use std::time::{Duration, Instant};

#[test]
fn classify_matrix() {
    use ErrorKind::{NotFound, Other};
    for os in [Os::Windows, Os::Unix] {
        assert_eq!(classify_open_error_for(os, Other, Some(16)), K::Busy);
        assert_eq!(classify_open_error_for(os, Other, Some(2)), K::NotFound);
        assert_eq!(classify_open_error_for(os, NotFound, None), K::NotFound);
        assert_eq!(classify_open_error_for(os, Other, None), K::Other);
    }
    assert_eq!(
        classify_open_error_for(Os::Windows, Other, Some(5)),
        K::Busy
    );
    assert_eq!(
        classify_open_error_for(Os::Unix, Other, Some(13)),
        K::PermissionDenied
    );
    assert_ne!(classify_open_error_for(Os::Unix, Other, Some(5)), K::Busy);
    assert_ne!(
        classify_open_error_for(Os::Windows, Other, Some(13)),
        K::PermissionDenied
    );
}

/// A recording transport the test keeps a handle to, so no `into_inner` is needed.
#[derive(Clone)]
struct Shared(std::rc::Rc<std::cell::RefCell<ScriptedTransport>>);

impl Shared {
    fn new() -> Self {
        Self(Default::default())
    }
    fn written(&self) -> Vec<Vec<u8>> {
        self.0.borrow().written().to_vec()
    }
    fn write_times(&self) -> Vec<Instant> {
        self.0.borrow().write_times().to_vec()
    }
}

impl Transport for Shared {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut().write_all(bytes)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.0.borrow_mut().read(buf, timeout)
    }
}

fn dbg(cmd: u8, payload: &[u8]) -> Vec<u8> {
    encode(cmd, 1, payload).unwrap()
}

fn rd(area: u8, addr: u32, len: u16) -> Vec<u8> {
    dm32_proto::cps::read_request(area, addr, len).to_vec()
}

/// A GET_VIEW frame whose section byte or CRC forms a hazard pair (offset 6 on: past the seq), with a harmless seq.
fn get_view_section_hazard() -> Vec<u8> {
    (0..=255u8)
        .flat_map(|seq| (0..=255u8).map(move |s| encode(0x09, seq, &[s]).unwrap()))
        .find(|f| dm32_proto::cps::stream_hazard(f).is_some_and(|(at, _)| at >= 6))
        .expect("some section and seq make a hazard in the section or CRC bytes")
}

fn storage_read(len: u16) -> Vec<u8> {
    let mut p = vec![1];
    p.extend_from_slice(&0x1000u32.to_le_bytes());
    p.extend_from_slice(&len.to_le_bytes());
    dbg(0x0F, &p)
}

#[test]
fn guard_allowlist_table() {
    let mut bad_crc = dbg(0x02, &[]);
    *bad_crc.last_mut().unwrap() ^= 0xFF;
    let mut nine_r = rd(1, 0, 16);
    nine_r.push(0);
    let mem = |len: u16| {
        let mut p = 0x0300_0000u32.to_le_bytes().to_vec();
        p.extend_from_slice(&len.to_le_bytes());
        dbg(0x0C, &p)
    };
    let mut trailing = dbg(0x0B, &[]);
    trailing.push(0);
    let mut two_r = rd(1, 0x700000, 16);
    two_r.extend(rd(1, 0x700010, 16));
    let mut overclaim = dbg(0x0B, &[]);
    overclaim[4] = 6; // length field claims 6 payload bytes, none carried
    let rows: Vec<(&str, Vec<u8>, bool)> = vec![
        ("valid frame + trailing byte", trailing, false),
        ("two R in one write", two_r, false),
        ("length field overclaims", overclaim, false),
        ("STORAGE empty payload", dbg(0x0F, &[]), false),
        ("VERSION", dbg(0x02, &[]), true),
        ("INFO_CHIP", dbg(0x0B, &[]), true),
        ("READ_MEM 1000", mem(1000), true),
        ("READ_MEM 1001", mem(1001), false),
        ("READ_MEM 0", mem(0), false),
        ("STORAGE info", dbg(0x0F, &[0]), true),
        ("STORAGE read 16", storage_read(16), true),
        ("STORAGE read 1000", storage_read(1000), true),
        ("STORAGE read 1001", storage_read(1001), false),
        ("STORAGE read 0", storage_read(0), false),
        ("STORAGE claim", dbg(0x0F, &[2, 1, 2, 3, 4]), false),
        ("STORAGE info padded", dbg(0x0F, &[0, 0]), false),
        ("GET_VIEW cps", dbg(0x09, &[27]), true),
        ("GET_VIEW storage", dbg(0x09, &[9]), true),
        ("GET_VIEW no section", dbg(0x09, &[]), false),
        ("GET_VIEW two bytes", dbg(0x09, &[27, 0]), false),
        (
            "GET_VIEW seq 0x58 (58 01 = X 1)",
            encode(0x09, 0x58, &[27]).unwrap(),
            false,
        ),
        (
            "GET_VIEW section 0x43 + CRC",
            get_view_section_hazard(),
            false,
        ),
        ("KEY", dbg(0x04, &[]), false),
        ("CPS_FAST", dbg(0x1C, &[]), false),
        ("R 1 4096", rd(1, 0x700000, 4096), true),
        ("R 2 1", rd(2, 0, 1), true),
        ("R 9", dm32_proto::cps::R9_REQUEST.to_vec(), true),
        ("R 5", rd(5, 0, 16), false),
        ("R 1 len 0", rd(1, 0x700000, 0), false),
        ("R 1 len 32768", rd(1, 0x700000, 32768), true),
        ("R 1 len 32769", rd(1, 0x700000, 32769), false),
        ("9-byte R", nine_r, false),
        ("C 5", vec![0x43, 0x05], false),
        ("X", b"X\x01\0\0\0".to_vec(), false),
        ("W", b"W\x01\0\0\0\0\x01\xAA".to_vec(), false),
        ("PSEARCH", b"PSEARCH".to_vec(), true),
        ("PROGRAM", b"PROGRAM".to_vec(), false),
        ("bad CRC", bad_crc, false),
        ("VERSION with payload", version_with_payload(), false),
        ("empty", vec![], false),
        ("junk header", vec![0x00, 0x00, 0x02, 0, 0, 0, 0, 0], false),
    ];
    for (name, bytes, ok) in rows {
        assert_eq!(dm32_proto::guard::allowed(&bytes), ok, "allowed(): {name}");
        let inner = Shared::new();
        let mut g = ReadOnlyGuard::new(inner.clone());
        let r = g.write_all(&bytes);
        if ok {
            r.unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(inner.written().len(), 1, "{name}");
        } else {
            assert_eq!(r.unwrap_err().kind(), ErrorKind::PermissionDenied, "{name}");
            assert!(
                inner.written().is_empty(),
                "{name} reached the inner transport"
            );
        }
    }
}

#[test]
fn guard_enforces_min_write_gap() {
    use dm32_proto::guard::MIN_WRITE_GAP;
    let v = dbg(0x02, &[]);
    let inner = Shared::new();
    let mut g = ReadOnlyGuard::new(inner.clone());
    // The first write does not sleep.
    let t0 = Instant::now();
    g.write_all(&v).unwrap();
    assert!(t0.elapsed() < MIN_WRITE_GAP / 2);
    // A refused write inside the gap neither sleeps nor moves the timestamp.
    std::thread::sleep(Duration::from_millis(20));
    let t1 = Instant::now();
    assert!(g.write_all(b"X").is_err());
    assert!(t1.elapsed() < MIN_WRITE_GAP / 2);
    g.write_all(&v).unwrap();
    // After a full gap has passed, no sleep.
    std::thread::sleep(MIN_WRITE_GAP);
    let t2 = Instant::now();
    g.write_all(&v).unwrap();
    assert!(t2.elapsed() < MIN_WRITE_GAP / 2);
    let times = inner.write_times();
    assert_eq!(times.len(), 3);
    assert!(times[1] - times[0] >= MIN_WRITE_GAP);
    assert!(times[2] - times[1] >= MIN_WRITE_GAP);
}

/// A failed inner write may have put bytes on the wire, so it restarts the gap.
#[test]
fn guard_failed_write_restarts_the_gap() {
    use dm32_proto::guard::MIN_WRITE_GAP;
    struct FailFirst(Option<Instant>, bool);
    impl Transport for FailFirst {
        fn write_all(&mut self, _: &[u8]) -> std::io::Result<()> {
            if self.1 {
                self.1 = false;
                return Err(std::io::Error::other("boom"));
            }
            self.0 = Some(Instant::now());
            Ok(())
        }
        fn read(&mut self, _: &mut [u8], _: Duration) -> std::io::Result<usize> {
            Ok(0)
        }
    }
    let v = dbg(0x02, &[]);
    let mut g = ReadOnlyGuard::new(FailFirst(None, true));
    let t0 = Instant::now();
    assert!(g.write_all(&v).is_err());
    g.write_all(&v).unwrap();
    assert!(t0.elapsed() >= MIN_WRITE_GAP);
}

/// The allowlist must match what the real producers send, byte for byte.
#[test]
fn guard_admits_what_the_real_code_sends() {
    use dm32_proto::cps::{CpsReader, CpsTiming};
    use dm32_proto::session::DebugLink;
    let inner = Shared::new();
    let mut g = ReadOnlyGuard::new(inner.clone());
    let t = Duration::from_millis(10);
    {
        let mut link = DebugLink::new(&mut g, t);
        // No scripted reply: each call times out, but must never be refused.
        let _ = link.info_chip();
        let _ = link.read_mem(0x0300_0000, 1000);
        let _ = link.storage_info();
        let _ = link.storage_read(0x1000, 16);
    }
    {
        let _ = CpsReader::new(&mut g, CpsTiming::fast()).read(1, 0x700000, 4096);
    }
    for r in [
        dbg(0x02, &[]),
        dm32_proto::cps::R9_REQUEST.to_vec(),
        rd(2, 0, 64),
        dm32_proto::stock::PSEARCH.to_vec(),
    ] {
        g.write_all(&r).unwrap();
    }
    let w = inner.written();
    let want: Vec<Vec<u8>> = vec![
        encode(0x0B, 0x41, &[]).unwrap(),
        encode(0x0C, 0x42, &[0, 0, 0, 3, 0xE8, 3]).unwrap(),
        encode(0x0F, 0x43, &[0]).unwrap(),
        encode(0x0F, 0x44, &[1, 0, 0x10, 0, 0, 16, 0]).unwrap(),
    ];
    assert_eq!(&w[..4], &want[..], "debug requests as sent");
    assert_eq!(w[4], rd(1, 0x700000, 4096));
    for sent in &w {
        assert!(dm32_proto::guard::allowed(sent));
    }
}

#[test]
fn drain_counts_and_stops() {
    let mut t = ScriptedTransport::new();
    t.noise(&[1, 2, 3]);
    let start = Instant::now();
    assert_eq!(
        drain_bounded(
            &mut t,
            Duration::from_millis(50),
            Duration::from_millis(500)
        )
        .unwrap(),
        3
    );
    assert!(start.elapsed() < Duration::from_millis(400));
}

#[cfg(target_os = "macos")]
#[test]
fn ports_mac_filters_tty() {
    assert!(
        dm32_proto::ports::list_ports()
            .iter()
            .all(|p| !p.path.starts_with("/dev/tty."))
    );
}

mod open_mapping {
    use dm32_proto::serial::{OpenErrorKind as K, Os, classify_serialport_error};
    use serialport::ErrorKind as SK;
    use std::io::ErrorKind;

    #[test]
    fn nodevice_depends_on_port_existence() {
        assert_eq!(
            classify_serialport_error(Os::Unix, &SK::NoDevice, true),
            K::Busy
        );
        assert_eq!(
            classify_serialport_error(Os::Unix, &SK::NoDevice, false),
            K::NotFound
        );
        assert_eq!(
            classify_serialport_error(Os::Windows, &SK::NoDevice, true),
            K::Busy
        );
        assert_eq!(
            classify_serialport_error(Os::Windows, &SK::NoDevice, false),
            K::NotFound
        );
    }

    #[test]
    fn io_kinds_follow_classifier() {
        for exists in [true, false] {
            assert_eq!(
                classify_serialport_error(Os::Unix, &SK::Io(ErrorKind::PermissionDenied), exists),
                K::PermissionDenied
            );
            assert_eq!(
                classify_serialport_error(Os::Unix, &SK::Io(ErrorKind::NotFound), exists),
                K::NotFound
            );
            assert_eq!(
                classify_serialport_error(
                    Os::Windows,
                    &SK::Io(ErrorKind::PermissionDenied),
                    exists
                ),
                K::Busy
            );
        }
    }
}

/// A well-formed, correctly checksummed VERSION frame that carries a payload.
fn version_with_payload() -> Vec<u8> {
    encode(0x02, 1, &[0x00]).unwrap()
}

#[test]
fn open_drain_is_bounded_on_a_chatty_port() {
    use dm32_proto::serial::drain_after_open;
    use dm32_proto::testutil::NoisyTransport;
    let mut t = NoisyTransport::new(Duration::from_millis(5), b'x');
    let start = Instant::now();
    drain_after_open(&mut t).unwrap();
    assert!(
        start.elapsed() < Duration::from_millis(700),
        "took {:?}",
        start.elapsed()
    );
}
