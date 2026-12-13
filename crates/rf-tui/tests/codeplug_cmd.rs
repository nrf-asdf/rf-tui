use dm32_codeplug::Family;
use std::path::{Path, PathBuf};

use dm32_codeplug::csv::export_all;
use dm32_codeplug::image::{CODEPLUG_SPAN, DM32_PHYS_BASE, EDITOR_REGIONS, Image};

/// The USB network `codeplug.bin` (editor/files.js TFTP_SIZE).
const TFTP_SIZE: usize = 0xAEE60;
use dm32_codeplug::kv::AreaState;
use dm32_codeplug::model::decode;
use dm32_proto::cps::CpsTiming;
use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimRadio, VfoSettings};
use rf_tui::codeplug_cmd::{
    Source, What, abandon_message, classify_file, run_export_csv_with, run_read_with,
    run_show_with, run_validate_with,
};
use rf_tui::safe_write::CommitOps;

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const MODES: &[u8] = include_bytes!("../../../conformance/codeplug/modes-corpus.bin");
const CORPUS_JSON: &str = include_str!("../../../conformance/codeplug/corpus.json");

/// serde_json tells 0 from 0.0; JS does not (same normalisation as the codeplug crate's test).
fn canon(v: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e15 => Value::from(f as i64),
            _ => Value::Number(n),
        },
        Value::Array(a) => Value::Array(a.into_iter().map(canon).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, canon(v))).collect()),
        v => v,
    }
}

