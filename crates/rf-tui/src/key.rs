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
//! (null when transmitting was never seen), `audio` (`mic`, `test tone`, `burst 1750 Hz`), `power_after` (the level
//! name read back after the power was put back, or null), and when it keyed, in UTC to the millisecond ([`KeyTimes`],
//! null for a moment that did not happen): `ptt_down_utc`, `tx_first_seen_utc`, `tx_last_seen_utc`, `ptt_up_utc`,
//! `radio_uptime_ms` with `radio_uptime_at_utc`, and `poll_ms` (the hold's poll period). `ptt_sent`: PTT down was sent
//! (true even when its answer never came back, so no `ptt_down_utc`: it may have reached the radio), false when it
//! was not (refused, declined, stopped before PTT down), null when not known (a panic that lost how far the run got: in the
//! frame or the test; a panic later, in the power restore, still logs true or false). Every time in the line,
//! `time_utc` included, is fixed width ([`utc_ms`]: `YYYY-MM-DDTHH:MM:SS.mmmZ`, truncated). Then the checks given, null
//! when not: `tag`, `expect_hz`, `expect_mode`, `not_after_utc`. A run that panics after the plan is logged with
//! `exit_code` `"panic"` before the panic goes on. Under `--transmit`, `confirmed_by` is `flag` even when the run
//! then stops (the interrupt handler not installed). A log that cannot be written (not a regular file, a FIFO
//! included, is never opened for a blocking write) is a warning on stderr, never a change to the result.
//!
//! **Checks for a bench script**: `--expect-hz` / `--expect-mode` ([`expect_refusal`]) are checked on the first read
//! and again on the read the plan is made from, refused with nothing sent; the frame then refuses to key anywhere but
//! the plan's place, mode and TX frequency, so they hold at PTT down. `--not-after` ([`past_not_after`]) is checked at
//! the start and before the plan (refused, nothing sent), after the confirmation ([`run_onair`]: refused, exit 3, the
//! fence not lifted) and right before PTT down ([`key_up`]: no PTT, exit 10). `--tag` is only logged.
//!
//! **The power level put back**: the level the radio was at before the test lowered it (the first `status` read of
//! the session) is put back once [`run_onair`] has returned (PTT up, the fence re-blocked and confirmed, or never
//! lifted) and the `core` view shows the radio idle (PTT up is not the end of the over: a DMR tail or an FM end tone
//! keeps it on air; waited for up to [`IDLE_WAIT_MS`]): RADIO op 7 through the control session, one step at a time
//! the short way, each seen in the view, until the level found shows ([`put_power_back`]). Nothing is sent when the
//! radio is already at it (a refusal before the power was lowered, a level found at the lowest). After a pass, exit
//! 9, exit 10 with the fence confirmed, a refusal after the lowering, or a declined confirmation; not when the fence
//! state is unknown (exit 8), PTT went down and PTT up was not confirmed, or the test body panicked, where the radio
//! is left alone and the output says so. A restore that fails (the radio still on air after the wait, a step
//! refused) is a line on stdout and a warning on stderr naming `rf-tui live power next`, never a change to the
//! exit code. The
//! transmit log's `power_after` is the level name read back after it (null when not read).
//!
//! **Pass** (exit 0): the `core` view showed `state=tx` during the hold, and `txlim.refused` was the same before PTT
//! down and after the fence was blocked again; with `--burst`, also the `features` view showed `tone_burst=1` during
//! the hold. Otherwise exit 9, with what was and was not seen.

use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::time::{Duration, Instant};

use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::live::RadioOp;
use dm32_proto::transport::Transport;
use dm32_proto::view;

