//! The codeplug editor's state (`tui::editor`): edits through the cell API with undo/redo, the dirty flag, live
//! problems, and the autosaved draft with the secrets rule. The corpus keys are FAKE; nothing compares key bytes
//! with `assert_eq!` (it would print them).
use std::path::Path;

use dm32_codeplug::csv::{Changed, CsvTable, columns, rows};
use dm32_codeplug::image::Image;
use dm32_codeplug::keyring::{is_secret_key, without_secrets};
use dm32_codeplug::kv::{KV_ADDR, KV_SIZE, dedupe, parse_area};
use dm32_codeplug::model::{decode, encode};
use dm32_codeplug::records::{MAX_CHANNELS, channel_offset};
use dm32_codeplug::validate::{Level, ProblemTable};
use rf_tui::codeplug_cmd::classify_file;
use rf_tui::tui::editor::{Draft, Editor, EditorSource, UNDO_CAP, WriteImageError};

const MODES_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

fn corpus() -> Image {
    Image::from_bytes(MODES_CORPUS)
}

fn col(t: CsvTable, header: &str) -> usize {
    columns(t)
        .iter()
        .position(|h| *h == header)
        .unwrap_or_else(|| panic!("no column {header}"))
}

fn name_col() -> usize {
    col(CsvTable::Channels, "Name")
}

fn editor() -> Editor {
    Editor::open(corpus(), EditorSource::File("corpus.bin".into()))
}

fn name(ed: &Editor, row: usize) -> String {
    dm32_codeplug::csv::cell(ed.cp(), CsvTable::Channels, row, name_col())
}

fn secret_entries(img: &Image) -> Vec<(u16, Vec<u8>)> {
    let area = parse_area(img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap());
    let mut v: Vec<_> = dedupe(&area.entries)
        .into_iter()
        .filter(|(k, _)| is_secret_key(*k))
        .collect();
    v.sort();
    v
}

fn basic_key_bytes(img: &Image) -> Vec<u8> {
    (1..=MAX_CHANNELS)
        .map(|n| img.bytes()[channel_offset(n).2 + 0x36])
        .collect()
}

#[cfg(unix)]
fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn edit_undo_redo() {
    let mut ed = editor();
    let before = name(&ed, 0);
    assert!(!ed.dirty());
    assert!(!ed.undo(), "nothing to undo on open");

    assert_eq!(
        ed.set_cell(CsvTable::Channels, 0, name_col(), "Edited"),
        Ok(Changed::Yes)
    );
    assert_eq!(name(&ed, 0), "Edited");
    assert!(ed.dirty());

    // unchanged text is not an undo step
    assert_eq!(
        ed.set_cell(CsvTable::Channels, 0, name_col(), "Edited"),
        Ok(Changed::No)
    );
    // a refused edit is not an undo step either, and leaves the model as it was
    assert!(
        ed.set_cell(
            CsvTable::Channels,
            0,
            col(CsvTable::Channels, "RX Frequency (MHz)"),
            "abc"
        )
        .is_err()
    );
    assert_eq!(name(&ed, 0), "Edited");

    assert!(ed.undo());
    assert_eq!(name(&ed, 0), before);
    assert!(!ed.dirty(), "undo back to the opened model is clean");
    assert!(!ed.undo(), "one undo step only");

    assert!(ed.redo());
    assert_eq!(name(&ed, 0), "Edited");
    assert!(ed.dirty());
    assert!(!ed.redo());

    // a new edit clears redo
    assert!(ed.undo());
    ed.set_cell(CsvTable::Channels, 0, name_col(), "Other")
        .unwrap();
    assert!(!ed.redo(), "a new edit clears redo");
    assert_eq!(name(&ed, 0), "Other");
}

#[test]
fn row_actions_are_undo_steps() {
    let mut ed = editor();
    let t = CsvTable::Channels;
    let n = rows(ed.cp(), t);
    ed.add_row(t).unwrap();
    assert_eq!(rows(ed.cp(), t), n + 1);
    ed.duplicate_row(t, 0).unwrap();
    assert_eq!(rows(ed.cp(), t), n + 2);
    ed.remove_row(t, 0).unwrap();
    assert_eq!(rows(ed.cp(), t), n + 1);
    ed.renumber_table(t).unwrap();
    for want in [n + 1, n + 2, n + 1, n] {
        assert!(ed.undo());
        assert_eq!(rows(ed.cp(), t), want);
    }
    assert!(!ed.undo());
    assert!(!ed.dirty());
}

