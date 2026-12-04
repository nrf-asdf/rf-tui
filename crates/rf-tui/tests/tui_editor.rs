//! The Codeplug tab (stage 8a1 Task 5): the six tables and Problems, record forms, the editing keys, undo/redo and
//! the draft, driven by `editor_ui::key` on an `Editor` opened from a conformance corpus image, rendered on a
//! `TestBackend`. Nothing touches a port or the network. The corpus keys are FAKE; nothing compares key bytes with
//! `assert_eq!` (it would print them).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use dm32_codeplug::csv::{self, CsvTable, columns, rows};
use dm32_codeplug::image::Image;
use dm32_codeplug::keyring::{KEY_BASE, is_secret_key, without_secrets};
use dm32_codeplug::kv::{KV_ADDR, KV_SIZE, dedupe, encode_area, parse_area};
use dm32_codeplug::records::channel_offset;
use dm32_codeplug::validate::{Level, ProblemTable};
use rf_tui::app::{App, FIELD_DROPPED, Step, Tab, on_key};
use rf_tui::flash_cmd::{FlashCmd, WriteArgs};
use rf_tui::gates::EXIT_NOT_CONFIRMED;
use rf_tui::releases::{Release, ReleaseSource};
use rf_tui::tui::editor::{Editor, EditorSource};
use rf_tui::tui::editor_ui::{self, DIRTY, Item, LATER_STAGE, Pane};
use rf_tui::ui;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The main corpus: zones, contacts referenced by channels and RX lists.
const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
/// The modes corpus: carries (fake) secrets, for the draft check.
const MODES_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

struct NoNet;

impl ReleaseSource for NoNet {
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
    app.editor = Some(Editor::open(image, EditorSource::File("corpus.bin".into())));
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
    columns(t)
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
        [Tab::Flasher, Tab::Codeplug, Tab::Radio, Tab::About]
    );
    let (mut app, _) = app("tab-order");
    let bar = &screen(&app, 80, 24)[0];
    let at = |s: &str| bar.find(s).unwrap_or_else(|| panic!("{s} not in {bar}"));
    assert!(at("Flasher") < at("Codeplug"));
    assert!(at("Codeplug") < at("Radio"));
    assert!(at("Radio") < at("About"));
    // Tab and Shift-Tab work from the Codeplug tab
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.tab, Tab::Radio);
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
    key(&mut app, KeyCode::Enter);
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
    let last = columns(t).last().unwrap();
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
    let draft = Image::from_bytes(&std::fs::read(&bin).unwrap());
    assert_eq!(secret_entries(&draft), 0, "no key bytes in the draft");
    assert!(
        without_secrets(&draft).bytes() == draft.bytes(),
        "the draft is already stripped"
    );
    assert_eq!(
        csv::cell(&dm32_codeplug::model::decode(&draft), t, 0, col(t, "Name")),
        "Drafted"
    );
    // a second edit within the second is saved by the tick after it
    std::fs::remove_file(&bin).unwrap();
    edit_field(&mut app, "Again");
    assert!(wait_for(&bin, &mut app), "the debounced save happens");
    let draft = Image::from_bytes(&std::fs::read(&bin).unwrap());
    assert_eq!(
        csv::cell(&dm32_codeplug::model::decode(&draft), t, 0, col(t, "Name")),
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

fn drafted_name(bin: &Path) -> String {
    let draft = Image::from_bytes(&std::fs::read(bin).unwrap());
    let t = CsvTable::Channels;
    csv::cell(&dm32_codeplug::model::decode(&draft), t, 0, col(t, "Name"))
}

/// Two edits within the debounce, then `quit` on `tab` through the app's key path: the draft holds the second.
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
    assert!(app.quit);
    assert_eq!(
        drafted_name(&bin),
        "Second",
        "quitting saved the held-back edit"
    );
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
