//! Typed GET_VIEW sections. Texts are literal, built from the keys and value syntax in debuglink.md 3.7 and the
//! firmware's view source; none is a capture from a radio.
#![cfg(feature = "test-util")]
mod common;
use common::reply;
use dm32_proto::debuglink::encode;
use dm32_proto::session::LinkError;
use dm32_proto::testutil::ScriptedTransport;
use dm32_proto::view::*;
use std::time::Duration;

const T: Duration = Duration::from_millis(100);

fn sec(text: &str) -> Section {
    parse_section(text).unwrap()
}

const CORE_BLOCK: &str = "section=core\nview=5\nstate=idle\ntx_deny=none\ncan_tx=1\ntxlim=block\ntxlim.n=0\ntxlim.refused=2\ntxlim.last_hz=432775000\nmode=dmr\nam=0\n";

#[test]
fn core_fence_parses() {
    let c = parse_core(&sec(CORE_BLOCK)).unwrap();
    assert_eq!(c.fence, Fence::BlockAll);
    assert_eq!(c.state, "idle");
    assert!(c.can_tx);
    assert_eq!(c.tx_deny, None);
    assert_eq!(c.refused, 2);
    assert_eq!(c.mode, "dmr");
    assert_eq!(c.last_hz, 432_775_000);

    let off = "section=core\nstate=idle\ntx_deny=none\ncan_tx=1\ntxlim=off\ntxlim.n=0\ntxlim.refused=0\ntxlim.last_hz=0\nmode=fm\n";
    assert_eq!(parse_core(&sec(off)).unwrap().fence, Fence::Off);

    // `txlim=list` carries only a count: the view never prints the frequencies.
    let list = "section=core\nstate=tx\ntx_deny=rx_only\ncan_tx=0\ntxlim=list\ntxlim.n=1\ntxlim.refused=0\ntxlim.last_hz=0\nmode=dmr\n";
    let c = parse_core(&sec(list)).unwrap();
    assert_eq!(c.fence, Fence::List(1));
    assert_eq!(c.tx_deny.as_deref(), Some("rx_only"));
    assert_eq!(c.state, "tx");
}

#[test]
fn core_unknown_fence_word_is_an_error_not_off() {
    let bad = CORE_BLOCK.replace("txlim=block", "txlim=blokc");
    assert!(matches!(
        parse_core(&sec(&bad)),
        Err(ViewError::BadValue { key: "txlim", .. })
    ));
    let none = CORE_BLOCK.replace("txlim=block\n", "");
    assert!(matches!(
        parse_core(&sec(&none)),
        Err(ViewError::Missing { key: "txlim", .. })
    ));
}

#[test]
fn call_idle_is_none() {
    // Idle: the firmware still prints call.* (stale src/dst from the last call, call.ms 0).
    let idle = "section=dmr_call\ncall.src=3100001\ncall.dst=9\ncall.group=1\ncall.rssi_dbm=-90\ncall.ms=0\nlast.src=3100001\nlast.dst=9\nlast.group=1\nlast.ms=123456\n";
    let v = parse_dmr_call(&sec(idle)).unwrap();
    assert_eq!(v.call, None);
    // last.ms is a timestamp, kept as such.
    assert_eq!(v.last.unwrap().heard_at_ms, 123_456);
    // No DMR in the build: `dmr.built=0` only. In a DMR build a missing call.ms / last.ms is damage, not idle.
    let cut = "section=dmr_call\ncall.src=1\ncall.dst=2\ncall.group=1\ntruncated=1\n";
    assert!(matches!(
        parse_dmr_call(&sec(cut)),
        Err(ViewError::Missing {
            key: "call.ms",
            truncated: true,
            ..
        })
    ));
    let no_last = "section=dmr_call\ncall.ms=0\ntruncated=1\n";
    assert!(matches!(
        parse_dmr_call(&sec(no_last)),
        Err(ViewError::Missing {
            key: "last.ms",
            truncated: true,
            ..
        })
    ));
    let none = parse_dmr_call(&sec("section=dmr_call\ndmr.built=0\n")).unwrap();
    assert_eq!(none.call, None);
    assert_eq!(none.last, None);
}

