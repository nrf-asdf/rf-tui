//! `rfoundry-backup/1` bundles against the web flasher's `backup.js` layout (`makeBundle` / `openBundle`).

use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use dm32_flash::bundle::{
    Bundle, BundleError, BundleMeta, CAL_FALLBACK_ADDR, Calibration, Part, Radio, What,
    open_bundle, write_bundle,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

fn pattern(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| ((i >> 4) as u8).wrapping_mul(7).wrapping_add(seed))
        .collect()
}

fn sha(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn sample() -> Bundle {
    let radio = Radio {
        board: "dm32uv".into(),
        name: "Baofeng DM-32UV".into(),
        model: "DM32UV".into(),
        chip: Some("0123456789ABCDEF".into()),
        jedec: Some("0xEF4018".into()),
        bootloader_sha256: Some(sha(b"boot")),
    };
    let mut meta = BundleMeta::new(
        radio,
        json!({"kind": "rfoundry", "git": "abc1234", "codec": "049"}),
    );
    meta.notes.push("synthetic".into());
    let parts = vec![
        Part {
            file: "program-memory.bin".into(),
            what: What::Progmem,
            addr: 0x0300_0000,
            complete: true,
            data: pattern(0x4000, 3),
        },
        Part {
            file: "data-memory.bin".into(),
            what: What::Data,
            addr: 0,
            complete: true,
            data: pattern(0x2000, 9),
        },
    ];
    Bundle::new(meta, parts).with_calibration(Calibration::Found {
        addr: 0x2000,
        page: pattern(0x1000, 0x5a),
    })
}

/// A hand-made zip of (name, bytes); data over 256 bytes deflated.
fn make_zip(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut z = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in entries {
        let m = if data.len() > 256 {
            CompressionMethod::Deflated
        } else {
            CompressionMethod::Stored
        };
        z.start_file(*name, SimpleFileOptions::default().compression_method(m))
            .unwrap();
        z.write_all(data).unwrap();
    }
    z.finish().unwrap().into_inner()
}

fn backup_json(format: &str, kind: &str, parts: &[(&str, &str, &[u8])]) -> Vec<u8> {
    let listed: Vec<_> = parts
        .iter()
        .map(|(f, w, d)| json!({"file": f, "what": w, "addr": "0x00000000", "size": d.len(), "sha256": sha(d), "complete": true}))
        .collect();
    serde_json::to_vec_pretty(&json!({
        "format": format, "created": "2026-01-01T00:00:00.000Z", "tool": {"site": "", "url": ""},
        "radio": {"board": "dm32uv", "name": "DM-32UV", "model": "DM32UV", "chip": null},
        "firmware_now": {"kind": kind}, "contents": "", "notes": [], "parts": listed
    }))
    .unwrap()
}

fn open_bytes(bytes: &[u8]) -> Result<Bundle, BundleError> {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("b.zip");
    fs::write(&p, bytes).unwrap();
    open_bundle(&p)
}

#[test]
fn round_trip() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("b.zip");
    let b = sample();
    write_bundle(&p, &b).unwrap();
    let back = open_bundle(&p).unwrap();
    assert_eq!(back.meta, b.meta);
    assert_eq!(back.parts, b.parts);
    assert_eq!(back.meta.radio.chip.as_deref(), Some("0123456789ABCDEF"));
    assert_eq!(
        back.meta.contents,
        "c7000-progmem+c7000-data+c7000-calibration"
    );
    assert!(matches!(
        back.calibration(),
        Calibration::Found { addr: 0x2000, .. }
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(
        !d.path().join("b.zip.partial").exists(),
        "the partial file is renamed away"
    );
}

#[test]
fn calibration_outcomes_are_recorded() {
    let page = pattern(0x1000, 1);
    let found = sample().with_calibration(Calibration::Found {
        addr: 0x5000,
        page: page.clone(),
    });
    assert!(
        found
            .meta
            .notes
            .iter()
            .any(|n| n.starts_with("calibration: found"))
    );
    let fb = sample().with_calibration(Calibration::Fallback(page.clone()));
    let p = fb.part(&What::Calibration).unwrap();
    assert_eq!((p.addr, p.complete), (CAL_FALLBACK_ADDR, false));
    assert!(fb.meta.notes.iter().any(|n| n.contains("FALLBACK")));
    let missing = sample().with_calibration(Calibration::Missing);
    assert!(missing.part(&What::Calibration).is_none());
    assert!(missing.meta.notes.iter().any(|n| n.contains("MISSING")));
    assert!(!missing.meta.contents.contains("calibration"));
    // each outcome survives a write and an open
    let d = tempfile::tempdir().unwrap();
    for (i, b) in [found, fb, missing].into_iter().enumerate() {
        let p = d.path().join(format!("{i}.zip"));
        write_bundle(&p, &b).unwrap();
        let back = open_bundle(&p).unwrap();
        assert_eq!(back.calibration(), b.calibration());
        assert_eq!(back.meta.notes, b.meta.notes);
    }
    // only one note per bundle however often the outcome is set
    assert_eq!(
        sample()
            .meta
            .notes
            .iter()
            .filter(|n| n.starts_with("calibration: "))
            .count(),
        1
    );
}

/// Positions of each needle in `text`, which must be strictly increasing.
fn in_order(text: &str, needles: &[&str]) {
    let mut at = 0;
    for n in needles {
        let i = text[at..]
            .find(n)
            .unwrap_or_else(|| panic!("{n:?} missing or out of order after byte {at}"));
        at += i + n.len();
    }
}

#[test]
fn bundle_matches_backup_js_layout() {
    // backup.js:124-144 makeBundle: files [backup.json, README.txt, ...parts]; the document is
    // { format, created, tool{site,url}, ...meta (radio, firmware_now, contents, notes), parts[...] } through
    // JSON.stringify(doc, null, 1); addr is hex() = "0x" + 8 upper-case digits; sha256 lower-case hex.
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("b.zip");
    let b = sample();
    write_bundle(&p, &b).unwrap();
    let mut z = ZipArchive::new(fs::File::open(&p).unwrap()).unwrap();
    let names: Vec<String> = (0..z.len())
        .map(|i| z.by_index(i).unwrap().name().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "backup.json",
            "README.txt",
            "program-memory.bin",
            "data-memory.bin",
            "calibration.bin"
        ]
    );
    let mut json = String::new();
    z.by_name("backup.json")
        .unwrap()
        .read_to_string(&mut json)
        .unwrap();
    assert!(
        json.starts_with("{\n \"format\": \"rfoundry-backup/1\",\n \"created\": \""),
        "one-space indent:\n{json}"
    );
    in_order(
        &json,
        &[
            "\"format\"",
            "\"created\"",
            "\"tool\"",
            "\"site\"",
            "\"url\"",
            "\"radio\"",
            "\"board\"",
            "\"name\"",
            "\"model\"",
            "\"chip\"",
            "\"jedec\"",
            "\"firmware_now\"",
            "\"contents\"",
            "\"notes\"",
            "\"parts\"",
        ],
    );
    in_order(
        &json,
        &[
            "\"parts\"",
            "\"file\": \"program-memory.bin\"",
            "\"what\": \"c7000-progmem\"",
            "\"addr\": \"0x03000000\"",
            "\"size\": 16384",
            "\"sha256\"",
            "\"complete\": true",
        ],
    );
    assert!(
        json.contains("\"chip\": {\n   \"uid\": \"0123456789ABCDEF\"\n  }"),
        "chip as the web writes it:\n{json}"
    );
    assert!(json.contains(&format!("\"sha256\": \"{}\"", sha(&b.parts[0].data))));
    // every part is large enough to be deflated, as zip.js does for data over 256 bytes
    for n in ["program-memory.bin", "calibration.bin"] {
        assert_eq!(
            z.by_name(n).unwrap().compression(),
            CompressionMethod::Deflated,
            "{n}"
        );
    }
    let mut readme = String::new();
    z.by_name("README.txt")
        .unwrap()
        .read_to_string(&mut readme)
        .unwrap();
    assert!(readme.starts_with("RadioFoundry backup of a Baofeng DM-32UV, "));
    assert!(readme.contains("Chip UID 0123456789ABCDEF\n"));
    assert!(readme.contains(&format!(
        "program-memory.bin: c7000-progmem at 0x03000000, 16384 bytes, sha256 {}\n",
        sha(&b.parts[0].data)
    )));
    // a null chip is written as null
    let mut nb = sample();
    nb.meta.radio.chip = None;
    let p2 = d.path().join("n.zip");
    write_bundle(&p2, &nb).unwrap();
    let mut z2 = ZipArchive::new(fs::File::open(&p2).unwrap()).unwrap();
    let mut j2 = String::new();
    z2.by_name("backup.json")
        .unwrap()
        .read_to_string(&mut j2)
        .unwrap();
    assert!(j2.contains("\"chip\": null"));
    assert_eq!(open_bundle(&p2).unwrap().meta.radio.chip, None);
}

#[test]
fn opens_legacy_odr_format() {
    let data = pattern(512, 1);
    let zip = make_zip(&[
        (
            "backup.json",
            backup_json(
                "odr-backup/1",
                "odr",
                &[("program-memory.bin", "c7000-progmem", &data)],
            ),
        ),
        ("program-memory.bin", data.clone()),
    ]);
    let b = open_bytes(&zip).unwrap();
    assert_eq!(b.meta.format, "odr-backup/1");
    assert_eq!(
        b.meta.firmware_now["kind"], "rfoundry",
        "openBundle maps the old firmware kind"
    );
    assert_eq!(b.parts[0].data, data);
    // a backup unpacked and zipped again inside its folder (macOS Compress), with its __MACOSX litter
    let nested = make_zip(&[
        ("__MACOSX/x/._backup.json", vec![0; 8]),
        (
            "Backup/backup.json",
            backup_json(
                "rfoundry-backup/1",
                "rfoundry",
                &[("program-memory.bin", "c7000-progmem", &data)],
            ),
        ),
        ("Backup/program-memory.bin", data.clone()),
    ]);
    assert_eq!(open_bytes(&nested).unwrap().parts[0].data, data);
    // an unknown format is refused
    let other = make_zip(&[(
        "backup.json",
        backup_json("rfoundry-backup/2", "rfoundry", &[]),
    )]);
    assert!(
        matches!(open_bytes(&other), Err(BundleError::UnknownFormat(f)) if f == "rfoundry-backup/2")
    );
}

#[test]
fn missing_or_tampered_part_refused() {
    let data = pattern(512, 1);
    let cal = pattern(300, 2);
    let json = backup_json(
        "rfoundry-backup/1",
        "rfoundry",
        &[
            ("program-memory.bin", "c7000-progmem", &data),
            ("calibration.bin", "c7000-calibration", &cal),
        ],
    );
    let good = make_zip(&[
        ("backup.json", json.clone()),
        ("program-memory.bin", data.clone()),
        ("calibration.bin", cal.clone()),
    ]);
    assert_eq!(open_bytes(&good).unwrap().parts.len(), 2);

    let missing = make_zip(&[
        ("backup.json", json.clone()),
        ("program-memory.bin", data.clone()),
    ]);
    assert!(
        matches!(open_bytes(&missing), Err(BundleError::MissingPart(f)) if f == "calibration.bin")
    );

    let mut flipped = cal.clone();
    flipped[100] ^= 1;
    let tampered = make_zip(&[
        ("backup.json", json.clone()),
        ("program-memory.bin", data.clone()),
        ("calibration.bin", flipped),
    ]);
    assert!(
        matches!(open_bytes(&tampered), Err(BundleError::Tampered(f)) if f == "calibration.bin")
    );

    // a stored (uncompressed) part truncated by one byte: the size and the hash both disagree
    let short = make_zip(&[
        ("backup.json", json),
        ("program-memory.bin", data[..data.len() - 1].to_vec()),
        ("calibration.bin", cal),
    ]);
    assert!(
        matches!(open_bytes(&short), Err(BundleError::Tampered(f)) if f == "program-memory.bin")
    );

    // not a zip, a zip without backup.json, and a damaged file
    assert!(matches!(
        open_bytes(b"not a zip at all"),
        Err(BundleError::NotABundle(_))
    ));
    let none = make_zip(&[("program-memory.bin", data)]);
    assert!(matches!(open_bytes(&none), Err(BundleError::NotABundle(_))));
    assert!(matches!(
        open_bundle(Path::new("/nonexistent/dm32-flash/b.zip")),
        Err(BundleError::Io(_))
    ));
}

#[test]
fn never_overwrites() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("b.zip");
    fs::write(&p, b"precious").unwrap();
    let e = write_bundle(&p, &sample()).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&p).unwrap(), b"precious");
    assert!(!d.path().join("b.zip.partial").exists());
    // a second write over a finished bundle is refused as well
    let q = d.path().join("c.zip");
    write_bundle(&q, &sample()).unwrap();
    let first = fs::read(&q).unwrap();
    assert_eq!(
        write_bundle(&q, &sample()).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&q).unwrap(), first);
    // a PATH.partial this call did not create is neither reused nor deleted
    let r = d.path().join("r.zip");
    fs::write(d.path().join("r.zip.partial"), b"half").unwrap();
    assert!(write_bundle(&r, &sample()).is_err());
    assert!(!r.exists());
    assert_eq!(fs::read(d.path().join("r.zip.partial")).unwrap(), b"half");
    // a symlink at the path counts as existing, even a dangling one
    #[cfg(unix)]
    {
        let s = d.path().join("s.zip");
        std::os::unix::fs::symlink(d.path().join("elsewhere"), &s).unwrap();
        assert_eq!(
            write_bundle(&s, &sample()).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert!(!d.path().join("elsewhere").exists());
    }
}

