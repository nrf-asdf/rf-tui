//! The flash map, the image and release-manifest checks and the codec slot (`dm32_flash::{map, image, slot}`)
//! against the firmware tree's own Python at the pinned commit, through the vectors `conformance/flash-regen.sh`
//! wrote (`conformance/flash-oracle.py`): `tools/rfoundry/rfoundry/manifest.py` `verify` / `for_dev_build`
//! (`site/static/js/flasher/manifest.js` is its port), `stub/stubtool.py` `image_board_check`,
//! `tools/hrc7000_codec.py` `parse_slot`, and the DM-32 board record. SYNTHETIC ONLY: images by rule, a made-up slot.
//!
//! Two tests need more than the committed vectors and skip with a message without it:
//! - `oracle_live_matches_vectors`: the firmware tree at UPSTREAM.lock's `[radiofoundry]` commit
//!   (`DM32_FIRMWARE_DIR`) and `python3`; it runs `flash-regen.sh --check`.
//! - `real_build_checks_and_names_its_git`: a DM-32 build in that tree (`build/dm32/rfoundry_dm32.bin` and the
//!   `build/dm32/version` stamp the Makefile wrote with it). Read in place, never copied.

use dm32_flash::image::{
    self, CheckedImage, ImageError, Manifest, ManifestSource, check_image, git_of_image,
    verify_manifest,
};
use dm32_flash::map;
use dm32_flash::slot::{SlotError, parse_slot};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::process::Command;

