//! The live permission classes: frame layouts (against `rfoundry_debug.py`), the control and transmit allowlists,
//! the hazard-free seq choice, and the guards against a scripted transport.

use dm32_proto::cps::stream_hazard;
use dm32_proto::debuglink::encode;
use dm32_proto::live::{
    CMD_KEY, CMD_PTT, CMD_RADIO, Gesture, Key, KeyAction, LiveError, RadioOp, ScanStop, TxOp,
    control_allowed, debug_frame, fence_block_frame, tx_allowed,
};

/// A frame with a harmless seq (1: no hazard pair can start at it).
fn f(cmd: u8, payload: &[u8]) -> Vec<u8> {
    encode(cmd, 1, payload).unwrap()
}

fn radio(payload: &[u8]) -> Vec<u8> {
    f(CMD_RADIO, payload)
}

#[test]
fn ptt_frame_layout() {
    let op = TxOp::Ptt {
        down: true,
        max_ms: 3300,
    };
    assert_eq!(op.cmd(), 0x07);
    assert_eq!(op.payload(), [0x01, 0xE4, 0x0C]);
    let up = TxOp::Ptt {
        down: false,
        max_ms: 300,
    };
    assert_eq!(up.payload(), [0x00, 0x2C, 0x01]);
}

#[test]
fn fence_frames() {
    assert_eq!(fence_block_frame().encode(), [35, 1, 0]);
    assert_eq!(fence_block_frame(), RadioOp::FenceBlock);
    let one = TxOp::FenceOne(432_775_000);
    assert_eq!(one.cmd(), CMD_RADIO);
    assert_eq!(one.payload(), [35, 0, 1, 0x58, 0x9F, 0xCB, 0x19]);
    assert_eq!(TxOp::TestTone(true).payload(), [33, 1]);
    assert_eq!(TxOp::TestTone(false).payload(), [33, 0]);
    assert_eq!(
        TxOp::ToneBurst {
            on: true,
            max_ms: 5000
        }
        .payload(),
        [23, 1, 0x88, 0x13]
    );
    assert_eq!(
        TxOp::ToneBurst {
            on: false,
            max_ms: 0
        }
        .payload(),
        [23, 0]
    );
}

#[test]
fn key_frame_layout() {
    assert_eq!(CMD_KEY, 0x06);
    assert_eq!(
        Key::Gesture(KeyAction::Up, Gesture::Press).payload(),
        [0, 1, 0, 0]
    );
    assert_eq!(
        Key::Gesture(KeyAction::Down, Gesture::Long).payload(),
        [0, 2, 1, 0]
    );
    assert_eq!(
        Key::Gesture(KeyAction::Back, Gesture::Press).payload(),
        [0, 6, 0, 0]
    );
    assert_eq!(Key::Wake.payload(), [2]);
    // kind 3 `<BBH`
    assert_eq!(
        Key::Hold(KeyAction::Down, 800).payload(),
        [3, 2, 0x20, 0x03]
    );
}

#[test]
fn radio_op_layouts() {
    let cases: [(RadioOp, &[u8]); 21] = [
        (RadioOp::ChannelStep(-1), &[1, 0xFF]),
        (RadioOp::ZonePos(0x0102), &[2, 0x02, 0x01]),
        (RadioOp::Zone(3), &[3, 3, 0]),
        (RadioOp::Vfo(true), &[4, 1]),
        (RadioOp::VfoSet(145_500_000), &[5, 0x60, 0x27, 0xAC, 0x08]),
        (RadioOp::VfoStep(1), &[6, 1]),
        (RadioOp::Power(-1), &[7, 0xFF]),
        (RadioOp::Squelch(1), &[8, 1]),
        (RadioOp::Bandwidth { wide: false }, &[9, 0]),
        (
            RadioOp::Tone {
                which: 3,
                kind: 1,
                value: 885,
            },
            &[10, 3, 1, 0x75, 0x03],
        ),
        (RadioOp::Monitor(false), &[11, 0]),
        (RadioOp::ClearTemporary, &[12]),
        (
            RadioOp::DmrTarget {
                id: 91,
                private: true,
            },
            &[15, 91, 0, 0, 1],
        ),
        (RadioOp::DmrContact(4), &[16, 4, 0]),
        (RadioOp::DmrCallBack, &[17]),
        (RadioOp::DmrTargetClear, &[18]),
        (RadioOp::Scan(ScanStop::Stop), &[20, 0]),
        (RadioOp::Scan(ScanStop::Cancel), &[20, 4]),
        (RadioOp::Volume(0xFF), &[30, 0xFF]),
        (
            RadioOp::Mode {
                mode: 1,
                cc: 0xFF,
                ts: 0,
            },
            &[31, 1, 0xFF, 0],
        ),
        (RadioOp::VfoCopy, &[32]),
    ];
    for (op, want) in cases {
        assert_eq!(op.encode(), want, "{op:?}");
        assert!(
            control_allowed(&radio(want)),
            "{op:?} is on the control list"
        );
    }
    assert_eq!(RadioOp::VoiceCapture(32).encode(), [41, 32]);
    assert!(control_allowed(&radio(&[41, 32])));
    assert!(control_allowed(&radio(&[35, 1, 0])));
}

