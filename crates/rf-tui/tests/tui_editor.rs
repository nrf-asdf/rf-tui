//! The Codeplug tab (stage 8a1 Tasks 5 and 6): the six tables and Problems, record forms, the editing keys, undo/redo
//! and the draft, driven by `editor_ui::key` (and `app::on_key`, the real key path) on an `Editor` opened from a
//! conformance corpus image, rendered on a `TestBackend`; open, save and write against the TUI's `dm32-sim` radio
//! (Task 6). Nothing touches a real port or the network. The corpus keys are FAKE; nothing compares key bytes with
//! `assert_eq!` (it would print them).

use dm32_codeplug::Family;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dm32_codeplug::csv::{self, CsvTable, columns, rows};
use dm32_codeplug::image::Image;
use dm32_codeplug::keyring::{KEY_BASE, is_secret_key, without_secrets};
use dm32_codeplug::kv::{KV_ADDR, KV_SIZE, dedupe, encode_area, parse_area};
use dm32_codeplug::model::Member;
use dm32_codeplug::records::channel_offset;
use dm32_codeplug::validate::{Level, ProblemTable};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rf_tui::app::{
    Action, App, FIELD_DROPPED, Job, Modal, OP_RUNNING, PickTarget, Step, Tab, on_key, update,
};
use rf_tui::codeplug_cmd::DRAFT_MAGIC;
use rf_tui::compat::Access;
use rf_tui::flash_cmd::{FlashCmd, WriteArgs};
use rf_tui::gates::EXIT_NOT_CONFIRMED;
use rf_tui::releases::{Release, ReleaseSource};
use rf_tui::sim;
use rf_tui::tui::editor::{Draft, Editor, EditorSource};
use rf_tui::tui::editor_ui::{self, DIRTY, Item, LATER_STAGE, OpenFrom, Pane, Question, Typing};
use rf_tui::tui::file_picker::FilePicker;
use rf_tui::ui;

/// The main corpus: zones, contacts referenced by channels and RX lists.
const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
/// The modes corpus: carries (fake) secrets, for the draft check.
const MODES_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

struct NoNet;

impl ReleaseSource for NoNet {
    fn family(&self) -> dm32_proto::version::RadioFamily {
        dm32_proto::version::RadioFamily::Fork
    }
    fn list(&self) -> Result<Vec<Release>, String> {
        Err("no network in tests".into())
    }
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        Err(format!("no network in tests: {url}"))
    }
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dm32-editor-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A sim app on the Codeplug tab with an editor on `image` and a scratch data dir.
fn app_on(name: &str, image: Image) -> (App, PathBuf) {
    let dir = scratch(name);
    let mut app = App::new(true, Box::new(NoNet));
    app.data_dir = Some(dir.clone());
    app.tab = Tab::Codeplug;
    app.editor = Some(Editor::open(
        image,
        EditorSource::File("corpus.bin".into()),
        Family::Fork,
    ));
    (app, dir)
}

fn app(name: &str) -> (App, PathBuf) {
    app_on(name, Image::from_bytes(CORPUS))
}

fn ed(app: &App) -> &Editor {
    app.editor.as_ref().expect("an editor")
}

fn key(app: &mut App, code: KeyCode) {
    editor_ui::key(app, KeyEvent::new(code, KeyModifiers::NONE));
}

fn ch(app: &mut App, c: char) {
    key(app, KeyCode::Char(c));
}

fn ctrl(app: &mut App, c: char) {
    editor_ui::key(app, KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
}

fn type_text(app: &mut App, s: &str) {
    for c in s.chars() {
        ch(app, c);
    }
}

/// The screen's words in reading order, box borders dropped and line breaks as single spaces: a phrase the layout
/// wraps (e.g. after a long temp path) still matches.
fn words(app: &App, w: u16, h: u16) -> String {
    screen(app, w, h)
        .join(" ")
        .chars()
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

fn screen(app: &App, w: u16, h: u16) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| ui::render(app, f)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

fn col(t: CsvTable, header: &str) -> usize {
    columns(t, Family::Fork)
        .iter()
        .position(|h| *h == header)
        .unwrap_or_else(|| panic!("no column {header}"))
}

fn cell(app: &App, t: CsvTable, row: usize, header: &str) -> String {
    csv::cell(ed(app).cp(), t, row, col(t, header))
}

/// Select `item` in the left pane (from the top) and move into it.
fn open_item(app: &mut App, item: Item) {
    for _ in 0..editor_ui::ITEMS.len() {
        key(app, KeyCode::Esc);
    }
    for _ in 0..editor_ui::ITEMS.len() {
        key(app, KeyCode::Up);
    }
    while editor_ui::ITEMS[app.codeplug.item] != item {
        key(app, KeyCode::Down);
    }
    key(app, KeyCode::Enter);
    assert_eq!(app.codeplug.pane, Pane::List);
}

/// Open record `row` of `t`'s form.
fn open_record(app: &mut App, t: CsvTable, row: usize) {
    open_item(app, Item::Table(t));
    for _ in 0..row {
        key(app, KeyCode::Down);
    }
    key(app, KeyCode::Enter);
    assert_eq!(app.codeplug.pane, Pane::Form);
    assert_eq!(app.codeplug.row(), row);
}

/// Move the open form onto column `header`.
fn go_to_field(app: &mut App, t: CsvTable, header: &str) {
    let want = col(t, header);
    while app.codeplug.field > want {
        key(app, KeyCode::Up);
    }
    while app.codeplug.field < want {
        key(app, KeyCode::Down);
    }
    assert_eq!(app.codeplug.field, want);
}

/// Enter on the focused field, clear the pre-filled text, type `text`, Enter.
fn edit_field(app: &mut App, text: &str) {
    key(app, KeyCode::Enter);
    assert!(app.codeplug.editing(), "Enter opens the field for editing");
    for _ in 0..app.input.text.chars().count() {
        key(app, KeyCode::Backspace);
    }
    type_text(app, text);
    key(app, KeyCode::Enter);
}

fn row_of_number(app: &App, t: CsvTable, number: &str) -> usize {
    (0..rows(ed(app).cp(), t))
        .find(|&r| cell(app, t, r, "Number") == number)
        .unwrap_or_else(|| panic!("no {t:?} {number}"))
}

/// The corpus with channel 1's name blanked: an error-level problem in an editable table.
fn corpus_no_name() -> Image {
    let mut b = CORPUS.to_vec();
    let off = channel_offset(1).2;
    b[off..off + 16].fill(0);
    Image::from_bytes(&b)
}

/// The corpus with two keyring keys of the same algorithm and ID: an error in the radio's own settings (General).
fn corpus_duplicate_key() -> Image {
    let mut b = CORPUS.to_vec();
    let stored: [u8; KV_SIZE] = b[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap();
    let mut area = parse_area(&stored);
    // system byte 0xFF (the radio's own ring), P25 (0x84), id 7, flags 0, 32 fake key bytes
    let mut rec = vec![0xFF, 0x84, 7, 0, 0];
    rec.extend([0x11; 32]);
    area.entries.push((KEY_BASE + 0x3F0, rec.clone()));
    area.entries.push((KEY_BASE + 0x3F1, rec));
    let sector = encode_area(&area, &stored).unwrap();
    b[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&sector);
    Image::from_bytes(&b)
}

#[test]
fn tab_order() {
    assert_eq!(
        Tab::ALL,
        [
            Tab::Flasher,
            Tab::Codeplug,
            Tab::DmrIds,
            Tab::Radio,
            Tab::Settings,
            Tab::About
        ]
    );
    let (mut app, _) = app("tab-order");
    let bar = &screen(&app, 80, 24)[0];
    let at = |s: &str| bar.find(s).unwrap_or_else(|| panic!("{s} not in {bar}"));
    assert!(at("Flasher") < at("Codeplug"));
    assert!(at("Codeplug") < at("DMR IDs"));
    assert!(at("DMR IDs") < at("Radio"));
    assert!(at("Radio") < at("Settings"));
    assert!(at("Settings") < at("About"));
    // Tab and Shift-Tab work from the Codeplug tab
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.tab, Tab::DmrIds);
    app.tab = Tab::Codeplug;
    key(&mut app, KeyCode::BackTab);
    assert_eq!(app.tab, Tab::Flasher);
}

#[test]
fn tables_with_counts() {
    let (app, _) = app("counts");
    let cp = ed(&app).cp();
    let want = [
        ("Channels", rows(cp, CsvTable::Channels)),
        ("Zones", rows(cp, CsvTable::Zones)),
        ("Contacts", rows(cp, CsvTable::Contacts)),
        ("RX Group Lists", rows(cp, CsvTable::RxLists)),
        ("DTMF Contacts", rows(cp, CsvTable::DtmfContacts)),
        ("APRS", rows(cp, CsvTable::Aprs)),
        ("Problems", ed(&app).problems().len()),
    ];
    assert_eq!(want[0].1, 28, "the corpus's channels");
    assert_eq!(want[1].1, 3, "the corpus's zones");
    for (w, h) in [(80, 24), (120, 40)] {
        let lines = screen(&app, w, h);
        for (label, n) in want {
            let row = lines
                .iter()
                .map(|l| {
                    let left: String = l.chars().take(editor_ui::LEFT_WIDTH as usize).collect();
                    left.trim_matches(|c| c == '│' || c == ' ')
                        .trim_start_matches("> ")
                        .to_string()
                })
                .find(|l| l.starts_with(label))
                .unwrap_or_else(|| {
                    panic!(
                        "{label} not in the left pane at {w}x{h}:\n{}",
                        lines.join("\n")
                    )
                });
            assert!(
                row.ends_with(&format!(" {n}")),
                "{label} shows {n} at {w}x{h}: {row:?}"
            );
        }
    }
}

#[test]
fn edit_channel_frequency() {
    let (mut app, _) = app("freq");
    let t = CsvTable::Channels;
    assert!(!screen(&app, 80, 24).join("\n").contains(DIRTY));
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "RX Frequency (MHz)");
    edit_field(&mut app, "145.5");
    assert!(!app.codeplug.editing());
    assert_eq!(app.codeplug.message, None);
    assert_eq!(cell(&app, t, 0, "RX Frequency (MHz)"), "145.500");
    assert!(ed(&app).dirty());
    let all = screen(&app, 80, 24).join("\n");
    assert!(all.contains(DIRTY), "the status line shows dirty:\n{all}");
    assert!(
        all.contains("145.500"),
        "the form shows the new value:\n{all}"
    );
}

#[test]
fn refused_value_shows_message() {
    let (mut app, _) = app("refused");
    let t = CsvTable::Channels;
    let before = cell(&app, t, 0, "RX Frequency (MHz)");
    let want = {
        let mut cp = ed(&app).cp().clone();
        csv::set_cell(&mut cp, t, 0, col(t, "RX Frequency (MHz)"), "abc")
            .unwrap_err()
            .text
    };
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "RX Frequency (MHz)");
    edit_field(&mut app, "abc");
    assert_eq!(app.codeplug.message.as_deref(), Some(want.as_str()));
    assert_eq!(cell(&app, t, 0, "RX Frequency (MHz)"), before);
    assert!(!ed(&app).dirty());
    // the line stays open with the text, to be fixed or dropped
    assert!(app.codeplug.editing());
    assert_eq!(app.input.text, "abc");
    let all = screen(&app, 120, 40).join("\n");
    let head: String = want.chars().take(30).collect();
    assert!(all.contains(&head), "the message is shown:\n{all}");
    key(&mut app, KeyCode::Esc);
    assert!(!app.codeplug.editing());
    assert!(!app.input.open);
    assert_eq!(cell(&app, t, 0, "RX Frequency (MHz)"), before);
}

#[test]
fn zone_member_added() {
    let (mut app, _) = app("zone");
    let t = CsvTable::Zones;
    let members = |app: &App| cell(app, t, 0, "Channels").split('|').count();
    let before = members(&app);
    assert!(!cell(&app, t, 0, "Channels").contains("DMR TS1"));
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "Channels");
    // Enter opens the member picker there (stage 8a2); `e` is the text edit
    ch(&mut app, 'e');
    assert!(app.codeplug.editing());
    assert_eq!(app.input.text, cell(&app, t, 0, "Channels"), "pre-filled");
    type_text(&mut app, "|DMR TS1");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.codeplug.message, None);
    assert_eq!(members(&app), before + 1);
    assert!(cell(&app, t, 0, "Channels").ends_with("|DMR TS1"));
    // the list shows the new member count
    key(&mut app, KeyCode::Esc);
    let all = screen(&app, 120, 40).join("\n");
    let line = all
        .lines()
        .find(|l| l.contains("Local FM"))
        .expect("the zone in the list");
    assert!(line.contains(&format!(" {} ", before + 1)), "{line}");
}

#[test]
fn delete_asks_with_references() {
    let (mut app, _) = app("delete");
    let t = CsvTable::Contacts;
    let n = rows(ed(&app).cp(), t);
    assert_eq!(cell(&app, t, 0, "Name"), "TG91 World");
    let ch7 = row_of_number(&app, CsvTable::Channels, "7");
    assert_eq!(
        cell(&app, CsvTable::Channels, ch7, "TX Contact"),
        "TG91 World"
    );

    open_item(&mut app, Item::Table(t));
    ch(&mut app, 'x');
    assert!(app.codeplug.question.is_some());
    let all = screen(&app, 120, 40).join("\n");
    assert!(all.contains("channel 7 TX Contact"), "{all}");
    assert!(all.contains("RX list World member"), "{all}");
    ch(&mut app, 'n');
    assert!(app.codeplug.question.is_none());
    assert_eq!(rows(ed(&app).cp(), t), n);
    assert!(!ed(&app).dirty());

    // Del asks the same; y removes it and clears the reference
    key(&mut app, KeyCode::Delete);
    assert!(app.codeplug.question.is_some());
    ch(&mut app, 'y');
    assert!(app.codeplug.question.is_none());
    assert_eq!(rows(ed(&app).cp(), t), n - 1);
    assert_ne!(cell(&app, t, 0, "Name"), "TG91 World");
    assert_eq!(cell(&app, CsvTable::Channels, ch7, "TX Contact"), "");
}

#[test]
fn add_duplicate_renumber() {
    let (mut app, _) = app("add-dup");
    let t = CsvTable::Contacts;
    let n = rows(ed(&app).cp(), t);
    open_item(&mut app, Item::Table(t));
    ch(&mut app, 'a');
    assert_eq!(rows(ed(&app).cp(), t), n + 1);
    assert_eq!(app.codeplug.pane, Pane::Form, "the new record's form opens");
    assert_eq!(app.codeplug.row(), n);
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Up);
    ch(&mut app, 'd');
    assert_eq!(rows(ed(&app).cp(), t), n + 2);
    // R asks; y renumbers 1..n
    ch(&mut app, 'R');
    assert!(app.codeplug.question.is_some());
    ch(&mut app, 'y');
    let numbers: Vec<String> = (0..n + 2).map(|r| cell(&app, t, r, "Number")).collect();
    let want: Vec<String> = (1..=n + 2).map(|i| i.to_string()).collect();
    assert_eq!(numbers, want);
}

#[test]
fn undo_redo_keys() {
    let (mut app, _) = app("undo");
    let t = CsvTable::Channels;
    let before = cell(&app, t, 0, "Name");
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "Name");
    edit_field(&mut app, "Edited");
    assert_eq!(cell(&app, t, 0, "Name"), "Edited");
    ch(&mut app, 'u');
    assert_eq!(cell(&app, t, 0, "Name"), before);
    assert!(!ed(&app).dirty());
    ctrl(&mut app, 'r');
    assert_eq!(cell(&app, t, 0, "Name"), "Edited");
    assert!(ed(&app).dirty());
    // nothing more to redo: said, nothing changes
    ctrl(&mut app, 'r');
    assert!(app.codeplug.message.is_some());
    assert_eq!(cell(&app, t, 0, "Name"), "Edited");
}

