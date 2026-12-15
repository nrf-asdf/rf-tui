//! The codeplug editor's state (`tui::editor`): edits through the cell API with undo/redo, the dirty flag, live
//! problems, and the autosaved draft with the secrets rule. The corpus keys are FAKE; nothing compares key bytes
//! with `assert_eq!` (it would print them).
use dm32_codeplug::Family;
use std::path::Path;

use dm32_codeplug::csv::{Changed, CsvTable, columns, rows};
use dm32_codeplug::image::Image;
use dm32_codeplug::keyring::{is_secret_key, restore_secrets, without_secrets};
use dm32_codeplug::kv::{AreaState, KV_ADDR, KV_SIZE, KV_VERSION, dedupe, parse_area};
use dm32_codeplug::model::{decode, encode};
use dm32_codeplug::records::{CH_SIZE, MAX_CHANNELS, PrivacyKind, channel_offset};
use dm32_codeplug::validate::{Level, ProblemTable};
use rf_tui::codeplug_cmd::{DRAFT_MAGIC, classify_file};
use rf_tui::tui::editor::{Draft, Editor, EditorSource, UNDO_CAP, WriteImageError};

const MODES_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

fn corpus() -> Image {
    Image::from_bytes(MODES_CORPUS)
}

fn col(t: CsvTable, header: &str) -> usize {
    columns(t, Family::Fork)
        .iter()
        .position(|h| *h == header)
        .unwrap_or_else(|| panic!("no column {header}"))
}

fn name_col() -> usize {
    col(CsvTable::Channels, "Name")
}

