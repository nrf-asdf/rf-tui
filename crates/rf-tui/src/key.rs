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
//! `--tone` in FM, `--tone` on a build without the DMR test tone, `--burst` in DMR, `--burst` on a build without the
//! tone burst (no `tone_burst_max_ms` in its VERSION). `--burst` with `--tone` is a usage error.
//!
//! **`--burst`**: FM keyed with the firmware's steady 1750 Hz tone (RADIO op 23, TONE_BURST) in place of the
//! microphone, a clean carrier for measuring the transmit frequency. The frame ([`key_up`]) sends op 23 on, with
//! `max_ms` = the hold, only after PTT down and a `core` poll showing `state=tx` (op 23 keys the radio itself when it is
//! not transmitting), and turns it off after PTT up and the re-block; a refused on stops the test (exit 10). A failed
//! off is printed, never exit 10: PTT up already ends the burst in the firmware.
//!
//! **`--transmit`** (the operator's choice, for a bench script keying into a dummy load): the confirmation is the flag
//! on the command line, not the typed word. No terminal is needed and nothing is asked; the plan is still printed in
//! full, followed by a line saying it was confirmed by `--transmit`. It removes the operator-at-a-terminal guard and
//! nothing else: every check, the lowest power, the one-frequency fence, the interrupt handler (installed at the
//! confirmation, as for the typed word) and the cleanup are the same. The token it mints,
//! [`OperatorOk::from_transmit_flag`], is called only in [`confirmed_by_flag`].
//!
//! **The transmit log**: every run that reaches the plan (it is shown, typed or by the flag) appends one JSON line to
//! `<data dir>/transmit-log.jsonl` ([`TransmitLog`]) once the run has its exit code: `time_utc`, `port`, `tx_hz`,
//! `rx_hz`, `mode`, `power`, `seconds`, `confirmed_by` (`typed`, `flag`, `declined`), `exit_code`, `tx_seen_ms`
//! (null when transmitting was never seen), `audio` (`mic`, `test tone`, `burst 1750 Hz`). A run that panics after the plan is logged with `exit_code` `"panic"`
//! before the panic goes on. Under `--transmit`, `confirmed_by` is `flag` even when the run then stops (the
//! interrupt handler not installed). A log that cannot be written (not a regular file, a FIFO included, is never
//! opened for a blocking write) is a warning on stderr, never a change to the result.
//!
//! **Pass** (exit 0): the `core` view showed `state=tx` during the hold, and `txlim.refused` was the same before PTT
//! down and after the fence was blocked again; with `--burst`, also the `features` view showed `tone_burst=1` during
//! the hold. Otherwise exit 9, with what was and was not seen.

use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::transport::Transport;
use dm32_proto::view;

use crate::confirm::ConfirmError;
use crate::control::{ControlSession, Identified, LiveStatus, read_status};
use crate::live_cmd::{LiveEnv, fence_text, where_text};
use crate::onair::{
    Audio, EXIT_ABORTED, EXIT_FAIL, EXIT_PASS, EXIT_REFUSED, Evidence, OnAirError, OperatorOk,
    Place, PlanFence, TONE_LEFT_ON, TxPlan, key_up, mhz, parrot_max_ms, run_onair, split_refusal,
};
use crate::test_cmd::{KeyArgs, TransmitLog, ask, finish, open_session, report_error};

/// What the transmit log records of a run that reached the plan; the exit code and time are added at the end.
#[derive(Debug, Clone)]
struct Entry {
    tx_hz: u32,
    rx_hz: u32,
    mode: String,
    power: String,
    seconds: u32,
    confirmed_by: &'static str,
    tx_seen_ms: Option<u64>,
    /// `mic`, `test tone` or `burst 1750 Hz`.
    audio: &'static str,
}

/// The file in the data dir.
pub const TRANSMIT_LOG: &str = "transmit-log.jsonl";

