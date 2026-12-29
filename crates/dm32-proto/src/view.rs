//! Typed GET_VIEW sections for live control (debuglink.md 3.7).
//!
//! A section is text `key=value` lines, one section per request (`section=<name>` first; `truncated=1` last when
//! cut short). Hosts ignore keys they do not know. Every key name and value syntax below is quoted from the
//! firmware spec (`docs/spec/debuglink.md` 3.7) or the firmware's own view source (`core/debuglink/debuglink_view*.c`,
//! `debuglink_dmr_data.c`, `debuglink_aprs.c`); later safety checks (is the TX fence blocking, did the radio restart,
//! is anything pending, did the parrot echo arrive) rest on them, so a key missing where one must be is an
//! error, never a default.
//!
//! The `read_*` functions take `&mut dyn Transport`, so a `ReadOnlyGuard` or a `ControlGuard` port both work.

use std::collections::BTreeMap;
use std::time::Duration;

use dm32_codeplug::fields::Tone;

use crate::session::{DebugLink, LinkError};
use crate::transport::Transport;

/// `CMD_GET_VIEW` (debuglink_proto.h `DL_CMD_GET_VIEW`); the reply is status, `u32` firmware ms, `u8` next, text.
const CMD_GET_VIEW: u8 = 0x09;
/// The reply bytes before the text: clock `u32` and next-section `u8` (`rfoundry_debug.py` `view_section`: `<IB`).
const REPLY_HEAD: usize = 5;

/// Section numbers, from the 3.7 table (and `section_names` in `debuglink_view.c`).
pub const SECTION_CORE: u8 = 0;
pub const SECTION_CHANNEL: u8 = 1;
pub const SECTION_DMR: u8 = 2;
pub const SECTION_DMR_CALL: u8 = 3;
pub const SECTION_DMR_STATS: u8 = 4;
pub const SECTION_LINK: u8 = 6;
pub const SECTION_FEATURES: u8 = 7;
pub const SECTION_DMR_DATA: u8 = 8;
pub const SECTION_DMR_EXT: u8 = 10;
pub const SECTION_ROAM: u8 = 12;
pub const SECTION_APRS: u8 = 13;
pub const SECTION_VOICE_CAP: u8 = 33;

#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    #[error(transparent)]
    Link(#[from] LinkError),
    #[error("view section has no `section=` line")]
    NoSectionName,
    #[error("VERSION reply could not be parsed: {0}")]
    Version(crate::version::ParseError),
    #[error("asked for section `{want}`, the radio sent `{got}`")]
    WrongSection { want: &'static str, got: String },
    #[error("section `{section}` has no key `{key}` (section truncated: {truncated})")]
    Missing {
        section: String,
        key: &'static str,
        truncated: bool,
    },
    #[error("section `{section}` key `{key}` has an unexpected value `{value}`")]
    BadValue {
        section: String,
        key: &'static str,
        value: String,
    },
}

/// One parsed section: every key kept, the unknown ones included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    pub kv: BTreeMap<String, String>,
    /// `truncated=1`: "a section cut short ends with `truncated=1`" (3.7).
    pub truncated: bool,
}

impl Section {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.kv.get(key).map(String::as_str)
    }

    fn need(&self, key: &'static str) -> Result<&str, ViewError> {
        self.get(key).ok_or_else(|| ViewError::Missing {
            section: self.name.clone(),
            key,
            truncated: self.truncated,
        })
    }

    fn bad(&self, key: &'static str, value: &str) -> ViewError {
        ViewError::BadValue {
            section: self.name.clone(),
            key,
            value: value.to_string(),
        }
    }

    fn num(&self, key: &'static str) -> Result<u64, ViewError> {
        let v = self.need(key)?;
        parse_num(v).ok_or_else(|| self.bad(key, v))
    }

    fn num32(&self, key: &'static str) -> Result<u32, ViewError> {
        let v = self.need(key)?;
        parse_num(v)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| self.bad(key, v))
    }

    fn flag(&self, key: &'static str) -> Result<bool, ViewError> {
        match self.need(key)? {
            "1" => Ok(true),
            "0" => Ok(false),
            v => Err(self.bad(key, v)),
        }
    }

    fn text(&self, key: &'static str) -> Result<String, ViewError> {
        self.need(key).map(str::to_string)
    }

    /// `<prefix>.built`: `0` means the build has no such feature ("Built without APRS: `aprs.built=0`"). Every
    /// renderer prints it first, so an ABSENT key is a damaged reply (Missing), never "not built".
    fn built(&self, key: &'static str) -> Result<bool, ViewError> {
        self.flag(key)
    }
}