#[test]
fn control_allowlist_admits_the_three_keys_only() {
    for a in [1u8, 2, 6] {
        for g in [0u8, 1] {
            assert!(
                control_allowed(&f(CMD_KEY, &[0, a, g, 0])),
                "action {a} gesture {g}"
            );
        }
        assert!(control_allowed(&f(CMD_KEY, &[3, a, 0x20, 0x03])));
    }
    assert!(control_allowed(&f(CMD_KEY, &[2])));
}

#[test]
fn control_allowlist_refuses() {
    let mut refused: Vec<(String, Vec<u8>)> = Vec::new();
    let mut add = |what: String, frame: Vec<u8>| refused.push((what, frame));
    // KEY kind 1 (raw mask: can hold PTT)
    add(
        "KEY kind 1".into(),
        f(CMD_KEY, &[1, 0, 0, 0, 0, 0xE8, 0x03]),
    );
    add("KEY kind 1 short".into(), f(CMD_KEY, &[1]));
    // KEY actions off the list, by every kind that takes an action
    for a in [19u8, 22, 24, 25, 26, 27, 5, 9, 3, 4, 7, 8, 20, 21, 23] {
        add(format!("KEY kind 0 action {a}"), f(CMD_KEY, &[0, a, 0, 0]));
        add(
            format!("KEY kind 3 action {a}"),
            f(CMD_KEY, &[3, a, 0x20, 0x03]),
        );
    }
    // gestures other than press and long (REPEAT, raw DOWN / UP), and a value
    for g in [2u8, 3, 4] {
        add(format!("KEY gesture {g}"), f(CMD_KEY, &[0, 1, g, 0]));
    }
    add("KEY value".into(), f(CMD_KEY, &[0, 1, 0, 1]));
    add("KEY wrong length".into(), f(CMD_KEY, &[0, 1, 0]));
    add("KEY wake with args".into(), f(CMD_KEY, &[2, 0]));
    add("KEY hold over 10 s".into(), f(CMD_KEY, &[3, 1, 0x11, 0x27]));
    add("KEY unknown kind".into(), f(CMD_KEY, &[4]));
    // RADIO ops off the list
    let mut ops: Vec<u8> = vec![13, 14, 19, 33, 34, 0, 45, 0xFF];
    ops.extend(21..=29);
    ops.extend(36..=40);
    ops.extend(42..=44);
    for op in ops {
        add(format!("RADIO op {op}"), radio(&[op]));
        add(format!("RADIO op {op} with an arg"), radio(&[op, 1]));
        add(format!("RADIO op {op} with args"), radio(&[op, 1, 0, 0, 0]));
    }
    // the fence: only block-all
    add(
        "op 35 n=1".into(),
        radio(&[35, 0, 1, 0x58, 0x9F, 0xCB, 0x19]),
    );
    add("op 35 off".into(), radio(&[35, 0, 0]));
    add(
        "op 35 block with a frequency".into(),
        radio(&[35, 1, 1, 0x58, 0x9F, 0xCB, 0x19]),
    );
    add("op 35 short".into(), radio(&[35, 1]));
    // scan: stop and cancel only
    for c in [1u8, 2, 3, 5, 6, 7] {
        add(format!("op 20 cmd {c}"), radio(&[20, c]));
    }
    add("op 20 stop with an arg".into(), radio(&[20, 0, 0]));
    // wrong lengths and values on listed ops
    add("op 1 short".into(), radio(&[1]));
    add("op 5 short".into(), radio(&[5, 0, 0, 0]));
    add("op 4 not a bool".into(), radio(&[4, 2]));
    add("op 30 over 16".into(), radio(&[30, 17]));
    add("op 41 over 32".into(), radio(&[41, 33]));
    add("op 12 with an arg".into(), radio(&[12, 0]));
    add("op 15 past bit 24".into(), radio(&[15, 0, 0, 0, 2]));
    // op 10: which 1-3, type 0-3
    for (w, k) in [(0u8, 1u8), (4, 1), (1, 4), (3, 0xFF)] {
        add(
            format!("op 10 which {w} type {k}"),
            radio(&[10, w, k, 0x75, 0x03]),
        );
    }
    // op 31: mode 0-4 or keep, colour code 0-15 or keep, timeslot 0-2
    for (m, cc, ts) in [
        (5u8, 1u8, 1u8),
        (0xFE, 1, 1),
        (1, 16, 1),
        (1, 0xFE, 1),
        (1, 1, 3),
        (1, 1, 0xFF),
    ] {
        add(format!("op 31 {m} {cc} {ts}"), radio(&[31, m, cc, ts]));
    }
    add("RADIO empty".into(), radio(&[]));
    // PTT, and every other command
    add("PTT down".into(), f(CMD_PTT, &[1, 0xE4, 0x0C]));
    add("PTT up".into(), f(CMD_PTT, &[0, 0xE4, 0x0C]));
    for cmd in [0x01u8, 0x04, 0x05, 0x0D, 0x0E, 0x10, 0x11, 0x1A, 0x20, 0x24] {
        add(format!("cmd 0x{cmd:02X}"), f(cmd, &[0]));
    }
    for (what, frame) in &refused {
        assert!(
            !control_allowed(frame),
            "{what} must be refused: {frame:02X?}"
        );
    }
    // a good frame spoilt: bad CRC, wrong length field, not a debug frame
    let mut bad = radio(&[12]);
    *bad.last_mut().unwrap() ^= 1;
    assert!(!control_allowed(&bad));
    let mut long = radio(&[12]);
    long.insert(7, 0);
    assert!(!control_allowed(&long));
    assert!(!control_allowed(b"R\x01\x00\x00\x00\x00\x00\x10"));
    assert!(control_allowed(&radio(&[12])));
}

