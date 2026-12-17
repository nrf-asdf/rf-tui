//! `rf-tui test key`: key up where the radio is now, for a bench test into a dummy load.
//!
//! The radio is not moved: the plan is made from where it is (its channel or the VFO, FM or DMR) and the on-air frame
//! ([`crate::onair`], [`Place::AsFound`]) checks before and after the operator's answer that it is still there. The
//! fence opens to the one frequency the radio keys on, the `core` view's `tx_hz` (on a repeater channel not the RX
//! frequency; the plan shows both), which is the frequency the firmware's fence checks at PTT down and at key-up,
//! FM and DMR, channel and VFO alike (the frame's module docs, "Where the firmware checks the fence").
//!
//! Refused with nothing sent (only reads), before the session sets the fence: a mode other than FM or DMR (a trunked
//! channel's fence check is on the system's frequency, not the view's), no TX frequency, talkaround or reverse on,
//! `--tone` in FM, `--tone` on a build without the DMR test tone.
//!
//! **Pass** (exit 0): the `core` view showed `state=tx` during the hold, and `txlim.refused` was the same before PTT
//! down and after the fence was blocked again. Otherwise exit 9, with what was and was not seen.

use std::io::Write;

use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::transport::Transport;
use dm32_proto::view;

use crate::control::{ControlSession, Identified, LiveStatus, read_status};
use crate::live_cmd::{LiveEnv, fence_text, where_text};
use crate::onair::{
    Audio, EXIT_ABORTED, EXIT_FAIL, EXIT_PASS, EXIT_REFUSED, Evidence, Place, PlanFence,
    TONE_LEFT_ON, TxPlan, key_up, mhz, parrot_max_ms, run_onair, split_refusal,
};
use crate::test_cmd::{KeyArgs, ask, finish, open_session, report_error};

fn refuse(err: &mut dyn Write, why: impl std::fmt::Display) -> i32 {
    let _ = writeln!(err, "refused: {why}; nothing was sent");
    EXIT_REFUSED
}

/// What the radio is set to, read before anything is sent: why `test key` does not key there, `None` when it does.
pub fn place_refusal(
    st: &LiveStatus,
    core: &view::Section,
    tone: bool,
    test_tone: bool,
) -> Option<String> {
    if st.mode != "fm" && st.mode != "dmr" {
        return Some(format!(
            "the radio is in {}: test key keys FM or DMR only",
            st.mode
        ));
    }
    if st.tx_hz == 0 {
        return Some(format!(
            "{} has no TX frequency",
            if st.vfo { "the VFO" } else { "the channel" }
        ));
    }
    if let Some(why) = split_refusal(core) {
        return Some(why);
    }
    if tone && st.mode != "dmr" {
        return Some(
            "--tone (the DMR test tone, RADIO op 33) is DMR only, and the radio is in FM: run without --tone".into(),
        );
    }
    if tone && !test_tone {
        return Some(
            "--tone: this build has no DMR test tone (RADIO op 33): run without --tone".into(),
        );
    }
    None
}

