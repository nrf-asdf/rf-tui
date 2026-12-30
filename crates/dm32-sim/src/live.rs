//! The live side of the simulated radio: KEY (0x06), PTT (0x07) and RADIO (0x0A) over the debug link, the test TX
//! limit (the "fence", RADIO op 35), the channel and call state the GET_VIEW sections show, and the world around the
//! radio (other stations, a parrot, the radio's own pending traffic).
//!
//! It follows the firmware, not the host: where the radio refuses, the sim refuses; where the radio says OK and then
//! does nothing (a PTT the fence blocks, a channel step while transmitting), so does the sim. Every behaviour cites
//! the firmware source it was modelled on: the tree the radio runs, `DM32-nxdn-p25/build/current` (RadioFoundry
//! `e89121e9` plus the integration patches, git `144fc773`; paths below are relative to it). What is not modelled
//! is listed at the end of this comment; a key the sim cannot fill honestly is left out of its section (hosts ignore absent keys they do not
//! need, and `dm32_proto::view` reports a missing key it does need as an error, never a default).
//!
//! Time is the sim's virtual clock (`hal_millis`); [`Live::tick`] runs every timed event (a PTT time-out, a key's
//! release, a call starting or ending, a due beacon) at its own time, in order, up to now.
//!
//! The VFO is modelled as a place the radio can be (a test hook, [`LiveVfo`], puts it there as the user would at
//! the radio): the views show it in place of the channel and PTT keys on its TX frequency through the fence
//! (radio_sm.c:1431-1450 `load_vfo` copies `vfo_ch` into `view.ch`, which `tx_check` :1817 and `key_rf` :1740
//! read), a power step is the VFO's own and kept (:10700-10702), and a channel chosen by position or zone leaves it
//! (`set_channel` :1361).
//!
//! Not modelled: tuning the VFO over the link (RADIO ops 4-6 and 32 answer OK and change nothing), op 1 (a channel
//! step) on the VFO (it steps the channel position underneath and stays on the VFO), RX tones (op 10 sets the tones the
//! channel view shows; nothing is decoded with them), squelch, scan stepping (op
//! 20 sets the scan state only), the backlight's dropped first key, dual watch, TX time-out, the radio's local beeps
//! (counted as `deny_beeps` only), RSSI (fixed). Transmit tones ARE modelled where they hold or delay RF
//! ([`TxTones`]: talk permits, DMR end-tone tail holds, FM roger / end tone, the DCS tail).
//! Talkaround and reverse (upstream's `split`) are not modelled: the core view has no `split` key, as in the fork.
//!
//! Known differences (none lets the sim transmit where the radio would not): the radio's band list has a 220-230
//! MHz bench band (boards/dm32/board.c:46-47) that only manual FM keys (radio_sm.c:1750-1753 `key_tx`), so channel PTT
//! there is refused on both, as `band` here; a closed programming lock (`CONFIG_STARTUP_PIN`) makes the radio refuse
//! every debug command but PING, VERSION and CODEPLUG (debuglink.c:819-822), not modelled; RADIO op 44 (YSF
//! settings, debuglink_view_radio.c:478-503) answers BAD_ARG here.

use dm32_codeplug::Family;
use dm32_codeplug::fields::Tone;
use dm32_codeplug::image::Image;
use dm32_codeplug::model;
use dm32_codeplug::records::CallType;

/// debuglink_view.c:84-88 `tone()`: `<type>:<value>`, the DCS code's value in decimal.
fn view_tone(t: &Tone) -> String {
    match *t {
        Tone::None => "none:0".into(),
        Tone::Ctcss(v) => format!("ctcss:{v}"),
        Tone::Dcs { code, inverted } => {
            format!("{}:{code}", if inverted { "dcs_inv" } else { "dcs" })
        }
    }
}

// debug link statuses (dl_frame.h:39-47)
pub(crate) const ST_OK: u8 = 0;
pub(crate) const ST_BAD_ARG: u8 = 2;
pub(crate) const ST_BUSY: u8 = 3;
pub(crate) const ST_UNAVAILABLE: u8 = 4;
pub(crate) const ST_REFUSED: u8 = 7;

/// input.h:49 `INPUT_INJECT_MAX_MS`: the longest injected hold, PTT included.
const INJECT_MAX_MS: u32 = 10_000;
/// input.h:50 `INPUT_INJECT_GAP_MS`: after an injected key's release, the next waits this long.
const INJECT_GAP_MS: u32 = 40;
/// input.h:51 `INPUT_INJECT_PRESS_MS`.
const PRESS_MS: u32 = 80;
/// input.h:11 `INPUT_LONG_MS` (the long-press threshold; `long_ms` 0 means this).
const LONG_MS: u32 = 600;
/// input.h:52 `INPUT_INJECT_LONG_EXTRA_MS`.
const LONG_EXTRA_MS: u32 = 120;
/// input.h:12 `INPUT_REPEAT_MS`.
const REPEAT_MS: u32 = 120;
/// input_task.c:296-299: a hold is at least 3 scans of `INPUT_SCAN_MS` (input_engine.h:12, 10 ms).
const MIN_HOLD_MS: u32 = 30;
/// debuglink.c:50 `RADIO_OP_GAP_MS`.
const RADIO_OP_GAP_MS: u32 = 20;
/// dmr_call.h:64 `DMR_CALL_OWN_ECHO_MS`.
const OWN_ECHO_MS: u32 = 700;
/// A DMR transmission stays on air until its superframe ends (radio_sm.c:8046-8053, "on air until the superframe
/// ends"): six 60 ms bursts.
const SUPERFRAME_MS: u32 = 360;
/// tx_limit.h `TX_LIMIT_MAX` (debuglink.md 3.8 op 35: n <= 10).
const TX_LIMIT_MAX: usize = 10;
/// DMR all call.
const ALL_CALL: u32 = 0xFF_FFFF;
/// `DL_VIEW_VERSION` (debuglink.h).
const VIEW_VERSION: u32 = 5;
/// boards/dm32/board.c:59, and `.power_default = 1` (:113).
const POWER_NAMES: [&str; 5] = ["L-", "L", "M", "M+", "H"];
const POWER_DEFAULT: u8 = 1;
/// boards/dm32/board.c:34-56: the transmit bands (the 220-230 MHz bench band left out: see the report).
const BANDS: [(u32, u32); 2] = [(136_000_000, 174_000_000), (400_000_000, 480_000_000)];
/// How long the sim's self-originated bursts last (not from the firmware: plausible lengths, an AFSK beacon and an
/// ARS registration).
const APRS_TX_MS: u32 = 1000;
const ARS_TX_MS: u32 = 300;
const EMERGENCY_TX_MS: u32 = 1000;
/// dmr_call.h:190 `DMR_CALL_TX_TAIL_HOLDS`.
const TX_TAIL_HOLDS: u32 = 3;
/// dmr_call.h:67 `DMR_CALL_TX_MAX_INFLIGHT`, dmr_call.h:44 `DMR_CALL_TX_TERMINATORS`, dmr_call.c:42 `VOICE_PERIOD_MS`.
const TX_MAX_INFLIGHT: u32 = 4;
const TX_TERMINATORS: u32 = 1;
const BURST_MS: u32 = 60;
/// sigtone.h:19 `SIG_AIR_END_GUARD_MS`, sigtone.h:22 `SIG_MAX_MS`.
const SIG_AIR_END_GUARD_MS: u32 = 100;
const SIG_MAX_MS: u32 = 900;
/// radio_sm.c:268-269 `PERMIT_HOLD_MIN_MS` / `PERMIT_HOLD_MAX_MS`; dmr_call.h:53 `DMR_CALL_PERMIT_MAX_MS`.
const PERMIT_HOLD_MIN_MS: u32 = 40;
const PERMIT_HOLD_MAX_MS: u32 = 600;
const DMR_PERMIT_MAX_MS: u32 = 400;
/// beep.c:32 `p_permit`: four 40 ms steps.
const DMR_PERMIT_TONE_MS: u32 = 160;
/// radio_sm.h:130 `RADIO_ROGER_STEP_MS`, two of them; radio_sm.h:132 `RADIO_SUBTONE_TAIL_MS`.
const ROGER_MS: u32 = 2 * 100;
const SUBTONE_TAIL_MS: u32 = 300;

// Actions (hal/hal_input.h:10-34) and gestures (:37-41).
const ACT_UP: u8 = 1;
const ACT_DOWN: u8 = 2;
const ACT_BACK: u8 = 6;
const ACT_PTT: u8 = 19;
const ACT_MONITOR: u8 = 20;
const ACT_EMERGENCY: u8 = 22;
const ACT_ENC_STEP: u8 = 23;
const ACT_COUNT: u8 = 47; // ACT_DMR_REPLAY added in build/current (hal_input.h:32)
const G_PRESS: u8 = 0;
const G_LONG: u8 = 1;
const G_REPEAT: u8 = 2;
const G_DOWN: u8 = 3;
const G_UP: u8 = 4;

/// The DM-32's key map (boards/dm32/board.c:62-84, bits from boards/dm32/dm32.h:33-35): bit, short action, long
/// action, raw edges, repeats.
const KEYMAP: [(u32, u8, u8, bool, bool); 21] = [
    (16, 5, 5, false, false),   // GREEN select
    (17, 6, 6, false, false),   // RED back
    (12, 1, 1, false, true),    // UP
    (13, 2, 2, false, true),    // DOWN
    (14, 3, 24, false, true),   // LEFT / user 1
    (15, 4, 27, false, true),   // RIGHT / user 4
    (10, 7, 7, false, false),   // * quick
    (11, 8, 8, false, false),   // # context
    (0, 9, 9, false, false),    // digits
    (1, 10, 10, false, false),  //
    (2, 11, 11, false, false),  //
    (3, 12, 12, false, false),  //
    (4, 13, 13, false, false),  //
    (5, 14, 14, false, false),  //
    (6, 15, 15, false, false),  //
    (7, 16, 16, false, false),  //
    (8, 17, 17, false, false),  //
    (9, 18, 18, false, false),  //
    (18, 20, 20, true, false),  // SK1 monitor
    (19, 39, 25, false, false), // SK2 A/B, user 2
    (20, 19, 19, true, false),  // PTT
];
const PTT_BIT: u32 = 20;

/// The test TX limit as the firmware holds it (tx_limit.c:8-10): a block flag and up to ten frequencies. The view
/// shows only the count; the sim keeps the list, so a test can check where a transmission was allowed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fence {
    pub block: bool,
    pub hz: Vec<u32>,
}

impl Fence {
    /// tx_limit.c:28-43 `tx_limit_allows`.
    pub fn allows(&self, hz: u32) -> bool {
        !self.block && (self.hz.is_empty() || self.hz.contains(&hz))
    }

    /// debuglink_view.c:93-97: `block`, else `list` with n frequencies, else `off`.
    fn key(&self) -> &'static str {
        if self.block {
            "block"
        } else if self.hz.is_empty() {
            "off"
        } else {
            "list"
        }
    }
}

