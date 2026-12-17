//! A live control session: the TX fence set to block every transmission and confirmed in the radio's own view
//! before the first control command, re-checked before every later one, and left blocking at the end (spec 5.2).
//! The one place a [`ControlPermit`] is minted.
//!
//! # The fence invariant, as built
//!
//! 1. **Identify** ([`identify_live`]): open firmware over the debug link, a firmware this build knows for the `live`
//!    area (`compat`, programming not locked), a DM-32 board. Nothing but the identify probes has been sent.
//! 2. **Block** ([`ControlSession::open_identified`]): the radio's clock (`link` `uptime_ms`) is read, the block-all
//!    fence (RADIO op 35 `[1, 0]`) is sent through the read-only guard ([`live::block_all`]), then the `core` view is
//!    read back and must show `txlim=block`, and the clock read again must not have gone backwards (a restart
//!    between the block and the read-back would clear the fence after it was set). Only then is the private
//!    `FenceHeld` built and the permit minted. Anything else is [`SessionError::FenceLost`] with no control frame
//!    sent.
//! 3. **Before every later command** ([`ControlSession::ensure_fence`]; [`ControlSession::command`] runs it): `core`
//!    must still show `txlim=block` and `uptime_ms` must not have gone backwards since the last check (either means
//!    the radio restarted: the firmware's restart clears the fence, and `serial` does not show a restart). If not,
//!    the fence is set again and read back the same way; if that fails, `FenceLost` and the command is not sent.
//! 4. **On exit** nothing lifts the fence: the radio stays unable to transmit until the operator runs `rf-tui live
//!    tx-fence off` in their own terminal (a typed confirmation) or power-cycles it.
//!
//! What this cannot close: a restart in the few milliseconds between the check and the command it guards. The
//! next check sees it and re-blocks, and every command this session can send is on the control list, which cannot
//! key the transmitter by itself.
//!
//! # What makes the permit hard to mint
//!
//! `FenceHeld`, the one `FenceConfirmed`, is private to this file and built only in [`mint`], which takes the
//! `Blocked` token that only [`confirm_blocked`] returns, after the view read back `txlim=block` with the clock not
//! gone backwards. `dm32-proto/tests/permit_callers.rs` checks no other file mints a `ControlPermit` or implements
//! `FenceConfirmed`. As with the write permit, this stops a careless caller, not a determined one.

use std::time::Duration;

use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::{Firmware, Link as Via, Timing, identify};
use dm32_proto::live::{
    self, ControlGuard, ControlPermit, FenceConfirmed, Gesture, KeyAction, LiveError, TxGuard,
    TxPermit,
};
use dm32_proto::transport::Transport;
use dm32_proto::view::{
    self, Call, Fence, LastCall, Section, ViewError, read_core, read_link, read_section,
};

use crate::compat::{Access, Area, List, ReadOnlyReason, access_for_area, describe};
use crate::gates::DM32_BOARDS;

/// Why a session could not start, or a command could not be sent.
#[derive(Debug)]
pub enum SessionError {
    /// Refused before anything but reads was sent (identify, a precondition).
    Refused(String),
    /// The TX fence could not be set or confirmed blocking: no control frame was sent.
    FenceLost(String),
    /// A control request failed: refused by the guard (nothing sent) or not answered OK by the radio.
    Control(LiveError),
    /// A view read failed.
    View(ViewError),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionError::Refused(w) => write!(f, "refused: {w}"),
            SessionError::FenceLost(w) => write!(f, "the TX fence could not be confirmed: {w}"),
            SessionError::Control(e) => write!(f, "{e}"),
            SessionError::View(e) => write!(f, "reading the radio's view: {e}"),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<ViewError> for SessionError {
    fn from(e: ViewError) -> Self {
        SessionError::View(e)
    }
}

impl From<LiveError> for SessionError {
    fn from(e: LiveError) -> Self {
        SessionError::Control(e)
    }
}

/// The radio passed identify for live control. Built only by [`identify_live`].
#[derive(Debug, Clone)]
pub struct Identified {
    board: String,
    git: String,
}

impl Identified {
    pub fn board(&self) -> &str {
        &self.board
    }