fn editor() -> Editor {
    Editor::open(
        corpus(),
        EditorSource::File("corpus.bin".into()),
        Family::Fork,
    )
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
    let mut cp = decode(&corpus(), Family::Fork);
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
    let mut ed = Editor::open(
        with_errors(false),
        EditorSource::File("x.bin".into()),
        Family::Fork,
    );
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
    let ed = Editor::open(
        with_errors(true),
        EditorSource::File("x.bin".into()),
        Family::Fork,
    );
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
    let have = Image::from_bytes(
        bin.strip_prefix(DRAFT_MAGIC)
            .expect("the draft starts with its marker"),
    );
    assert!(
        have == without_secrets(&full, Family::Fork),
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
    let mut ed = Editor::open(img.clone(), EditorSource::File(src.clone()), Family::Fork);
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
        let mut ed = Editor::open(img, EditorSource::File(src.clone()), Family::Fork);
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
    let mut ed = Editor::open(img, source.clone(), Family::Fork);
    ed.set_cell(CsvTable::Channels, 0, name_col(), "Radio")
        .unwrap();
    draft.save(&ed).unwrap();
    let info = draft.offer().unwrap();
    // shown in local time (the stored stamp stays UTC), whatever the machine's zone
    let local = rf_tui::tui::local_time::from_utc_stamp("2026-12-04 10:00:00 UTC");
    assert_eq!(info.source, format!("radio at {local}"));
    assert!(!info.source.contains("UTC"), "{}", info.source);
    let r = draft.restore().unwrap();
    assert!(matches!(r.source(), EditorSource::Draft { from } if **from == source));
    assert!(!r.keys_missing());
}

// --- final review fix wave: a draft's keys come back only when they would be the model's (R28) ---

/// The modes corpus with a second Basic channel: channel 14 a copy of channel 13 (Basic) with another (fake) key,
/// so a key restored by channel number alone can be a wrong non-zero key.
fn two_basic_source(dir: &Path) -> (std::path::PathBuf, Image) {
    let mut b = MODES_CORPUS.to_vec();
    let (a13, a14) = (channel_offset(13).2, channel_offset(14).2);
    let rec = b[a13..a13 + CH_SIZE].to_vec();
    b[a14..a14 + CH_SIZE].copy_from_slice(&rec);
    b[a14 + 0x36] ^= 0x5A;
    let p = dir.join("two-basic.bin");
    std::fs::write(&p, &b).unwrap();
    let (img, _) = classify_file(&b).unwrap();
    let basic: Vec<_> = decode(&img, Family::Fork)
        .channels()
        .iter()
        .filter(|e| {
            e.channel
                .privacy
                .is_some_and(|p| p.kind == PrivacyKind::Basic)
        })
        .map(|e| e.channel.number())
        .collect();
    assert_eq!(basic, [13, 14], "the source has two Basic channels");
    (p, img)
}

/// Whether two images carry the same secrets (traffic keys, system secrets, every record's Basic key byte).
fn same_secrets(a: &Image, b: &Image) -> bool {
    secret_entries(a) == secret_entries(b) && basic_key_bytes(a) == basic_key_bytes(b)
}

/// After an edit that moves a Basic channel's number, a restore by channel number would put another channel's key
/// (or none) in it, and still report its keys back. The draft says its keys are not restorable: the offer and the
/// restore are keys-missing, so Write refuses it.
#[test]
fn draft_of_moved_basic_channels_is_keys_missing() {
    type Edit = fn(&mut Editor);
    let cases: [(&str, Edit); 3] = [
        ("renumber after a delete", |ed| {
            ed.remove_row(CsvTable::Channels, 0).unwrap();
            ed.renumber_table(CsvTable::Channels).unwrap();
        }),
        ("duplicate a Basic channel", |ed| {
            ed.duplicate_row(CsvTable::Channels, 12).unwrap();
        }),
        ("delete, then re-create at the same number", |ed| {
            // channel 13 deleted; the copy of channel 14 takes number 13, with channel 14's key
            ed.remove_row(CsvTable::Channels, 12).unwrap();
            let row = ed.duplicate_row(CsvTable::Channels, 12).unwrap();
            assert_eq!(ed.cp().channels()[row].channel.number(), 13);
        }),
    ];
    for (case, edit) in cases {
        let dir = tempfile::tempdir().unwrap();
        let (src, img) = two_basic_source(dir.path());
        let draft = Draft {
            dir: dir.path().join("drafts"),
        };
        let mut ed = Editor::open(img.clone(), EditorSource::File(src), Family::Fork);
        edit(&mut ed);
        let live = ed.encode().unwrap();
        // the hazard: restored by number, the keys are not the model's
        let mut naive = decode(&without_secrets(&live, Family::Fork), Family::Fork);
        restore_secrets(&mut naive, &img).expect("restore_secrets reports success");
        assert!(
            !same_secrets(&naive.encode_in_place().unwrap(), &live),
            "{case}: the number-matched restore is not wrong here (the test needs it to be)"
        );

        draft.save(&ed).unwrap();
        let info = draft.offer().expect("the draft offers itself");
        assert!(!info.keys_ok, "{case}: offered with its keys");
        let r = draft.restore().unwrap();
        assert!(r.keys_missing(), "{case}: restored with wrong keys");
        assert!(
            matches!(r.encode_for_write(), Err(WriteImageError::KeysMissing)),
            "{case}: a model with wrong keys reached an image for writing"
        );
    }
}

/// Edits that leave every Basic channel at its number restore exactly the model's keys: a rename, and a non-Basic
/// channel deleted and added again at the same number.
#[test]
fn draft_of_unmoved_basic_channels_restores_exactly() {
    type Edit = fn(&mut Editor);
    let cases: [(&str, Edit); 2] = [
        ("rename", |ed| {
            ed.set_cell(CsvTable::Channels, 12, name_col(), "Renamed")
                .unwrap();
        }),
        ("delete channel 14, add one", |ed| {
            ed.remove_row(CsvTable::Channels, 13).unwrap();
            let row = ed.add_row(CsvTable::Channels).unwrap();
            assert_eq!(ed.cp().channels()[row].channel.number(), 14);
        }),
    ];
    for (case, edit) in cases {
        let dir = tempfile::tempdir().unwrap();
        let (src, img) = two_basic_source(dir.path());
        let draft = Draft {
            dir: dir.path().join("drafts"),
        };
        let mut ed = Editor::open(img, EditorSource::File(src), Family::Fork);
        edit(&mut ed);
        draft.save(&ed).unwrap();
        assert!(draft.offer().unwrap().keys_ok, "{case}");
        let r = draft.restore().unwrap();
        assert!(!r.keys_missing(), "{case}");
        let have = r.encode_for_write().expect("may be written");
        assert!(
            same_secrets(&have, &ed.encode().unwrap()),
            "{case}: the restored keys are not the model's"
        );
    }
}

/// A `current.json` without `keys_restorable` (none this build writes) is not trusted: keys missing.
#[test]
fn draft_without_the_restorable_mark_is_keys_missing() {
    let dir = tempfile::tempdir().unwrap();
    let (src, img) = source_file(dir.path());
    let d = dir.path().join("drafts");
    let draft = Draft { dir: d.clone() };
    let mut ed = Editor::open(img, EditorSource::File(src), Family::Fork);
    ed.set_cell(CsvTable::Channels, 0, name_col(), "Old")
        .unwrap();
    draft.save(&ed).unwrap();
    assert!(draft.offer().unwrap().keys_ok);
    let mut meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(d.join("current.json")).unwrap()).unwrap();
    assert_eq!(meta["keys_restorable"], serde_json::Value::Bool(true));
    meta.as_object_mut().unwrap().remove("keys_restorable");
    std::fs::write(d.join("current.json"), serde_json::to_vec(&meta).unwrap()).unwrap();
    assert!(!draft.offer().unwrap().keys_ok);
    assert!(draft.restore().unwrap().keys_missing());
}