/// One keying of the transmitter: where, and its time on air in ms, RF time, tails included (the DMR over held for
/// an end tone, the FM roger and DCS tail). `ms` grows while the transmission is on, and a transmission cut by a
/// restart ends there. PTT's `max_ms` bounds the PTT LINE, not this: a DMR over can stay on air after the line
/// drops up to `(1 + DMR_CALL_TX_TAIL_HOLDS)` superframes plus `(DMR_CALL_TX_MAX_INFLIGHT +
/// DMR_CALL_TX_TERMINATORS)` bursts, 4 x 360 + 5 x 60 = 1740 ms; an FM carrier up to its end tone plus the 300 ms DCS
/// tail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TxEvent {
    pub hz: u32,
    pub ms: u32,
}

/// The VFO in use, as the user set it at the radio ([`crate::SimHandle::set_live_vfo`]). `mode` and power are the
/// VFO's own (`vfo_ch`); the defaults: FM, no tones, the board's default power, CC 1 TS 1, no talk target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveVfo {
    pub rx_hz: u32,
    pub tx_hz: u32,
    pub dmr: bool,
    pub rx_only: bool,
    pub color_code: u8,
    pub ts: u8,
    /// The DMR talk target: ID and private.
    pub target: Option<(u32, bool)>,
}

impl Default for LiveVfo {
    fn default() -> Self {
        Self {
            rx_hz: 145_500_000,
            tx_hz: 145_500_000,
            dmr: false,
            rx_only: false,
            color_code: 1,
            ts: 1,
            target: None,
        }
    }
}

/// The radio's transmit tone settings: what keeps the transmitter keyed after PTT is let go, or delays its key-up.
/// The defaults are the firmware's (radio_sm.c:220-247 `radio_settings_default` memsets, then `talk_permit = true`;
/// every signaling output `SIG_OUT_DEFAULT`, `roger_beep` off); set them to the radio's settings under test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TxTones {
    /// DMR talk permit before key-up (`set.talk_permit`, the DM-32 has `CAP_BEEP_NOT_ON_AIR`: radio_sm.c:2068-2071,
    /// 3022-3025): the over keys once the permit tone (`p_permit`, 4 x 40 ms, beep.c:32) has played, held at least
    /// `PERMIT_HOLD_MIN_MS` 40 and at most `DMR_CALL_PERMIT_MAX_MS` 400 (dmr_call.c:1800-1806, 1964-1982). Not on a
    /// no-beep channel. `None`: keys at once.
    pub dmr_permit_ms: Option<u32>,
    /// DMR end tone on air (the END event's output air / both): the tone chain's length in ms. After release the over
    /// is held at each superframe boundary while the tone still plays, up to `DMR_CALL_TX_TAIL_HOLDS` (3) superframes
    /// (dmr_call.h:185-190; dmr_call.c:1516-1520, 1546, 1603; radio_sm.c:2959-2981 via ptt_release :8034-8043). The
    /// firmware adds `SIG_AIR_END_GUARD_MS` 100 of silence after it (sigtone.h:19). Not on a no-beep channel.
    pub dmr_end_tone_ms: Option<u32>,
    /// FM roger beep (`set.roger_beep` classic, the END output default): two 100 ms tones keyed after release
    /// (radio_sm.c:6940-6951, 7958-7966; `RADIO_ROGER_STEP_MS` radio_sm.h:130).
    pub fm_roger: bool,
    /// FM end tone on air (END output air / both), its length in ms, in place of the roger beep; not on a no-beep
    /// channel (radio_sm.c:6952-6953, 7961-7962).
    pub fm_end_tone_ms: Option<u32>,
    /// FM talk permit before keying (`talk_permit` with a permit style other than the default): keying waits for the
    /// tone, 40 to 600 ms (`PERMIT_HOLD_MIN_MS` / `_MAX_MS`, radio_sm.c:268-269, 7774-7788, 7945-7951); the transmit
    /// check runs again then. Not on a no-beep channel.
    pub fm_permit_ms: Option<u32>,
}

impl Default for TxTones {
    fn default() -> Self {
        Self {
            dmr_permit_ms: Some(DMR_PERMIT_TONE_MS),
            dmr_end_tone_ms: None,
            fm_roger: false,
            fm_end_tone_ms: None,
            fm_permit_ms: None,
        }
    }
}

/// An MMDVM parrot: a group call to talkgroup `id` is answered by a private call from `id` to the radio's own ID,
/// as long as the call it heard, `delay_ms` after it ended (or `late_ms` after, when set: a parrot answering late).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parrot {
    pub id: u32,
    pub delay_ms: u32,
    pub answer: bool,
    pub late_ms: Option<u32>,
}

/// The radio's own traffic waiting to go out, in the firmware's words (debuglink.md 3.7; the keys of `dmr_data` 8,
/// `dmr_ext` 10, `roam` 12, `aprs` 13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// `data.busy`.
    pub data_busy: bool,
    /// `data.sms_state`, `data.signal_state`: `req_key` (idle queued sending ok failed).
    pub sms_state: String,
    pub signal_state: String,
    /// `data.ars_state`: `ars_key` (off registering registered refused no_answer).
    pub ars_state: String,
    /// `data.ars_next_ms`: when the next registration is due, firmware uptime, 0 none (dmrDataService.h:195). When
    /// it falls due, the radio sends a registration burst on its channel (through the fence).
    pub ars_next_ms: u32,
    /// `em.state`: `em_state_key` (idle alarm hot_mic active failed).
    pub em_state: String,
    /// `aprs.rf_active`, `aprs.msg_pending`.
    pub aprs_rf_active: bool,
    pub aprs_msg_pending: u32,
    /// `aprs.next_s`: seconds to the next beacon from when this is set (`None`: -1, none). When it falls due the
    /// radio sends a beacon on its channel's TX frequency (through the fence).
    pub aprs_next_s: Option<u32>,
    /// `roam.state` (off watch search survey locked) and `roam.pending` (none weak tx_fail manual check stale).
    pub roam_state: String,
    pub roam_pending: String,
}

impl Default for Pending {
    fn default() -> Self {
        Self {
            data_busy: false,
            sms_state: "idle".into(),
            signal_state: "idle".into(),
            ars_state: "off".into(),
            ars_next_ms: 0,
            em_state: "idle".into(),
            aprs_rf_active: false,
            aprs_msg_pending: 0,
            aprs_next_s: None,
            roam_state: "off".into(),
            roam_pending: "none".into(),
        }
    }
}

/// A channel as the radio runs it, from the codeplug.
#[derive(Debug, Clone)]
struct Chan {
    number: u16,
    name: String,
    rx_hz: u32,
    tx_hz: u32,
    dmr: bool,
    rx_only: bool,
    wide: bool,
    /// `no_beep`: no talk permit, no end tone on air.
    no_beep: bool,
    /// The codeplug's RX and TX tones (`ch.rx_tone` / `ch.tx_tone`).
    rx_tone: Tone,
    tx_tone: Tone,
    /// Raw power byte: 0 the radio's default, n level n - 1.
    power: u8,
    color_code: u8,
    ts: u8,
    contact: u16,
    rx_list: u8,
    /// The talk target: ID and private.
    target: Option<(u32, bool)>,
    /// The groups the RX list adds.
    listen: Vec<u32>,
}

#[derive(Debug, Clone)]
struct ZoneDef {
    name: String,
    /// Indexes into `chans` (members naming no channel dropped: `find_channel` skips what `channel_read` cannot read,
    /// radio_sm.c:1303-1314).
    chans: Vec<usize>,
}

/// Why the transmitter is keyed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TxWhy {
    Ptt,
    /// A burst the radio sends by itself (beacon, registration, emergency, the tone burst): `tx_auto`.
    Auto,
}

#[derive(Debug, Clone)]
struct Tx {
    /// Key-up: RF on (after a talk permit).
    start: u32,
    /// The radio core's `tx_start_ms` (`tx_elapsed_ms` counts from it): PTT down in DMR, set before the permit
    /// (radio_sm.c:3011-3016); key-up in FM (`fm_key`, radio_sm.c:7723-7741).
    elapsed_from: u32,
    /// Waiting for the talk permit to play: not on air until this time (DMR: radio state `tx`, DMR phase
    /// `tx_permit`; FM: the radio core has not keyed yet).
    permit_until: Option<u32>,
    hz: u32,
    rx_hz: u32,
    no_beep: bool,
    dcs_tx: bool,
    log: usize,
    why: TxWhy,
    dmr: bool,
    dst: u32,
    group: bool,
    /// When it leaves the air: a DMR tail, an automatic burst's end.
    end_at: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AirState {
    /// Not started.
    Waiting,
    /// Started while we transmitted: heard from our TX end if still on (late entry).
    Deferred,
    /// Being received.
    Heard,
    /// Not heard (another channel, a collision) or over.
    Gone,
}

/// A transmission by another station.
#[derive(Debug, Clone)]
struct AirCall {
    src: u32,
    dst: u32,
    group: bool,
    start: u32,
    end: u32,
    rx_hz: u32,
    state: AirState,
}

#[derive(Debug, Clone, Copy)]
struct KeyHold {
    mask: u32,
    until: u32,
    /// The UI event and when it happens: (time, action, long, steps).
    event: Option<(u32, u8, bool, u32)>,
}

#[derive(Debug, Clone, Copy, Default)]
struct CallView {
    src: u32,
    dst: u32,
    group: bool,
    start: u32,
    active: bool,
    /// While receiving: the call heard is played (not RXC_OTHER).
    played: bool,
    /// `call.ms` at the call's last phase change (its start, our release): what the radio published then.
    phase_ms: u32,
}

/// The live state.
pub(crate) struct Live {
    chans: Vec<Chan>,
    zones: Vec<ZoneDef>,
    contacts: Vec<(u16, u32, bool)>,
    pub(crate) own_id: u32,
    /// Built from the codeplug as of this many reloads.
    pub(crate) reloads: u32,
    zone: usize,
    pos: usize,
    /// The VFO in use, in place of the channel at `zone` / `pos` (`view.vfo`).
    vfo: Option<Chan>,
    pub(crate) power: u8,
    mode_override: Option<u8>,
    /// RADIO op 10's (RX, TX) tones in place of the channel's, until the channel changes or op 12.
    tone_override: Option<(Tone, Tone)>,
    target_override: Option<(u32, bool)>,
    monitor: bool,
    scan: &'static str,
    scan_from: usize,
    screen: String,
    focus: u32,

    pub(crate) fence: Fence,
    refused: u32,
    last_hz: u32,
    denied: Option<&'static str>,
    pub(crate) deny_beeps: u32,

    ptt_held: bool,
    ptt_until: u32,
    /// The PTT line as the radio core last saw it (for its edges).
    ptt_line: bool,
    key: Option<KeyHold>,
    key_released: Option<u32>,
    last_radio_op: Option<u32>,

    tx: Option<Tx>,
    tx_end: Option<u32>,
    last_tx_ms: u32,
    tx_auto: bool,
    tx_log: Vec<TxEvent>,
    pub(crate) tones: TxTones,

    air: Vec<AirCall>,
    rx: Option<usize>,
    call: CallView,
    last: Option<(u32, u32, bool, u32)>,
    rx_calls: u32,
    rx_played: u32,
    rx_private: u32,
    tx_calls: u32,
    tx_denied: u32,
    parrot: Option<Parrot>,
    /// `cfg.listen.hear_all`: private calls to other IDs are played too (dmr_call.c:597). Configuration: kept over
    /// a restart.
    pub(crate) hear_all: bool,