use crate::confirm::ConfirmError;
use crate::control::{ControlSession, Identified, LiveStatus, SessionError, read_status};
use crate::live_cmd::{LiveEnv, fence_text, where_text};
use crate::onair::{
    Audio, DMR_TAIL_MS, EXIT_ABORTED, EXIT_FAIL, EXIT_FENCE, EXIT_PASS, EXIT_REFUSED, Evidence,
    HOLD_POLL_MS, OnAirError, OperatorOk, Place, PlanFence, TONE_LEFT_ON, TxPlan, key_up, mhz,
    parrot_max_ms, past_not_after, run_onair, split_refusal, utc_ms,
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
    /// The power level's name read back after it was put back (or found already there); `None`: not read.
    power_after: Option<String>,
    times: KeyTimes,
    /// PTT down was sent (it may have reached the radio even when its answer did not come back): `Some(false)`
    /// when it was not, `None` when that is not known (a panic lost how far the run got).
    ptt_sent: Option<bool>,
    /// The flags the run was checked against (`--tag`, `--expect-hz`, `--expect-mode`, `--not-after`).
    tag: Option<String>,
    expect_hz: Option<u32>,
    expect_mode: Option<&'static str>,
    not_after: Option<String>,
}

/// When a keyed run's moments happened, as UTC (RFC 3339, truncated to the millisecond), from the host's monotonic
/// clock anchored to its wall clock once, when the run is over. `None`: that moment did not happen, or a panic lost
/// the run's evidence.
#[derive(Debug, Clone, Default)]
struct KeyTimes {
    /// The radio answered PTT down (it keyed before answering: up to one serial round-trip before this).
    ptt_down: Option<String>,
    /// The first and the last hold poll whose `core` view showed `state=tx` (when the answer came back).
    tx_first_seen: Option<String>,
    tx_last_seen: Option<String>,
    /// The radio answered PTT up (the cleanup's first step), PTT having gone down.
    ptt_up: Option<String>,
    /// The radio's own clock (`link` `uptime_ms`) at its last reading during the hold, and when that was.
    radio_uptime_ms: Option<u64>,
    radio_uptime_at: Option<String>,
}

