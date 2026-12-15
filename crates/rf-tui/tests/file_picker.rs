//! The shared file picker (spec G2). Temp dirs built in each test; nothing under the real home.
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rf_tui::tui::file_picker::{FilePick, FilePicker, PickerConfig, Shortcut};
use rf_tui::tui::paths::typed_path;

/// HOME is process-wide; the tests that set or read it take this.
static HOME: Mutex<()> = Mutex::new(());

fn cfg(start: &Path) -> PickerConfig {
    PickerConfig {
        title: "Open a file".into(),
        start: start.to_path_buf(),
        fallback: vec![],
        shortcuts: vec![],
        show: Box::new(|_, _| true),
        label_file: Box::new(|_| None),
        label_dir: Box::new(|_| None),
        typed: String::new(),
        note: None,
    }
}

fn press(p: &mut FilePicker, code: KeyCode) -> FilePick {
    p.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl_a(p: &mut FilePicker) {
    p.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
}

fn type_text(p: &mut FilePicker, text: &str) {
    for c in text.chars() {
        press(p, KeyCode::Char(c));
    }
}

fn file_at(path: &Path, len: usize, mtime: SystemTime) {
    fs::write(path, vec![7u8; len]).unwrap();
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
}

fn tmp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// Moves the cursor to the first row containing `text`.
fn select(p: &mut FilePicker, text: &str) {
    let at = p.rows().iter().position(|r| r.contains(text)).unwrap();
    press(p, KeyCode::Home);
    for _ in 0..at {
        press(p, KeyCode::Down);
    }
}

#[test]
fn lists_folders_then_files_newest_first() {
    let d = tmp();
    fs::create_dir(d.path().join("b")).unwrap();
    fs::create_dir(d.path().join("a")).unwrap();
    let t = SystemTime::now() - Duration::from_secs(3600);
    file_at(&d.path().join("old.bin"), 3, t);
    file_at(&d.path().join("new.bin"), 3, t + Duration::from_secs(60));
    let mut c = cfg(d.path());
    c.shortcuts = vec![Shortcut {
        label: "Home".into(),
        path: d.path().to_path_buf(),
    }];
    let p = FilePicker::open(c);
    let rows = p.rows();
    assert_eq!(rows.len(), 6, "{rows:?}");
    assert_eq!(rows[0], "Home");
    assert_eq!(rows[1], "..");
    assert_eq!(rows[2], "a/");
    assert_eq!(rows[3], "b/");
    assert!(
        rows[4].contains("new.bin") && rows[4].contains("3 B"),
        "{rows:?}"
    );
    assert!(rows[5].contains("old.bin"), "{rows:?}");
    // `YYYY-MM-DD HH:MM` first
    assert!(rows[4].contains(" UTC"), "{}", rows[4]);
    let b = rows[4].as_bytes();
    assert!(
        b[4] == b'-' && b[7] == b'-' && b[10] == b' ' && b[13] == b':',
        "{}",
        rows[4]
    );
}

#[test]
fn show_hides_and_a_shows_all() {
    let d = tmp();
    file_at(&d.path().join("four.bin"), 4, SystemTime::now());
    file_at(&d.path().join("five.bin"), 5, SystemTime::now());
    let mut c = cfg(d.path());
    c.show = Box::new(|_, len| len == 4);
    let mut p = FilePicker::open(c);
    let files = |p: &FilePicker| p.rows().into_iter().filter(|r| r.contains(".bin")).count();
    assert_eq!(files(&p), 1);
    assert!(p.rows().iter().any(|r| r.contains("four.bin")));
    ctrl_a(&mut p);
    assert_eq!(files(&p), 2);
    ctrl_a(&mut p);
    assert_eq!(files(&p), 1);
    // a plain `a` is filter text now
    press(&mut p, KeyCode::Char('a'));
    assert!(p.rows().is_empty(), "{:?}", p.rows());
}

#[test]
fn labels_files_and_dirs() {
    let d = tmp();
    fs::create_dir(d.path().join("11111111-22222222-3333ABCD")).unwrap();
    file_at(&d.path().join("x-from-radio.bin"), 4, SystemTime::now());
    let mut c = cfg(d.path());
    c.label_file = Box::new(|p| {
        p.to_string_lossy()
            .ends_with("-from-radio.bin")
            .then(|| "from radio".to_string())
    });
    c.label_dir = Box::new(|p| {
        p.file_name()
            .is_some_and(|n| n.to_string_lossy().ends_with("3333ABCD"))
            .then(|| "...ABCD".to_string())
    });
    let p = FilePicker::open(c);
    let rows = p.rows();
    assert!(rows.iter().any(|r| r.contains("from radio")), "{rows:?}");
    assert!(rows.iter().any(|r| r.contains("...ABCD")), "{rows:?}");
    assert!(
        !rows
            .iter()
            .any(|r| r.contains("11111111-22222222-3333ABCD")),
        "{rows:?}"
    );
}

#[test]
fn enter_folder_parent_and_choose() {
    let d = tmp();
    fs::create_dir(d.path().join("a")).unwrap();
    file_at(&d.path().join("new.bin"), 4, SystemTime::now());
    let mut p = FilePicker::open(cfg(d.path()));
    select(&mut p, "a/");
    assert_eq!(press(&mut p, KeyCode::Enter), FilePick::Pending);
    assert!(p.dir().ends_with("a"));
    assert_eq!(press(&mut p, KeyCode::Left), FilePick::Pending);
    assert_eq!(p.dir(), d.path());
    select(&mut p, "new.bin");
    assert_eq!(
        press(&mut p, KeyCode::Enter),
        FilePick::Chosen(d.path().join("new.bin"))
    );
}

#[test]
fn filter_narrows_and_esc_cancels() {
    let d = tmp();
    file_at(&d.path().join("new.bin"), 4, SystemTime::now());
    file_at(&d.path().join("old.bin"), 4, SystemTime::now());
    fs::create_dir(d.path().join("sub")).unwrap();
    let mut p = FilePicker::open(cfg(d.path()));
    type_text(&mut p, "NE");
    let rows = p.rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].contains("new.bin"));
    press(&mut p, KeyCode::Backspace);
    press(&mut p, KeyCode::Backspace);
    assert!(p.rows().len() > 2);
    assert_eq!(press(&mut p, KeyCode::Esc), FilePick::Cancelled);
}

