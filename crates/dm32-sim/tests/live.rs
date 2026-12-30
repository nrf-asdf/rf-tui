//! The simulator's live side: KEY, PTT and RADIO over the debug link, the TX fence, the call views and a parrot.
//! Every view is read back through `dm32_proto::view`'s parsers, so what the sim renders is what the host reads.
//! The codeplug is the synthetic conformance corpus (never a real one): zone 0 "Local FM" (channels 1-6, FM), zone 1
//! "Digital" (7 "DMR TS1" to TG91 group, 8 "DMR TS2" to a private contact, ...), own ID 9990001.

use std::time::Duration;

use dm32_codeplug::fields::Tone;
use dm32_proto::debuglink::{Decoder, encode};
use dm32_proto::transport::Transport;
use dm32_proto::view::{self, Fence as ViewFence, read_section};
use dm32_sim::{Fence, LiveVfo, Parrot, Pending, SimConfig, SimHandle, SimRadio, TxTones};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const T: Duration = Duration::from_millis(200);
const OWN_ID: u32 = 9_990_001;

const KEY: u8 = 0x06;
const PTT: u8 = 0x07;
const RADIO: u8 = 0x0A;

const OK: u8 = 0;
const BUSY: u8 = 3;

fn radio() -> (SimRadio, SimHandle) {
    let r = SimRadio::new(SimConfig::firmware_dm32().with_codeplug(CORPUS));
    let h = r.handle();
    (r, h)
}

/// One debug request; the reply's status and the bytes after it.
fn req(r: &mut SimRadio, cmd: u8, payload: &[u8]) -> (u8, Vec<u8>) {
    r.write_all(&encode(cmd, 0x41, payload).unwrap()).unwrap();
    let mut d = Decoder::new();
    let mut buf = [0u8; 2048];
    loop {
        let n = r.read(&mut buf, T).unwrap();
        assert!(n > 0, "no reply to 0x{cmd:02X}");
        d.feed(&buf[..n]);
        if let Some(f) = d.next_frame() {
            let f = f.expect("a valid frame");
            assert_eq!(f.cmd, cmd | 0x80);
            return (f.payload[0], f.payload[1..].to_vec());
        }
    }
}

/// A RADIO op, after the firmware's 20 ms gap since the last one.
fn op(r: &mut SimRadio, h: &SimHandle, p: &[u8]) -> u8 {
    h.advance(25);
    req(r, RADIO, p).0
}

fn ptt(r: &mut SimRadio, down: bool, max_ms: u16) -> (u8, u16) {
    let mut p = vec![u8::from(down)];
    p.extend_from_slice(&max_ms.to_le_bytes());
    let (st, rest) = req(r, PTT, &p);
    (st, u16::from_le_bytes([rest[0], rest[1]]))
}

fn fence_block(r: &mut SimRadio, h: &SimHandle) {
    assert_eq!(op(r, h, &[35, 1, 0]), OK);
}

fn fence_one(r: &mut SimRadio, h: &SimHandle, hz: u32) {
    let mut p = vec![35, 0, 1];
    p.extend_from_slice(&hz.to_le_bytes());
    assert_eq!(op(r, h, &p), OK);
}

fn core(r: &mut SimRadio) -> view::Core {
    view::read_core(r, T).unwrap()
}

fn core_key(r: &mut SimRadio, k: &str) -> String {
    read_section(r, T, view::SECTION_CORE, "core")
        .unwrap()
        .get(k)
        .unwrap_or_else(|| panic!("core has {k}"))
        .to_string()
}

/// Zone 1 "Digital", position 0: channel 7 "DMR TS1", TG91 group.
fn to_dmr(r: &mut SimRadio, h: &SimHandle) {
    assert_eq!(op(r, h, &[3, 1, 0]), OK);
    assert_eq!(h.channel(), 7);
    assert_eq!(view::read_channel(r, T).unwrap().mode, "dmr");
}

#[test]
fn ptt_with_block_fence_is_refused_and_counted() {
    let (mut r, h) = radio();
    assert_eq!(
        core(&mut r).fence,
        ViewFence::Off,
        "a start leaves the fence off"
    );
    fence_block(&mut r, &h);
    assert_eq!(core(&mut r).fence, ViewFence::BlockAll);
    assert_eq!(
        h.fence(),
        Fence {
            block: true,
            hz: vec![]
        }
    );

    // the PTT command itself is taken (OK, with the time-out applied); the radio core refuses the keying
    assert_eq!(ptt(&mut r, true, 3000), (OK, 3000));
    assert!(h.ptt_down());
    assert!(h.tx_log().is_empty(), "nothing went on air");
    assert_eq!(h.refused_tx(), 1);
    let c = core(&mut r);
    assert_eq!(c.state, "tx_denied");
    assert_eq!(c.tx_deny.as_deref(), Some("inhibit"));
    assert_eq!(c.refused, 1);
    assert_eq!(core_key(&mut r, "txlim.last_hz"), "146520000");

    // a held PTT is one keying; release, and press again: counted again
    assert_eq!(ptt(&mut r, false, 10000), (OK, 10000));
    assert_eq!(core(&mut r).state, "idle");
    assert_eq!(ptt(&mut r, true, 0), (OK, 10000), "0 means the 10 s cap");
    assert_eq!(h.refused_tx(), 2);
    assert!(h.tx_log().is_empty());
}

#[test]
fn ptt_times_out_at_max_ms() {
    let (mut r, h) = radio();
    assert_eq!(ptt(&mut r, true, 1000), (OK, 1000));
    assert!(h.ptt_down());
    assert_eq!(core(&mut r).state, "tx");
    h.advance(700);
    // down again while held re-arms the time-out
    assert_eq!(ptt(&mut r, true, 1000), (OK, 1000));
    h.advance(900);
    assert!(
        h.ptt_down(),
        "re-armed: still held 1600 ms after the first down"
    );
    h.advance(200);
    assert!(!h.ptt_down(), "released by the time-out, no up sent");
    assert_eq!(core(&mut r).state, "idle");
    let log = h.tx_log();
    assert_eq!(log.len(), 1, "one keying: {log:?}");
    assert_eq!(log[0].hz, 146_520_000);
    assert!((1700..1900).contains(&log[0].ms), "{log:?}");
    // over the cap is the cap
    assert_eq!(ptt(&mut r, true, 60000), (OK, 10000));
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
}

