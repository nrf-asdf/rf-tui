//! Path text as the user types it, shared by the Flasher's path fields, the Codeplug tab's prompts and the file
//! picker.

use std::path::{Path, PathBuf};

/// A path as typed: trimmed, `~/` for the home directory; `None` when empty.
pub fn typed_path(s: &str) -> Option<PathBuf> {
    typed_path_in(s, std::env::home_dir().as_deref())
}

/// [`typed_path`] with the home directory given (`~/` is `~\` as well on Windows). The picker passes its own, so
/// nothing depends on the process's environment.
pub fn typed_path_in(s: &str, home: Option<&Path>) -> Option<PathBuf> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let rest = t
        .strip_prefix("~/")
        .or_else(|| cfg!(windows).then(|| t.strip_prefix("~\\")).flatten());
    match (rest, home) {
        (Some(rest), Some(home)) => Some(home.join(rest)),
        _ => Some(PathBuf::from(t)),
    }
}