/// A draft whose `current.json` names a family this build does not know is still offered, saying it cannot be
/// restored; restoring fails with that reason; the files stay.
#[test]
fn draft_with_unknown_family_is_offered_with_its_problem() {
    let dir = tempfile::tempdir().unwrap();
    let (src, img) = source_file(dir.path());
    let draft = Draft {
        dir: dir.path().join("drafts"),
    };
    let mut ed = Editor::open(img, EditorSource::File(src), Family::Fork);
    ed.set_cell(CsvTable::Channels, 0, name_col(), "Odd")
        .unwrap();
    draft.save(&ed).unwrap();
    let json = draft.dir.join("current.json");
    let text = std::fs::read_to_string(&json).unwrap();
    assert!(text.contains("\"family\": \"fork\""), "{text}");
    std::fs::write(
        &json,
        text.replace("\"family\": \"fork\"", "\"family\": \"martian\""),
    )
    .unwrap();
    let info = draft.offer().expect("still offered");
    assert!(
        info.problem
            .as_deref()
            .is_some_and(|p| p.contains("unknown family")),
        "{info:?}"
    );
    assert!(!info.keys_ok);
    let e = draft.restore().err().expect("not restored");
    assert!(e.contains("unknown family"), "{e}");
    assert!(json.exists() && draft.dir.join("current.bin").exists());
}

// ---- stage 8a2 §5.1: a settings area the draft cannot strip is blanked ----

/// Stands for a secret entry in a settings area `without_secrets` cannot parse: found nowhere else in the corpus.
const AREA_PAYLOAD: [u8; 16] = [0xA5; 16];

/// `img` with its settings area replaced by `sector`, which holds [`AREA_PAYLOAD`] at 0x100.
fn with_area_on(mut img: Image, mut sector: Vec<u8>) -> Image {
    sector[0x100..0x110].copy_from_slice(&AREA_PAYLOAD);
    img.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&sector);
    assert_eq!(
        contains(img.bytes(), &AREA_PAYLOAD),
        1,
        "the payload is in the area only"
    );
    img
}

/// A sector whose first four bytes are not the area's magic: `Bad`.
fn with_bad_area() -> Image {
    bad_area_on(corpus())
}

fn bad_area_on(base: Image) -> Image {
    let img = with_area_on(base, vec![0u8; KV_SIZE]);
    assert_eq!(area_state(&img), AreaState::Bad);
    img
}

