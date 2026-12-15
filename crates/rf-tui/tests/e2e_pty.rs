//! End-to-end: the real `rf-tui --sim` binary in a pseudo-terminal (stage 8a2 Task 5). Every step is a key
//! press sent as the terminal would send it, every check a wait on the screen the binary drew. Each test starts from a
//! fresh HOME under the cargo target dir; the simulated radio (the conformance corpus, fake keys) lives in the
//! process, so a write and the read after it happen in one run. No serial port, no radio, no network.
//!
//! The in-process tests (`tui_editor.rs`) check the state behind each step; these check that the steps are reachable
//! by keys in the binary a user runs.
#![cfg(unix)]

#[path = "common/bin.rs"]
mod bin;
#[path = "support/pty.rs"]
mod pty;

use std::path::Path;
use std::time::{Duration, Instant};

use pty::{Key, Tui, WAIT, data_dir, scratch_home, words};

/// A read or write of the simulated radio: longer than a screen change.
const OP: Duration = Duration::from_secs(60);
const SIM_PORT: &str = "sim:dm32-144fc773";

/// Pick the sim port, go to the Codeplug tab, open from the radio, wait for the read.
fn open_from_radio(tui: &mut Tui) {
    tui.expect(SIM_PORT);
    tui.keys(&[Key::Enter]);
    tui.expect("read & write");
    tui.keys(&[Key::BackTab]);
    tui.expect("o open");
    reopen_from_radio(tui);
}

/// On the Codeplug tab with nothing unsaved: `o`, `radio`, Enter, wait for the read.
fn reopen_from_radio(tui: &mut Tui) {
    tui.keys(&[Key::Char('o')]);
    tui.expect("Open:");
    tui.keys(&[Key::Ctrl('u')]);
    tui.text("radio");
    tui.keys(&[Key::Enter]);
    // the read's own messages, not the status line: after a write the status line already shows what the read will
    tui.expect("reading the codeplug from the radio");
    let s = tui
        .wait_until("the read's end", OP, |s| {
            let w = words(s);
            w.contains("opened the codeplug read from the radio")
                && !w.contains("reading the codeplug")
        })
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(words(&s).contains("0 errors"), "{s}");
}

/// From anywhere on the Codeplug tab: Esc back to the left pane, Up to the top, Down to `item`, Enter into its list.
fn go_to_table(tui: &mut Tui, item: &str) {
    tui.keys(&[Key::Esc, Key::Esc, Key::Esc]);
    for _ in 0..7 {
        tui.keys(&[Key::Up]);
    }
    let mut n = 0;
    while !selected_line(&tui.screen()).contains(item) {
        assert!(n < 7, "no {item:?} in the left pane:\n{}", tui.screen());
        tui.keys(&[Key::Down]);
        std::thread::sleep(Duration::from_millis(30));
        n += 1;
    }
    tui.keys(&[Key::Enter]);
}

/// The left pane's selected entry (the `>` line, left of the panes' shared border).
fn selected_line(screen: &str) -> String {
    screen
        .lines()
        .filter_map(|l| l.split("\u{2502}\u{2502}").next())
        .find(|l| l.trim_start_matches('\u{2502}').starts_with("> "))
        .unwrap_or("")
        .to_string()
}

/// In an open form: Down until the focused field's line names `field`.
fn go_to_field(tui: &mut Tui, field: &str) {
    for _ in 0..80 {
        if focused_field(&tui.screen(), field).is_some() {
            return;
        }
        tui.keys(&[Key::Down]);
        std::thread::sleep(Duration::from_millis(30));
    }
    panic!("no field {field:?}:\n{}", tui.screen());
}

/// Enter on the focused field, clear it, type `text`, Enter.
fn edit_field(tui: &mut Tui, text: &str) {
    tui.keys(&[Key::Enter]);
    // the field's input box
    tui.expect("(Enter accept, Esc cancel)");
    tui.keys(&[Key::Ctrl('u')]);
    tui.text(text);
    tui.keys(&[Key::Enter]);
}

/// `w`, Enter (Run), type the `write N` the gate asks for, wait for the written message.
fn write_to_radio(tui: &mut Tui) {
    tui.keys(&[Key::Char('w')]);
    tui.expect("Enter runs codeplug write");
    tui.keys(&[Key::Enter]);
    let s = tui
        .wait_for("Type `write ", OP)
        .unwrap_or_else(|e| panic!("{e}"));
    let w = words(&s);
    let n: String = w
        .split("Type `write ")
        .nth(1)
        .unwrap()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    assert!(!n.is_empty(), "no number in the question:\n{s}");
    tui.text(&format!("write {n}"));
    tui.keys(&[Key::Enter]);
    tui.wait_for("written:", OP)
        .unwrap_or_else(|e| panic!("{e}"));
}

/// Back to the Codeplug tab from the Flasher tab (where a write leaves the user).
fn to_codeplug_tab(tui: &mut Tui) {
    tui.keys(&[Key::Tab]);
    tui.expect("o open");
}

fn draft(home: &Path) -> std::path::PathBuf {
    data_dir(home)
        .join("sim")
        .join("drafts")
        .join("current.bin")
}

/// The list row naming `name` (the first line holding it).
fn row(screen: &str, name: &str) -> String {
    screen
        .lines()
        .find(|l| l.contains(name))
        .unwrap_or_else(|| panic!("no row {name:?}:\n{screen}"))
        .to_string()
}

const NEW_FREQ: &str = "145.6125";

