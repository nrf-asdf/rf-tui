#![cfg(feature = "test-util")]
use dm32_proto::cps::{CpsError, CpsReader, CpsTiming, read_request};
use dm32_proto::testutil::{NoisyTransport, ScriptedTransport};
use std::time::{Duration, Instant};

fn scripted() -> ScriptedTransport {
    let mut t = ScriptedTransport::new();
    t.realtime();
    t
}

#[test]
fn read_request_layout() {
    assert_eq!(
        read_request(1, 0x700080, 4096),
        [0x52, 1, 0x00, 0x70, 0x00, 0x80, 0x10, 0x00]
    );
}

#[test]
fn refusal_not_retried() {
    let mut t = scripted();
    t.on(&read_request(1, 0x700000, 16), b"-");
    let r = CpsReader::new(&mut t, CpsTiming::fast()).read(1, 0x700000, 16);
    assert!(matches!(
        r,
        Err(CpsError::Refused {
            area: 1,
            addr: 0x700000,
            len: 16
        })
    ));
    assert_eq!(t.written().len(), 1);
}

#[test]
fn refusal_display() {
    let e = CpsError::Refused {
        area: 1,
        addr: 0x700000,
        len: 16,
    };
    assert_eq!(e.to_string(), "radio refused R 1 0x700000 (len 16)");
    let e = CpsError::NoReply {
        area: 2,
        addr: 0x80,
        tries: 5,
    };
    assert_eq!(e.to_string(), "no reply to R 2 0x000080 after 5 tries");
}

#[test]
fn noise_then_reply() {
    let mut t = scripted();
    t.on(
        &read_request(1, 0x700000, 4),
        &[0xFC, 0xFE, 0x52, 0x00, 0x04, 0xDE, 0xAD, 0xBE, 0xEF],
    );
    let r = CpsReader::new(&mut t, CpsTiming::fast()).read(1, 0x700000, 4);
    assert_eq!(r.unwrap(), vec![0xDE, 0xAD, 0xBE, 0xEF]);
}

#[test]
fn retry_after_silence_then_ok() {
    let mut t = scripted();
    t.on_nth(
        &read_request(1, 0x700000, 2),
        2,
        &[0x52, 0x00, 0x02, 0xAA, 0xBB],
    );
    let r = CpsReader::new(&mut t, CpsTiming::fast()).read(1, 0x700000, 2);
    assert_eq!(r.unwrap(), vec![0xAA, 0xBB]);
    assert_eq!(t.written().len(), 2);
}

#[test]
fn garbled_reply_is_retried() {
    let mut t = scripted();
    t.on_nth(&read_request(1, 0x700000, 2), 1, &[0x99, 0x01]);
    t.on_nth(
        &read_request(1, 0x700000, 2),
        2,
        &[0x52, 0x00, 0x02, 0xAA, 0xBB],
    );
    let r = CpsReader::new(&mut t, CpsTiming::fast()).read(1, 0x700000, 2);
    assert_eq!(r.unwrap(), vec![0xAA, 0xBB]);
    assert_eq!(t.written().len(), 2);
}

#[test]
fn gives_up_after_5() {
    let mut t = scripted();
    let r = CpsReader::new(&mut t, CpsTiming::fast()).read(1, 0x700000, 2);
    assert!(matches!(r, Err(CpsError::NoReply { tries: 5, .. })));
    assert_eq!(t.written().len(), 5);
}

#[test]
fn range_follows_clipped_length() {
    let mut t = scripted();
    t.on(&read_request(1, 0x1000, 8), &[0x52, 0, 3, 1, 2, 3]);
    t.on(
        &read_request(1, 0x1003, 7),
        &[0x52, 0, 7, 4, 5, 6, 7, 8, 9, 10],
    );
    let r = CpsReader::new(&mut t, CpsTiming::fast())
        .read_range(1, 0x1000, 10, 8, &mut |_, _| {})
        .unwrap();
    assert_eq!(r, (1..=10).collect::<Vec<u8>>());
    assert_eq!(t.written()[1], read_request(1, 0x1003, 7));
}