fn key_times(ev: &Evidence) -> KeyTimes {
    let (now_i, now_t) = (Instant::now(), jiff::Timestamp::now());
    let utc = |i: Instant| {
        let back = jiff::SignedDuration::try_from(now_i.saturating_duration_since(i)).ok()?;
        let t = now_t.checked_sub(back).ok()?;
        Some(utc_ms(t))
    };
    KeyTimes {
        ptt_down: ev.ptt_down_answered.and_then(utc),
        tx_first_seen: ev.tx_seen.and_then(|(a, _)| utc(a)),
        tx_last_seen: ev.tx_seen.and_then(|(_, b)| utc(b)),
        ptt_up: ev.ptt_up_answered.and_then(utc),
        radio_uptime_ms: ev.clock.map(|(_, up)| up),
        radio_uptime_at: ev.clock.and_then(|(at, _)| utc(at)),
    }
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
        "time_utc": utc_ms(jiff::Timestamp::now()),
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
        "power_after": e.power_after,
        "ptt_down_utc": e.times.ptt_down,
        "tx_first_seen_utc": e.times.tx_first_seen,
        "tx_last_seen_utc": e.times.tx_last_seen,
        "ptt_up_utc": e.times.ptt_up,
        "radio_uptime_ms": e.times.radio_uptime_ms,
        "radio_uptime_at_utc": e.times.radio_uptime_at,
        "poll_ms": HOLD_POLL_MS,
        "ptt_sent": e.ptt_sent,
        "tag": e.tag,
        "expect_hz": e.expect_hz,
        "expect_mode": e.expect_mode,
        "not_after_utc": e.not_after,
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

/// The line naming what the run was checked against, printed before the plan; `None` when no such flag was given.
fn checks_text(a: &KeyArgs) -> Option<String> {
    let mut v = Vec::new();
    if let Some(t) = &a.tag {
        v.push(format!("tag {t}"));
    }
    if let Some(hz) = a.expect_hz {
        v.push(format!("TX frequency {} MHz as expected", mhz(hz)));
    }
    if let Some(m) = a.expect_mode {
        v.push(format!("mode {} as expected", m.as_str()));
    }
    if let Some(t) = a.not_after {
        v.push(format!(
            "not after {} (no fence lift or PTT down later)",
            utc_ms(t)
        ));
    }
    (!v.is_empty()).then(|| format!("checks: {}", v.join("; ")))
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

/// Why the radio is not where `--expect-hz` / `--expect-mode` say (`None`: it is, or they were not given).
pub fn expect_refusal(st: &LiveStatus, a: &KeyArgs) -> Option<String> {
    if let Some(m) = a.expect_mode
        && st.mode != m.as_str()
    {
        return Some(format!(
            "--expect-mode {}: the radio is in {}",
            m.as_str(),
            st.mode
        ));
    }
    if let Some(hz) = a.expect_hz
        && st.tx_hz != hz
    {
        return Some(format!(
            "--expect-hz {hz} ({} MHz): the radio's TX frequency is {} ({} MHz)",
            mhz(hz),
            st.tx_hz,
            mhz(st.tx_hz)
        ));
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
    if let Some(why) = past_not_after(a.not_after) {
        return refuse(err, why);
    }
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
    if let Some(why) = expect_refusal(&st, a) {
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
    if let Some(why) = expect_refusal(&st, a).or_else(|| past_not_after(a.not_after)) {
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
        not_after: a.not_after,
    };
    if st.vfo {
        let _ = writeln!(
            out,
            "note: on the VFO the power level is the VFO's own setting: the test sets it to the lowest before it \
             asks you, and puts it back after the test, even if you do not go on (if it cannot, it says so: set it \
             with `rf-tui live power next`)"
        );
    }
    if let Some(line) = checks_text(a) {
        let _ = writeln!(out, "{line}");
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
                power_after: None,
                times: KeyTimes::default(),
                // set once the frame has returned, before the power restore; a panic before that leaves it unknown
                ptt_sent: None,
                tag: a.tag.clone(),
                expect_hz: a.expect_hz,
                expect_mode: a.expect_mode.map(|m| m.as_str()),
                not_after: a.not_after.map(utc_ms),
            });
            r
        },
        |tx, armed| key_up(tx, armed, &plan, timeout, stop),
    );
    let (seen, times, ptt_sent) = match &r {
        Ok(ev) => (ev.tx_seen_ms(), key_times(ev), Some(ev.keyed)),
        Err(OnAirError::Aborted { evidence, .. } | OnAirError::FenceUnknown { evidence, .. }) => (
            evidence.tx_seen_ms(),
            key_times(evidence),
            // a panic in the test says nothing of how far it got (its evidence assumes PTT went down)
            (!evidence.panicked).then_some(evidence.keyed),
        ),
        // refused, not confirmed, or the session before the transmit step: PTT down never sent
        Err(_) => (None, KeyTimes::default(), Some(false)),
    };
    // the power back to the level found, now that run_onair has returned: PTT up and the fence confirmed blocking,
    // or never lifted. Not when the fence state is unknown (exit 8) or the test body panicked: the radio left alone.
    let left_alone = match &r {
        Err(e) if e.exit_code() == EXIT_FENCE => Some(
            "the TX fence state is unknown after the test: the radio is left alone".to_string(),
        ),
        Err(OnAirError::Aborted { evidence, .. }) if evidence.panicked => {
            Some("the test panicked: the radio is left alone".to_string())
        }
        // PTT went down and PTT up was not confirmed: it may still be held, keyed through the fence (checked only at
        // key-up), so no control op until the radio's own time-out has let it go and the operator has looked
        Ok(ev) if ptt_not_up(ev) => Some(PTT_NOT_UP.to_string()),
        Err(OnAirError::Aborted { evidence, .. }) if ptt_not_up(evidence) => {
            Some(PTT_NOT_UP.to_string())
        }
        _ => None,
    };
    // what the test saw, in the entry before the power restore: a panic there still logs it
    if let Some(e) = entry.as_mut() {
        e.tx_seen_ms = seen;
        e.times = times;
        e.ptt_sent = ptt_sent;
    }
    let back = match left_alone {
        Some(why) => {
            if st.power != 0 {
                // the power may never have been lowered (the fence can be lost first): no claim either way
                let _ = writeln!(
                    out,
                    "power: NOT put back ({why}): the power level is unknown; check it with rf-tui live status"
                );
                let _ = writeln!(
                    err,
                    "warning: the power level was not put back ({why}): it is unknown; check it with rf-tui live status"
                );
            }
            PowerBack::default()
        }
        None => put_power_back(s, &st, env.poll, out, err),
    };
    if let Some(e) = entry.as_mut() {
        e.power_after = back.after.clone();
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
        back.keyed.as_deref().or(power.as_deref()).unwrap_or("?"),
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
            burst_off_reason(&ev.cleanup.released),
            plan.hold_ms
        );
    }
    if pass.is_empty() {
        EXIT_PASS
    } else {
        EXIT_FAIL
    }
}