#[test]
fn problems_jump() {
    let (mut app, _) = app_on("jump", corpus_no_name());
    let (i, p) = ed(&app)
        .problems()
        .iter()
        .enumerate()
        .find(|(_, p)| p.level == Level::Error && p.table == ProblemTable::Channels)
        .map(|(i, p)| (i, p.clone()))
        .expect("the blank name is an error");
    assert_eq!(p.index, Some(0));
    ch(&mut app, 'p');
    assert_eq!(editor_ui::ITEMS[app.codeplug.item], Item::Problems);
    assert_eq!(app.codeplug.pane, Pane::List);
    let all = screen(&app, 120, 40).join("\n");
    assert!(all.contains(&p.message()), "the problem is listed:\n{all}");
    for _ in 0..i {
        key(&mut app, KeyCode::Down);
    }
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        editor_ui::ITEMS[app.codeplug.item],
        Item::Table(CsvTable::Channels)
    );
    assert_eq!(app.codeplug.pane, Pane::Form);
    assert_eq!(app.codeplug.row(), 0);
    assert_eq!(app.codeplug.field, col(CsvTable::Channels, "Name"));
}

#[test]
fn other_table_problem_says_later() {
    let (mut app, _) = app_on("later", corpus_duplicate_key());
    let i = ed(&app)
        .problems()
        .iter()
        .position(|p| p.level == Level::Error && p.table == ProblemTable::General)
        .expect("the duplicate key is a General error");
    let msg = ed(&app).problems()[i].message();
    ch(&mut app, 'p');
    for _ in 0..i {
        key(&mut app, KeyCode::Down);
    }
    key(&mut app, KeyCode::Enter);
    assert_eq!(editor_ui::ITEMS[app.codeplug.item], Item::Problems);
    assert_eq!(app.codeplug.pane, Pane::List, "no jump");
    let m = app.codeplug.message.clone().expect("a message");
    assert!(m.contains(&msg), "{m}");
    assert!(m.contains(LATER_STAGE), "{m}");
}

#[test]
fn form_fits_80x24() {
    let (mut app, _) = app("fits");
    let t = CsvTable::Channels;
    open_record(&mut app, t, 0);
    let last = columns(t, Family::Fork).last().unwrap();
    go_to_field(&mut app, t, last);
    let lines = screen(&app, 80, 24);
    let all = lines.join("\n");
    assert!(
        lines.iter().any(|l| l.contains(&format!("{last}:"))),
        "the focused field is shown:\n{all}"
    );
    assert!(all.contains("Enter edit"), "the help line is shown:\n{all}");
    assert!(
        all.contains("Ctrl-R redo"),
        "the help line is shown:\n{all}"
    );
    // a locked field says so, with its reason when focused (a trunked channel's frequencies are its system's)
    let (mut app, _) = app_on("locked", Image::from_bytes(MODES_CORPUS));
    let row = (0..rows(ed(&app).cp(), t))
        .find(|&r| csv::is_locked(ed(&app).cp(), t, r, col(t, "RX Frequency (MHz)")).is_some())
        .expect("a trunked channel in the modes corpus");
    let why = csv::is_locked(ed(&app).cp(), t, row, col(t, "RX Frequency (MHz)")).unwrap();
    open_record(&mut app, t, row);
    go_to_field(&mut app, t, "RX Frequency (MHz)");
    let all = screen(&app, 80, 24).join("\n");
    assert!(all.contains("(locked)"), "{all}");
    // wide enough that the reason is one line
    let all = screen(&app, 120, 40).join("\n");
    assert!(all.contains(&format!("locked: {why}")), "{all}");
    key(&mut app, KeyCode::Enter);
    assert!(!app.codeplug.editing(), "a locked field does not open");
    assert_eq!(app.codeplug.message.as_deref(), Some(why.as_str()));
}

fn secret_entries(img: &Image) -> usize {
    let area = parse_area(img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap());
    dedupe(&area.entries)
        .into_iter()
        .filter(|(k, _)| is_secret_key(*k))
        .count()
}

fn wait_for(p: &Path, app: &mut App) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        app.drain_events();
        if p.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn edit_saves_draft() {
    let src = Image::from_bytes(MODES_CORPUS);
    assert!(secret_entries(&src) > 0, "the modes corpus carries secrets");
    let (mut app, dir) = app_on("draft", src);
    let bin = dir.join("sim").join("drafts").join("current.bin");
    let t = CsvTable::Channels;
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "Name");
    edit_field(&mut app, "Drafted");
    assert!(
        wait_for(&bin, &mut app),
        "the draft is saved within the debounce"
    );
    let draft = draft_image(&bin);
    assert_eq!(secret_entries(&draft), 0, "no key bytes in the draft");
    assert!(
        without_secrets(&draft, Family::Fork).bytes() == draft.bytes(),
        "the draft is already stripped"
    );
    assert_eq!(
        csv::cell(
            &dm32_codeplug::model::decode(&draft, Family::Fork),
            t,
            0,
            col(t, "Name")
        ),
        "Drafted"
    );
    // a second edit within the second is saved by the tick after it
    std::fs::remove_file(&bin).unwrap();
    edit_field(&mut app, "Again");
    assert!(wait_for(&bin, &mut app), "the debounced save happens");
    let draft = draft_image(&bin);
    assert_eq!(
        csv::cell(
            &dm32_codeplug::model::decode(&draft, Family::Fork),
            t,
            0,
            col(t, "Name")
        ),
        "Again"
    );
    assert!(app.codeplug.draft_error.is_none());
}

#[test]
fn draft_error_shown() {
    let (mut app, dir) = app("draft-error");
    // the data dir is a file: the drafts dir cannot be made
    let file = dir.join("not-a-dir");
    std::fs::write(&file, b"x").unwrap();
    app.data_dir = Some(file);
    let t = CsvTable::Channels;
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "Name");
    edit_field(&mut app, "Kept");
    assert_eq!(cell(&app, t, 0, "Name"), "Kept", "the model keeps the edit");
    let e = app.codeplug.draft_error.clone().expect("the save failed");
    assert!(e.starts_with("draft not saved"), "{e}");
    let all = screen(&app, 120, 40).join("\n");
    assert!(all.contains("draft not saved"), "{all}");
}

#[test]
fn no_edit_while_an_operation_asks() {
    let (mut app, _) = app("op-asks");
    let t = CsvTable::Channels;
    open_record(&mut app, t, 0);
    // an operation's question holds the input line
    app.input.open = true;
    ch(&mut app, 'u');
    ch(&mut app, 'a');
    assert_eq!(
        app.input.text, "ua",
        "editing keys are text for the question"
    );
    assert_eq!(rows(ed(&app).cp(), t), 28);
    key(&mut app, KeyCode::Enter);
    assert!(
        !app.codeplug.editing(),
        "Enter answers; the editor does not take the line"
    );
    assert!(!app.input.open);
}

#[test]
fn no_codeplug_open() {
    let (mut app, _) = app("none");
    app.editor = None;
    let all = screen(&app, 80, 24).join("\n");
    assert!(all.contains("No codeplug is open"), "{all}");
    ch(&mut app, 'a');
    key(&mut app, KeyCode::Enter);
    assert!(app.editor.is_none());
}

// --- the real key path (`app::on_key`, which main.rs calls) ---

fn real(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    assert_eq!(on_key(app, KeyEvent::new(code, mods), false), None);
}

fn real_ch(app: &mut App, c: char) {
    real(app, KeyCode::Char(c), KeyModifiers::NONE);
}

#[test]
fn on_key_routes_codeplug_keys() {
    let (mut app, _) = app("on-key");
    let t = CsvTable::Channels;
    let n = rows(ed(&app).cp(), t);
    real_ch(&mut app, 'a');
    assert_eq!(
        rows(ed(&app).cp(), t),
        n + 1,
        "a adds through the app's key path"
    );
    assert_eq!(app.codeplug.pane, Pane::Form);
    real_ch(&mut app, 'u');
    assert_eq!(
        rows(ed(&app).cp(), t),
        n,
        "u undoes through the app's key path"
    );
    real(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    assert_eq!(rows(ed(&app).cp(), t), n + 1, "Ctrl-R redoes");
    real(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    assert!(app.codeplug.question.is_some(), "Del asks");
    real_ch(&mut app, 'n');

    // an operation's question owns the input line: the keys are its answer's text
    app.input.open = true;
    real_ch(&mut app, 'u');
    real_ch(&mut app, 'a');
    assert_eq!(app.input.text, "ua");
    assert_eq!(rows(ed(&app).cp(), t), n + 1, "no editing key acted");
    assert!(!app.codeplug.editing());

    // while a port is being identified only quit counts, on this tab too
    app.input.open = false;
    app.input.text.clear();
    assert_eq!(
        on_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            true
        ),
        None
    );
    assert_eq!(rows(ed(&app).cp(), t), n + 1);
    on_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
        true,
    );
    assert!(app.quit);
}

/// The draft file's image (after its marker).
fn draft_image(bin: &Path) -> Image {
    let b = std::fs::read(bin).unwrap();
    Image::from_bytes(b.strip_prefix(DRAFT_MAGIC).expect("the draft's marker"))
}

fn drafted_name(bin: &Path) -> String {
    let draft = draft_image(bin);
    let t = CsvTable::Channels;
    csv::cell(
        &dm32_codeplug::model::decode(&draft, Family::Fork),
        t,
        0,
        col(t, "Name"),
    )
}

/// Two edits within the debounce, then `quit` on `tab` through the app's key path: the draft holds the second as soon
/// as the quit question is asked (Task 6: unsaved edits ask first); the same quit key again quits.
fn quit_keeps_the_last_edit(name: &str, tab: Tab, quit: KeyEvent) {
    let (mut app, dir) = app(name);
    let bin = dir.join("sim").join("drafts").join("current.bin");
    let t = CsvTable::Channels;
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "Name");
    edit_field(&mut app, "First");
    assert_eq!(
        drafted_name(&bin),
        "First",
        "the first edit is saved at once"
    );
    edit_field(&mut app, "Second");
    assert_eq!(
        drafted_name(&bin),
        "First",
        "the second is held back by the debounce"
    );
    app.tab = tab;
    assert_eq!(on_key(&mut app, quit, false), None);
    assert!(!app.quit, "unsaved edits ask first");
    assert_eq!(app.codeplug.question, Some(Question::Quit));
    assert_eq!(app.tab, Tab::Codeplug, "the question is shown");
    assert_eq!(
        drafted_name(&bin),
        "Second",
        "asking to quit saved the held-back edit"
    );
    assert_eq!(
        on_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
            false
        ),
        None
    );
    assert!(app.quit, "y quits");
}

#[test]
fn quit_saves_the_held_back_draft() {
    let q = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    quit_keeps_the_last_edit("quit-q", Tab::Codeplug, q);
    quit_keeps_the_last_edit("quit-ctrl-c", Tab::Codeplug, ctrl_c);
    quit_keeps_the_last_edit("quit-other-tab", Tab::About, q);
}

#[test]
fn an_operations_question_drops_a_field_being_typed() {
    let (mut app, dir) = app("op-drops");
    let t = CsvTable::Channels;
    let before = cell(&app, t, 0, "Name");
    let img = dir.join("fw.bin");
    std::fs::write(&img, dm32_sim::synthetic_app("deadbee1", 0x8000, 7)).unwrap();
    let w = WriteArgs {
        port: "sim".into(),
        any_cable: false,
        image: img,
        slow_cable: false,
        manifest: None,
        backup: true,
        use_backup: None,
        data_flash: false,
        dry_run: false,
        yes: false,
        expect_plan: None,
        accept_clear_transmit: false,
    };
    app.start_op(Step::Install, FlashCmd::Write(w)).unwrap();
    // an edit while the flash runs is allowed (it touches no port): type into a field
    app.tab = Tab::Codeplug;
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "Name");
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.codeplug.editing());
    real_ch(&mut app, 'Z');
    // the write's `write N` question arrives
    let until = Instant::now() + Duration::from_secs(60);
    while app.codeplug.editing() || !app.input.open {
        app.drain_events();
        assert!(Instant::now() < until, "no question: {:?}", app.log);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        app.tab,
        Tab::Flasher,
        "the question brings the Flasher tab up"
    );
    assert_eq!(app.input.text, "", "the question's line starts empty");
    assert_eq!(app.codeplug.message.as_deref(), Some(FIELD_DROPPED));
    let all = screen(&app, 140, 40).join("\n");
    assert!(
        all.contains(FIELD_DROPPED),
        "said on the Flasher tab:\n{all}"
    );
    assert_eq!(
        cell(&app, t, 0, "Name"),
        before,
        "the model never had the field"
    );
    // the keys now go to the question (a wrong word: not confirmed)
    for c in "write 999".chars() {
        real_ch(&mut app, c);
    }
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let until = Instant::now() + Duration::from_secs(60);
    while app.op.is_some() {
        app.drain_events();
        assert!(Instant::now() < until, "no Done: {:?}", app.log);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        app.last_done.as_ref().map(|(_, f)| f.code),
        Some(EXIT_NOT_CONFIRMED)
    );
    assert!(app.log.iter().any(|l| l.text == "write 999" && !l.err));
    assert_eq!(cell(&app, t, 0, "Name"), before);
    assert!(!ed(&app).dirty());
}

// --- Task 6: open, save, write, the draft at start, the dirty quit and open ---

/// How long one operation on the simulated radio may take before the test fails instead of hanging.
const OP_WAIT: Duration = Duration::from_secs(120);

/// A sim app (the TUI's simulated radio holds the corpus) with a scratch data dir, the sim port picked and identified
/// (read & write), on the Codeplug tab, no codeplug open.
fn sim_app(name: &str) -> (App, PathBuf) {
    let dir = scratch(name);
    let mut app = App::new(true, Box::new(NoNet));
    app.data_dir = Some(dir.clone());
    update(&mut app, Action::Select, &mut sim::connect);
    assert_eq!(app.port.as_deref(), Some(sim::SIM_PORT));
    assert_eq!(app.access, Some(Access::ReadWrite));
    app.tab = Tab::Codeplug;
    (app, dir)
}

/// [`sim_app`] with the corpus opened from a file in the scratch dir (so a draft of it gets its keys back).
fn sim_app_open(name: &str, image: &[u8]) -> (App, PathBuf) {
    let (mut app, dir) = sim_app(name);
    let f = dir.join("source.bin");
    std::fs::write(&f, image).unwrap();
    let (e, _) = Editor::open_path(EditorSource::File(f), Family::Fork).unwrap();
    app.editor = Some(e);
    (app, dir)
}

fn codeplugs(dir: &Path) -> PathBuf {
    dir.join("sim").join("codeplugs")
}

fn drafts(dir: &Path) -> PathBuf {
    dir.join("sim").join("drafts")
}

/// The files in `dir` whose names end with `suffix`.
fn files_ending(dir: &Path, suffix: &str) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(suffix))
        .collect()
}