fn oracle() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/flash.oracle.json");
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn hex_of(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// flash-oracle.py `synth_image`: n bytes by rule, then each (offset, bytes) laid over them.
fn synth_image(n: usize, inserts: &[(usize, &[u8])]) -> Vec<u8> {
    let mut b: Vec<u8> = (0..n)
        .map(|i| ((i * 131) + ((i >> 8) * 7) + 0x5A) as u8)
        .collect();
    for (off, data) in inserts {
        b[*off..*off + data.len()].copy_from_slice(data);
    }
    b
}

/// An image from the vectors (`{"len", "inserts", "sha256"}`), its sha256 checked against the oracle's.
fn image_of(doc: &Value) -> Vec<u8> {
    let ins: Vec<(usize, Vec<u8>)> = doc["inserts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p[0].as_u64().unwrap() as usize, hex(p[1].as_str().unwrap())))
        .collect();
    let refs: Vec<(usize, &[u8])> = ins.iter().map(|(o, d)| (*o, d.as_slice())).collect();
    let img = synth_image(doc["len"].as_u64().unwrap() as usize, &refs);
    assert_eq!(
        hex_of(&Sha256::digest(&img)),
        doc["sha256"].as_str().unwrap(),
        "synth_image disagrees with flash-oracle.py"
    );
    img
}

/// A good synthetic DM-32 image: the RadioFoundry mark, the board name, a git string where hostlink.c puts one.
fn good_image(n: usize) -> Vec<u8> {
    synth_image(
        n,
        &[
            (0x100, b"RadioFoundry\0"),
            (0x200, b"DM-32UV\0"),
            (0x300, b"\0 0a1b2c3d\0"),
        ],
    )
}

#[test]
fn map_matches_board_record() {
    let b = &oracle()["board"];
    let n = |v: &Value| v.as_u64().unwrap() as u32;
    assert_eq!(map::PROG_BASE, n(&b["rom_base"]));
    assert_eq!(map::PROG_BASE, n(&b["codec_slot"]["progmem_base"]));
    assert_eq!(map::APP_BASE, n(&b["app_base"]));
    assert_eq!(map::PROG_END, n(&b["flash_end"]));
    assert_eq!(
        map::PROG_END - map::PROG_BASE,
        n(&b["codec_slot"]["progmem_size"])
    );
    assert_eq!(
        b["protected"],
        serde_json::json!([[map::PROG_BASE, map::PROG_BASE + map::BOOT_LEN]])
    );
    assert_eq!(map::APP_BASE - map::PROG_BASE, map::BOOT_LEN);
    assert_eq!(map::BOOT_LEN, n(&b["stubtool"]["app_start"]));
    assert_eq!(map::PROG_END - map::PROG_BASE, n(&b["stubtool"]["app_end"]));
    assert_eq!(map::SECTOR, n(&b["stubtool"]["sector"]));
    assert_eq!(
        b["codec_slot"]["slot"],
        serde_json::json!([map::SLOT_BASE, map::SLOT_END])
    );
    assert_eq!(
        b["codec_windows"],
        serde_json::json!([[map::SLOT_BASE, map::SLOT_END - map::SLOT_BASE]])
    );
    assert_eq!(map::MAX_IMAGE, map::SLOT_BASE - map::APP_BASE);
    assert_eq!(map::MAX_IMAGE, 0xDC000);
    assert_eq!(
        b["sectors"],
        serde_json::json!([
            [0, map::APP_BASE, map::SLOT_BASE - map::APP_BASE],
            [1, map::SLOT_BASE, map::SLOT_END - map::SLOT_BASE]
        ])
    );
    assert_eq!(b["keep_codec_supported"], false);
    assert_eq!(b["id"], map::BOARD_ID);
    assert_eq!(b["name"], map::BOARD_NAME);
    assert_eq!(b["model"], map::MODEL);
    assert_eq!(
        b["debuglink_names"],
        serde_json::json!(map::DEBUGLINK_NAMES)
    );
    assert_eq!(b["codec_id"], map::CODEC_PROFILE);
    assert_eq!(b["codec_slot"]["run"], serde_json::json!(map::CODEC_RUN));
    assert_eq!(
        b["codec_slot"]["tables"],
        serde_json::json!(map::CODEC_TABLES)
    );
    assert_eq!(b["manifest_format"], image::FORMAT);
    assert_eq!(
        b["legacy_formats"],
        serde_json::json!(image::LEGACY_FORMATS)
    );
    assert_eq!(b["codec_slot"]["stock_magic"], "BFUV32-V2");
    let others: Vec<(String, String)> = b["all_boards"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| *k != "dm32")
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect();
    let ours: Vec<(String, String)> = map::OTHER_BOARDS
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    assert_eq!(ours, others);
    let c7: Vec<(String, Vec<String>)> = b["stubtool"]["other_boards"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(_, v)| {
            (
                v["name"].as_str().unwrap().to_string(),
                v["names"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s.as_str().unwrap().to_string())
                    .collect(),
            )
        })
        .collect();
    let ours: Vec<(String, Vec<String>)> = map::OTHER_C7_BOARDS
        .iter()
        .map(|(n, ns)| (n.to_string(), ns.iter().map(|s| s.to_string()).collect()))
        .collect();
    assert_eq!(ours, c7);
}

fn rule_matches(rule: &str, e: &ImageError) -> bool {
    match rule {
        "format" => matches!(e, ImageError::ManifestFormat(_)),
        "board_unknown" => matches!(e, ImageError::UnknownBoard(_)),
        "board_other" => matches!(e, ImageError::OtherBoard { .. }),
        "size" => matches!(e, ImageError::SizeMismatch { .. }),
        "sha256" => matches!(e, ImageError::Sha256Mismatch { .. }),
        "ranges_sum" => matches!(e, ImageError::RangesSum),
        "range_count" => matches!(e, ImageError::RangeCount(_)),
        "app_base" => matches!(e, ImageError::NotAtAppBase(_)),
        "outside" => matches!(e, ImageError::OutsideApp { .. }),
        "codec" => matches!(e, ImageError::ReachesCodec { .. }),
        "codec_profile" => matches!(e, ImageError::CodecProfile(_)),
        _ => panic!("no such rule {rule}"),
    }
}

#[test]
fn manifest_checks_match_manifest_js() {
    let o = oracle();
    let mut rules = std::collections::BTreeSet::new();
    for c in o["manifest"].as_array().unwrap() {
        let rule = c["rule"].as_str().unwrap();
        let img = image_of(&c["image"]);
        let m: Manifest = serde_json::from_value(c["manifest"].clone()).unwrap();
        let got = verify_manifest(&m, &img);
        match (&c["error"], got) {
            (Value::Null, Ok(())) => assert_eq!(rule, "ok"),
            (Value::String(why), Err(e)) => {
                assert!(
                    rule_matches(rule, &e),
                    "{rule}: got {e:?}; manifest.py: {why}"
                );
                rules.insert(rule);
            }
            (want, got) => panic!("{rule}: manifest.py {want}, ours {got:?}"),
        }
    }
    // every rule of verify() is exercised, each with its own error
    assert_eq!(rules.len(), 11, "{rules:?}");
}

#[test]
fn image_outside_app_area_refused() {
    let o = oracle();
    // the oracle's own cases: past the end of flash, into the codec slot, below or above the application base
    for c in o["manifest"].as_array().unwrap() {
        let rule = c["rule"].as_str().unwrap();
        if !["outside", "codec", "app_base"].contains(&rule) {
            continue;
        }
        let m: Manifest = serde_json::from_value(c["manifest"].clone()).unwrap();
        let img = image_of(&c["image"]);
        let e = check_image(&img, Some(&m)).unwrap_err();
        // a large image stops at the size refusal before its manifest is read; either way nothing is accepted
        assert!(
            rule_matches(rule, &e) || matches!(e, ImageError::TooLarge(_)),
            "{rule}: {e:?}"
        );
    }
    // a manifest that says the codec is included does not let an image into the slot
    let reach = map::MAX_IMAGE as usize + 1;
    let img = good_image(reach);
    let m: Manifest = serde_json::from_value(
        o["manifest"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["rule"] == "ok" && c["image"]["len"].as_u64() == Some(reach as u64))
            .unwrap()["manifest"]
            .clone(),
    )
    .unwrap();
    assert!(m.codec.as_ref().unwrap().included);
    verify_manifest(&m, &img).unwrap();
    assert!(matches!(
        check_image(&img, Some(&m)),
        Err(ImageError::TooLarge(n)) if n == reach
    ));
    // a range at the bootloader: refused by the application-base rule, and by the range rule on its own
    let mut m = image::dev_build_manifest(&good_image(0x3000));
    m.ranges[0].addr = image::Num::Text("0x03000000".into());
    assert!(matches!(
        verify_manifest(&m, &good_image(0x3000)),
        Err(ImageError::NotAtAppBase(0x0300_0000))
    ));
    assert!(matches!(
        image::check_range(map::PROG_BASE as u64, 0x3000, false),
        Err(ImageError::OutsideApp { .. })
    ));
    assert!(matches!(
        image::check_range(map::APP_BASE as u64 - 0x1000, 0x2000, false),
        Err(ImageError::OutsideApp { .. })
    ));
    assert!(matches!(
        image::check_range(map::APP_BASE as u64, map::MAX_IMAGE as u64 + 1, false),
        Err(ImageError::ReachesCodec { .. })
    ));
    assert!(image::check_range(map::APP_BASE as u64, map::MAX_IMAGE as u64, false).is_ok());
    assert!(matches!(
        image::check_range(
            map::APP_BASE as u64,
            (map::PROG_END - map::APP_BASE) as u64 + 1,
            true
        ),
        Err(ImageError::OutsideApp { .. })
    ));
    // an exact fit is accepted with no manifest
    let fit = check_image(&good_image(map::MAX_IMAGE as usize), None).unwrap();
    assert_eq!(fit.bytes.len(), map::MAX_IMAGE as usize);
}

#[test]
fn stock_magic_refused() {
    for magic in [&b"BFUV32-V2"[..], b"OutSecurityBin"] {
        let mut img = good_image(0x3000);
        img[..magic.len()].copy_from_slice(magic);
        assert!(
            matches!(check_image(&img, None), Err(ImageError::StockFirmware)),
            "{magic:?}"
        );
    }
}

#[test]
fn oversize_and_degenerate_refused() {
    let big = good_image(map::MAX_IMAGE as usize + 1);
    assert!(matches!(
        check_image(&big, None),
        Err(ImageError::TooLarge(_))
    ));
    assert!(matches!(
        check_image(&[], None),
        Err(ImageError::Degenerate)
    ));
    assert!(matches!(
        check_image(&[1, 2, 3], None),
        Err(ImageError::Degenerate)
    ));
    let mut zero = good_image(0x3000);
    zero[..4].fill(0);
    assert!(matches!(
        check_image(&zero, None),
        Err(ImageError::FirstWordZero)
    ));
    let mut flat = good_image(0x3000);
    flat[..64].fill(0xA5);
    assert!(matches!(
        check_image(&flat, None),
        Err(ImageError::ConstantHead)
    ));
    // 63 constant bytes then one other is not constant
    let mut nearly = good_image(0x3000);
    nearly[..63].fill(0xA5);
    nearly[63] = 0xA6;
    check_image(&nearly, None).unwrap();
}

#[test]
fn board_string_required() {
    let o = oracle();
    for c in o["board_check"].as_array().unwrap() {
        let label = c["label"].as_str().unwrap();
        let img = image_of(&c["image"]);
        let ours = image::board_check(&img);
        match (&c["error"], ours) {
            (Value::Null, Ok(())) => {}
            (Value::String(why), Err(ImageError::NotForDm32 { others })) => {
                // stubtool names the other radios it found, or "another radio"
                if others.is_empty() {
                    assert!(why.contains("for another radio"), "{label}: {why}");
                } else {
                    assert!(
                        why.contains(&others.join(", ")),
                        "{label}: {why} vs {others:?}"
                    );
                }
            }
            (want, got) => panic!("{label}: stubtool {want}, ours {got:?}"),
        }
    }
    // stubtool leaves an image without the RadioFoundry mark unjudged; we still want the board name
    let bare = synth_image(0x3000, &[]);
    assert!(matches!(
        check_image(&bare, None),
        Err(ImageError::NotForDm32 { .. })
    ));
    let named = synth_image(0x3000, &[(0x40, b"dm32\0")]);
    check_image(&named, None).unwrap();
}

#[test]
fn no_manifest_builds_one_labelled() {
    let o = oracle();
    let img = image_of(&o["dev_build_image"]);
    let CheckedImage {
        bytes,
        manifest,
        manifest_source,
        git,
    } = check_image(&img, None).unwrap();
    assert_eq!(bytes, img);
    assert_eq!(manifest_source, ManifestSource::Built);
    assert_eq!(manifest_source.label(), "no manifest");
    assert_eq!(git.as_deref(), Some("0a1b2c3d"));
    // the fields manifest.py for_dev_build and manifest.js forDevBuild share
    let py = &o["dev_build"];
    let ours = serde_json::to_value(&manifest).unwrap();
    for k in [
        "format",
        "board",
        "board_name",
        "version",
        "git",
        "dev_build",
    ] {
        assert_eq!(ours[k], py[k], "{k}");
    }
    assert_eq!(ours["image"]["size"], py["image"]["size"]);
    assert_eq!(ours["image"]["sha256"], py["image"]["sha256"]);
    assert_eq!(ours["ranges"], py["ranges"]);
    for k in ["included", "profile", "keep_supported"] {
        assert_eq!(ours["codec"][k], py["codec"][k], "codec.{k}");
    }
    // and it passes its own checks; a supplied one is labelled as such
    verify_manifest(&manifest, &img).unwrap();
    let supplied = check_image(&img, Some(&manifest)).unwrap();
    assert_eq!(supplied.manifest_source, ManifestSource::Supplied);
    assert_eq!(supplied.manifest, manifest);
}

#[test]
fn git_string_extracted() {
    let base = |ins: &[(usize, &[u8])]| {
        let mut all: Vec<(usize, &[u8])> = vec![(0x100, b"RadioFoundry\0"), (0x200, b"DM-32UV\0")];
        all.extend_from_slice(ins);
        synth_image(0x3000, &all)
    };
    // core/hostlink/hostlink.c:198 " " RFOUNDRY_GIT, a string of its own
    assert_eq!(
        git_of_image(&base(&[(0x400, b"\0 144fc773\0")])).as_deref(),
        Some("144fc773")
    );
    assert_eq!(
        git_of_image(&base(&[(0x400, b"\0 144fc773-dirty\0")])).as_deref(),
        Some("144fc773-dirty")
    );
    // core/net/net_services.c:171 "\nfirmware: " RFOUNDRY_GIT "\ndmr_id: "
    assert_eq!(
        git_of_image(&base(&[(0x400, b"\nfirmware: 0a1b2c3d\ndmr_id: ")])).as_deref(),
        Some("0a1b2c3d")
    );
    // core/net/aprsis.c:96 "... vers RadioFoundry " RFOUNDRY_GIT, which the hostlink string can be merged into
    assert_eq!(
        git_of_image(&base(&[(0x400, b"pass %u vers RadioFoundry 0a1b2c3d\0")])).as_deref(),
        Some("0a1b2c3d")
    );
    // two places agreeing
    assert_eq!(
        git_of_image(&base(&[
            (0x400, b"\0 0a1b2c3d\0"),
            (0x500, b"\nfirmware: 0a1b2c3d\ndmr_id: ")
        ]))
        .as_deref(),
        Some("0a1b2c3d")
    );
    // none, the "unknown" a tree without git builds, too short, or two that disagree: None
    assert_eq!(git_of_image(&base(&[])), None);
    assert_eq!(git_of_image(&base(&[(0x400, b"\0 unknown\0")])), None);
    assert_eq!(git_of_image(&base(&[(0x400, b"\0 abc12\0")])), None);
    assert_eq!(git_of_image(&base(&[(0x400, b"\0 0a1b2c3dz\0")])), None);
    assert_eq!(
        git_of_image(&base(&[
            (0x400, b"\0 0a1b2c3d\0"),
            (0x500, b"\nfirmware: 11111111\ndmr_id: ")
        ])),
        None
    );
    // the bare literal debuglink.c's VERSION passes has no mark of its own and is not taken
    assert_eq!(git_of_image(&base(&[(0x400, b"\x000a1b2c3d\0")])), None);
}

fn slot_error_matches(label: &str, e: &SlotError) -> bool {
    match label {
        "short" => matches!(e, SlotError::Short(_)),
        "magic" => matches!(e, SlotError::Magic(_)),
        "version1" | "version3" => matches!(e, SlotError::Version(_)),
        "code_off_in_header" | "code_len_zero" | "code_past_end" | "tables_past_end" => {
            matches!(e, SlotError::Parts)
        }
        "rel_count" | "rel_misaligned" | "rel_past_end" => matches!(e, SlotError::Relocations),
        "crc" | "code_byte" => matches!(e, SlotError::Crc { .. }),
        "sig0" | "sig1" => matches!(e, SlotError::Signature),
        "window_code" | "window_tables" => matches!(e, SlotError::Window),
        "entry_odd" | "entry_outside" => matches!(e, SlotError::Entry),
        "alignment" => matches!(e, SlotError::Alignment),
        "rel_target" | "rel_signature" => matches!(e, SlotError::RelocationTarget(_)),
        _ => panic!("no such case {label}"),
    }
}

#[test]
fn slot_rules() {
    let o = oracle();
    let mut valid = 0;
    for c in o["slot"].as_array().unwrap() {
        let label = c["label"].as_str().unwrap();
        let mut s = hex(c["hex"].as_str().unwrap());
        s.resize(c["pad_to"].as_u64().unwrap() as usize, 0xFF);
        let ours = parse_slot(&s);
        let py = &c["parse_slot"];
        match (py, c["tighter"].as_str(), ours) {
            (Value::Null, None, Err(e)) => {
                assert!(slot_error_matches(label, &e), "{label}: {e:?}")
            }
            (Value::Object(_), Some(_), Err(e)) => {
                assert!(slot_error_matches(label, &e), "{label}: {e:?}")
            }
            (Value::Object(_), None, Ok(r)) => {
                valid += 1;
                assert_eq!(r.version, py["version"].as_u64().unwrap() as u32);
                assert_eq!(r.run, py["run"].as_u64().unwrap() as u32);
                assert_eq!(r.tables_ram, py["tables_ram"].as_u64().unwrap() as u32);
                assert_eq!(r.tag, py["tag"].as_u64().unwrap() as u32);
                assert_eq!(r.crc, py["crc"].as_u64().unwrap() as u32);
                assert_eq!(r.length, py["length"].as_u64().unwrap() as usize);
                assert_eq!(
                    serde_json::json!(r.relocations),
                    py["relocations"],
                    "{label}"
                );
                assert_eq!(hex_of(&r.code_sha256), py["code_sha256"].as_str().unwrap());
                assert_eq!(r.tag, 49);
            }
            (py, t, got) => panic!("{label}: parse_slot {py}, tighter {t:?}, ours {got:?}"),
        }
    }
    assert_eq!(valid, 2);
    // the firmware's own lower bound on the code: its two signature words
    let mut s = hex(o["slot"][0]["hex"].as_str().unwrap());
    s[12..16].copy_from_slice(&4u32.to_le_bytes());
    assert!(parse_slot(&s).is_err());
    // an erased slot
    assert!(matches!(
        parse_slot(&vec![0xFF; (map::SLOT_END - map::SLOT_BASE) as usize]),
        Err(SlotError::Magic(0xFFFF_FFFF))
    ));
}

/// Exit code of the conformance scripts when the firmware tree or python3 is missing or not pinned.
const UNAVAILABLE: i32 = 3;

#[test]
fn oracle_live_matches_vectors() {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance/flash-regen.sh");
    let out = Command::new("bash")
        .arg(script)
        .arg("--check")
        .output()
        .unwrap();
    if out.status.code() == Some(UNAVAILABLE) {
        eprintln!(
            "skipping oracle_live_matches_vectors: no pinned firmware tree or python3 (see conformance/README.md): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return;
    }
    assert_eq!(
        out.status.code(),
        Some(0),
        "the vectors differ from the firmware tree's: run conformance/flash-regen.sh\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn real_build_checks_and_names_its_git() {
    let tree = std::env::var_os("DM32_FIRMWARE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| lib_sh_default("firmware"));
    let (bin, stamp) = (
        tree.join("build/dm32/rfoundry_dm32.bin"),
        tree.join("build/dm32/version"),
    );
    let (Ok(img), Ok(stamp)) = (std::fs::read(&bin), std::fs::read_to_string(&stamp)) else {
        eprintln!(
            "skipping real_build_checks_and_names_its_git: no DM-32 build at {}",
            bin.display()
        );
        return;
    };
    // the Makefile's version stamp: RFOUNDRY_VERSION (what -DRFOUNDRY_GIT got) first
    let want = stamp.split_whitespace().next().unwrap().to_string();
    let c = check_image(&img, None).unwrap();
    assert_eq!(c.manifest_source, ManifestSource::Built);
    assert_eq!(c.git.as_deref(), Some(want.as_str()), "{}", bin.display());
}

/// conformance/lib.sh's default for `var` (`firmware`, `webapp`): the checkout under the user's own home, which lib.sh
/// finds from the account database (under `cargo test`, HOME is a test home: .cargo/config.toml). Empty if bash fails.
fn lib_sh_default(var: &str) -> std::path::PathBuf {
    let lib = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/lib.sh");
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!(". \"$1\" && printf %s \"${var}\""))
        .arg("bash")
        .arg(lib)
        .output();
    std::path::PathBuf::from(
        out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default(),
    )
}