#[test]
fn fence_one_freq_allows_only_that_freq() {
    let (mut r, h) = radio();
    fence_one(&mut r, &h, 146_520_000);
    assert_eq!(core(&mut r).fence, ViewFence::List(1));
    assert_eq!(
        h.fence().hz,
        vec![146_520_000],
        "the sim keeps the list the view does not show"
    );

    assert_eq!(ptt(&mut r, true, 2000).0, OK);
    h.advance(300);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    // next channel: CTCSS Rpt, TX 147.600
    assert_eq!(op(&mut r, &h, &[1, 1]), OK);
    assert_eq!(h.channel(), 2);
    assert_eq!(ptt(&mut r, true, 2000).0, OK);
    assert_eq!(core(&mut r).tx_deny.as_deref(), Some("inhibit"));
    assert_eq!(ptt(&mut r, false, 10000).0, OK);

    let log = h.tx_log();
    assert_eq!(log.len(), 1);
    assert!(log.iter().all(|e| e.hz == 146_520_000), "{log:?}");
    assert_eq!(h.refused_tx(), 1);
    assert_eq!(core_key(&mut r, "txlim.last_hz"), "147600000");

    // a bad fence frame is BAD_ARG and leaves the fence as it was
    assert_eq!(op(&mut r, &h, &[35, 0, 2, 1, 2, 3, 4]), 2);
    assert_eq!(op(&mut r, &h, &[35, 2, 0]), 2);
    assert_eq!(h.fence().hz, vec![146_520_000]);
}

#[test]
fn restart_clears_fence_and_uptime() {
    let (mut r, h) = radio();
    fence_block(&mut r, &h);
    assert_eq!(ptt(&mut r, true, 1000).0, OK);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    h.advance(5000);
    let before = view::read_link(&mut r, T).unwrap().uptime_ms;
    assert!(before >= 5000);

    h.restart();
    let link = view::read_link(&mut r, T).unwrap();
    assert!(
        link.uptime_ms < before,
        "uptime went back: {} then {}",
        before,
        link.uptime_ms
    );
    assert_eq!(link.screen, "home");
    let c = core(&mut r);
    assert_eq!(c.fence, ViewFence::Off, "a restart sets txlim back to off");
    assert_eq!(c.refused, 0, "txlim.refused is RAM");
    assert_eq!(h.fence(), Fence::default());
    assert!(!h.ptt_down());
    // and with the fence off, a PTT now transmits
    assert_eq!(ptt(&mut r, true, 1000).0, OK);
    assert_eq!(h.tx_log().len(), 1);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
}

#[test]
fn parrot_answers_after_delay_with_private_call_from_its_id() {
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    h.set_parrot(Parrot {
        id: 91,
        delay_ms: 1000,
        answer: true,
        late_ms: None,
    });
    let dmr = view::read_dmr(&mut r, T).unwrap();
    assert_eq!(
        (dmr.own_id, dmr.target_id, dmr.target_private),
        (OWN_ID, 91, false)
    );

    assert_eq!(ptt(&mut r, true, 3300).0, OK);
    h.advance(2000);
    // our own transmission is in call.*: src = own ID
    let v = view::read_dmr_call_view(&mut r, T).unwrap();
    let c = v.call.expect("call.ms runs while we transmit");
    assert!(c.is_from(OWN_ID) && c.dst == 91 && c.group, "{c:?}");
    assert!(v.last.is_none(), "our own TX never writes last.*");
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    h.advance(700); // the superframe's tail, then the queued bursts and the terminator
    let v = view::read_dmr_call_view(&mut r, T).unwrap();
    assert!(v.call.is_none(), "idle after the tail: {v:?}");
    assert_eq!(h.tx_log().len(), 1);
    let tx_ms = h.tx_log()[0].ms;

    // nothing before the delay
    h.advance(300);
    assert!(view::read_dmr_call_view(&mut r, T).unwrap().call.is_none());
    assert_eq!(view::read_dmr_stats(&mut r, T).unwrap().rx_calls_played, 0);
    // the answer: a private call from the parrot's ID to ours. In its first second call.ms is still the 0 the radio
    // published at its start (dmr_publish copies only on a new serial), which reads as no call
    h.advance(600);
    assert_eq!(core(&mut r).state, "rx");
    assert!(view::read_dmr_call_view(&mut r, T).unwrap().call.is_none());
    h.advance(1000);
    let c = view::read_dmr_call_view(&mut r, T)
        .unwrap()
        .call
        .expect("the parrot answers");
    assert_eq!((c.src, c.dst, c.group), (91, OWN_ID, false));
    assert!(
        c.ms >= 1000,
        "visible once a second has been published: {c:?}"
    );
    h.advance(tx_ms + 100);
    let v = view::read_dmr_call_view(&mut r, T).unwrap();
    assert!(v.call.is_none());
    let last = v.last.expect("a played call ended");
    assert_eq!((last.src, last.dst, last.group), (91, OWN_ID, false));
    assert!(last.heard_at_ms > 0);
    let s = view::read_dmr_stats(&mut r, T).unwrap();
    assert_eq!((s.rx_calls, s.rx_calls_played), (1, 1));
}

#[test]
fn parrot_faults_silent_late_and_a_busy_channel() {
    // not answering
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    h.set_parrot(Parrot {
        id: 91,
        delay_ms: 500,
        answer: false,
        late_ms: None,
    });
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    h.advance(1000);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    h.advance(10_000);
    assert_eq!(view::read_dmr_stats(&mut r, T).unwrap().rx_calls, 0);

    // answering late: 12 s after the TX
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    h.set_parrot(Parrot {
        id: 91,
        delay_ms: 500,
        answer: true,
        late_ms: Some(12_000),
    });
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    h.advance(1000);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    h.advance(10_000);
    assert_eq!(
        view::read_dmr_stats(&mut r, T).unwrap().rx_calls,
        0,
        "not yet"
    );
    h.advance(3000);
    assert_eq!(view::read_dmr_stats(&mut r, T).unwrap().rx_calls_played, 1);

    // another station takes the channel in the window: its call is heard, the parrot's is lost
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    h.set_parrot(Parrot {
        id: 91,
        delay_ms: 800,
        answer: true,
        late_ms: None,
    });
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    h.advance(1000);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    h.advance(400);
    h.inject_call(1_234_567, 91, 3000);
    h.advance(5000);
    let v = view::read_dmr_call_view(&mut r, T).unwrap();
    assert_eq!(v.last.expect("heard").src, 1_234_567);
    let s = view::read_dmr_stats(&mut r, T).unwrap();
    assert_eq!((s.rx_calls, s.rx_calls_played), (1, 1));
}

#[test]
fn own_id_echo_within_700_ms_is_dropped() {
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    h.advance(500);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    h.advance(400);
    h.inject_call(OWN_ID, 91, 1000);
    h.advance(1200);
    let s = view::read_dmr_stats(&mut r, T).unwrap();
    assert_eq!((s.rx_calls, s.rx_calls_played), (1, 0), "heard, not played");
    assert!(view::read_dmr_call_view(&mut r, T).unwrap().last.is_none());
}