    pub fn git(&self) -> &str {
        &self.git
    }
}

/// Identify for live control: open firmware over the debug link, a firmware this build knows for the `live` area
/// (an upstream build by `list`; programming not locked), a DM-32 board. Sends only the identify probes.
pub fn identify_live(
    t: &mut dyn Transport,
    timing: &Timing,
    list: &List,
) -> Result<Identified, SessionError> {
    identify_checked(t, timing, list, false)
}

/// The radio passed identify for the read-only `live` subcommands (`status`, `watch`, `tx-fence status`). Built only by
/// [`identify_live_view`]; it is not an [`Identified`], so it cannot start a control session.
#[derive(Debug, Clone)]
pub struct ViewIdentified {
    git: String,
}

impl ViewIdentified {
    pub fn git(&self) -> &str {
        &self.git
    }
}

/// Identify for the read-only `live` subcommands (spec 4.1, 6.1: `live status`, `live watch` and `live tx-fence
/// status` are reads and need no `live` epoch): as [`identify_live`], except that an upstream build not on the
/// known-good list for `live` is accepted. Open firmware over the debug link, a family this build can tell,
/// programming not locked and a DM-32 board are still required. Sends only the identify probes.
pub fn identify_live_view(
    t: &mut dyn Transport,
    timing: &Timing,
    list: &List,
) -> Result<ViewIdentified, SessionError> {
    identify_checked(t, timing, list, true).map(|id| ViewIdentified { git: id.git })
}

fn identify_checked(
    t: &mut dyn Transport,
    timing: &Timing,
    list: &List,
    reads_only: bool,
) -> Result<Identified, SessionError> {
    let fw = identify(t, timing).map_err(|e| SessionError::Refused(format!("identify: {e}")))?;
    let access = access_for_area(&fw, Area::Live, list);
    let unlisted_read = reads_only
        && matches!(
            access,
            Access::ReadOnly(ReadOnlyReason::NotKnownGood {
                area: Area::Live,
                ..
            })
        );
    if access != Access::ReadWrite && !unlisted_read {
        return Err(SessionError::Refused(describe(&access)));
    }
    let Firmware::OpenFw {
        version,
        via: Via::DebugLink,
        ..
    } = fw
    else {
        return Err(SessionError::Refused(
            "the radio did not answer over the debug link".into(),
        ));
    };
    if !DM32_BOARDS
        .iter()
        .any(|b| b.eq_ignore_ascii_case(&version.board))
    {
        return Err(SessionError::Refused(format!(
            "the radio reports itself as {}, not a DM-32 ({})",
            if version.board.is_empty() {
                "?"
            } else {
                &version.board
            },
            DM32_BOARDS.join(", ")
        )));
    }
    Ok(Identified {
        board: version.board,
        git: version.git,
    })
}

/// The fence read back blocking, the clock not gone backwards. Built only by [`confirm_blocked`].
struct Blocked {
    uptime_ms: u64,
}

/// The one `FenceConfirmed`: private to this file, built only in [`mint`].
struct FenceHeld {
    _sealed: (),
}

// SAFETY (the trait's contract, radio safety): a `FenceHeld` is built only in `mint`, which takes a `Blocked`, which
// only `confirm_blocked` builds, after the `core` view read `txlim=block` and the `link` clock had not gone back.
#[allow(unsafe_code)]
unsafe impl FenceConfirmed for FenceHeld {}

/// The fence is confirmed: the control permit. The only call of `ControlPermit::new` in the workspace.
fn mint(_blocked: &Blocked) -> ControlPermit {
    ControlPermit::new(FenceHeld { _sealed: () })
}

/// Reads `core` then `link`: `Blocked` when the fence shows block-all and the clock has not gone back from
/// `since`, else why not. A view that cannot be read is a fence that cannot be confirmed.
fn confirm_blocked(
    t: &mut dyn Transport,
    timeout: Duration,
    since: u64,
) -> Result<Blocked, String> {
    let core = read_core(t, timeout).map_err(|e| format!("reading the core view: {e}"))?;
    let link = read_link(t, timeout).map_err(|e| format!("reading the link view: {e}"))?;
    if link.uptime_ms < since {
        return Err(format!(
            "the radio restarted (its clock went from {since} ms back to {} ms)",
            link.uptime_ms
        ));
    }
    match core.fence {
        Fence::BlockAll => Ok(Blocked {
            uptime_ms: link.uptime_ms,
        }),
        Fence::Off => Err("the core view shows txlim=off".into()),
        Fence::List(n) => Err(format!(
            "the core view shows txlim=list with {n} frequencies"
        )),
    }
}

/// An open control session over one port: the fence blocking, the [`ControlGuard`] built.
pub struct ControlSession<T: Transport> {
    /// `None` only inside [`transmit`](Self::transmit), which puts it back on every path (a panic included).
    guard: Option<ControlGuard<T>>,
    timeout: Duration,
    uptime_ms: u64,
    /// Why the fence was set again, each time it was.
    reblocks: Vec<String>,
    /// Control requests handed to the guard (sent, or possibly sent).
    commands: u32,
    identified: Identified,
}

impl<T: Transport> ControlSession<T> {
    /// Identify, then [`open_identified`](Self::open_identified).
    pub fn open(
        mut port: ReadOnlyGuard<T>,
        timing: &Timing,
        list: &List,
        timeout: Duration,
    ) -> Result<Self, SessionError> {
        let id = identify_live(&mut port, timing, list)?;
        Self::open_identified(port, id, timeout)
    }