#[test]
fn bad_part_names_refused_on_write() {
    let d = tempfile::tempdir().unwrap();
    for name in [
        "../evil.bin",
        "a..b",
        "a/b.bin",
        "a\\b",
        "backup.json",
        "README.txt",
        "",
    ] {
        let mut b = sample();
        b.parts[0].file = name.into();
        let e = write_bundle(&d.path().join("x.zip"), &b).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{name:?}");
    }
    let mut dup = sample();
    dup.parts[1].file = dup.parts[0].file.clone();
    assert!(write_bundle(&d.path().join("x.zip"), &dup).is_err());
    assert!(!d.path().join("x.zip").exists());
}

#[test]
fn web_bundle_fixture_opens() {
    // Built by conformance/flash-bundle.sh: the firmware tree's own backup.js makeBundle (deflate, chip null, synthetic bytes).
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let b = open_bundle(&dir.join("web-bundle.zip")).unwrap();
    let want: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("web-bundle.json")).unwrap()).unwrap();
    assert_eq!(b.meta.format, "rfoundry-backup/1");
    assert_eq!(
        b.meta.radio.chip, None,
        "the web C7000 bundle carries no chip UID"
    );
    assert_eq!(b.meta.radio.board, "dm32uv");
    assert_eq!(b.meta.radio.jedec.as_deref(), Some("0xEF4018"));
    assert_eq!(b.meta.firmware_now["git"], "synthetic0");
    assert_eq!(
        b.meta.contents,
        "c7000-progmem+c7000-data-start+c7000-calibration"
    );
    assert_eq!(b.parts.len(), 3);
    for p in &b.parts {
        assert_eq!(
            want["parts"][&p.file].as_str().unwrap(),
            p.sha256(),
            "{}",
            p.file
        );
    }
    let prog = b.part(&What::Progmem).unwrap();
    assert_eq!(
        (prog.addr, prog.data.len(), prog.complete),
        (0x0300_C000, 0x8000, true)
    );
    assert!(b.part(&What::DataStart).is_some());
    assert!(matches!(
        b.calibration(),
        Calibration::Found { addr: 0x2000, .. }
    ));
    // really deflated by the web zip writer
    let mut z = ZipArchive::new(fs::File::open(dir.join("web-bundle.zip")).unwrap()).unwrap();
    assert_eq!(
        z.by_name("program-memory.bin").unwrap().compression(),
        CompressionMethod::Deflated
    );
    // and the fixture is the one the script wrote
    assert_eq!(
        sha(&fs::read(dir.join("web-bundle.zip")).unwrap()),
        want["zip_sha256"].as_str().unwrap()
    );
    // what it opens to can be written back as a bundle the same reader accepts
    let d = tempfile::tempdir().unwrap();
    let out = d.path().join("again.zip");
    write_bundle(&out, &b).unwrap();
    let again = open_bundle(&out).unwrap();
    assert_eq!(again.parts, b.parts);
    assert_eq!(again.meta.radio.chip, None);
}

