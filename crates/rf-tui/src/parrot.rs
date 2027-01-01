//! `rf-tui test parrot` (spec 5.5): key up on a DMR channel whose talk target is a parrot, and pass only on the
//! radio's own evidence that it received and played the echo.
//!
//! # What counts as the echo
//!
//! Everything is judged on the SAME channel, with no restart, from the moment just before key-up to the judgement:
//!
//! - **We transmitted**: the `core` view showed the radio transmitting (`state=tx`) during the hold, and the fence
//!   refused nothing over the test (`txlim.refused` the same before key-up and at the judgement). An echo of a
//!   keying the radio never made is not ours.
//! - **Arrived and played**: `dmr_stats` `call.rx_calls_played` went up, and `last.*` (written by the radio only when
//!   a received call it PLAYED ends; cleared on a channel change) changed to a PRIVATE call from the channel's talk
//!   target to the radio's own ID (not from it), ending (`last.ms`, the radio's clock) within 10 s of PTT up (by the
//!   radio's clock, estimated from a `link` read during the hold). Private and to us, because the radio also plays
//!   private calls to other IDs when `cfg.listen.hear_all` is set (dmr_call.c:597): the same parrot answering
//!   another station would otherwise pass.
//! - **Long enough**: measured by the host, from its own poll timestamps (every ~250 ms) while `call.*` shows that
//!   call (private, from the talk target, to us): first to last sighting of ONE continuous call (a poll without it,
//!   or its `last.*` entry, ends it; the longest such call counts). Never from `call.ms` (the radio publishes it in
//!   whole seconds, 0 for a call's first second) and never from our own transmission (`call.*` shows it too, with
//!   our own ID as the source). It must have been seen at least once and be at least half the PTT time less 1 s,
//!   the publishing lag.
//!
//! A call from any other station in the window (the talk target answering another ID included) is reported, never
//! counted.

use std::io::Write;
use std::time::{Duration, Instant};

use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::live::RadioOp;
use dm32_proto::transport::Transport;
use dm32_proto::view::{self, DmrStats, LastCall};

use crate::control::{ControlSession, Identified, LiveStatus, read_status};
use crate::live_cmd::{LiveEnv, go_to_channel, where_text};
use crate::onair::{
    Audio, EXIT_ABORTED, EXIT_FAIL, EXIT_PASS, EXIT_REFUSED, Evidence, OnAirError, Place,
    PlanFence, TONE_LEFT_ON, TxPlan, key_up, mhz, parrot_max_ms, run_onair,
};
use crate::test_cmd::{ParrotArgs, ask, finish, open_session, report_error};

/// The echo must end within this long after PTT up.
pub const ECHO_WINDOW_MS: u64 = 10_000;
/// Listening goes on this long past the window, so an echo that ends just too late is named as late.
pub const LISTEN_GRACE_MS: u64 = 2000;
/// The radio publishes a call in `call.*` only after its first second: the measured length may fall short by this.
pub const PUBLISH_LAG_MS: u64 = 1000;
/// Voice frames captured for `--compare` (RADIO op 41's maximum).
const CAPTURE_FRAMES: u8 = 32;
/// Failed `dmr_call` reads in a row before listening gives up.
const MAX_READ_ERRORS: u32 = 5;