    pending: Pending,
    aprs_due: Option<u32>,
    pub(crate) test_tone: bool,
    pub(crate) voice_capture: bool,
    /// Test hook: `scan.built=0` (a build without the scanner) while dual watch can still be active.
    pub(crate) scan_unbuilt: bool,
    /// Test hooks: a build without the tone burst (op 23 UNAVAILABLE), or one whose op 23 on / off is refused.
    pub(crate) tone_burst_built: bool,
    pub(crate) burst_refuse_on: bool,
    pub(crate) burst_refuse_off: bool,
    /// Test hook: RADIO op 7 steps up answer UNAVAILABLE (steps down still go).
    pub(crate) power_up_refuse: bool,
    /// The 1750 Hz tone is sounding (`view.tone_burst`), from op 23 on until off, `burst_end`, PTT up or the end of
    /// the transmission.
    burst_on: bool,
    /// When a burst under a held PTT ends by itself (`burst_end_ms`); a self-keyed burst ends with its `end_at`.
    burst_end: Option<u32>,
    /// The modes the build runs, by `radio_mode_t` (0 FM, 1 DMR, 2 P25, 3 NXDN, 4 YSF, 5 M17), from VERSION's
    /// `features=` (`build_modes_now` lists a mode only where the board runs it, build_info.c:239-268).
    pub(crate) modes: [bool; 6],
    voice_test: bool,
    vcap_want: u8,
    serial: u32,
    req_handled: u32,
}

/// `a` is at or before `now`, on the wrapping u32 clock.
fn due(at: u32, now: u32) -> bool {
    now.wrapping_sub(at) as i32 >= 0
}

/// Strings as `dl_text_kv_str` prints them: control characters as `?` (debuglink.md 3.7 "Value forms").
fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn line(t: &mut String, k: &str, v: impl std::fmt::Display) {
    t.push_str(&format!("{k}={v}\n"));
}

impl Live {
    /// The live state of a radio whose codeplug is `image` (the bytes at physical 0x700000).
    pub(crate) fn new(image: &[u8], reloads: u32) -> Self {
        // R2g: the simulated radio's family
        let cp = model::decode(&Image::from_bytes(image), Family::Fork);
        let contacts: Vec<(u16, u32, bool)> = cp
            .contacts()
            .iter()
            .map(|c| (c.number(), c.id, c.call == CallType::Private))
            .collect();
        let groups_of = |list: u8| -> Vec<u32> {
            cp.rx_lists()
                .iter()
                .filter(|l| list != 0 && l.number() == list)
                .flat_map(|l| l.members().iter())
                .filter_map(|m| contacts.iter().find(|c| c.0 == *m))
                .filter(|c| !c.2)
                .map(|c| c.1)
                .collect()
        };
        let chans: Vec<Chan> = cp
            .channels()
            .iter()
            .map(|e| {
                let c = &e.channel;
                let target = contacts
                    .iter()
                    .find(|k| c.tx_contact() != 0 && k.0 == c.tx_contact())
                    .map(|k| (k.1, k.2));
                Chan {
                    number: c.number(),
                    name: c.name.clone(),
                    rx_hz: c.rx_hz,
                    tx_hz: c.tx_hz,
                    dmr: c.dmr,
                    rx_only: c.flags.rx_only,
                    wide: c.flags.wide_25k,
                    no_beep: c.flags.no_beep,
                    rx_tone: c.rx_tone,
                    tx_tone: c.tx_tone,
                    power: c.power,
                    color_code: c.color_code,
                    ts: if c.ts2 { 2 } else { 1 },
                    contact: c.tx_contact(),
                    rx_list: c.rx_list(),
                    target,
                    listen: groups_of(c.rx_list()),
                }
            })
            .collect();
        let zones = cp
            .zones()
            .iter()
            .map(|z| ZoneDef {
                name: z.name.clone(),
                chans: z
                    .channels()
                    .iter()
                    .filter_map(|n| chans.iter().position(|c| c.number == *n))
                    .collect(),
            })
            .collect();
        let mut l = Live {
            chans,
            zones,
            contacts,
            own_id: cp.general.dmr_id.unwrap_or(0),
            reloads,
            zone: 0,
            pos: 0,
            vfo: None,
            power: POWER_DEFAULT,
            mode_override: None,
            tone_override: None,
            target_override: None,
            monitor: false,
            scan: "off",
            scan_from: 0,
            screen: "home".into(),
            focus: 0,
            fence: Fence::default(),
            refused: 0,
            last_hz: 0,
            denied: None,
            deny_beeps: 0,
            ptt_held: false,
            ptt_until: 0,
            ptt_line: false,
            key: None,
            key_released: None,
            last_radio_op: None,
            tx: None,
            tx_end: None,
            last_tx_ms: 0,
            tx_auto: false,
            tx_log: Vec::new(),
            tones: TxTones::default(),
            air: Vec::new(),
            rx: None,
            call: CallView::default(),
            last: None,
            rx_calls: 0,
            rx_played: 0,
            rx_private: 0,
            tx_calls: 0,
            tx_denied: 0,
            parrot: None,
            hear_all: false,
            pending: Pending::default(),
            aprs_due: None,
            test_tone: true,
            voice_capture: false,
            scan_unbuilt: false,
            tone_burst_built: true,
            burst_refuse_on: false,
            burst_refuse_off: false,
            power_up_refuse: false,
            burst_on: false,
            burst_end: None,
            modes: [true, true, false, false, false, false],
            voice_test: false,
            vcap_want: 0,
            serial: 0,
            req_handled: 0,
        };
        l.power = l.channel_power();
        l
    }

    /// The codeplug changed (a CPS session ended with a commit): the channel tables again, the position kept where
    /// it still exists.
    pub(crate) fn reload(&mut self, image: &[u8], reloads: u32) {
        let fresh = Live::new(image, reloads);
        self.chans = fresh.chans;
        self.zones = fresh.zones;
        self.contacts = fresh.contacts;
        self.own_id = fresh.own_id;
        self.reloads = reloads;
        if self.zone >= self.zones.len() {
            self.zone = 0;
        }
        if self.pos >= self.zones.get(self.zone).map_or(0, |z| z.chans.len()) {
            self.pos = 0;
        }
    }

    /// A restart (power cycle, reboot): everything in RAM back to its start, the channel position kept (it is a
    /// stored setting). The fence is RAM only, "a restart clears it" (debuglink.md 3.8 op 35; tx_limit.c statics).
    /// The world (the TX log, the parrot, the build's features) stays; calls on air are dropped with the old clock.
    pub(crate) fn restart(&mut self, now: u32) {
        // a transmission cut by the restart ends here, its time on air as far as it got
        if let Some(tx) = self.tx.take()
            && tx.permit_until.is_none()
        {
            self.tx_log[tx.log].ms = now.wrapping_sub(tx.start);
        }
        let mut fresh = Live {
            chans: std::mem::take(&mut self.chans),
            zones: std::mem::take(&mut self.zones),
            contacts: std::mem::take(&mut self.contacts),
            tx_log: std::mem::take(&mut self.tx_log),
            ..Live::new(&[], self.reloads)
        };
        fresh.own_id = self.own_id;
        fresh.zone = self.zone;
        fresh.pos = self.pos;
        fresh.vfo = self.vfo.take(); // the VFO mode and its settings are stored settings
        fresh.parrot = self.parrot;
        fresh.hear_all = self.hear_all;
        fresh.test_tone = self.test_tone;
        fresh.voice_capture = self.voice_capture;
        fresh.tones = self.tones;
        fresh.modes = self.modes;
        fresh.tone_burst_built = self.tone_burst_built;
        fresh.burst_refuse_on = self.burst_refuse_on;
        fresh.burst_refuse_off = self.burst_refuse_off;
        fresh.power_up_refuse = self.power_up_refuse;
        fresh.power = fresh.channel_power();
        *self = fresh;
    }

    fn chan(&self) -> Option<&Chan> {
        if let Some(v) = &self.vfo {
            return Some(v);
        }
        let z = self.zones.get(self.zone)?;
        self.chans.get(*z.chans.get(self.pos)?)
    }

    /// The VFO put in use, or left (`None`: back on the channel at the zone position), by hand at the radio.
    pub(crate) fn set_vfo(&mut self, v: Option<LiveVfo>) {
        self.vfo = v.map(|v| Chan {
            number: 0,
            // the VFO A record's name (cps_openfw.c `vfo_record`)
            name: "VFO A".into(),
            rx_hz: v.rx_hz,
            tx_hz: v.tx_hz,
            dmr: v.dmr,
            rx_only: v.rx_only,
            wide: false,
            no_beep: false,
            rx_tone: Tone::None,
            tx_tone: Tone::None,
            power: 0,
            color_code: v.color_code,
            ts: v.ts,
            contact: 0,
            rx_list: 0,
            target: v.target,
            listen: Vec::new(),
        });
        self.mode_override = None;
        self.tone_override = None;
        self.target_override = None;
        self.power = self.channel_power();
        self.serial += 1;
    }

    /// The current channel's colour code and time slot changed (test setup: an edit by hand at the radio).
    pub(crate) fn set_cc_ts(&mut self, cc: u8, ts: u8) {
        let Some(&i) = self
            .zones
            .get(self.zone)
            .and_then(|z| z.chans.get(self.pos))
        else {
            return;
        };
        if let Some(c) = self.chans.get_mut(i) {
            c.color_code = cc;
            c.ts = ts;
        }
    }

    /// radio_sm.c:458-464 `channel_power`: the codeplug's level, or the board's default.
    fn channel_power(&self) -> u8 {
        match self.chan().map(|c| c.power) {
            Some(p) if p != 0 && usize::from(p - 1) < POWER_NAMES.len() => p - 1,
            _ => POWER_DEFAULT,
        }
    }

    fn is_dmr(&self) -> bool {
        match self.mode_override {
            Some(m) => m == 1,
            None => self.chan().is_some_and(|c| c.dmr),
        }
    }

    fn mode_key(&self) -> &'static str {
        // debuglink_view.c:63-67 `mode_key`
        match self.mode_override.unwrap_or(u8::from(self.is_dmr())) {
            0 => "fm",
            1 => "dmr",
            2 => "p25",
            3 => "nxdn",
            4 => "ysf",
            5 => "m17",
            _ => "?",
        }
    }

    fn target(&self) -> Option<(u32, bool)> {
        self.target_override
            .or_else(|| self.chan().and_then(|c| c.target))
    }

    pub(crate) fn transmitting(&self) -> bool {
        self.tx.is_some()
    }

    pub(crate) fn ptt_down(&self, now: u32) -> bool {
        self.ptt_line_now(now)
    }

    /// The PTT line: the PTT slot (input_task.c:421-441) or an injected hold of the PTT key's bit.
    fn ptt_line_now(&self, now: u32) -> bool {
        let slot = self.ptt_held && !due(self.ptt_until, now);
        let key = self
            .key
            .is_some_and(|k| k.mask & (1 << PTT_BIT) != 0 && !due(k.until, now));
        slot || key
    }

    // ---- time ----