#[test]
fn duplicate_listing_refused() {
    let data = pattern(512, 1);
    let zip_of = |listing: Vec<(&str, &str)>| {
        let parts: Vec<_> = listing
            .iter()
            .map(|(f, w)| json!({"file": f, "what": w, "addr": "0x00000000", "size": data.len(), "sha256": sha(&data), "complete": true}))
            .collect();
        let doc = serde_json::to_vec(&json!({
            "format": "rfoundry-backup/1", "created": "x", "radio": {"chip": null},
            "firmware_now": {"kind": "rfoundry"}, "parts": parts
        }))
        .unwrap();
        make_zip(&[
            ("backup.json", doc),
            ("program-memory.bin", data.clone()),
            ("other.bin", data.clone()),
        ])
    };
    // the same file listed many times would be inflated and kept once per listing
    let many = zip_of(vec![("program-memory.bin", "c7000-progmem"); 1000]);
    assert!(
        matches!(open_bytes(&many), Err(BundleError::Duplicate(f)) if f == "program-memory.bin")
    );
    // two parts of one `what`: the web reader keeps the last, a lookup here would find the first
    let same_what = zip_of(vec![
        ("program-memory.bin", "c7000-progmem"),
        ("other.bin", "c7000-progmem"),
    ]);
    assert!(
        matches!(open_bytes(&same_what), Err(BundleError::Duplicate(w)) if w == "c7000-progmem")
    );
    let fine = zip_of(vec![
        ("program-memory.bin", "c7000-progmem"),
        ("other.bin", "c7000-data"),
    ]);
    assert_eq!(open_bytes(&fine).unwrap().parts.len(), 2);
    // writing two parts of one `what` is refused as well
    let mut b = sample();
    b.parts[1].what = b.parts[0].what.clone();
    let d = tempfile::tempdir().unwrap();
    assert!(write_bundle(&d.path().join("x.zip"), &b).is_err());
}