/// The radio before the test: the status and counters read before the fence was lifted, `status.last` read again
/// right before key-up.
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
    /// Private calls from the talk target to us, as `call.*` showed them.
    pub echo: Option<Followed>,
    /// Calls from other stations (not a private call from the target to us, not our own ID).
    pub others: Vec<(u32, u32, bool)>,
    /// Each new `last.*` entry seen, in order.
    pub lasts: Vec<LastCall>,
    pub interrupted: bool,
    pub read_errors: Vec<String>,
    /// The channel changed (or the radio restarted) while listening.
    pub moved: Option<String>,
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
    if let Some(m) = &heard.moved {
        no.push(m.clone());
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
    // we transmitted: the radio showed it, and the fence refused nothing
    if !ev.saw_tx() {
        no.push(format!(
            "the radio's core view never showed the radio transmitting during the hold (states: {}): it may not have \
             keyed, and an echo of nothing is not ours",
            if ev.states.is_empty() {
                "none read".to_string()
            } else {
                ev.states.join(" -> ")
            }
        ));
    }
    match ev.refused_before {
        None => no.push("the TX fence's refusal count before key-up is not known".into()),
        Some(b) if a.refused > b => no.push(format!(
            "the TX fence refused {} keying(s) during the test (txlim.refused {b} -> {}): the radio did not transmit \
             as the test needs",
            a.refused - b,
            a.refused
        )),
        Some(_) => {}
    }
    let own = before.own_id;
    let from_target = |src: u32| Some(src) == target && src != own;
    // the echo: private, from the talk target, to this radio
    let to_us = |src: u32, dst: u32, group: bool| from_target(src) && !group && dst == own;
    let ended_in_window = |l: &LastCall| {
        released.is_some_and(|r| {
            let at = u64::from(l.heard_at_ms);
            at > r && at <= r + ECHO_WINDOW_MS
        })
    };
    let echo_last = heard
        .lasts
        .iter()
        .find(|l| to_us(l.src, l.dst, l.group) && ended_in_window(l));
    if echo_last.is_none() {
        let elsewhere = heard
            .lasts
            .iter()
            .find(|l| from_target(l.src) && !to_us(l.src, l.dst, l.group));
        match heard.lasts.iter().find(|l| to_us(l.src, l.dst, l.group)) {
            Some(l) => no.push(format!(
                "a call from the talk target {} ended at {} ms on the radio's clock, outside the 10 s after PTT up \
                 ({})",
                l.src,
                l.heard_at_ms,
                released.map_or("unknown".into(), |r| format!("{r} ms"))
            )),
            None => no.push(match target {
                Some(t) => format!(
                    "no played private call from the talk target {t} to this radio ({own}) ended within 10 s of PTT \
                     up"
                ),
                None => "the channel has no talk target".into(),
            }),
        }
        if let Some(l) = elsewhere {
            no.push(format!(
                "the talk target's call {} was not addressed to this radio ({own}): another station's echo (the \
                 radio plays those when hear_all is set)",
                who(l.src, l.dst, l.group)
            ));
        }
    }
    let need = u64::from(plan.hold_ms / 2).saturating_sub(PUBLISH_LAG_MS);
    match heard.echo.filter(|e| to_us(e.src, e.dst, e.group)) {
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

fn read_before(t: &mut dyn Transport, timeout: Duration) -> Result<Before, String> {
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

/// After PTT up (the fence blocking again): `dmr_call` every `env.poll` until [`LISTEN_GRACE_MS`] past the 10 s
/// window (so an echo ending just too late is seen and named as late, not missed), or until the echo has ended and
/// shows in `last.*`. Every fourth poll also reads the status (the channel must not move, the clock must not go
/// back). Each continuous run of sightings of the echo (private, from the target, to us) in `call.*` is one call;
/// the longest is the echo.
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
    // the echo: a private call from the talk target to this radio (module docs); anything else is another station
    let is_echo =
        |src: u32, dst: u32, group: bool| Some(src) == target && src != own && !group && dst == own;
    let deadline = released_at + Duration::from_millis(ECHO_WINDOW_MS + LISTEN_GRACE_MS);
    let mut h = Heard::default();
    let mut last_at = before.status.last.map(|l| l.heard_at_ms);
    // the call being followed: (its first sighting, its record)
    let mut cur: Option<(Instant, Followed)> = None;
    let close = |cur: &mut Option<(Instant, Followed)>, h: &mut Heard| {
        if let Some((_, f)) = cur.take()
            && h.echo.is_none_or(|e| f.seen_ms > e.seen_ms)
        {
            h.echo = Some(f);
        }
    };
    let b = &before.status;
    let mut errors = 0u32;
    let mut polls = 0u32;
    let mut uptime: Option<u64> = None;
    loop {
        if (env.stop)() {
            h.interrupted = true;
            close(&mut cur, &mut h);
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
                    close(&mut cur, &mut h);
                    return h;
                }
                std::thread::sleep(env.poll);
                continue;
            }
        };
        let now = Instant::now();
        let mut echo_ended = false;
        if let Some(l) = v.last
            && Some(l.heard_at_ms) != last_at
        {
            last_at = Some(l.heard_at_ms);
            h.lasts.push(l);
            let ours = is_echo(l.src, l.dst, l.group);
            if l.src != own && !ours && !h.others.contains(&(l.src, l.dst, l.group)) {
                h.others.push((l.src, l.dst, l.group));
            }
            if ours {
                // the call being followed has ended
                echo_ended = true;
                close(&mut cur, &mut h);
            }
        }
        match v.call.filter(|c| !c.is_from(own)) {
            Some(c) if is_echo(c.src, c.dst, c.group) => {
                let (first, f) = cur.get_or_insert((
                    now,
                    Followed {
                        src: c.src,
                        dst: c.dst,
                        group: c.group,
                        polls: 0,
                        seen_ms: 0,
                        peak_rssi: None,
                    },
                ));
                f.polls += 1;
                f.seen_ms =
                    u64::try_from(now.duration_since(*first).as_millis()).unwrap_or(u64::MAX);
                f.peak_rssi = match (f.peak_rssi, c.rssi_dbm) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
            }
            other => {
                close(&mut cur, &mut h);
                if let Some(c) = other
                    && !h.others.contains(&(c.src, c.dst, c.group))
                {
                    h.others.push((c.src, c.dst, c.group));
                }
            }
        }
        if now >= deadline || (echo_ended && cur.is_none()) {
            close(&mut cur, &mut h);
            return h;
        }
        polls += 1;
        if polls.is_multiple_of(4) {
            match read_status(s.port(), timeout) {
                Ok(st) => {
                    if (st.zone_index, st.zone_pos, st.channel_number)
                        != (b.zone_index, b.zone_pos, b.channel_number)
                    {
                        h.moved = Some(format!(
                            "the radio moved to {} while listening",
                            where_text(&st)
                        ));
                        close(&mut cur, &mut h);
                        return h;
                    }
                    if uptime.is_some_and(|u| st.uptime_ms < u) {
                        h.moved = Some(
                            "the radio restarted while listening (its clock went back)".into(),
                        );
                        close(&mut cur, &mut h);
                        return h;
                    }
                    uptime = Some(st.uptime_ms);
                }
                Err(e) => h.read_errors.push(e.to_string()),
            }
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
            Audio::None => "none (nothing keys)",
            Audio::MicChosen => "the microphone",
            Audio::Burst => "a steady 1750 Hz tone (RADIO op 23)",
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
        place: Place::Channel,
        not_after: None,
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
    // The starting counters, read before anything is lifted (the open-fence window holds only what must be read
    // there): the status, `dmr_stats` and the own ID. Only `last.*` is read again with the fence open, right before
    // key-up, so a call that ends between the two is not taken for the echo.
    let mut before = match read_before(s.port(), timeout) {
        Ok(b) => b,
        Err(e) => {
            let _ = writeln!(err, "refused: {e}; nothing was transmitted");
            return EXIT_REFUSED;
        }
    };
    let stop = env.stop;
    let mut last: Option<Option<LastCall>> = None;
    let r = run_onair(
        s,
        &plan,
        stop,
        |p| ask(p, env, out),
        |tx, armed| {
            let l = view::read_dmr_call_view(tx, timeout)
                .map_err(|e| {
                    OnAirError::aborted(
                        format!("reading dmr_call before key-up: {e}"),
                        Evidence::default(),
                    )
                })?
                .last;
            last = Some(l);
            key_up(tx, armed, &plan, timeout, stop)
        },
    );
    let ev = match r {
        Ok(ev) => ev,
        Err(e) => return report_error(&e, err),
    };
    let (Some(last), Some(released_at)) = (last, ev.released_at) else {
        let _ = writeln!(err, "internal: the test ran without its starting state");
        return EXIT_ABORTED;
    };
    before.status.last = last;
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
    if ev.tone_left_on() {
        let _ = writeln!(err, "{TONE_LEFT_ON}");
        return EXIT_ABORTED;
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