/// Numbers as the firmware prints them: decimal, or `0x` hex (`input.injected=0x%08x`); the oracle's `as_int`
/// is `int(v, 0)`.
fn parse_num(v: &str) -> Option<u64> {
    match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => v.parse().ok(),
    }
}

/// Parses one section's text (the reply after the clock and next bytes). Lines without `=` are ignored.
pub fn parse_section(text: &str) -> Result<Section, ViewError> {
    let mut kv = BTreeMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            kv.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let name = kv.remove("section").ok_or(ViewError::NoSectionName)?;
    let truncated = kv.remove("truncated").is_some_and(|v| v == "1");
    Ok(Section {
        name,
        kv,
        truncated,
    })
}

/// GET_VIEW `index`, expecting the section called `name`.
pub fn read_section(
    t: &mut dyn Transport,
    timeout: Duration,
    index: u8,
    name: &'static str,
) -> Result<Section, ViewError> {
    let r = DebugLink::new(t, timeout).request(CMD_GET_VIEW, &[index])?;
    let text = String::from_utf8_lossy(r.get(REPLY_HEAD..).unwrap_or_default());
    let s = parse_section(&text)?;
    if s.name != name {
        return Err(ViewError::WrongSection {
            want: name,
            got: s.name,
        });
    }
    Ok(s)
}

// ---- core (0) ----

/// The test TX limit. `core`: "`txlim` the test TX limit (op 35): `off`, `block` or `list`, with `txlim.n`
/// frequencies" and the view source prints `l.block ? "block" : l.n != 0 ? "list" : "off"`. The view gives the
/// count only, never the frequencies themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fence {
    Off,
    BlockAll,
    /// `txlim=list`, with `txlim.n` frequencies allowed.
    List(u32),
}

/// `core`: `state tx_deny can_tx txlim txlim.n txlim.refused mode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Core {
    /// `state=idle|rx|tx|tx_denied` (`state_key`).
    pub state: String,
    /// `can_tx=0|1` (`board_can_tx()`).
    pub can_tx: bool,
    /// `tx_deny=<name>`, where `none` (and `?` never) means no denial; `None` here for `none`.
    pub tx_deny: Option<String>,
    pub fence: Fence,
    /// "`txlim.refused` keyings it refused since the start".
    pub refused: u32,
    /// `txlim.last_hz`: the frequency of the last keying the limit refused (0: none yet).
    pub last_hz: u32,
    /// `mode=fm|dmr|p25|nxdn|ysf|m17` (`mode_key`).
    pub mode: String,
}

pub fn parse_core(s: &Section) -> Result<Core, ViewError> {
    let fence = match s.need("txlim")? {
        "off" => Fence::Off,
        "block" => Fence::BlockAll,
        "list" => Fence::List(s.num32("txlim.n")?),
        v => return Err(s.bad("txlim", v)),
    };
    let tx_deny = match s.need("tx_deny")? {
        "none" => None,
        v => Some(v.to_string()),
    };
    Ok(Core {
        state: s.text("state")?,
        can_tx: s.flag("can_tx")?,
        tx_deny,
        fence,
        refused: s.num32("txlim.refused")?,
        last_hz: s.num32("txlim.last_hz")?,
        mode: s.text("mode")?,
    })
}

pub fn read_core(t: &mut dyn Transport, timeout: Duration) -> Result<Core, ViewError> {
    parse_core(&read_section(t, timeout, SECTION_CORE, "core")?)
}

// ---- channel (1) ----