#[test]
fn undo_cap() {
    let mut ed = editor();
    for i in 0..=UNDO_CAP {
        ed.set_cell(CsvTable::Channels, 0, name_col(), &format!("N{i}"))
            .unwrap();
    }
    for _ in 0..UNDO_CAP {
        assert!(ed.undo());
    }
    assert!(!ed.undo(), "only {UNDO_CAP} undo steps kept");
    assert_eq!(name(&ed, 0), "N0", "the oldest step was dropped");
    assert!(
        ed.dirty(),
        "the opened model is no longer reachable by undo"
    );
}

#[test]
fn undo_after_save_is_dirty() {
    let mut ed = editor();
    ed.set_cell(CsvTable::Channels, 0, name_col(), "Saved")
        .unwrap();
    ed.mark_saved();
    assert!(!ed.dirty());
    assert!(ed.undo());
    assert!(ed.dirty(), "undo past a save differs from what was saved");
    assert!(ed.redo());
    assert!(!ed.dirty(), "redo back to the saved model is clean");
}

#[test]
fn problems_follow_edits() {
    let mut ed = editor();
    let rx = col(CsvTable::Channels, "RX Frequency (MHz)");
    let row = (0..rows(ed.cp(), CsvTable::Channels))
        .find(|&r| ed.cp().channels()[r].kind_id().is_none() && ed.cp().channels()[r].channel.dmr)
        .expect("a plain DMR channel");
    let count = |ed: &Editor, code: &str| {
        ed.problems()
            .iter()
            .filter(|p| p.table == ProblemTable::Channels && p.index == Some(row) && p.code == code)
            .count()
    };
    let old = dm32_codeplug::csv::cell(ed.cp(), CsvTable::Channels, row, rx);

    // an RX frequency in the air band on a plain DMR channel: validate's warning appears at once, and goes with it
    assert_eq!(count(&ed, "listen_dmr_air"), 0);
    ed.set_cell(CsvTable::Channels, row, rx, "118.1").unwrap();
    assert_eq!(count(&ed, "listen_dmr_air"), 1);
    ed.set_cell(CsvTable::Channels, row, rx, &old).unwrap();
    assert_eq!(count(&ed, "listen_dmr_air"), 0);

    assert_eq!(ed.editable_errors(), 0);
}

/// An image whose first channel has no name, and (`other`) whose first system has none either. The cell API refuses
/// an empty name (as it refuses every value `validate` calls an error), so the error comes in with the image.
fn with_errors(other: bool) -> Image {
    let mut cp = decode(&corpus());
    if other {
        let s = cp.systems()[0].number();
        cp.edit_system(s, |x| x.name = String::new()).unwrap();
    }
    let n = cp.channels()[0].channel.number();
    let mut img = encode(&cp).unwrap();
    let at = channel_offset(n).2;
    img.bytes_mut()[at..at + 16].fill(0);
    img
}

#[test]
fn problems_follow_edits_errors() {
    let mut ed = Editor::open(with_errors(false), EditorSource::File("x.bin".into()));
    let no_name = |ed: &Editor| {
        ed.problems()
            .iter()
            .filter(|p| {
                p.table == ProblemTable::Channels
                    && p.index == Some(0)
                    && p.code == "no_name"
                    && p.level == Level::Error
            })
            .count()
    };
    assert_eq!(no_name(&ed), 1);
    assert_eq!(ed.editable_errors(), 1);
    ed.set_cell(CsvTable::Channels, 0, name_col(), "Fixed")
        .unwrap();
    assert_eq!(no_name(&ed), 0, "fixing the name clears the error");
    assert_eq!(ed.editable_errors(), 0);
    assert!(ed.undo());
    assert_eq!(no_name(&ed), 1, "undo recomputes problems");
    assert!(ed.redo());
    assert_eq!(no_name(&ed), 0, "redo recomputes problems");
}