#[test]
fn key_on_home_steps_channel() {
    let (mut r, h) = radio();
    assert_eq!(view::read_link(&mut r, T).unwrap().screen, "home");
    assert_eq!(h.screen(), "home");
    assert_eq!((h.zone(), h.channel()), (0, 1));
    assert_eq!(req(&mut r, KEY, &[0, 1, 0, 0]).0, OK);
    // one injected key at a time
    assert_eq!(req(&mut r, KEY, &[0, 1, 0, 0]).0, BUSY);
    h.advance(150);
    assert_eq!(h.channel(), 2, "up: the next channel in the zone");
    assert_eq!(core_key(&mut r, "channel_name"), "CTCSS Rpt");
    assert_eq!(view::read_channel(&mut r, T).unwrap().tx_hz, 147_600_000);
    assert_eq!(req(&mut r, KEY, &[0, 2, 0, 0]).0, OK);
    h.advance(150);
    assert_eq!(req(&mut r, KEY, &[0, 2, 0, 0]).0, OK);
    h.advance(150);
    assert_eq!(h.channel(), 6, "down wraps in the zone");
    // kind 3: a hold of the up key
    assert_eq!(req(&mut r, KEY, &[3, 1, 100, 0]).0, OK);
    h.advance(200);
    assert_eq!(h.channel(), 1);
    assert_eq!(h.zone(), 0);
}

#[test]
fn key_off_home_changes_menu_not_channel() {
    let (mut r, h) = radio();
    h.set_screen("hub");
    assert_eq!(view::read_link(&mut r, T).unwrap().screen, "hub");
    let focus = |r: &mut SimRadio| {
        read_section(r, T, view::SECTION_LINK, "link")
            .unwrap()
            .get("ui.focus")
            .unwrap()
            .to_string()
    };
    assert_eq!(focus(&mut r), "0");
    assert_eq!(req(&mut r, KEY, &[0, 2, 0, 0]).0, OK);
    h.advance(150);
    assert_eq!(h.channel(), 1, "the channel stays");
    assert_eq!(focus(&mut r), "1", "the menu moved");
    // long BACK: home from anywhere
    assert_eq!(req(&mut r, KEY, &[0, 6, 1, 0]).0, OK);
    h.advance(800);
    assert_eq!(h.screen(), "home");
    assert_eq!(h.channel(), 1);
}

#[test]
fn op20_scan_stop_ok() {
    let (mut r, h) = radio();
    assert_eq!(op(&mut r, &h, &[20, 1]), OK);
    let scan = |r: &mut SimRadio| {
        read_section(r, T, view::SECTION_FEATURES, "features")
            .unwrap()
            .get("scan")
            .unwrap()
            .to_string()
    };
    assert_eq!(scan(&mut r), "zone");
    assert_eq!(op(&mut r, &h, &[20, 0]), OK);
    assert_eq!(scan(&mut r), "off");
    assert_eq!(op(&mut r, &h, &[20, 4]), OK);
    // RADIO at most once per 20 ms
    assert_eq!(req(&mut r, RADIO, &[20, 0]).0, BUSY);
    assert_eq!(op(&mut r, &h, &[20, 9]), 2, "past toggle: BAD_ARG");
}

#[test]
fn pending_shows_in_views() {
    let (mut r, h) = radio();
    assert!(!view::read_pending(&mut r, T).unwrap().any());
    h.set_pending(Pending {
        data_busy: true,
        ..Pending::default()
    });
    let p = view::read_pending(&mut r, T).unwrap();
    assert!(p.data && !p.emergency && !p.aprs && !p.roam);
    h.set_pending(Pending {
        em_state: "alarm".into(),
        aprs_msg_pending: 2,
        roam_state: "search".into(),
        ..Pending::default()
    });
    let p = view::read_pending(&mut r, T).unwrap();
    assert!(!p.data && p.emergency && p.aprs && p.roam);

    // the self-originated TX timers are shown
    let now = h.now_ms();
    h.set_pending(Pending {
        aprs_next_s: Some(30),
        ars_next_ms: now + 5000,
        ..Pending::default()
    });
    let data = read_section(&mut r, T, view::SECTION_DMR_DATA, "dmr_data").unwrap();
    assert_eq!(
        data.get("data.ars_next_ms"),
        Some((now + 5000).to_string().as_str())
    );
    let aprs = read_section(&mut r, T, view::SECTION_APRS, "aprs").unwrap();
    let next: i32 = aprs.get("aprs.next_s").unwrap().parse().unwrap();
    assert!((29..=30).contains(&next), "{next}");
}

#[test]
fn a_due_timer_transmits_through_the_fence() {
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    fence_block(&mut r, &h);
    let now = h.now_ms();
    h.set_pending(Pending {
        ars_next_ms: now + 1000,
        ..Pending::default()
    });
    h.advance(2000);
    assert!(h.tx_log().is_empty());
    assert_eq!(h.refused_tx(), 1, "the ARS burst was refused by the fence");

    let (mut r, h) = radio();
    h.set_pending(Pending {
        aprs_next_s: Some(1),
        ..Pending::default()
    });
    h.advance(3000);
    assert_eq!(
        h.tx_log().len(),
        1,
        "with the fence off the beacon went out"
    );
    assert_eq!(core_key(&mut r, "tx_auto"), "1");
}

#[test]
fn key_ptt_paths_transmit_and_obey_the_fence() {
    // KEY kind 0 action 19 (PTT) DOWN goes to the PTT slot; kind 1 with the PTT key's bit holds the key
    let (mut r, h) = radio();
    assert_eq!(req(&mut r, KEY, &[0, 19, 3, 0]).0, OK);
    assert!(h.ptt_down());
    assert_eq!(req(&mut r, KEY, &[0, 19, 4, 0]).0, OK);
    assert!(!h.ptt_down());
    h.advance(100);
    let mut p = vec![1];
    p.extend_from_slice(&(1u32 << 20).to_le_bytes());
    p.extend_from_slice(&500u16.to_le_bytes());
    assert_eq!(req(&mut r, KEY, &p).0, OK);
    assert!(h.ptt_down());
    h.advance(600);
    assert!(!h.ptt_down());
    assert_eq!(h.tx_log().len(), 2);

    let (mut r, h) = radio();
    fence_block(&mut r, &h);
    assert_eq!(req(&mut r, KEY, &[3, 19, 0xE8, 0x03]).0, OK);
    h.advance(1100);
    assert!(h.tx_log().is_empty());
    assert_eq!(h.refused_tx(), 1);
}