/// Why a burst whose op 23 off failed still ends, by what happened to the PTT release.
fn burst_off_reason(released: &Option<Result<(), String>>) -> &'static str {
    match released {
        Some(Ok(())) => "PTT up ended the burst, and the radio ends it by itself at its max_ms",
        Some(Err(_)) => {
            "the PTT release failed too, so the radio ends the burst by itself at its max_ms"
        }
        None => {
            "the PTT release was never attempted, so the radio ends the burst by itself at its max_ms"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{burst_off_reason, power_step};

    #[test]
    fn the_power_step_direction_is_the_short_way() {
        assert_eq!(power_step(4, 2), -1); // now, found
        assert_eq!(power_step(0, 3), 1);
    }

    #[test]
    fn the_burst_off_reason_follows_the_release() {
        assert!(burst_off_reason(&Some(Ok(()))).starts_with("PTT up ended"));
        assert!(burst_off_reason(&Some(Err("x".into()))).contains("failed too"));
        let none = burst_off_reason(&None);
        assert!(none.contains("never attempted"), "{none}");
        assert!(!none.contains("failed too"), "{none}");
    }
}

/// How often the view is read for a power step to show.
const TRIES: u32 = 6;

/// How long [`put_power_back`] waits for the `core` view to show `state=idle` before each power step. PTT up does
/// not end the over: a DMR over stays on air up to [`DMR_TAIL_MS`] (1.8 s: three end-tone tail holds, the
/// superframe and the queued bursts), and an FM over keeps its roger beep (2 x 100 ms) or end tone (the firmware cuts
/// a tone sequence at 900 ms, `SIG_MAX_MS`) and then a DCS tail (300 ms), about 1.2 s at most. 4 s is more than
/// twice either; a radio still on air after it is kept on air by something else, and the power is left alone.
const IDLE_WAIT_MS: u32 = 4000;
const _: () = assert!(IDLE_WAIT_MS >= 2 * DMR_TAIL_MS);

/// Why the power is left alone after a run that keyed and could not confirm PTT up.
const PTT_NOT_UP: &str =
    "PTT up was not confirmed, so PTT may still be held: the radio is left alone";

/// PTT down was sent and PTT up not confirmed.
fn ptt_not_up(ev: &Evidence) -> bool {
    ev.keyed && !matches!(ev.cleanup.released, Some(Ok(())))
}

/// The `core` view read until it shows `state=idle`, every `poll`, for at most [`IDLE_WAIT_MS`]: the view, or why not.
fn wait_idle<T: Transport>(
    s: &mut ControlSession<T>,
    poll: Duration,
) -> Result<LiveStatus, String> {
    let bound = Duration::from_millis(u64::from(IDLE_WAIT_MS));
    let t0 = Instant::now();
    loop {
        let st = s
            .status()
            .map_err(|e| format!("reading the radio's view: {e}"))?;
        if st.state == "idle" {
            return Ok(st);
        }
        let gone = t0.elapsed();
        if gone >= bound {
            return Err(format!(
                "the radio was still on air after {} s",
                IDLE_WAIT_MS / 1000
            ));
        }
        std::thread::sleep(poll.max(Duration::from_millis(20)).min(bound - gone));
    }
}

/// What [`put_power_back`] saw: the level the radio was at after the test, before any step (after a key-up, the
/// level it keyed at), and the level read back at the end. `None`: not read.
#[derive(Debug, Default)]
struct PowerBack {
    keyed: Option<String>,
    after: Option<String>,
}

/// The power level back to `found`'s, called only after [`run_onair`] has returned: RADIO op 7 through the control
/// session (the fence confirmed blocking before each, [`ControlSession::command`]), one step at a time, each seen in
/// the view: `+1` from below (op 7 wraps at `power_count`, so from the lowest to level k takes k steps), `-1` from
/// above ([`power_step`]). Before each step the view must show the radio idle ([`wait_idle`]). Nothing is sent when
/// the radio is already at it. A failure is [`not_put_back`], never a change to the result.
fn put_power_back<T: Transport>(
    s: &mut ControlSession<T>,
    found: &LiveStatus,
    poll: Duration,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> PowerBack {
    let mut st = match s.status() {
        Ok(st) => st,
        Err(e) => {
            // found at the lowest: nothing to put back, whatever the view says now
            if found.power != 0 {
                not_put_back(
                    &format!("reading the radio's view: {e}"),
                    "unknown",
                    out,
                    err,
                );
            }
            return PowerBack::default();
        }
    };
    let keyed = Some(st.power_name.clone());
    if st.power == found.power {
        return PowerBack {
            keyed,
            after: Some(st.power_name),
        };
    }
    let count = st.power_count.max(1);
    let why = (|| -> Result<(), String> {
        for _ in 0..count {
            if st.power == found.power {
                return Ok(());
            }
            // never while the radio is on air: PTT up is not the end of the over (a DMR tail, an FM end tone)
            st = wait_idle(s, poll)?;
            if st.power == found.power {
                return Ok(());
            }
            let step = power_step(st.power, found.power);
            let want = if step < 0 {
                st.power - 1
            } else {
                (st.power + 1) % count
            };
            let dir = if step < 0 { "down" } else { "up" };
            s.command(|g| g.radio(RadioOp::Power(step)))
                .map_err(|e| match e {
                    SessionError::FenceLost(_) => format!("{e}: RADIO op 7 not sent"),
                    e => format!("RADIO op 7 step {dir}: {e}"),
                })?;
            let mut seen = false;
            for _ in 0..TRIES {
                st = s
                    .status()
                    .map_err(|e| format!("reading the radio's view: {e}"))?;
                if st.power == want {
                    seen = true;
                    break;
                }
            }
            if !seen {
                return Err(format!(
                    "the radio's view does not show the next level {dir} (it shows `{}`)",
                    st.power_name
                ));
            }
        }
        if st.power == found.power {
            Ok(())
        } else {
            Err(format!(
                "{count} steps did not reach `{}` (the view shows `{}`)",
                found.power_name, st.power_name
            ))
        }
    })();
    match why {
        Ok(()) => {
            let _ = writeln!(
                out,
                "power: put back to {} (level {} of {count}), as found",
                st.power_name,
                st.power + 1
            );
        }
        Err(why) => {
            // the level now, read once more (`unknown` when it cannot be read)
            let now = s.status().map(|x| x.power_name).ok();
            not_put_back(&why, now.as_deref().unwrap_or("unknown"), out, err);
            return PowerBack { keyed, after: now };
        }
    }
    PowerBack {
        keyed,
        after: Some(st.power_name),
    }
}

/// Which way one RADIO op 7 step goes from level `now` to the one `found`: down (`-1`) when the radio is above it,
/// up (`+1`) when below (op 7 wraps at `power_count`, so up from above would pass through every higher level).
fn power_step(now: u32, found: u32) -> i8 {
    if now > found { -1 } else { 1 }
}

/// The power level not put back: a line on `out` and a warning on `err`, both naming the command that sets it.
fn not_put_back(why: &str, now: &str, out: &mut dyn Write, err: &mut dyn Write) {
    let _ = writeln!(
        out,
        "power: NOT put back ({why}): it is {now}; set it with rf-tui live power next"
    );
    let _ = writeln!(
        err,
        "warning: the power level was not put back ({why}): it is {now}; set it with rf-tui live power next"
    );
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
