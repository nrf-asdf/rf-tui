//! `codeplug import-csv` and `codeplug validate`, run as the binary (exit codes, files written).
#[path = "common/bin.rs"]
mod isolated;
use dm32_codeplug::Family;
use std::path::{Path, PathBuf};

use dm32_codeplug::image::Image;
use dm32_codeplug::model::decode;
use dm32_codeplug::validate::EncodeRefused;
use rf_tui::codeplug_cmd::{EXIT_ENCODE_REFUSED, refusal_exit};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const CORPUS_UPSTREAM: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");
const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");

fn scratch(name: &str) -> PathBuf {
    // one directory per call: tests run in parallel and must never share (or delete) each other's
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-imp-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(args: &[&str]) -> (i32, String, String) {
    let o = isolated::bin().args(args).output().unwrap();
    (
        o.status.code().unwrap(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn export(img: &Path) -> PathBuf {
    export_as(img, &[])
}

/// [`export`] with extra arguments (`--family upstream`).
fn export_as(img: &Path, extra: &[&str]) -> PathBuf {
    let dir = scratch("csv").join("csv");
    let mut args = vec!["codeplug", "export-csv", "--file", s(img), "--out", s(&dir)];
    args.extend_from_slice(extra);
    let (c, _, e) = run(&args);
    assert_eq!(c, 0, "{e}");
    dir
}

/// A clean image made from the corpus. The corpus itself holds two things an export cannot carry, both deliberate
/// golden cases: a channel naming an APRS record that is not stored, and a channel of a mode the editor does not
/// know (its Mode cell has no name). Without them the base round-trips.
fn clean_corpus() -> Vec<u8> {
    let mut cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    let aprs2: Vec<u16> = cp
        .channels()
        .iter()
        .filter(|c| c.channel.aprs() == 2)
        .map(|c| c.channel.number())
        .collect();
    for n in aprs2 {
        cp.set_aprs(n, None).unwrap();
    }
    let unknown: Vec<u16> = cp
        .channels()
        .iter()
        .filter(|c| c.kind_id().is_some() && c.kind().is_none())
        .map(|c| c.channel.number())
        .collect();
    assert!(
        !unknown.is_empty(),
        "the corpus has an unknown-mode channel"
    );
    for n in unknown {
        cp.remove_channel(n).unwrap();
    }
    cp.encode_in_place().expect("encodes").bytes().to_vec()
}

/// [`clean_corpus`] for the upstream corpus: what its CSV cannot carry (a channel naming an APRS record that is not
/// stored, a channel of a kind the CSV has no name for) is dropped, so the base round-trips.
fn clean_corpus_upstream() -> Vec<u8> {
    let mut cp = decode(&Image::from_bytes(CORPUS_UPSTREAM), Family::Upstream);
    let aprs2: Vec<u16> = cp
        .channels()
        .iter()
        .filter(|c| c.channel.aprs() == 2)
        .map(|c| c.channel.number())
        .collect();
    for n in aprs2 {
        cp.set_aprs(n, None).unwrap();
    }
    let unknown: Vec<u16> = cp
        .channels()
        .iter()
        .filter(|c| c.kind_id().is_some() && c.kind().is_none())
        .map(|c| c.channel.number())
        .collect();
    for n in unknown {
        cp.remove_channel(n).unwrap();
    }
    // the corpus's "Dangling" zone names channel 77, which is not stored: an import drops it
    let dangling = cp
        .zones()
        .iter()
        .position(|z| z.name == "Dangling")
        .expect("the corpus has the Dangling zone");
    cp.set_zone_channels(dangling, vec![1]).unwrap();
    cp.encode_in_place().expect("encodes").bytes().to_vec()
}

/// An image whose model has an error-level problem (`key_duplicate`: two keys with one ID).
fn bad_image(dir: &Path) -> PathBuf {
    let mut cp = decode(&Image::from_bytes(MODES), Family::Fork);
    // the same algorithm, ID, flags and (fake) key, with no slot yet
    let k = &cp.keyring().keys()[0];
    let k = dm32_codeplug::keyring::Key::new(k.alg(), k.id(), k.flags, k.expose_hex());
    cp.add_key(k).unwrap();
    let img = cp.encode_in_place().expect("encodes");
    file(dir, "bad.bin", img.bytes())
}

/// [`bad_image`] on the upstream corpus: an error-level problem the upstream decode shows (a channel with no name;
/// the upstream corpus keeps no keyring to duplicate a key in).
fn bad_image_upstream(dir: &Path) -> PathBuf {
    let mut cp = decode(&Image::from_bytes(CORPUS_UPSTREAM), Family::Upstream);
    cp.edit_channel(2, |c| c.name.clear()).unwrap();
    let img = cp.encode_in_place().expect("encodes");
    file(dir, "bad.bin", img.bytes())
}

fn round_trip(bytes: &[u8]) {
    round_trip_as(bytes, &[]);
}

/// [`round_trip`] with extra arguments (`--family upstream`) on both commands.
fn round_trip_as(bytes: &[u8], extra: &[&str]) {
    let d = scratch("rt");
    let img = file(&d, "in.bin", bytes);
    let csv = export_as(&img, extra);
    let out = d.join("out.bin");
    let mut args = vec![
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ];
    args.extend_from_slice(extra);
    let (c, o, e) = run(&args);
    assert_eq!(c, 0, "{o}\n{e}");
    let got = std::fs::read(&out).unwrap();
    assert!(
        got == bytes,
        "import of the export differs from the base image"
    );
    assert!(!PathBuf::from(format!("{}.partial", out.display())).exists());
}

#[test]
fn export_then_import_is_byte_identical_on_the_corpus() {
    round_trip(&clean_corpus());
}

#[test]
fn export_then_import_is_byte_identical_on_the_corpus_upstream() {
    round_trip_as(&clean_corpus_upstream(), &["--family", "upstream"]);
}

#[test]
fn export_then_import_is_byte_identical_on_the_modes_corpus() {
    round_trip(MODES);
}

#[test]
#[cfg(unix)]
fn the_output_image_is_mode_0600() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("mode");
    let img = file(&d, "in.bin", CORPUS);
    let csv = export(&img);
    let out = d.join("out.bin");
    let (c, ..) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 0);
    assert_eq!(
        std::fs::metadata(&out).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn import_accepts_individual_files_and_reports_skipped_and_summary() {
    let d = scratch("files");
    let img = file(&d, "in.bin", CORPUS);
    let csv = export(&img);
    let junk = file(&d, "notes.csv", b"a,b\n1,2\n");
    let out = d.join("out.bin");
    let (c, o, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv.join("zones.csv")),
        s(&csv.join("contacts.csv")),
        s(&junk),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 0, "{o}\n{e}");
    assert!(o.contains("zones.csv") && o.contains("contacts.csv"), "{o}");
    assert!(o.contains("notes.csv"), "skipped file named: {o}");
    assert!(
        o.contains("added") && o.contains("updated") && o.contains("removed"),
        "{o}"
    );
}

#[test]
fn import_prints_problems_with_row_column_code_and_message() {
    let d = scratch("probs");
    let img = file(&d, "in.bin", CORPUS);
    let csv = export(&img);
    let text = std::fs::read_to_string(csv.join("channels.csv")).unwrap();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    // Break the RX frequency of the first data row (column found by header).
    let head: Vec<&str> = lines[0].split(',').collect();
    let col = head
        .iter()
        .position(|h| h.contains("RX Frequency"))
        .unwrap();
    let mut row: Vec<String> = lines[1].split(',').map(String::from).collect();
    row[col] = "not-a-freq".into();
    lines[1] = row.join(",");
    let bad = d.join("badcsv");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(bad.join("channels.csv"), lines.join("\n") + "\n").unwrap();
    let out = d.join("out.bin");
    let (_, o, _) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&bad),
        "--out",
        s(&out),
    ]);
    assert!(o.contains("bad_freq"), "{o}");
    assert!(o.contains("RX Frequency (MHz)"), "{o}");
    assert!(o.contains("Not a frequency"), "message: {o}");
    assert!(o.contains("row 2"), "{o}");
}