#[test]
fn control_allowlist_refuses_a_frame_with_a_stream_hazard() {
    // seq 0x58 then length 1: `58 01` reads as X 1
    let frame = encode(CMD_RADIO, 0x58, &[12]).unwrap();
    assert!(stream_hazard(&frame).is_some());
    assert!(!control_allowed(&frame));
}

#[test]
fn tx_allowlist_admits_only_ptt_tone_and_one_fence() {
    assert!(tx_allowed(&f(CMD_PTT, &[1, 0xE4, 0x0C])));
    assert!(tx_allowed(&f(CMD_PTT, &[0, 0x10, 0x27])));
    assert!(tx_allowed(&radio(&[33, 1])));
    assert!(tx_allowed(&radio(&[33, 0])));
    assert!(tx_allowed(&radio(&[35, 0, 1, 0x58, 0x9F, 0xCB, 0x19])));
    // the fence lifted (`live tx-fence off`): admitted on the transmit side only
    assert!(tx_allowed(&radio(&[35, 0, 0])));
    assert!(!control_allowed(&radio(&[35, 0, 0])));
    assert_eq!(TxOp::FenceOff.payload(), [35, 0, 0]);
    assert_eq!(TxOp::FenceOff.cmd(), CMD_RADIO);

    // op 23 (the 1750 Hz burst): on with 1..=10000 ms, off bare; the boundary
    assert!(tx_allowed(&radio(&[23, 1, 0x10, 0x27])));
    assert!(tx_allowed(&radio(&[23, 1, 0x88, 0x13])));
    assert!(tx_allowed(&radio(&[23, 0])));

    let refused: [(&str, Vec<u8>); 19] = [
        (
            "op 35 n=2",
            radio(&[35, 0, 2, 0x58, 0x9F, 0xCB, 0x19, 0x58, 0x9F, 0xCB, 0x19]),
        ),
        (
            "op 35 off with a frequency",
            radio(&[35, 0, 0, 0x58, 0x9F, 0xCB, 0x19]),
        ),
        ("op 35 block", radio(&[35, 1, 0])),
        ("op 35 n=1 short", radio(&[35, 0, 1, 0x58, 0x9F, 0xCB])),
        ("op 33 not a bool", radio(&[33, 2])),
        ("PTT over 10 s", f(CMD_PTT, &[1, 0x11, 0x27])),
        ("PTT max 0", f(CMD_PTT, &[1, 0, 0])),
        ("PTT no max", f(CMD_PTT, &[1])),
        ("PTT not a bool", f(CMD_PTT, &[2, 0xE4, 0x0C])),
        ("KEY", f(CMD_KEY, &[0, 1, 0, 0])),
        ("KEY PTT", f(CMD_KEY, &[0, 19, 3, 0])),
        ("op 23 burst", radio(&[23, 1])),
        ("op 23 on 0 ms", radio(&[23, 1, 0, 0])),
        ("op 23 on 10001 ms", radio(&[23, 1, 0x11, 0x27])),
        ("op 23 off with one trailing byte", radio(&[23, 0, 0])),
        ("op 23 off with trailing bytes", radio(&[23, 0, 0, 0])),
        ("op 23 off with a max_ms", radio(&[23, 0, 0x88, 0x13])),
        ("op 23 on byte not 0/1", radio(&[23, 2, 0x88, 0x13])),
        ("a control op", radio(&[12])),
    ];
    for (what, frame) in &refused {
        assert!(!tx_allowed(frame), "{what} must be refused");
    }
}

