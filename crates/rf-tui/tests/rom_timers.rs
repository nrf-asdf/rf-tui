//! The boot ROM path on a host whose timers run late (macOS throttling a process it puts in the background): slow
//! cable mode's answers go out every 30 ms against the ROM's 48 ms window, so a host whose 2 ms waits take far longer
//! misses the window every time. The gate measures the host's timers first and refuses, before any prompt or loader
//! byte (on the simulator: nothing sent at all), rather than ask the operator to switch the radio on for an answer
//! that cannot arrive. Without slow cable mode the answer goes out when the greeting's bytes arrive, and the timers
//! are not measured.

use std::cell::Cell;
use std::io::Cursor;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use dm32_flash::handoff::Entry;
use dm32_flash::stub::ROM_REPEAT;
use dm32_sim::{SimConfig, SimHandle};
use rf_tui::flash_cmd::sim_env;
use rf_tui::gates::EXIT_REFUSED;
use rf_tui::gates::flash::{FlashBackupRequest, FlashEnv, run_flash_backup};
use rf_tui::gates::real_port::Gate0;

#[path = "common/sim_ports.rs"]
mod sim_ports;
use sim_ports::Shared;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch(name: &str) -> Scratch {
    let d = std::env::temp_dir().join(format!("dm32-romtimers-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Scratch(d)
}

/// A host that sleeps 60 ms for 2 ms, as macOS does to a process at background QoS.
fn throttled() -> Duration {
    Duration::from_millis(60)
}

fn not_measured() -> Duration {
    panic!("the timers are measured only in slow cable mode")
}

struct Run {
    code: i32,
    err: String,
    sent: usize,
}

/// A backup through the boot ROM on the simulated radio, switched on at the port's first read; `sent` counts the bytes
/// the host wrote to the port.
fn rom_backup(e: &FlashEnv) -> (Run, SimHandle) {
    let sh = Shared::new(SimConfig::firmware_dm32());
    let sent = Rc::new(Cell::new(0usize));
    let s = Rc::clone(&sent);
    let mut off = true;
    let mut port = sh.port_with_read(
        move |b: &[u8], _: &SimHandle| s.set(s.get() + b.len()),
        move |h| {
            if off {
                off = false;
                h.power_cycle();
            }
        },
    );
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let f = run_flash_backup(
        &mut port,
        Gate0::Simulator,
        &FlashBackupRequest {
            entry: Entry::BootRom,
            data_flash: false,
        },
        e,
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
    );
    let run = Run {
        code: f.code,
        err: String::from_utf8(err).unwrap(),
        sent: sent.get(),
    };
    (run, sh.h)
}

#[test]
fn slow_cable_mode_on_late_timers_is_refused_with_nothing_sent() {
    let d = scratch("late");
    let mut e = sim_env(d.0.clone());
    e.timing.rom_repeat = Some(ROM_REPEAT);
    e.timer_probe = throttled;
    let (r, h) = rom_backup(&e);
    assert_eq!(r.code, EXIT_REFUSED, "{}", r.err);
    assert!(
        r.err.contains("a 2 ms wait takes 60.0 ms"),
        "the refusal gives the measurement: {}",
        r.err
    );
    assert!(
        r.err.contains("background"),
        "the refusal says what to do: {}",
        r.err
    );
    assert!(
        !r.err.contains("switch the radio"),
        "the operator is not asked to switch the radio: {}",
        r.err
    );
    assert_eq!(r.sent, 0, "nothing was sent to the radio");
    assert!(h.stub_frames().is_empty());
}

#[test]
fn without_slow_cable_mode_the_timers_are_not_measured() {
    let d = scratch("normal");
    let mut e = sim_env(d.0.clone());
    e.timer_probe = not_measured;
    let (r, _) = rom_backup(&e);
    assert_eq!(r.code, 0, "{}", r.err);
}

#[test]
fn the_real_probe_measures_a_2_ms_wait() {
    let p = rf_tui::timers::sleep_p95();
    assert!(p >= Duration::from_millis(2), "{p:?}");
}