fn scratch(name: &str) -> PathBuf {
    // one directory per call: tests run in parallel and must never share (or delete) each other's
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("dm32-cp-{}-{n}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn partial(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".partial");
    PathBuf::from(s)
}

fn read(cfg: SimConfig, out: &Path) -> (i32, String, String) {
    read_path(cfg, out, false)
}

/// `codeplug read --cps`: the X path's own faults (an `R` refused, an I/O error after some `R`s).
fn read_x(cfg: SimConfig, out: &Path) -> (i32, String, String) {
    read_path(cfg, out, true)
}

fn read_path(cfg: SimConfig, out: &Path, cps: bool) -> (i32, String, String) {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_read_with(
        move |_| Ok(Box::new(SimRadio::new(cfg)) as Box<dyn Transport>),
        "fake",
        out,
        CpsTiming::fast(),
        cps,
        &CommitOps::real(),
        &mut o,
        &mut e,
    );
    (
        code,
        String::from_utf8(o).unwrap(),
        String::from_utf8(e).unwrap(),
    )
}

fn corpus_file(name: &str, bytes: &[u8]) -> PathBuf {
    let p = scratch(name).join("in.bin");
    std::fs::write(&p, bytes).unwrap();
    p
}

fn show(src: Source, what: What, json: bool) -> (i32, String, String) {
    show_as(src, what, json, None)
}

/// `show --family`: a file with no sign of either family (an empty one, a blank settings area) needs it.
fn show_as(src: Source, what: What, json: bool, family: Option<Family>) -> (i32, String, String) {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_show_with(src, what, json, family, &mut o, &mut e);
    (
        code,
        String::from_utf8(o).unwrap(),
        String::from_utf8(e).unwrap(),
    )
}

#[test]
fn read_from_sim_equals_corpus() {
    let f = scratch("read").join("cp.bin");
    // a radio with its VFO set: the read carries the live "VFO A" record at 0x7590, not the stored bytes
    let cfg = SimConfig::firmware_dm32()
        .with_codeplug(CORPUS)
        .with_vfo(VfoSettings::example());
    let ov = cfg.vfo_record().unwrap();
    let mut want = vec![0xFF; CODEPLUG_SPAN];
    for (a, b) in EDITOR_REGIONS {
        want[a..b].copy_from_slice(&CORPUS[a..b]);
    }
    want[0x7590..0x7590 + ov.len()].copy_from_slice(&ov);
    let (code, out, err) = read(cfg, &f);
    assert_eq!(code, 0, "{err}");
    let got = std::fs::read(&f).unwrap();
    assert_eq!(got.len(), CODEPLUG_SPAN);
    assert_eq!(got, want);
    assert!(!partial(&f).exists());
    assert!(out.contains("sha256 "), "{out}");
    assert!(out.contains(&format!("{CODEPLUG_SPAN} bytes")), "{out}");
}

#[test]
fn read_refuses_existing_out() {
    let f = scratch("readow").join("cp.bin");
    std::fs::write(&f, b"keep").unwrap();
    let (code, _, err) = read(SimConfig::firmware_dm32(), &f);
    assert_eq!(code, 3);
    assert!(err.contains("refusing to overwrite"), "{err}");
    assert_eq!(std::fs::read(&f).unwrap(), b"keep");
}

#[test]
fn read_leftover_partial_may_be_complete_so_it_says_rename_or_delete() {
    let f = scratch("readpart").join("cp.bin");
    std::fs::write(partial(&f), b"old").unwrap();
    let (code, _, err) = read(SimConfig::firmware_dm32(), &f);
    assert_eq!(code, 3);
    assert!(
        err.contains("exists from an earlier run")
            && err.contains("rename it to keep it")
            && err.contains("otherwise it is incomplete")
            && err.contains("Nothing was written"),
        "{err}"
    );
    assert!(!err.contains("Delete it and run again"), "{err}");
    assert_eq!(std::fs::read(partial(&f)).unwrap(), b"old");
    assert!(!f.exists());
}

#[cfg(unix)]
#[test]
fn read_counts_a_dangling_symlink_as_existing() {
    let d = scratch("readlink");
    let f = d.join("cp.bin");
    std::os::unix::fs::symlink(d.join("nowhere"), &f).unwrap();
    let (code, _, err) = read(SimConfig::firmware_dm32(), &f);
    assert_eq!(code, 3);
    assert!(err.contains("refusing to overwrite"), "{err}");
}

#[test]
fn read_interrupted_saves_nothing() {
    let f = scratch("readint").join("cp.bin");
    let mut cfg = SimConfig::firmware_dm32().with_codeplug(CORPUS);
    // Regions 1 (0x80..0x6060) read fine; region 2 starts at 0x7500 and is refused.
    cfg.faults.refuse_area1_from = Some(DM32_PHYS_BASE + 0x7500);
    let (code, _, err) = read_x(cfg, &f);
    assert_eq!(code, 3, "{err}");
    assert!(!f.exists(), "out must not exist after a failure");
    assert!(err.contains("0x707500"), "address missing: {err}");
    assert!(err.contains("nothing was saved"), "{err}");
    assert!(err.contains("codeplug read failed"), "{err}");
    assert!(!err.contains("dump"), "{err}");
    assert!(!partial(&f).exists(), "no partial may remain");
}

#[test]
fn read_io_error_saves_nothing() {
    let f = scratch("readio").join("cp.bin");
    let mut cfg = SimConfig::firmware_dm32().with_codeplug(CORPUS);
    cfg.faults.io_error_after_reads = Some(2);
    let (code, _, err) = read_x(cfg, &f);
    assert_eq!(code, 3, "{err}");
    assert!(!f.exists());
    assert!(!partial(&f).exists());
    assert!(err.contains("0x70"), "{err}");
}

#[test]
fn show_file_lists_channels() {
    let p = corpus_file("showch", CORPUS);
    let (code, out, err) = show(Source::File(p), What::Channels, false);
    assert_eq!(code, 0, "{err}");
    let cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    let header = out.lines().find(|l| l.starts_with("Number")).expect(&out);
    for col in [
        "Name", "Mode", "RX MHz", "TX MHz", "Power", "Tones/CC", "TS", "Contact",
    ] {
        assert!(header.contains(col), "{header}");
    }
    for e in cp.channels() {
        assert!(
            out.contains(&e.channel.name),
            "missing {}: {out}",
            e.channel.name
        );
    }
    assert!(out.contains("Simplex 1"));
    assert!(out.contains("146.52"));
    assert!(out.contains("DMR"));
    assert!(out.contains("FM"));
    assert!(out.contains("settings area: "), "{out}");
}

#[test]
fn channels_table_shows_power_words() {
    use dm32_codeplug::records::channel_offset;
    let cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    let nums: Vec<u16> = cp
        .channels()
        .iter()
        .take(4)
        .map(|e| e.channel.number())
        .collect();
    assert_eq!(nums.len(), 4, "corpus needs four channels");
    let mut img = Image::from_bytes(CORPUS);
    let want = [(1u8, "Min"), (3, "Low"), (9, "High"), (4, "4")];
    for (&n, (p, _)) in nums.iter().zip(want) {
        img.bytes_mut()[channel_offset(n).2 + 0x19] = p;
    }
    let p = corpus_file("showpower", img.bytes());
    let (code, out, err) = show(Source::File(p.clone()), What::Channels, false);
    assert_eq!(code, 0, "{err}");
    let header = out.lines().find(|l| l.starts_with("Number")).expect(&out);
    let names: Vec<&str> = header
        .split("  ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    assert_eq!(
        names,
        [
            "Number", "Name", "Mode", "Kind", "RX MHz", "TX MHz", "Power", "Tones/CC", "TS",
            "Contact"
        ]
    );
    let col = header.find("Power").unwrap();
    for (&n, (_, word)) in nums.iter().zip(want) {
        let line = out
            .lines()
            .find(|l| l.split_whitespace().next() == Some(&n.to_string()))
            .unwrap_or_else(|| panic!("no row {n}: {out}"));
        let cell: String = line.chars().skip(col).take(5).collect();
        assert_eq!(cell.trim(), word, "channel {n}: {line}");
    }
    let (code, json, _) = show(Source::File(p), What::Channels, true);
    assert_eq!(code, 0);
    assert!(!json.contains("Power"), "json keeps its raw shape");
}

#[test]
fn show_other_tables() {
    let p = corpus_file("showother", CORPUS);
    let cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    for (what, names) in [
        (
            What::Zones,
            cp.zones()
                .iter()
                .map(|z| z.name.clone())
                .collect::<Vec<_>>(),
        ),
        (
            What::Contacts,
            cp.contacts().iter().map(|c| c.name.clone()).collect(),
        ),
        (
            What::RxLists,
            cp.rx_lists().iter().map(|l| l.name.clone()).collect(),
        ),
    ] {
        let (code, out, err) = show(Source::File(p.clone()), what, false);
        assert_eq!(code, 0, "{err}");
        assert!(!names.is_empty());
        for n in names {
            assert!(out.contains(&n), "missing {n}: {out}");
        }
    }
    let (code, out, _) = show(Source::File(p), What::General, false);
    assert_eq!(code, 0);
    assert!(out.contains(&cp.general.callsign), "{out}");
    assert!(
        out.contains(&format!("channels: {}", cp.channels().len())),
        "{out}"
    );
}

#[test]
fn show_json_matches_corpus_json() {
    let p = corpus_file("showjson", CORPUS);
    let (code, out, err) = show(Source::File(p), What::Channels, true);
    assert_eq!(code, 0, "{err}");
    let got: serde_json::Value = serde_json::from_str(&out).unwrap();
    let want: serde_json::Value = serde_json::from_str(CORPUS_JSON).unwrap();
    assert_eq!(canon(got), canon(want["codeplug"].clone()));
    assert!(err.contains("settings area: "), "{err}");
}

#[test]
fn show_from_port_reads_in_memory() {
    let cfg = SimConfig::firmware_dm32().with_codeplug(CORPUS);
    let src = Source::Port {
        open: Box::new(move |_| Ok(Box::new(SimRadio::new(cfg)) as Box<dyn Transport>)),
        port: "fake".into(),
        timing: CpsTiming::fast(),
    };
    let (code, out, err) = show(src, What::Channels, false);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Simplex 1"), "{out}");
}

#[test]
fn show_reports_rfkv_conditions() {
    let general = |img: &[u8], name: &str| {
        let p = corpus_file(name, img);
        // without its settings area the corpus shows no family's sign: --family fork
        let (code, out, _) = show_as(Source::File(p), What::General, false, Some(Family::Fork));
        assert_eq!(code, 0);
        out
    };
    let out = general(CORPUS, "kvvalid");
    assert!(out.contains("settings area: valid"), "{out}");
    let mut img = CORPUS.to_vec();
    img[0xE000..0xF000].fill(0xFF);
    assert!(general(&img, "kvempty").contains("settings area: empty"));
    // A payload byte flipped under a valid header: the CRC no longer matches.
    let mut img = CORPUS.to_vec();
    let hdr = img[0xE005] as usize;
    img[0xE000 + hdr] ^= 0xFF;
    assert_eq!(
        decode(&Image::from_bytes(&img), Family::Fork).kv_state(),
        AreaState::Bad
    );
    assert!(
        general(&img, "kvbad").contains("settings area: bad (not a valid RFKV area; not decoded)")
    );
    // Our magic with a later version.
    let mut img = CORPUS.to_vec();
    img[0xE004] = 2;
    assert_eq!(
        decode(&Image::from_bytes(&img), Family::Fork).kv_state(),
        AreaState::Newer
    );
    assert!(general(&img, "kvnewer").contains("settings area: newer (not decoded)"));
}

#[test]
fn flash_dump_without_codeplug_warns() {
    let p = corpus_file("blankflash", &vec![0xFF; 0x100_0000]);
    let (code, _, err) = show_as(Source::File(p), What::Channels, false, Some(Family::Fork));
    assert_eq!(code, 0);
    assert!(err.contains("window holds no codeplug records"), "{err}");
}

#[test]
fn file_classify_16mib_and_64kib() {
    // 16 MiB: the window at 0x700000.
    let mut flash = vec![0xFF; 0x100_0000];
    flash[0x700000..0x700000 + CORPUS.len()].copy_from_slice(CORPUS);
    let (img, warn) = classify_file(&flash).unwrap();
    assert_eq!(img.bytes(), CORPUS);
    assert!(warn.is_none());
    // 64 KiB: EEPROM only, padded, with a warning.
    let (img, warn) = classify_file(&CORPUS[..0x10000]).unwrap();
    assert_eq!(img.bytes().len(), CODEPLUG_SPAN);
    assert_eq!(&img.bytes()[..0x10000], &CORPUS[..0x10000]);
    assert!(img.bytes()[0x10000..].iter().all(|&b| b == 0xFF));
    let w = warn.expect("warning");
    for k in ["banks 1-7", "contacts", "RX lists"] {
        assert!(w.contains(k), "{w}");
    }
    // Full span and larger: as is.
    let (img, warn) = classify_file(CORPUS).unwrap();
    assert_eq!(img.bytes(), CORPUS);
    assert!(warn.is_none());
    let mut big = CORPUS.to_vec();
    big.extend_from_slice(&[0x55; 0x1000]);
    assert_eq!(classify_file(&big).unwrap().0.bytes().len(), big.len());
    // Anything else: an error.
    for n in [0usize, 1000, 0x10001, TFTP_SIZE - 1] {
        assert!(classify_file(&vec![0; n]).is_err(), "len {n}");
    }
}

#[test]
fn tftp_codeplug_bin_is_padded_like_the_web_app() {
    // editor/files.js: any file of at least TFTP_SIZE (0xAEE60) is an image, padded with 0xFF to the span.
    for n in [TFTP_SIZE, CODEPLUG_SPAN - 1] {
        let (img, warn) = classify_file(&CORPUS[..n]).unwrap();
        assert_eq!(img.bytes().len(), CODEPLUG_SPAN, "len {n}");
        assert_eq!(&img.bytes()[..n], &CORPUS[..n]);
        assert!(img.bytes()[n..].iter().all(|&b| b == 0xFF));
        assert!(warn.is_none(), "{warn:?}");
    }
}

#[test]
fn every_file_is_checked_for_codeplug_evidence_and_never_refused() {
    // an image-sized file with nothing in it, a stock-firmware-looking dump, and an EEPROM-only blank
    for (len, name) in [
        (CODEPLUG_SPAN, "image"),
        (TFTP_SIZE, "tftp"),
        (0x10000, "eeprom"),
    ] {
        let (img, warn) = classify_file(&vec![0xFF; len]).unwrap();
        assert_eq!(img.bytes().len(), CODEPLUG_SPAN, "{name}");
        let w = warn.unwrap_or_else(|| panic!("{name}: no warning"));
        assert!(w.contains("no codeplug records"), "{name}: {w}");
    }
    // and through the command, the exit code is still 0
    let p = corpus_file("blankimage", &vec![0xFF; CODEPLUG_SPAN]);
    let (code, _, err) = show_as(Source::File(p), What::Channels, false, Some(Family::Fork));
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("no codeplug records"), "{err}");
}

