//! `rf-tui test parrot` (spec 5.5): key up on a DMR channel whose talk target is a parrot, and pass only on the
//! radio's own evidence that it received and played the echo.
//!
//! # What counts as the echo
//!
//! Everything is judged on the SAME channel, with no restart, from the moment just before key-up to the judgement:
//!
//! - **Arrived and played**: `dmr_stats` `call.rx_calls_played` went up, and `last.*` (written by the radio only when
//!   a received call it PLAYED ends; cleared on a channel change) changed to a call whose source is the channel's talk
//!   target, not the radio's own ID, ending (`last.ms`, the radio's clock) within 10 s of PTT up (by the radio's
//!   clock, estimated from a `link` read during the hold).
//! - **Long enough**: measured by the host, from its own poll timestamps (every ~250 ms) while `call.*` shows a call
//!   from the talk target that is not from the radio's own ID. Never from `call.ms` (the radio publishes it in whole
//!   seconds, 0 for a call's first second) and never from our own transmission (`call.*` shows it too, with our own
//!   ID as the source). It must have been seen at least once and be at least half the PTT time less 1 s, the
//!   publishing lag.
//!
//! A call from any other station in the window is reported, never counted.

use std::io::Write;
use std::time::{Duration, Instant};

use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::live::RadioOp;
use dm32_proto::transport::Transport;
use dm32_proto::view::{self, DmrStats, LastCall};

use crate::control::{ControlSession, Identified, LiveStatus, read_status};
use crate::live_cmd::{LiveEnv, go_to_channel, where_text};
use crate::onair::{
    Audio, EXIT_ABORTED, EXIT_FAIL, EXIT_PASS, EXIT_REFUSED, Evidence, OnAirError, PlanFence,
    TxPlan, key_up, mhz, parrot_max_ms, run_onair,
};
use crate::test_cmd::{ParrotArgs, ask, finish, open_session, report_error};

/// The echo must end within this long after PTT up.
pub const ECHO_WINDOW_MS: u64 = 10_000;
/// The radio publishes a call in `call.*` only after its first second: the measured length may fall short by this.
pub const PUBLISH_LAG_MS: u64 = 1000;
/// Voice frames captured for `--compare` (RADIO op 41's maximum).
const CAPTURE_FRAMES: u8 = 32;
/// Failed `dmr_call` reads in a row before listening gives up.
const MAX_READ_ERRORS: u32 = 5;

/// The radio just before key-up.
#[derive(Debug, Clone)]
pub struct Before {
    pub status: LiveStatus,
    pub stats: DmrStats,
    pub own_id: u32,
}

/// A call followed through `call.*` polls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Followed {
    pub src: u32,
    pub dst: u32,
    pub group: bool,
    pub polls: u32,
    /// Host time between the first and the last poll that showed it.
    pub seen_ms: u64,
    pub peak_rssi: Option<i32>,
}

/// What the host heard after PTT up.
#[derive(Debug, Clone, Default)]
pub struct Heard {
    /// Calls from the talk target, as `call.*` showed them.
    pub echo: Option<Followed>,
    /// Calls from other stations (not the target, not our own ID).
    pub others: Vec<(u32, u32, bool)>,
    /// Each new `last.*` entry seen, in order.
    pub lasts: Vec<LastCall>,
    pub interrupted: bool,
    pub read_errors: Vec<String>,
}

/// The radio when the judgement is made.
#[derive(Debug, Clone)]
pub struct After {
    pub status: LiveStatus,
    pub stats: DmrStats,
}

/// The decision and the reasons against it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub pass: bool,
    pub why_not: Vec<String>,
}