/// Type `text` into the open input line through the real key path (clearing what is there first) and press Enter.
fn real_line(app: &mut App, text: &str) {
    assert!(app.input.open, "the input line is open");
    real(app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    for c in text.chars() {
        real_ch(app, c);
    }
    real(app, KeyCode::Enter, KeyModifiers::NONE);
}

/// The open modal's file picker (fails when there is none).
fn file_picker(app: &App) -> &FilePicker {
    match &app.modal {
        Some(Modal::File { picker, target }) => {
            assert_eq!(*target, PickTarget::EditorOpen);
            picker
        }
        Some(Modal::Radio { .. }) => panic!("the which-radio list, not the file picker"),
        None => panic!("no modal: {:?}", app.codeplug.message),
    }
}

/// In the open file picker: type `p` (an absolute path: the picker's path mode) and press Enter, through the real key
/// path.
fn pick_path(app: &mut App, p: &Path) {
    file_picker(app);
    let text = p.to_str().unwrap();
    assert!(text.starts_with('/'), "{text}");
    for c in text.chars() {
        real_ch(app, c);
    }
    real(app, KeyCode::Enter, KeyModifiers::NONE);
}

/// Edit channel 1's name through the keys.
fn rename_channel(app: &mut App, name: &str) {
    let t = CsvTable::Channels;
    open_record(app, t, 0);
    go_to_field(app, t, "Name");
    edit_field(app, name);
    assert_eq!(cell(app, t, 0, "Name"), name);
}

/// Drain events until `done` holds, or fail after [`OP_WAIT`].
fn wait_until(app: &mut App, what: &str, mut done: impl FnMut(&App) -> bool) {
    let until = Instant::now() + OP_WAIT;
    while !done(app) {
        app.drain_events();
        assert!(
            Instant::now() < until,
            "{what}: not within {OP_WAIT:?}; log:\n{}",
            log_text(app)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn log_text(app: &App) -> String {
    app.log
        .iter()
        .map(|l| format!("{}{}\n", if l.err { "! " } else { "" }, l.text))
        .collect()
}

/// No operation, and no identify after one.
fn wait_idle(app: &mut App) {
    wait_until(app, "idle", |a| a.op.is_none() && a.identifying.is_none());
}

/// The `write N` the gate asked for, from the log.
fn asked_word(app: &App) -> String {
    app.log
        .iter()
        .rev()
        .find_map(|l| {
            let rest = l.text.split("Type `write ").nth(1)?;
            let n = rest.split('`').next()?;
            n.parse::<usize>().ok().map(|n| format!("write {n}"))
        })
        .unwrap_or_else(|| panic!("no `write N` asked:\n{}", log_text(app)))
}

/// `w`, Run: the write starts and asks for its typed word (on the Flasher tab).
fn start_write(app: &mut App) {
    real_ch(app, 'w');
    assert!(
        app.codeplug.write.is_some(),
        "w shows the write's options: {:?}",
        app.codeplug.message
    );
    real(app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        app.op.is_some(),
        "Run starts the write: {:?}",
        app.codeplug.message
    );
    wait_until(app, "the write's question", |a| a.input.open);
    assert_eq!(
        app.tab,
        Tab::Flasher,
        "the question brings the Flasher tab up"
    );
}

/// The channel 1 name the simulated radio holds.
fn radio_channel_name(app: &App) -> String {
    let s = app.session.as_ref().expect("a sim session");
    let held = dm32_codeplug::model::decode(&Image::from_bytes(&s.handle().image()), Family::Fork);
    let t = CsvTable::Channels;
    csv::cell(&held, t, 0, col(t, "Name"))
}

#[cfg(unix)]
fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn open_from_radio() {
    let (mut app, dir) = sim_app("open-radio");
    assert!(app.editor.is_none());
    let all = words(&app, 80, 24);
    assert!(
        all.contains("o opens the radio's (or a file), f a file"),
        "the empty tab says what o and f do:\n{all}"
    );
    real_ch(&mut app, 'o');
    assert!(
        app.op.is_some(),
        "the read runs: {:?}",
        app.codeplug.message
    );
    wait_idle(&mut app);
    assert!(
        log_text(&app).contains("$ rf-tui codeplug read --port sim:dm32-144fc773 --out "),
        "{}",
        log_text(&app)
    );
    let ed = app
        .editor
        .as_ref()
        .unwrap_or_else(|| panic!("opened: {:?}\n{}", app.codeplug.message, log_text(&app)));
    assert!(
        ed.source().describe().starts_with("radio at "),
        "{:?}",
        ed.source()
    );
    assert!(!ed.dirty());
    assert!(!ed.keys_missing());
    let read = files_ending(&codeplugs(&dir), "-from-radio.bin");
    assert_eq!(read.len(), 1, "{read:?}");
    match ed.source() {
        EditorSource::Radio { image, .. } => assert_eq!(image, &read[0]),
        s => panic!("{s:?}"),
    }
    // the sim radio's codeplug, as read
    let want = dm32_codeplug::model::decode(&Image::from_bytes(CORPUS), Family::Fork);
    for t in [CsvTable::Channels, CsvTable::Zones, CsvTable::Contacts] {
        assert_eq!(rows(ed.cp(), t), rows(&want, t), "{t:?}");
    }
    let t = CsvTable::Channels;
    assert_eq!(
        csv::cell(ed.cp(), t, 0, col(t, "Name")),
        csv::cell(&want, t, 0, col(t, "Name"))
    );
    assert!(app.flasher.result.as_ref().is_some_and(|r| r.ok));
    let all = screen(&app, 80, 24).join("\n");
    assert!(
        all.contains("radio at "),
        "the status line names the source:\n{all}"
    );
    // a field being typed when a read ends is dropped with its line: the keys after it are not an answer to nothing
    let t = CsvTable::Channels;
    real_ch(&mut app, 'o');
    assert!(app.op.is_some());
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "Name");
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.codeplug.editing());
    wait_idle(&mut app);
    assert!(!app.codeplug.editing());
    assert!(!app.input.open, "{:?}", app.codeplug.message);
    assert_eq!(files_ending(&codeplugs(&dir), "-from-radio.bin").len(), 2);
}

#[test]
fn open_bad_file_keeps_current() {
    let (mut app, dir) = app("open-bad");
    let bad = dir.join("firmware.bin");
    std::fs::write(&bad, dm32_sim::synthetic_app("deadbee1", 0x8000, 7)).unwrap();
    rename_channel(&mut app, "Kept");
    real_ch(&mut app, 'f');
    assert_eq!(
        app.codeplug.question,
        Some(Question::OpenDirty(OpenFrom::File))
    );
    real_ch(&mut app, 'y');
    pick_path(&mut app, &bad);
    let m = app.codeplug.message.clone().expect("the loader's message");
    assert!(m.contains("unrecognised codeplug file"), "{m}");
    assert_eq!(cell(&app, CsvTable::Channels, 0, "Name"), "Kept");
    assert!(ed(&app).dirty(), "still dirty");
    assert!(!app.codeplug.editing());
}

#[test]
fn open_while_dirty_asks() {
    let (mut app, dir) = app("open-dirty");
    let other = dir.join("other.bin");
    std::fs::write(&other, MODES_CORPUS).unwrap();
    rename_channel(&mut app, "Unsaved");
    real_ch(&mut app, 'f');
    assert_eq!(
        app.codeplug.question,
        Some(Question::OpenDirty(OpenFrom::File))
    );
    assert!(app.modal.is_none(), "no picker before the answer");
    let all = screen(&app, 120, 40).join("\n");
    assert!(all.contains("unsaved edits"), "{all}");
    real_ch(&mut app, 'n');
    assert_eq!(app.codeplug.question, None);
    assert!(!app.codeplug.editing());
    assert_eq!(cell(&app, CsvTable::Channels, 0, "Name"), "Unsaved");
    // y: the file picker; the file opens in place of the model
    real_ch(&mut app, 'f');
    real_ch(&mut app, 'y');
    pick_path(&mut app, &other);
    assert_eq!(
        rows(ed(&app).cp(), CsvTable::Channels),
        rows(
            &dm32_codeplug::model::decode(&Image::from_bytes(MODES_CORPUS), Family::Fork),
            CsvTable::Channels
        )
    );
    assert!(!ed(&app).dirty());
    let canon = std::fs::canonicalize(&other).unwrap();
    assert_eq!(ed(&app).source(), &EditorSource::File(canon));
    // a clean model opens without a question
    real_ch(&mut app, 'f');
    assert_eq!(app.codeplug.question, None);
    file_picker(&app);
}

/// The draft is a model without its key bytes: it is not opened as a file (it would become a normal model).
#[test]
fn open_refuses_the_draft_file() {
    let (mut app, dir) = app("open-draft");
    rename_channel(&mut app, "Drafted");
    editor_ui::flush(&mut app);
    let bin = drafts(&dir).join("current.bin");
    assert!(bin.exists());
    real_ch(&mut app, 'f');
    real_ch(&mut app, 'y');
    pick_path(&mut app, &bin);
    let m = app.codeplug.message.clone().unwrap();
    assert!(m.contains("draft"), "{m}");
    assert_eq!(ed(&app).source(), &EditorSource::File("corpus.bin".into()));
}

#[test]
fn save_refused_with_editable_errors() {
    let (mut app, dir) = app_on("save-errors", corpus_no_name());
    assert!(ed(&app).editable_errors() > 0);
    real_ch(&mut app, 's');
    let m = app.codeplug.message.clone().expect("refused");
    assert!(m.starts_with("not saved:") && m.contains("error"), "{m}");
    assert!(!app.codeplug.editing(), "no path asked");
    assert!(!codeplugs(&dir).exists());
}

#[test]
fn save_asks_with_other_errors() {
    let (mut app, dir) = app_on("save-other", corpus_duplicate_key());
    assert_eq!(ed(&app).editable_errors(), 0);
    let n = ed(&app).other_errors();
    assert!(n > 0);
    real_ch(&mut app, 's');
    assert_eq!(app.codeplug.question, Some(Question::SaveOtherErrors(n)));
    let all = screen(&app, 120, 40).join("\n");
    assert!(all.contains("Save anyway?"), "{all}");
    real_ch(&mut app, 'n');
    assert!(!app.codeplug.editing());
    assert!(files_ending(&codeplugs(&dir), ".bin").is_empty());
    real_ch(&mut app, 's');
    real_ch(&mut app, 'y');
    assert_eq!(app.codeplug.edit, Some(Typing::Save));
    let default = app.input.text.clone();
    assert!(
        default.starts_with(codeplugs(&dir).to_str().unwrap()) && default.ends_with("Z.bin"),
        "{default}"
    );
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(Path::new(&default).is_file(), "{:?}", app.codeplug.message);
}

/// The corpus with its settings area padded to exactly full with a key this build does not know (kept as it is):
/// any record that needs an entry of its own makes the encoder refuse (`AreaFull`).
fn modes_area_full() -> Image {
    let mut b = MODES_CORPUS.to_vec();
    let stored: [u8; KV_SIZE] = b[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap();
    let mut area = parse_area(&stored);
    let used: usize =
        area.header.len() + area.entries.iter().map(|(_, v)| 4 + v.len()).sum::<usize>();
    area.entries.push((0x7F00, vec![0x5A; KV_SIZE - used - 4]));
    let sector = encode_area(&area, &stored).unwrap();
    b[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&sector);
    Image::from_bytes(&b)
}

#[test]
fn save_encode_error_keeps_edits() {
    let (mut app, dir) = app_on("save-encode", modes_area_full());
    assert!(ed(&app).encode().is_ok(), "the full area encodes as it is");
    let t = CsvTable::Channels;
    let n = rows(ed(&app).cp(), t);
    // channel row 2's mode needs a settings entry of its own: a copy of it does not fit
    open_item(&mut app, Item::Table(t));
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    real_ch(&mut app, 'd');
    assert_eq!(rows(ed(&app).cp(), t), n + 1);
    assert!(ed(&app).encode().is_err());
    real_ch(&mut app, 's');
    // the modes corpus has an error outside the six tables: Save asks first
    if let Some(Question::SaveOtherErrors(_)) = app.codeplug.question {
        real_ch(&mut app, 'y');
    }
    assert_eq!(
        app.codeplug.edit,
        Some(Typing::Save),
        "{:?}",
        app.codeplug.message
    );
    let out = dir.join("out.bin");
    real_line(&mut app, out.to_str().unwrap());
    let m = app.codeplug.message.clone().expect("refused");
    assert!(
        m.starts_with("not saved:") && m.contains("settings area full"),
        "{m}"
    );
    assert!(m.contains("edits are kept"), "{m}");
    assert!(!out.exists());
    assert!(!rf_tui::safe_write::partial_path(&out).exists());
    assert_eq!(rows(ed(&app).cp(), t), n + 1, "the edit is kept");
    assert!(ed(&app).dirty());
}

#[cfg(unix)]
#[test]
fn save_writes_0600_no_overwrite() {
    let (mut app, dir) = app("save-0600");
    rename_channel(&mut app, "Saved");
    editor_ui::flush(&mut app);
    assert!(drafts(&dir).join("current.bin").exists());
    let out = dir.join("saved.bin");
    real_ch(&mut app, 's');
    real_line(&mut app, out.to_str().unwrap());
    assert_eq!(
        app.codeplug.message.as_deref(),
        Some(format!("saved to {}", out.display()).as_str())
    );
    assert_eq!(mode(&out), 0o600);
    assert!(
        std::fs::read(&out).unwrap() == ed(&app).encode().unwrap().bytes(),
        "the image of the model"
    );
    assert!(!ed(&app).dirty(), "saved");
    assert!(
        !drafts(&dir).join("current.bin").exists(),
        "the draft is cleared"
    );
    assert!(!rf_tui::safe_write::partial_path(&out).exists());
    let first = std::fs::read(&out).unwrap();

    // the same path again asks; n keeps the file
    rename_channel(&mut app, "Second");
    real_ch(&mut app, 's');
    real_line(&mut app, out.to_str().unwrap());
    assert_eq!(
        app.codeplug.question,
        Some(Question::Overwrite(out.clone()))
    );
    real_ch(&mut app, 'n');
    assert!(std::fs::read(&out).unwrap() == first, "not overwritten");
    assert!(ed(&app).dirty());
    // y overwrites, still 0600
    real_ch(&mut app, 's');
    real_line(&mut app, out.to_str().unwrap());
    real_ch(&mut app, 'y');
    let saved = dm32_codeplug::model::decode(
        &Image::from_bytes(&std::fs::read(&out).unwrap()),
        Family::Fork,
    );
    let t = CsvTable::Channels;
    assert_eq!(csv::cell(&saved, t, 0, col(t, "Name")), "Second");
    assert_eq!(mode(&out), 0o600);
    assert!(!ed(&app).dirty());
}

/// A keys-missing model (a draft restored whose source image is gone).
fn keys_missing_app(name: &str) -> (App, PathBuf) {
    let (mut app, dir) = sim_app(name);
    // its source is a file that is not there: the draft's secrets cannot come back
    app.editor = Some(Editor::open(
        Image::from_bytes(MODES_CORPUS),
        EditorSource::File(dir.join("gone.bin")),
        Family::Fork,
    ));
    rename_channel(&mut app, "Restored");
    editor_ui::flush(&mut app);
    let ed = Draft { dir: drafts(&dir) }.restore().unwrap();
    assert!(ed.keys_missing());
    app.editor = Some(ed);
    (app, dir)
}

#[test]
fn save_refused_keys_missing() {
    let (mut app, dir) = keys_missing_app("save-keys");
    real_ch(&mut app, 's');
    assert_eq!(
        app.codeplug.message.as_deref(),
        Some(editor_ui::NO_KEYS_SAVE)
    );
    assert!(!app.codeplug.editing(), "no path asked");
    assert!(files_ending(&codeplugs(&dir), ".bin").is_empty());
    assert!(
        drafts(&dir).join("current.bin").exists(),
        "the draft keeps the edits"
    );
}

/// Write refused for a keys-missing model, by every key path: `w` says why and shows no options, so no key after it
/// (Run included) starts an operation or writes an image (rulings R17, R18).
#[test]
fn write_refused_keys_missing() {
    let (mut app, dir) = keys_missing_app("write-keys");
    real_ch(&mut app, 'w');
    let m = app.codeplug.message.clone().expect("refused");
    assert!(m.contains("no key bytes"), "{m}");
    assert!(app.codeplug.write.is_none());
    assert!(app.op.is_none());
    let mut keys: Vec<KeyCode> = ('a'..='z').chain('A'..='Z').map(KeyCode::Char).collect();
    keys.extend([
        KeyCode::Enter,
        KeyCode::Esc,
        KeyCode::Tab,
        KeyCode::Delete,
        KeyCode::Up,
        KeyCode::Down,
    ]);
    for k in keys {
        app.tab = Tab::Codeplug;
        app.codeplug.question = None;
        app.codeplug.edit = None;
        app.input = Default::default();
        real_ch(&mut app, 'w');
        real(&mut app, k, KeyModifiers::NONE);
        real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.op.is_none(), "no operation after w, {k:?}, Enter");
        assert!(
            app.codeplug.write.is_none(),
            "no write options after w, {k:?}"
        );
    }
    assert!(files_ending(&codeplugs(&dir), "-to-radio.bin").is_empty());
}

#[test]
fn write_refused_with_editable_errors() {
    let (mut app, dir) = sim_app("write-errors");
    app.editor = Some(Editor::open(
        corpus_no_name(),
        EditorSource::File("x.bin".into()),
        Family::Fork,
    ));
    real_ch(&mut app, 'w');
    let m = app.codeplug.message.clone().expect("refused");
    assert!(m.starts_with("not written:") && m.contains("error"), "{m}");
    assert!(app.codeplug.write.is_none());
    assert!(app.op.is_none());
    assert!(files_ending(&codeplugs(&dir), "-to-radio.bin").is_empty());
}

#[test]
fn write_refused_read_only() {
    use rf_tui::compat::{ReadOnlyReason, describe};
    for why in [
        ReadOnlyReason::UnknownFirmware {
            radio_git: "0123abcd".into(),
            known: vec!["144fc773".into()],
        },
        ReadOnlyReason::LockStateUnknown,
    ] {
        let (mut app, dir) = sim_app_open("write-ro", CORPUS);
        let access = Access::ReadOnly(why);
        app.access = Some(access.clone());
        rename_channel(&mut app, "ReadOnly");
        real_ch(&mut app, 'w');
        let m = app.codeplug.message.clone().expect("refused");
        assert_eq!(m, format!("not written: {}", describe(&access)));
        assert!(app.codeplug.write.is_none());
        assert!(app.op.is_none());
        assert!(files_ending(&codeplugs(&dir), "-to-radio.bin").is_empty());
        // Save still works
        real_ch(&mut app, 's');
        let out = dir.join("ro.bin");
        real_line(&mut app, out.to_str().unwrap());
        assert!(out.is_file(), "{:?}", app.codeplug.message);
        assert!(!ed(&app).dirty());
    }
}

#[test]
fn write_refused_while_flashing() {
    let (mut app, dir) = sim_app_open("write-flashing", CORPUS);
    let img = dir.join("fw.bin");
    std::fs::write(&img, dm32_sim::synthetic_app("deadbee1", 0x8000, 7)).unwrap();
    let w = WriteArgs {
        port: sim::SIM_PORT.into(),
        any_cable: false,
        image: img,
        slow_cable: false,
        manifest: None,
        backup: true,
        use_backup: None,
        data_flash: false,
        dry_run: false,
        yes: false,
        expect_plan: None,
        accept_clear_transmit: false,
    };
    app.start_op(Step::Install, FlashCmd::Write(w)).unwrap();
    app.tab = Tab::Codeplug;
    real_ch(&mut app, 'w');
    assert_eq!(app.codeplug.message.as_deref(), Some(OP_RUNNING));
    assert!(app.codeplug.write.is_none());
    // edits are still allowed
    rename_channel(&mut app, "WhileFlashing");
    assert!(ed(&app).dirty());
    // and opening from the radio is refused while the port is in use
    real_ch(&mut app, 'o');
    real_ch(&mut app, 'y');
    assert_eq!(app.codeplug.message.as_deref(), Some(OP_RUNNING));
    // end the flash: no answer, nothing written
    wait_until(&mut app, "the flash's question", |a| a.input.open);
    real(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    wait_idle(&mut app);
    assert!(files_ending(&codeplugs(&dir), "-to-radio.bin").is_empty());
}

#[cfg(unix)]
#[test]
fn write_with_typed_word() {
    let (mut app, dir) = sim_app_open("write-typed", CORPUS);
    assert_ne!(radio_channel_name(&app), "TUI WRITE");
    rename_channel(&mut app, "TUI WRITE");
    editor_ui::flush(&mut app);
    assert!(drafts(&dir).join("current.bin").exists());
    // the options: both off by default; k and r toggle them
    real_ch(&mut app, 'w');
    assert_eq!(app.codeplug.write, Some(editor_ui::WriteForm::default()));
    for (w, h) in [(80, 24), (120, 40)] {
        let all = screen(&app, w, h).join("\n");
        assert!(
            all.contains("[ ] k") && all.contains("[ ] r"),
            "{w}x{h}:\n{all}"
        );
        assert!(all.contains("Enter runs codeplug write"), "{w}x{h}:\n{all}");
    }
    real_ch(&mut app, 'k');
    real_ch(&mut app, 'k');
    real(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.codeplug.write.is_none());
    start_write(&mut app);
    let log = log_text(&app);
    assert!(
        log.contains("$ rf-tui codeplug write --port sim:dm32-144fc773 --file "),
        "{log}"
    );
    assert!(
        !log.contains("--yes")
            && !log.contains("--keep-identity")
            && !log.contains("--replace-keys"),
        "{log}"
    );
    let image = files_ending(&codeplugs(&dir), "-to-radio.bin");
    assert_eq!(image.len(), 1, "{image:?}");
    assert_eq!(mode(&image[0]), 0o600);
    let word = asked_word(&app);
    for c in word.chars() {
        real_ch(&mut app, c);
    }
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_idle(&mut app);
    let r = app.flasher.result.clone().expect("a result");
    assert!(
        r.ok && r.text.starts_with("written:"),
        "{r:?}\n{}",
        log_text(&app)
    );
    assert_eq!(
        radio_channel_name(&app),
        "TUI WRITE",
        "the radio has the name"
    );
    assert!(!ed(&app).dirty(), "dirty cleared");
    assert!(!drafts(&dir).join("current.bin").exists(), "draft cleared");
    assert!(!drafts(&dir).join("current.json").exists(), "draft cleared");
    match ed(&app).source() {
        EditorSource::Radio { image: p, .. } => {
            assert_eq!(p, &image[0], "the source is the image written")
        }
        s => panic!("{s:?}"),
    }
    // the draft of a later edit names the image written, which gives its keys back
    rename_channel(&mut app, "After");
    editor_ui::flush(&mut app);
    let info = Draft { dir: drafts(&dir) }.offer().expect("a draft");
    assert!(info.keys_ok, "{info:?}");
}

#[test]
fn write_esc_is_dry_run_stays_dirty() {
    let (mut app, dir) = sim_app_open("write-esc", CORPUS);
    let before = radio_channel_name(&app);
    rename_channel(&mut app, "NOT WRITTEN");
    editor_ui::flush(&mut app);
    start_write(&mut app);
    real(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    wait_idle(&mut app);
    let m = app.codeplug.message.clone().unwrap();
    assert!(m.starts_with("dry run"), "{m}\n{}", log_text(&app));
    assert_eq!(radio_channel_name(&app), before);
    assert!(ed(&app).dirty());
    assert!(drafts(&dir).join("current.bin").exists(), "the draft stays");
    assert_eq!(
        ed(&app).source(),
        &EditorSource::File(dir.join("source.bin"))
    );
}

#[test]
fn draft_offered_at_start() {
    let (mut app, dir) = sim_app_open("draft-start", MODES_CORPUS);
    rename_channel(&mut app, "FromDraft");
    editor_ui::flush(&mut app);
    drop(app);

    // the next start
    let start = || {
        let mut app = App::new(true, Box::new(NoNet));
        app.data_dir = Some(dir.clone());
        editor_ui::offer_draft(&mut app);
        app
    };
    let mut app = start();
    assert_eq!(app.tab, Tab::Codeplug, "the offer is shown");
    let Some(Question::RestoreDraft(info)) = app.codeplug.question.clone() else {
        panic!("no offer: {:?}", app.codeplug.question)
    };
    assert!(info.keys_ok);
    let all = words(&app, 80, 24);
    assert!(all.contains("Restore the draft from"), "{all}");
    assert!(
        all.contains("(y/n)"),
        "the whole question fits at 80x24:\n{all}"
    );
    let all = words(&app, 120, 40);
    assert!(all.contains("key bytes come back"), "{all}");
    // n leaves it
    real_ch(&mut app, 'n');
    assert!(app.editor.is_none());
    assert!(drafts(&dir).join("current.bin").exists());
    assert!(drafts(&dir).join("current.json").exists());

    // y restores it, keys and all
    let mut app = start();
    real_ch(&mut app, 'y');
    assert_eq!(cell(&app, CsvTable::Channels, 0, "Name"), "FromDraft");
    assert!(
        drafts(&dir).join("current.bin").exists(),
        "a restored draft keeps its files"
    );
    assert!(ed(&app).dirty());
    assert!(!ed(&app).keys_missing());
    assert!(ed(&app).source().describe().starts_with("draft of "));

    // with its source gone, the offer says the keys will be missing
    std::fs::remove_file(dir.join("source.bin")).unwrap();
    let mut app = start();
    let Some(Question::RestoreDraft(info)) = app.codeplug.question.clone() else {
        panic!("no offer")
    };
    assert!(!info.keys_ok);
    let all = words(&app, 120, 40);
    assert!(all.contains("without key bytes"), "{all}");
    real_ch(&mut app, 'y');
    assert!(ed(&app).keys_missing());

    // no draft: nothing asked
    let empty = scratch("draft-none");
    let mut app = App::new(true, Box::new(NoNet));
    app.data_dir = Some(empty);
    editor_ui::offer_draft(&mut app);
    assert_eq!(app.codeplug.question, None);
    assert_eq!(app.tab, Tab::Radio);
}

#[test]
fn quit_dirty_asks() {
    let (mut app, dir) = app("quit-dirty");
    // clean: q quits
    real_ch(&mut app, 'q');
    assert!(app.quit);
    let (mut app, _) = app_on("quit-dirty2", Image::from_bytes(CORPUS));
    app.data_dir = Some(dir.clone());
    rename_channel(&mut app, "Unsaved");
    real_ch(&mut app, 'q');
    assert!(!app.quit);
    assert_eq!(app.codeplug.question, Some(Question::Quit));
    assert_eq!(
        drafted_name(&drafts(&dir).join("current.bin")),
        "Unsaved",
        "the draft is on disk"
    );
    let all = screen(&app, 120, 40).join("\n");
    assert!(all.contains("Quit with unsaved edits?"), "{all}");
    real_ch(&mut app, 'n');
    assert!(!app.quit);
    assert_eq!(app.codeplug.question, None);
    real_ch(&mut app, 'q');
    real_ch(&mut app, 'y');
    assert!(app.quit);
    assert_eq!(drafted_name(&drafts(&dir).join("current.bin")), "Unsaved");
    // Ctrl-C asks too; a second Ctrl-C at the question quits
    app.quit = false;
    real(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(!app.quit);
    assert_eq!(app.codeplug.question, Some(Question::Quit));
    real(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(app.quit);
}

// --- Task 6 fix round 1 ---

/// `o`, `y` to "open another in its place?", a file: the dropped edits' draft is cleared, so the next start offers
/// nothing (R24).
#[test]
fn open_over_dirty_clears_the_draft() {
    let (mut app, dir) = app("open-clears");
    let other = dir.join("other.bin");
    std::fs::write(&other, CORPUS).unwrap();
    rename_channel(&mut app, "Dropped");
    editor_ui::flush(&mut app);
    assert!(drafts(&dir).join("current.bin").exists());
    real_ch(&mut app, 'f');
    real_ch(&mut app, 'y');
    pick_path(&mut app, &other);
    assert!(!ed(&app).dirty(), "{:?}", app.codeplug.message);
    assert!(!drafts(&dir).join("current.bin").exists());
    assert!(!drafts(&dir).join("current.json").exists());
    let mut next = App::new(true, Box::new(NoNet));
    next.data_dir = Some(dir.clone());
    editor_ui::offer_draft(&mut next);
    assert_eq!(next.codeplug.question, None);
    // a failed open drops nothing: the draft stays
    rename_channel(&mut app, "Kept");
    editor_ui::flush(&mut app);
    real_ch(&mut app, 'f');
    real_ch(&mut app, 'y');
    pick_path(&mut app, &dir.join("missing.bin"));
    let note = file_picker(&app).note().unwrap_or_default().to_string();
    assert!(note.contains("missing.bin"), "the picker says why: {note}");
    real(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    assert!(ed(&app).dirty());
    assert!(drafts(&dir).join("current.bin").exists());
}

/// Both drafts directories are refused from either kind of session (R23), and so is a copy of a draft elsewhere: a
/// draft has no key bytes, and opened as a file it would become a model Save and Write accept.
#[test]
fn open_refuses_either_sessions_draft() {
    let dir = scratch("open-drafts-both");
    let real_draft = dir.join("drafts").join("current.bin");
    let sim_draft = dir.join("sim").join("drafts").join("current.bin");
    for p in [&real_draft, &sim_draft] {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            p,
            without_secrets(&Image::from_bytes(MODES_CORPUS), Family::Fork).bytes(),
        )
        .unwrap();
    }
    let copy = dir.join("copy.bin");
    std::fs::copy(&real_draft, &copy).unwrap();
    for sim in [true, false] {
        for p in [&real_draft, &sim_draft, &copy] {
            let mut app = App::new(sim, Box::new(NoNet));
            app.data_dir = Some(dir.clone());
            app.tab = Tab::Codeplug;
            real_ch(&mut app, 'f');
            pick_path(&mut app, p);
            assert!(app.editor.is_none(), "sim {sim}: {} opened", p.display());
            let m = app.codeplug.message.clone().unwrap();
            assert!(m.contains("draft"), "sim {sim}: {m}");
        }
    }
}

/// An edit made while the write runs (before its question takes the input line) is not on the radio: after `Written`
/// the model stays dirty and its draft is saved again, against the image written (R26).
#[test]
fn edit_during_write_stays_dirty() {
    let (mut app, dir) = sim_app_open("write-edit-during", CORPUS);
    rename_channel(&mut app, "ON RADIO");
    real_ch(&mut app, 'w');
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.op.is_some(), "{:?}", app.codeplug.message);
    // the edit a key would make while the write reads the radio (once the question holds the line, keys answer it)
    let t = CsvTable::Channels;
    ed_mut(&mut app)
        .set_cell(t, 0, col(t, "Name"), "LATER EDIT")
        .unwrap();
    wait_until(&mut app, "the write's question", |a| a.input.open);
    let word = asked_word(&app);
    for c in word.chars() {
        real_ch(&mut app, c);
    }
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_idle(&mut app);
    assert!(
        app.flasher
            .result
            .as_ref()
            .is_some_and(|r| r.ok && r.text.starts_with("written:")),
        "{:?}",
        app.flasher.result
    );
    assert_eq!(radio_channel_name(&app), "ON RADIO");
    assert!(ed(&app).dirty(), "the later edit is not on the radio");
    // undo back to what was written: clean
    assert!(ed_mut(&mut app).undo());
    assert!(!ed(&app).dirty());
    assert!(ed_mut(&mut app).redo());
    // the write's end made a draft save due (the edit went in through the API, which saves none): the tick saves it
    let bin = drafts(&dir).join("current.bin");
    wait_until(&mut app, "the draft of the later edit", |_| {
        std::fs::read(&bin).is_ok() && drafted_name(&bin) == "LATER EDIT"
    });
    let info = Draft { dir: drafts(&dir) }.offer().expect("a draft");
    assert!(info.keys_ok, "the draft names the image written: {info:?}");
}

/// A wrong typed word: exit 5, nothing written, the model stays dirty and its draft is kept (R26).
#[test]
fn wrong_typed_word_stays_dirty() {
    let (mut app, dir) = sim_app_open("write-wrong-word", CORPUS);
    let before = radio_channel_name(&app);
    rename_channel(&mut app, "WRONG WORD");
    editor_ui::flush(&mut app);
    start_write(&mut app);
    for c in "write 999".chars() {
        real_ch(&mut app, c);
    }
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_idle(&mut app);
    let m = app.codeplug.message.clone().unwrap();
    assert!(
        m.starts_with(&format!("not written (exit {EXIT_NOT_CONFIRMED})")),
        "{m}"
    );
    assert_eq!(radio_channel_name(&app), before);
    assert!(ed(&app).dirty());
    assert!(drafts(&dir).join("current.bin").exists());
    assert_eq!(
        ed(&app).source(),
        &EditorSource::File(dir.join("source.bin"))
    );
}

fn ed_mut(app: &mut App) -> &mut Editor {
    app.editor.as_mut().expect("an editor")
}

// --- final review fix wave ---

/// A renamed copy of a draft, outside both drafts dirs and unlike the current draft, is refused by the loader itself
/// (its marker), not only by the drafts-dir check (R27). The draft itself still restores.
#[test]
fn open_refuses_a_renamed_copy_of_a_draft() {
    let (mut app, dir) = app("open-draft-copy");
    rename_channel(&mut app, "Copied");
    editor_ui::flush(&mut app);
    let copy = scratch("open-draft-copy-elsewhere").join("codeplug.bin");
    std::fs::copy(drafts(&dir).join("current.bin"), &copy).unwrap();
    // another data dir: no drafts there, so only the marker can tell
    let mut other = App::new(true, Box::new(NoNet));
    other.data_dir = Some(scratch("open-draft-copy-other"));
    other.tab = Tab::Codeplug;
    real_ch(&mut other, 'f');
    pick_path(&mut other, &copy);
    assert!(other.editor.is_none(), "the copy was opened");
    let m = other.codeplug.message.clone().unwrap();
    assert!(
        m.contains("autosaved draft") && m.contains("restore it in the TUI"),
        "{m}"
    );
    // the draft restores as before
    let r = Draft { dir: drafts(&dir) }.restore().unwrap();
    assert_eq!(
        csv::cell(
            r.cp(),
            CsvTable::Channels,
            0,
            col(CsvTable::Channels, "Name")
        ),
        "Copied"
    );
}

/// When the draft could not be saved, the quit question says so, and that quitting loses the edits.
#[test]
fn quit_question_says_when_the_draft_is_not_saved() {
    let (mut a, dir) = app("quit-no-draft");
    // the data dir is a file: the drafts dir cannot be made
    let file = dir.join("not-a-dir");
    std::fs::write(&file, b"x").unwrap();
    a.data_dir = Some(file);
    rename_channel(&mut a, "Lost");
    real_ch(&mut a, 'q');
    assert!(!a.quit);
    assert_eq!(a.codeplug.question, Some(Question::Quit));
    let all = screen(&a, 120, 40).join("\n");
    assert!(all.contains("Quit with unsaved edits?"), "{all}");
    assert!(all.contains("could not be saved"), "{all}");
    assert!(
        all.contains("so quitting") && all.contains("loses them"),
        "{all}"
    );
    assert!(!all.contains("The draft is saved"), "{all}");

    // a saved draft: the question says it is
    let (mut saved, _) = app("quit-draft-saved");
    rename_channel(&mut saved, "Kept");
    real_ch(&mut saved, 'q');
    let all = screen(&saved, 120, 40).join("\n");
    assert!(all.contains("The draft is saved"), "{all}");
}

/// An edit undone back to the saved state leaves the model clean: the draft is cleared, not saved (R29).
#[test]
fn clean_model_keeps_no_draft() {
    let (mut app, dir) = app("clean-no-draft");
    let bin = drafts(&dir).join("current.bin");
    rename_channel(&mut app, "Undone");
    editor_ui::flush(&mut app);
    assert!(bin.exists());
    real_ch(&mut app, 'u');
    assert!(!ed(&app).dirty(), "{:?}", app.codeplug.message);
    editor_ui::flush(&mut app);
    assert!(!bin.exists(), "a clean model's draft is cleared");
    assert!(Draft { dir: drafts(&dir) }.offer().is_none());
    assert!(app.codeplug.draft_error.is_none());
    // and a quit asks nothing
    real_ch(&mut app, 'q');
    assert!(app.quit);
}

/// R2 (spec 8.5, review focus 2): the channel list of an upstream codeplug has a Kind column marking its AES, NXDN and
/// P25 channels.
#[test]
fn upstream_kinds_visible_in_the_list() {
    const UP_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");
    let dir = scratch("upstream-list");
    let mut app = App::new(true, Box::new(NoNet));
    app.data_dir = Some(dir);
    app.tab = Tab::Codeplug;
    app.editor = Some(Editor::open(
        Image::from_bytes(UP_CORPUS),
        EditorSource::File("up.bin".into()),
        Family::Upstream,
    ));
    open_item(&mut app, Item::Table(CsvTable::Channels));
    // the list scrolls to the selection: select channel 48 (AES) and look at its row
    let row = row_of_number(&app, CsvTable::Channels, "48");
    for _ in 0..row {
        key(&mut app, KeyCode::Down);
    }
    let lines = screen(&app, 120, 40);
    let header = lines
        .iter()
        .find(|l| l.contains("Mode") && l.contains("RX MHz"))
        .expect("a header");
    assert!(header.contains("Kind"), "{header}");
    for (name, kind) in [
        ("AES North 255", "AES"),
        ("NXDN Keyed", "NXDN"),
        ("P25 Conv", "P25"),
        ("P25T County", "P25T"),
    ] {
        let l = lines
            .iter()
            .find(|l| l.contains(name))
            .unwrap_or_else(|| panic!("{name} not shown:\n{}", lines.join("\n")));
        let after = &l[l.find(name).unwrap() + name.len()..];
        assert!(after.split_whitespace().any(|w| w == kind), "{l}");
    }
}

// --- R2 (spec 8.3): the editor's family, the migration check at Write, the draft's family ---

const UP_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");

/// The `clear N` the gate asked for, from the log, if it asked.
fn asked_clear(app: &App) -> Option<String> {
    app.log.iter().rev().find_map(|l| {
        let rest = l.text.split("Type `clear ").nth(1)?;
        let n = rest.split('`').next()?;
        n.parse::<usize>().ok().map(|n| format!("clear {n}"))
    })
}

/// How many times the log says `needle`.
fn log_count(app: &App, needle: &str) -> usize {
    app.log.iter().filter(|l| l.text.contains(needle)).count()
}

/// Type `text` at an operation's question (the Flasher tab's input line) and press Enter.
fn answer(app: &mut App, text: &str) {
    assert!(app.input.open, "a question is asked:\n{}", log_text(app));
    for c in text.chars() {
        real_ch(app, c);
    }
    real(app, KeyCode::Enter, KeyModifiers::NONE);
}

/// `w`, `r` (the radio's keys may be replaced), Run: the write starts and asks its first question.
fn start_write_replacing(app: &mut App) {
    app.tab = Tab::Codeplug;
    real_ch(app, 'w');
    real_ch(app, 'r');
    assert_eq!(
        app.codeplug.write,
        Some(editor_ui::WriteForm {
            keep_identity: false,
            replace_keys: true
        })
    );
    real(app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        app.op.is_some(),
        "Run starts the write: {:?}",
        app.codeplug.message
    );
    wait_until(app, "the write's question", |a| a.input.open);
}

/// The channel `n` name the simulated radio holds, its codeplug read as the fork's.
fn radio_channel(app: &App, n: u16) -> Option<String> {
    let s = app.session.as_ref().expect("a sim session");
    dm32_codeplug::model::decode(&Image::from_bytes(&s.handle().image()), Family::Fork)
        .channels()
        .iter()
        .find(|e| e.channel.number() == n)
        .map(|e| e.channel.name.clone())
}

/// Upstream's corpus opened as upstream's, written to the simulated fork radio: its NXDN scrambler channel 46 (cipher
/// byte 1) is NXDN AES on the fork, a class (a) hit (U2). The Write lists the hits and asks `clear 1` before
/// `write N`; anything else stops it with nothing written.
#[test]
fn tui_write_asks_clear_n() {
    let (mut app, dir) = sim_app("write-clear");
    let f = dir.join("up.bin");
    std::fs::write(&f, UP_CORPUS).unwrap();
    let (e, _) = Editor::open_path(EditorSource::File(f), Family::Upstream).unwrap();
    app.editor = Some(e);
    assert_ne!(radio_channel(&app, 46).as_deref(), Some("NXDN Keyed"));

    // a wrong answer: not written
    start_write_replacing(&mut app);
    let log = log_text(&app);
    assert!(
        log.contains("--family upstream"),
        "the editor's family goes to the write:\n{log}"
    );
    assert!(log.contains("U2 channel 46 \"NXDN Keyed\""), "{log}");
    assert_eq!(asked_clear(&app).as_deref(), Some("clear 1"), "{log}");
    assert_eq!(
        log_count(&app, "Type `write "),
        0,
        "clear N comes first:\n{log}"
    );
    answer(&mut app, "clear 2");
    wait_idle(&mut app);
    let r = app.flasher.result.clone().expect("a result");
    assert!(!r.ok, "{r:?}\n{}", log_text(&app));
    assert_eq!(log_count(&app, "Type `write "), 0, "{}", log_text(&app));
    assert_ne!(radio_channel(&app, 46).as_deref(), Some("NXDN Keyed"));

    // `clear 1`, then `write N`: written
    start_write_replacing(&mut app);
    assert_eq!(asked_clear(&app).as_deref(), Some("clear 1"));
    answer(&mut app, "clear 1");
    wait_until(&mut app, "the write N question", |a| {
        a.input.open && log_count(a, "Type `write ") == 1
    });
    let word = asked_word(&app);
    answer(&mut app, &word);
    wait_idle(&mut app);
    let r = app.flasher.result.clone().expect("a result");
    assert!(
        r.ok && r.text.starts_with("written:"),
        "{r:?}\n{}",
        log_text(&app)
    );
    assert_eq!(radio_channel(&app, 46).as_deref(), Some("NXDN Keyed"));
}

/// The round-trip fallback in the TUI: the radio runs an upstream build not on the known-good list, so the tab's access
/// is read-only for codeplug, yet `w` goes on (the gates decide). The same gate asks for the word `unknown` on the input
/// line before `write N`; anything else stops it with nothing written.
#[test]
fn tui_unknown_build_asks_unknown_word() {
    use dm32_sim::SimConfig;
    use rf_tui::compat::ReadOnlyReason;
    let (mut app, dir) = sim_app("write-unknown");
    // the simulated radio: upstream, on a build that is on no list, holding the upstream corpus
    app.session = Some(
        rf_tui::flash_cmd::sim_session_cfg("sim", |c| {
            let mut u = SimConfig::upstream().with_codeplug(UP_CORPUS);
            u.version_text = u.version_text.replace("git=dd35ee19", "git=0badc0de");
            u.faults = c.faults;
            u.rom = c.rom;
            u
        })
        .unwrap(),
    );
    app.access = Some(Access::ReadOnly(ReadOnlyReason::NotKnownGood {
        area: rf_tui::compat::Area::Codeplug,
        radio_git: "0badc0de".into(),
        list_updated: "2026-12-17T00:00:00Z".into(),
    }));
    let f = dir.join("up.bin");
    std::fs::write(&f, UP_CORPUS).unwrap();
    let (e, _) = Editor::open_path(EditorSource::File(f), Family::Upstream).unwrap();
    app.editor = Some(e);
    rename_channel(&mut app, "Unknown OK");

    // a wrong word: not written, and no `write N` question
    app.tab = Tab::Codeplug;
    real_ch(&mut app, 'w');
    assert!(
        app.codeplug.write.is_some(),
        "w shows the write's options: {:?}",
        app.codeplug.message
    );
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "the unknown question", |a| a.input.open);
    let log = log_text(&app);
    assert!(log.contains("Type unknown to go on:"), "{log}");
    assert_eq!(
        log_count(&app, "Type `write "),
        0,
        "unknown comes first:\n{log}"
    );
    answer(&mut app, "yes");
    wait_idle(&mut app);
    let r = app.flasher.result.clone().expect("a result");
    assert!(!r.ok, "{r:?}\n{}", log_text(&app));
    assert_eq!(log_count(&app, "Type `write "), 0, "{}", log_text(&app));
    assert_ne!(
        radio_channel_of(&app, Family::Upstream, 1).as_deref(),
        Some("Unknown OK")
    );

    // `unknown`, then `write N`: written
    app.tab = Tab::Codeplug;
    real_ch(&mut app, 'w');
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    wait_until(&mut app, "the unknown question", |a| a.input.open);
    answer(&mut app, "unknown");
    wait_until(&mut app, "the write N question", |a| {
        a.input.open && log_count(a, "Type `write ") == 1
    });
    let word = asked_word(&app);
    answer(&mut app, &word);
    wait_idle(&mut app);
    let r = app.flasher.result.clone().expect("a result");
    assert!(
        r.ok && r.text.starts_with("written:"),
        "{r:?}\n{}",
        log_text(&app)
    );
    assert_eq!(
        radio_channel_of(&app, Family::Upstream, 1).as_deref(),
        Some("Unknown OK")
    );
}

/// The channel `n` name the simulated radio holds, its codeplug read as `family`'s.
fn radio_channel_of(app: &App, family: Family, n: u16) -> Option<String> {
    let s = app.session.as_ref().expect("a sim session");
    dm32_codeplug::model::decode(&Image::from_bytes(&s.handle().image()), family)
        .channels()
        .iter()
        .find(|e| e.channel.number() == n)
        .map(|e| e.channel.name.clone())
}

/// A codeplug file with no sign of either family (plain FM/DMR), opened with no radio of a known family: the tab asks
/// which family to read it with (f / u), and Esc does not open it. A file with one family's signs opens as that
/// family's; with a fork radio identified, a plain file opens as the fork's.
#[test]
fn tui_open_neutral_asks_family() {
    let dir = scratch("open-neutral");
    let mut cp = dm32_codeplug::model::decode(&Image::from_bytes(CORPUS), Family::Fork);
    for n in 22..=26 {
        cp.remove_channel(n).unwrap();
    }
    let neutral = dir.join("neutral.bin");
    std::fs::write(&neutral, dm32_codeplug::model::encode(&cp).unwrap().bytes()).unwrap();
    let up = dir.join("up.bin");
    std::fs::write(&up, UP_CORPUS).unwrap();
    let fork = dir.join("fork.bin");
    std::fs::write(&fork, MODES_CORPUS).unwrap();
    let open = |app: &mut App, p: &Path| {
        app.tab = Tab::Codeplug;
        real_ch(app, 'f');
        pick_path(app, p);
    };

    let mut app = App::new(true, Box::new(NoNet));
    app.data_dir = Some(dir.clone());
    open(&mut app, &neutral);
    assert!(
        matches!(app.codeplug.question, Some(Question::OpenFamily { .. })),
        "{:?}",
        app.codeplug.question
    );
    assert!(app.editor.is_none(), "nothing opened before the answer");
    for (w, h) in [(80, 24), (120, 40)] {
        let all = words(&app, w, h);
        assert!(
            all.contains("no sign of either firmware family"),
            "{w}x{h}:\n{all}"
        );
        assert!(
            all.contains("f fork") && all.contains("u upstream"),
            "{w}x{h}:\n{all}"
        );
    }
    // y is not an answer here
    real_ch(&mut app, 'y');
    assert!(app.editor.is_none());
    assert!(matches!(
        app.codeplug.question,
        Some(Question::OpenFamily { .. })
    ));
    real_ch(&mut app, 'u');
    assert_eq!(app.codeplug.question, None);
    assert_eq!(ed(&app).cp().family(), Family::Upstream);
    assert!(
        words(&app, 120, 40).contains("upstream"),
        "the status line names it"
    );

    // Esc: not opened, the open codeplug kept
    open(&mut app, &neutral);
    assert!(matches!(
        app.codeplug.question,
        Some(Question::OpenFamily { .. })
    ));
    real(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.codeplug.question, None);
    assert_eq!(ed(&app).cp().family(), Family::Upstream);
    assert!(
        app.codeplug
            .message
            .as_deref()
            .is_some_and(|m| m.contains("not opened")),
        "{:?}",
        app.codeplug.message
    );
    // f outside the question is not a family answer: it opens the file picker, and Esc there opens nothing
    real_ch(&mut app, 'f');
    file_picker(&app);
    real(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(
        ed(&app).cp().family(),
        Family::Upstream,
        "f outside the question opens nothing"
    );

    // both families' signs: asked as well
    open(&mut app, &up);
    assert!(matches!(
        app.codeplug.question,
        Some(Question::OpenFamily { .. })
    ));
    assert!(
        words(&app, 120, 40).contains("signs of both"),
        "{}",
        words(&app, 120, 40)
    );
    real_ch(&mut app, 'f');
    assert_eq!(ed(&app).cp().family(), Family::Fork);

    // the fork's signs only: opened as the fork's, nothing asked
    open(&mut app, &fork);
    assert_eq!(app.codeplug.question, None);
    assert_eq!(ed(&app).cp().family(), Family::Fork);

    // a radio whose family cannot be told: a plain file is still asked about
    let mut c = dm32_sim::SimConfig::firmware_dm32();
    c.version_text = c.version_text.replace("features=", "features=BT_PTT,");
    let mut t = dm32_proto::guard::ReadOnlyGuard::new(dm32_sim::SimRadio::new(c));
    app.firmware = Some(
        dm32_proto::identify::identify(&mut t, &dm32_proto::identify::Timing::default()).unwrap(),
    );
    open(&mut app, &neutral);
    assert!(matches!(
        app.codeplug.question,
        Some(Question::OpenFamily { .. })
    ));
    real_ch(&mut app, 'n');
    assert_eq!(ed(&app).cp().family(), Family::Fork, "n opens nothing");

    // a fork radio: a plain file opens as the radio's family
    let (mut app, _) = sim_app("open-neutral-fork");
    open(&mut app, &neutral);
    assert_eq!(app.codeplug.question, None);
    assert_eq!(ed(&app).cp().family(), Family::Fork);
}

/// Review focus 4: a draft made under one family, restored while the radio runs the other: the restored editor keeps
/// the draft's family (current.json records it), and its Write runs the migration check. A draft from before R2 (no
/// family recorded) is the fork's.
#[test]
fn draft_family_kept() {
    let (mut app, dir) = sim_app("draft-family");
    let f = dir.join("up.bin");
    std::fs::write(&f, UP_CORPUS).unwrap();
    let (e, _) = Editor::open_path(EditorSource::File(f), Family::Upstream).unwrap();
    app.editor = Some(e);
    rename_channel(&mut app, "Drafted");
    editor_ui::flush(&mut app);
    drop(app);
    let json = std::fs::read_to_string(drafts(&dir).join("current.json")).unwrap();
    let meta: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(meta["family"], "upstream", "{json}");

    // the next start, on the simulated fork radio
    let start = || {
        let mut app = App::new(true, Box::new(NoNet));
        app.data_dir = Some(dir.clone());
        update(&mut app, Action::Select, &mut sim::connect);
        editor_ui::offer_draft(&mut app);
        real_ch(&mut app, 'y');
        app
    };
    let mut app = start();
    assert_eq!(ed(&app).cp().family(), Family::Upstream);
    assert!(!ed(&app).keys_missing());
    assert_eq!(cell(&app, CsvTable::Channels, 0, "Name"), "Drafted");
    start_write_replacing(&mut app);
    let log = log_text(&app);
    assert!(
        log.contains(
            "migration check: a codeplug made for upstream RadioFoundry, read by the DM32-nxdn-p25 fork"
        ),
        "{log}"
    );
    assert_eq!(asked_clear(&app).as_deref(), Some("clear 1"), "{log}");
    real(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    wait_idle(&mut app);
    drop(app);
}

/// A draft that records no family (made before R2) is not read as the fork's: restoring it asks f/u, as an
/// unknown radio does; either answer restores it as that family, n restores nothing.
#[test]
fn draft_without_family_asks() {
    let (mut app, dir) = sim_app_open("draft-no-family", MODES_CORPUS);
    rename_channel(&mut app, "Drafted");
    editor_ui::flush(&mut app);
    drop(app);
    let json_p = drafts(&dir).join("current.json");
    // a draft from before R2: no family recorded (taken out again before each start: an answer writes it back)
    let strip = || {
        let mut meta: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&json_p).unwrap()).unwrap();
        meta.as_object_mut().unwrap().remove("family");
        std::fs::write(&json_p, meta.to_string()).unwrap();
    };
    let start = || {
        strip();
        let mut app = App::new(true, Box::new(NoNet));
        app.data_dir = Some(dir.clone());
        editor_ui::offer_draft(&mut app);
        real_ch(&mut app, 'y');
        app
    };
    for (key, want) in [('f', Family::Fork), ('u', Family::Upstream)] {
        let mut app = start();
        assert!(app.editor.is_none(), "not restored before the answer");
        assert!(
            matches!(app.codeplug.question, Some(Question::OpenFamily { .. })),
            "{:?}",
            app.codeplug.question
        );
        real_ch(&mut app, key);
        assert_eq!(app.codeplug.question, None);
        assert_eq!(ed(&app).cp().family(), want);
        assert_eq!(cell(&app, CsvTable::Channels, 0, "Name"), "Drafted");
    }
    let mut app = start();
    real_ch(&mut app, 'n');
    assert!(app.editor.is_none());
    assert!(json_p.exists(), "the draft is left on disk");
}

/// The answer to f / u is written back into the draft's `current.json`, so a quit before any edit does not ask again
/// at the next start.
#[test]
fn draft_family_answer_written_back() {
    let (mut app, dir) = sim_app_open("draft-family-back", MODES_CORPUS);
    rename_channel(&mut app, "Drafted");
    editor_ui::flush(&mut app);
    drop(app);
    let json_p = drafts(&dir).join("current.json");
    let mut meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&json_p).unwrap()).unwrap();
    meta.as_object_mut().unwrap().remove("family");
    std::fs::write(&json_p, meta.to_string()).unwrap();
    let start = || {
        let mut app = App::new(true, Box::new(NoNet));
        app.data_dir = Some(dir.clone());
        editor_ui::offer_draft(&mut app);
        real_ch(&mut app, 'y');
        app
    };
    let mut app = start();
    real_ch(&mut app, 'u');
    assert_eq!(ed(&app).cp().family(), Family::Upstream);
    drop(app);
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&json_p).unwrap()).unwrap();
    assert_eq!(meta["family"], "upstream", "{meta}");
    // the next start restores it as upstream without asking
    let app = start();
    assert_eq!(app.codeplug.question, None);
    assert_eq!(ed(&app).cp().family(), Family::Upstream);
    assert_eq!(cell(&app, CsvTable::Channels, 0, "Name"), "Drafted");
}