#[test]
fn e2e_edit_channel_and_write_to_sim_radio() {
    let home = scratch_home("edit-channel");
    let mut tui = Tui::start(&home);
    open_from_radio(&mut tui);
    go_to_table(&mut tui, "Channels");
    let s = tui.expect("CTCSS Rpt");
    assert!(!row(&s, "CTCSS Rpt").contains(NEW_FREQ), "{s}");
    // channel 2, its RX frequency
    tui.keys(&[Key::Down, Key::Enter]);
    tui.expect("channel 2 \"CTCSS Rpt\"");
    go_to_field(&mut tui, "RX Frequency (MHz)");
    edit_field(&mut tui, NEW_FREQ);
    tui.wait_until("the new frequency in the form", WAIT, |s| {
        focused_field(s, "RX Frequency (MHz)").is_some_and(|l| l.contains(NEW_FREQ))
    })
    .unwrap_or_else(|e| panic!("{e}"));
    tui.expect("modified");
    write_to_radio(&mut tui);
    to_codeplug_tab(&mut tui);
    reopen_from_radio(&mut tui);
    tui.expect("unchanged");
    go_to_table(&mut tui, "Channels");
    tui.wait_until("the radio's new frequency in the channel list", WAIT, |s| {
        s.lines()
            .any(|l| l.contains("CTCSS Rpt") && l.contains(NEW_FREQ))
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(!tui.quit(), "nothing unsaved after the reopen");
}

/// A channel the corpus's zone 1 does not hold, and a filter that finds only it.
const ADDED: &str = "11 Pos Skip";
const FILTER: &str = "Pos";

#[test]
fn e2e_zone_picker_add_and_write() {
    let home = scratch_home("zone-picker");
    let mut tui = Tui::start(&home);
    open_from_radio(&mut tui);
    go_to_table(&mut tui, "Zones");
    tui.keys(&[Key::Enter]);
    go_to_field(&mut tui, "Channels");
    let s = tui.screen();
    assert!(!field_line(&s, "Channels").contains("Pos Skip"), "{s}");
    tui.keys(&[Key::Enter]);
    tui.expect("Available");
    tui.expect("In the zone 6/80");
    tui.keys(&[Key::Char('/')]);
    tui.text(FILTER);
    tui.expect(&format!("filter: {FILTER}"));
    tui.expect(&format!("> {ADDED}"));
    tui.keys(&[Key::Enter, Key::Space]);
    tui.expect("In the zone 7/80");
    tui.keys(&[Key::Enter]);
    tui.wait_until("the member in the form", WAIT, |s| {
        !s.contains("Available")
            && focused_field(s, "Channels").is_some_and(|l| l.contains("|Pos Skip"))
    })
    .unwrap_or_else(|e| panic!("{e}"));
    tui.expect("modified");
    write_to_radio(&mut tui);
    to_codeplug_tab(&mut tui);
    reopen_from_radio(&mut tui);
    tui.expect("unchanged");
    go_to_table(&mut tui, "Zones");
    tui.keys(&[Key::Enter]);
    tui.expect("zone 1 \"Local FM\"");
    go_to_field(&mut tui, "Channels");
    let s = tui.screen();
    assert!(
        field_line(&s, "Channels")
            .trim_end()
            .trim_end_matches('\u{2502}')
            .trim_end()
            .ends_with("|Pos Skip"),
        "the radio holds the member:\n{s}"
    );
    assert!(!tui.quit());
}

#[test]
fn e2e_draft_survives_a_kill() {
    let home = scratch_home("draft-kill");
    let mut tui = Tui::start(&home);
    open_from_radio(&mut tui);
    go_to_table(&mut tui, "Channels");
    tui.keys(&[Key::Enter]);
    go_to_field(&mut tui, "Name");
    edit_field(&mut tui, "E2E DRAFT");
    tui.expect("modified");
    tui.expect("E2E DRAFT");
    // the draft is on disk (the debounce saves within a second)
    let until = Instant::now() + WAIT;
    while !draft(&home).exists() {
        assert!(Instant::now() < until, "no draft at {:?}", draft(&home));
        std::thread::sleep(Duration::from_millis(50));
    }
    tui.kill();

    let mut tui = Tui::start(&home);
    tui.expect("Restore the draft from");
    tui.keys(&[Key::Char('y')]);
    go_to_table(&mut tui, "Channels");
    tui.expect("E2E DRAFT");
    tui.expect("modified");
    assert!(tui.quit(), "the restored draft is unsaved: quit asks");
}

#[test]
fn e2e_picker_esc_changes_nothing() {
    let home = scratch_home("picker-esc");
    let mut tui = Tui::start(&home);
    open_from_radio(&mut tui);
    go_to_table(&mut tui, "Zones");
    tui.keys(&[Key::Enter]);
    go_to_field(&mut tui, "Channels");
    let before = field_line(&tui.screen(), "Channels");
    tui.keys(&[Key::Enter]);
    tui.expect("Available");
    tui.expect("In the zone 6/80");
    tui.keys(&[Key::Space]);
    tui.expect("In the zone 7/80");
    tui.keys(&[Key::Esc]);
    tui.expect("members unchanged");
    let after = tui.screen();
    assert_eq!(field_line(&after, "Channels"), before, "{after}");
    assert!(
        after.contains("unchanged ·") && !after.contains("modified"),
        "{after}"
    );
    assert!(!tui.quit(), "nothing changed: no quit question");
}

/// The form's focused line (`>`, the right-aligned label, `:`), if its label is `field`.
fn focused_field(screen: &str, field: &str) -> Option<String> {
    screen.lines().find_map(|l| {
        let form = l.split("\u{2502}\u{2502}").nth(1)?;
        let rest = form.strip_prefix('>')?.trim_start();
        rest.starts_with(&format!("{field}:"))
            .then(|| form.to_string())
    })
}

/// The focused field's line for `field`.
fn field_line(screen: &str, field: &str) -> String {
    focused_field(screen, field).unwrap_or_else(|| panic!("no focused {field:?}:\n{screen}"))
}