#[test]
fn features_follow_the_build() {
    let (mut r, h) = radio();
    assert_eq!(
        view::read_features(&mut r, T).unwrap(),
        view::Features {
            test_tone: true,
            voice_capture: false,
            tone_burst: true
        }
    );
    assert_eq!(op(&mut r, &h, &[41, 4]), 4, "no voice capture: UNAVAILABLE");
    assert_eq!(op(&mut r, &h, &[33, 1]), OK);
    h.set_features(false, true);
    assert_eq!(
        view::read_features(&mut r, T).unwrap(),
        view::Features {
            test_tone: false,
            voice_capture: true,
            tone_burst: true
        }
    );
    assert_eq!(op(&mut r, &h, &[33, 1]), 4);
    assert_eq!(op(&mut r, &h, &[41, 4]), OK);
}

/// The DMR channels of zone 1 "Digital": 7 "DMR TS1" (TG91), 8 "DMR TS2". FM zone 0: 1 "Simplex 1", 3 "DCS Normal".
fn tx_ms(h: &SimHandle) -> Vec<u32> {
    h.tx_log().iter().map(|e| e.ms).collect()
}

#[test]
fn a_channel_change_clears_the_last_heard_call() {
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    h.inject_call(1_234_567, 91, 1500);
    h.advance(1700);
    assert_eq!(
        view::read_dmr_call_view(&mut r, T)
            .unwrap()
            .last
            .unwrap()
            .src,
        1_234_567
    );
    // set_channel -> activity_reset -> dmr_call_clear_last_heard (radio_sm.c:1152-1162, :1351-1361)
    assert_eq!(op(&mut r, &h, &[1, 1]), OK);
    assert_eq!(h.channel(), 8);
    assert!(view::read_dmr_call_view(&mut r, T).unwrap().last.is_none());
    // a zone / position request is a channel change too, even to the same channel
    h.inject_call(1_234_567, OWN_ID, 1500);
    h.advance(1700);
    assert!(view::read_dmr_call_view(&mut r, T).unwrap().last.is_some());
    assert_eq!(op(&mut r, &h, &[2, 1, 0]), OK);
    assert!(view::read_dmr_call_view(&mut r, T).unwrap().last.is_none());
}

#[test]
fn a_call_is_invisible_in_call_ms_for_its_first_second() {
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    h.inject_call(1_234_567, 91, 5000);
    h.advance(300);
    assert_eq!(core(&mut r).state, "rx", "the radio is receiving");
    assert!(
        view::read_dmr_call_view(&mut r, T).unwrap().call.is_none(),
        "call.ms published 0 at the call's start"
    );
    h.advance(800);
    let c = view::read_dmr_call_view(&mut r, T).unwrap().call.unwrap();
    assert_eq!((c.src, c.ms), (1_234_567, 1000));
    h.advance(400);
    assert_eq!(
        view::read_dmr_call_view(&mut r, T)
            .unwrap()
            .call
            .unwrap()
            .ms,
        1000,
        "steps once a second"
    );
    h.advance(600);
    assert_eq!(
        view::read_dmr_call_view(&mut r, T)
            .unwrap()
            .call
            .unwrap()
            .ms,
        2000
    );
}

#[test]
fn dmr_talk_permit_delays_key_up_and_a_release_in_it_never_keys() {
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    // the default: talk permit on, 160 ms of permit tone before the over keys
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    assert_eq!(core(&mut r).state, "tx");
    assert_eq!(view::read_dmr(&mut r, T).unwrap().state, "tx_permit");
    assert!(h.tx_log().is_empty(), "not on air during the permit");
    h.advance(200);
    assert_eq!(h.tx_log().len(), 1);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    h.advance(1000);
    // let go inside the permit: never keyed
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    h.advance(500);
    assert_eq!(h.tx_log().len(), 1);
    assert_eq!(core(&mut r).state, "idle");
}

#[test]
fn a_dmr_end_tone_holds_the_over_up_to_three_superframes() {
    for (tone, holds) in [(None, 0), (Some(500), 2), (Some(900), 3), (Some(5000), 3)] {
        let (mut r, h) = radio();
        to_dmr(&mut r, &h);
        h.set_tx_tones(TxTones {
            dmr_permit_ms: None,
            dmr_end_tone_ms: tone,
            ..TxTones::default()
        });
        assert_eq!(ptt(&mut r, true, 3000).0, OK);
        h.advance(650);
        assert_eq!(ptt(&mut r, false, 10000).0, OK);
        h.advance(2000);
        let ms = tx_ms(&h);
        assert_eq!(ms.len(), 1);
        // released at 650 + a few ms of real time: the boundary at 720, a hold per superframe, then the worst-case
        // four queued bursts and the terminator (5 x 60 ms)
        assert_eq!(ms[0], 720 + 360 * holds + 300, "tone {tone:?}: {ms:?}");
    }
    // the PTT time-out bounds the line, not the RF: 1000 ms of PTT, 1440+ on air with an end tone
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    h.set_tx_tones(TxTones {
        dmr_permit_ms: None,
        dmr_end_tone_ms: Some(900),
        ..TxTones::default()
    });
    assert_eq!(ptt(&mut r, true, 1000).0, OK);
    h.advance(3000);
    assert!(!h.ptt_down());
    assert!(tx_ms(&h)[0] > 2000, "{:?}", tx_ms(&h));
}

#[test]
fn fm_roger_dcs_tail_and_permit_keep_or_delay_the_carrier() {
    // a DCS channel: 300 ms of tail after release, whatever the settings
    let (mut r, h) = radio();
    assert_eq!(op(&mut r, &h, &[2, 2, 0]), OK);
    assert_eq!(h.channel(), 3);
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    h.advance(500);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    assert_eq!(core(&mut r).state, "tx", "the tail is still on air");
    h.advance(1000);
    let ms = tx_ms(&h)[0];
    assert!((800..900).contains(&ms), "{ms}");

    // the roger beep: 200 ms more; with the DCS tail, 500
    h.set_tx_tones(TxTones {
        fm_roger: true,
        ..TxTones::default()
    });
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    h.advance(500);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    h.advance(1000);
    let ms = tx_ms(&h)[1];
    assert!((1000..1100).contains(&ms), "{ms}");

    // an FM talk permit: not keyed (and not `tx`) until it has played
    let (mut r, h) = radio();
    h.set_tx_tones(TxTones {
        fm_permit_ms: Some(300),
        ..TxTones::default()
    });
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    assert_eq!(core(&mut r).state, "idle");
    assert!(h.tx_log().is_empty());
    h.advance(350);
    assert_eq!(core(&mut r).state, "tx");
    assert_eq!(h.tx_log().len(), 1);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
}