#[test]
fn an_error_level_problem_refuses_exit_3_and_writes_nothing() {
    let d = scratch("refuse");
    let bad = bad_image(&d);
    let csv = export(&file(&d, "ok.bin", MODES));
    let out = d.join("out.bin");
    let (c, o, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&bad),
        "--csv",
        s(&csv.join("zones.csv")),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 3, "{o}\n{e}");
    assert!(o.contains("key_duplicate"), "{o}\n{e}");
    assert!(!out.exists());
    assert!(!PathBuf::from(format!("{}.partial", out.display())).exists());
}

#[test]
fn an_error_level_problem_refuses_exit_3_and_writes_nothing_upstream() {
    let d = scratch("refuse-upstream");
    let bad = bad_image_upstream(&d);
    let ok = file(&d, "ok.bin", &clean_corpus_upstream());
    let csv = export_as(&ok, &["--family", "upstream"]);
    let out = d.join("out.bin");
    let (c, o, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&bad),
        "--csv",
        s(&csv.join("zones.csv")),
        "--out",
        s(&out),
        "--family",
        "upstream",
    ]);
    assert_eq!(c, 3, "{o}\n{e}");
    assert!(o.contains("no_name"), "{o}\n{e}");
    assert!(!out.exists());
    assert!(!PathBuf::from(format!("{}.partial", out.display())).exists());
}

