//! `codeplug migrate-check`, and the firmware family the codeplug commands read with (`--family`, the image's markers,
//! the radio's family over a port): spec §8.2-8.3.
#[path = "common/bin.rs"]
mod isolated;
use std::path::{Path, PathBuf};

use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::model::{decode, encode};
use dm32_codeplug::records::Channel;
use dm32_proto::cps::CpsTiming;
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimRadio};
use rf_tui::codeplug_cmd::{
    EXIT_CLASS_A, EXIT_NEEDS_FAMILY, NEUTRAL_NOTE, Source, What, run_show_with,
};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");
const UPSTREAM: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");

fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-mig-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn file(name: &str, bytes: &[u8]) -> PathBuf {
    let p = scratch(name).join("cp.bin");
    std::fs::write(&p, bytes).unwrap();
    p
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

/// A codeplug with one plain FM channel: no marker of either family.
fn neutral() -> Vec<u8> {
    let mut cp = decode(&Image::blank(), Family::Fork);
    let n = cp.add_channel(Channel::new_js()).unwrap();
    cp.edit_channel(n, |c| c.name = "Simplex".into()).unwrap();
    encode(&cp).unwrap().bytes().to_vec()
}

/// The lines of `out` from the heading starting `class (x)` to the next heading.
fn section<'a>(out: &'a str, class: &str) -> Vec<&'a str> {
    let mut lines = out.lines().skip_while(|l| !l.starts_with(class));
    let mut v = Vec::new();
    if lines.next().is_some() {
        v.extend(lines.take_while(|l| l.starts_with("  ")));
    }
    v
}

#[test]
fn migrate_check_lists_by_class() {
    // the fork's corpus: AM, parked kinds, power, squelch, APRS frequencies; nothing that transmits in the clear
    let f = file("corpus", CORPUS);
    let (code, out, err) = run(&[
        "codeplug",
        "migrate-check",
        "--file",
        s(&f),
        "--to",
        "upstream",
    ]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        out.contains("made for the DM32-nxdn-p25 fork, read by upstream RadioFoundry"),
        "{out}"
    );
    assert!(section(&out, "class (a)").is_empty(), "{out}");
    let b = section(&out, "class (b)");
    assert!(!b.is_empty(), "{out}");
    assert!(
        b.iter().any(|l| l.trim_start().starts_with("B3 channel ")),
        "{out}"
    );
    assert!(
        b.iter().any(|l| l.trim_start().starts_with("B4 channel ")),
        "{out}"
    );
    // headings in class order, each line under its own class
    let (pb, pc) = (
        out.find("class (b)").unwrap(),
        out.find("0 class (a)").unwrap(),
    );
    assert!(pb < pc, "{out}");
    assert!(
        out.contains(&format!("0 class (a), {} class (b), 0 class (c)", b.len())),
        "{out}"
    );
    // the same family: nothing to list
    let (code, out, _) = run(&["codeplug", "migrate-check", "--file", s(&f), "--to", "fork"]);
    assert_eq!(code, 0);
    assert!(out.contains("nothing reads differently"), "{out}");
}

#[test]
fn class_a_exit_4() {
    // the fork's modes corpus: per-channel DMR AES and Basic privacy (A1, A2)
    let f = file("modes", MODES);
    let (code, out, err) = run(&[
        "codeplug",
        "migrate-check",
        "--file",
        s(&f),
        "--to",
        "upstream",
    ]);
    assert_eq!(code, EXIT_CLASS_A, "{out}{err}");
    let a = section(&out, "class (a)");
    assert!(
        a.iter().any(|l| l.trim_start().starts_with("A1 channel ")),
        "{out}"
    );
    assert!(
        a.iter().any(|l| l.trim_start().starts_with("A2 channel ")),
        "{out}"
    );
    assert!(
        section(&out, "class (c)")
            .iter()
            .any(|l| l.contains("C1 keyring key")),
        "{out}"
    );
    assert!(err.contains("may transmit in the clear"), "{err}");
    // upstream's corpus on a fork radio: an NXDN scrambler channel (U2, class (a) by ruling)
    let f = file("upstream", UPSTREAM);
    let (code, out, err) = run(&[
        "codeplug",
        "migrate-check",
        "--file",
        s(&f),
        "--to",
        "fork",
        "--family",
        "upstream",
    ]);
    assert_eq!(code, EXIT_CLASS_A, "{out}{err}");
    assert!(
        section(&out, "class (a)")
            .iter()
            .any(|l| l.trim_start().starts_with("U2 channel ")),
        "{out}"
    );
    // never a key byte: the corpus' key IDs and names only
    assert!(!out.contains("0x"), "{out}");
}