#[test]
fn tx_log_grows_on_air_and_a_restart_closes_it() {
    let (mut r, h) = radio();
    assert_eq!(ptt(&mut r, true, 5000).0, OK);
    h.advance(500);
    let ms = tx_ms(&h)[0];
    assert!((500..600).contains(&ms), "grows while on air: {ms}");
    h.advance(500);
    assert!(tx_ms(&h)[0] >= 1000);
    h.restart();
    let cut = tx_ms(&h)[0];
    assert!((1000..1100).contains(&cut), "{cut}");
    h.advance(2000);
    assert_eq!(tx_ms(&h), vec![cut], "closed at the restart");
    assert!(!h.ptt_down());
    let _ = &mut r;
}

#[test]
fn a_fence_set_during_the_dmr_permit_does_not_stop_the_armed_keying() {
    // dmr_ptt_down arms the keying through the TX limit before the permit (radio_sm.c:2999-3006); the stack then
    // keys with no limit check, so blocking the fence inside the permit does not stop this over
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    assert!(h.tx_log().is_empty(), "in the permit");
    assert_eq!(op(&mut r, &h, &[35, 1, 0]), OK);
    h.advance(300);
    assert_eq!(h.tx_log().len(), 1, "keyed anyway");
    assert_eq!(h.refused_tx(), 0);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    h.advance(1000);
    // the next PTT is refused
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    h.advance(300);
    assert_eq!((h.tx_log().len(), h.refused_tx()), (1, 1));
    assert_eq!(ptt(&mut r, false, 10000).0, OK);

    // FM checks again when its permit ends: blocked then, never keyed
    let (mut r, h) = radio();
    h.set_tx_tones(TxTones {
        fm_permit_ms: Some(300),
        ..TxTones::default()
    });
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    assert_eq!(op(&mut r, &h, &[35, 1, 0]), OK);
    h.advance(400);
    assert!(h.tx_log().is_empty());
    assert_eq!(core(&mut r).tx_deny.as_deref(), Some("inhibit"));
}

#[test]
fn dmr_tx_elapsed_counts_from_ptt_down_through_the_permit() {
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    let down = h.now_ms();
    assert_eq!(ptt(&mut r, true, 3000).0, OK);
    h.advance(100);
    let last: u32 = core_key(&mut r, "last_tx_ms").parse().unwrap();
    assert!(last >= down && last < down + 50, "{down} {last}");
    let e1: u32 = core_key(&mut r, "tx_elapsed_ms").parse().unwrap();
    assert!(e1 >= 100, "{e1}");
    h.advance(200); // key-up at 160
    assert_eq!(h.tx_log().len(), 1);
    let e2: u32 = core_key(&mut r, "tx_elapsed_ms").parse().unwrap();
    assert!(e2 >= e1 + 200, "no jump back at key-up: {e1} then {e2}");
    assert_eq!(core_key(&mut r, "last_tx_ms").parse::<u32>().unwrap(), last);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
}

#[test]
fn op31_mode_not_built_is_unavailable_and_changes_nothing() {
    // the captured VERSION of the radio lists P25, NXDN, YSF and M17: all accepted
    let (mut r, h) = radio();
    assert_eq!(op(&mut r, &h, &[31, 5, 0xFF, 0]), OK);
    assert_eq!(view::read_channel(&mut r, T).unwrap().mode, "m17");
    assert_eq!(op(&mut r, &h, &[12]), OK);
    // a build without YSF and M17 (the dmr-fm variant): UNAVAILABLE, the mode stays
    let mut cfg = SimConfig::firmware_dm32().with_codeplug(CORPUS);
    cfg.version_text = cfg.version_text.replace("YSF,", "").replace("M17,", "");
    let mut r = SimRadio::new(cfg);
    let h = r.handle();
    for m in [4u8, 5] {
        assert_eq!(op(&mut r, &h, &[31, m, 0xFF, 0]), 4, "mode {m}");
        assert_eq!(view::read_channel(&mut r, T).unwrap().mode, "fm");
    }
    assert_eq!(op(&mut r, &h, &[31, 1, 0xFF, 0]), OK);
    assert_eq!(view::read_channel(&mut r, T).unwrap().mode, "dmr");
    // without DMR: a colour code or slot change is UNAVAILABLE too
    h.set_features(false, false);
    assert_eq!(op(&mut r, &h, &[31, 0xFF, 3, 0]), 4);
    assert_eq!(op(&mut r, &h, &[31, 1, 0xFF, 0]), 4);
}

/// The host idles between requests (a poll interval, a PTT hold): that time passes on the radio too, as on hardware,
/// even though each request first drains the line (an empty read). Never ahead of real time.
#[test]
fn host_idle_time_passes_on_the_radio() {
    let (mut r, _h) = radio();
    let a = view::read_link(&mut r, T).unwrap().uptime_ms;
    let t0 = std::time::Instant::now();
    std::thread::sleep(Duration::from_millis(300));
    // the drain a DebugLink request starts with
    let mut buf = [0u8; 16];
    let _ = r.read(&mut buf, Duration::from_millis(5));
    let b = view::read_link(&mut r, T).unwrap().uptime_ms;
    let real = t0.elapsed().as_millis() as u64;
    assert!(
        b - a >= 290,
        "the radio's clock moved {} ms over {real} ms of host time",
        b - a
    );
    assert!(
        b - a <= real + 20,
        "ahead of real time: {} ms over {real} ms",
        b - a
    );
}

/// dmr_call.c:591-598 `rx_accept`: a private call to another ID is played only when `cfg.listen.hear_all` is set
/// (and then goes to `last.*` like any played call); without it, heard but not played.
#[test]
fn hear_all_plays_private_calls_to_other_ids() {
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    let played = |r: &mut SimRadio| view::read_dmr_stats(r, T).unwrap().rx_calls_played;
    h.inject_private_call(91, 1_234_567, 1500);
    h.advance(1700);
    assert_eq!(played(&mut r), 0, "not to us, hear_all off: not played");
    assert!(view::read_dmr_call_view(&mut r, T).unwrap().last.is_none());

    h.set_hear_all(true);
    h.inject_private_call(91, 1_234_567, 1500);
    h.advance(1700);
    assert_eq!(played(&mut r), 1, "hear_all: played");
    let l = view::read_dmr_call_view(&mut r, T).unwrap().last.unwrap();
    assert_eq!((l.src, l.dst, l.group), (91, 1_234_567, false));
    // a restart keeps the setting (it is configuration, not RAM state)
    h.restart();
    to_dmr(&mut r, &h);
    h.inject_private_call(91, 7_654_321, 1500);
    h.advance(1700);
    assert_eq!(played(&mut r), 1, "counted since the restart");
}