#[test]
fn editable_vs_other_errors() {
    let ed = Editor::open(with_errors(true), EditorSource::File("x.bin".into()));
    let errors = |t: ProblemTable| {
        ed.problems()
            .iter()
            .filter(|p| p.table == t && p.level == Level::Error)
            .count()
    };
    assert_eq!(errors(ProblemTable::Systems), 1, "{:?}", ed.problems());
    assert_eq!(errors(ProblemTable::Channels), 1);
    assert_eq!(ed.other_errors(), 1, "the Systems error is an other error");
    assert_eq!(
        ed.editable_errors(),
        1,
        "the Channels error is an editable one"
    );
    let warnings = ed
        .problems()
        .iter()
        .filter(|p| p.level == Level::Warning)
        .count();
    assert_eq!(
        ed.problems().len(),
        warnings + 2,
        "warnings count in neither"
    );
}

#[test]
fn draft_has_no_key_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let draft = Draft {
        dir: dir.path().join("drafts"),
    };
    let mut ed = editor();
    ed.set_cell(CsvTable::Channels, 0, name_col(), "Draft")
        .unwrap();
    draft.save(&ed).unwrap();

    let full = ed.encode().unwrap();
    assert!(!secret_entries(&full).is_empty(), "the model holds secrets");
    let bin = std::fs::read(dir.path().join("drafts/current.bin")).unwrap();
    let have = Image::from_bytes(&bin);
    assert!(
        have == without_secrets(&full),
        "the draft is not the stripped model"
    );
    assert!(secret_entries(&have).is_empty(), "the draft holds a secret");
    let full_keys = basic_key_bytes(&full);
    let have_keys = basic_key_bytes(&have);
    assert!(
        full_keys.iter().zip(&have_keys).any(|(f, h)| f != h),
        "no Basic Privacy key was stripped (the corpus has some)"
    );
    assert!(
        full_keys
            .iter()
            .zip(&have_keys)
            .all(|(f, h)| f == h || *h == 0),
        "a Basic Privacy key byte differs and is not zeroed"
    );
    #[cfg(unix)]
    for f in ["current.bin", "current.json"] {
        assert_eq!(mode(&dir.path().join("drafts").join(f)), 0o600, "{f}");
    }
    for f in ["current.bin.partial", "current.json.partial"] {
        assert!(!dir.path().join("drafts").join(f).exists(), "{f} left");
    }

    // a second save replaces the first
    ed.set_cell(CsvTable::Channels, 0, name_col(), "Again")
        .unwrap();
    draft.save(&ed).unwrap();
    let restored = draft.restore().unwrap();
    assert_eq!(name(&restored, 0), "Again");
}

/// The source file the editor opened, on disk, loaded as the TUI loads it.
fn source_file(dir: &Path) -> (std::path::PathBuf, Image) {
    let p = dir.join("source.bin");
    std::fs::write(&p, MODES_CORPUS).unwrap();
    let (img, _) = classify_file(&std::fs::read(&p).unwrap()).unwrap();
    (p, img)
}

#[test]
fn draft_restores_secrets_from_source() {
    let dir = tempfile::tempdir().unwrap();
    let (src, img) = source_file(dir.path());
    let draft = Draft {
        dir: dir.path().join("drafts"),
    };
    let mut ed = Editor::open(img.clone(), EditorSource::File(src.clone()));
    assert!(draft.offer().is_none(), "no draft yet");
    ed.set_cell(CsvTable::Channels, 0, name_col(), "Restored")
        .unwrap();
    draft.save(&ed).unwrap();

    let info = draft.offer().expect("the draft offers itself");
    assert!(info.source.contains("source.bin"), "{}", info.source);
    assert!(!info.at.is_empty());

    let r = draft.restore().unwrap();
    assert!(!r.keys_missing());
    assert!(r.dirty(), "a restored draft is unsaved work");
    assert_eq!(name(&r, 0), "Restored");
    assert!(
        matches!(r.source(), EditorSource::Draft { from } if **from == EditorSource::File(src.clone()))
    );

    let want = ed.encode().unwrap();
    let have = r
        .encode_for_write()
        .expect("a restored model may be written");
    assert!(
        secret_entries(&have) == secret_entries(&want),
        "traffic keys / system secrets differ"
    );
    assert!(
        basic_key_bytes(&have) == basic_key_bytes(&want),
        "a Basic Privacy key differs"
    );
    assert!(
        have == want,
        "the restored model encodes to the edited model"
    );

    // a draft of a restored draft names the original source
    draft.save(&r).unwrap();
    assert!(!draft.restore().unwrap().keys_missing());
}

