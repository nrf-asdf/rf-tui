//! The terminal call the typed confirmation needs ([`crate::confirm`]): discarding input typed (or pasted) before
//! the prompt. An OS call, so unsafe code is allowed back in for this file only (`permit_callers.rs` lists it).
#![allow(unsafe_code)]

/// Discards whatever is waiting to be read on standard input, when it is a terminal: Unix `tcflush(0, TCIFLUSH)`,
/// Windows `FlushConsoleInputBuffer` on the console input handle. Best effort: a failure (stdin not a terminal, no
/// console) leaves the input as it was, and the confirmation's timing rule still refuses an answer that was waiting.
pub fn discard_typed_ahead() {
    #[cfg(unix)]
    // SAFETY: tcflush takes a file descriptor and a constant and touches no memory of ours; fd 0 is stdin.
    unsafe {
        libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH);
    }
    #[cfg(windows)]
    // SAFETY: GetStdHandle returns a handle owned by the process (or null / invalid, which FlushConsoleInputBuffer
    // refuses with an error code we ignore); neither call touches memory of ours.
    unsafe {
        use windows_sys::Win32::System::Console::{
            FlushConsoleInputBuffer, GetStdHandle, STD_INPUT_HANDLE,
        };
        let h = GetStdHandle(STD_INPUT_HANDLE);
        FlushConsoleInputBuffer(h);
    }
}