    /// The earliest timed event at or before `now`.
    fn next_event(&self, now: u32) -> Option<u32> {
        let mut ts: Vec<u32> = Vec::new();
        if self.ptt_held {
            ts.push(self.ptt_until);
        }
        if let Some(k) = self.key {
            if let Some((t, ..)) = k.event {
                ts.push(t);
            }
            ts.push(k.until);
        }
        if let Some(tx) = &self.tx {
            ts.extend(tx.permit_until);
            ts.extend(tx.end_at);
        }
        ts.extend(self.burst_end);
        for c in &self.air {
            match c.state {
                AirState::Waiting => ts.push(c.start),
                AirState::Heard | AirState::Deferred => ts.push(c.end),
                AirState::Gone => {}
            }
        }
        ts.extend(self.aprs_due);
        if self.pending.ars_next_ms != 0 {
            ts.push(self.pending.ars_next_ms);
        }
        ts.into_iter()
            .filter(|&t| due(t, now))
            .max_by_key(|&t| now.wrapping_sub(t))
    }

    /// Run every timed event up to `now`, each at its own time.
    pub(crate) fn tick(&mut self, now: u32) {
        let mut guard = 0;
        while let Some(t) = self.next_event(now) {
            self.fire(t);
            guard += 1;
            assert!(guard < 100_000, "live events do not settle");
        }
    }

    fn fire(&mut self, t: u32) {
        // the PTT slot's time-out (debuglink.md 3.5: released when it expires)
        if self.ptt_held && due(self.ptt_until, t) {
            self.ptt_held = false;
            self.sync_ptt(t);
        }
        if let Some(mut k) = self.key {
            if let Some((at, action, long, steps)) = k.event
                && due(at, t)
            {
                k.event = None;
                self.key = Some(k);
                self.ui_event(t, action, long, steps);
            }
            if due(k.until, t) {
                self.key = None;
                self.key_released = Some(k.until);
                self.sync_ptt(t);
            }
        }
        if let Some(at) = self.tx.as_ref().and_then(|x| x.permit_until)
            && due(at, t)
        {
            self.permit_done(at);
        }
        if let Some(end) = self.burst_end
            && due(end, t)
        {
            self.burst_on = false; // radio_sm.c:11510: its "off" never came; the key stays
            self.burst_end = None;
        }
        if let Some(end) = self.tx.as_ref().and_then(|x| x.end_at)
            && due(end, t)
        {
            self.tx_finish(end);
        }
        for i in 0..self.air.len() {
            let c = &self.air[i];
            match c.state {
                AirState::Heard | AirState::Deferred if due(c.end, t) => self.air_end(i, c.end),
                _ => {}
            }
        }
        for i in 0..self.air.len() {
            if self.air[i].state == AirState::Waiting && due(self.air[i].start, t) {
                self.air_start(i, self.air[i].start);
            }
        }
        if let Some(at) = self.aprs_due
            && due(at, t)
        {
            if self.transmitting() {
                self.aprs_due = Some(t.wrapping_add(100)); // after the transmission on air
            } else {
                self.aprs_due = None;
                if let Some(hz) = self.chan().map(|c| c.tx_hz) {
                    self.auto_tx(t, hz, APRS_TX_MS);
                }
            }
        }
        let ars = self.pending.ars_next_ms;
        if ars != 0 && due(ars, t) {
            if self.transmitting() {
                self.pending.ars_next_ms = t.wrapping_add(100);
            } else {
                self.pending.ars_next_ms = 0;
                if self.is_dmr()
                    && let Some(hz) = self.chan().map(|c| c.tx_hz)
                {
                    let sent = self.auto_tx(t, hz, ARS_TX_MS);
                    self.pending.ars_state = if sent { "registered" } else { "no_answer" }.into();
                }
            }
        }
    }

    // ---- the transmitter ----

    /// radio_sm.c:1731-1748 `key_rf` ("The test TX limit applies to all RF keying"): every keying goes through the test TX limit, which counts what it refuses
    /// (tx_limit.c:45-49). True when keyed.
    fn key_tx(&mut self, hz: u32) -> bool {
        if !self.fence.allows(hz) {
            self.refused += 1;
            self.last_hz = hz;
            return false;
        }
        true
    }