// ---- sub-audio tones: the channel view's ch.rx_tone / ch.tx_tone, RADIO op 10 ----

fn tones(r: &mut SimRadio) -> (Tone, Tone) {
    let c = view::read_channel(r, T).unwrap();
    (c.rx_tone, c.tx_tone)
}

const D023N: Tone = Tone::Dcs {
    code: 0o023,
    inverted: false,
};
const D023I: Tone = Tone::Dcs {
    code: 0o023,
    inverted: true,
};

#[test]
fn channel_view_shows_the_codeplug_tones() {
    let (mut r, h) = radio();
    assert_eq!(tones(&mut r), (Tone::None, Tone::None), "1 Simplex 1");
    let raw = read_section(&mut r, T, view::SECTION_CHANNEL, "channel").unwrap();
    assert_eq!(raw.get("ch.rx_tone"), Some("none:0"));
    assert_eq!(op(&mut r, &h, &[2, 1, 0]), OK);
    assert_eq!(
        tones(&mut r),
        (Tone::Ctcss(885), Tone::Ctcss(885)),
        "2 CTCSS Rpt"
    );
    let raw = read_section(&mut r, T, view::SECTION_CHANNEL, "channel").unwrap();
    assert_eq!(raw.get("ch.tx_tone"), Some("ctcss:885"));
    assert_eq!(op(&mut r, &h, &[2, 2, 0]), OK);
    assert_eq!(tones(&mut r), (D023N, D023N), "3 DCS Normal");
    let raw = read_section(&mut r, T, view::SECTION_CHANNEL, "channel").unwrap();
    assert_eq!(
        raw.get("ch.rx_tone"),
        Some("dcs:19"),
        "the code's value, as %u"
    );
    assert_eq!(op(&mut r, &h, &[2, 3, 0]), OK);
    assert_eq!(tones(&mut r), (D023I, D023I), "4 DCS Inverted");
}

#[test]
fn tone_op_sets_a_temporary_tone_in_fm() {
    let (mut r, h) = radio();
    assert_eq!(core_key(&mut r, "temporary"), "0");
    assert_eq!(op(&mut r, &h, &[10, 3, 1, 0x75, 0x03]), OK);
    assert_eq!(tones(&mut r), (Tone::Ctcss(885), Tone::Ctcss(885)));
    assert_eq!(core_key(&mut r, "temporary"), "1");
    // TX only: the RX tone stays
    assert_eq!(op(&mut r, &h, &[10, 1, 2, 19, 0]), OK);
    assert_eq!(tones(&mut r), (Tone::Ctcss(885), D023N));
    // RX only, inverted
    assert_eq!(op(&mut r, &h, &[10, 2, 3, 19, 0]), OK);
    assert_eq!(tones(&mut r), (D023I, D023N));
    // off
    assert_eq!(op(&mut r, &h, &[10, 3, 0, 0x75, 0x03]), OK);
    assert_eq!(tones(&mut r), (Tone::None, Tone::None));
    // a new channel ends it, and so does op 12
    assert_eq!(op(&mut r, &h, &[10, 3, 1, 0xE8, 0x03]), OK);
    assert_eq!(op(&mut r, &h, &[2, 1, 0]), OK);
    assert_eq!(op(&mut r, &h, &[2, 0, 0]), OK);
    assert_eq!(
        tones(&mut r),
        (Tone::None, Tone::None),
        "back on 1: its own tones"
    );
    assert_eq!(op(&mut r, &h, &[10, 3, 1, 0xE8, 0x03]), OK);
    assert_eq!(op(&mut r, &h, &[12]), OK);
    assert_eq!(tones(&mut r), (Tone::None, Tone::None));
    assert_eq!(core_key(&mut r, "temporary"), "0");
}

#[test]
fn tone_op_taken_and_dropped_outside_fm_or_out_of_range() {
    let (mut r, h) = radio();
    // radio_sm.c tone_request: CTCSS 60.0-260.0 Hz (tones_valid), DCS up to 0777
    assert_eq!(
        op(&mut r, &h, &[10, 3, 1, 0xF4, 0x01]),
        OK,
        "50.0 Hz: taken"
    );
    assert_eq!(tones(&mut r), (Tone::None, Tone::None), "and dropped");
    assert_eq!(op(&mut r, &h, &[10, 3, 2, 0x00, 0x02]), OK, "DCS 01000");
    assert_eq!(tones(&mut r), (Tone::None, Tone::None));
    // not FM: dropped
    to_dmr(&mut r, &h);
    let before = tones(&mut r);
    assert_eq!(op(&mut r, &h, &[10, 3, 1, 0x75, 0x03]), OK);
    assert_eq!(tones(&mut r), before);
    // debuglink.c cmd_radio: which 0 or > 3, a type past DCS inverted: BAD_ARG
    for bad in [
        [10, 0, 1, 0x75, 0x03],
        [10, 4, 1, 0x75, 0x03],
        [10, 3, 4, 0, 0],
    ] {
        assert_eq!(op(&mut r, &h, &bad), 2, "{bad:?}");
    }
}

/// The VFO in use (the user switched to it at the radio): the views show it in place of the channel, and PTT keys on
/// the VFO's own TX frequency, through the fence like any keying (radio_sm.c:1431-1450 `load_vfo` copies `vfo_ch`
/// into `view.ch`; `tx_check` :1817 and `key_rf` :1740 read `view.ch.tx_hz`).
#[test]
fn the_vfo_keys_on_its_own_tx_frequency_through_the_fence() {
    let (mut r, h) = radio();
    h.set_live_vfo(Some(LiveVfo {
        rx_hz: 145_500_000,
        tx_hz: 144_900_000,
        ..LiveVfo::default()
    }));
    assert_eq!(core_key(&mut r, "vfo"), "1");
    assert_eq!(core_key(&mut r, "channel_number"), "0");
    assert_eq!(core_key(&mut r, "rx_hz"), "145500000");
    assert_eq!(core_key(&mut r, "tx_hz"), "144900000");
    assert_eq!(core_key(&mut r, "mode"), "fm");
    let ch = view::read_channel(&mut r, T).unwrap();
    assert_eq!(
        (ch.rx_hz, ch.tx_hz, ch.rx_only),
        (145_500_000, 144_900_000, false)
    );

    // the fence on the RX frequency: refused (and counted), nothing on air
    fence_one(&mut r, &h, 145_500_000);
    assert_eq!(ptt(&mut r, true, 2000).0, OK);
    assert_eq!(core(&mut r).tx_deny.as_deref(), Some("inhibit"));
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    assert_eq!(h.refused_tx(), 1);
    assert!(h.tx_log().is_empty());
    // on the TX frequency: keyed there, FM at once
    fence_one(&mut r, &h, 144_900_000);
    assert_eq!(ptt(&mut r, true, 2000).0, OK);
    h.advance(300);
    assert_eq!(core(&mut r).state, "tx");
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    h.advance(50);
    assert_eq!(core(&mut r).state, "idle");
    let log = h.tx_log();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].hz, 144_900_000);
    assert_eq!(h.refused_tx(), 1);
}

