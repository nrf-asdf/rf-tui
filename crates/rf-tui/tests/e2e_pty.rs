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
    // past the DMR IDs tab
    tui.keys(&[Key::BackTab, Key::BackTab]);
    tui.expect("o open");
    reopen_from_radio(tui);
}

/// On the Codeplug tab with nothing unsaved and the port picked: `o`, wait for the read.
fn reopen_from_radio(tui: &mut Tui) {
    // Straight after a write the app identifies the radio again and refuses an open until it is done ("the radio
    // is being identified after the operation"); how long that takes depends on the machine, so try again until
    // the read starts, within the time a radio operation gets.
    let deadline = std::time::Instant::now() + OP;
    loop {
        tui.keys(&[Key::Char('o')]);
        // the read's own messages, not the status line: after a write the status line already shows what the read
        // will
        let started = tui
            .wait_for(
                "reading the codeplug from the radio",
                Duration::from_secs(3),
            )
            .is_ok();
        if started {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the read from the radio never started:\n{}",
            tui.screen()
        );
    }
    let s = tui
        .wait_until("the read's end", OP, |s| {
            let w = words(s);
            w.contains("opened the codeplug read from the radio")
                && !w.contains("reading the codeplug")
        })
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(words(&s).contains("0 errors"), "{s}");
}

/// Which pane has the focus, from what the binary drew: the form's title, or the record list's title hint.
fn pane(screen: &str) -> &'static str {
    let w = words(screen);
    if w.contains("Esc back to the list") {
        "form"
    } else if w.contains("Enter opens") {
        "list"
    } else if w.contains("Enter to pick") {
        "tables"
    } else {
        "?"
    }
}

/// Press `key` and wait until `look` of the screen differs from what it was before the key: one key, one confirmed
/// move. A move that does not happen (the cursor at an end) fails with the screen instead of being retried.
fn step(tui: &mut Tui, key: Key, what: &str, look: impl Fn(&str) -> String) -> String {
    let before = look(&tui.screen());
    tui.keys(&[key]);
    let s = tui
        .wait_until(&format!("{what} to move on {key:?}"), WAIT, |s| {
            look(s) != before
        })
        .unwrap_or_else(|e| panic!("{e}"));
    look(&s)
}

/// From anywhere on the Codeplug tab: Esc back to the left pane, Up to the top, Down to `item`, Enter into its list;
/// every key waits for the screen to show its effect.
fn go_to_table(tui: &mut Tui, item: &str) {
    // an open codeplug's panes drawn (not a question or an earlier frame)
    tui.wait_until("the Codeplug tab's panes", WAIT, |s| pane(s) != "?")
        .unwrap_or_else(|e| panic!("{e}"));
    while pane(&tui.screen()) != "tables" {
        step(tui, Key::Esc, "the pane", |s| pane(s).to_string());
    }
    while !selected_line(&tui.screen()).contains("Channels") {
        step(tui, Key::Up, "the left pane's selection", selected_line);
    }
    while !selected_line(&tui.screen()).contains(item) {
        step(tui, Key::Down, "the left pane's selection", selected_line);
    }
    tui.keys(&[Key::Enter]);
    tui.wait_until(&format!("the {item} list"), WAIT, |s| {
        pane(s) == "list" && words(s).contains(&format!("{item} ("))
    })
    .unwrap_or_else(|e| panic!("{e}"));
}

/// In a record list: Down `downs` times (each confirmed), Enter, wait for the record's form.
fn open_record(tui: &mut Tui, downs: usize) {
    for _ in 0..downs {
        step(tui, Key::Down, "the list's selection", right_focus);
    }
    tui.keys(&[Key::Enter]);
    tui.wait_until("the record's form", WAIT, |s| pane(s) == "form")
        .unwrap_or_else(|e| panic!("{e}"));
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

/// The right pane's focused line (the list's selected row, or the form's focused field).
fn right_focus(screen: &str) -> String {
    screen
        .lines()
        .filter_map(|l| l.split("\u{2502}\u{2502}").nth(1))
        .find(|l| l.starts_with('>'))
        .unwrap_or("")
        .to_string()
}

/// In an open form: Down (each confirmed) until the focused field's label is `field`.
fn go_to_field(tui: &mut Tui, field: &str) {
    tui.wait_until("a form", WAIT, |s| pane(s) == "form")
        .unwrap_or_else(|e| panic!("{e}"));
    while focused_field(&tui.screen(), field).is_none() {
        step(
            tui,
            Key::Down,
            &format!("the form's focus (looking for {field:?})"),
            right_focus,
        );
    }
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
    open_record(&mut tui, 1);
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
    open_record(&mut tui, 0);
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
    open_record(&mut tui, 0);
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
    open_record(&mut tui, 0);
    go_to_field(&mut tui, "Name");
    edit_field(&mut tui, "E2E DRAFT");
    tui.expect("modified");
    tui.expect("E2E DRAFT");
    // the draft is on disk (the debounce saves within a second): both files, since `Draft::save` renames
    // current.bin into place before current.json and a kill between the two would leave no restorable draft
    let until = Instant::now() + WAIT;
    while !(draft(&home).exists() && draft(&home).with_extension("json").exists()) {
        assert!(Instant::now() < until, "no draft at {:?}", draft(&home));
        std::thread::sleep(Duration::from_millis(50));
    }
    tui.kill();

    let mut tui = Tui::start(&home);
    tui.expect("Restore the draft from");
    tui.keys(&[Key::Char('y')]);
    tui.wait_until("the restored codeplug", WAIT, |s| {
        !s.contains("Restore the draft from")
    })
    .unwrap_or_else(|e| panic!("{e}"));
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
    open_record(&mut tui, 0);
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

/// Spec G1's success: start, go to the Codeplug tab, `o`, and the radio's codeplug opens, without visiting the Radio
/// tab or typing anything. `f` then opens the file picker over it; Esc closes it.
#[test]
fn e2e_o_opens_the_radio_without_the_radio_tab() {
    let home = scratch_home("o-finds");
    let mut tui = Tui::start(&home);
    tui.expect(SIM_PORT);
    // past the DMR IDs tab
    tui.keys(&[Key::BackTab, Key::BackTab]);
    tui.expect("f open a file");
    tui.keys(&[Key::Char('o')]);
    let s = tui
        .wait_until("the read's end", OP, |s| {
            words(s).contains("opened the codeplug read from the radio")
        })
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(words(&s).contains(&format!("port {SIM_PORT}")), "{s}");
    tui.keys(&[Key::Char('f')]);
    tui.expect("Open a codeplug");
    tui.expect("from radio");
    tui.keys(&[Key::Esc]);
    tui.expect("nothing opened");
}