/// Upstream's corpus without its two fork-marked records (channel 52, keyring key 3): upstream's signs only, its NXDN
/// scrambler channel 46 a class (a) hit (U2) on a fork radio.
fn upstream_only() -> Vec<u8> {
    let mut cp = dm32_codeplug::model::decode(&Image::from_bytes(UP_CORPUS), Family::Fork);
    cp.remove_channel(52).unwrap();
    while !cp.keyring().keys().is_empty() {
        cp.remove_key(0).unwrap();
    }
    let img = dm32_codeplug::model::encode(&cp).unwrap();
    assert!(matches!(
        dm32_codeplug::family::image_family(&img),
        dm32_codeplug::family::ImageFamily::Upstream { .. }
    ));
    img.bytes().to_vec()
}

/// Ruling R21 in the TUI: a model read as the fork's (as from a fork radio) whose image carries upstream's signs goes
/// with `--family fork`, and the write still runs the migration check: U2, `clear 1` asked.
#[test]
fn tui_write_checks_the_markers_not_the_model_family() {
    let (mut app, dir) = sim_app("write-markers");
    let f = dir.join("up-only.bin");
    std::fs::write(&f, upstream_only()).unwrap();
    let (e, _) = Editor::open_path(EditorSource::File(f), Family::Fork).unwrap();
    app.editor = Some(e);
    start_write_replacing(&mut app);
    let log = log_text(&app);
    assert!(log.contains("--family fork"), "{log}");
    assert!(log.contains("U2 channel 46 \"NXDN Keyed\""), "{log}");
    assert_eq!(asked_clear(&app).as_deref(), Some("clear 1"), "{log}");
    real(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    wait_idle(&mut app);
    assert_ne!(radio_channel(&app, 46).as_deref(), Some("NXDN Keyed"));
}

/// A sim app whose radio's family cannot be told (both families' feature tokens), identified, its radio holding the
/// corpus.
fn unknown_sim_app(name: &str) -> (App, PathBuf) {
    let dir = scratch(name);
    let mut app = App::new(true, Box::new(NoNet));
    app.data_dir = Some(dir.clone());
    let s = rf_tui::flash_cmd::sim_session_cfg("sim", |c| {
        let mut c = c.with_codeplug(CORPUS);
        c.version_text = c.version_text.replace("features=", "features=BT_PTT,");
        c
    })
    .unwrap();
    let fw = s.identify().unwrap();
    app.access = Some(rf_tui::compat::access_for_area(
        &fw,
        rf_tui::compat::Area::Codeplug,
        &app.known_good,
    ));
    app.firmware = Some(fw);
    app.port = Some(sim::SIM_PORT.into());
    app.session = Some(s);
    app.tab = Tab::Codeplug;
    (app, dir)
}

/// Ruling R20: `o radio` on a radio whose family cannot be told reads the codeplug, then asks which family to read it
/// with; n and Esc open nothing; f opens it.
#[test]
fn tui_open_radio_unknown_family_asks() {
    let (mut app, _dir) = unknown_sim_app("open-unknown");
    assert!(matches!(app.access, Some(Access::ReadOnly(_))));
    for no in [KeyCode::Char('n'), KeyCode::Esc, KeyCode::Char('f')] {
        real_ch(&mut app, 'o');
        wait_idle(&mut app);
        app.tab = Tab::Codeplug;
        let Some(Question::OpenFamily { source, why }) = app.codeplug.question.clone() else {
            panic!(
                "no family question: {:?}\n{}",
                app.codeplug.question,
                log_text(&app)
            )
        };
        assert!(matches!(source, EditorSource::Radio { .. }), "{source:?}");
        assert!(why.contains("cannot tell which firmware family"), "{why}");
        real(&mut app, no, KeyModifiers::NONE);
        assert_eq!(app.codeplug.question, None);
        if no == KeyCode::Char('f') {
            assert_eq!(ed(&app).cp().family(), Family::Fork);
            assert!(matches!(ed(&app).source(), EditorSource::Radio { .. }));
        } else {
            assert!(app.editor.is_none(), "{no:?} opens nothing");
        }
    }
}

/// A radio read that ends while a question waits keeps the question: the read is saved, not opened.
#[test]
fn radio_read_keeps_a_pending_question() {
    let (mut app, _dir) = sim_app_open("read-question", CORPUS);
    real_ch(&mut app, 'o');
    assert!(app.op.is_some(), "{:?}", app.codeplug.message);
    app.codeplug.question = Some(Question::Renumber(CsvTable::Zones));
    wait_idle(&mut app);
    assert_eq!(
        app.codeplug.question,
        Some(Question::Renumber(CsvTable::Zones))
    );
    assert!(
        matches!(ed(&app).source(), EditorSource::File(_)),
        "the open codeplug kept"
    );
    assert!(
        app.codeplug
            .message
            .as_deref()
            .is_some_and(|m| m.contains("not opened: answer the question")),
        "{:?}",
        app.codeplug.message
    );
}

// ---- stage 8a2 Task 4: the member picker, driven by keys only ----

fn zone_members(app: &App, row: usize) -> Vec<Member> {
    ed(app).cp().zone_members(row).expect("the zone")
}

fn rx_members(app: &App, row: usize) -> Vec<Member> {
    let cp = ed(app).cp();
    cp.rx_members(cp.rx_lists()[row].number())
        .expect("the RX list")
}

/// The lowest number of `numbers` that `members` does not hold: the picker's first available entry.
fn first_free(numbers: impl Iterator<Item = u16>, members: &[Member]) -> u16 {
    let held = |n: u16| {
        members
            .iter()
            .any(|m| matches!(m, Member::Record(x) | Member::Kept(x) if *x == n))
    };
    let mut free: Vec<u16> = numbers.filter(|n| !held(*n)).collect();
    free.sort();
    free[0]
}

/// Open the picker on `t`'s record `row` (its members field, Enter).
fn open_picker(app: &mut App, t: CsvTable, row: usize) {
    open_record(app, t, row);
    let header = if t == CsvTable::Zones {
        "Channels"
    } else {
        "Contacts"
    };
    go_to_field(app, t, header);
    key(app, KeyCode::Enter);
    assert!(app.codeplug.picker.is_some(), "Enter opens the picker");
    assert!(!app.codeplug.editing(), "not the text edit");
}

#[test]
fn enter_on_zone_members_opens_picker() {
    let (mut app, _) = app("picker-open");
    let t = CsvTable::Zones;
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "Channels");
    let all = words(&app, 120, 40);
    assert!(
        all.contains("Enter pick members") && all.contains("e edit as text"),
        "the form's help line names both on a members field: {all}"
    );
    key(&mut app, KeyCode::Enter);
    assert!(app.codeplug.picker.is_some());
    let all = words(&app, 120, 40);
    assert!(all.contains("Zone \"Local FM\" members"), "{all}");
    assert!(all.contains("Available"), "{all}");
    let n = zone_members(&app, 0).len();
    assert!(all.contains(&format!("In the zone {n}/80")), "{all}");
    assert!(all.contains("Space add/remove"), "{all}");
}

