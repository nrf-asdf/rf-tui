//! Keeping the computer awake through a long write (`iddb write`: about 70 minutes on the radio's link).
//!
//! The radio ends a CPS session after 10 s of quiet (cps_openfw.c:697-700). A computer that goes to idle sleep in the
//! middle of the write stops sending for longer than that: the session ends, the write stops cleanly (the radio has no
//! database until a re-run), and the re-run reads the radio's database pages afresh first (about 21 minutes for a
//! worldwide database). On macOS the write therefore holds a power assertion for as long as it runs:
//! `caffeinate -dimsu -w <our pid>` (display, idle, disk and system sleep prevented, the user declared active;
//! caffeinate exits by itself when we do, and is ended when the write ends). Best effort: when caffeinate can't be
//! started the write goes on with a warning. Elsewhere a one-line note asks to keep the machine awake.

use std::io::{self, Write};
use std::process::{Child, Command, Stdio};

/// The power assertion, held while this lives: dropping it ends the `caffeinate` (if one was started).
#[must_use = "the computer is kept awake only while this is held"]
pub struct Awake(Option<Child>);

impl Awake {
    /// Whether a `caffeinate` was started.
    pub fn holding(&self) -> bool {
        self.0.is_some()
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        if let Some(c) = &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// The arguments given to `caffeinate` for process `pid`.
pub fn caffeinate_args(pid: u32) -> [String; 3] {
    ["-dimsu".into(), "-w".into(), pid.to_string()]
}

/// Keep this computer awake while the returned [`Awake`] is held, saying so (or what to do instead) on `err`.
pub fn keep_awake(err: &mut dyn Write) -> Awake {
    let pid = std::process::id();
    keep_awake_with(
        cfg!(target_os = "macos"),
        || {
            Command::new("caffeinate")
                .args(caffeinate_args(pid))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        },
        err,
    )
}

/// [`keep_awake`] with the platform and the spawn given (the tests' way in).
pub fn keep_awake_with(
    macos: bool,
    spawn: impl FnOnce() -> io::Result<Child>,
    err: &mut dyn Write,
) -> Awake {
    if !macos {
        let _ = writeln!(
            err,
            "note: keep this computer awake (no sleep or suspend) until the write finishes: a pause over 10 s ends \
             the radio's session and stops the write"
        );
        return Awake(None);
    }
    match spawn() {
        Ok(c) => {
            let _ = writeln!(
                err,
                "keeping this Mac awake while the write runs (caffeinate -dimsu -w {}, ended with the write)",
                std::process::id()
            );
            Awake(Some(c))
        }
        Err(e) => {
            let _ = writeln!(
                err,
                "warning: caffeinate could not be started ({e}): this Mac may sleep during the write, which ends the \
                 radio's session and stops it. Run the write under caffeinate (`caffeinate -dimsu rf-tui iddb \
                 write ...`), or keep the Mac awake"
            );
            Awake(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(b: Vec<u8>) -> String {
        String::from_utf8(b).unwrap()
    }

    #[test]
    fn args_name_our_pid() {
        assert_eq!(caffeinate_args(4242), ["-dimsu", "-w", "4242"]);
    }

    #[test]
    fn elsewhere_a_note_and_nothing_started() {
        let mut e = Vec::new();
        let a = keep_awake_with(false, || panic!("nothing is spawned off macOS"), &mut e);
        assert!(!a.holding());
        let e = text(e);
        assert!(e.starts_with("note: keep this computer awake"), "{e}");
        assert_eq!(e.lines().count(), 1, "{e}");
    }

    #[test]
    fn macos_spawn_failure_warns_and_recommends_caffeinate() {
        let mut e = Vec::new();
        let a = keep_awake_with(
            true,
            || Err(io::Error::new(io::ErrorKind::NotFound, "no such file")),
            &mut e,
        );
        assert!(!a.holding());
        let e = text(e);
        assert!(
            e.starts_with("warning: caffeinate could not be started (no such file)"),
            "{e}"
        );
        assert!(
            e.contains("caffeinate -dimsu rf-tui iddb write"),
            "{e}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn macos_holds_the_child_and_ends_it_on_drop() {
        let mut e = Vec::new();
        let a = keep_awake_with(true, || Command::new("sleep").arg("30").spawn(), &mut e);
        assert!(a.holding());
        let e = text(e);
        assert!(
            e.starts_with("keeping this Mac awake while the write runs (caffeinate -dimsu -w "),
            "{e}"
        );
        let pid = a.0.as_ref().unwrap().id();
        drop(a);
        // the child was killed and reaped: no such process now
        let alive = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "sleep {pid} still running");
    }
}