/// `channel`: `ch.name ch.rx_hz ch.tx_hz ch.mode ch.rx_tone ch.tx_tone ch.rx_only`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    pub name: String,
    pub rx_hz: u32,
    pub tx_hz: u32,
    pub mode: String,
    /// `ch.rx_tone` / `ch.tx_tone`: the tones in force, a temporary one (RADIO op 10) included.
    pub rx_tone: Tone,
    pub tx_tone: Tone,
    pub rx_only: bool,
}

/// A `ch.rx_tone` / `ch.tx_tone` value. debuglink_view.c `tone()` prints `%s:%u`: the type `none`, `ctcss`, `dcs` or
/// `dcs_inv` (`?` out of range), and `subtone_t.value` (CTCSS Hz x 10; DCS the code's value, 023 octal as 19).
/// `None` for anything else, or a value no tone can have (CTCSS past 6553.5 Hz, a DCS code past 0777).
pub fn parse_tone(v: &str) -> Option<Tone> {
    let (kind, value) = v.split_once(':')?;
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u16 = value.parse().ok()?;
    let dcs = |inverted| (n <= 0o777).then_some(Tone::Dcs { code: n, inverted });
    match kind {
        "none" => Some(Tone::None),
        "ctcss" => Some(Tone::Ctcss(n)),
        "dcs" => dcs(false),
        "dcs_inv" => dcs(true),
        _ => None,
    }
}

impl Section {
    fn tone(&self, key: &'static str) -> Result<Tone, ViewError> {
        let v = self.need(key)?;
        parse_tone(v).ok_or_else(|| self.bad(key, v))
    }
}

pub fn parse_channel(s: &Section) -> Result<Channel, ViewError> {
    Ok(Channel {
        name: s.text("ch.name")?,
        rx_hz: s.num32("ch.rx_hz")?,
        tx_hz: s.num32("ch.tx_hz")?,
        mode: s.text("ch.mode")?,
        rx_tone: s.tone("ch.rx_tone")?,
        tx_tone: s.tone("ch.tx_tone")?,
        rx_only: s.flag("ch.rx_only")?,
    })
}

pub fn read_channel(t: &mut dyn Transport, timeout: Duration) -> Result<Channel, ViewError> {
    parse_channel(&read_section(t, timeout, SECTION_CHANNEL, "channel")?)
}

// ---- dmr (2) ----

/// `dmr`: `dmr.state dmr.phase dmr.own_id dmr.target_id dmr.target_private`. The talk target the parrot reply
/// comes from is `dmr.target_id`. Only present in DMR builds (`dmr.built=0` otherwise).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dmr {
    /// `dmr.state=idle|rx|rx_other|tx_wait|tx|tx_ending|tx_data|tx_permit` (`dmr_state_key`).
    pub state: String,
    /// `dmr.phase=idle|rx_voice|rx_busy|tx_access|...` (`phase_key`).
    pub phase: String,
    pub own_id: u32,
    pub target_id: u32,
    pub target_private: bool,
}

pub fn parse_dmr(s: &Section) -> Result<Dmr, ViewError> {
    Ok(Dmr {
        state: s.text("dmr.state")?,
        phase: s.text("dmr.phase")?,
        own_id: s.num32("dmr.own_id")?,
        target_id: s.num32("dmr.target_id")?,
        target_private: s.flag("dmr.target_private")?,
    })
}

pub fn read_dmr(t: &mut dyn Transport, timeout: Duration) -> Result<Dmr, ViewError> {
    parse_dmr(&read_section(t, timeout, SECTION_DMR, "dmr")?)
}

// ---- dmr_call (3) ----