/// A radio whose codeplug area is erased (the sim's default area 1 is synthetic noise, not erased flash).
fn blank_radio() -> SimConfig {
    SimConfig::firmware_dm32().with_codeplug(&vec![0xFF; CODEPLUG_SPAN])
}

#[test]
fn read_and_show_port_warn_when_the_image_has_no_codeplug() {
    // a radio whose codeplug area is blank: the image is still written, exit 0, with a stock-firmware hint
    let f = scratch("readblank").join("cp.bin");
    let (code, _, err) = read(blank_radio(), &f);
    assert_eq!(code, 0, "{err}");
    assert!(f.exists());
    assert!(err.contains("no codeplug records"), "{err}");
    assert!(err.contains("stock firmware"), "{err}");
    let (o, mut e) = (&mut Vec::new(), Vec::new());
    let src = Source::Port {
        open: Box::new(|_| Ok(Box::new(SimRadio::new(blank_radio())) as Box<dyn Transport>)),
        port: "fake".into(),
        timing: CpsTiming::fast(),
    };
    assert_eq!(run_show_with(src, What::General, false, None, o, &mut e), 0);
    assert!(String::from_utf8(e).unwrap().contains("stock firmware"));
    // with a codeplug: no warning
    let f = scratch("readfull").join("cp.bin");
    let (code, _, err) = read(SimConfig::firmware_dm32().with_codeplug(CORPUS), &f);
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("no codeplug records"), "{err}");
}

