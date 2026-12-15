//! Path text as the user types it, shared by the Flasher's path fields, the Codeplug tab's prompts and the file
//! picker.

use std::path::PathBuf;

/// A path as typed: trimmed, `~/` for the home directory; `None` when empty.
pub fn typed_path(s: &str) -> Option<PathBuf> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    match (t.strip_prefix("~/"), std::env::home_dir()) {
        (Some(rest), Some(home)) => Some(home.join(rest)),
        _ => Some(PathBuf::from(t)),
    }
}