/// The VFO's power is its own and kept (radio_sm.c:10700-10702): a step down is not temporary, and op 12 (clear
/// temporary) leaves it; a channel chosen by position leaves the VFO (`set_channel` :1361).
#[test]
fn the_vfo_keeps_its_power_and_a_channel_leaves_it() {
    let (mut r, h) = radio();
    h.set_live_vfo(Some(LiveVfo {
        rx_hz: 145_500_000,
        tx_hz: 145_500_000,
        dmr: true,
        color_code: 1,
        ts: 2,
        target: Some((91, false)),
        ..LiveVfo::default()
    }));
    assert_eq!(core_key(&mut r, "mode"), "dmr");
    let d = view::read_dmr(&mut r, T).unwrap();
    assert_eq!((d.target_id, d.target_private), (91, false));
    let before: u32 = core_key(&mut r, "power").parse().unwrap();
    assert!(before > 0);
    assert_eq!(op(&mut r, &h, &[7, 0xFF]), OK);
    assert_eq!(core_key(&mut r, "power"), (before - 1).to_string());
    assert_eq!(core_key(&mut r, "temporary"), "0");
    assert_eq!(op(&mut r, &h, &[12]), OK);
    assert_eq!(core_key(&mut r, "power"), (before - 1).to_string());
    // DMR on the VFO keys through the fence too
    fence_one(&mut r, &h, 145_500_000);
    assert_eq!(ptt(&mut r, true, 2000).0, OK);
    h.advance(400);
    assert_eq!(core(&mut r).state, "tx");
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    h.advance(2000);
    assert_eq!(h.tx_log()[0].hz, 145_500_000);
    // a channel by position: off the VFO
    assert_eq!(op(&mut r, &h, &[2, 0, 0]), OK);
    assert_eq!(core_key(&mut r, "vfo"), "0");
    assert_eq!(h.channel(), 1);
}

// ---- RADIO op 23, the 1750 Hz tone burst ----

const UNAVAILABLE: u8 = 4;

fn burst_view(r: &mut SimRadio) -> String {
    read_section(r, T, view::SECTION_FEATURES, "features")
        .unwrap()
        .get("tone_burst")
        .expect("the features view has tone_burst")
        .to_string()
}

fn version_text(r: &mut SimRadio) -> String {
    let (_, rest) = req(r, dm32_proto::debuglink::CMD_VERSION, &[]);
    String::from_utf8_lossy(&rest).into_owned()
}

#[test]
fn a_tone_burst_plays_in_a_held_fm_transmission_and_off_leaves_the_key_down() {
    let (mut r, h) = radio();
    assert_eq!(burst_view(&mut r), "0");
    assert_eq!(ptt(&mut r, true, 10000).0, OK);
    h.advance(300);
    assert_eq!(core(&mut r).state, "tx");
    assert_eq!(op(&mut r, &h, &[23, 1, 0x88, 0x13]), OK);
    assert_eq!(burst_view(&mut r), "1");
    assert_eq!(h.deny_beeps(), 0);
    assert_eq!(h.tx_log().len(), 1, "no second keying");
    assert_eq!(op(&mut r, &h, &[23, 0]), OK);
    assert_eq!(burst_view(&mut r), "0");
    assert_eq!(core(&mut r).state, "tx", "the burst did not key: PTT stays");
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
}

#[test]
fn releasing_ptt_ends_the_tone_burst() {
    let (mut r, h) = radio();
    assert_eq!(ptt(&mut r, true, 10000).0, OK);
    h.advance(300);
    assert_eq!(op(&mut r, &h, &[23, 1, 0x88, 0x13]), OK);
    assert_eq!(burst_view(&mut r), "1");
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    assert_eq!(burst_view(&mut r), "0");
    h.advance(1000);
    assert_eq!(burst_view(&mut r), "0");
}

#[test]
fn the_tone_burst_ends_at_max_ms_on_the_sim_clock_and_the_key_stays() {
    let (mut r, h) = radio();
    assert_eq!(ptt(&mut r, true, 10000).0, OK);
    h.advance(300);
    assert_eq!(op(&mut r, &h, &[23, 1, 0xE8, 0x03]), OK); // 1000 ms
    h.advance(800);
    assert_eq!(burst_view(&mut r), "1");
    h.advance(400);
    assert_eq!(burst_view(&mut r), "0");
    assert_eq!(core(&mut r).state, "tx");
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
}

#[test]
fn a_tone_burst_in_a_dmr_transmission_is_refused_with_the_error_beep() {
    let (mut r, h) = radio();
    to_dmr(&mut r, &h);
    assert_eq!(ptt(&mut r, true, 10000).0, OK);
    h.advance(600);
    let beeps = h.deny_beeps();
    assert_eq!(op(&mut r, &h, &[23, 1, 0x88, 0x13]), OK);
    assert_eq!(burst_view(&mut r), "0");
    assert_eq!(h.deny_beeps(), beeps + 1);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
}

#[test]
fn a_self_keyed_tone_burst_still_keys_and_off_unkeys() {
    let (mut r, h) = radio();
    assert_eq!(op(&mut r, &h, &[23, 1, 0x88, 0x13]), OK);
    assert_eq!(burst_view(&mut r), "1");
    assert_eq!(core(&mut r).state, "tx");
    assert_eq!(op(&mut r, &h, &[23, 0]), OK);
    assert_eq!(burst_view(&mut r), "0");
    assert_ne!(core(&mut r).state, "tx");
}

#[test]
fn a_restart_during_a_tone_burst_ends_it() {
    let (mut r, h) = radio();
    assert_eq!(ptt(&mut r, true, 10000).0, OK);
    h.advance(300);
    assert_eq!(op(&mut r, &h, &[23, 1, 0x88, 0x13]), OK);
    assert_eq!(burst_view(&mut r), "1");
    h.restart();
    assert_eq!(burst_view(&mut r), "0", "the burst is gone after a restart");
    assert_ne!(core(&mut r).state, "tx");
    h.advance(6000);
    assert_eq!(burst_view(&mut r), "0");
}