#[test]
fn picker_add_save_updates_zone() {
    let (mut app, _) = app("picker-add");
    let t = CsvTable::Zones;
    let before = zone_members(&app, 0);
    let cp = ed(&app).cp();
    let n = first_free(cp.channels().iter().map(|e| e.channel.number()), &before);
    let name = cp
        .channels()
        .iter()
        .find(|e| e.channel.number() == n)
        .unwrap()
        .channel
        .name
        .clone();
    open_picker(&mut app, t, 0);
    assert!(
        words(&app, 120, 40).contains(&format!("> {n} {name}")),
        "the first available is under the cursor"
    );
    ch(&mut app, ' ');
    let all = words(&app, 120, 40);
    assert!(
        all.contains(&format!("In the zone {}/80", before.len() + 1)),
        "{all}"
    );
    assert_eq!(zone_members(&app, 0), before, "nothing saved before Enter");
    key(&mut app, KeyCode::Enter);
    assert!(app.codeplug.picker.is_none(), "Enter saves and closes");
    let after = zone_members(&app, 0);
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(after.last(), Some(&Member::Record(n)), "added at the end");
    assert!(ed(&app).dirty());
    assert!(
        cell(&app, t, 0, "Channels").ends_with(&format!("|{name}")),
        "the form shows it"
    );
    assert!(words(&app, 120, 40).contains(&format!("|{name}")));
    // one undo step restores the old list
    ch(&mut app, 'u');
    assert_eq!(zone_members(&app, 0), before);
    assert!(words(&app, 120, 40).contains("undone"));
}