/// The area's magic with a version above this build's: `Newer`.
fn with_newer_area() -> Image {
    newer_area_on(corpus())
}

fn newer_area_on(base: Image) -> Image {
    let mut s = vec![0u8; KV_SIZE];
    s[..4].copy_from_slice(b"RFKV");
    s[4] = KV_VERSION + 1;
    let img = with_area_on(base, s);
    assert_eq!(area_state(&img), AreaState::Newer);
    img
}

fn area_state(img: &Image) -> AreaState {
    parse_area(img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap()).state
}

fn area(img: &Image) -> &[u8] {
    &img.bytes()[KV_ADDR..KV_ADDR + KV_SIZE]
}

/// How many times `needle` occurs in `hay`.
fn contains(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

/// `img` written as the source file `dir/source.bin`, opened from it, one channel name edited, and the draft saved.
fn saved_area_draft(dir: &Path, img: &Image) -> (std::path::PathBuf, Draft, Editor) {
    let src = dir.join("source.bin");
    std::fs::write(&src, img.bytes()).unwrap();
    let (opened, _) = classify_file(&std::fs::read(&src).unwrap()).unwrap();
    assert!(opened == *img, "the source opens as the image written");
    let draft = Draft {
        dir: dir.join("drafts"),
    };
    let mut ed = Editor::open(opened, EditorSource::File(src.clone()), Family::Fork);
    ed.set_cell(CsvTable::Channels, 0, name_col(), "AreaEdit")
        .unwrap();
    draft.save(&ed).unwrap();
    (src, draft, ed)
}

fn draft_bin(draft: &Draft) -> Vec<u8> {
    let bin = std::fs::read(draft.dir.join("current.bin")).unwrap();
    bin.strip_prefix(DRAFT_MAGIC)
        .expect("the draft starts with its marker")
        .to_vec()
}

fn draft_meta(draft: &Draft) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(draft.dir.join("current.json")).unwrap()).unwrap()
}

/// Every cell of the six editable tables.
fn tables(cp: &dm32_codeplug::model::Codeplug) -> Vec<Vec<String>> {
    SIX.iter()
        .map(|&t| {
            let n = columns(t, Family::Fork).len();
            (0..rows(cp, t))
                .flat_map(|r| (0..n).map(move |c| dm32_codeplug::csv::cell(cp, t, r, c)))
                .collect()
        })
        .collect()
}

const SIX: [CsvTable; 6] = [
    CsvTable::Channels,
    CsvTable::Zones,
    CsvTable::Contacts,
    CsvTable::RxLists,
    CsvTable::DtmfContacts,
    CsvTable::Aprs,
];

fn assert_area_blanked(img: &Image, what: &str) {
    let dir = tempfile::tempdir().unwrap();
    let (_, draft, ed) = saved_area_draft(dir.path(), img);
    let bin = draft_bin(&draft);
    assert!(
        bin[KV_ADDR..KV_ADDR + KV_SIZE].iter().all(|&b| b == 0xFF),
        "{what}: the draft's settings area is not erased"
    );
    let file = std::fs::read(draft.dir.join("current.bin")).unwrap();
    assert_eq!(
        contains(&file, &AREA_PAYLOAD),
        0,
        "{what}: the area's payload is in current.bin"
    );
    assert_eq!(
        draft_meta(&draft)["settings_area_blanked"],
        serde_json::Value::Bool(true),
        "{what}"
    );
    // the decoder takes an erased area: the six tables read as the editor's
    let have = decode(&Image::from_bytes(&bin), Family::Fork);
    assert!(
        tables(&have) == tables(ed.cp()),
        "{what}: the blanked draft decodes to other tables"
    );
}

#[test]
fn bad_area_draft_holds_no_area_bytes() {
    assert_area_blanked(&with_bad_area(), "bad");
}

#[test]
fn newer_area_draft_holds_no_area_bytes() {
    assert_area_blanked(&with_newer_area(), "newer");
}