#[test]
fn show_bad_file_length_exits_3() {
    let p = corpus_file("badlen", &[0u8; 1000]);
    let (code, _, err) = show(Source::File(p), What::Channels, false);
    assert_eq!(code, 3);
    assert!(err.contains("1000"), "{err}");
}

#[test]
fn export_csv_writes_six_files() {
    let p = corpus_file("csvok", CORPUS);
    let dir = scratch("csvout").join("new/sub");
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_export_csv_with(Source::File(p), &dir, None, &mut o, &mut e);
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&e));
    let cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    assert_eq!(export_all(&cp).len(), 6);
    for f in export_all(&cp) {
        assert_eq!(
            std::fs::read(dir.join(f.name)).unwrap(),
            f.bytes,
            "{}",
            f.name
        );
    }
}

#[test]
fn export_csv_refuses_existing() {
    let p = corpus_file("csvref", CORPUS);
    let dir = scratch("csvrefout");
    std::fs::write(dir.join("zones.csv"), b"keep").unwrap();
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_export_csv_with(Source::File(p), &dir, None, &mut o, &mut e);
    assert_eq!(code, 3);
    assert!(String::from_utf8_lossy(&e).contains("zones.csv"));
    assert_eq!(std::fs::read(dir.join("zones.csv")).unwrap(), b"keep");
    // None of the others was written.
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

#[test]
fn commit_failure_keeps_complete_partial() {
    let f = scratch("readcommit").join("cp.bin");
    let ops = CommitOps {
        link: |_, _| Err(std::io::Error::other("boom")),
        excl_rename: |_, _| Err(std::io::Error::other("boom")),
    };
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let cfg = SimConfig::firmware_dm32().with_codeplug(CORPUS);
    let code = run_read_with(
        move |_| Ok(Box::new(SimRadio::new(cfg)) as Box<dyn Transport>),
        "fake",
        &f,
        CpsTiming::fast(),
        false,
        &ops,
        &mut o,
        &mut e,
    );
    let err = String::from_utf8(e).unwrap();
    assert_eq!(code, 3, "{err}");
    assert!(!f.exists());
    assert_eq!(
        std::fs::metadata(partial(&f)).unwrap().len() as usize,
        CODEPLUG_SPAN
    );
    assert!(
        err.contains("codeplug read complete but could not commit"),
        "{err}"
    );
    assert!(err.contains("rename"), "{err}");
}

#[test]
fn abandon_messages() {
    let p = Path::new("/x/cp.bin.partial");
    let ok = abandon_message(": cannot write /x/cp.bin.partial: disk full", p, &Ok(()));
    assert_eq!(
        ok,
        "codeplug read failed: cannot write /x/cp.bin.partial: disk full; nothing was saved"
    );
    let bad = abandon_message(
        " at 0x707500: refused",
        p,
        &Err(std::io::Error::other("busy")),
    );
    assert!(
        bad.contains("/x/cp.bin.partial is incomplete and could not be removed: busy"),
        "{bad}"
    );
    assert!(bad.ends_with("delete it"), "{bad}");
    assert!(!bad.contains("nothing was saved"), "{bad}");
}

fn read_with_ops(name: &str, ops: &CommitOps, pre: impl FnOnce(&Path)) -> (i32, String, PathBuf) {
    let f = scratch(name).join("cp.bin");
    pre(&f);
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let cfg = SimConfig::firmware_dm32().with_codeplug(CORPUS);
    let code = run_read_with(
        move |_| Ok(Box::new(SimRadio::new(cfg)) as Box<dyn Transport>),
        "fake",
        &f,
        CpsTiming::fast(),
        false,
        ops,
        &mut o,
        &mut e,
    );
    (code, String::from_utf8(e).unwrap(), f)
}

#[test]
fn out_appearing_during_read_keeps_complete_partial() {
    let ops = CommitOps {
        link: |_, _| Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists)),
        excl_rename: |_, _| Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists)),
    };
    let (code, err, f) = read_with_ops("readexists", &ops, |_| {});
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("codeplug read complete, but"), "{err}");
    assert!(err.contains("now exists and was not overwritten"), "{err}");
    assert!(err.contains("the complete image is in"), "{err}");
    assert!(
        err.trim_end()
            .ends_with("; rename it yourself or delete it"),
        "{err}"
    );
    assert!(!err.contains("bytes kept"), "{err}");
    assert_eq!(
        std::fs::metadata(partial(&f)).unwrap().len() as usize,
        CODEPLUG_SPAN
    );
}