/// The judgement (module docs), from what was recorded. Pure, so each rule is tested on its own.
pub fn judge(
    plan: &TxPlan,
    before: &Before,
    ev: &Evidence,
    heard: &Heard,
    after: &After,
) -> Verdict {
    let mut no = Vec::new();
    let target = plan.target.map(|t| t.0);
    let (b, a) = (&before.status, &after.status);
    if (a.zone_index, a.zone_pos, a.channel_number) != (b.zone_index, b.zone_pos, b.channel_number)
    {
        no.push(format!(
            "the channel changed during the test (from {} to {})",
            where_text(b),
            where_text(a)
        ));
    }
    if a.uptime_ms < b.uptime_ms {
        no.push("the radio restarted during the test (its clock went back)".into());
    }
    if after.stats.rx_calls_played <= before.stats.rx_calls_played {
        no.push("the radio's played-call count did not go up: it played no call".into());
    }
    let released = ev.released_uptime_ms;
    if released.is_none() {
        no.push("the moment of PTT up on the radio's clock is not known".into());
    }
    let from_target = |src: u32| Some(src) == target && src != before.own_id;
    let ended_in_window = |l: &LastCall| {
        released.is_some_and(|r| {
            let at = u64::from(l.heard_at_ms);
            at > r && at <= r + ECHO_WINDOW_MS
        })
    };
    let echo_last = heard
        .lasts
        .iter()
        .find(|l| from_target(l.src) && ended_in_window(l));
    if echo_last.is_none() {
        match heard.lasts.iter().find(|l| from_target(l.src)) {
            Some(l) => no.push(format!(
                "a call from the talk target {} ended at {} ms on the radio's clock, outside the 10 s after PTT up \
                 ({})",
                l.src,
                l.heard_at_ms,
                released.map_or("unknown".into(), |r| format!("{r} ms"))
            )),
            None => no.push(match target {
                Some(t) => format!("no played call from the talk target {t} ended within 10 s of PTT up"),
                None => "the channel has no talk target".into(),
            }),
        }
    }
    let need = u64::from(plan.hold_ms / 2).saturating_sub(PUBLISH_LAG_MS);
    match heard.echo.filter(|e| from_target(e.src)) {
        None => no.push("the echo was never seen in the radio's call view: its length is not known".into()),
        Some(e) if e.seen_ms < need => no.push(format!(
            "the echo was heard for {} ms, short of {} ms (half the {} ms PTT less 1 s for the radio's publishing lag)",
            e.seen_ms, need, plan.hold_ms
        )),
        Some(_) => {}
    }
    Verdict {
        pass: no.is_empty(),
        why_not: no,
    }
}

fn read_before<T: Transport>(t: &mut T, timeout: Duration) -> Result<Before, String> {
    let status = read_status(t, timeout)
        .map_err(|e| format!("reading the radio's view before key-up: {e}"))?;
    let stats = view::read_dmr_stats(t, timeout)
        .map_err(|e| format!("reading dmr_stats before key-up: {e}"))?;
    let own_id = view::read_dmr(t, timeout)
        .map_err(|e| format!("reading the dmr view before key-up: {e}"))?
        .own_id;
    Ok(Before {
        status,
        stats,
        own_id,
    })
}