/// The call state in `call.*`: a call heard OR OUR OWN TRANSMISSION. At TX start the firmware zeroes the caller and
/// sets `src` = our own ID, `dst` = the target, `group` = !private, `call_start_ms` = now (`dmr_call.c:1722-1731`),
/// and `call.ms` keeps running through key-up and the TX-end tail (`dmr_call.c:2445-2446`). So `Some(Call)` during
/// a test transmission has `src == dmr.own_id` and is NOT a received echo: use [`Call::is_from`] against
/// `Dmr::own_id`, and prefer [`LastCall`] (written only when a PLAYED received call ends) plus
/// `DmrStats::rx_calls_played` to decide that an echo arrived. Firmware (`debuglink_view_dmr.c`, `case 1`) prints `call.src`, `call.dst`,
/// `call.group`, `call.rssi_dbm` and `call.ms` on EVERY read, and the call fields keep the previous call's values
/// after it ends (the radio copies them only while its DMR state is not idle). So `src` alone does not say a call
/// is up. `call.ms` ("duration of the current call", `dmr_call.c`: 0 unless a call is running) does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    pub src: u32,
    pub dst: u32,
    pub group: bool,
    /// `call.ms`: how long the call has run. A duration (unlike `last.ms`).
    pub ms: u32,
    /// `call.rssi_dbm`; `0` means "no modem level", given as `None`.
    pub rssi_dbm: Option<i32>,
}

/// The last PLAYED received call, from `last.*`: copied from the caller only when a received call that was being
/// played ends (`rx_end`, `dmr_call.c:607-611: s.rx == RXC_PLAY`), never by our own transmission. `last.ms` is a
/// firmware-uptime TIMESTAMP of that END (`cv->last_heard_ms`, the clock of the `link` view's `uptime_ms`), not a
/// duration: it changes when a new call has been heard. `last.*` carries no length; time the call with
/// `Call::ms` while it runs. A new echo shows as `heard_at_ms` changing (and `rx_calls_played` rising).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastCall {
    pub src: u32,
    pub dst: u32,
    pub group: bool,
    pub heard_at_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmrCallView {
    /// `None` when idle (`call.ms` is 0, or the build has no DMR and the section carries no `call.*` keys).
    pub call: Option<Call>,
    /// `None` until a call has been heard, or when `last.*` is absent.
    pub last: Option<LastCall>,
}

pub fn parse_dmr_call(s: &Section) -> Result<DmrCallView, ViewError> {
    // A build without DMR sends `dmr.built=0` and nothing else. In a DMR build the section does not print
    // `dmr.built`, and `call.ms` / `last.ms` are always there (`last.ms` is the section's last line, so a cut-off
    // reply loses it): absent means truncated or garbled, not idle.
    if s.get("dmr.built") == Some("0") {
        return Ok(DmrCallView {
            call: None,
            last: None,
        });
    }
    let call = if s.num32("call.ms")? == 0 {
        None
    } else {
        let ms = s.num32("call.ms")?;
        let rssi = s.need("call.rssi_dbm")?;
        let rssi: i32 = rssi.parse().map_err(|_| s.bad("call.rssi_dbm", rssi))?;
        Some(Call {
            src: s.num32("call.src")?,
            dst: s.num32("call.dst")?,
            group: s.flag("call.group")?,
            ms,
            rssi_dbm: (rssi != 0).then_some(rssi),
        })
    };
    let at = s.num32("last.ms")?;
    let last = if at == 0 {
        None
    } else {
        Some(LastCall {
            src: s.num32("last.src")?,
            dst: s.num32("last.dst")?,
            group: s.flag("last.group")?,
            heard_at_ms: at,
        })
    };
    Ok(DmrCallView { call, last })
}

/// Both `call.*` and `last.*` from one `dmr_call` read.
pub fn read_dmr_call_view(
    t: &mut dyn Transport,
    timeout: Duration,
) -> Result<DmrCallView, ViewError> {
    parse_dmr_call(&read_section(t, timeout, SECTION_DMR_CALL, "dmr_call")?)
}

/// The call in progress, `None` when idle.
pub fn read_dmr_call(t: &mut dyn Transport, timeout: Duration) -> Result<Option<Call>, ViewError> {
    Ok(read_dmr_call_view(t, timeout)?.call)
}

// ---- dmr_stats (4) ----

/// `dmr_stats`: "call stack (`call.rx_calls rx_calls_played ...`)": calls received, and the ones played out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmrStats {
    pub rx_calls: u32,
    pub rx_calls_played: u32,
}

pub fn parse_dmr_stats(s: &Section) -> Result<DmrStats, ViewError> {
    Ok(DmrStats {
        rx_calls: s.num32("call.rx_calls")?,
        rx_calls_played: s.num32("call.rx_calls_played")?,
    })
}