#[test]
fn validate_exit_codes_upstream() {
    let d = scratch("val-upstream");
    let good = file(&d, "good.bin", &clean_corpus_upstream());
    let bad = bad_image_upstream(&d);
    let (c, o, _) = run(&[
        "codeplug",
        "validate",
        "--file",
        s(&good),
        "--family",
        "upstream",
    ]);
    assert_eq!(c, 0, "{o}");
    let (c, o, _) = run(&[
        "codeplug",
        "validate",
        "--file",
        s(&bad),
        "--family",
        "upstream",
    ]);
    assert_eq!(c, 3);
    assert!(o.contains("no_name"), "{o}");
}

#[test]
fn validate_exit_codes() {
    let d = scratch("val");
    let good = file(&d, "good.bin", CORPUS);
    let bad = bad_image(&d);
    let (c, o, _) = run(&["codeplug", "validate", "--file", s(&good)]);
    assert_eq!(c, 0, "{o}");
    let (c, o, _) = run(&["codeplug", "validate", "--file", s(&bad)]);
    assert_eq!(c, 3);
    assert!(o.contains("key_duplicate"), "{o}");
    let (c, o, _) = run(&["codeplug", "validate", "--file", s(&bad), "--json"]);
    assert_eq!(c, 3);
    let j: serde_json::Value = serde_json::from_str(&o).unwrap();
    assert!(j["errors"].as_u64().unwrap() >= 1);
    assert!(
        j["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["code"] == "key_duplicate" && p["message"].is_string())
    );
}

#[test]
fn an_encoder_refusal_has_its_own_exit_code() {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let c = refusal_exit(
        &EncodeRefused::Encode(dm32_codeplug::model::EncodeError::AreaFull),
        false,
        &mut o,
        &mut e,
    );
    assert_eq!(c, EXIT_ENCODE_REFUSED);
    assert!(c != 0 && c != 2 && c != 3);
    assert!(!e.is_empty());
}

#[test]
fn import_refuses_to_overwrite_out_or_its_partial() {
    let d = scratch("over");
    let img = file(&d, "in.bin", CORPUS);
    let csv = export(&img);
    let out = file(&d, "out.bin", b"keep");
    let (c, _, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 3);
    assert!(e.contains("refusing to overwrite"), "{e}");
    assert_eq!(std::fs::read(&out).unwrap(), b"keep");
    let out2 = d.join("o2.bin");
    let part = file(&d, "o2.bin.partial", b"keep");
    let (c, ..) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out2),
    ]);
    assert_eq!(c, 3);
    assert_eq!(std::fs::read(&part).unwrap(), b"keep");
    assert!(!out2.exists());
}