/// Appends `e` as one JSON line; a failure is a warning on `err`, never anything else.
/// `code`: the exit code, or `"panic"` for a run that panicked after the plan.
fn write_log(
    log: &TransmitLog,
    port: &str,
    e: &Entry,
    code: serde_json::Value,
    err: &mut dyn Write,
) {
    let line = serde_json::json!({
        "time_utc": jiff::Timestamp::now().to_string(),
        "port": port,
        "tx_hz": e.tx_hz,
        "rx_hz": e.rx_hz,
        "mode": e.mode,
        "power": e.power,
        "seconds": e.seconds,
        "confirmed_by": e.confirmed_by,
        "exit_code": code,
        "tx_seen_ms": e.tx_seen_ms,
        "audio": e.audio,
    });
    let dir = match log {
        TransmitLog::Off => return,
        TransmitLog::Unavailable(why) => {
            let _ = writeln!(
                err,
                "warning: the transmit log was not written ({why}); the run's result is unchanged"
            );
            return;
        }
        TransmitLog::At(d) => d,
    };
    let path = dir.join(TRANSMIT_LOG);
    let r = std::fs::create_dir_all(dir).and_then(|()| append(&path, &format!("{line}\n")));
    if let Err(x) = r {
        let _ = writeln!(
            err,
            "warning: the transmit log could not be written ({}: {x}); the run's result is unchanged",
            path.display()
        );
    }
}