/// After PTT up (the fence blocking again): `dmr_call` then `link`, back to back (each waits out the guard's 120 ms
/// gap, so a `dmr_call` read about every 250 ms; `env.poll` is the floor), until 10 s after PTT up, or until the
/// echo has ended and shows in `last.*`. The `link` read also catches a restart (the clock going back).
fn listen<T: Transport>(
    s: &mut ControlSession<T>,
    plan: &TxPlan,
    before: &Before,
    released_at: Instant,
    env: &LiveEnv<'_>,
) -> Heard {
    let timeout = s.timeout();
    let target = plan.target.map(|t| t.0);
    let own = before.own_id;
    let deadline = released_at + Duration::from_millis(ECHO_WINDOW_MS);
    let mut h = Heard::default();
    let mut last_at = before.status.last.map(|l| l.heard_at_ms);
    let mut first_seen: Option<Instant> = None;
    let mut errors = 0u32;
    let mut uptime: Option<u64> = None;
    loop {
        if (env.stop)() {
            h.interrupted = true;
            return h;
        }
        let began = Instant::now();
        let v = match view::read_dmr_call_view(s.port(), timeout) {
            Ok(v) => {
                errors = 0;
                v
            }
            Err(e) => {
                errors += 1;
                h.read_errors.push(e.to_string());
                if errors >= MAX_READ_ERRORS {
                    return h;
                }
                std::thread::sleep(env.poll);
                continue;
            }
        };
        let now = Instant::now();
        if let Some(c) = v.call.filter(|c| !c.is_from(own)) {
            if Some(c.src) == target {
                let first = *first_seen.get_or_insert(now);
                let e = h.echo.get_or_insert(Followed {
                    src: c.src,
                    dst: c.dst,
                    group: c.group,
                    polls: 0,
                    seen_ms: 0,
                    peak_rssi: None,
                });
                e.polls += 1;
                e.seen_ms =
                    u64::try_from(now.duration_since(first).as_millis()).unwrap_or(u64::MAX);
                e.peak_rssi = match (e.peak_rssi, c.rssi_dbm) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
            } else if !h.others.contains(&(c.src, c.dst, c.group)) {
                h.others.push((c.src, c.dst, c.group));
            }
        }
        let mut echo_ended = false;
        if let Some(l) = v.last
            && Some(l.heard_at_ms) != last_at
        {
            last_at = Some(l.heard_at_ms);
            h.lasts.push(l);
            if l.src != own && Some(l.src) != target && !h.others.contains(&(l.src, l.dst, l.group))
            {
                h.others.push((l.src, l.dst, l.group));
            }
            echo_ended = Some(l.src) == target;
        }
        if now >= deadline || (echo_ended && v.call.is_none_or(|c| Some(c.src) != target)) {
            return h;
        }
        match view::read_link(s.port(), timeout) {
            Ok(l) => {
                if uptime.is_some_and(|u| l.uptime_ms < u) {
                    h.read_errors
                        .push("the radio's clock went back while listening: it restarted".into());
                    return h;
                }
                uptime = Some(l.uptime_ms);
            }
            Err(e) => h.read_errors.push(e.to_string()),
        }
        let left = env.poll.saturating_sub(began.elapsed());
        if !left.is_zero() {
            std::thread::sleep(left.min(deadline.saturating_duration_since(Instant::now())));
        }
    }
}

fn who(src: u32, dst: u32, group: bool) -> String {
    format!(
        "src={src} dst={dst} {}",
        if group { "group" } else { "private" }
    )
}