#[test]
fn import_with_no_csv_files_exits_3() {
    let d = scratch("empty");
    let img = file(&d, "in.bin", CORPUS);
    let empty = d.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let out = d.join("o.bin");
    let (c, ..) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&empty),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 3);
    assert!(!out.exists());
}

#[test]
fn show_what_systems_keyring_dtmf_aprs() {
    let d = scratch("show");
    let img = file(&d, "modes.bin", MODES);
    for (what, head) in [
        ("systems", "Number"),
        ("keyring", "Slot"),
        ("dtmf", "Number"),
        ("aprs", "Number"),
    ] {
        let (c, o, e) = run(&["codeplug", "show", "--file", s(&img), "--what", what]);
        assert_eq!(c, 0, "{what}: {e}");
        assert!(o.contains(head), "{what}: {o}");
    }
    let (_, o, _) = run(&["codeplug", "show", "--file", s(&img), "--what", "keyring"]);
    assert!(o.lines().count() > 2, "keys listed: {o}");
    let (_, o, _) = run(&["codeplug", "show", "--file", s(&img), "--what", "systems"]);
    assert!(o.contains("yes") || o.contains("no"), "{o}");
}

fn rows(o: &str) -> Vec<Vec<String>> {
    o.lines()
        .map(|l| l.split_whitespace().map(String::from).collect())
        .collect()
}

