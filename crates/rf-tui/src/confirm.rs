//! The typed confirmation for anything that lets the radio transmit (`live tx-fence off` here; the on-air tests):
//! the operator types a word at a real terminal.
//!
//! Both stdin and stdout must be a terminal: the answer must come from a person at a keyboard, and what they are
//! confirming must be in front of them. There is no `--yes`, no environment variable and no expected-hash form.
//!
//! **What this does not do.** It guards against accidents (a script, a pipe, a stray `yes |`, a command pasted from
//! a log), not against a determined caller: anyone who can run this program can also run it under a pseudo-terminal
//! and type the word. The licensed operator is in charge; this makes sure it is their hand on the keyboard, not that
//! nothing else could imitate it.

use std::fmt;
use std::io::{self, BufRead, IsTerminal, Write};

/// A reader or writer and whether it is a terminal. [`stdin`] and [`stdout`] ask the OS; [`Tty::new`] takes the
/// caller's word, which tests use and which is exactly as strong as the module docs say.
pub struct Tty<T> {
    inner: T,
    is_tty: bool,
}

impl<T> Tty<T> {
    pub fn new(inner: T, is_tty: bool) -> Self {
        Self { inner, is_tty }
    }

    pub fn is_tty(&self) -> bool {
        self.is_tty
    }

    pub fn get_mut(&mut self) -> &mut T {
        &mut self.inner
    }
}

/// Standard input, locked, and whether it is a terminal.
pub fn stdin() -> Tty<io::StdinLock<'static>> {
    let s = io::stdin();
    let tty = s.is_terminal();
    Tty::new(s.lock(), tty)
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
            ConfirmError::Io(e) => write!(f, "reading the answer: {e}"),
        }
    }
}

impl std::error::Error for ConfirmError {}

/// Asks for `word` on `output` and reads one line from `input`. `Ok` only when the line, trimmed of surrounding
/// white space, is exactly `word` (case counts). Both must be terminals, checked before anything is written or read.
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
    let mut line = String::new();
    let n = input
        .get_mut()
        .read_line(&mut line)
        .map_err(ConfirmError::Io)?;
    let got = line.trim();
    if n == 0 || got.is_empty() {
        let _ = writeln!(output.get_mut());
        return Err(ConfirmError::NoAnswer);
    }
    if got != word {
        return Err(ConfirmError::Wrong(got.to_string()));
    }
    Ok(())
}