#[allow(clippy::too_many_arguments)]
fn print_evidence(
    out: &mut dyn Write,
    plan: &TxPlan,
    before: &Before,
    ev: &Evidence,
    heard: &Heard,
    after: &After,
    verdict: &Verdict,
) {
    let _ = writeln!(
        out,
        "parrot: {}",
        if verdict.pass { "PASS" } else { "FAIL" }
    );
    match heard.echo {
        Some(e) => {
            let _ = writeln!(
                out,
                "  echo:      {}, heard {} ms in the radio's call view ({} polls; the radio shows a call only after \
                 its first second){}",
                who(e.src, e.dst, e.group),
                e.seen_ms,
                e.polls,
                e.peak_rssi
                    .map_or(String::new(), |r| format!(", peak RSSI {r} dBm"))
            );
        }
        None => {
            let _ = writeln!(out, "  echo:      not seen in the radio's call view");
        }
    }
    for l in &heard.lasts {
        let _ = writeln!(
            out,
            "  ended:     {} at {} ms on the radio's clock{}",
            who(l.src, l.dst, l.group),
            l.heard_at_ms,
            ev.released_uptime_ms.map_or(String::new(), |r| {
                format!(
                    " ({:+} ms after PTT up)",
                    i64::from(l.heard_at_ms) - i64::try_from(r).unwrap_or(i64::MAX)
                )
            })
        );
    }
    let _ = writeln!(
        out,
        "  counters:  rx_calls {} -> {}, rx_calls_played {} -> {}",
        before.stats.rx_calls,
        after.stats.rx_calls,
        before.stats.rx_calls_played,
        after.stats.rx_calls_played
    );
    if heard.others.is_empty() {
        let _ = writeln!(out, "  others:    none heard");
    } else {
        for (s, d, g) in &heard.others {
            let _ = writeln!(
                out,
                "  others:    {} (another station: reported, not counted)",
                who(*s, *d, *g)
            );
        }
    }
    let _ = writeln!(out, "  channel:   {}", where_text(&after.status));
    let _ = writeln!(
        out,
        "  sent:      {} MHz, PTT {} ms (time-out {} ms), {}",
        mhz(plan.hz),
        plan.hold_ms,
        ev.ptt_applied_ms.unwrap_or(plan.max_ms),
        match plan.audio {
            Audio::TestTone => "the DMR test tone",
            Audio::Mic => "the microphone (no test tone in this build)",
        }
    );
    let refused = after
        .status
        .refused
        .saturating_sub(ev.refused_before.unwrap_or(after.status.refused));
    if refused > 0 {
        let _ = writeln!(
            out,
            "  TX fence:  refused {refused} keying(s) during the test: the radio may not have transmitted"
        );
    }
    let _ = write!(out, "{}", ev.cleanup);
    if heard.interrupted {
        let _ = writeln!(out, "  interrupted (Ctrl-C) while listening for the echo");
    }
    for e in &heard.read_errors {
        let _ = writeln!(out, "  a read failed while listening: {e}");
    }
    for w in &verdict.why_not {
        let _ = writeln!(out, "  not a pass: {w}");
    }
}

/// `test parrot` (module docs).
pub fn parrot<T: Transport>(
    mut port: ReadOnlyGuard<T>,
    id: Identified,
    a: &ParrotArgs,
    env: &mut LiveEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let feats = match view::read_features(&mut port, env.timeout) {
        Ok(f) => f,
        Err(e) => {
            let _ = writeln!(
                err,
                "refused: reading the build's features: {e}; nothing was sent"
            );
            return EXIT_REFUSED;
        }
    };
    if a.compare && !(feats.voice_capture && feats.test_tone) {
        let _ = writeln!(
            err,
            "refused: --compare needs voice capture (RADIO op 41) and the DMR test tone, and this build has {}; \
             nothing was sent. Run without --compare",
            match (feats.voice_capture, feats.test_tone) {
                (false, false) => "neither",
                (false, true) => "no voice capture",
                _ => "no test tone",
            }
        );
        return EXIT_REFUSED;
    }
    let mut s = match open_session(port, id, env, err) {
        Ok(s) => s,
        Err(c) => return c,
    };
    let code = run(&mut s, a, feats.test_tone, env, out, err);
    finish(&mut s, code, err)
}

