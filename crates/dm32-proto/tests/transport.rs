#![cfg(feature = "test-util")]

use dm32_proto::debuglink::encode;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::serial::{OpenErrorKind as K, Os, classify_open_error_for};
use dm32_proto::testutil::ScriptedTransport;
use dm32_proto::transport::{Transport, drain};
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

#[test]
fn guard_allows_only_identify() {
    let mut g = ReadOnlyGuard::new(ScriptedTransport::new());
    g.write_all(&encode(0x02, 1, &[]).unwrap()).unwrap();
    g.write_all(&[0x52, 0x09, 0, 0, 0, 0, 0, 0x20]).unwrap();
    g.write_all(b"PSEARCH").unwrap();
    let mut bad_crc = encode(0x02, 1, &[]).unwrap();
    *bad_crc.last_mut().unwrap() ^= 0xFF;
    for bad in [
        b"X\x01\0\0\0".to_vec(),
        b"PROGRAM".to_vec(),
        encode(0x0C, 1, &[]).unwrap(),
        bad_crc,
        vec![0x00, 0x00, 0x02, 0, 0, 0, 0, 0],
    ] {
        let e = g.write_all(&bad).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    }
    assert_eq!(g.into_inner().written().len(), 3);
}

#[test]
fn drain_counts_and_stops() {
    let mut t = ScriptedTransport::new();
    t.noise(&[1, 2, 3]);
    let start = Instant::now();
    assert_eq!(drain(&mut t, Duration::from_millis(50)).unwrap(), 3);
    assert!(start.elapsed() < Duration::from_millis(200));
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
    use dm32_proto::serial::{
        OpenError, OpenErrorKind as K, Os, SerialTransport, classify_serialport_error,
    };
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

    #[cfg(unix)]
    #[test]
    fn existing_non_serial_path_is_not_reported_missing() {
        let p = std::env::temp_dir().join(format!("dm32-notaport-{}", std::process::id()));
        std::fs::write(&p, b"x").unwrap();
        let r = SerialTransport::open(p.to_str().unwrap());
        std::fs::remove_file(&p).unwrap();
        assert!(
            !matches!(r, Err(OpenError::NotFound(_))),
            "got NotFound for an existing path"
        );
    }
}