#[test]
fn neutral_needs_family_flag() {
    // migrate-check: a file with no family's sign says nothing of which family it was made for
    let f = file("neutral", &neutral());
    let (code, out, err) = run(&[
        "codeplug",
        "migrate-check",
        "--file",
        s(&f),
        "--to",
        "upstream",
    ]);
    assert_eq!(code, EXIT_NEEDS_FAMILY, "{out}{err}");
    assert!(err.contains("no sign of either firmware family"), "{err}");
    assert!(err.contains("--family fork"), "{err}");
    assert!(out.is_empty(), "{out}");
    // with the flag: read, and the plain channel lists no hit
    let (code, out, err) = run(&[
        "codeplug",
        "migrate-check",
        "--file",
        s(&f),
        "--to",
        "upstream",
        "--family",
        "fork",
    ]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        out.contains("0 class (a), 0 class (b), 0 class (c)"),
        "{out}"
    );
}

/// Ruling R13: show, validate and export-csv read a file with no family's sign as the fork's, with a note.
#[test]
fn neutral_reads_as_fork_with_a_note() {
    let f = file("neutral", &neutral());
    for args in [
        vec!["codeplug", "show", "--file", s(&f)],
        vec!["codeplug", "validate", "--file", s(&f)],
    ] {
        let (code, out, err) = run(&args);
        assert_eq!(code, 0, "{args:?}: {out}{err}");
        assert!(err.contains(NEUTRAL_NOTE), "{err}");
        assert!(err.contains("--family upstream"), "{err}");
    }
    let dir = scratch("csv").join("out");
    let (code, _, err) = run(&["codeplug", "export-csv", "--file", s(&f), "--out", s(&dir)]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains(NEUTRAL_NOTE), "{err}");
    // --family upstream: read as upstream's, no note
    let (code, out, err) = run(&["codeplug", "show", "--file", s(&f), "--family", "upstream"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Simplex"), "{out}");
    assert!(!err.contains(NEUTRAL_NOTE), "{err}");
}

/// `import-csv` of a file with no family's sign refuses before writing anything, naming `--family`; with
/// `--family fork` or `--family upstream` it imports as before.
#[test]
fn import_csv_neutral_needs_family() {
    let f = file("neutral-imp", &neutral());
    let dir = scratch("csv-imp").join("out");
    let (code, _, err) = run(&["codeplug", "export-csv", "--file", s(&f), "--out", s(&dir)]);
    assert_eq!(code, 0, "{err}");
    let out = scratch("imp").join("new.bin");
    let args = |extra: &[&'static str]| {
        let mut a = vec![
            "codeplug",
            "import-csv",
            "--file",
            s(&f),
            "--csv",
            s(&dir),
            "--out",
            s(&out),
        ];
        a.extend_from_slice(extra);
        a
    };
    let (code, o, err) = run(&args(&[]));
    assert_eq!(code, EXIT_NEEDS_FAMILY, "{o}{err}");
    assert!(err.contains("--family"), "{err}");
    assert!(!out.exists(), "nothing written");
    assert!(!out.with_extension("bin.partial").exists());
    for fam in ["fork", "upstream"] {
        let _ = std::fs::remove_file(&out);
        let (code, _, err) = run(&args(&["--family", fam]));
        assert_eq!(code, 0, "{fam}: {err}");
        assert!(out.exists(), "{fam}");
    }
}

#[test]
fn mixed_needs_family_flag() {
    // upstream's corpus holds a fork keyring key and a fork kind on purpose: both families' signs
    let f = file("mixed", UPSTREAM);
    let (code, _, err) = run(&["codeplug", "show", "--file", s(&f)]);
    assert_eq!(code, EXIT_NEEDS_FAMILY, "{err}");
    assert!(err.contains("signs of both firmware families"), "{err}");
    assert!(err.contains("migrate-check"), "{err}");
    let (code, out, err) = run(&["codeplug", "show", "--file", s(&f), "--family", "upstream"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("AES"), "{out}");
}

/// Finding 3: a mixed image read as the family of `--to` is still checked: its records made for the other family.
#[test]
fn mixed_image_is_checked_as_its_target_family() {
    let f = file("mixed-fork", UPSTREAM);
    let (code, out, err) = run(&[
        "codeplug",
        "migrate-check",
        "--file",
        s(&f),
        "--to",
        "fork",
        "--family",
        "fork",
    ]);
    assert_eq!(code, EXIT_CLASS_A, "{out}{err}");
    assert!(!out.contains("nothing reads differently"), "{out}");
    assert!(out.contains("signs of both firmware families"), "{out}");
    assert!(
        out.contains("made for upstream RadioFoundry, read by the DM32-nxdn-p25 fork"),
        "{out}"
    );
    assert!(
        section(&out, "class (a)")
            .iter()
            .any(|l| l.trim_start().starts_with("U2 channel ")),
        "{out}"
    );
    // and the other way: the fork's records in it, on an upstream radio
    let (code, out, err) = run(&[
        "codeplug",
        "migrate-check",
        "--file",
        s(&f),
        "--to",
        "upstream",
        "--family",
        "upstream",
    ]);
    assert!(code == 0 || code == EXIT_CLASS_A, "{out}{err}");
    assert!(
        out.contains("made for the DM32-nxdn-p25 fork, read by upstream RadioFoundry"),
        "{out}"
    );
    assert!(
        section(&out, "class (c)")
            .iter()
            .any(|l| l.contains("C1 keyring key")),
        "{out}"
    );
}

#[test]
fn file_family_from_markers() {
    // the fork's modes corpus reads as the fork's without --family (its AM channel shows as AM)
    let f = file("modes-show", MODES);
    let (code, out, err) = run(&["codeplug", "show", "--file", s(&f)]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(" AM "), "{out}");
}

fn show_port(cfg: SimConfig, family: Option<Family>) -> (i32, String, String) {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let src = Source::Port {
        open: Box::new(move |_| Ok(Box::new(SimRadio::new(cfg)) as Box<dyn Transport>)),
        port: "fake".into(),
        timing: CpsTiming::fast(),
    };
    let code = run_show_with(src, What::Channels, false, family, &mut o, &mut e);
    (
        code,
        String::from_utf8(o).unwrap(),
        String::from_utf8(e).unwrap(),
    )
}

/// Ruling R4: `show` over a port reads with the radio's family; an Unknown radio needs `--family`.
#[test]
fn port_reads_with_the_radios_family() {
    // upstream's corpus on an upstream radio: its kind-5 channels are AES (the fork would call them AM)
    let (code, out, err) = show_port(SimConfig::upstream().with_codeplug(UPSTREAM), None);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(" AES "), "{out}");
    assert!(!out.contains(" AM "), "{out}");
    // the same image on a fork radio: AM
    let (code, out, err) = show_port(SimConfig::firmware_dm32().with_codeplug(UPSTREAM), None);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(" AM "), "{out}");
    // an Unknown radio: refused without --family, read with it
    let (code, out, err) = show_port(SimConfig::jsfake_dm32().with_codeplug(CORPUS), None);
    assert_eq!(code, EXIT_NEEDS_FAMILY, "{out}{err}");
    assert!(
        err.contains("cannot tell whether the radio's firmware"),
        "{err}"
    );
    let (code, _, err) = show_port(
        SimConfig::jsfake_dm32().with_codeplug(CORPUS),
        Some(Family::Fork),
    );
    assert_eq!(code, 0, "{err}");
    // --family against the radio's: read as asked, with a warning
    let (code, _, err) = show_port(
        SimConfig::firmware_dm32().with_codeplug(CORPUS),
        Some(Family::Upstream),
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        err.contains("warning: reading the codeplug as upstream RadioFoundry's"),
        "{err}"
    );
}
