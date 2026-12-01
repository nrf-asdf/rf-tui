//! The typed confirmation for anything that lets the radio transmit (`live tx-fence off` here; the on-air tests):
//! the operator types a word at a real terminal.
//!
//! Both stdin and stdout must be a terminal: the answer must come from a person at a keyboard, and what they are
//! confirming must be in front of them. There is no `--yes`, no environment variable and no expected-hash form.
//!
//! **Typed ahead.** A line already waiting when the prompt is shown (a pasted block holding the command and then
//! `transmit`, or the word typed while the plan was still being read from the radio) is not an answer to the plan.
//! Two things stop it: right after the prompt is written, input waiting on the terminal is discarded (Unix
//! `tcflush(TCIFLUSH)`, Windows `FlushConsoleInputBuffer`: [`crate::term`]), and an answer that arrives less than
//! [`MIN_ANSWER`] after the prompt is refused ([`ConfirmError::TooSoon`]) whatever it says. The discard reaches what
//! the OS holds; this program never reads stdin before the prompt, so nothing waits in its own buffer.
//!
//! **What this does not do.** It guards against accidents (a script, a pipe, a stray `yes |`, a command pasted from
//! a log), not against a determined caller: anyone who can run this program can also run it under a pseudo-terminal
//! and type the word. The licensed operator is in charge; this makes sure it is their hand on the keyboard, not that
//! nothing else could imitate it.

use std::fmt;
use std::io::{self, BufRead, IsTerminal, Write};
use std::time::{Duration, Instant};

/// The least time between the prompt and the answer: a person reads the plan before typing. Anything sooner was
/// typed or pasted ahead.
pub const MIN_ANSWER: Duration = Duration::from_secs(1);

/// A reader or writer and whether it is a terminal. [`stdin`] and [`stdout`] ask the OS; [`Tty::new`] takes the
/// caller's word, which tests use and which is exactly as strong as the module docs say.
/// (`dm32-proto/tests/permit_callers.rs` keeps `Tty::new` to the confirming modules in `src/`, and out of any
/// test that names a real port.)
pub struct Tty<T> {
    inner: T,
    is_tty: bool,
    /// Discards input waiting on the terminal, run right after the prompt is shown ([`stdin`] sets it).
    discard: Option<fn()>,
    /// Tests: how long after the prompt the answer is taken to arrive, in place of the clock.
    answered_after: Option<Duration>,
}

impl<T> Tty<T> {
    pub fn new(inner: T, is_tty: bool) -> Self {
        Self {
            inner,
            is_tty,
            discard: None,
            answered_after: None,
        }
    }

    /// Run `f` right after the prompt is shown, before the answer is read: it discards what was typed ahead.
    pub fn discarding(mut self, f: fn()) -> Self {
        self.discard = Some(f);
        self
    }

    /// Tests only (kept to tests by `permit_callers.rs`): the answer is taken to arrive `after` the prompt, so a
    /// test's ready-made line can stand for a person who read the plan. Without it the clock decides.
    pub fn answered_after(mut self, after: Duration) -> Self {
        self.answered_after = Some(after);
        self
    }

    /// The same terminal through a `dyn BufRead` (what the commands' environment holds), its discard and timing
    /// kept.
    pub fn as_dyn<'s>(&'s mut self) -> Tty<&'s mut (dyn BufRead + 's)>
    where
        T: BufRead + 's,
    {
        Tty {
            inner: &mut self.inner,
            is_tty: self.is_tty,
            discard: self.discard,
            answered_after: self.answered_after,
        }
    }

    pub fn is_tty(&self) -> bool {
        self.is_tty
    }

    pub fn get_mut(&mut self) -> &mut T {
        &mut self.inner
    }
}

/// Standard input, locked, whether it is a terminal, and the discard of what was typed ahead
/// ([`crate::term::discard_typed_ahead`]).
pub fn stdin() -> Tty<io::StdinLock<'static>> {
    let s = io::stdin();
    let tty = s.is_terminal();
    Tty::new(s.lock(), tty).discarding(crate::term::discard_typed_ahead)
}

/// Whether standard output is a terminal.
pub fn stdout_is_tty() -> bool {
    io::stdout().is_terminal()
}

#[derive(Debug)]
pub enum ConfirmError {
    /// `"stdin"` or `"stdout"` is not a terminal: nothing was asked, nothing read.
    NotATerminal(&'static str),
    /// End of input, or an empty line.
    NoAnswer,
    /// Something other than the word (as typed, trimmed).
    Wrong(String),
    /// The answer arrived this soon after the prompt, under [`MIN_ANSWER`]: typed or pasted ahead, not an answer to
    /// what was shown.
    TooSoon(Duration),
    Io(io::Error),
}

impl fmt::Display for ConfirmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfirmError::NotATerminal(which) => write!(
                f,
                "{which} is not a terminal: the confirmation must be typed by the operator at a terminal (no pipe, \
                 no script)"
            ),
            ConfirmError::NoAnswer => f.write_str("no answer: not confirmed"),
            ConfirmError::Wrong(got) => write!(f, "the answer was `{got}`: not confirmed"),
            ConfirmError::TooSoon(d) => write!(
                f,
                "the answer came {} ms after the prompt, under the {} ms a person takes to read it: typed or pasted \
                 ahead, not confirmed. Run the command again and type the word after reading the plan",
                d.as_millis(),
                MIN_ANSWER.as_millis()
            ),
            ConfirmError::Io(e) => write!(f, "reading the answer: {e}"),
        }
    }
}

impl std::error::Error for ConfirmError {}

/// Asks for `word` on `output` and reads one line from `input`. `Ok` only when the line, trimmed of surrounding
/// white space, is exactly `word` (case counts) and arrived at least [`MIN_ANSWER`] after the prompt (what was typed
/// ahead is discarded first: module docs). Both must be terminals, checked before anything is written or read.
pub fn typed_confirmation<R: BufRead, W: Write>(
    word: &str,
    input: &mut Tty<R>,
    output: &mut Tty<W>,
) -> Result<(), ConfirmError> {
    if !input.is_tty() {
        return Err(ConfirmError::NotATerminal("stdin"));
    }
    if !output.is_tty() {
        return Err(ConfirmError::NotATerminal("stdout"));
    }
    let o = output.get_mut();
    write!(o, "Type `{word}` to go on, anything else to stop: ").map_err(ConfirmError::Io)?;
    o.flush().map_err(ConfirmError::Io)?;
    if let Some(discard) = input.discard {
        discard();
    }
    let shown = Instant::now();
    let mut line = String::new();
    let n = input
        .get_mut()
        .read_line(&mut line)
        .map_err(ConfirmError::Io)?;
    let took = input.answered_after.unwrap_or_else(|| shown.elapsed());
    let got = line.trim();
    if n == 0 || got.is_empty() {
        let _ = writeln!(output.get_mut());
        return Err(ConfirmError::NoAnswer);
    }
    if got != word {
        return Err(ConfirmError::Wrong(got.to_string()));
    }
    if took < MIN_ANSWER {
        return Err(ConfirmError::TooSoon(took));
    }
    Ok(())
}