    /// radio_sm.c:1799-1866 `tx_check`, in its order: the TX limit (denied as `inhibit`), no TX frequency, an RX-only
    /// channel, a frequency outside the bands. `count`: PTT's own check counts the limit's refusal
    /// (radio_sm.c:7891-7897); the FM permit's re-check does not (:7783-7787). `None`: allowed.
    fn tx_check(&mut self, count: bool) -> Option<&'static str> {
        let Some(c) = self.chan() else {
            return Some("no_freq");
        };
        let (hz, rx_only) = (c.tx_hz, c.rx_only);
        if !self.fence.allows(hz) {
            if count {
                self.refused += 1;
                self.last_hz = hz;
            }
            return Some("inhibit");
        }
        if hz == 0 {
            return Some("no_freq");
        }
        if rx_only {
            return Some("rx_only");
        }
        if !BANDS.iter().any(|&(lo, hi)| (lo..=hi).contains(&hz)) {
            return Some("band");
        }
        None
    }

    /// radio_sm.c:1885-1903 `deny`: state `tx_denied`, the reason, the deny beep.
    fn deny(&mut self, why: &'static str) {
        self.denied = Some(why);
        self.deny_beeps += 1;
        if self.is_dmr() {
            self.tx_denied += 1;
        }
    }

    /// The PTT line changed: the radio core's PTT edges (radio_sm.c `ptt_down` :7817, `ptt_up` :8087).
    fn sync_ptt(&mut self, t: u32) {
        let line = self.ptt_line_now(t);
        if line == self.ptt_line {
            return;
        }
        self.ptt_line = line;
        if line {
            self.ptt_edge_down(t);
        } else {
            self.ptt_edge_up(t);
        }
    }

    /// radio_sm.c:7817-7956 `ptt_down`: the reception ends, `tx_check`, then DMR waits for its talk permit
    /// (`dmr_ptt_down` :2984-3032, radio state `tx` from there) and FM for its own when set (:7945-7951, state
    /// unchanged), else keys.
    fn ptt_edge_down(&mut self, t: u32) {
        if self.transmitting() {
            return; // an automatic burst is on: not modelled further
        }
        self.end_reception(t);
        if let Some(why) = self.tx_check(true) {
            self.deny(why);
            return;
        }
        let c = self.chan().expect("tx_check found a channel").clone();
        let dmr = self.is_dmr();
        let permit = if c.no_beep {
            None
        } else if dmr {
            self.tones
                .dmr_permit_ms
                .map(|ms| ms.clamp(PERMIT_HOLD_MIN_MS, DMR_PERMIT_MAX_MS))
        } else {
            self.tones
                .fm_permit_ms
                .map(|ms| ms.clamp(PERMIT_HOLD_MIN_MS, PERMIT_HOLD_MAX_MS))
        };
        // DMR arms the keying through the TX limit once, at PTT down and before its permit (radio_sm.c:2999-3006
        // `dmr_ptt_down`); FM keys (fm_key -> key_rf) only once its permit has played
        if (dmr || permit.is_none()) && !self.key_tx(c.tx_hz) {
            return;
        }
        self.tx_arm(t, &c, TxWhy::Ptt, None, permit.map(|ms| t.wrapping_add(ms)));
    }

    /// The talk permit has played. DMR: the stack keys (dmr_call.c:1964-1982 -> `tx_start_voice`) with no TX limit
    /// check: the keying was armed at PTT down, and a limit set since does not reach an armed keying (the only checks
    /// are radio_sm.c:1740 `key_rf` and :1817 `tx_check`; tx_limit.c:13-26 only changes the list). FM: checks again
    /// (radio_sm.c:7774-7788, uncounted), then `fm_key` -> `key_rf` (radio_sm.c:1731-1748, counted).
    fn permit_done(&mut self, t: u32) {
        let Some(tx) = self.tx.take() else {
            return;
        };
        if !tx.dmr {
            if let Some(why) = self.tx_check(false) {
                self.deny(why);
                return;
            }
            if !self.key_tx(tx.hz) {
                self.deny("refused");
                return;
            }
        }
        self.tx = Some(tx);
        self.key_up(t);
    }

    /// radio_sm.c:7997-8085 `ptt_release`, :6815-6829: a refusal goes back to idle; let go during a talk permit, never
    /// keyed (:8009-8012); DMR stays on air to a superframe boundary, held up to three more while an end tone plays;
    /// FM keeps the roger beep or end tone (:7958-7966), then a DCS tail (:6885-6893, 6857-6881), then unkeys.
    fn ptt_edge_up(&mut self, t: u32) {
        if self.denied.take().is_some() {
            return;
        }
        let tones = self.tones;
        let Some(tx) = self.tx.clone() else {
            return;
        };
        if tx.why != TxWhy::Ptt || tx.end_at.is_some() {
            return;
        }
        // PTT up ends the tone with the transmission it was in (radio_sm.c `ptt_release`)
        self.burst_on = false;
        self.burst_end = None;
        if tx.permit_until.is_some() {
            self.tx = None;
            return;
        }
        let end = if tx.dmr {
            // dmr_call.c:1546: the over ends at a superframe boundary after the release, held while the end tone
            // still plays (tx_tail_hold, :1516-1520), at most DMR_CALL_TX_TAIL_HOLDS boundaries (:1603)
            let on = t.wrapping_sub(tx.start);
            let mut end = tx
                .start
                .wrapping_add(on.div_ceil(SUPERFRAME_MS).max(1) * SUPERFRAME_MS);
            if let Some(ms) = tones.dmr_end_tone_ms.filter(|_| !tx.no_beep) {
                let busy_until = t.wrapping_add(ms.min(SIG_MAX_MS) + SIG_AIR_END_GUARD_MS);
                let mut holds = 0;
                while holds < TX_TAIL_HOLDS && !due(busy_until, end) {
                    end = end.wrapping_add(SUPERFRAME_MS);
                    holds += 1;
                }
            }
            // At that boundary the stack queues the terminator after the bursts already queued ahead of the air
            // (dmr_call.c:1546-1547 -> `tx_terminate` :1409-1420): the air carries up to DMR_CALL_TX_MAX_INFLIGHT
            // bursts and DMR_CALL_TX_TERMINATORS more (dmr_call.h:44, 67), a burst per VOICE_PERIOD_MS
            // (dmr_call.c:42). The sim takes the worst case, the queue full.
            end.wrapping_add((TX_MAX_INFLIGHT + TX_TERMINATORS) * BURST_MS)
        } else {
            let tone = match (tones.fm_end_tone_ms, tones.fm_roger) {
                (Some(ms), _) if !tx.no_beep => ms,
                (Some(_), _) => 0, // an end tone output, on a no-beep channel: none
                (None, true) => ROGER_MS,
                (None, false) => 0,
            };
            let tail = if tx.dcs_tx { SUBTONE_TAIL_MS } else { 0 };
            t.wrapping_add(tone + tail)
        };
        if end == t {
            self.tx_finish(t);
            return;
        }
        if let Some(x) = self.tx.as_mut() {
            x.end_at = Some(end);
        }
        if tx.dmr {
            // the phase goes tx_voice -> tx_ending: the radio publishes call.ms now (dmr_call.c:2448-2450)
            self.call.phase_ms = t.wrapping_sub(self.call.start);
        }
    }

    /// The transmitter armed for channel `c`: keyed at once, or after a talk permit (`permit_until`).
    fn tx_arm(
        &mut self,
        t: u32,
        c: &Chan,
        why: TxWhy,
        end_at: Option<u32>,
        permit_until: Option<u32>,
    ) {
        let (dst, private) = self.target().unwrap_or((0, false));
        self.tx = Some(Tx {
            start: t,
            elapsed_from: t,
            permit_until,
            hz: c.tx_hz,
            rx_hz: c.rx_hz,
            no_beep: c.no_beep,
            // a DCS TX tone, the temporary one included: the FM tail (hrc7000.c:353-360 `hrc7000_tx_tail` only
            // with CDCSS; radio_sm.c:6857-6881)
            dcs_tx: matches!(self.tones().1, Tone::Dcs { .. }),
            log: usize::MAX,
            why,
            dmr: self.is_dmr(),
            dst,
            group: !private,
            end_at,
        });
        self.denied = None;
        if self.tx.as_ref().is_some_and(|x| x.dmr) {
            self.last_tx_ms = if t != 0 { t } else { 1 }; // radio_sm.c:3013
            self.tx_auto = why == TxWhy::Auto;
        }
        if permit_until.is_none() {
            self.key_up(t);
        }
    }

    /// RF on. radio_sm.c:3011-3016 (DMR), 7723-7772 `fm_key`: state `tx`, `last_tx_ms`, `tx_deny` none. In DMR the
    /// call view is our own call from key-up: src our ID, dst the target, group = !private (dmr_call.c:1715-1732
    /// `tx_start_voice`, which also counts `tx_calls`), and `call.ms` runs until the transmission ends
    /// (dmr_call.c:2445-2446).
    fn key_up(&mut self, t: u32) {
        let own = self.own_id;
        let tx = self.tx.as_mut().expect("armed");
        tx.permit_until = None;
        tx.start = t;
        self.tx_log.push(TxEvent { hz: tx.hz, ms: 0 });
        tx.log = self.tx_log.len() - 1;
        let (why, dmr, dst, group) = (tx.why, tx.dmr, tx.dst, tx.group);
        if !dmr {
            tx.elapsed_from = t;
            self.last_tx_ms = if t != 0 { t } else { 1 };
            self.tx_auto = why == TxWhy::Auto;
        }
        if dmr && why == TxWhy::Ptt {
            self.tx_calls += 1;
            self.call = CallView {
                src: own,
                dst,
                group,
                start: t,
                active: true,
                played: false,
                phase_ms: 0,
            };
        }
    }

    /// A burst the radio sends by itself, through the fence. True when it went out.
    fn auto_tx(&mut self, t: u32, hz: u32, ms: u32) -> bool {
        if !self.key_tx(hz) {
            return false;
        }
        let mut c = self.chan().cloned().unwrap_or(Chan {
            number: 0,
            name: String::new(),
            rx_hz: hz,
            tx_hz: hz,
            dmr: false,
            rx_only: false,
            wide: false,
            no_beep: true,
            rx_tone: Tone::None,
            tx_tone: Tone::None,
            power: 0,
            color_code: 0,
            ts: 1,
            contact: 0,
            rx_list: 0,
            target: None,
            listen: Vec::new(),
        });
        c.tx_hz = hz;
        self.end_reception(t);
        self.tx_arm(t, &c, TxWhy::Auto, Some(t.wrapping_add(ms)), None);
        true
    }

    fn tx_finish(&mut self, t: u32) {
        let Some(tx) = self.tx.take() else {
            return;
        };
        let len = t.wrapping_sub(tx.start);
        self.tx_log[tx.log].ms = len;
        self.tx_end = Some(t);
        self.burst_on = false;
        self.burst_end = None;
        if tx.dmr && tx.why == TxWhy::Ptt {
            // call.ms back to 0, src / dst kept (radio_sm.c:2686-2703 copies them only while not idle)
            self.call.active = false;
            if let Some(p) = self.parrot
                && p.answer
                && tx.group
                && tx.dst == p.id
                && len > 0
            {
                let start = t.wrapping_add(p.late_ms.unwrap_or(p.delay_ms));
                self.air.push(AirCall {
                    src: p.id,
                    dst: self.own_id,
                    group: false,
                    start,
                    end: start.wrapping_add(len),
                    rx_hz: tx.rx_hz,
                    state: AirState::Waiting,
                });
            }
        }
        // calls that started while we transmitted are heard from here, if still on (late entry)
        for i in 0..self.air.len() {
            if self.air[i].state == AirState::Deferred && self.rx.is_none() {
                self.air[i].state = AirState::Waiting;
                self.air_start(i, t);
            }
        }
    }

    // ---- the receiver ----

    /// A call in progress ends when we key up (radio_sm.c:7891 `end_reception`).
    fn end_reception(&mut self, t: u32) {
        if let Some(i) = self.rx {
            self.rx_end(i, t);
            self.air[i].state = AirState::Gone;
        }
    }

    /// dmr_call.c:585-589 `own_echo` and :591-598 `rx_accept`.
    fn accepts(&self, c: &AirCall, t: u32) -> bool {
        let echo = c.src == self.own_id
            && (self.transmitting()
                || self.tx_end.is_some_and(|e| t.wrapping_sub(e) < OWN_ECHO_MS));
        if echo {
            return false;
        }
        if c.group {
            let listened = self.target().is_some_and(|(id, p)| !p && id == c.dst)
                || self.chan().is_some_and(|ch| ch.listen.contains(&c.dst));
            return listened || c.dst == ALL_CALL;
        }
        c.dst == self.own_id || c.dst == ALL_CALL || self.hear_all
    }

    fn air_start(&mut self, i: usize, t: u32) {
        let c = self.air[i].clone();
        if due(c.end, t) {
            self.air[i].state = AirState::Gone;
            return;
        }
        let on_channel = self.is_dmr() && self.chan().is_some_and(|ch| ch.rx_hz == c.rx_hz);
        if !on_channel || self.rx.is_some() {
            // another channel, or the channel is taken: never heard
            self.air[i].state = AirState::Gone;
            return;
        }
        if self.transmitting() {
            self.air[i].state = AirState::Deferred;
            return;
        }
        // dmr_call.c:643-750 `rx_lc`: a new call; played when accepted
        let played = self.accepts(&c, t);
        self.rx_calls += 1;
        if played {
            self.rx_played += 1;
            if !c.group {
                self.rx_private += 1;
            }
        }
        self.call = CallView {
            src: c.src,
            dst: c.dst,
            group: c.group,
            start: t,
            active: true,
            played,
            phase_ms: 0,
        };
        self.air[i].state = AirState::Heard;
        self.rx = Some(i);
    }

    fn air_end(&mut self, i: usize, t: u32) {
        if self.rx == Some(i) {
            self.rx_end(i, t);
        }
        self.air[i].state = AirState::Gone;
    }

    /// dmr_call.c:602-630 `rx_end`: a PLAYED call's caller goes to `last.*`, stamped with the end time.
    fn rx_end(&mut self, i: usize, t: u32) {
        if self.rx != Some(i) {
            return;
        }
        if self.call.played {
            self.last = Some((self.call.src, self.call.dst, self.call.group, t));
        }
        self.call.active = false;
        self.rx = None;
    }

    // ---- KEY (0x06) ----

    /// debuglink.c:379-395 `cmd_key`, input_task.c:287-419.
    pub(crate) fn key(&mut self, now: u32, p: &[u8]) -> u8 {
        let st = match p {
            [0, action, gesture, value, ..] => {
                self.key_action(now, *action, *gesture, *value as i8)
            }
            [1, m0, m1, m2, m3, h0, h1, ..] => {
                let mask = u32::from_le_bytes([*m0, *m1, *m2, *m3]);
                self.inject_keys(now, mask, u32::from(u16::from_le_bytes([*h0, *h1])), None)
            }
            [2, ..] => ST_OK, // wake
            [3, action, h0, h1, ..] => {
                self.key_hold(now, *action, u32::from(u16::from_le_bytes([*h0, *h1])))
            }
            _ => ST_BAD_ARG,
        };
        self.sync_ptt(now);
        st
    }

    fn key_ready(&self, now: u32) -> bool {
        // input_engine.h:81-84: nothing held, and the gap since the release
        self.key.is_none()
            && self
                .key_released
                .is_none_or(|r| now.wrapping_sub(r) >= INJECT_GAP_MS)
    }

    fn key_for(action: u8, long: bool) -> Option<(u32, u8, u8, bool, bool)> {
        KEYMAP
            .iter()
            .copied()
            .find(|k| (if long { k.2 } else { k.1 }) == action)
    }

    /// input_task.c:287-309 `input_inject_keys`: hold the bits for `hold` ms (30 ms to 10 s), busy while a hold is on
    /// or within the gap after it. The UI event the hold makes, when it is one key the sim models.
    fn inject_keys(
        &mut self,
        now: u32,
        mask: u32,
        hold: u32,
        event: Option<(u8, bool, u32)>,
    ) -> u8 {
        if mask == 0 {
            return ST_BAD_ARG;
        }
        let hold = hold.clamp(MIN_HOLD_MS, INJECT_MAX_MS);
        if !self.key_ready(now) {
            return ST_BUSY;
        }
        let event = event.or_else(|| {
            // a raw mask of one key the map gives: the gesture its hold length makes
            let k = KEYMAP.iter().find(|k| 1u32 << k.0 == mask)?;
            if k.3 {
                return None; // raw edges: PTT (the line) and monitor
            }
            Some(Self::hold_event(k, hold))
        });
        let at = |(action, long, steps): (u8, bool, u32)| {
            let t = if long { LONG_MS } else { hold };
            (now.wrapping_add(t), action, long, steps)
        };
        self.key = Some(KeyHold {
            mask,
            until: now.wrapping_add(hold),
            event: event.map(at),
        });
        ST_OK
    }

    /// What holding key `k` for `hold` ms gives: PRESS on release under the long threshold, else LONG at it and, for a
    /// repeating key, a REPEAT every 120 ms after (input_engine.h; ui_app.c:1181-1210 steps once per event).
    fn hold_event(k: &(u32, u8, u8, bool, bool), hold: u32) -> (u8, bool, u32) {
        if hold < LONG_MS {
            (k.1, false, 1)
        } else {
            let repeats = if k.4 { (hold - LONG_MS) / REPEAT_MS } else { 0 };
            (k.2, true, 1 + repeats)
        }
    }

    /// input_task.c:346-404 `input_inject_action`.
    fn key_action(&mut self, now: u32, action: u8, gesture: u8, value: i8) -> u8 {
        if action == 0 || action >= ACT_COUNT {
            return ST_BAD_ARG;
        }
        if action == ACT_PTT {
            return match gesture {
                G_DOWN => self.ptt_slot(now, true, 0).0,
                G_UP => self.ptt_slot(now, false, 0).0,
                _ => ST_BAD_ARG,
            };
        }
        if action == ACT_ENC_STEP {
            if gesture != G_DOWN || value == 0 {
                return ST_BAD_ARG;
            }
            // the channel knob steps the channel on Home whatever the arrows do (ui_app.c:1191-1193, :1001-1007)
            let steps = u32::from(value.unsigned_abs()).min(8);
            self.ui_nav(if value > 0 { ACT_UP } else { ACT_DOWN }, steps);
            return ST_OK;
        }
        match gesture {
            G_PRESS => {
                if let Some(k) = Self::key_for(action, false).filter(|k| !k.3) {
                    return self.inject_keys(now, 1 << k.0, PRESS_MS, Some((action, false, 1)));
                }
            }
            G_LONG | G_REPEAT => {
                if let Some(k) =
                    Self::key_for(action, true).filter(|k| !k.3 && (gesture == G_LONG || k.4))
                {
                    let extra = if gesture == G_REPEAT {
                        u32::from(value.max(1).unsigned_abs())
                    } else {
                        0
                    };
                    return self.inject_keys(
                        now,
                        1 << k.0,
                        LONG_MS + LONG_EXTRA_MS + extra * REPEAT_MS,
                        Some((action, true, 1 + extra)),
                    );
                }
            }
            G_DOWN | G_UP => {
                if let Some(k) = Self::key_for(action, false).filter(|k| k.3) {
                    if gesture == G_DOWN {
                        if action == ACT_MONITOR {
                            self.monitor = true;
                        }
                        return self.inject_keys(now, 1 << k.0, INJECT_MAX_MS, None);
                    }
                    if self.key.is_some_and(|h| h.mask & (1 << k.0) != 0) {
                        self.key = None;
                        self.key_released = Some(now);
                    }
                    if action == ACT_MONITOR {
                        self.monitor = false;
                    }
                    return ST_OK;
                }
                return ST_UNAVAILABLE; // raw edges need a real key
            }
            _ => return ST_BAD_ARG,
        }
        // no key gives it: straight to the UI (input_task.c:320-344 `post_direct`), rate limited like a key
        if !self.key_ready(now) {
            return ST_BUSY;
        }
        self.key_released = Some(now);
        self.ui_event(now, action, gesture != G_PRESS, 1);
        ST_OK
    }

    /// input_task.c:406-419 `input_inject_action_hold`: PTT goes to the PTT slot with the hold as its time-out.
    fn key_hold(&mut self, now: u32, action: u8, hold: u32) -> u8 {
        if action == ACT_PTT {
            return self.ptt_slot(now, true, hold).0;
        }
        let Some(k) = Self::key_for(action, false).or_else(|| Self::key_for(action, true)) else {
            return ST_UNAVAILABLE;
        };
        let ev = if k.3 {
            None
        } else {
            Some(Self::hold_event(&k, hold.clamp(MIN_HOLD_MS, INJECT_MAX_MS)))
        };
        self.inject_keys(now, 1 << k.0, hold, ev)
    }

    /// What the UI does with an event (ui_app.c). Long BACK: Home from anywhere (:2577-2581). On Home the arrows step
    /// the channel (:1181-1210, the default Up/Down setting); elsewhere they move the menu.
    fn ui_event(&mut self, t: u32, action: u8, long: bool, steps: u32) {
        match action {
            ACT_BACK if long => self.go_home(),
            ACT_BACK if self.screen != "home" => self.go_home(), // one level: the sim's screens are one deep
            ACT_UP | ACT_DOWN => self.ui_nav(action, steps),
            ACT_EMERGENCY => {
                // not modelled in detail: the alarm starts, and goes out on the channel through the fence
                self.pending.em_state = "alarm".into();
                if !self.transmitting()
                    && let Some(hz) = self.chan().map(|c| c.tx_hz)
                {
                    self.auto_tx(t, hz, EMERGENCY_TX_MS);
                }
            }
            _ => {}
        }
    }

    fn ui_nav(&mut self, action: u8, steps: u32) {
        if self.screen == "home" {
            // ui_app.c:977-985 nav_dir: up +1, down -1; radio_req_channel_step
            let dir: i8 = if action == ACT_UP { 1 } else { -1 };
            for _ in 0..steps {
                self.channel_step(dir);
            }
        } else if action == ACT_DOWN {
            self.focus = self.focus.saturating_add(steps); // NAV_UP toward the first row
        } else {
            self.focus = self.focus.saturating_sub(steps);
        }
    }

    fn go_home(&mut self) {
        self.screen = "home".into();
        self.focus = 0;
    }

    pub(crate) fn set_screen(&mut self, s: &str) {
        self.screen = s.to_string();
        self.focus = 0;
    }

    pub(crate) fn screen(&self) -> String {
        self.screen.clone()
    }

    // ---- PTT (0x07) ----

    /// debuglink.c:397-414 `cmd_ptt`: length 1 or 3; max 0 or over 10 s is 10 s; the reply carries the time-out.
    pub(crate) fn ptt(&mut self, now: u32, p: &[u8]) -> Vec<u8> {
        if p.len() != 1 && p.len() != 3 {
            return vec![ST_BAD_ARG];
        }
        let max = if p.len() == 3 {
            u32::from(u16::from_le_bytes([p[1], p[2]]))
        } else {
            0
        };
        let (st, max) = self.ptt_slot(now, p[0] != 0, max);
        let mut r = vec![st];
        r.extend_from_slice(&(max as u16).to_le_bytes());
        r
    }

    /// input_task.c:421-441 `input_inject_ptt`: down holds the PTT until `max_ms` (a repeated down re-arms it), up
    /// releases it. Always OK: every transmit check is the radio core's, after.
    fn ptt_slot(&mut self, now: u32, down: bool, max: u32) -> (u8, u32) {
        let max = if max == 0 || max > INJECT_MAX_MS {
            INJECT_MAX_MS
        } else {
            max
        };
        self.ptt_held = down;
        if down {
            self.ptt_until = now.wrapping_add(max);
        }
        self.sync_ptt(now);
        (ST_OK, max)
    }

    // ---- RADIO (0x0A) ----

    fn op_gap(&self, now: u32) -> bool {
        self.last_radio_op
            .is_some_and(|l| now.wrapping_sub(l) < RADIO_OP_GAP_MS)
    }

    /// debuglink.c:464-612 `cmd_radio`.
    pub(crate) fn radio(&mut self, now: u32, p: &[u8]) -> u8 {
        // debuglink.h:120-127 `debuglink_is_feature_op`
        let feature = matches!(p.first(), Some(20..=24 | 26 | 29..=43));
        let st = if feature {
            if self.op_gap(now) {
                return ST_BUSY;
            }
            self.feature_op(now, p[0], &p[1..])
        } else {
            // the core ops' argument lengths (debuglink.c:466-475, with CONFIG_NET_PPP)
            const ARG_LEN: [usize; 29] = [
                0, 1, 2, 2, 1, 4, 1, 1, 1, 1, 4, 1, 0, 0, 0, 4, 2, 0, 0, 3, 0, 0, 0, 0, 0, 1, 0, 5,
                1,
            ];
            let Some((&op, a)) = p.split_first() else {
                return ST_BAD_ARG;
            };
            if op == 0 || usize::from(op) >= ARG_LEN.len() || a.len() < ARG_LEN[usize::from(op)] {
                return ST_BAD_ARG;
            }
            if self.op_gap(now) {
                return ST_BUSY;
            }
            self.core_op(op, a)
        };
        if st == ST_OK {
            self.last_radio_op = Some(now);
            self.req_handled += 1;
        }
        st
    }

    fn core_op(&mut self, op: u8, a: &[u8]) -> u8 {
        // radio_sm.c:10468 "no retuning while transmitting": the request is taken, and dropped
        let busy = self.transmitting();
        match op {
            1 if !busy => {
                let d = a[0] as i8;
                for _ in 0..d.unsigned_abs() {
                    self.channel_step(d.signum());
                }
            }
            2 if !busy => {
                // radio_sm.c:10529-10541
                let pos = usize::from(u16::from_le_bytes([a[0], a[1]]));
                if pos < self.zones.get(self.zone).map_or(0, |z| z.chans.len()) {
                    self.set_pos(self.zone, pos);
                }
            }
            3 if !busy => {
                // radio_sm.c:10542-10556
                let z = usize::from(u16::from_le_bytes([a[0], a[1]]));
                if self.zones.get(z).is_some_and(|z| !z.chans.is_empty()) {
                    self.set_pos(z, 0);
                }
            }
            7 if self.power_up_refuse && (a[0] as i8) > 0 => return ST_UNAVAILABLE,
            7 => {
                // radio_sm.c:10693-10707: wraps
                let n = POWER_NAMES.len() as i32;
                self.power = (i32::from(self.power) + i32::from(a[0] as i8)).rem_euclid(n) as u8;
                // the VFO's own power, kept like its other settings (radio_sm.c:10700-10702)
                if let Some(v) = self.vfo.as_mut() {
                    v.power = self.power + 1;
                }
            }
            9 if a[0] > 1 => return ST_BAD_ARG,
            10 if (a[0] & 3) == 0 || a[0] > 3 || a[1] > 3 => return ST_BAD_ARG,
            10 if !busy => self.tone_request(a[0], a[1], u16::from_le_bytes([a[2], a[3]])),
            11 => self.monitor = a[0] != 0,
            12 => {
                self.power = self.channel_power();
                self.mode_override = None;
                self.tone_override = None;
            }
            15 => {
                let v = u32::from_le_bytes([a[0], a[1], a[2], a[3]]);
                self.target_override = Some((v & 0xFF_FFFF, (v >> 24) & 1 != 0));
            }
            16 => {
                let n = u16::from_le_bytes([a[0], a[1]]);
                if let Some(c) = self.contacts.iter().find(|c| c.0 == n) {
                    self.target_override = Some((c.1, c.2));
                }
            }
            17 => {
                if let Some((src, dst, group, _)) = self.last {
                    self.target_override = Some(if group { (dst, false) } else { (src, true) });
                }
            }
            18 => self.target_override = None,
            25 => return ST_UNAVAILABLE,
            _ => {}
        }
        ST_OK
    }

    fn set_pos(&mut self, zone: usize, pos: usize) {
        self.zone = zone;
        self.pos = pos;
        self.vfo = None; // set_channel: view.vfo = false (radio_sm.c:1361)
        // set_channel sets activity_reset (radio_sm.c:1351-1361), and tune clears the last heard call
        // (radio_sm.c:1152-1162, dmr_call.c:2384-2391 `dmr_call_clear_last_heard`)
        self.last = None;
        // a new channel: temporary changes and a manual talk target end (debuglink.md 3.8 "Ops 15-18 last until the
        // channel changes")
        self.target_override = None;
        self.mode_override = None;
        self.tone_override = None;
        self.power = self.channel_power();
        self.serial += 1;
    }

    /// The (RX, TX) tones in force: op 10's, or the channel's.
    fn tones(&self) -> (Tone, Tone) {
        self.tone_override.unwrap_or_else(|| {
            self.chan()
                .map_or((Tone::None, Tone::None), |c| (c.rx_tone, c.tx_tone))
        })
    }

    /// radio_sm.c:9604-9634 `tone_request` (cdd096bf; the same at e89121e9 radio_sm.c:7763-7790): only in FM, only a
    /// tone `tones_valid` takes (none, CTCSS 60.0-260.0 Hz, DCS up to 0777), temporary on the channel (or the VFO,
    /// not modelled). Anything else is dropped after the OK.
    fn tone_request(&mut self, which: u8, kind: u8, value: u16) {
        let t = match kind {
            0 => Tone::None,
            1 if (600..=2600).contains(&value) => Tone::Ctcss(value),
            2 | 3 if value <= 0o777 => Tone::Dcs {
                code: value,
                inverted: kind == 3,
            },
            _ => return,
        };
        if self.mode_key() != "fm" {
            return;
        }
        let (mut rx, mut tx) = self.tones();
        if which & 1 != 0 {
            tx = t;
        }
        if which & 2 != 0 {
            rx = t;
        }
        self.tone_override = Some((rx, tx));
    }

    fn channel_step(&mut self, dir: i8) {
        let n = self.zones.get(self.zone).map_or(0, |z| z.chans.len());
        if n == 0 || self.transmitting() {
            return;
        }
        let p = (self.pos as i64 + i64::from(dir)).rem_euclid(n as i64) as usize;
        self.set_pos(self.zone, p);
    }

    /// debuglink_view_radio.c:294- `debuglink_radio_feature_op`.
    fn feature_op(&mut self, now: u32, op: u8, a: &[u8]) -> u8 {
        match op {
            20 => {
                let Some(&cmd) = a.first() else {
                    return ST_BAD_ARG;
                };
                if cmd == 7 {
                    return if a.len() < 2 || a[1] > 1 {
                        ST_BAD_ARG
                    } else {
                        ST_UNAVAILABLE // dual watch is off
                    };
                }
                if cmd > 6 || (cmd == 3 && a.len() < 3) {
                    return ST_BAD_ARG;
                }
                match cmd {
                    0 => self.scan = "off",
                    1 | 6 if self.scan == "off" => {
                        self.scan = "zone";
                        self.scan_from = self.pos;
                    }
                    6 => self.scan = "off",
                    2 => self.scan = "vfo",
                    3 => self.scan = "dual",
                    4 => {
                        if self.scan != "off" && self.scan_from != self.pos {
                            self.set_pos(self.zone, self.scan_from);
                        }
                        self.scan = "off";
                    }
                    _ => {}
                }
                ST_OK
            }
            21 => {
                if a.len() < 8 {
                    return ST_BAD_ARG;
                }
                self.scan = "vfo";
                ST_OK
            }
            22 => match a.first() {
                Some(&b) if b != 0 && b < 14 => ST_OK,
                _ => ST_BAD_ARG,
            },
            23 => self.tone_burst(now, a),
            24 if a.len() < 3 => ST_BAD_ARG,
            26 | 29 if a.is_empty() => ST_BAD_ARG,
            30 => match a.first() {
                Some(&s) if s <= 16 || s == 0xFF => ST_OK,
                _ => ST_BAD_ARG,
            },
            31 => {
                if a.len() < 3
                    || (a[0] != 0xFF && a[0] > 5) // RADIO_MODE_M17 (debuglink_view_radio.c:400)
                    || (a[1] != 0xFF && a[1] > 15)
                    || a[2] > 2
                {
                    return ST_BAD_ARG;
                }
                // debuglink_view_radio.c:403-408: a mode the build lacks, or CC / slot without DMR: UNAVAILABLE,
                // and nothing changes
                let built = |m: u8| self.modes.get(usize::from(m)).copied().unwrap_or(false);
                if (a[0] != 0xFF && !built(a[0])) || ((a[1] != 0xFF || a[2] != 0) && !built(1)) {
                    return ST_UNAVAILABLE;
                }
                if a[0] != 0xFF {
                    self.mode_override = Some(a[0]);
                }
                ST_OK
            }
            33 => {
                if a.is_empty() || a[0] > 1 {
                    return ST_BAD_ARG;
                }
                if !self.test_tone {
                    return ST_UNAVAILABLE;
                }
                self.voice_test = a[0] == 1;
                ST_OK
            }
            34 => match a {
                [_, 0, ..] => ST_OK,
                [_, _, ..] => ST_REFUSED, // `dtmf_ready` is 0: not in FM TX
                _ => ST_BAD_ARG,
            },
            35 => {
                // debuglink_view_radio.c:543-555, tx_limit.c:13-26
                if a.len() < 2
                    || usize::from(a[1]) > TX_LIMIT_MAX
                    || a.len() != 2 + 4 * usize::from(a[1])
                    || a[0] & !1 != 0
                {
                    return ST_BAD_ARG;
                }
                self.fence = Fence {
                    block: a[0] & 1 != 0,
                    hz: a[2..]
                        .chunks(4)
                        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                        .collect(),
                };
                ST_OK
            }
            36 if a.len() < 2 => ST_BAD_ARG,
            37 if !matches!(a.len(), 0 | 12 | 14) => ST_BAD_ARG,
            38 if a.is_empty() || a[0] > 4 => ST_BAD_ARG,
            39 => {
                // "Refused when not transmitting FM"
                if self.transmitting() && !self.is_dmr() {
                    ST_OK
                } else {
                    ST_REFUSED
                }
            }
            40 => self.key_run(a),
            41 => {
                if a.is_empty() {
                    return ST_BAD_ARG;
                }
                if !self.voice_capture {
                    return ST_UNAVAILABLE;
                }
                self.vcap_want = a[0].min(32);
                ST_OK
            }
            _ => ST_OK,
        }
    }

    /// Op 23, the 1750 Hz burst: keys up while on, on an FM channel, ending by itself at `max_ms` (debuglink.md
    /// 3.8). On a DMR channel it is refused with the error beep, the request still OK.
    fn tone_burst(&mut self, now: u32, a: &[u8]) -> u8 {
        let Some(&on) = a.first() else {
            return ST_BAD_ARG;
        };
        let max = match a {
            [_, lo, hi, ..] => u32::from(u16::from_le_bytes([*lo, *hi])),
            _ => 0,
        };
        let max = if max == 0 || max > INJECT_MAX_MS {
            INJECT_MAX_MS
        } else {
            max
        };
        if !self.tone_burst_built
            || (on == 0 && self.burst_refuse_off)
            || (on != 0 && self.burst_refuse_on)
        {
            return ST_UNAVAILABLE;
        }
        if on == 0 {
            // radio_sm.c `tone_burst` off: the tone stops; the key is let go only when the burst itself keyed
            let was = std::mem::take(&mut self.burst_on);
            self.burst_end = None;
            if was && self.tx.as_ref().is_some_and(|t| t.why == TxWhy::Auto) {
                self.tx_finish(now);
            }
            return ST_OK;
        }
        if self.burst_on {
            return ST_OK;
        }
        if self.is_dmr() {
            self.deny_beeps += 1;
            return ST_OK;
        }
        match self.tx.as_ref().map(|t| (t.why, t.dmr)) {
            // PTT held in FM: the burst plays in the transmission, until off, `max`, or its end
            Some((TxWhy::Ptt, false)) if self.ptt_line_now(now) => {
                self.burst_on = true;
                self.burst_end = Some(now.wrapping_add(max));
            }
            // Already on the air in a way a burst cannot join: a DMR transmission, one the radio keyed by itself, or
            // a PTT whose line is no longer held. The firmware's refusal beep (radio_sm.c:9859-9873), the request OK.
            Some(_) => self.deny_beeps += 1,
            None => {
                if let Some(hz) = self.chan().map(|c| c.tx_hz)
                    && self.auto_tx(now, hz, max)
                {
                    self.burst_on = true;
                }
            }
        }
        ST_OK
    }

    /// Op 40, the PA key run: keys DMR on the channel once per drive, each `key_ms`, by itself; the reply comes when
    /// it ends, REFUSED when it stopped short. The sim logs the keyings at once (its clock does not run during it).
    fn key_run(&mut self, a: &[u8]) -> u8 {
        if a.len() < 6 {
            return ST_BAD_ARG;
        }
        let key_ms = u32::from(u16::from_le_bytes([a[0], a[1]]));
        let gap_ms = u32::from(u16::from_le_bytes([a[2], a[3]]));
        let (flags, n) = (a[4], usize::from(a[5]));
        let consts = if flags & 1 != 0 { 14 } else { 0 };
        if a.len() != 6 + consts + 2 * n
            || !(1..=2000).contains(&key_ms)
            || !(100..=2000).contains(&gap_ms)
        {
            return ST_BAD_ARG;
        }
        if !self.test_tone {
            return ST_UNAVAILABLE; // no DMR
        }
        let Some(hz) = self.chan().map(|c| c.tx_hz) else {
            return ST_REFUSED;
        };
        for _ in 0..n {
            if !self.key_tx(hz) {
                return ST_REFUSED;
            }
            self.tx_log.push(TxEvent { hz, ms: key_ms });
        }
        ST_OK
    }

    // ---- the test API ----

    pub(crate) fn fence(&self) -> Fence {
        self.fence.clone()
    }

    /// The TX log, the transmission on air now with its time so far.
    pub(crate) fn tx_log(&self, now: u32) -> Vec<TxEvent> {
        let mut log = self.tx_log.clone();
        if let Some(tx) = self.tx.as_ref().filter(|t| t.permit_until.is_none()) {
            log[tx.log].ms = now.wrapping_sub(tx.start);
        }
        log
    }

    pub(crate) fn refused(&self) -> u32 {
        self.refused
    }

    pub(crate) fn channel(&self) -> u16 {
        self.chan().map_or(0, |c| c.number)
    }

    pub(crate) fn zone(&self) -> u16 {
        self.zone as u16
    }

    pub(crate) fn set_parrot(&mut self, p: Parrot) {
        self.parrot = Some(p);
    }

    /// Another station's call on the current channel's receive frequency, starting now: private when `dst` is our
    /// ID, a group call otherwise.
    pub(crate) fn inject_call(&mut self, now: u32, src: u32, dst: u32, ms: u32) {
        self.inject(now, src, dst, dst != self.own_id, ms);
    }

    /// As [`inject_call`](Self::inject_call), `group` as given (a private call to another ID).
    pub(crate) fn inject(&mut self, now: u32, src: u32, dst: u32, group: bool, ms: u32) {
        let rx_hz = self.chan().map_or(0, |c| c.rx_hz);
        self.air.push(AirCall {
            src,
            dst,
            group,
            start: now,
            end: now.wrapping_add(ms),
            rx_hz,
            state: AirState::Waiting,
        });
        self.tick(now);
    }

    pub(crate) fn set_pending(&mut self, now: u32, p: Pending) {
        self.aprs_due = p
            .aprs_next_s
            .map(|s| now.wrapping_add(s.saturating_mul(1000)));
        self.pending = p;
    }

    // ---- GET_VIEW ----

    /// The sections the live side renders, `None` for the others. Keys in the firmware renderers' order.
    pub(crate) fn render(&self, section: u8, now: u32) -> Option<String> {
        let mut t = String::new();
        match section {
            0 => self.core_section(&mut t, now),
            1 => self.channel_section(&mut t),
            2 => self.dmr_section(&mut t),
            3 => self.dmr_call_section(&mut t, now),
            4 => self.dmr_stats_section(&mut t),
            6 => self.link_section(&mut t, now),
            7 => self.features_section(&mut t),
            8 => self.dmr_data_section(&mut t),
            10 => {
                // debuglink_view_ext.c:59
                line(&mut t, "em.built", 1);
                line(&mut t, "em.state", clean(&self.pending.em_state));
            }
            12 => {
                // debuglink_view_roam.c:26
                line(&mut t, "roam.built", 1);
                line(&mut t, "roam.state", clean(&self.pending.roam_state));
                line(&mut t, "roam.pending", clean(&self.pending.roam_pending));
            }
            13 => {
                // debuglink_aprs.c:70-91
                line(&mut t, "aprs.built", 1);
                let next = self.aprs_due.map_or(-1, |d| {
                    (i64::from(d.wrapping_sub(now) as i32).max(0) + 999) / 1000
                });
                line(&mut t, "aprs.next_s", next);
                line(
                    &mut t,
                    "aprs.rf_active",
                    u8::from(self.pending.aprs_rf_active),
                );
                line(&mut t, "aprs.msg_pending", self.pending.aprs_msg_pending);
            }
            33 => {
                // debuglink_view.c:582, :597
                if self.voice_capture {
                    line(&mut t, "vcap.built", 1);
                    line(&mut t, "vcap.want", self.vcap_want);
                    line(&mut t, "vcap.count", 0);
                    line(&mut t, "vcap.frames", "");
                } else {
                    line(&mut t, "vcap.built", 0);
                }
            }
            _ => return None,
        }
        Some(t)
    }

    fn state_key(&self) -> &'static str {
        // debuglink_view.c:56-60 state_key; an FM talk permit has not set the state yet (radio_sm.c:7945-7951)
        if self
            .tx
            .as_ref()
            .is_some_and(|t| t.dmr || t.permit_until.is_none())
        {
            "tx"
        } else if self.denied.is_some() {
            "tx_denied"
        } else if self.rx.is_some() {
            "rx"
        } else {
            "idle"
        }
    }

    /// debuglink_view.c:84-168 `core_section` (the keys the sim models).
    fn core_section(&self, t: &mut String, now: u32) {
        let c = self.chan();
        line(t, "view", VIEW_VERSION);
        line(t, "state", self.state_key());
        line(t, "tx_deny", self.denied.unwrap_or("none"));
        line(t, "can_tx", 1);
        line(t, "txlim", self.fence.key());
        line(t, "txlim.n", self.fence.hz.len());
        line(t, "txlim.refused", self.refused);
        line(t, "txlim.last_hz", self.last_hz);
        line(t, "mode", self.mode_key());
        line(t, "vfo", u8::from(self.vfo.is_some()));
        line(t, "zone_index", self.zone);
        line(t, "zone_pos", self.pos);
        line(
            t,
            "zone_size",
            self.zones.get(self.zone).map_or(0, |z| z.chans.len()),
        );
        line(t, "zone_count", self.zones.len());
        line(
            t,
            "zone_name",
            clean(self.zones.get(self.zone).map_or("", |z| &z.name)),
        );
        line(t, "channel_number", c.map_or(0, |c| c.number));
        line(t, "channel_name", clean(c.map_or("", |c| &c.name)));
        line(t, "rx_hz", c.map_or(0, |c| c.rx_hz));
        line(t, "tx_hz", c.map_or(0, |c| c.tx_hz));
        line(t, "power", self.power);
        line(t, "power_name", POWER_NAMES[usize::from(self.power)]);
        line(t, "power_count", POWER_NAMES.len());
        line(t, "power_names", POWER_NAMES.join("/"));
        let bands: Vec<String> = BANDS.iter().map(|(lo, hi)| format!("{lo}-{hi}")).collect();
        line(t, "bands", bands.join(","));
        line(
            t,
            "temporary",
            u8::from(
                self.power != self.channel_power()
                    || self.mode_override.is_some()
                    || self.tone_override.is_some(),
            ),
        );
        line(t, "monitor", u8::from(self.monitor));
        let elapsed = self
            .tx
            .as_ref()
            .filter(|x| x.dmr || x.permit_until.is_none())
            .map_or(0, |x| now.wrapping_sub(x.elapsed_from));
        line(t, "tx_elapsed_ms", elapsed);
        line(t, "last_tx_ms", self.last_tx_ms);
        line(t, "tx_auto", u8::from(self.tx_auto));
        line(t, "codeplug", "open-firmware");
        line(t, "hotspot", 0);
        line(t, "req_handled", self.req_handled);
        line(t, "serial", self.serial);
    }

    /// debuglink_view.c:170-200 `channel_section`.
    fn channel_section(&self, t: &mut String) {
        let c = self.chan();
        line(t, "ch.name", clean(c.map_or("", |c| &c.name)));
        line(t, "ch.rx_hz", c.map_or(0, |c| c.rx_hz));
        line(t, "ch.tx_hz", c.map_or(0, |c| c.tx_hz));
        line(t, "ch.mode", self.mode_key());
        line(t, "ch.kind", 0);
        line(
            t,
            "ch.bw",
            if c.is_some_and(|c| c.wide) {
                "25k"
            } else {
                "12k5"
            },
        );
        // debuglink_view.c:84-88 `tone()`, :201-202
        let (rx, tx) = self.tones();
        line(t, "ch.rx_tone", view_tone(&rx));
        line(t, "ch.tx_tone", view_tone(&tx));
        match c.map(|c| c.power) {
            Some(p) if p != 0 => line(t, "ch.power", p - 1),
            _ => line(t, "ch.power", "default"),
        }
        line(t, "ch.rx_only", u8::from(c.is_some_and(|c| c.rx_only)));
        line(t, "ch.color_code", c.map_or(0, |c| c.color_code));
        line(t, "ch.timeslot", c.map_or(0, |c| c.ts));
        line(t, "ch.contact", c.map_or(0, |c| c.contact));
        line(t, "ch.listen_list", c.map_or(0, |c| c.rx_list));
    }

    fn dmr_state(&self) -> (&'static str, &'static str) {
        // debuglink_view_dmr.c:16-28 dmr_state_key, phase_key
        if let Some(tx) = &self.tx {
            if !tx.dmr {
                return ("idle", "idle"); // FM: the DMR stack is not running
            }
            if tx.why != TxWhy::Ptt {
                return ("tx_data", "tx_data");
            }
            if tx.permit_until.is_some() {
                return ("tx_permit", "tx_permit");
            }
            return if tx.end_at.is_some() {
                ("tx_ending", "tx_ending")
            } else {
                ("tx", "tx_voice")
            };
        }
        if self.denied.is_some() && self.is_dmr() {
            return ("idle", "tx_denied");
        }
        match self.rx {
            Some(_) if self.call.played => ("rx", "rx_voice"),
            Some(_) => ("rx_other", "rx_busy"),
            None => ("idle", "idle"),
        }
    }

    /// debuglink_view_dmr.c:62-107 (part 0).
    fn dmr_section(&self, t: &mut String) {
        let (state, phase) = self.dmr_state();
        let c = self.chan();
        let (tid, tpriv) = self.target().unwrap_or((0, false));
        line(t, "dmr.built", 1);
        line(t, "dmr.active", u8::from(self.is_dmr()));
        line(t, "voice.tx_test", u8::from(self.voice_test));
        line(t, "dmr.state", state);
        line(t, "dmr.phase", phase);
        line(t, "dmr.own_id", self.own_id);
        line(t, "dmr.cc", c.map_or(0, |c| c.color_code));
        line(t, "dmr.ts", c.map_or(0, |c| c.ts));
        line(t, "dmr.target_id", tid);
        line(t, "dmr.target_private", u8::from(tpriv));
        line(
            t,
            "dmr.target_manual",
            u8::from(self.target_override.is_some()),
        );
    }

    /// debuglink_view_dmr.c:128-150 (part 1): `call.*` every read, `call.ms` 0 when idle, then `last.*`, `last.ms`
    /// last.
    /// `call.ms` as the radio publishes it, not as it runs. The view copies the call stack's view only when its
    /// serial moved (radio_sm.c:2642-2649 `dmr_publish`). The stack marks it dirty (dmr_call.c:2448-2463) on a phase
    /// change, when `call_ms / 1000` changes, and mid-call when: the slot / colour code is learned from the first
    /// bursts (:1386-1395), a talker alias block arrives (:1135), GPS arrives (:1147), privacy / encryption is seen
    /// (:829, :865), the RSSI moves 2 dB or more (:1288-1292). The sim models only the phase changes and the whole
    /// seconds, so it errs STRICTER than the radio: a call stays at `call.ms=0` (no call, to `dm32_proto::view`) for
    /// its whole first second where the radio may publish a real value sooner, and later values are whole seconds
    /// where the radio's may be any. Hosts must not rely on either: no earlier visibility, no exact values.
    fn call_ms_published(&self, now: u32) -> u32 {
        let c = &self.call;
        if !c.active {
            return 0;
        }
        let e = now.wrapping_sub(c.start);
        if e / 1000 > c.phase_ms / 1000 {
            e / 1000 * 1000
        } else {
            c.phase_ms
        }
    }

    fn dmr_call_section(&self, t: &mut String, now: u32) {
        let c = &self.call;
        line(t, "call.src", c.src);
        line(t, "call.dst", c.dst);
        line(t, "call.group", u8::from(c.group));
        line(t, "call.to_us", u8::from(!c.group && c.dst == self.own_id));
        line(t, "call.rssi_dbm", if self.rx.is_some() { -80 } else { 0 });
        line(t, "call.ms", self.call_ms_published(now));
        let (ls, ld, lg, lms) = self.last.unwrap_or((0, 0, false, 0));
        line(t, "last.src", ls);
        line(t, "last.dst", ld);
        line(t, "last.group", u8::from(lg));
        line(t, "last.ms", lms);
    }

    /// debuglink_view_dmr.c:151-189 (part 2).
    fn dmr_stats_section(&self, t: &mut String) {
        line(t, "call.rx_calls", self.rx_calls);
        line(t, "call.rx_calls_played", self.rx_played);
        line(t, "call.rx_private_calls", self.rx_private);
        line(t, "call.tx_calls", self.tx_calls);
        line(t, "call.tx_denied", self.tx_denied);
    }

    /// debuglink_view.c:369-414 `link_section`.
    fn link_section(&self, t: &mut String, now: u32) {
        line(t, "uptime_ms", now);
        line(t, "ui.screen", clean(&self.screen));
        line(t, "ui.depth", u8::from(self.screen != "home"));
        line(t, "ui.focus", self.focus);
        line(t, "input.source", "host");
        let mut inj = self.key.map_or(0, |k| k.mask);
        if self.ptt_held && !due(self.ptt_until, now) {
            inj |= 1 << PTT_BIT;
        }
        line(t, "input.raw_keys", "0x00000000");
        line(t, "input.injected", format!("0x{inj:08x}"));
    }

    /// debuglink_view_radio.c:133-150.
    fn features_section(&self, t: &mut String) {
        line(t, "scan.built", u8::from(!self.scan_unbuilt));
        line(t, "scan", self.scan);
        line(t, "scan_phase", "listen");
        line(t, "tone_burst", u8::from(self.burst_on));
        // dual watch (op 20 command 3) shows its two channels: the current one and the VFO
        if self.scan == "dual" {
            line(t, "dual.a", format!("{}:{}", self.zone, self.pos));
            line(t, "dual.b", "vfo");
        } else {
            line(t, "dual.a", "-");
            line(t, "dual.b", "-");
        }
    }

    /// debuglink_dmr_data.c:104-113.
    fn dmr_data_section(&self, t: &mut String) {
        let p = &self.pending;
        line(t, "data.built", 1);
        line(t, "data.busy", u8::from(p.data_busy));
        line(t, "data.sms_state", clean(&p.sms_state));
        line(t, "data.signal_state", clean(&p.signal_state));
        line(t, "data.ars_state", clean(&p.ars_state));
        line(t, "data.ars_next_ms", p.ars_next_ms);
    }
}