#[cfg(unix)]
#[test]
fn sync_failure_message_says_complete() {
    use rf_tui::safe_write::finalize;
    // fsync on a pipe fails with EINVAL.
    let mut fds = [0; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    let file = unsafe { std::os::fd::FromRawFd::from_raw_fd(fds[0]) };
    let p = Path::new("/x/cp.bin.partial");
    let mut err = Vec::new();
    let ok = finalize(
        "codeplug read",
        file,
        p,
        Path::new("/x/cp.bin"),
        &CommitOps::real(),
        0,
        1,
        &mut err,
    );
    unsafe { libc::close(fds[1]) };
    assert!(!ok);
    let m = String::from_utf8(err).unwrap();
    assert!(
        m.contains("codeplug read complete but could not sync /x/cp.bin.partial"),
        "{m}"
    );
    assert!(
        m.contains("the complete image is in /x/cp.bin.partial"),
        "{m}"
    );
    assert!(m.contains("check the disk, then rename it yourself"), "{m}");
    assert!(!m.contains("0x000000"), "{m}");
}

#[test]
fn leftover_partial_after_commit_warns() {
    // The link succeeds, then the partial is swapped for a directory so that the commit's
    // remove_file(partial) fails and the stale name stays next to the committed file.
    let ops = CommitOps {
        link: |a, b| {
            std::fs::hard_link(a, b)?;
            std::fs::remove_file(a)?;
            std::fs::create_dir(a)
        },
        excl_rename: |_, _| Err(std::io::Error::from(std::io::ErrorKind::Unsupported)),
    };
    let (code, err, f) = read_with_ops("readleft", &ops, |_| {});
    assert_eq!(code, 0, "{err}");
    assert!(f.exists());
    assert!(err.contains("leftover"), "{err}");
    assert!(err.contains("cp.bin.partial"), "{err}");
}

/// Fails the test if `<out>.partial` exists whenever the link is used.
struct NoPartialYet {
    inner: SimRadio,
    partial: PathBuf,
    used: std::rc::Rc<std::cell::Cell<usize>>,
}

impl Transport for NoPartialYet {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        assert!(
            !self.partial.exists(),
            "the partial exists while the radio is being read: a Ctrl-C now would block the retry"
        );
        self.used.set(self.used.get() + 1);
        self.inner.write_all(bytes)
    }
    fn read(&mut self, buf: &mut [u8], t: std::time::Duration) -> std::io::Result<usize> {
        self.inner.read(buf, t)
    }
}