#[test]
fn show_systems_secret_column_and_json_flag_come_from_the_raw_model() {
    let d = scratch("sec");
    let img = file(&d, "modes.bin", MODES);
    let (c, o, _) = run(&["codeplug", "show", "--file", s(&img), "--what", "systems"]);
    assert_eq!(c, 0);
    let r = rows(&o);
    let by_name = |n: &str| {
        r.iter()
            .find(|x| x.contains(&n.to_string()))
            .unwrap()
            .clone()
    };
    assert_eq!(by_name("Alpha").last().unwrap(), "yes");
    assert_eq!(by_name("Bravo").last().unwrap(), "yes");
    assert_eq!(by_name("Metro").last().unwrap(), "no");
    let (c, o, _) = run(&["codeplug", "show", "--file", s(&img), "--json"]);
    assert_eq!(c, 0);
    let j: serde_json::Value = serde_json::from_str(&o).unwrap();
    let flags: Vec<(u64, bool)> = j["systems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["number"].as_u64().unwrap(),
                s["has_secret"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(flags, vec![(1, true), (2, true), (3, false), (5, true)]);
}

#[test]
fn files_matching_no_table_refuse_and_write_nothing() {
    let d = scratch("notable");
    let img = file(&d, "in.bin", CORPUS);
    let junk = file(&d, "notes.csv", b"a,b\n1,2\n");
    let out = d.join("o.bin");
    let (c, o, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&junk),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 3);
    assert!(o.contains("notes.csv"), "{o}");
    assert!(e.contains("not_a_table"), "{e}");
    assert!(!out.exists() && !PathBuf::from(format!("{}.partial", out.display())).exists());
}

#[test]
fn a_leftover_partial_is_called_incomplete() {
    let d = scratch("part");
    let img = file(&d, "in.bin", CORPUS);
    let csv = export(&img);
    let out = d.join("o.bin");
    file(&d, "o.bin.partial", b"x");
    let (c, _, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 3);
    assert!(
        e.contains("o.bin.partial exists")
            && e.contains("interrupted")
            && e.contains("Delete it and run again"),
        "{e}"
    );
    // export-csv names the leftover the same way
    let dir = scratch("part2");
    file(&dir, "zones.csv.partial", b"x");
    let (c, _, e) = run(&[
        "codeplug",
        "export-csv",
        "--file",
        s(&img),
        "--out",
        s(&dir),
    ]);
    assert_eq!(c, 3);
    assert!(
        e.contains("zones.csv.partial exists") && e.contains("incomplete"),
        "{e}"
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

#[test]
fn the_raw_corpus_round_trip_reports_exactly_what_the_csv_cannot_carry() {
    let d = scratch("raw");
    let img = file(&d, "in.bin", CORPUS);
    let csv = export(&img);
    let out = d.join("o.bin");
    let (c, o, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 0, "{o}\n{e}");
    for line in [
        "contacts.csv: contacts: 0 added, 6 updated, 0 removed",
        "rx-group-lists.csv: rxLists: 0 added, 2 updated, 0 removed",
        "aprs.csv: aprs: 0 added, 3 updated, 0 removed",
        "channels.csv: channels: 0 added, 28 updated, 0 removed",
        "zones.csv: zones: 0 added, 3 updated, 0 removed",
        "  row 26, column \"APRS\": unknown_ref: No record named \"#2\".",
    ] {
        assert!(o.lines().any(|l| l == line), "missing {line:?} in\n{o}");
    }
    assert!(
        e.contains("1 import problem (0 rows skipped), 0 unknown columns"),
        "{e}"
    );
    // nothing removed, no channel lost; the unknown-mode channel comes back plain
    let before = decode(&Image::from_bytes(CORPUS), Family::Fork);
    let after = decode(
        &Image::from_bytes(&std::fs::read(&out).unwrap()),
        Family::Fork,
    );
    assert_eq!(before.channels().len(), after.channels().len());
    let unknown = |cp: &dm32_codeplug::model::Codeplug| {
        cp.channels()
            .iter()
            .filter(|c| c.kind_id().is_some() && c.kind().is_none())
            .count()
    };
    assert_eq!((unknown(&before), unknown(&after)), (1, 0));
    // and the import says so, by number only (channel 30 of the corpus; never its name)
    let note: Vec<&str> = e
        .lines()
        .filter(|l| l.contains("mode the editor does not know"))
        .collect();
    assert_eq!(note.len(), 1, "{e}");
    assert!(note[0].ends_with(": 30"), "{e}");
    assert!(!note[0].contains("Unknown Kind"), "{e}");
}

#[test]
fn a_clean_import_prints_no_unknown_mode_note() {
    let d = scratch("nonote");
    let img = file(&d, "in.bin", MODES);
    let csv = export(&img);
    let out = d.join("o.bin");
    let (c, o, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 0, "{o}\n{e}");
    assert!(!e.contains("mode the editor does not know"), "{e}");
}

#[test]
fn import_problems_write_by_default_and_refuse_with_strict() {
    let d = scratch("strict");
    let img = file(&d, "in.bin", CORPUS);
    let csv = export(&img);
    let out = d.join("o.bin");
    let (c, _, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 0);
    assert!(
        e.contains("1 import problem (0 rows skipped), 0 unknown columns \u{2014} see above"),
        "{e}"
    );
    assert!(out.exists());
    let out2 = d.join("o2.bin");
    let (c, o, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out2),
        "--strict",
    ]);
    assert_eq!(c, 3);
    assert!(o.contains("unknown_ref"), "{o}");
    assert!(e.contains("--strict"), "{e}");
    assert!(!out2.exists() && !PathBuf::from(format!("{}.partial", out2.display())).exists());
    // a clean import is fine under --strict, and still prints the (zero) summary
    let clean = file(&d, "clean.bin", &clean_corpus());
    let ccsv = export(&clean);
    let out3 = d.join("o3.bin");
    let (c, _, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&clean),
        "--csv",
        s(&ccsv),
        "--out",
        s(&out3),
        "--strict",
    ]);
    assert_eq!(c, 0, "{e}");
    assert!(
        e.contains("0 import problems (0 rows skipped), 0 unknown columns"),
        "{e}"
    );
}

