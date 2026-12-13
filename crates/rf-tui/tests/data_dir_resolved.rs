//! `migrate_at_start` fixes the data dir for the rest of the process: a journal removed mid-session (a recovery
//! finished) does not switch `data_dir()` to the new dir, which would orphan the old one. Its own test binary: the one
//! test here sets `HOME` (and `LOCALAPPDATA`) to a temp dir, and `data_dir()` is settled once per process.

use std::fs;

use rf_tui::data_dir::{base, data_dir, migrate_at_start, old_base};

#[test]
fn data_dir_settled_once_per_process() {
    let t = tempfile::tempdir().unwrap();
    let root = if cfg!(windows) {
        t.path().join(".local").join("share")
    } else {
        t.path().to_path_buf()
    };
    // SAFETY: the only test in this binary, so no other thread reads the environment
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("HOME", t.path());
        std::env::set_var("LOCALAPPDATA", t.path().join(".local").join("share"));
    }
    let (old, new) = (old_base(&root), base(&root));
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("flash-journal.json"), b"{}").unwrap();
    fs::write(old.join("bench.jsonl"), b"{}\n").unwrap();

    let m = migrate_at_start().unwrap();
    assert!(!m.moved_dir);
    assert_eq!(
        data_dir(),
        Some(old.clone()),
        "the journal keeps the old dir"
    );
    // the recovery finishes mid-session: the dir in use does not change until the next start
    fs::remove_file(old.join("flash-journal.json")).unwrap();
    assert_eq!(data_dir(), Some(old.clone()));
    assert!(!new.exists());
}