pub fn read_dmr_stats(t: &mut dyn Transport, timeout: Duration) -> Result<DmrStats, ViewError> {
    parse_dmr_stats(&read_section(t, timeout, SECTION_DMR_STATS, "dmr_stats")?)
}

// ---- link (6) ----

/// `link`: `uptime_ms ui.screen input.injected`. `uptime_ms` going backwards between two reads means the radio
/// restarted (`serial` in `core` counts view changes and does not). It is `hal_millis()` printed as a `u32`
/// (`debuglink_view.c:374`) and wraps at about 49.7 days; a wrap also reads as a restart, the safe direction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub uptime_ms: u64,
    /// `ui.screen=<name>` (`ui_screen_name()`), e.g. `home`.
    pub screen: String,
    /// `input.injected=0x%08x`: the key mask the host is holding.
    pub injected: u32,
}

pub fn parse_link(s: &Section) -> Result<Link, ViewError> {
    Ok(Link {
        uptime_ms: u64::from(s.num32("uptime_ms")?),
        screen: s.text("ui.screen")?,
        injected: s.num32("input.injected")?,
    })
}

pub fn read_link(t: &mut dyn Transport, timeout: Duration) -> Result<Link, ViewError> {
    parse_link(&read_section(t, timeout, SECTION_LINK, "link")?)
}

// ---- pending (dmr_data 8, dmr_ext 10, roam 12, aprs 13) ----

/// Whether the radio has something of its own to send. Each flag is false when the build lacks the feature
/// (`data.built=0`, `em.built=0`, `roam.built=0`, `aprs.built=0`). The words are the firmware's: an unrecognised
/// state word counts as pending, never as idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pending {
    /// `dmr_data`: `data.busy=1`, or `data.sms_state` / `data.signal_state` of `queued` / `sending`
    /// (`req_key`: idle queued sending ok failed), or `data.ars_state=registering` (`ars_key`: off registering
    /// registered refused no_answer).
    pub data: bool,
    /// `dmr_ext`: `em.state` anything but `idle` (`em_state_key`: idle alarm hot_mic active failed; `failed`
    /// counts, as the radio may retry).
    pub emergency: bool,
    /// `aprs`: `aprs.rf_active=1` or `aprs.msg_pending` above 0.
    pub aprs: bool,
    /// `roam`: `roam.state` of `search` or `survey` (it probes sites), or `roam.pending` not `none`.
    pub roam: bool,
}

impl Call {
    /// True when this call is our own (`src` is `own_id`, from the `dmr` section's `dmr.own_id`).
    pub fn is_from(&self, own_id: u32) -> bool {
        self.src == own_id
    }
}

impl Pending {
    pub fn any(&self) -> bool {
        self.data || self.emergency || self.aprs || self.roam
    }
}

fn busy_word(s: &Section, key: &'static str) -> Result<bool, ViewError> {
    Ok(!matches!(
        s.need(key)?,
        "idle" | "ok" | "failed" // `req_key`: finished states are not pending
    ))
}

pub fn parse_pending_data(s: &Section) -> Result<bool, ViewError> {
    if !s.built("data.built")? {
        return Ok(false);
    }
    Ok(s.flag("data.busy")?
        || busy_word(s, "data.sms_state")?
        || busy_word(s, "data.signal_state")?
        || s.need("data.ars_state")? == "registering")
}

pub fn parse_pending_emergency(s: &Section) -> Result<bool, ViewError> {
    if !s.built("em.built")? {
        return Ok(false);
    }
    Ok(s.need("em.state")? != "idle")
}

pub fn parse_pending_aprs(s: &Section) -> Result<bool, ViewError> {
    if !s.built("aprs.built")? {
        return Ok(false);
    }
    Ok(s.flag("aprs.rf_active")? || s.num("aprs.msg_pending")? > 0)
}

pub fn parse_pending_roam(s: &Section) -> Result<bool, ViewError> {
    if !s.built("roam.built")? {
        return Ok(false);
    }
    Ok(!matches!(s.need("roam.state")?, "off" | "watch" | "locked")
        || s.need("roam.pending")? != "none")
}