#[test]
fn picker_esc_cancels() {
    let (mut app, _) = app("picker-esc");
    let t = CsvTable::Zones;
    let before = zone_members(&app, 0);
    let dirty = ed(&app).dirty();
    let rev = ed(&app).revision();
    open_picker(&mut app, t, 0);
    ch(&mut app, ' ');
    key(&mut app, KeyCode::Tab);
    ch(&mut app, ' ');
    key(&mut app, KeyCode::Esc);
    assert!(app.codeplug.picker.is_none(), "Esc closes the picker");
    assert_eq!(zone_members(&app, 0), before);
    assert_eq!(ed(&app).dirty(), dirty);
    assert_eq!(ed(&app).revision(), rev);
    let all = words(&app, 120, 40);
    assert!(!all.contains("In the zone"), "{all}");
    assert!(all.contains("members unchanged"), "{all}");
}

#[test]
fn picker_q_does_not_quit() {
    let (mut app, _) = app("picker-q");
    open_picker(&mut app, CsvTable::Zones, 0);
    ch(&mut app, 'q');
    key(&mut app, KeyCode::Tab);
    ch(&mut app, 'o');
    assert!(!app.quit);
    assert_eq!(app.tab, Tab::Codeplug, "Tab switched the picker's side");
    assert!(app.codeplug.picker.is_some(), "the picker stays open");
    assert!(app.codeplug.question.is_none());
    assert!(!app.codeplug.editing(), "o did not start an open");
    let all = words(&app, 120, 40);
    assert!(all.contains("members"), "{all}");
}