#[test]
fn blanked_draft_restores_area_from_source() {
    for (what, img) in [("bad", with_bad_area()), ("newer", with_newer_area())] {
        let dir = tempfile::tempdir().unwrap();
        let (_, draft, ed) = saved_area_draft(dir.path(), &img);
        assert!(draft.offer().unwrap().keys_ok, "{what}");
        let r = draft.restore().unwrap();
        assert!(!r.keys_missing(), "{what}");
        assert_eq!(name(&r, 0), "AreaEdit", "{what}");
        let have = r
            .encode_for_write()
            .expect("a restored model may be written");
        assert!(
            area(&have) == area(&img),
            "{what}: the restored area is not the source's"
        );
        assert!(
            have == ed.encode().unwrap(),
            "{what}: the restored model encodes to the edited model"
        );
    }
}

#[test]
fn blanked_draft_with_changed_source_is_keys_missing() {
    let dir = tempfile::tempdir().unwrap();
    let (src, draft, _) = saved_area_draft(dir.path(), &with_bad_area());
    let mut b = std::fs::read(&src).unwrap();
    b[KV_ADDR + 0x100] ^= 0xFF;
    std::fs::write(&src, b).unwrap();
    assert!(!draft.offer().unwrap().keys_ok);
    let r = draft.restore().unwrap();
    assert!(r.keys_missing());
    assert_eq!(name(&r, 0), "AreaEdit");
    assert!(matches!(
        r.encode_for_write(),
        Err(WriteImageError::KeysMissing)
    ));
}

#[test]
fn blanked_draft_with_missing_source_is_keys_missing() {
    let dir = tempfile::tempdir().unwrap();
    let (src, draft, _) = saved_area_draft(dir.path(), &with_newer_area());
    std::fs::remove_file(&src).unwrap();
    let r = draft.restore().unwrap();
    assert!(r.keys_missing());
    assert!(matches!(
        r.encode_for_write(),
        Err(WriteImageError::KeysMissing)
    ));
}

/// A Valid area (the corpus's) or an Empty one: the draft is exactly the stripped model, as before 8a2.
fn assert_area_not_blanked(img: &Image, what: &str) {
    let dir = tempfile::tempdir().unwrap();
    let (_, draft, ed) = saved_area_draft(dir.path(), img);
    let want = without_secrets(&ed.encode().unwrap(), Family::Fork);
    assert!(
        draft_bin(&draft) == want.bytes(),
        "{what}: the draft is not the stripped model"
    );
    assert_eq!(
        draft_meta(&draft)["settings_area_blanked"],
        serde_json::Value::Bool(false),
        "{what}"
    );
    assert!(!draft.restore().unwrap().keys_missing(), "{what}");
}

#[test]
fn valid_area_draft_unchanged_by_8a2() {
    let img = corpus();
    assert_eq!(area_state(&img), AreaState::Valid);
    assert_area_not_blanked(&img, "valid");
}

#[test]
fn empty_area_is_not_blanked() {
    let mut img = corpus();
    img.bytes_mut()[KV_ADDR..KV_ADDR + KV_SIZE].fill(0xFF);
    assert_eq!(area_state(&img), AreaState::Empty);
    assert_area_not_blanked(&img, "empty");
}

/// A `current.json` from before 8a2 (no `settings_area_blanked`) over a blanked `current.bin`: restored, without a
/// panic, and keys-missing: an erased area where the source's is Bad or Newer is never taken as the model's.
#[test]
fn pre_8a2_draft_json_restores_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let (_, draft, _) = saved_area_draft(dir.path(), &with_bad_area());
    let mut meta = draft_meta(&draft);
    meta.as_object_mut()
        .unwrap()
        .remove("settings_area_blanked")
        .expect("the field was written");
    std::fs::write(
        draft.dir.join("current.json"),
        serde_json::to_vec(&meta).unwrap(),
    )
    .unwrap();
    assert!(draft.offer().is_some());
    assert!(!draft.offer().unwrap().keys_ok);
    let r = draft.restore().expect("restored");
    assert_eq!(name(&r, 0), "AreaEdit");
    assert!(r.keys_missing());
    assert!(matches!(
        r.encode_for_write(),
        Err(WriteImageError::KeysMissing)
    ));
}