/// `aprs.next_s`: seconds until the next APRS beacon the radio sends by itself, `None` when none is scheduled
/// (`-1`, debuglink_aprs.c) or the build has no APRS (`aprs.built=0`).
pub fn parse_aprs_next_s(s: &Section) -> Result<Option<u32>, ViewError> {
    if !s.built("aprs.built")? {
        return Ok(None);
    }
    let v = s.need("aprs.next_s")?;
    let n: i64 = v.parse().map_err(|_| s.bad("aprs.next_s", v))?;
    match n {
        -1 => Ok(None),
        n => u32::try_from(n)
            .map(Some)
            .map_err(|_| s.bad("aprs.next_s", v)),
    }
}

/// `data.ars_next_ms`: the firmware uptime (the `link` view's `uptime_ms` clock) at which the next DMR ARS
/// registration is due, `None` when none is (`0`, dmrDataService.h) or the build has no DMR data (`data.built=0`).
pub fn parse_ars_next_ms(s: &Section) -> Result<Option<u32>, ViewError> {
    if !s.built("data.built")? {
        return Ok(None);
    }
    Ok(Some(s.num32("data.ars_next_ms")?).filter(|t| *t != 0))
}

/// Reads `dmr_data`, `dmr_ext`, `roam` and `aprs` (four requests).
pub fn read_pending(t: &mut dyn Transport, timeout: Duration) -> Result<Pending, ViewError> {
    let data = parse_pending_data(&read_section(t, timeout, SECTION_DMR_DATA, "dmr_data")?)?;
    let emergency =
        parse_pending_emergency(&read_section(t, timeout, SECTION_DMR_EXT, "dmr_ext")?)?;
    let roam = parse_pending_roam(&read_section(t, timeout, SECTION_ROAM, "roam")?)?;
    let aprs = parse_pending_aprs(&read_section(t, timeout, SECTION_APRS, "aprs")?)?;
    Ok(Pending {
        data,
        emergency,
        aprs,
        roam,
    })
}

// ---- features ----

/// What the build can do for the live tests. `test_tone`: RADIO op 33 (the DMR test signal) is in every DMR build,
/// and VERSION's `features=` list names `DMR` in one. `voice_capture`: the `voice_cap` section (33) says
/// "Built without `CONFIG_VOICE_CAPTURE`: `vcap.built=0`". `tone_burst`: RADIO op 23 (the 1750 Hz burst) is in this
/// build, which VERSION says by carrying `tone_burst_max_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Features {
    pub test_tone: bool,
    pub voice_capture: bool,
    pub tone_burst: bool,
}

/// `version_features`: VERSION's `features=` tokens (`VersionInfo::features`); `tone_burst`: VERSION carries
/// `tone_burst_max_ms`; `voice_cap`: the section 33 read.
pub fn parse_features(
    version_features: &[String],
    tone_burst: bool,
    voice_cap: &Section,
) -> Result<Features, ViewError> {
    Ok(Features {
        test_tone: version_features.iter().any(|f| f == "DMR"),
        voice_capture: voice_cap.flag("vcap.built")?,
        tone_burst,
    })
}

/// VERSION then `voice_cap`.
pub fn read_features(t: &mut dyn Transport, timeout: Duration) -> Result<Features, ViewError> {
    Ok(read_build(t, timeout)?.features)
}

/// The build the radio runs: what it can do for the live tests, and its git commit and release (VERSION).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    pub features: Features,
    pub git: String,
    pub release: Option<String>,
}

/// VERSION then `voice_cap` (as [`read_features`]), with the firmware's git and release.
pub fn read_build(t: &mut dyn Transport, timeout: Duration) -> Result<Build, ViewError> {
    let v = DebugLink::new(t, timeout).request(crate::debuglink::CMD_VERSION, &[])?;
    let text = String::from_utf8_lossy(&v);
    let info = crate::version::parse(&text).map_err(ViewError::Version)?;
    let features = parse_features(
        &info.features,
        info.raw.contains_key("tone_burst_max_ms"),
        &read_section(t, timeout, SECTION_VOICE_CAP, "voice_cap")?,
    )?;
    Ok(Build {
        features,
        git: info.git,
        release: info.release,
    })
}