/// `test key` (module docs).
pub fn key<T: Transport>(
    mut port: ReadOnlyGuard<T>,
    id: Identified,
    a: &KeyArgs,
    env: &mut LiveEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let feats = match view::read_features(&mut port, env.timeout) {
        Ok(f) => f,
        Err(e) => return refuse(err, format!("reading the build's features: {e}")),
    };
    let st = match read_status(&mut port, env.timeout) {
        Ok(st) => st,
        Err(e) => return refuse(err, format!("reading the radio's view: {e}")),
    };
    let core = match view::read_section(&mut port, env.timeout, view::SECTION_CORE, "core") {
        Ok(c) => c,
        Err(e) => return refuse(err, format!("reading the core view: {e}")),
    };
    if let Some(why) = place_refusal(&st, &core, a.tone, feats.test_tone) {
        return refuse(err, why);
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
    a: &KeyArgs,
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
    let st = match s.status() {
        Ok(st) => st,
        Err(e) => {
            let _ = writeln!(
                err,
                "refused: reading the radio's view: {e}; nothing was transmitted"
            );
            return EXIT_REFUSED;
        }
    };
    // the same checks again on the read the plan is built from: the radio may have changed since the first read
    let core = match view::read_section(s.port(), timeout, view::SECTION_CORE, "core") {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(
                err,
                "refused: reading the core view: {e}; nothing was transmitted"
            );
            return EXIT_REFUSED;
        }
    };
    if let Some(why) = place_refusal(&st, &core, a.tone, test_tone) {
        let _ = writeln!(err, "refused: {why}; nothing was transmitted");
        return EXIT_REFUSED;
    }
    let target = if st.mode == "dmr" {
        match view::read_dmr(s.port(), timeout) {
            Ok(d) => Some((d.target_id, d.target_private)),
            Err(e) => {
                let _ = writeln!(
                    err,
                    "refused: reading the dmr view: {e}; nothing was transmitted"
                );
                return EXIT_REFUSED;
            }
        }
    } else {
        None
    };
    let plan = TxPlan {
        test: if st.vfo {
            "key on the VFO".into()
        } else {
            format!("key on {}", where_text(&st))
        },
        hz: st.tx_hz,
        power: "the lowest level".into(),
        mode: st.mode.clone(),
        cc: st.cc,
        ts: st.ts,
        target,
        hold_ms: a.seconds * 1000,
        max_ms,
        keyups: 1,
        audio: if a.tone {
            Audio::TestTone
        } else {
            Audio::MicChosen
        },
        fence: PlanFence::OneFrequency,
        place: Place::AsFound {
            rx_hz: st.rx_hz,
            vfo: st.vfo,
            zone_index: st.zone_index,
            zone_pos: st.zone_pos,
            channel_number: st.channel_number,
        },
    };
    if st.vfo {
        let _ = writeln!(
            out,
            "note: on the VFO the power level is the VFO's own setting: the test sets it to the lowest before it \
             asks you, and the VFO keeps that after the test, even if you do not go on (set it again with \
             `rf-tui live power`)"
        );
    }
    let stop = env.stop;
    let r = run_onair(
        s,
        &plan,
        stop,
        |p| ask(p, env, out),
        |tx, armed| key_up(tx, armed, &plan, timeout, stop),
    );
    let ev = match r {
        Ok(ev) => ev,
        Err(e) => return report_error(&e, err),
    };
    let after = match view::read_section(s.port(), timeout, view::SECTION_CORE, "core")
        .and_then(|cs| view::parse_core(&cs).map(|c| (c, cs.get("power_name").map(str::to_string))))
    {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(err, "reading the core view after the test: {e}; no verdict");
            return EXIT_FAIL;
        }
    };
    let (core, power) = after;
    let pass = verdict(&ev, core.refused);
    print_evidence(
        out,
        &plan,
        &ev,
        core.refused,
        power.as_deref().unwrap_or("?"),
        &fence_text(core.fence, core.refused),
        &pass,
    );
    if ev.tone_left_on() {
        let _ = writeln!(err, "{TONE_LEFT_ON}");
        return EXIT_ABORTED;
    }
    if pass.is_empty() {
        EXIT_PASS
    } else {
        EXIT_FAIL
    }
}

/// Why the test is not a pass (empty: a pass): the radio seen transmitting during the hold, and the fence's
/// refusal count unchanged from before PTT down to after the test.
pub fn verdict(ev: &Evidence, refused_after: u32) -> Vec<String> {
    let mut no = Vec::new();
    if !ev.saw_tx() {
        no.push(format!(
            "the radio's core view never showed it transmitting during the hold (states: {})",
            if ev.states.is_empty() {
                "none read".to_string()
            } else {
                ev.states.join(" -> ")
            }
        ));
    }
    match ev.refused_before {
        None => no.push("the TX fence's refusal count before key-up is not known".into()),
        Some(b) if refused_after != b => no.push(format!(
            "the TX fence refused {} keying(s) during the test (txlim.refused {b} -> {refused_after})",
            refused_after.saturating_sub(b)
        )),
        Some(_) => {}
    }
    no
}

fn print_evidence(
    out: &mut dyn Write,
    plan: &TxPlan,
    ev: &Evidence,
    refused_after: u32,
    power: &str,
    fence: &str,
    why_not: &[String],
) {
    let _ = writeln!(
        out,
        "key: {}",
        if why_not.is_empty() { "PASS" } else { "FAIL" }
    );
    let _ = writeln!(
        out,
        "  sent:      TX {} MHz, {}, power {power}, PTT {} ms (time-out {} ms), {}",
        mhz(plan.hz),
        plan.mode,
        plan.hold_ms,
        ev.ptt_applied_ms.unwrap_or(plan.max_ms),
        match plan.audio {
            Audio::TestTone => "the DMR test tone",
            _ => "the microphone",
        }
    );
    match (ev.saw_tx(), ev.tx_seen_ms()) {
        (true, Some(ms)) => {
            let _ = writeln!(
                out,
                "  transmitting seen: yes, {ms} ms by the host's polls (first to last of {} core reads showing \
                 state=tx, read about every 250 ms)",
                ev.tx_polls
            );
        }
        (true, None) => {
            let _ = writeln!(out, "  transmitting seen: yes");
        }
        (false, _) => {
            let _ = writeln!(out, "  transmitting seen: no");
        }
    }
    let _ = writeln!(
        out,
        "  core state during the hold: {}",
        ev.states.join(" -> ")
    );
    let _ = writeln!(
        out,
        "  txlim.refused: {} -> {refused_after}",
        ev.refused_before.map_or("?".to_string(), |b| b.to_string())
    );
    let _ = writeln!(out, "  tx fence now: {fence}");
    let _ = write!(out, "{}", ev.cleanup);
    for w in why_not {
        let _ = writeln!(out, "  not a pass: {w}");
    }
}