#[test]
fn call_active_parses() {
    let t = "section=dmr_call\ncall.src=3100001\ncall.dst=9\ncall.group=1\ncall.rssi_dbm=-87\ncall.ms=1500\nlast.src=0\nlast.dst=0\nlast.group=0\nlast.ms=0\n";
    let v = parse_dmr_call(&sec(t)).unwrap();
    assert_eq!(
        v.call,
        Some(Call {
            src: 3_100_001,
            dst: 9,
            group: true,
            ms: 1500,
            rssi_dbm: Some(-87)
        })
    );
    assert_eq!(v.last, None);
    let no_level = t.replace("call.rssi_dbm=-87", "call.rssi_dbm=0");
    assert_eq!(
        parse_dmr_call(&sec(&no_level))
            .unwrap()
            .call
            .unwrap()
            .rssi_dbm,
        None
    );
}

#[test]
fn own_tx_is_distinguishable_from_a_played_echo() {
    // Key-up: the firmware zeroes the caller and sets src = own id, so call.* shows OUR transmission.
    let dmr = "section=dmr\ndmr.built=1\ndmr.state=tx\ndmr.phase=tx_voice\ndmr.own_id=3100001\ndmr.target_id=9\ndmr.target_private=0\n";
    let own = parse_dmr(&sec(dmr)).unwrap().own_id;
    let tx = "section=dmr_call\ncall.src=3100001\ncall.dst=9\ncall.group=1\ncall.rssi_dbm=0\ncall.ms=2100\nlast.src=0\nlast.dst=0\nlast.group=0\nlast.ms=0\n";
    let v = parse_dmr_call(&sec(tx)).unwrap();
    let c = v.call.expect("our own TX runs call.ms");
    assert!(c.is_from(own), "own transmission, not an echo");
    assert_eq!(
        v.last, None,
        "nothing played yet: last.* is untouched by our TX"
    );
    // The echo: a played call from the repeater/parrot ended; last.* now names it, call.* is idle again.
    let echo = "section=dmr_call\ncall.src=3100001\ncall.dst=9\ncall.group=1\ncall.rssi_dbm=-80\ncall.ms=0\nlast.src=4000\nlast.dst=9\nlast.group=1\nlast.ms=98765\n";
    let v = parse_dmr_call(&sec(echo)).unwrap();
    assert_eq!(v.call, None);
    let l = v.last.unwrap();
    assert!(l.src != own && l.heard_at_ms == 98_765);
}

#[test]
fn link_screen_home() {
    let t =
        "section=link\nuptime_ms=123456\nui.screen=home\nui.depth=0\ninput.injected=0x00000000\n";
    let l = parse_link(&sec(t)).unwrap();
    assert_eq!(l.screen, "home");
    assert_eq!(l.uptime_ms, 123_456);
    assert_eq!(l.injected, 0);
    let held = t.replace("0x00000000", "0x00040000");
    assert_eq!(parse_link(&sec(&held)).unwrap().injected, 0x40000);
    // The firmware prints a u32 that wraps at ~49.7 days (a wrap reads as a restart); anything wider is garbled.
    let max = t.replace("123456", "4294967295");
    assert_eq!(
        parse_link(&sec(&max)).unwrap().uptime_ms,
        u64::from(u32::MAX)
    );
    assert!(parse_link(&sec(&t.replace("123456", "5000000000"))).is_err());
}

#[test]
fn unknown_keys_ignored() {
    let t = format!("{CORE_BLOCK}future.key=whatever\nanother=\n");
    assert!(parse_core(&sec(&t)).is_ok());
    let s = sec(&t);
    assert_eq!(s.get("future.key"), Some("whatever"));
    assert_eq!(s.name, "core");
}

#[test]
fn truncated_flagged() {
    let s = sec("section=aprs\naprs.built=1\naprs.rf_active=0\ntruncated=1\n");
    assert!(s.truncated);
    // A key the cut-off section lost is an error that says so, not a default.
    match parse_pending_aprs(&s) {
        Err(ViewError::Missing {
            key: "aprs.msg_pending",
            truncated: true,
            ..
        }) => {}
        other => panic!("{other:?}"),
    }
    assert!(!sec("section=core\nview=5\n").truncated);
    assert!(matches!(
        parse_section("view=5\n"),
        Err(ViewError::NoSectionName)
    ));
}