#[test]
fn a_flash_dump_base_is_refused() {
    let d = scratch("flash");
    let mut flash = vec![0xFFu8; 0x100_0000];
    flash[0x70_0000..0x70_0000 + CORPUS.len()].copy_from_slice(CORPUS);
    let img = file(&d, "flash.bin", &flash);
    let csv = export(&img);
    let out = d.join("o.bin");
    let (c, _, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 3, "{e}");
    assert!(
        e.contains("import-csv needs a full codeplug image (from `codeplug read`); ")
            && e.contains("is a 16 MiB flash dump; nothing was written"),
        "{e}"
    );
    assert!(!out.exists() && !PathBuf::from(format!("{}.partial", out.display())).exists());
}

#[test]
fn an_eeprom_base_is_refused() {
    let d = scratch("eeprom");
    let img = file(&d, "eeprom.bin", &clean_corpus()[..0x1_0000]);
    let csv = export(&img);
    let out = d.join("o.bin");
    let (c, _, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 3, "{e}");
    assert!(
        e.contains("import-csv needs a full codeplug image (from `codeplug read`); ")
            && e.contains("is a 64 KiB EEPROM dump; nothing was written"),
        "{e}"
    );
    assert!(!out.exists() && !PathBuf::from(format!("{}.partial", out.display())).exists());
}

#[test]
fn a_short_odd_sized_base_is_refused_too() {
    let d = scratch("odd");
    let img = file(&d, "odd.bin", &CORPUS[..0x2000]);
    let csv = export(&file(&d, "ok.bin", CORPUS));
    let out = d.join("o.bin");
    let (c, _, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 3, "{e}");
    assert!(!out.exists());
}

#[test]
fn directory_scans_skip_dotfiles_and_appledouble_forks() {
    let d = scratch("dots");
    let clean = file(&d, "clean.bin", &clean_corpus());
    let csv = export(&clean);
    // macOS leaves `._zones.csv` (binary) beside a copied CSV; a hidden file is not an import
    std::fs::write(
        csv.join("._zones.csv"),
        [0x00u8, 0x05, 0x16, 0x07, 0xFF, 0xFE],
    )
    .unwrap();
    std::fs::write(csv.join(".hidden.csv"), [0xFFu8, 0xFE]).unwrap();
    let out = d.join("o.bin");
    let (c, o, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&clean),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 0, "{o}\n{e}");
    assert!(out.exists());
    assert!(!o.contains("._zones") && !o.contains(".hidden"), "{o}");
}

#[test]
fn a_file_that_is_not_utf8_is_refused_by_name_and_nothing_is_written() {
    let d = scratch("utf16");
    let clean = file(&d, "clean.bin", &clean_corpus());
    let bad = file(&d, "contacts.csv", &[0xFF, 0xFE, b'N', 0, b'a', 0]);
    let out = d.join("o.bin");
    // named explicitly
    let (c, _, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&clean),
        "--csv",
        s(&bad),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 3, "{e}");
    assert!(
        e.contains(&format!(
            "{} is not UTF-8 text (an Excel export? save it as CSV UTF-8)",
            bad.display()
        )),
        "{e}"
    );
    assert!(!out.exists() && !PathBuf::from(format!("{}.partial", out.display())).exists());
    // scanned in a directory (not hidden)
    let dir = d.join("scan");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("contacts.csv"), [0xFFu8, 0xFE, b'N', 0]).unwrap();
    let (c, _, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&clean),
        "--csv",
        s(&dir),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 3, "{e}");
    assert!(e.contains("is not UTF-8 text"), "{e}");
    assert!(!out.exists());
}