/// Spec 8a2 §5.3: no edit of the six tables rewrites a settings area that is not Valid.
#[test]
fn no_edit_path_changes_a_non_valid_area() {
    for (what, img) in [("bad", with_bad_area()), ("newer", with_newer_area())] {
        for t in SIX {
            let check = |ed: &Editor, op: &str| {
                let have = ed.encode().unwrap();
                assert!(
                    area(&have) == area(&img),
                    "{what}: {t:?} {op} rewrote the settings area"
                );
            };
            let open = || {
                Editor::open(
                    img.clone(),
                    EditorSource::File("a.bin".into()),
                    Family::Fork,
                )
            };
            let name_c = columns(t, Family::Fork)
                .iter()
                .position(|h| h.contains("Name"))
                .unwrap_or_else(|| panic!("{t:?}: no name column"));

            let mut ed = open();
            if rows(ed.cp(), t) == 0 {
                ed.add_row(t).unwrap();
            }
            ed.set_cell(t, 0, name_c, "Sweep").unwrap();
            check(&ed, "set_cell");

            let mut ed = open();
            ed.add_row(t).unwrap();
            check(&ed, "add_row");

            let mut ed = open();
            if rows(ed.cp(), t) > 0 {
                ed.duplicate_row(t, 0).unwrap();
                check(&ed, "duplicate_row");
                let mut ed = open();
                ed.remove_row(t, 0).unwrap();
                check(&ed, "remove_row");
                let mut ed = open();
                ed.renumber_table(t).unwrap();
                check(&ed, "renumber_table");
            }
        }
    }
}

const MEMBERS_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");

/// Every Mode word the importer takes, by its canonical spelling (csv.js `MODE_WORDS` and the NXDN rate words).
const MODE_WORDS: [&str; 14] = [
    "FM",
    "DMR",
    "NXDN",
    "NXDN48",
    "NXDN96",
    "NXDN Scrambler",
    "NXDN 4800 Scrambler",
    "YSF",
    "P25",
    "P25T",
    "T3",
    "AM",
    "M17",
    "D-STAR",
];

/// The values the widened sweep tries in column `c` of table `t`: every value any row of either corpus shows in
/// that column (Valid areas, so kind parameters appear), a blank, and for Mode every mode word.
fn sweep_values(t: CsvTable, c: usize) -> Vec<String> {
    let mut v: Vec<String> = vec![String::new()];
    for img in [corpus(), Image::from_bytes(MEMBERS_CORPUS)] {
        let cp = decode(&img, Family::Fork);
        for r in 0..rows(&cp, t) {
            v.push(dm32_codeplug::csv::cell(&cp, t, r, c));
        }
    }
    if columns(t, Family::Fork)[c] == "Mode" {
        v.extend(MODE_WORDS.iter().map(|m| m.to_string()));
    }
    v.sort();
    v.dedup();
    v
}

/// The refusal's text when `r` is a settings-area refusal (Bad or Newer); any other outcome is `None`.
fn area_refusal<T>(r: Result<T, dm32_codeplug::model::EditError>) -> Option<String> {
    match r {
        Err(e) if e.to_string().starts_with("the settings area") => Some(e.to_string()),
        _ => None,
    }
}

/// The words a settings-area refusal must carry on an area of state `what` ("bad" or "newer").
fn refusal_words(what: &str) -> &'static str {
    match what {
        "bad" => "settings area can't be read",
        _ => "written by newer firmware than this app knows",
    }
}