#[test]
fn listed_names_must_be_plain() {
    let data = pattern(512, 1);
    for name in ["../secret.bin", "a/b.bin", "a\\b.bin", "..", ""] {
        let doc = serde_json::to_vec(&json!({
            "format": "rfoundry-backup/1", "created": "x", "radio": {"chip": null},
            "firmware_now": {"kind": "rfoundry"},
            "parts": [{"file": name, "what": "c7000-progmem", "addr": "0x0", "size": data.len(), "sha256": sha(&data), "complete": true}]
        }))
        .unwrap();
        // the file the name would reach exists: nested bundle folder with a sibling outside it
        let z = make_zip(&[
            ("Backup/backup.json", doc),
            ("Backup/a/b.bin", data.clone()),
            ("secret.bin", data.clone()),
        ]);
        assert!(
            matches!(open_bytes(&z), Err(BundleError::BadName(n)) if n == name),
            "{name:?}"
        );
    }
}

#[test]
fn rust_bundle_fixture_is_what_web_open_bundle_read() {
    // Rust -> web: tests/fixtures/rust-bundle.zip was written by write_bundle (examples/make_bundle.rs) and
    // conformance/flash-bundle.sh fed it to backup.js openBundle; rust-bundle.json is what that returned. Our reader
    // must see the same thing, and `flash-bundle.sh --check` fails if write_bundle's output drifts from the zip.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let web: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("rust-bundle.json")).unwrap()).unwrap();
    let b = open_bundle(&dir.join("rust-bundle.zip")).unwrap();
    assert_eq!(web["format"], b.meta.format);
    assert_eq!(web["chip"]["uid"], b.meta.radio.chip.as_deref().unwrap());
    assert_eq!(web["contents"], b.meta.contents);
    let listed = web["parts"].as_object().unwrap();
    assert_eq!(listed.len(), b.parts.len());
    assert_eq!(b.parts.len(), 3);
    for p in &b.parts {
        let w = &listed[&p.file];
        assert_eq!(w["what"], p.what.as_str(), "{}", p.file);
        assert_eq!(w["addr"], p.addr, "{}", p.file);
        assert_eq!(w["size"], p.data.len(), "{}", p.file);
        assert_eq!(w["sha256"], p.sha256(), "{}", p.file);
    }
    assert!(matches!(b.calibration(), Calibration::Fallback(_)));
}