/// Every payload the guards build, with a sample of their arguments.
fn every_encoder() -> Vec<(u8, Vec<u8>)> {
    let mut v = Vec::new();
    for a in [KeyAction::Up, KeyAction::Down, KeyAction::Back] {
        for g in [Gesture::Press, Gesture::Long] {
            v.push((CMD_KEY, Key::Gesture(a, g).payload()));
        }
        for ms in [1u16, 80, 720, 0x0658, 0x2643, 10_000] {
            v.push((CMD_KEY, Key::Hold(a, ms).payload()));
        }
    }
    v.push((CMD_KEY, Key::Wake.payload()));
    let ops = [
        RadioOp::ChannelStep(1),
        RadioOp::ChannelStep(-1),
        RadioOp::ZonePos(0),
        RadioOp::ZonePos(0x58),
        RadioOp::Zone(0x43),
        RadioOp::Vfo(false),
        RadioOp::VfoSet(432_775_000),
        RadioOp::VfoStep(-1),
        RadioOp::Power(-1),
        RadioOp::Squelch(1),
        RadioOp::Bandwidth { wide: true },
        RadioOp::Tone {
            which: 1,
            kind: 2,
            value: 23,
        },
        RadioOp::Monitor(true),
        RadioOp::ClearTemporary,
        RadioOp::DmrTarget {
            id: 2_350_000,
            private: false,
        },
        RadioOp::DmrContact(1),
        RadioOp::DmrCallBack,
        RadioOp::DmrTargetClear,
        RadioOp::Scan(ScanStop::Stop),
        RadioOp::Scan(ScanStop::Cancel),
        RadioOp::Volume(8),
        RadioOp::Mode {
            mode: 0,
            cc: 1,
            ts: 2,
        },
        RadioOp::VfoCopy,
        RadioOp::VoiceCapture(0),
        RadioOp::FenceBlock,
    ];
    v.extend(ops.iter().map(|o| (CMD_RADIO, o.encode())));
    for op in [
        TxOp::Ptt {
            down: true,
            max_ms: 3300,
        },
        TxOp::Ptt {
            down: false,
            max_ms: 10_000,
        },
        TxOp::TestTone(true),
        TxOp::TestTone(false),
        TxOp::ToneBurst {
            on: true,
            max_ms: 5000,
        },
        TxOp::ToneBurst {
            on: false,
            max_ms: 0,
        },
        TxOp::FenceOne(432_775_000),
        TxOp::FenceOne(145_500_000),
    ] {
        v.push((op.cmd(), op.payload()));
    }
    v
}