#[test]
fn e_edits_members_as_text() {
    let (mut app, _) = app("picker-e");
    let t = CsvTable::Zones;
    let before = cell(&app, t, 0, "Channels");
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "Channels");
    ch(&mut app, 'e');
    assert!(app.codeplug.editing(), "e opens the text edit");
    assert!(app.codeplug.picker.is_none());
    assert_eq!(app.input.text, before, "pre-filled");
    assert!(words(&app, 120, 40).contains(&format!("> {before}_")));
    type_text(&mut app, "|DMR TS1");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.codeplug.message, None);
    assert_eq!(cell(&app, t, 0, "Channels"), format!("{before}|DMR TS1"));
    assert!(words(&app, 120, 40).contains("|DMR TS1"));
}

#[test]
fn rx_list_picker_uses_contacts() {
    let (mut app, _) = app("picker-rx");
    let t = CsvTable::RxLists;
    let before = rx_members(&app, 0);
    let cp = ed(&app).cp();
    let n = first_free(cp.contacts().iter().map(|c| c.number()), &before);
    let name = cp
        .contacts()
        .iter()
        .find(|c| c.number() == n)
        .unwrap()
        .name
        .clone();
    let list = cell(&app, t, 0, "Name");
    open_picker(&mut app, t, 0);
    let all = words(&app, 120, 40);
    assert!(
        all.contains(&format!("RX list \"{list}\" members")),
        "{all}"
    );
    assert!(
        all.contains(&format!("In the list {}/32", before.len())),
        "{all}"
    );
    assert!(all.contains(&format!("> {n} {name}")), "{all}");
    ch(&mut app, ' ');
    key(&mut app, KeyCode::Enter);
    assert!(app.codeplug.picker.is_none());
    let after = rx_members(&app, 0);
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(after.last(), Some(&Member::Record(n)));
    assert!(words(&app, 120, 40).contains(&name));
}

#[test]
fn picker_opens_with_empty_pool() {
    let (mut app, _) = app("picker-empty");
    // delete every contact, by keys
    open_item(&mut app, Item::Table(CsvTable::Contacts));
    let mut guard = 0;
    while rows(ed(&app).cp(), CsvTable::Contacts) > 0 {
        ch(&mut app, 'x');
        ch(&mut app, 'y');
        guard += 1;
        assert!(guard < 1000, "contacts not deleted");
    }
    assert!(rows(ed(&app).cp(), CsvTable::RxLists) > 0);
    let t = CsvTable::RxLists;
    open_picker(&mut app, t, 0);
    let before = rx_members(&app, 0);
    ch(&mut app, ' ');
    assert_eq!(app.codeplug.message, None, "nothing to add, nothing said");
    let all = words(&app, 120, 40);
    assert!(all.contains("Available"), "{all}");
    assert!(
        all.contains(&format!("In the list {}/32", before.len())),
        "{all}"
    );
    key(&mut app, KeyCode::Enter);
    assert!(app.codeplug.picker.is_none(), "saved and closed");
    assert_eq!(rx_members(&app, 0), before);
    let all = words(&app, 120, 40);
    assert!(!all.contains("error:"), "{all}");
}

#[test]
fn picker_full_shows_status() {
    let (mut app, _) = app("picker-full");
    // enough channels for a full zone, added by keys
    open_item(&mut app, Item::Table(CsvTable::Channels));
    let mut guard = 0;
    while rows(ed(&app).cp(), CsvTable::Channels) < 90 {
        ch(&mut app, 'a');
        guard += 1;
        assert!(
            guard < 200,
            "channels not added: {:?}",
            app.codeplug.message
        );
    }
    let t = CsvTable::Zones;
    open_picker(&mut app, t, 0);
    let held = zone_members(&app, 0).len();
    for _ in held..80 {
        ch(&mut app, ' ');
    }
    assert!(words(&app, 120, 40).contains("In the zone 80/80"));
    assert_eq!(app.codeplug.message, None);
    ch(&mut app, ' ');
    let all = words(&app, 120, 40);
    assert!(all.contains("the zone is full (80)"), "{all}");
    assert!(all.contains("In the zone 80/80"), "{all}");
    assert!(app.codeplug.picker.is_some(), "the picker stays open");
    key(&mut app, KeyCode::Enter);
    assert_eq!(zone_members(&app, 0).len(), 80);
}

#[test]
fn picker_filter_and_move() {
    let (mut app, _) = app("picker-filter");
    let t = CsvTable::Zones;
    let before = zone_members(&app, 0);
    assert!(before.len() >= 2, "a zone with two members");
    open_picker(&mut app, t, 0);
    // a filter that matches nothing: the left column is empty, q is typed, not quit
    ch(&mut app, '/');
    type_text(&mut app, "zzq");
    assert!(!app.quit);
    let all = words(&app, 120, 40);
    assert!(all.contains("Available (filter: zzq"), "{all}");
    key(&mut app, KeyCode::Esc);
    assert!(app.codeplug.picker.is_some(), "Esc in the filter clears it");
    let all = words(&app, 120, 40);
    assert!(!all.contains("(filter:"), "{all}");
    // move the second member to the top
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Down);
    ch(&mut app, '[');
    key(&mut app, KeyCode::Enter);
    let after = zone_members(&app, 0);
    assert_eq!(after[0], before[1]);
    assert_eq!(after[1], before[0]);
    assert_eq!(after[2..], before[2..]);
}

/// Ctrl-C over unsaved edits while the picker is open: the quit question takes the keys, not the picker.
#[test]
fn picker_ctrl_c_asks_quit() {
    let (mut app, _) = app("picker-ctrl-c");
    open_picker(&mut app, CsvTable::Zones, 0);
    ch(&mut app, ' ');
    key(&mut app, KeyCode::Enter);
    assert!(ed(&app).dirty());
    let saved = zone_members(&app, 0);
    open_picker(&mut app, CsvTable::Zones, 0);
    ch(&mut app, ' ');
    ctrl(&mut app, 'c');
    assert_eq!(app.codeplug.question, Some(Question::Quit));
    assert!(app.codeplug.picker.is_none(), "the picker is closed");
    assert!(words(&app, 120, 40).contains("Quit with unsaved edits?"));
    ch(&mut app, 'n');
    assert!(!app.quit);
    assert!(words(&app, 120, 40).contains("not quitting"));
    assert_eq!(
        zone_members(&app, 0),
        saved,
        "the picker's unsaved add dropped"
    );
}

/// The corpus with a channel number no channel holds kept dangling at the end of zone 0, as an image (the radio stores
/// members as numbers, so it survives the encode), and that number.
fn corpus_with_dangling_member() -> (Image, u16) {
    use dm32_codeplug::raw;
    use dm32_codeplug::records::Channel;
    let mut cp = dm32_codeplug::model::decode(&Image::from_bytes(CORPUS), Family::Fork);
    let n = cp.add_channel(Channel::new_js()).unwrap();
    cp.remove_channel(n).unwrap();
    let t = raw::tables(&mut cp);
    let z = &mut t.zones[0];
    let at = z.channels().len();
    raw::zone_channels_mut(z).push(n);
    let marks = raw::zone_dangling_mut(z);
    marks.resize(at, false);
    marks.push(true);
    (cp.encode_in_place().expect("encodes"), n)
}

/// Final review T4 (a): the picker shows a dangling member as `missing #n (kept)`, and a save (with another change)
/// keeps it, every step a key press.
#[test]
fn picker_shows_and_keeps_a_dangling_member() {
    let (img, n) = corpus_with_dangling_member();
    let (mut app, _) = app_on("picker-dangling", img);
    let t = CsvTable::Zones;
    let before = zone_members(&app, 0);
    assert_eq!(before.last(), Some(&Member::Kept(n)), "opened dangling");
    open_picker(&mut app, t, 0);
    let all = words(&app, 120, 40);
    assert!(all.contains(&format!("missing #{n} (kept)")), "{all}");
    // add the first available channel (left side, Space), then save with Enter
    ch(&mut app, ' ');
    key(&mut app, KeyCode::Enter);
    assert!(app.codeplug.picker.is_none(), "Enter saves and closes");
    let after = zone_members(&app, 0);
    assert_eq!(after.len(), before.len() + 1);
    assert!(
        after.contains(&Member::Kept(n)),
        "the dangling member is kept"
    );
    assert!(ed(&app).dirty());
    // and it is still shown so when the picker opens again
    open_picker(&mut app, t, 0);
    let all = words(&app, 120, 40);
    assert!(all.contains(&format!("missing #{n} (kept)")), "{all}");
    key(&mut app, KeyCode::Esc);
}

/// Final review T4 (b): Space on the right removes the selected member, Enter saves it into the model, `u` undoes it;
/// every step a key press.
#[test]
fn picker_remove_save_and_undo() {
    let (mut app, _) = app("picker-remove");
    let t = CsvTable::Zones;
    let before = zone_members(&app, 0);
    let first = cell(&app, t, 0, "Channels")
        .split('|')
        .next()
        .unwrap()
        .to_string();
    open_picker(&mut app, t, 0);
    key(&mut app, KeyCode::Tab);
    ch(&mut app, ' ');
    let all = words(&app, 120, 40);
    assert!(
        all.contains(&format!("In the zone {}/80", before.len() - 1)),
        "{all}"
    );
    assert_eq!(zone_members(&app, 0), before, "nothing saved before Enter");
    key(&mut app, KeyCode::Enter);
    assert!(app.codeplug.picker.is_none(), "Enter saves and closes");
    let after = zone_members(&app, 0);
    assert_eq!(after.as_slice(), &before[1..], "the first member is gone");
    assert!(ed(&app).dirty());
    assert!(
        !cell(&app, t, 0, "Channels").split('|').any(|m| m == first),
        "the form no longer lists {first}"
    );
    ch(&mut app, 'u');
    assert_eq!(zone_members(&app, 0), before);
    assert!(words(&app, 120, 40).contains("undone"));
}

/// Ruling F-a in the TUI: on a codeplug whose settings area cannot be read, typing NXDN into a channel's Mode is
/// refused with the plain reason, and the model is unchanged.
#[test]
fn mode_needing_an_unreadable_area_is_refused_on_screen() {
    let mut img = Image::from_bytes(MODES_CORPUS);
    img.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE].fill(0);
    let (mut app, _) = app_on("mode-bad-area", img);
    let t = CsvTable::Channels;
    let before = cell(&app, t, 0, "Mode");
    assert_eq!(before, "FM");
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "Mode");
    edit_field(&mut app, "NXDN");
    let msg = app.codeplug.message.clone().unwrap_or_default();
    assert!(msg.contains("settings area can't be read"), "{msg}");
    assert_eq!(cell(&app, t, 0, "Mode"), before);
    assert!(!ed(&app).dirty());
    let all = words(&app, 160, 40);
    assert!(all.contains("settings area can't be read"), "{all}");
    key(&mut app, KeyCode::Esc);
}

/// As above for an area newer firmware wrote: the NXDN Mode edit is refused on screen, saying why.
#[test]
fn mode_needing_a_newer_area_is_refused_on_screen() {
    let mut img = Image::from_bytes(MODES_CORPUS);
    let sector = &mut img.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE];
    sector.fill(0);
    sector[..4].copy_from_slice(b"RFKV");
    sector[4] = dm32_codeplug::kv::KV_VERSION + 1;
    let (mut app, _) = app_on("mode-newer-area", img);
    let t = CsvTable::Channels;
    let before = cell(&app, t, 0, "Mode");
    open_record(&mut app, t, 0);
    go_to_field(&mut app, t, "Mode");
    edit_field(&mut app, "NXDN");
    let msg = app.codeplug.message.clone().unwrap_or_default();
    assert!(msg.contains("newer firmware than this app knows"), "{msg}");
    assert_eq!(cell(&app, t, 0, "Mode"), before);
    assert!(!ed(&app).dirty());
    key(&mut app, KeyCode::Esc);
}

// --- editor-open Task 3: `o` finds the radio, `f` the file picker ---

/// A sim app with a scratch data dir on the Codeplug tab, no port picked, no codeplug open.
fn sim_app_unpicked(name: &str) -> (App, PathBuf) {
    let dir = scratch(name);
    let mut app = App::new(true, Box::new(NoNet));
    app.data_dir = Some(dir.clone());
    app.tab = Tab::Codeplug;
    (app, dir)
}

/// A real-port (not sim) app with a scratch data dir on the Codeplug tab, its ports from `ports`.
fn port_app(name: &str, ports: fn() -> Vec<dm32_proto::ports::PortInfo>) -> (App, PathBuf) {
    let dir = scratch(name);
    let mut app = App::new(false, Box::new(NoNet));
    app.port_source = ports;
    app.data_dir = Some(dir.clone());
    app.tab = Tab::Codeplug;
    (app, dir)
}

/// The open picker's note (empty when none).
fn picker_note(app: &App) -> String {
    file_picker(app).note().unwrap_or_default().to_string()
}

fn is_find_radio(app: &App) -> bool {
    app.op
        .as_ref()
        .is_some_and(|r| matches!(r.job, Job::FindRadio { .. }))
}

fn is_codeplug_read(app: &App) -> bool {
    app.op
        .as_ref()
        .is_some_and(|r| matches!(r.job, Job::Codeplug(editor_ui::CodeplugJob::Read { .. })))
}