/// Spec 8a2 §5.3 (Ruling F-a), widened: every editable column of the six tables with every value the corpora show
/// (Mode with every mode word; on channels each column also after the channel is set to each mode first), every
/// row operation, and `set_members` on zones and RX lists, on a Bad-area and a Newer-area codeplug: the encoded
/// settings area is the source's, byte for byte, or the edit is refused with the plain message for that area (Bad:
/// unreadable; Newer: newer firmware). The refused set is exactly the 14 kind Mode words, on Bad and Newer alike.
#[test]
fn no_edit_rewrites_a_non_valid_area_widened() {
    use dm32_codeplug::csv;
    use dm32_codeplug::model::{Codeplug, Member};
    let mut refused: std::collections::BTreeSet<String> = Default::default();
    let mut cases = 0usize;
    let mode_c = col(CsvTable::Channels, "Mode");
    for (base_name, base) in [
        ("modes", corpus()),
        ("members", Image::from_bytes(MEMBERS_CORPUS)),
    ] {
        for (what, img) in [
            ("bad", bad_area_on(base.clone())),
            ("newer", newer_area_on(base.clone())),
        ] {
            // the model as opened, with at least one row in every table (a row added on an empty table)
            let mut opened = decode(&img, Family::Fork);
            for t in SIX {
                if rows(&opened, t) == 0 {
                    csv::add_row(&mut opened, t).unwrap();
                }
            }
            let mut check = |cp: &Codeplug, op: &str, refusal: Option<String>| {
                cases += 1;
                let have = encode(cp).unwrap_or_else(|e| {
                    panic!("{base_name}/{what}: {op}: accepted, then encode refused: {e}")
                });
                assert!(
                    area(&have) == area(&img),
                    "{base_name}/{what}: {op} rewrote the settings area"
                );
                if let Some(text) = refusal {
                    assert!(
                        text.contains(refusal_words(what)),
                        "{base_name}/{what}: {op}: {text}"
                    );
                    refused.insert(format!("{base_name}/{what}: {op}"));
                }
            };
            let pre_modes: Vec<Option<&str>> = std::iter::once(None)
                .chain(MODE_WORDS.iter().map(|m| Some(*m)))
                .collect();
            for t in SIX {
                let headers = columns(t, Family::Fork);
                for (c, &header) in headers.iter().enumerate() {
                    if header == "Number" {
                        continue;
                    }
                    let values = sweep_values(t, c);
                    // on channels every column is also tried after the channel is set to each mode first
                    let modes: &[Option<&str>] = if t == CsvTable::Channels && header != "Mode" {
                        &pre_modes
                    } else {
                        &[None]
                    };
                    for m in modes {
                        let mut start = opened.clone();
                        if let Some(m) = m {
                            // a mode refused here is checked in the Mode column's own pass
                            if csv::set_cell(&mut start, CsvTable::Channels, 0, mode_c, m).is_err()
                            {
                                continue;
                            }
                        }
                        for v in &values {
                            let mut cp = start.clone();
                            let op = format!("{t:?} {header}={v:?} (mode first: {m:?})");
                            match csv::set_cell(&mut cp, t, 0, c, v) {
                                Err(e) if e.key.starts_with("area_") => {
                                    assert!(
                                        tables(&cp) == tables(&start),
                                        "{op}: a refused edit changed the model"
                                    );
                                    check(&cp, &op, Some(e.text))
                                }
                                _ => check(&cp, &op, None),
                            }
                        }
                    }
                }
                // the row operations, on every table
                let mut cp = opened.clone();
                let r = csv::add_row(&mut cp, t).map(|_| ());
                check(&cp, &format!("{t:?} add_row"), area_refusal(r));
                let mut cp = opened.clone();
                let r = csv::duplicate_row(&mut cp, t, 0).map(|_| ());
                check(&cp, &format!("{t:?} duplicate_row"), area_refusal(r));
                let mut cp = opened.clone();
                let r = csv::remove_row(&mut cp, t, 0);
                check(&cp, &format!("{t:?} remove_row"), area_refusal(r));
                let mut cp = opened.clone();
                let r = csv::renumber_table(&mut cp, t);
                check(&cp, &format!("{t:?} renumber_table"), area_refusal(r));
            }
            // Editor::set_members on zones (channels) and RX lists (contacts): the first members of the pool, and none
            let numbers = |t: CsvTable| -> Vec<u16> {
                let nc = col(t, "Number");
                (0..rows(&opened, t).min(3))
                    .filter_map(|r| csv::cell(&opened, t, r, nc).parse().ok())
                    .collect()
            };
            let pools = [
                (CsvTable::Zones, numbers(CsvTable::Channels)),
                (CsvTable::RxLists, numbers(CsvTable::Contacts)),
            ];
            for (t, pool) in pools {
                for members in [
                    pool.iter().map(|&n| Member::Record(n)).collect(),
                    Vec::new(),
                ] {
                    let mut ed = Editor::open(
                        img.clone(),
                        EditorSource::File("a.bin".into()),
                        Family::Fork,
                    );
                    if rows(ed.cp(), t) == 0 {
                        ed.add_row(t).unwrap();
                    }
                    let op = format!("Editor::set_members {t:?} {members:?}");
                    let r = ed.set_members(t, 0, members);
                    check(ed.cp(), &op, area_refusal(r));
                    let have = ed.encode().unwrap();
                    assert!(area(&have) == area(&img), "{op} (editor encode)");
                }
            }
        }
    }
    // the report lists what was refused (cargo test -- --nocapture)
    println!("{cases} cases; {} refused:", refused.len());
    for r in &refused {
        println!("refused: {r}");
    }
    // the kind modes are refused on Bad and on Newer alike (Ruling F-a, and the operator's ruling for Newer), and nothing
    // else is: the same set on both
    for base in ["modes", "members"] {
        for what in ["bad", "newer"] {
            let set: Vec<&str> = refused
                .iter()
                .filter_map(|r| r.strip_prefix(&format!("{base}/{what}: ")))
                .collect();
            assert!(
                set.iter().any(|r| r.contains("Mode=\"NXDN\"")),
                "{base}/{what}: the NXDN Mode edit is refused; refused: {set:?}"
            );
            assert!(
                set.iter().all(|r| r.starts_with("Channels Mode=")),
                "{base}/{what}: only Mode edits are refused: {set:?}"
            );
            assert_eq!(
                set.len(),
                14,
                "{base}/{what}: the 14 kind mode words: {set:?}"
            );
        }
    }
}