#[test]
fn every_frame_is_hazard_free() {
    for (cmd, payload) in every_encoder() {
        for hint in 0..=255u8 {
            let (seq, frame) = debug_frame(cmd, &payload, hint).unwrap();
            assert_eq!(frame, encode(cmd, seq, &payload).unwrap());
            assert!(
                stream_hazard(&frame).is_none(),
                "cmd {cmd:02X} {payload:02X?} seq {seq:02X}"
            );
            assert!(
                control_allowed(&frame) || tx_allowed(&frame),
                "cmd {cmd:02X} {payload:02X?} is on neither list"
            );
        }
    }
    // the hint is taken when it is clean, and stepped past when it is not
    assert_eq!(debug_frame(CMD_RADIO, &[12], 0x41).unwrap().0, 0x41);
    assert_ne!(debug_frame(CMD_RADIO, &[12], 0x58).unwrap().0, 0x58);
}

#[test]
fn a_payload_that_holds_a_hazard_has_no_frame() {
    // 0x1A015800 = 436.29568 MHz: little endian `00 58 01 1A`, an `X 1` whatever the seq
    let hz = u32::from_le_bytes([0x00, 0x58, 0x01, 0x1A]);
    let e = debug_frame(CMD_RADIO, &TxOp::FenceOne(hz).payload(), 0x41).unwrap_err();
    assert!(matches!(e, LiveError::StreamHazard { .. }), "{e:?}");
    let hz = u32::from_le_bytes([0x10, 0x43, 0x06, 0x1A]);
    assert!(debug_frame(CMD_RADIO, &TxOp::FenceOne(hz).payload(), 0).is_err());
    // a 344 ms (0x0158) or 1603 ms (0x0643) hold: `58 01` / `43 06` in the argument
    for ms in [0x0158u16, 0x0643] {
        let e = debug_frame(CMD_KEY, &Key::Hold(KeyAction::Up, ms).payload(), 0x41).unwrap_err();
        assert!(matches!(e, LiveError::StreamHazard { .. }), "{ms}: {e:?}");
    }
}

// The frame-level check the guard applies on every send (the guard itself: `guards::tx_guard_*` below).
#[test]
fn tx_ops_outside_the_firmware_caps_are_off_the_list() {
    let over = TxOp::Ptt {
        down: true,
        max_ms: 10_001,
    };
    let (_, frame) = debug_frame(over.cmd(), &over.payload(), 0x41).unwrap();
    assert!(!tx_allowed(&frame));
}

#[test]
fn op_10_and_31_admit_their_whole_ranges() {
    for w in 1..=3u8 {
        for k in 0..=3u8 {
            assert!(control_allowed(&radio(&[10, w, k, 0x75, 0x03])), "{w} {k}");
        }
    }
    for m in [0u8, 1, 2, 3, 4, 0xFF] {
        for cc in [0u8, 15, 0xFF] {
            for ts in 0..=2u8 {
                assert!(control_allowed(&radio(&[31, m, cc, ts])), "{m} {cc} {ts}");
            }
        }
    }
}

/// PTT up must never be refused before it is sent: the oracle's `ptt(False)` bytes, on the transmit list, with a
/// hazard-free frame from every seq hint.
#[test]
fn release_is_always_sendable() {
    let r = TxOp::release();
    assert_eq!(r.cmd(), CMD_PTT);
    assert_eq!(r.payload(), [0x00, 0x10, 0x27]);
    for hint in 0..=255u8 {
        let (seq, frame) = debug_frame(r.cmd(), &r.payload(), hint).unwrap();
        assert!(
            stream_hazard(&frame).is_none(),
            "hint {hint:02X} seq {seq:02X}"
        );
        assert!(tx_allowed(&frame), "hint {hint:02X}");
    }
}

#[cfg(feature = "test-util")]
mod guards {
    use super::*;
    use dm32_proto::guard::{MIN_WRITE_GAP, ReadOnlyGuard};
    use dm32_proto::live::{ControlGuard, TxGuard};
    use dm32_proto::session::LinkError;
    use dm32_proto::testutil::{ScriptedTransport, TestGates};
    use dm32_proto::transport::Transport;
    use std::time::Duration;

