//! The end-to-end harness: the real `rf-tui --sim` binary in a pseudo-terminal, driven by key escape
//! sequences, its output parsed by `vt100` into the screen a user would see.
//!
//! Started through `tests/common/bin.rs` (`bin_at`), the one way a test runs the binary; the test file includes it
//! as `crate::bin`.
//!
//! Unix only (`openpty`). No fallback: if a pseudo-terminal cannot be opened (a CI container without `/dev/ptmx` or
//! `devpts`), [`Tui::start`] panics with the reason, so the tests fail loudly instead of skipping.
//!
//! Every wait has a timeout ([`WAIT`] unless given); a failed wait returns the last screen, so the failure shows what
//! was on it. A [`Tui`] dropped while its process runs kills the process: a failed test leaves nothing behind.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The default timeout of a wait.
pub const WAIT: Duration = Duration::from_secs(10);
/// How long [`Tui::quit`] gives the process to exit.
pub const EXIT_WAIT: Duration = Duration::from_secs(5);
/// The terminal's fixed size.
pub const COLS: u16 = 160;
pub const ROWS: u16 = 45;
/// Between two keys: the TUI reads keys in batches, and a lone Esc followed at once by another key would be read
/// as one Alt-key sequence.
const KEY_GAP: Duration = Duration::from_millis(15);
const ESC_GAP: Duration = Duration::from_millis(80);
/// The quit question over unsaved edits.
pub const QUIT_QUESTION: &str = "Quit with unsaved edits?";

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Esc,
    Tab,
    BackTab,
    PgUp,
    PgDn,
    Space,
    Backspace,
    Char(char),
    Ctrl(char),
}

impl Key {
    /// The bytes an xterm sends for the key.
    fn bytes(self) -> Vec<u8> {
        match self {
            Key::Up => b"\x1b[A".to_vec(),
            Key::Down => b"\x1b[B".to_vec(),
            Key::Right => b"\x1b[C".to_vec(),
            Key::Left => b"\x1b[D".to_vec(),
            Key::Enter => b"\r".to_vec(),
            Key::Esc => b"\x1b".to_vec(),
            Key::Tab => b"\t".to_vec(),
            Key::BackTab => b"\x1b[Z".to_vec(),
            Key::PgUp => b"\x1b[5~".to_vec(),
            Key::PgDn => b"\x1b[6~".to_vec(),
            Key::Space => b" ".to_vec(),
            Key::Backspace => b"\x7f".to_vec(),
            Key::Char(c) => c.to_string().into_bytes(),
            Key::Ctrl(c) => vec![(c.to_ascii_lowercase() as u8) & 0x1f],
        }
    }
}