#[test]
fn partial_is_created_only_after_the_read_succeeded() {
    let f = scratch("readlate").join("cp.bin");
    let used = std::rc::Rc::new(std::cell::Cell::new(0));
    let (spy_partial, spy_used) = (partial(&f), used.clone());
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let cfg = SimConfig::firmware_dm32().with_codeplug(CORPUS);
    let code = run_read_with(
        move |_| {
            Ok(Box::new(NoPartialYet {
                inner: SimRadio::new(cfg),
                partial: spy_partial,
                used: spy_used,
            }) as Box<dyn Transport>)
        },
        "fake",
        &f,
        CpsTiming::fast(),
        false,
        &CommitOps::real(),
        &mut o,
        &mut e,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&e));
    assert!(used.get() > 0, "the spy saw no traffic");
    assert!(f.exists() && !partial(&f).exists());
}

fn validate(src: Source) -> (i32, String, String) {
    validate_as(src, None)
}

/// `validate --family`: a radio whose VERSION names no family's switches needs it.
fn validate_as(src: Source, family: Option<Family>) -> (i32, String, String) {
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_validate_with(src, true, family, &mut o, &mut e);
    (
        code,
        String::from_utf8(o).unwrap(),
        String::from_utf8(e).unwrap(),
    )
}

fn codes(json: &str, code: &str) -> usize {
    let v: serde_json::Value = serde_json::from_str(json).unwrap();
    v["problems"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["code"] == code)
        .count()
}