    const FIRST_SEQ: u8 = 0x41;

    /// The frame the guard sends for `payload` with seq hint `hint`, and its OK reply carrying `body`.
    fn exchange(cmd: u8, payload: &[u8], hint: u8, body: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let (seq, frame) = debug_frame(cmd, payload, hint).unwrap();
        let mut r = vec![0];
        r.extend_from_slice(body);
        (frame, encode(cmd | 0x80, seq, &r).unwrap())
    }

    fn guard(t: ScriptedTransport) -> ControlGuard<ScriptedTransport> {
        ControlGuard::new_for_test(ReadOnlyGuard::new(t), TestGates)
            .with_reply_timeout(Duration::from_millis(50))
    }

    #[test]
    fn control_guard_refuses_without_sending() {
        let mut g = guard(ScriptedTransport::new());
        // a typed op outside the allowlist's values
        let e = g.radio(RadioOp::VoiceCapture(33)).unwrap_err();
        assert!(matches!(e, LiveError::Refused { .. }), "{e:?}");
        let e = g.radio(RadioOp::Volume(17)).unwrap_err();
        assert!(matches!(e, LiveError::Refused { .. }), "{e:?}");
        let e = g.hold(KeyAction::Up, 10_001).unwrap_err();
        assert!(matches!(e, LiveError::Refused { .. }), "{e:?}");
        // raw frames: the control and transmit commands never go through the read path
        for frame in [
            f(CMD_KEY, &[0, 1, 0, 0]),
            f(CMD_KEY, &[1, 0, 0, 0, 0, 0xE8, 0x03]),
            f(CMD_PTT, &[1, 0xE4, 0x0C]),
            radio(&[35, 1, 0]),
            radio(&[33, 1]),
        ] {
            let e = g.write_all(&frame).unwrap_err();
            assert_eq!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied,
                "{frame:02X?}"
            );
        }
        assert!(
            g.transport().written().is_empty(),
            "{:02X?}",
            g.transport().written()
        );
    }

    #[test]
    fn a_typed_op_refused_for_a_stream_hazard_sends_nothing() {
        let mut g = guard(ScriptedTransport::new());
        // 344 ms is 0x0158: `58 01` (X 1) in the argument, whatever the seq
        let e = g.hold(KeyAction::Up, 0x0158).unwrap_err();
        assert!(matches!(e, LiveError::StreamHazard { .. }), "{e:?}");
        let e = g.hold(KeyAction::Back, 0x0643).unwrap_err();
        assert!(matches!(e, LiveError::StreamHazard { .. }), "{e:?}");
        assert!(
            g.transport().written().is_empty(),
            "{:02X?}",
            g.transport().written()
        );
    }

    #[test]
    fn a_dmr_target_over_24_bits_is_refused() {
        let mut g = guard(ScriptedTransport::new());
        for id in [1u32 << 24, u32::MAX] {
            let e = g
                .radio(RadioOp::DmrTarget { id, private: false })
                .unwrap_err();
            assert!(matches!(e, LiveError::Refused { .. }), "{id}: {e:?}");
        }
        // the largest 24-bit ID is on the list
        assert!(control_allowed(&radio(
            &RadioOp::DmrTarget {
                id: 0xFF_FFFF,
                private: true
            }
            .encode()
        )));
        assert!(
            g.transport().written().is_empty(),
            "{:02X?}",
            g.transport().written()
        );
    }

    #[test]
    fn control_guard_sends_the_chosen_frame_and_reads_the_reply() {
        let mut t = ScriptedTransport::new();
        let (k, kr) = exchange(CMD_KEY, &[0, 1, 0, 0], FIRST_SEQ, &[]);
        let (b, br) = exchange(CMD_RADIO, &[35, 1, 0], FIRST_SEQ + 1, &[]);
        let (r, rr) = exchange(CMD_RADIO, &[12], FIRST_SEQ + 2, &[]);
        t.on(&k, &kr).on(&b, &br).on(&r, &rr);
        let mut g = guard(t);
        g.key(KeyAction::Up, Gesture::Press).unwrap();
        g.block_fence().unwrap();
        g.radio(RadioOp::ClearTemporary).unwrap();
        assert_eq!(g.transport().written(), [k, b, r]);
        // and the guard waits out the gap between frames
        let at = g.transport().write_times().to_vec();
        for w in at.windows(2) {
            assert!(w[1] - w[0] >= MIN_WRITE_GAP, "{:?}", w[1] - w[0]);
        }
    }

    #[test]
    fn a_status_from_the_radio_is_an_error() {
        let mut t = ScriptedTransport::new();
        let (k, _) = exchange(CMD_KEY, &[0, 2, 0, 0], FIRST_SEQ, &[]);
        let seq = debug_frame(CMD_KEY, &[0, 2, 0, 0], FIRST_SEQ).unwrap().0;
        t.on(&k, &encode(CMD_KEY | 0x80, seq, &[3]).unwrap()); // busy
        let mut g = guard(t);
        let e = g.key(KeyAction::Down, Gesture::Press).unwrap_err();
        assert!(
            matches!(e, LiveError::Link(LinkError::Status { .. })),
            "{e:?}"
        );
    }

    #[test]
    fn control_guard_passes_reads() {
        let mut t = ScriptedTransport::new();
        let view = encode(0x09, 1, &[0]).unwrap();
        t.on(&view, &[0xAA]);
        let mut g = guard(t);
        g.write_all(&view).unwrap();
        let mut buf = [0u8; 4];
        assert_eq!(g.read(&mut buf, Duration::from_millis(10)).unwrap(), 1);
        assert_eq!(g.transport().written(), [view]);
    }

    fn tx(t: ScriptedTransport) -> TxGuard<ScriptedTransport> {
        TxGuard::new_for_test(guard(t), TestGates)
    }

    /// Task 1's deferred check, through a real `TxGuard`: `ptt(false, 0)` (an error path's "PTT up, whatever")
    /// sends exactly the release frame, `[0x00, 0x10, 0x27]`, and nothing else.
    #[test]
    fn tx_guard_ptt_up_with_max_0_sends_the_release_frame() {
        let mut t = ScriptedTransport::new();
        let (rel, rr) = exchange(CMD_PTT, &[0x00, 0x10, 0x27], FIRST_SEQ, &[0x10, 0x27]);
        t.on(&rel, &rr);
        let mut g = tx(t);
        assert_eq!(g.ptt(false, 0).unwrap(), 10_000);
        let c = g.into_control();
        assert_eq!(c.transport().written(), [rel]);
    }

    #[test]
    fn tx_guard_lifts_and_blocks_the_fence() {
        let mut t = ScriptedTransport::new();
        let (off, offr) = exchange(CMD_RADIO, &[35, 0, 0], FIRST_SEQ, &[]);
        let (blk, blkr) = exchange(CMD_RADIO, &[35, 1, 0], FIRST_SEQ + 1, &[]);
        let (rel, rr) = exchange(CMD_PTT, &[0x00, 0x10, 0x27], FIRST_SEQ + 2, &[0x10, 0x27]);
        t.on(&off, &offr).on(&blk, &blkr).on(&rel, &rr);
        let mut g = tx(t);
        g.fence_off().unwrap();
        g.block_fence().unwrap();
        g.release().unwrap();
        assert_eq!(g.into_control().transport().written(), [off, blk, rel]);
    }

    /// The fence block needs no permit and sends exactly `[35, 1, 0]`: the scripted radio answers only that frame.
    #[test]
    fn block_all_through_the_read_only_guard() {
        use dm32_proto::live::block_all;
        let mut t = ScriptedTransport::new();
        let (b, br) = exchange(CMD_RADIO, &[35, 1, 0], FIRST_SEQ, &[]);
        t.on(&b, &br);
        let mut port = ReadOnlyGuard::new(t);
        block_all(&mut port, Duration::from_millis(50)).unwrap();
        // and with no answer it says so
        let mut silent = ReadOnlyGuard::new(ScriptedTransport::new());
        let e = block_all(&mut silent, Duration::from_millis(20)).unwrap_err();
        assert!(
            matches!(e, LiveError::Link(LinkError::Timeout { .. })),
            "{e:?}"
        );
    }
}