#[test]
fn an_integrity_refusal_and_a_redacted_model_exit_4() {
    use dm32_codeplug::integrity::IntegrityProblem;
    let p = IntegrityProblem {
        table: "zones",
        number: 1,
        field: "channels",
        detail: "refers to channel 1, which no record has".into(),
    };
    for r in [
        EncodeRefused::Integrity(vec![p]),
        EncodeRefused::Encode(dm32_codeplug::model::EncodeError::Redacted),
    ] {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let c = refusal_exit(&r, false, &mut o, &mut e);
        assert_eq!(c, EXIT_ENCODE_REFUSED);
        let e = String::from_utf8(e).unwrap();
        assert!(e.contains("nothing was written"), "{e}");
        let (mut o, mut e) = (Vec::new(), Vec::new());
        assert_eq!(refusal_exit(&r, true, &mut o, &mut e), EXIT_ENCODE_REFUSED);
        let j: serde_json::Value = serde_json::from_slice(&o).unwrap();
        assert_eq!(j["status"], "refused");
    }
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let p = IntegrityProblem {
        table: "zones",
        number: 1,
        field: "channels",
        detail: "x".into(),
    };
    refusal_exit(&EncodeRefused::Integrity(vec![p]), false, &mut o, &mut e);
    let o = String::from_utf8(o).unwrap();
    assert!(
        o.contains("zones") && o.contains("1") && o.contains("channels"),
        "{o}"
    );
}
#[test]
fn strict_also_refuses_unknown_columns() {
    let d = scratch("unk");
    let clean = file(&d, "clean.bin", &clean_corpus());
    let csv = export(&clean);
    let text = std::fs::read_to_string(csv.join("zones.csv")).unwrap();
    let mut lines = text.lines();
    let mut body = format!("{},Foo\n", lines.next().unwrap());
    for l in lines {
        body.push_str(&format!("{l},x\n"));
    }
    let only = d.join("only");
    std::fs::create_dir_all(&only).unwrap();
    std::fs::write(only.join("zones.csv"), body).unwrap();
    let out = d.join("o.bin");
    let (c, o, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&clean),
        "--csv",
        s(&only),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 0, "{o}\n{e}");
    assert!(
        e.contains("0 import problems (0 rows skipped), 1 unknown column \u{2014} see above"),
        "{e}"
    );
    let out2 = d.join("o2.bin");
    let (c, _, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&clean),
        "--csv",
        s(&only),
        "--out",
        s(&out2),
        "--strict",
    ]);
    assert_eq!(c, 3, "{e}");
    assert!(
        e.contains("--strict") && e.contains("1 unknown column"),
        "{e}"
    );
    assert!(!out2.exists() && !PathBuf::from(format!("{}.partial", out2.display())).exists());
}

#[test]
fn export_csv_leftover_partial_says_delete_it() {
    // import/export leftovers are always incomplete
    let d = scratch("expart");
    let img = file(&d, "in.bin", CORPUS);
    let dir = scratch("expart2");
    file(&dir, "zones.csv.partial", b"x");
    let (c, _, e) = run(&[
        "codeplug",
        "export-csv",
        "--file",
        s(&img),
        "--out",
        s(&dir),
    ]);
    assert_eq!(c, 3);
    assert!(
        e.contains("incomplete") && e.contains("Delete it and run again"),
        "{e}"
    );
    assert!(!e.contains("rename it"), "{e}");
}

/// Ruling F-a, the CLI's edit path: CSV rows whose channels need a mode stored in the settings area, imported into
/// an image whose area cannot be read (Bad), are refused by the encoder (exit 4, nothing written, not even the
/// partial): never given a fresh area that would replace the radio's and any keys it holds.
#[test]
fn import_needing_an_unreadable_area_is_refused() {
    import_needing_area_is_refused(AreaKind::Bad);
}