#[test]
fn path_mode_tilde_and_tab() {
    let _g = HOME.lock().unwrap_or_else(|e| e.into_inner());
    let d = tmp();
    file_at(&d.path().join("codeplug-one.bin"), 4, SystemTime::now());
    let old = std::env::var_os("HOME");
    // SAFETY: serialised by HOME; no other thread reads the environment meanwhile in this test binary.
    unsafe { std::env::set_var("HOME", d.path()) };
    let elsewhere = tmp();
    let mut c = cfg(elsewhere.path());
    c.typed = "~/".into();
    let mut p = FilePicker::open(c);
    type_text(&mut p, "codep");
    press(&mut p, KeyCode::Tab);
    let got = press(&mut p, KeyCode::Enter);
    match old {
        Some(h) => unsafe { std::env::set_var("HOME", h) },
        None => unsafe { std::env::remove_var("HOME") },
    }
    assert_eq!(got, FilePick::Chosen(d.path().join("codeplug-one.bin")));
}

#[test]
fn path_mode_enters_a_folder() {
    let d = tmp();
    fs::create_dir(d.path().join("sub")).unwrap();
    file_at(&d.path().join("sub").join("f.bin"), 4, SystemTime::now());
    let mut c = cfg(d.path());
    c.typed = format!("{}/su", d.path().display());
    let mut p = FilePicker::open(c);
    press(&mut p, KeyCode::Tab);
    assert_eq!(press(&mut p, KeyCode::Enter), FilePick::Pending);
    assert!(p.dir().ends_with("sub"));
    assert!(p.rows().iter().any(|r| r.contains("f.bin")));
}

#[test]
fn missing_start_falls_back() {
    let d = tmp();
    let missing = d.path().join("not-there");
    let mut c = cfg(&missing);
    c.fallback = vec![d.path().join("also-not-there"), d.path().to_path_buf()];
    let p = FilePicker::open(c);
    assert_eq!(p.dir(), d.path());
    let note = p.note().expect("a note");
    assert!(note.contains("not-there"), "{note}");
}