fn run<T: Transport>(
    s: &mut ControlSession<T>,
    a: &ParrotArgs,
    test_tone: bool,
    env: &mut LiveEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let timeout = s.timeout();
    let max_ms = match parrot_max_ms(a.seconds) {
        Ok(m) => m,
        Err(e) => {
            let _ = writeln!(err, "refused: {e}; nothing was transmitted");
            return EXIT_REFUSED;
        }
    };
    let start = match s.status() {
        Ok(st) => st,
        Err(e) => {
            let _ = writeln!(
                err,
                "refused: reading the radio's view: {e}; nothing was transmitted"
            );
            return EXIT_REFUSED;
        }
    };
    if start.vfo {
        let _ = writeln!(
            err,
            "refused: the radio is on the VFO, not a channel; nothing was transmitted"
        );
        return EXIT_REFUSED;
    }
    let (n, name) = match a.channel.parse::<u32>() {
        Ok(n) => (Some(n), None),
        Err(_) => (None, Some(a.channel.as_str())),
    };
    let st = match go_to_channel(s, &start, n, name, err) {
        Ok((st, _)) => st,
        Err(c) => return c,
    };
    if st.mode != "dmr" {
        let _ = writeln!(
            err,
            "refused: channel `{}` is {}, not DMR: the parrot test runs on a DMR channel; nothing was transmitted",
            st.channel_name, st.mode
        );
        return EXIT_REFUSED;
    }
    let dmr = match view::read_dmr(s.port(), timeout) {
        Ok(d) => d,
        Err(e) => {
            let _ = writeln!(
                err,
                "refused: reading the dmr view: {e}; nothing was transmitted"
            );
            return EXIT_REFUSED;
        }
    };
    let audio = if test_tone {
        Audio::TestTone
    } else {
        let _ = writeln!(
            out,
            "note: this build has no DMR test tone (RADIO op 33): the test keys the microphone instead"
        );
        Audio::Mic
    };
    let plan = TxPlan {
        test: format!("parrot on `{}`", st.channel_name),
        hz: st.tx_hz,
        power: "the lowest level".into(),
        mode: st.mode.clone(),
        cc: st.cc,
        ts: st.ts,
        target: Some((dmr.target_id, dmr.target_private)),
        hold_ms: a.seconds * 1000,
        max_ms,
        keyups: 1,
        audio,
        fence: PlanFence::OneFrequency,
    };
    if a.compare
        && let Err(e) = s.command(|g| g.radio(RadioOp::VoiceCapture(CAPTURE_FRAMES)))
    {
        let _ = writeln!(
            err,
            "refused: arming voice capture: {e}; nothing was transmitted"
        );
        return EXIT_REFUSED;
    }
    let stop = env.stop;
    let mut before: Option<Before> = None;
    let r = run_onair(
        s,
        &plan,
        |p| ask(p, env, out),
        |tx| {
            let b = read_before(tx, timeout)
                .map_err(|e| OnAirError::aborted(e, Evidence::default()))?;
            before = Some(b);
            key_up(tx, &plan, timeout, stop)
        },
    );
    let ev = match r {
        Ok(ev) => ev,
        Err(e) => return report_error(&e, err),
    };
    let (Some(before), Some(released_at)) = (before, ev.released_at) else {
        let _ = writeln!(err, "internal: the test ran without its starting state");
        return EXIT_ABORTED;
    };
    let heard = listen(s, &plan, &before, released_at, env);
    let after = match read_status(s.port(), timeout).and_then(|st| {
        view::read_dmr_stats(s.port(), timeout).map(|stats| After { status: st, stats })
    }) {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(
                err,
                "reading the radio's view after the test: {e}; no verdict"
            );
            return EXIT_FAIL;
        }
    };
    let verdict = judge(&plan, &before, &ev, &heard, &after);
    print_evidence(out, &plan, &before, &ev, &heard, &after, &verdict);
    if a.compare {
        compare(s, out);
    }
    if verdict.pass { EXIT_PASS } else { EXIT_FAIL }
}

/// `--compare`: what voice capture caught (informational; the pattern of the test tone is not checked by this
/// build, and the pass does not depend on it).
fn compare<T: Transport>(s: &mut ControlSession<T>, out: &mut dyn Write) {
    let timeout = s.timeout();
    match view::read_section(s.port(), timeout, view::SECTION_VOICE_CAP, "voice_cap") {
        Ok(v) => {
            let _ = writeln!(
                out,
                "  compare:   voice capture holds {} frame(s) (vcap.count); frames: {}. The test tone's pattern is \
                 not checked by this build: informational only",
                v.get("vcap.count").unwrap_or("?"),
                v.get("vcap.frames")
                    .filter(|f| !f.is_empty())
                    .unwrap_or("none")
            );
        }
        Err(e) => {
            let _ = writeln!(
                out,
                "  compare:   the voice_cap view could not be read: {e}"
            );
        }
    }
}