#[test]
fn pending_any() {
    assert!(!Pending::default().any());
    for p in [
        Pending {
            data: true,
            ..Default::default()
        },
        Pending {
            emergency: true,
            ..Default::default()
        },
        Pending {
            aprs: true,
            ..Default::default()
        },
        Pending {
            roam: true,
            ..Default::default()
        },
    ] {
        assert!(p.any());
    }
}

#[test]
fn pending_data() {
    let idle = "section=dmr_data\ndata.built=1\ndata.busy=0\ndata.sms_state=idle\ndata.signal_state=ok\ndata.signal_kind=none\ndata.ars_state=registered\n";
    assert!(!parse_pending_data(&sec(idle)).unwrap());
    assert!(parse_pending_data(&sec(&idle.replace("data.busy=0", "data.busy=1"))).unwrap());
    assert!(parse_pending_data(&sec(&idle.replace("sms_state=idle", "sms_state=queued"))).unwrap());
    assert!(
        parse_pending_data(&sec(
            &idle.replace("signal_state=ok", "signal_state=sending")
        ))
        .unwrap()
    );
    assert!(parse_pending_data(&sec(&idle.replace("registered", "registering"))).unwrap());
    assert!(!parse_pending_data(&sec("section=dmr_data\ndata.built=0\n")).unwrap());
    // An absent .built is a damaged reply, not "not built".
    assert!(matches!(
        parse_pending_data(&sec("section=dmr_data\n")),
        Err(ViewError::Missing {
            key: "data.built",
            ..
        })
    ));
}

#[test]
fn pending_emergency_aprs_roam() {
    let em = "section=dmr_ext\nem.built=1\nem.state=idle\nem.serial=0\n";
    assert!(!parse_pending_emergency(&sec(em)).unwrap());
    for st in ["alarm", "hot_mic", "active", "failed", "bogus"] {
        assert!(parse_pending_emergency(&sec(&em.replace("=idle", &format!("={st}")))).unwrap());
    }
    assert!(!parse_pending_emergency(&sec("section=dmr_ext\nem.built=0\n")).unwrap());

    let ap = "section=aprs\naprs.built=1\naprs.rf_active=0\naprs.msg_pending=0\n";
    assert!(!parse_pending_aprs(&sec(ap)).unwrap());
    assert!(parse_pending_aprs(&sec(&ap.replace("rf_active=0", "rf_active=1"))).unwrap());
    assert!(parse_pending_aprs(&sec(&ap.replace("msg_pending=0", "msg_pending=2"))).unwrap());
    assert!(!parse_pending_aprs(&sec("section=aprs\naprs.built=0\n")).unwrap());

    let ro = "section=roam\nroam.built=1\nroam.state=watch\nroam.pending=none\n";
    assert!(!parse_pending_roam(&sec(ro)).unwrap());
    for st in ["search", "survey", "bogus"] {
        assert!(parse_pending_roam(&sec(&ro.replace("=watch", &format!("={st}")))).unwrap());
    }
    assert!(parse_pending_roam(&sec(&ro.replace("pending=none", "pending=weak"))).unwrap());
    assert!(!parse_pending_roam(&sec("section=roam\nroam.built=0\n")).unwrap());
    for (r, k) in [
        (
            parse_pending_emergency(&sec("section=dmr_ext\n")),
            "em.built",
        ),
        (parse_pending_aprs(&sec("section=aprs\n")), "aprs.built"),
        (parse_pending_roam(&sec("section=roam\n")), "roam.built"),
    ] {
        assert!(
            matches!(r, Err(ViewError::Missing { key, .. }) if key == k),
            "{k}"
        );
    }
}

#[test]
fn stats_and_features() {
    let st = "section=dmr_stats\ncall.rx_calls=7\ncall.rx_calls_played=5\nvoice.rx_calls=7\n";
    let s = parse_dmr_stats(&sec(st)).unwrap();
    assert_eq!((s.rx_calls, s.rx_calls_played), (7, 5));

    let feats: Vec<String> = ["FM", "DMR", "USB"].map(String::from).to_vec();
    let f = parse_features(&feats, true, &sec("section=voice_cap\nvcap.built=0\n")).unwrap();
    assert!(f.test_tone && !f.voice_capture && f.tone_burst);
    let f = parse_features(&feats, false, &sec("section=voice_cap\nvcap.built=0\n")).unwrap();
    assert!(!f.tone_burst);
    let f = parse_features(
        &feats[..1],
        false,
        &sec("section=voice_cap\nvcap.built=1\nvcap.want=0\nvcap.count=0\nvcap.frames=\n"),
    )
    .unwrap();
    assert!(!f.test_tone && f.voice_capture);
}