    /// Set the fence to block every transmission, confirm it in the view, mint the permit (module docs, step 2).
    pub fn open_identified(
        mut port: ReadOnlyGuard<T>,
        identified: Identified,
        timeout: Duration,
    ) -> Result<Self, SessionError> {
        let before = read_link(&mut port, timeout)
            .map_err(|e| SessionError::Refused(format!("reading the link view: {e}")))?;
        live::block_all(&mut port, timeout)
            .map_err(|e| SessionError::FenceLost(format!("setting it: {e}")))?;
        let blocked = confirm_blocked(&mut port, timeout, before.uptime_ms)
            .map_err(SessionError::FenceLost)?;
        let guard = ControlGuard::new(port, mint(&blocked)).with_reply_timeout(timeout);
        Ok(Self {
            guard: Some(guard),
            timeout,
            uptime_ms: blocked.uptime_ms,
            reblocks: Vec::new(),
            commands: 0,
            identified,
        })
    }

    fn g(&mut self) -> &mut ControlGuard<T> {
        self.guard
            .as_mut()
            .expect("the guard is taken only inside transmit(), which puts it back")
    }

    /// Re-check the fence (module docs, step 3): still blocking and no restart, or set again and confirmed, or
    /// `FenceLost`.
    pub fn ensure_fence(&mut self) -> Result<(), SessionError> {
        let timeout = self.timeout;
        let since = self.uptime_ms;
        let why = match confirm_blocked(self.g(), timeout, since) {
            Ok(b) => {
                self.uptime_ms = b.uptime_ms;
                return Ok(());
            }
            Err(why) => why,
        };
        // Lost (or unreadable): from here the baseline is the radio's clock now, whatever it read before.
        let now = read_link(self.g(), timeout)
            .map_err(|e| SessionError::FenceLost(format!("reading the link view: {e}")))?;
        self.g()
            .block_fence()
            .map_err(|e| SessionError::FenceLost(format!("setting it again: {e}")))?;
        let b = confirm_blocked(self.g(), timeout, now.uptime_ms)
            .map_err(|w| SessionError::FenceLost(format!("after setting it again, {w}")))?;
        self.uptime_ms = b.uptime_ms;
        self.reblocks.push(why);
        Ok(())
    }

    /// [`ensure_fence`](Self::ensure_fence), then `f` with the guard.
    pub fn command<R>(
        &mut self,
        f: impl FnOnce(&mut ControlGuard<T>) -> Result<R, LiveError>,
    ) -> Result<R, SessionError> {
        self.ensure_fence()?;
        self.commands += 1;
        Ok(f(self.g())?)
    }

    /// [`ensure_fence`](Self::ensure_fence), then `check` on the port (reads only), then the key: the home-screen
    /// rule, checked right before the key. `check`'s `Err` is [`SessionError::Refused`], the key not sent.
    pub fn key_if(
        &mut self,
        action: KeyAction,
        gesture: Gesture,
        check: impl FnOnce(&mut dyn Transport) -> Result<(), String>,
    ) -> Result<(), SessionError> {
        self.ensure_fence()?;
        check(self.g()).map_err(SessionError::Refused)?;
        self.commands += 1;
        Ok(self.g().key(action, gesture)?)
    }