/// Firmware `tone_burst(on)` returns at once when a burst is already sounding (radio_sm.c:9851): the first
/// `max_ms` stands, a second on neither extends nor shortens it.
#[test]
fn a_second_tone_burst_on_during_a_burst_is_ok_and_does_not_extend_max_ms() {
    let (mut r, h) = radio();
    assert_eq!(ptt(&mut r, true, 10000).0, OK);
    h.advance(300);
    assert_eq!(op(&mut r, &h, &[23, 1, 0xE8, 0x03]), OK); // 1000 ms
    h.advance(600);
    let beeps = h.deny_beeps();
    assert_eq!(op(&mut r, &h, &[23, 1, 0x88, 0x13]), OK); // asks for 5000 ms
    assert_eq!(h.deny_beeps(), beeps, "no beep: it is ignored");
    h.advance(300);
    assert_eq!(burst_view(&mut r), "1", "900 ms in: still sounding");
    h.advance(200);
    assert_eq!(burst_view(&mut r), "0", "ended at the first 1000 ms");
    assert_eq!(core(&mut r).state, "tx");
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
}

#[test]
fn a_self_keyed_tone_burst_ends_and_unkeys_at_max_ms() {
    let (mut r, h) = radio();
    assert_eq!(op(&mut r, &h, &[23, 1, 0xE8, 0x03]), OK); // 1000 ms
    assert_eq!(burst_view(&mut r), "1");
    h.advance(800);
    assert_eq!(burst_view(&mut r), "1");
    h.advance(400);
    assert_eq!(burst_view(&mut r), "0");
    assert_ne!(
        core(&mut r).state,
        "tx",
        "the burst's own key ended with it"
    );
}

#[test]
fn a_build_without_the_tone_burst_has_no_version_key_and_answers_unavailable() {
    let (mut r, h) = radio();
    assert!(version_text(&mut r).contains("tone_burst_max_ms="));
    h.set_tone_burst_built(false);
    assert!(!version_text(&mut r).contains("tone_burst_max_ms"));
    assert_eq!(op(&mut r, &h, &[23, 1, 0x88, 0x13]), UNAVAILABLE);
    assert_eq!(op(&mut r, &h, &[23, 0]), UNAVAILABLE);
    assert!(h.tx_log().is_empty());
    h.set_tone_burst_built(true);
    assert!(version_text(&mut r).contains("tone_burst_max_ms="));
}

#[test]
fn the_tone_burst_refusal_hook_refuses_on_and_off_separately_with_version_unchanged() {
    let (mut r, h) = radio();
    assert_eq!(ptt(&mut r, true, 10000).0, OK);
    h.advance(300);
    h.set_tone_burst_refuse(true, false);
    assert_eq!(op(&mut r, &h, &[23, 1, 0x88, 0x13]), UNAVAILABLE);
    assert_eq!(burst_view(&mut r), "0");
    assert!(version_text(&mut r).contains("tone_burst_max_ms="));
    h.set_tone_burst_refuse(false, true);
    assert_eq!(op(&mut r, &h, &[23, 1, 0x88, 0x13]), OK);
    assert_eq!(burst_view(&mut r), "1");
    assert_eq!(op(&mut r, &h, &[23, 0]), UNAVAILABLE);
    assert_eq!(burst_view(&mut r), "1", "the refused off changed nothing");
    h.set_tone_burst_refuse(false, false);
    assert_eq!(op(&mut r, &h, &[23, 0]), OK);
    assert_eq!(burst_view(&mut r), "0");
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
}

#[test]
fn op_23_writes_are_in_the_written_log_in_order() {
    let (mut r, h) = radio();
    assert_eq!(ptt(&mut r, true, 10000).0, OK);
    h.advance(300);
    assert_eq!(op(&mut r, &h, &[23, 1, 0x88, 0x13]), OK);
    assert_eq!(op(&mut r, &h, &[23, 0]), OK);
    assert_eq!(ptt(&mut r, false, 10000).0, OK);
    let mut d = Decoder::new();
    let mut frames = Vec::new();
    for w in h.written() {
        d.feed(&w);
        while let Some(f) = d.next_frame() {
            let f = f.unwrap();
            frames.push((f.cmd, f.payload));
        }
    }
    let at = |cmd: u8, p: &[u8]| frames.iter().position(|f| f.0 == cmd && f.1 == p).unwrap();
    assert!(at(PTT, &[1, 0x10, 0x27]) < at(RADIO, &[23, 1, 0x88, 0x13]));
    assert!(at(RADIO, &[23, 1, 0x88, 0x13]) < at(RADIO, &[23, 0]));
    assert!(at(RADIO, &[23, 0]) < at(PTT, &[0, 0x10, 0x27]));
}

#[test]
fn the_tone_burst_build_and_refuse_switches_survive_a_restart() {
    let (mut r, h) = radio();
    h.set_tone_burst_built(false);
    h.restart();
    assert!(!version_text(&mut r).contains("tone_burst_max_ms"));
    assert_eq!(op(&mut r, &h, &[23, 1, 0x88, 0x13]), UNAVAILABLE);

    h.set_tone_burst_built(true);
    h.set_tone_burst_refuse(true, true);
    h.restart();
    assert!(version_text(&mut r).contains("tone_burst_max_ms="));
    assert_eq!(op(&mut r, &h, &[23, 1, 0x88, 0x13]), UNAVAILABLE, "on");
    assert_eq!(op(&mut r, &h, &[23, 0]), UNAVAILABLE, "off");
}

/// Test hook: RADIO op 7 steps up answer UNAVAILABLE and change nothing; steps down still go. It survives a restart.
#[test]
fn the_power_step_refusal_hook_refuses_steps_up_only() {
    let (mut r, h) = radio();
    h.set_power(2);
    h.set_power_step_refused(true);
    assert_eq!(op(&mut r, &h, &[7, 1]), UNAVAILABLE);
    assert_eq!(
        core_key(&mut r, "power"),
        "2",
        "the refused step changed nothing"
    );
    assert_eq!(op(&mut r, &h, &[7, 0xFF]), OK);
    assert_eq!(core_key(&mut r, "power"), "1");
    h.restart();
    assert_eq!(op(&mut r, &h, &[7, 1]), UNAVAILABLE, "after a restart");
    h.set_power_step_refused(false);
    let before: u32 = core_key(&mut r, "power").parse().unwrap();
    assert_eq!(op(&mut r, &h, &[7, 1]), OK);
    assert_eq!(core_key(&mut r, "power"), ((before + 1) % 5).to_string());
}