/// A scripted GET_VIEW exchange: status 0, firmware ms (u32), next (u8), text.
fn view_reply(seq: u8, text: &str) -> Vec<u8> {
    let mut p = vec![0u8, 0x10, 0, 0, 0, 0xFF];
    p.extend_from_slice(text.as_bytes());
    reply(0x89, seq, &p)
}

#[test]
fn read_through_transport_and_wrong_section() {
    let mut t = ScriptedTransport::new();
    t.on(
        &encode(0x09, 0x41, &[0]).unwrap(),
        &view_reply(0x41, CORE_BLOCK),
    );
    assert_eq!(read_core(&mut t, T).unwrap().fence, Fence::BlockAll);

    // The radio answers section 0 with another section: refused, not parsed.
    let mut t = ScriptedTransport::new();
    t.on(
        &encode(0x09, 0x41, &[0]).unwrap(),
        &view_reply(0x41, "section=link\nuptime_ms=1\n"),
    );
    assert!(matches!(
        read_core(&mut t, T),
        Err(ViewError::WrongSection { want: "core", .. })
    ));

    // No reply: a link error, not a default.
    let mut t = ScriptedTransport::new();
    assert!(matches!(
        read_link(&mut t, T),
        Err(ViewError::Link(LinkError::Timeout { cmd: 0x09 }))
    ));
}

/// The radio's own timed transmissions (an APRS beacon, a DMR ARS registration): when the next one is due, so an
/// on-air test can refuse to open the fence when one would fall inside its window.
#[test]
fn tx_timers_parse() {
    let ap = "section=aprs\naprs.built=1\naprs.next_s=12\naprs.rf_active=0\naprs.msg_pending=0\n";
    assert_eq!(parse_aprs_next_s(&sec(ap)).unwrap(), Some(12));
    assert_eq!(
        parse_aprs_next_s(&sec(&ap.replace("next_s=12", "next_s=-1"))).unwrap(),
        None
    );
    assert_eq!(
        parse_aprs_next_s(&sec(&ap.replace("next_s=12", "next_s=0"))).unwrap(),
        Some(0)
    );
    assert_eq!(
        parse_aprs_next_s(&sec("section=aprs\naprs.built=0\n")).unwrap(),
        None
    );
    assert!(matches!(
        parse_aprs_next_s(&sec(&ap.replace("aprs.next_s=12\n", ""))),
        Err(ViewError::Missing {
            key: "aprs.next_s",
            ..
        })
    ));
    assert!(matches!(
        parse_aprs_next_s(&sec(&ap.replace("next_s=12", "next_s=soon"))),
        Err(ViewError::BadValue { .. })
    ));

    let d = "section=dmr_data\ndata.built=1\ndata.busy=0\ndata.ars_state=registered\ndata.ars_next_ms=65000\n";
    assert_eq!(parse_ars_next_ms(&sec(d)).unwrap(), Some(65_000));
    assert_eq!(
        parse_ars_next_ms(&sec(&d.replace("next_ms=65000", "next_ms=0"))).unwrap(),
        None
    );
    assert_eq!(
        parse_ars_next_ms(&sec("section=dmr_data\ndata.built=0\n")).unwrap(),
        None
    );
    assert!(matches!(
        parse_ars_next_ms(&sec(&d.replace("data.ars_next_ms=65000\n", ""))),
        Err(ViewError::Missing {
            key: "data.ars_next_ms",
            ..
        })
    ));
}

#[test]
fn core_last_hz_is_required() {
    let no = CORE_BLOCK.replace("txlim.last_hz=432775000\n", "");
    assert!(matches!(
        parse_core(&sec(&no)),
        Err(ViewError::Missing {
            key: "txlim.last_hz",
            ..
        })
    ));
}