/// The same rows into an image whose area newer firmware wrote: the encoder keeps the web app's behaviour (its
/// goldens pin it): the area is carried unchanged, the mode is not saved, and validate's `mode_area_newer` warning
/// says so on the way. Not silent; the editor's own edit is refused instead (`guard_area`).
#[test]
fn import_needing_a_newer_area_warns_and_carries_the_area() {
    let (d, img, csv) = area_image(AreaKind::Newer, true);
    let out = d.join("out.bin");
    let (c, o, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 0, "{o}\n{e}");
    assert!(
        format!("{o}{e}").contains("Systems and channel modes are not saved"),
        "{o}\n{e}"
    );
    let (kv, size) = (dm32_codeplug::kv::KV_ADDR, dm32_codeplug::kv::KV_SIZE);
    let got = std::fs::read(&out).unwrap();
    let was = std::fs::read(&img).unwrap();
    assert!(
        got[kv..kv + size] == was[kv..kv + size],
        "the Newer area is carried as it is"
    );
}

/// An unchanged import into a Newer-area image still works: the area is carried as it is.
#[test]
fn unchanged_import_into_a_newer_area_still_writes() {
    let (d, img, csv) = area_image(AreaKind::Newer, false);
    let out = d.join("out.bin");
    let (c, o, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, 0, "{o}\n{e}");
    let (kv, size) = (dm32_codeplug::kv::KV_ADDR, dm32_codeplug::kv::KV_SIZE);
    let got = std::fs::read(&out).unwrap();
    let was = std::fs::read(&img).unwrap();
    assert!(
        got[kv..kv + size] == was[kv..kv + size],
        "the Newer area is carried as it is"
    );
}

#[derive(Clone, Copy)]
enum AreaKind {
    Bad,
    Newer,
}

/// The modes corpus with a Bad or Newer settings area, written to a scratch dir, and its own CSV (every channel
/// plain: the modes are in the area this build does not decode), with channel 1 made NXDN when `nxdn`.
fn area_image(kind: AreaKind, nxdn: bool) -> (PathBuf, PathBuf, PathBuf) {
    use dm32_codeplug::kv::{AreaState, KV_ADDR, KV_SIZE, KV_VERSION, parse_area};
    let d = scratch("area");
    let mut bytes = MODES.to_vec();
    let sector = &mut bytes[KV_ADDR..KV_ADDR + KV_SIZE];
    sector.fill(0);
    let want = match kind {
        AreaKind::Bad => AreaState::Bad,
        AreaKind::Newer => {
            sector[..4].copy_from_slice(b"RFKV");
            sector[4] = KV_VERSION + 1;
            AreaState::Newer
        }
    };
    assert_eq!(
        parse_area(bytes[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap()).state,
        want
    );
    let img = file(&d, "area.bin", &bytes);
    let csv = export(&img);
    if nxdn {
        let ch = csv.join("channels.csv");
        let text = std::fs::read_to_string(&ch).unwrap();
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        let mut cells: Vec<&str> = lines[1].splitn(4, ',').collect();
        assert_eq!(cells[2], "FM", "{}", lines[1]);
        cells[2] = "NXDN";
        lines[1] = cells.join(",");
        std::fs::write(&ch, lines.join("\n") + "\n").unwrap();
    }
    (d, img, csv)
}

fn import_needing_area_is_refused(kind: AreaKind) {
    let (d, img, csv) = area_image(kind, true);
    let out = d.join("out.bin");
    let (c, o, e) = run(&[
        "codeplug",
        "import-csv",
        "--file",
        s(&img),
        "--csv",
        s(&csv),
        "--out",
        s(&out),
    ]);
    assert_eq!(c, EXIT_ENCODE_REFUSED, "{o}\n{e}");
    assert!(matches!(kind, AreaKind::Bad));
    assert!(e.contains("settings area can't be read"), "{o}\n{e}");
    assert!(!out.exists(), "nothing written");
    assert!(
        !out.with_extension("bin.partial").exists(),
        "not even the partial"
    );
}