#[test]
fn o_with_no_port_finds_the_sim_radio_and_reads() {
    let (mut app, dir) = sim_app_unpicked("o-finds");
    real_ch(&mut app, 'o');
    assert!(
        is_find_radio(&app),
        "o searches: {:?}",
        app.codeplug.message
    );
    wait_until(&mut app, "the search's end", |a| !is_find_radio(a));
    assert!(
        log_text(&app).contains(&format!("looking for a radio on {}", sim::SIM_PORT)),
        "{}",
        log_text(&app)
    );
    wait_idle(&mut app);
    assert_eq!(app.port.as_deref(), Some(sim::SIM_PORT));
    assert_eq!(app.access, Some(Access::ReadWrite));
    let e = app
        .editor
        .as_ref()
        .unwrap_or_else(|| panic!("opened: {:?}\n{}", app.codeplug.message, log_text(&app)));
    assert!(
        matches!(e.source(), EditorSource::Radio { .. }),
        "{:?}",
        e.source()
    );
    assert_eq!(files_ending(&codeplugs(&dir), "-from-radio.bin").len(), 1);
    assert!(app.modal.is_none());
}

#[test]
fn o_with_picked_readable_port_reads_without_search() {
    let (mut app, _dir) = sim_app("o-picked");
    real_ch(&mut app, 'o');
    assert!(
        is_codeplug_read(&app),
        "the read starts at once: {:?}",
        app.codeplug.message
    );
    wait_idle(&mut app);
    assert!(
        !log_text(&app).contains("looking for a radio"),
        "{}",
        log_text(&app)
    );
    assert!(app.editor.is_some(), "{:?}", app.codeplug.message);
}

#[test]
fn o_with_picked_unreadable_port_says_why_and_opens_picker() {
    let (mut app, _dir) = sim_app("o-unreadable");
    app.firmware = Some(dm32_proto::identify::Firmware::Stock {
        model: "DM-32UV".into(),
    });
    real_ch(&mut app, 'o');
    assert!(app.op.is_none(), "nothing read, nothing searched");
    let m = app.codeplug.message.clone().unwrap_or_default();
    assert!(m.contains("can't be read") && m.contains("press f"), "{m}");
    assert!(m.contains(sim::SIM_PORT), "{m}");
    assert!(picker_note(&app).contains("can't be read"));
    assert_eq!(app.port.as_deref(), Some(sim::SIM_PORT), "the port is kept");
}

fn ftdi_only() -> Vec<dm32_proto::ports::PortInfo> {
    vec![dm32_proto::ports::PortInfo {
        path: "/dev/ttyFAKE0".into(),
        vid: Some(0x0403),
        pid: Some(0x6001),
        product: Some("FT232R".into()),
        likely_cable: true,
    }]
}

#[test]
fn o_with_no_radio_opens_picker_with_note() {
    let (mut app, _dir) = port_app("o-no-radio", ftdi_only);
    real_ch(&mut app, 'o');
    wait_until(&mut app, "the search's end", |a| a.op.is_none());
    let note = picker_note(&app);
    assert!(note.contains("no DM-32 cable found"), "{note}");
    assert!(note.contains("/dev/ttyFAKE0"), "{note}");
    assert!(
        !log_text(&app).contains("looking for a radio on /dev/ttyFAKE0"),
        "an FTDI port is never probed"
    );
    assert_eq!(app.port, None);
    let all = words(&app, 120, 40);
    assert!(all.contains("no DM-32 cable found"), "{all}");
}

/// A CH340 path that is not there (opening it fails before any byte is sent).
const GONE_CABLE: &str = "/nonexistent/rf-tui-test/cu.wchusbserial-gone";

fn gone_ch340() -> Vec<dm32_proto::ports::PortInfo> {
    vec![dm32_proto::ports::PortInfo {
        path: GONE_CABLE.into(),
        vid: Some(0x1a86),
        pid: Some(0x7523),
        product: None,
        likely_cable: true,
    }]
}

#[test]
fn o_with_unreachable_cable_lists_reason() {
    let (mut app, _dir) = port_app("o-gone", gone_ch340);
    real_ch(&mut app, 'o');
    wait_until(&mut app, "the search's end", |a| a.op.is_none());
    assert!(
        log_text(&app).contains(&format!("looking for a radio on {GONE_CABLE}")),
        "{}",
        log_text(&app)
    );
    let note = picker_note(&app);
    assert!(note.contains(&format!("{GONE_CABLE}: ")), "{note}");
    let why = rf_tui::app::connect_port(GONE_CABLE).unwrap_err();
    assert!(note.contains(&why), "{note} / {why}");
    assert_eq!(app.port, None);
}

#[test]
fn two_radios_ask_which() {
    let (mut app, _dir) = sim_app_unpicked("two-radios");
    let fw = sim::connect(sim::SIM_PORT).unwrap();
    let found = rf_tui::radio_search::Found {
        radios: vec![
            rf_tui::radio_search::Candidate {
                port: sim::SIM_PORT.into(),
                firmware: fw.clone(),
            },
            rf_tui::radio_search::Candidate {
                port: "sim:second".into(),
                firmware: fw,
            },
        ],
        ..Default::default()
    };
    app.finish_find_radio(found);
    let Some(Modal::Radio { target, .. }) = &app.modal else {
        panic!("no which-radio list: {:?}", app.codeplug.message)
    };
    assert_eq!(*target, PickTarget::EditorOpen);
    let all = words(&app, 80, 24);
    assert!(all.contains("sim:second"), "{all}");
    assert_eq!(app.port, None, "nothing picked before Enter");
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    assert_eq!(app.port.as_deref(), Some(sim::SIM_PORT));
    assert_eq!(app.access, Some(Access::ReadWrite));
    assert!(is_codeplug_read(&app), "{:?}", app.codeplug.message);
    wait_idle(&mut app);
    assert!(app.editor.is_some(), "{:?}", app.codeplug.message);
}

/// A pasted path (or a dropped file) is the file picker's typed path, quotes and the newline dropped; the
/// which-radio list ignores a paste.
#[test]
fn paste_goes_to_the_file_picker_not_the_radio_list() {
    let (mut app, dir) = sim_app("paste-picker");
    std::fs::create_dir_all(codeplugs(&dir)).unwrap();
    let f = dir.join("dropped one.bin");
    std::fs::write(&f, CORPUS).unwrap();
    real_ch(&mut app, 'f');
    app.paste(&format!("\"{}\"\n", f.display()));
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.modal.is_none(), "{:?}", app.codeplug.message);
    wait_idle(&mut app);
    assert!(app.editor.is_some(), "{:?}", app.codeplug.message);

    let (mut app, _dir) = sim_app_unpicked("paste-radio-list");
    let fw = sim::connect(sim::SIM_PORT).unwrap();
    let cand = |port: &str| rf_tui::radio_search::Candidate {
        port: port.into(),
        firmware: fw.clone(),
    };
    app.finish_find_radio(rf_tui::radio_search::Found {
        radios: vec![cand(sim::SIM_PORT), cand("sim:second")],
        ..Default::default()
    });
    assert!(matches!(app.modal, Some(Modal::Radio { .. })));
    app.paste("sim:second\n");
    assert!(matches!(app.modal, Some(Modal::Radio { .. })));
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        app.port.as_deref(),
        Some(sim::SIM_PORT),
        "the paste changed nothing"
    );
}

#[test]
fn f_opens_picker_even_with_radio_and_choosing_opens_file() {
    let (mut app, dir) = sim_app("f-picker");
    std::fs::create_dir_all(codeplugs(&dir)).unwrap();
    let f = codeplugs(&dir).join("20261216T120000Z-from-radio.bin");
    std::fs::write(&f, CORPUS).unwrap();
    std::fs::write(codeplugs(&dir).join("notes.txt"), "not a codeplug").unwrap();
    real_ch(&mut app, 'f');
    assert!(app.op.is_none(), "f reads nothing");
    let p = file_picker(&app);
    assert_eq!(p.dir(), codeplugs(&dir));
    let rows = p.rows().join("\n");
    assert!(
        rows.contains("from radio") && rows.contains("20261216T120000Z-from-radio.bin"),
        "{rows}"
    );
    assert!(!rows.contains("notes.txt"), "{rows}");
    for s in ["backups (by radio)", "unsorted backups", "home"] {
        assert!(rows.contains(s), "{rows}");
    }
    let all = words(&app, 80, 24);
    assert!(all.contains("Open a codeplug"), "{all}");
    // the file is the last row
    real(&mut app, KeyCode::End, KeyModifiers::NONE);
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    let canon = std::fs::canonicalize(&f).unwrap();
    assert_eq!(
        ed(&app).source(),
        &EditorSource::File(canon),
        "{:?}",
        app.codeplug.message
    );
}

#[test]
fn dirty_asks_before_search() {
    let (mut app, _dir) = app("dirty-search");
    rename_channel(&mut app, "Unsaved");
    real_ch(&mut app, 'o');
    assert_eq!(
        app.codeplug.question,
        Some(Question::OpenDirty(OpenFrom::Radio))
    );
    assert!(app.op.is_none(), "no search before the answer");
    assert!(app.modal.is_none());
    real_ch(&mut app, 'n');
    assert!(app.op.is_none());
    assert_eq!(cell(&app, CsvTable::Channels, 0, "Name"), "Unsaved");
    // y: the search, then the read in place of the edits
    real_ch(&mut app, 'o');
    real_ch(&mut app, 'y');
    assert!(is_find_radio(&app), "{:?}", app.codeplug.message);
    wait_idle(&mut app);
    assert!(
        matches!(ed(&app).source(), EditorSource::Radio { .. }),
        "{:?}",
        app.codeplug.message
    );
}

#[test]
fn o_while_searching_is_busy() {
    let (mut app, dir) = sim_app_unpicked("o-busy");
    real_ch(&mut app, 'o');
    assert!(is_find_radio(&app));
    real_ch(&mut app, 'o');
    assert_eq!(app.codeplug.message.as_deref(), Some(editor_ui::SEARCHING));
    real_ch(&mut app, 'f');
    assert_eq!(app.codeplug.message.as_deref(), Some(editor_ui::SEARCHING));
    assert!(app.modal.is_none());
    wait_idle(&mut app);
    let tried = log_text(&app).matches("looking for a radio on").count();
    assert_eq!(tried, 1, "one search: {}", log_text(&app));
    assert_eq!(files_ending(&codeplugs(&dir), "-from-radio.bin").len(), 1);
}

/// An edit made while the search runs: what it finds is not read over it.
#[test]
fn edit_during_search_opens_nothing() {
    let (mut app, _dir) = app("edit-during-search");
    real_ch(&mut app, 'o');
    assert!(is_find_radio(&app));
    rename_channel(&mut app, "Meanwhile");
    wait_idle(&mut app);
    assert_eq!(cell(&app, CsvTable::Channels, 0, "Name"), "Meanwhile");
    assert!(app.modal.is_none());
    let m = app.codeplug.message.clone().unwrap_or_default();
    assert!(m.contains("edited while a radio was looked for"), "{m}");
}

#[test]
fn uid_folders_masked_in_picker() {
    let (mut app, dir) = sim_app("uid-masked");
    std::fs::create_dir_all(dir.join("sim/radios/11111111-22222222-3333ABCD")).unwrap();
    std::fs::create_dir_all(dir.join("sim/radios/not-a-uid")).unwrap();
    real_ch(&mut app, 'f');
    // "backups (by radio)" is the first row
    real(&mut app, KeyCode::Home, KeyModifiers::NONE);
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let p = file_picker(&app);
    assert_eq!(p.dir(), dir.join("sim/radios"));
    let rows = p.rows().join("\n");
    assert!(rows.contains("...ABCD/"), "{rows}");
    assert!(rows.contains("not-a-uid/"), "{rows}");
    assert!(!rows.contains("3333ABCD"), "{rows}");
    for (w, h) in [(80, 24), (160, 50)] {
        let all = screen(&app, w, h).join("\n");
        assert!(all.contains("...ABCD"), "{all}");
        assert!(!all.contains("3333ABCD"), "{all}");
    }
}

/// Inside a chip UID folder the picker's head line, its rows and its notes all still show `...ABCD`, and Enter
/// opens the real folder.
#[test]
fn inside_a_uid_folder_no_full_uid_is_on_screen() {
    let (mut app, dir) = sim_app("uid-inside");
    let uid = dir.join("sim/radios/11111111-22222222-3333ABCD");
    std::fs::create_dir_all(&uid).unwrap();
    real_ch(&mut app, 'f');
    real(&mut app, KeyCode::Home, KeyModifiers::NONE);
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let at = file_picker(&app)
        .rows()
        .iter()
        .position(|r| r.contains("...ABCD/"))
        .expect("the masked row");
    for _ in 0..at {
        real(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(file_picker(&app).dir(), uid, "the real path is unmasked");
    // a path typed into a folder it cannot open: the note names it masked
    for c in format!("{}/nope", uid.display()).chars() {
        real_ch(&mut app, c);
    }
    real(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    for (w, h) in [(80, 24), (160, 50)] {
        let all = screen(&app, w, h).join("\n");
        assert!(all.contains("...ABCD"), "{all}");
        assert!(
            !all.contains("3333ABCD") && !all.contains("11111111"),
            "{all}"
        );
    }
}

/// The picker and the which-radio list are drawn over the tab at the smallest size the app draws, and over another
/// tab than the Codeplug tab.
#[test]
fn modals_draw_at_the_smallest_size() {
    let (mut app, _dir) = sim_app("modal-small");
    real_ch(&mut app, 'f');
    let all = words(&app, ui::MIN_WIDTH, ui::MIN_HEIGHT);
    assert!(all.contains("Open a codeplug"), "{all}");
    app.tab = Tab::Radio;
    let all = words(&app, ui::MIN_WIDTH, ui::MIN_HEIGHT);
    assert!(all.contains("Open a codeplug"), "{all}");
    // Esc closes it, nothing opened
    real(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    assert!(app.editor.is_none());
}

/// Every key goes to the open modal: `q` types into the picker's filter, Tab does not switch tabs.
#[test]
fn modal_takes_every_key() {
    let (mut app, _dir) = sim_app("modal-keys");
    real_ch(&mut app, 'f');
    real_ch(&mut app, 'q');
    real(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(!app.quit);
    assert_eq!(app.tab, Tab::Codeplug);
    file_picker(&app);
    let all = words(&app, 80, 24);
    assert!(all.contains("filter: q_"), "{all}");
}

/// An operation's question closes an open file picker: it would take the answer's keys and hide the question.
#[test]
fn an_operations_question_closes_the_picker() {
    let (mut app, dir) = app("op-closes-picker");
    let img = dir.join("fw.bin");
    std::fs::write(&img, dm32_sim::synthetic_app("deadbee1", 0x8000, 7)).unwrap();
    let w = WriteArgs {
        port: "sim".into(),
        any_cable: false,
        image: img,
        slow_cable: false,
        manifest: None,
        backup: true,
        use_backup: None,
        data_flash: false,
        dry_run: false,
        yes: false,
        expect_plan: None,
        accept_clear_transmit: false,
    };
    app.start_op(Step::Install, FlashCmd::Write(w)).unwrap();
    app.tab = Tab::Codeplug;
    real_ch(&mut app, 'f');
    file_picker(&app);
    wait_until(&mut app, "the flash's question", |a| a.input.open);
    assert!(app.modal.is_none());
    assert_eq!(app.tab, Tab::Flasher);
    assert_eq!(app.message.as_deref(), Some(rf_tui::app::MODAL_DROPPED));
    // the keys are the answer's again: Esc is no answer, nothing written
    real(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    wait_idle(&mut app);
}