    /// The on-air frame's way to transmit: the session's guard becomes a [`TxGuard`] with `permit` for `f`, and is
    /// a plain control guard again after it, on every path: `f` panicking included (the guard is put back, then the
    /// panic goes on). It does not release PTT or re-block the fence: `f` does (`onair::run_onair`), and the fence
    /// is checked again with [`ensure_fence`](Self::ensure_fence) after. Only `onair.rs` can mint the permit.
    pub(crate) fn transmit<R>(
        &mut self,
        permit: TxPermit,
        f: impl FnOnce(&mut TxGuard<T>) -> R,
    ) -> R {
        let g = self
            .guard
            .take()
            .expect("the guard is taken only inside transmit(), which puts it back");
        let mut tx = TxGuard::new(g, permit);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut tx)));
        self.guard = Some(tx.into_control());
        match r {
            Ok(r) => r,
            Err(p) => std::panic::resume_unwind(p),
        }
    }

    /// The radio's clock (`link` `uptime_ms`) at the last fence check that confirmed it blocking: a later reading
    /// below it means the radio restarted since (the fence cleared, temporary settings such as the power reverted).
    pub fn checked_uptime_ms(&self) -> u64 {
        self.uptime_ms
    }

    /// Control requests handed to the guard so far (each sent, or possibly sent).
    pub fn commands_sent(&self) -> u32 {
        self.commands
    }

    /// The port for reads (GET_VIEW and the other reads the read-only guard takes).
    pub fn port(&mut self) -> &mut dyn Transport {
        self.g()
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// How many times the fence was found lost and set again.
    pub fn reblocks(&self) -> u32 {
        self.reblocks.len() as u32
    }

    /// Why, each time: what the check found (the fence off, the clock gone back, a view that could not be read).
    pub fn reblock_reasons(&self) -> &[String] {
        &self.reblocks
    }

    pub fn identified(&self) -> &Identified {
        &self.identified
    }

    /// What the radio is doing now ([`read_status`]).
    pub fn status(&mut self) -> Result<LiveStatus, SessionError> {
        let timeout = self.timeout;
        Ok(read_status(self.g(), timeout)?)
    }
}

/// What `live status` shows, from the `core`, `dmr`, `dmr_call` and `link` views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveStatus {
    /// `state`: idle, rx, tx, tx_denied.
    pub state: String,
    pub fence: Fence,
    /// `txlim.refused`: keyings the fence refused since the radio started.
    pub refused: u32,
    pub mode: String,
    /// `vfo` not 0: the VFO, not a channel.
    pub vfo: bool,
    /// 0-based, as the view gives them.
    pub zone_index: u32,
    pub zone_count: u32,
    pub zone_name: String,
    pub zone_pos: u32,
    pub zone_size: u32,
    pub channel_number: u32,
    pub channel_name: String,
    pub rx_hz: u32,
    pub tx_hz: u32,
    /// 0 is the lowest.
    pub power: u32,
    pub power_name: String,
    pub power_count: u32,
    /// `dmr.cc` and `dmr.ts`, in DMR.
    pub cc: Option<u32>,
    pub ts: Option<u32>,
    pub uptime_ms: u64,
    pub screen: String,
    pub call: Option<Call>,
    pub last: Option<LastCall>,
}

fn need<'a>(s: &'a Section, key: &'static str) -> Result<&'a str, ViewError> {
    s.get(key).ok_or_else(|| ViewError::Missing {
        section: s.name.clone(),
        key,
        truncated: s.truncated,
    })
}

fn num(s: &Section, key: &'static str) -> Result<u32, ViewError> {
    let v = need(s, key)?;
    v.parse().map_err(|_| ViewError::BadValue {
        section: s.name.clone(),
        key,
        value: v.to_string(),
    })
}

/// Reads the status: `core` (the typed fields and the zone, channel and power keys), `dmr` in DMR, `dmr_call`, and
/// `link`. A key it needs that is missing is an error, never a default.
pub fn read_status(t: &mut dyn Transport, timeout: Duration) -> Result<LiveStatus, ViewError> {
    let cs = read_section(t, timeout, view::SECTION_CORE, "core")?;
    let core = view::parse_core(&cs)?;
    let (cc, ts) = if core.mode == "dmr" {
        let d = read_section(t, timeout, view::SECTION_DMR, "dmr")?;
        (Some(num(&d, "dmr.cc")?), Some(num(&d, "dmr.ts")?))
    } else {
        (None, None)
    };
    let calls = view::read_dmr_call_view(t, timeout)?;
    let link = read_link(t, timeout)?;
    Ok(LiveStatus {
        state: core.state,
        fence: core.fence,
        refused: core.refused,
        mode: core.mode,
        vfo: need(&cs, "vfo")? != "0",
        zone_index: num(&cs, "zone_index")?,
        zone_count: num(&cs, "zone_count")?,
        zone_name: need(&cs, "zone_name")?.to_string(),
        zone_pos: num(&cs, "zone_pos")?,
        zone_size: num(&cs, "zone_size")?,
        channel_number: num(&cs, "channel_number")?,
        channel_name: need(&cs, "channel_name")?.to_string(),
        rx_hz: num(&cs, "rx_hz")?,
        tx_hz: num(&cs, "tx_hz")?,
        power: num(&cs, "power")?,
        power_name: need(&cs, "power_name")?.to_string(),
        power_count: num(&cs, "power_count")?,
        cc,
        ts,
        uptime_ms: link.uptime_ms,
        screen: link.screen,
        call: calls.call,
        last: calls.last,
    })
}