fn sim_with_features(features: &str) -> SimConfig {
    let mut cfg = SimConfig::firmware_dm32().with_codeplug(MODES);
    cfg.version_text = format!("proto=1\ngit=0123abcd\nboard=DM-32UV\nfeatures={features}\n");
    cfg
}

#[test]
fn validate_port_checks_the_modes_against_the_radios_features() {
    let port = |features: &'static str| Source::Port {
        open: Box::new(move |_| {
            Ok(Box::new(SimRadio::new(sim_with_features(features))) as Box<dyn Transport>)
        }),
        port: "fake".into(),
        timing: CpsTiming::fast(),
    };
    // a radio that runs FM and DMR only: every channel of a kind is one it cannot run
    // (its VERSION names no family's switches: --family fork)
    let (_, out, err) = validate_as(port("FM,DMR"), Some(Family::Fork));
    let tagged = decode(&Image::from_bytes(MODES), Family::Fork)
        .channels()
        .iter()
        .filter(|e| e.kind().is_some())
        .count();
    assert!(tagged > 0);
    assert_eq!(codes(&out, "mode_not_in_radio"), tagged, "{out}\n{err}");
    // a radio that runs every kind of the corpus: none
    let all = "FM,DMR,DMR_TRUNK,P25,P25_TRUNK,NXDN,AM_RX,YSF,M17,NXDN_SCRAMBLER,DSTAR";
    let (_, out_all, err) = validate_as(port(all), Some(Family::Fork));
    assert_eq!(codes(&out_all, "mode_not_in_radio"), 0, "{out_all}\n{err}");
    // a file is validated as the editor does with no radio connected: no features, no such warning
    let p = corpus_file("valfile", MODES);
    let (_, out, _) = validate(Source::File(p));
    assert_eq!(codes(&out, "mode_not_in_radio"), 0, "{out}");
}