/// The corpus with zones and RX lists (the modes corpus has none).
fn members_editor() -> Editor {
    Editor::open(
        Image::from_bytes(include_bytes!("../../../conformance/codeplug/corpus.bin")),
        EditorSource::File("corpus.bin".into()),
        Family::Fork,
    )
}

#[test]
fn set_members_is_one_undo_step() {
    use dm32_codeplug::model::Member;
    let mut ed = members_editor();
    let old = ed.cp().zone_members(0).unwrap();
    let mut new = old.clone();
    new.pop();
    assert_ne!(new, old);
    ed.set_members(CsvTable::Zones, 0, new.clone()).unwrap();
    assert!(ed.dirty());
    assert_eq!(ed.cp().zone_members(0).unwrap(), new);
    assert!(ed.undo());
    assert_eq!(ed.cp().zone_members(0).unwrap(), old);
    // an RX list too: the row is mapped to the list's number
    let n = ed.cp().rx_lists()[0].number();
    let old = ed.cp().rx_members(n).unwrap();
    let new: Vec<Member> = Vec::new();
    ed.set_members(CsvTable::RxLists, 0, new).unwrap();
    assert!(ed.cp().rx_members(n).unwrap().is_empty());
    assert!(ed.undo());
    assert_eq!(ed.cp().rx_members(n).unwrap(), old);
}

#[test]
fn set_members_unchanged_is_no_step() {
    let mut ed = members_editor();
    let rev = ed.revision();
    let dirty = ed.dirty();
    let m = ed.cp().zone_members(0).unwrap();
    ed.set_members(CsvTable::Zones, 0, m).unwrap();
    let n = ed.cp().rx_lists()[0].number();
    let m = ed.cp().rx_members(n).unwrap();
    ed.set_members(CsvTable::RxLists, 0, m).unwrap();
    assert_eq!(ed.revision(), rev);
    assert_eq!(ed.dirty(), dirty);
    assert!(!ed.undo());
}