#[test]
fn draft_without_source_is_keys_missing() {
    for case in ["deleted", "changed"] {
        let dir = tempfile::tempdir().unwrap();
        let (src, img) = source_file(dir.path());
        let draft = Draft {
            dir: dir.path().join("drafts"),
        };
        let mut ed = Editor::open(img, EditorSource::File(src.clone()));
        ed.set_cell(CsvTable::Channels, 0, name_col(), "Edited")
            .unwrap();
        assert!(
            ed.encode_for_write().is_ok(),
            "an opened model may be written"
        );
        draft.save(&ed).unwrap();

        match case {
            "deleted" => std::fs::remove_file(&src).unwrap(),
            _ => {
                let mut b = MODES_CORPUS.to_vec();
                b[0x1000] ^= 0xFF;
                std::fs::write(&src, b).unwrap();
            }
        }
        let r = draft.restore().unwrap();
        assert!(r.keys_missing(), "{case}");
        assert_eq!(name(&r, 0), "Edited", "{case}");
        assert!(
            matches!(r.encode_for_write(), Err(WriteImageError::KeysMissing)),
            "{case}: a keys-missing model reached an image for writing"
        );
        let saved = r.encode().expect("save to a file still works");
        assert!(secret_entries(&saved).is_empty(), "{case}");
        // still keys missing after more edits and a re-save of the draft
        let mut r = r;
        r.set_cell(CsvTable::Channels, 0, name_col(), "More")
            .unwrap();
        assert!(r.keys_missing());
        draft.save(&r).unwrap();
        assert!(draft.restore().unwrap().keys_missing(), "{case}");
    }
}

#[test]
fn corrupt_draft_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().join("drafts");
    let draft = Draft { dir: d.clone() };
    let mut ed = editor();
    ed.set_cell(CsvTable::Channels, 0, name_col(), "X").unwrap();
    draft.save(&ed).unwrap();
    let json = std::fs::read(d.join("current.json")).unwrap();

    std::fs::write(d.join("current.json"), "{").unwrap();
    assert!(draft.offer().is_none(), "a broken current.json");
    assert!(draft.restore().is_err());
    assert!(d.join("current.json").exists() && d.join("current.bin").exists());

    std::fs::write(d.join("current.json"), &json).unwrap();
    assert!(draft.offer().is_some());
    std::fs::write(d.join("current.bin"), [0u8; 10]).unwrap();
    assert!(draft.offer().is_none(), "a 10-byte current.bin");
    assert!(draft.restore().is_err());
    assert!(d.join("current.json").exists() && d.join("current.bin").exists());
}

#[test]
fn draft_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().join("drafts");
    let draft = Draft { dir: d.clone() };
    let mut ed = editor();
    ed.set_cell(CsvTable::Channels, 0, name_col(), "X").unwrap();
    draft.save(&ed).unwrap();
    assert!(draft.offer().is_some());
    draft.clear();
    assert!(!d.join("current.bin").exists());
    assert!(!d.join("current.json").exists());
    assert!(draft.offer().is_none());
    draft.clear(); // nothing there: no panic
}

#[test]
fn draft_of_a_radio_read_names_the_radio() {
    let dir = tempfile::tempdir().unwrap();
    let (src, img) = source_file(dir.path());
    let draft = Draft {
        dir: dir.path().join("drafts"),
    };
    let source = EditorSource::Radio {
        at: "2026-12-04 10:00:00 UTC".into(),
        image: src,
    };
    let mut ed = Editor::open(img, source.clone());
    ed.set_cell(CsvTable::Channels, 0, name_col(), "Radio")
        .unwrap();
    draft.save(&ed).unwrap();
    let info = draft.offer().unwrap();
    assert_eq!(info.source, "radio at 2026-12-04 10:00:00 UTC");
    let r = draft.restore().unwrap();
    assert!(matches!(r.source(), EditorSource::Draft { from } if **from == source));
    assert!(!r.keys_missing());
}
