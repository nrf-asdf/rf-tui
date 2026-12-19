//! The host's timers on the boot ROM path. Slow cable mode's answers go out every 30 ms against the ROM's 48 ms window
//! (`dm32_flash::handoff`), so a host whose short waits run late misses it every time. macOS does that to a process it
//! puts in the background (App Nap, a launchd Background job, `taskpolicy -b`): a 2 ms wait takes about 65 ms.
//!
//! [`Foreground`] takes the process out of that background state for the hand-off (`setpriority(PRIO_DARWIN_PROCESS,
//! 0, 0)`, measured to bring a 2 ms wait back to 2.5 ms) and puts it back after. A clamp set from outside
//! (`taskpolicy -c background`) cannot be lifted from inside; [`sleep_p95`] measures what is left, and the flash gate
//! refuses slow cable mode when the waits are still too late ([`COARSE`]). An OS call, so unsafe code is allowed back
//! in for this file only (`permit_callers.rs` lists it).
#![allow(unsafe_code)]

use std::time::{Duration, Instant};

/// A 2 ms wait's 95th percentile above which slow cable mode cannot meet the boot ROM's window: an answer every 30 ms
/// plus this much lateness must stay inside 48 ms, with room to spare.
pub const COARSE: Duration = Duration::from_millis(10);

/// The 95th percentile of 20 waits of 2 ms on this thread.
pub fn sleep_p95() -> Duration {
    let mut d: Vec<Duration> = (0..20)
        .map(|_| {
            let t = Instant::now();
            std::thread::sleep(Duration::from_millis(2));
            t.elapsed()
        })
        .collect();
    d.sort();
    d[18]
}

/// The process out of macOS's background state while it lives; the state as it was when dropped. Elsewhere nothing.
pub struct Foreground {
    was_background: bool,
}

impl Foreground {
    pub fn take() -> Self {
        let was_background = background();
        if was_background {
            set_background(false);
        }
        Self { was_background }
    }
}

impl Drop for Foreground {
    fn drop(&mut self) {
        if self.was_background {
            set_background(true);
        }
    }
}

#[cfg(target_os = "macos")]
const PRIO_DARWIN_PROCESS: libc::c_int = 4;
#[cfg(target_os = "macos")]
const PRIO_DARWIN_BG: libc::c_int = 0x1000;

/// Whether macOS has the process in its background state.
#[cfg(target_os = "macos")]
pub fn background() -> bool {
    // SAFETY: getpriority takes two integers and touches no memory of ours; for PRIO_DARWIN_PROCESS it answers 1 in
    // the background state and 0 out of it.
    unsafe { libc::getpriority(PRIO_DARWIN_PROCESS, 0) == 1 }
}

#[cfg(target_os = "macos")]
fn set_background(on: bool) {
    // SAFETY: setpriority takes three integers and touches no memory of ours. A failure leaves the state as it was,
    // which the gate's measurement then sees.
    unsafe {
        libc::setpriority(PRIO_DARWIN_PROCESS, 0, if on { PRIO_DARWIN_BG } else { 0 });
    }
}

#[cfg(not(target_os = "macos"))]
pub fn background() -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
fn set_background(_: bool) {}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// One test only: the state is the whole process's, and other tests in this binary run beside it.
    #[test]
    fn foreground_lifts_the_background_state_and_puts_it_back() {
        if background() {
            // the test process itself runs in the background state (a CI job, `taskpolicy -b`): leave it as it is
            eprintln!("not judged: this test process runs in macOS's background state");
            return;
        }
        set_background(true);
        assert!(background());
        {
            let _f = Foreground::take();
            assert!(!background(), "lifted while held");
        }
        assert!(background(), "put back when dropped");
        set_background(false);
        {
            let _f = Foreground::take();
        }
        assert!(!background(), "a process in the foreground stays there");
    }
}