/// A fresh, empty scratch HOME for test `name`, under the cargo target dir (never the real home).
pub fn scratch_home(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("e2e-pty")
        .join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The data dir the binary uses under `home`.
#[allow(dead_code)]
pub fn data_dir(home: &Path) -> PathBuf {
    home.join(".local")
        .join("share")
        .join(rf_tui::data_dir::NAME)
}

pub struct Tui {
    child: Child,
    master: File,
    parser: Arc<Mutex<vt100::Parser>>,
    status: Option<ExitStatus>,
}

/// `fd` closed on exec, so another test's child does not inherit it.
fn cloexec(fd: libc::c_int) {
    // SAFETY: fcntl on an fd this process owns
    let r = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    assert_ne!(r, -1, "fcntl: {}", std::io::Error::last_os_error());
}

impl Tui {
    /// Start `rf-tui --sim` with `HOME=home`, `TERM=xterm-256color`, in a [`COLS`]×[`ROWS`] terminal.
    pub fn start(home: &Path) -> Tui {
        // one start at a time in this test binary: the pty's fds are not yet close-on-exec between openpty and
        // `cloexec`, and a child spawned by a parallel test in that window would inherit (and hold open) them
        static SPAWN: Mutex<()> = Mutex::new(());
        let spawning = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
        let (mut m, mut s) = (-1, -1);
        let mut ws = libc::winsize {
            ws_row: ROWS,
            ws_col: COLS,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: out-pointers to locals; a null name and termios ask for the defaults
        let r = unsafe {
            libc::openpty(
                &mut m,
                &mut s,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            )
        };
        assert_eq!(
            r,
            0,
            "no pseudo-terminal (openpty): {}; the end-to-end tests need one and do not skip",
            std::io::Error::last_os_error()
        );
        cloexec(m);
        cloexec(s);
        // SAFETY: both fds were just opened by openpty and are owned here alone
        let (master, slave) = unsafe { (File::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
        let io = |fd: &OwnedFd| Stdio::from(fd.try_clone().expect("dup the pty's slave"));
        // through the isolated helper (tests/data_dir.rs holds every test to it): HOME and LOCALAPPDATA at `home`
        let mut cmd = crate::bin::bin_at(home);
        cmd.arg("--sim")
            .env("TERM", "xterm-256color")
            .env("RUST_BACKTRACE", "1")
            .stdin(io(&slave))
            .stdout(io(&slave))
            .stderr(io(&slave));
        // nothing from the caller's environment that changes what the binary does or draws
        for v in [
            "COLUMNS",
            "LINES",
            "NO_COLOR",
            "RFTUI_ALLOW_SCRIPTED_WRITE",
            "DM32_ALLOW_SCRIPTED_WRITE",
        ] {
            cmd.env_remove(v);
        }
        // SAFETY: only async-signal-safe calls between fork and exec: a new session, the pty (stdin) its
        // controlling terminal, as a terminal emulator does
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().expect("start rf-tui --sim");
        drop(slave);
        drop(spawning);
        let parser = Arc::new(Mutex::new(vt100::Parser::new(ROWS, COLS, 0)));
        let mut reader = master.try_clone().expect("dup the pty's master");
        let p = Arc::clone(&parser);
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            // ends at EOF or EIO (Linux: every slave fd closed)
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                p.lock().unwrap().process(&buf[..n]);
            }
        });
        Tui {
            child,
            master,
            parser,
            status: None,
        }
    }

    fn write(&mut self, b: &[u8]) {
        self.master.write_all(b).expect("write to the pty");
        self.master.flush().unwrap();
    }

    /// Press `keys`, one at a time.
    pub fn keys(&mut self, keys: &[Key]) {
        for k in keys {
            self.write(&k.bytes());
            std::thread::sleep(if *k == Key::Esc { ESC_GAP } else { KEY_GAP });
        }
    }

    /// Type `s`, one key press per character (not a paste).
    pub fn text(&mut self, s: &str) {
        let keys: Vec<Key> = s.chars().map(Key::Char).collect();
        self.keys(&keys);
    }

    /// The screen as rows of text (trailing blanks dropped).
    pub fn screen(&self) -> String {
        self.parser.lock().unwrap().screen().contents()
    }

    /// Wait until the screen shows `needle` (as is, or with box borders and line breaks folded into single
    /// spaces, so a phrase the layout wraps still matches). The screen on success; the last screen on timeout.
    pub fn wait_for(&mut self, needle: &str, timeout: Duration) -> Result<String, String> {
        self.wait_until(&format!("{needle:?}"), timeout, |s| {
            s.contains(needle) || words(s).contains(needle)
        })
    }

    /// Wait until `done` holds of the screen; `what` names it in the error.
    pub fn wait_until(
        &mut self,
        what: &str,
        timeout: Duration,
        mut done: impl FnMut(&str) -> bool,
    ) -> Result<String, String> {
        let until = Instant::now() + timeout;
        loop {
            let s = self.screen();
            if done(&s) {
                return Ok(s);
            }
            if let Some(st) = self.exited() {
                return Err(format!(
                    "waiting for {what}: the process exited ({st}); last screen:\n{s}"
                ));
            }
            if Instant::now() >= until {
                return Err(format!(
                    "waiting for {what}: not within {timeout:?}; last screen:\n{s}"
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// [`Tui::wait_for`] with [`WAIT`], panicking with the last screen on timeout.
    pub fn expect(&mut self, needle: &str) -> String {
        self.wait_for(needle, WAIT)
            .unwrap_or_else(|e| panic!("{e}"))
    }

    fn exited(&mut self) -> Option<ExitStatus> {
        if self.status.is_none() {
            self.status = self.child.try_wait().expect("try_wait");
        }
        self.status
    }

    /// `q`, `y` to the quit question if it comes; the process must exit 0 within [`EXIT_WAIT`]. Whether the
    /// question came.
    pub fn quit(mut self) -> bool {
        self.keys(&[Key::Char('q')]);
        let until = Instant::now() + EXIT_WAIT;
        let mut asked = false;
        loop {
            if let Some(st) = self.exited() {
                assert!(
                    st.success(),
                    "exit status {st}; last screen:\n{}",
                    self.screen()
                );
                return asked;
            }
            if !asked && words(&self.screen()).contains(QUIT_QUESTION) {
                asked = true;
                self.keys(&[Key::Char('y')]);
            }
            assert!(
                Instant::now() < until,
                "did not exit within {EXIT_WAIT:?} of q; last screen:\n{}",
                self.screen()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Kill the process (no quit, no flush: as a crash or a closed terminal would end it) and wait for it.
    pub fn kill(mut self) {
        let _ = self.child.kill();
        self.status = Some(self.child.wait().expect("wait for the killed process"));
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        // never `exited()` here: its `expect` would panic again during a test's unwind and abort the run
        if self.status.is_none() && self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// `s` with box-drawing characters dropped and all whitespace (line breaks included) folded into single spaces.
pub fn words(s: &str) -> String {
    s.chars()
        .map(|c| {
            if ('\u{2500}'..='\u{257F}').contains(&c) {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