/// Appends `text` to `path`, a regular file or absent (then created). Anything else (a FIFO, a device, a symlink, a
/// dir) is refused without opening it for writing, and the open never blocks (`O_NONBLOCK` on unix: a FIFO that
/// appears between the check and the open fails instead of waiting for a reader).
fn append(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let not_regular = || std::io::Error::other("not a regular file: not written");
    match std::fs::symlink_metadata(path) {
        Ok(m) if !m.file_type().is_file() => return Err(not_regular()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut o = std::fs::OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let mut f = o.open(path)?;
    if !f.metadata()?.file_type().is_file() {
        return Err(not_regular());
    }
    f.write_all(text.as_bytes())
}

/// `--transmit`: the plan printed in full, then that the flag confirmed it, then `env.on_confirmed` (the interrupt
/// handler), as [`ask`] does after the typed word. The only call of [`OperatorOk::from_transmit_flag`].
fn confirmed_by_flag(
    plan: &TxPlan,
    env: &mut LiveEnv<'_>,
    out: &mut dyn Write,
) -> Result<OperatorOk, ConfirmError> {
    let _ = writeln!(out, "{plan}");
    let _ = writeln!(
        out,
        "Transmission confirmed by --transmit on the command line: no prompt and no terminal check. You, the \
         operator, are responsible for it."
    );
    (env.on_confirmed)().map_err(|e| ConfirmError::Io(std::io::Error::other(e)))?;
    Ok(OperatorOk::from_transmit_flag())
}

fn refuse(err: &mut dyn Write, why: impl std::fmt::Display) -> i32 {
    let _ = writeln!(err, "refused: {why}; nothing was sent");
    EXIT_REFUSED
}

/// What the radio is set to, read before anything is sent: why `test key` does not key there, `None` when it does.
/// `tone` / `burst`: the flags given; `test_tone` / `tone_burst_built`: what the build has.
pub fn place_refusal(
    st: &LiveStatus,
    core: &view::Section,
    tone: bool,
    test_tone: bool,
    burst: bool,
    tone_burst_built: bool,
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
    if burst && st.mode != "fm" {
        return Some(
            "--burst (the 1750 Hz tone, RADIO op 23) is FM only, and the radio is in DMR: run without --burst".into(),
        );
    }
    if burst && !tone_burst_built {
        return Some(
            "--burst: this build has no tone burst (no tone_burst_max_ms in its version): run without --burst".into(),
        );
    }
    None
}

/// `test key` (module docs).
pub(crate) fn key<T: Transport>(
    mut port: ReadOnlyGuard<T>,
    id: Identified,
    a: &KeyArgs,
    env: &mut LiveEnv<'_>,
    log: &TransmitLog,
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
    if let Some(why) = place_refusal(
        &st,
        &core,
        a.tone,
        feats.test_tone,
        a.burst,
        feats.tone_burst,
    ) {
        return refuse(err, why);
    }
    let mut s = match open_session(port, id, env, err) {
        Ok(s) => s,
        Err(c) => return c,
    };
    let mut entry = None;
    // a panic after the plan (the frame has released and re-blocked before passing it on) is still logged
    let r = catch_unwind(AssertUnwindSafe(|| {
        run(&mut s, a, feats, env, &mut entry, out, err)
    }));
    let code = match r {
        Ok(code) => code,
        Err(p) => {
            if let Some(e) = &entry {
                write_log(log, &a.port, e, "panic".into(), err);
            }
            resume_unwind(p);
        }
    };
    let code = finish(&mut s, code, err);
    if let Some(e) = entry {
        write_log(log, &a.port, &e, code.into(), err);
    }
    code
}

fn run<T: Transport>(
    s: &mut ControlSession<T>,
    a: &KeyArgs,
    feats: view::Features,
    env: &mut LiveEnv<'_>,
    entry: &mut Option<Entry>,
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
    if let Some(why) = place_refusal(
        &st,
        &core,
        a.tone,
        feats.test_tone,
        a.burst,
        feats.tone_burst,
    ) {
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
        } else if a.burst {
            Audio::Burst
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
        |p| {
            let r = if a.transmit {
                confirmed_by_flag(p, env, out)
            } else {
                ask(p, env, out)
            };
            *entry = Some(Entry {
                tx_hz: p.hz,
                rx_hz: st.rx_hz,
                mode: p.mode.clone(),
                power: p.power.clone(),
                seconds: a.seconds,
                // under --transmit the flag is the confirmation: a failure after it (the interrupt handler not
                // installed) is not a decline
                confirmed_by: match (&r, a.transmit) {
                    (_, true) => "flag",
                    (Ok(_), false) => "typed",
                    (Err(_), false) => "declined",
                },
                tx_seen_ms: None,
                audio: match p.audio {
                    Audio::TestTone => "test tone",
                    Audio::Burst => "burst 1750 Hz",
                    _ => "mic",
                },
            });
            r
        },
        |tx, armed| key_up(tx, armed, &plan, timeout, stop),
    );
    let seen = match &r {
        Ok(ev) => ev.tx_seen_ms(),
        Err(OnAirError::Aborted { evidence, .. } | OnAirError::FenceUnknown { evidence, .. }) => {
            evidence.tx_seen_ms()
        }
        Err(_) => None,
    };
    if let Some(e) = entry.as_mut() {
        e.tx_seen_ms = seen;
    }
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
    let pass = verdict(&ev, core.refused, plan.audio == Audio::Burst);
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
    // not exit 10: PTT up ends the burst in the firmware (radio_sm.c `ptt_release`), and so does its own max_ms
    if let Some(Err(e)) = &ev.cleanup.burst_off {
        let _ = writeln!(
            err,
            "warning: the 1750 Hz tone burst off failed ({e}); {} ({} ms)",
            if matches!(ev.cleanup.released, Some(Ok(()))) {
                "PTT up ended the burst, and the radio ends it by itself at its max_ms"
            } else {
                "the PTT release failed too, so the radio ends the burst by itself at its max_ms"
            },
            plan.hold_ms
        );
    }
    if pass.is_empty() {
        EXIT_PASS
    } else {
        EXIT_FAIL
    }
}

/// Why the test is not a pass (empty: a pass): the radio seen transmitting during the hold, and the fence's
/// refusal count unchanged from before PTT down to after the test; `burst` (the audio was the 1750 Hz burst): the
/// `features` view seen showing it on during the hold.
pub fn verdict(ev: &Evidence, refused_after: u32, burst: bool) -> Vec<String> {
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
    if burst && !ev.burst_seen {
        no.push(format!(
            "the radio's features view never showed the tone burst on during the hold ({})",
            if ev.burst_sent {
                "RADIO op 23 on was sent; a short hold may be too short to see it, try --seconds 2 or more"
            } else {
                "RADIO op 23 was never sent: the radio was not seen transmitting"
            }
        ));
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
            Audio::Burst => "a steady 1750 Hz tone (RADIO op 23)",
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
    if plan.audio == Audio::Burst {
        let _ = writeln!(
            out,
            "  tone burst seen: {}",
            match (ev.burst_sent, ev.burst_seen) {
                (_, true) => "yes (the features view showed tone_burst=1 during the hold)",
                (true, false) =>
                    "no (RADIO op 23 on was sent; the features view never showed tone_burst=1)",
                (false, false) =>
                    "no (RADIO op 23 was never sent: the radio was not seen transmitting)",
            }
        );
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