#[test]
fn validate_port_through_the_cps_shim_has_no_features() {
    // no debug link: identify falls back to `R 9`, the probe has no features (JS `probe?.features ?? ""`), so every
    // channel of a kind warns, as the web app's editor does on such a connection
    let mut cfg = SimConfig::firmware_dm32().with_codeplug(MODES);
    cfg.debug_link = false;
    let src = Source::Port {
        open: Box::new(move |_| Ok(Box::new(SimRadio::new(cfg)) as Box<dyn Transport>)),
        port: "fake".into(),
        timing: CpsTiming::fast(),
    };
    let (_, out, err) = validate(src);
    let tagged = decode(&Image::from_bytes(MODES), Family::Fork)
        .channels()
        .iter()
        .filter(|e| e.kind().is_some())
        .count();
    assert_eq!(codes(&out, "mode_not_in_radio"), tagged, "{out}\n{err}");
}

#[test]
fn validate_port_on_stock_firmware_or_a_silent_radio_exits_3_reading_nothing() {
    use dm32_proto::stock::PSEARCH;
    use dm32_proto::testutil::ScriptedTransport;
    let run = |t: ScriptedTransport| {
        let src = Source::Port {
            open: Box::new(move |_| Ok(Box::new(t) as Box<dyn Transport>)),
            port: "fake".into(),
            timing: CpsTiming::fast(),
        };
        validate(src)
    };
    // stock firmware: identify answers PSEARCH only; no CPS read follows
    let mut t = ScriptedTransport::new();
    t.on(PSEARCH, &[0x06, b'D', b'P', b'5', b'7', b'0', b'U', b'V']);
    let (code, out, err) = run(t);
    assert_eq!(code, 3, "{out}\n{err}");
    assert!(err.contains("stock firmware"), "{err}");
    assert!(out.is_empty() && !err.contains("read: "), "{out}\n{err}");
    // no answer at all: exit 3, as `codeplug read` exits on a radio that does not answer
    let mut t = ScriptedTransport::new();
    t.silent();
    let (code, out, err) = run(t);
    assert_eq!(code, 3, "{out}\n{err}");
    assert!(err.contains("no answer"), "{err}");
    assert!(out.is_empty(), "{out}");
}

/// R2 (spec 8.5, review focus 2): `codeplug show --family upstream` on the upstream corpus marks its AES, NXDN and
/// P25 channels in the Kind column, so none of them looks like plain DMR or FM. Mode is the base record's (FM or DMR,
/// as upstream's CSV), and a live tag of a kind upstream does not know shows its id.
#[test]
fn upstream_kinds_visible() {
    const UP_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");
    let p = scratch("upstream-kinds").join("up.bin");
    std::fs::write(&p, UP_CORPUS).unwrap();
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_show_with(
        Source::File(p),
        What::Channels,
        false,
        Some(Family::Upstream),
        &mut o,
        &mut e,
    );
    let out = String::from_utf8(o).unwrap();
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&e));
    let header = out.lines().find(|l| l.starts_with("Number")).expect(&out);
    let (kind_at, mode_at) = (header.find("Kind").unwrap(), header.find("Mode").unwrap());
    let field = |n: u16, at: usize| -> String {
        let line = out
            .lines()
            .find(|l| l.split_whitespace().next() == Some(&n.to_string()))
            .unwrap_or_else(|| panic!("no row {n}: {out}"));
        line.chars()
            .skip(at)
            .take(6)
            .collect::<String>()
            .trim()
            .to_string()
    };
    for (n, kind) in [
        (40, "T3"),
        (42, "P25"),
        (43, "P25T"),
        (45, "NXDN"),
        (46, "NXDN"),
        (48, "AES"),
        (49, "AES"),
        (50, "AES"),
        (52, "kind 6"),
    ] {
        assert_eq!(field(n, kind_at), kind, "channel {n}");
    }
    assert_eq!(field(48, mode_at), "DMR", "an AES channel's record is DMR");
    assert_eq!(field(1, kind_at), "", "a plain channel has no kind");
    // the fork's reading of the same image: kind 5 is AM there, and is marked so
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let p = scratch("upstream-kinds-fork").join("up.bin");
    std::fs::write(&p, UP_CORPUS).unwrap();
    run_show_with(
        Source::File(p),
        What::Channels,
        false,
        Some(Family::Fork),
        &mut o,
        &mut e,
    );
    let out = String::from_utf8(o).unwrap();
    let line = out
        .lines()
        .find(|l| l.split_whitespace().next() == Some("48"))
        .unwrap();
    assert!(line.contains("AM"), "{line}");
}