#[cfg(unix)]
#[test]
fn unreadable_folder_keeps_place() {
    use std::os::unix::fs::PermissionsExt;
    let d = tmp();
    let locked = d.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&locked).is_ok() {
        // running as root: nothing is unreadable
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let mut p = FilePicker::open(cfg(d.path()));
    select(&mut p, "locked/");
    press(&mut p, KeyCode::Enter);
    let kept = p.dir() == d.path();
    let note = p.note().map(str::to_string);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(kept);
    assert!(note.unwrap().contains("can't read"));
    assert!(p.rows().iter().any(|r| r == "locked/"));
}

#[test]
fn odd_names_open_by_real_path() {
    let d = tmp();
    let long = format!("{}.bin", "x".repeat(196));
    let mut names: Vec<std::ffi::OsString> = vec!["with space.bin".into(), long.clone().into()];
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_vec(b"bad-\xff-name.bin".to_vec());
        // APFS (macOS) refuses a name that is not UTF-8; Linux filesystems take it.
        if fs::write(d.path().join(&bad), [0u8]).is_ok() {
            names.push(bad);
        }
    }
    for (i, n) in names.iter().enumerate() {
        let path = d.path().join(n);
        file_at(
            &path,
            4,
            SystemTime::now() - Duration::from_secs(i as u64 * 10),
        );
    }
    for n in &names {
        let mut p = FilePicker::open(cfg(d.path()));
        let count = p.rows().iter().filter(|r| r.contains(".bin")).count();
        assert_eq!(count, names.len());
        let want: PathBuf = d.path().join(n);
        let lossy = n.to_string_lossy().into_owned();
        select(&mut p, &lossy);
        assert_eq!(press(&mut p, KeyCode::Enter), FilePick::Chosen(want));
    }
}

#[test]
fn draws_in_tiny_terminal() {
    let d = tmp();
    file_at(&d.path().join("a.bin"), 4, SystemTime::now());
    let p = FilePicker::open(cfg(d.path()));
    for (w, h) in [(20u16, 6u16), (80, 24), (1, 1), (5, 2)] {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| p.draw(f, f.area())).unwrap();
        if (w, h) == (80, 24) {
            let text: String = t
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert!(text.contains("Open a file"));
            assert!(text.contains("a.bin"));
        }
    }
}

#[test]
fn typed_path_semantics() {
    let _g = HOME.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(typed_path("  "), None);
    assert_eq!(typed_path(""), None);
    let home = std::env::home_dir().expect("HOME set");
    assert_eq!(typed_path("~/x"), Some(home.join("x")));
    assert_eq!(typed_path("/a/b "), Some(PathBuf::from("/a/b")));
}

fn screen(t: &Terminal<TestBackend>) -> String {
    let buf = t.backend().buffer();
    let w = buf.area.width as usize;
    buf.content()
        .chunks(w)
        .map(|r| r.iter().map(|c| c.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn tab_completes_a_name_with_a_trailing_space() {
    let d = tmp();
    file_at(&d.path().join("with space.bin"), 4, SystemTime::now());
    let mut c = cfg(d.path());
    c.typed = format!("{}/with ", d.path().display());
    let mut p = FilePicker::open(c);
    press(&mut p, KeyCode::Tab);
    assert_eq!(
        press(&mut p, KeyCode::Enter),
        FilePick::Chosen(d.path().join("with space.bin"))
    );
}

#[test]
fn typed_path_stays_visible_under_a_long_folder() {
    let d = tmp();
    let long = d
        .path()
        .join("a-rather-long-folder-name")
        .join("and-another-quite-long-one");
    fs::create_dir_all(&long).unwrap();
    assert!(long.display().to_string().len() > 60);
    let mut c = cfg(&long);
    c.typed = "~/typed-marker".into();
    let p = FilePicker::open(c);
    let mut t = Terminal::new(TestBackend::new(80, 24)).unwrap();
    t.draw(|f| p.draw(f, f.area())).unwrap();
    assert!(screen(&t).contains("~/typed-marker_"), "{}", screen(&t));
}