#[test]
fn range_progress_reports() {
    let mut t = scripted();
    t.on(&read_request(1, 0x1000, 4), &[0x52, 0, 4, 1, 2, 3, 4]);
    t.on(&read_request(1, 0x1004, 4), &[0x52, 0, 4, 5, 6, 7, 8]);
    t.on(&read_request(1, 0x1008, 2), &[0x52, 0, 2, 9, 10]);
    let mut seen = Vec::new();
    CpsReader::new(&mut t, CpsTiming::fast())
        .read_range(1, 0x1000, 10, 4, &mut |d, l| seen.push((d, l)))
        .unwrap();
    assert_eq!(seen, vec![(4, 10), (8, 10), (10, 10)]);
}

#[test]
fn range_zero_length_reply_is_no_reply() {
    let mut t = scripted();
    t.on(&read_request(1, 0x1000, 4), &[0x52, 0, 0]);
    let r = CpsReader::new(&mut t, CpsTiming::fast()).read_range(1, 0x1000, 4, 4, &mut |_, _| {});
    assert!(matches!(
        r,
        Err(CpsError::NoReply {
            addr: 0x1000,
            tries: 1,
            ..
        })
    ));
}

#[test]
fn range_refusal_names_address() {
    let mut t = scripted();
    t.on(&read_request(1, 0x1000, 4), &[0x52, 0, 4, 1, 2, 3, 4]);
    t.on(&read_request(1, 0x1004, 4), b"-");
    let r = CpsReader::new(&mut t, CpsTiming::fast()).read_range(1, 0x1000, 8, 4, &mut |_, _| {});
    assert!(matches!(
        r,
        Err(CpsError::Refused {
            addr: 0x1004,
            len: 4,
            ..
        })
    ));
}

#[test]
fn continuous_noise_still_times_out_on_deadline() {
    let timing = CpsTiming {
        reply: Duration::from_millis(100),
        retry_waits: [Duration::from_millis(10); 4],
    };
    // Noise bytes that are not FC/FE would be garbled; use FC so the skip loop
    // keeps going and only the deadline can end the try.
    let mut t = NoisyTransport::new(Duration::from_millis(5), 0xFC);
    let start = Instant::now();
    let r = CpsReader::new(&mut t, timing).read(1, 0x700000, 4);
    let el = start.elapsed();
    assert!(matches!(r, Err(CpsError::NoReply { tries: 5, .. })));
    // 5*reply + 4*wait + 5 drains (each bounded to 100 ms) + slack.
    let bound = Duration::from_millis(2 * (5 * 100 + 40 + 5 * 100 + 300));
    assert!(el < bound, "took {el:?}");
    assert!(el >= Duration::from_millis(5 * 100), "took {el:?}");
}

#[test]
fn each_try_under_noise_is_bounded_by_reply_plus_drain_cap() {
    // With zero waits, 5 tries cost 5 x (drain cap 100 ms + reply 100 ms).
    // One try overrunning its deadline would break the upper bound.
    let timing = CpsTiming {
        reply: Duration::from_millis(100),
        retry_waits: [Duration::ZERO; 4],
    };
    let mut t = NoisyTransport::new(Duration::from_millis(5), 0xFE);
    let start = Instant::now();
    let r = CpsReader::new(&mut t, timing).read(1, 0x700000, 4);
    let el = start.elapsed();
    assert!(matches!(r, Err(CpsError::NoReply { tries: 5, .. })));
    assert!(
        el <= Duration::from_millis(2 * 5 * 200 + 300),
        "took {el:?}"
    );
    assert!(el >= Duration::from_millis(5 * 100), "took {el:?}");
}

#[test]
fn range_past_32_bit_space_sends_nothing() {
    let mut t = scripted();
    let r = CpsReader::new(&mut t, CpsTiming::fast()).read_range(
        1,
        0xFFFF_FFF0,
        0x20,
        16,
        &mut |_, _| {},
    );
    let e = r.unwrap_err();
    assert!(matches!(
        e,
        CpsError::OutOfRange {
            area: 1,
            addr: 0xFFFF_FFF0,
            len: 0x20
        }
    ));
    assert_eq!(
        e.to_string(),
        "range R 1 0xFFFFFFF0+0x20 runs past the 32-bit address space"
    );
    assert!(t.written().is_empty());
}
