//! The round-trip fallback: a codeplug write to an upstream build that is not on the known-good list. rf-tui reads
//! the radio's codeplug, encodes it back and compares; only an identical result lets the write go on, and then only
//! after the typed word `unknown` (or `--accept-unknown-build` for a scripted write). Upstream radios come from the
//! library's sim with the VERSION git set to `0badc0de`; no real port is opened, and every file is in a temp dir.

use std::io::Cursor;
use std::path::PathBuf;

use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::kv::{KV_ADDR, KV_SIZE, encode_area, parse_area};
use dm32_codeplug::model::{decode, encode};
use dm32_proto::guard::ReadOnlyGuard;
use dm32_sim::{SimConfig, SimHandle, SimRadio};
use rf_tui::compat::embedded_list;
use rf_tui::gates::{
    EXIT_NOT_CONFIRMED, EXIT_REFUSED, EXIT_USAGE, RoundTripDiff, WriteEnv, WriteRequest, WriteWhat,
    round_trip, run_write_with,
};

const UPSTREAM_CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");
const GIT: &str = "0badc0de";

fn upstream(git: &str) -> SimConfig {
    let mut c = SimConfig::upstream();
    c.version_text = c
        .version_text
        .replace("git=dd35ee19", &format!("git={git}"));
    assert!(c.version_text.contains(&format!("git={git}")));
    c
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "rf-tui-unknown-build-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The corpus with settings-area entry `key` set to `value`.
fn with_entry(key: u16, value: Vec<u8>) -> Vec<u8> {
    let mut b = UPSTREAM_CORPUS.to_vec();
    let sector: [u8; KV_SIZE] = b[KV_ADDR..KV_ADDR + KV_SIZE].try_into().unwrap();
    let mut area = parse_area(&sector);
    area.entries.retain(|(k, _)| *k != key);
    area.entries.push((key, value));
    let new = encode_area(&area, &sector).unwrap();
    b[KV_ADDR..KV_ADDR + KV_SIZE].copy_from_slice(&new);
    b
}

/// Channel 1's tag key, and a live tag value of kind `id` for it (its check is the channel's name check).
fn tag_for_channel_1(img: &[u8], id: u8) -> (u16, Vec<u8>) {
    let off = dm32_codeplug::records::channel_offset(1).2;
    let name: [u8; 16] = img[off..off + 16].try_into().unwrap();
    let chk = dm32_codeplug::tags::name_check(&name).to_le_bytes();
    // kind, system 0xFF (none), check, flags (the base stands on its own), three parameter bytes
    (0x0400, vec![id, 0xFF, chk[0], chk[1], 0x02, 1, 2, 3])
}

struct Done {
    code: i32,
    out: String,
    err: String,
}

impl Done {
    fn text(&self) -> String {
        format!(
            "exit {}\n--- out\n{}--- err\n{}",
            self.code, self.out, self.err
        )
    }
}

fn req(d: &std::path::Path) -> WriteRequest {
    WriteRequest {
        what: WriteWhat::Touch(0x3000),
        keep_identity: false,
        backup: Some(d.join("backup.bin")),
        dry_run: false,
        yes: false,
        allow_scripted: false,
        expect_plan: None,
        replace_keys: false,
        cps: true,
        family: None,
        accept_clear_transmit: false,
        clear_by_typing: false,
        accept_unknown_build: false,
    }
}

fn run(cfg: SimConfig, r: &WriteRequest, typed: &str) -> (Done, SimHandle) {
    let radio = SimRadio::new(cfg);
    let h = radio.handle();
    let mut env = WriteEnv {
        known_good: embedded_list(),
        data_dir: None,
        pacing: rf_tui::write::Pacing {
            delay: Box::new(|_| {}),
        },
        keep_awake: Box::new(|_| Box::new(())),
        ..WriteEnv::default()
    };
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let mut confirm = Cursor::new(typed.as_bytes().to_vec());
    let code = run_write_with(
        move |_| Ok(ReadOnlyGuard::new(radio)),
        "sim",
        r,
        &mut env,
        &mut confirm,
        &mut o,
        &mut e,
    );
    (
        Done {
            code,
            out: String::from_utf8(o).unwrap(),
            err: String::from_utf8(e).unwrap(),
        },
        h,
    )
}

/// Write requests (`X` or `C 5`) that reached the radio.
fn sent(h: &SimHandle) -> usize {
    h.written()
        .iter()
        .filter(|w| w.first() == Some(&b'X') || w.starts_with(&[0x43, 0x05]))
        .count()
        + h.x_requests()
}

const WARNING: &str = "warning: this upstream build (0badc0de) is not on rf-tui's known-good list (list 2026-12-17). rf-tui read this radio's\n\
codeplug and wrote it back identically, so it understands what is there now; it cannot know what newer firmware does\n\
with new fields. Writing is at your own risk.\n\
Type unknown to go on:";

#[test]
fn unknown_build_round_trip_ok_typed_unknown_writes() {
    let d = scratch("ok");
    let cfg = upstream(GIT).with_codeplug(UPSTREAM_CORPUS);
    let (done, h) = run(cfg, &req(&d), "unknown\nwrite 1\n");
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(done.err.contains(WARNING), "{}", done.text());
    // the word comes before the plan's `write N`
    let (u, w) = (
        done.err.find("Type unknown to go on:").unwrap(),
        done.err
            .find("Type `write 1`")
            .expect("the write N question"),
    );
    assert!(u < w, "{}", done.text());
    assert!(sent(&h) > 0, "the sector was written: {}", done.text());
}

#[test]
fn unknown_build_wrong_word_exit_5_nothing_sent() {
    let d = scratch("wrong");
    let cfg = upstream(GIT).with_codeplug(UPSTREAM_CORPUS);
    for typed in ["write 1\n", "Unknown\n", "yes\n", "\n", ""] {
        let (done, h) = run(cfg.clone(), &req(&d), typed);
        if typed.is_empty() {
            // no answer at all is not a yes either: nothing sent
            assert_eq!(sent(&h), 0, "{}", done.text());
            assert_ne!(done.code, 0, "{}", done.text());
            continue;
        }
        assert_eq!(done.code, EXIT_NOT_CONFIRMED, "{typed:?}: {}", done.text());
        assert_eq!(sent(&h), 0, "{typed:?}: {}", done.text());
        assert!(
            !done.err.contains("Type `write"),
            "no write N question after a refused word: {}",
            done.text()
        );
    }
    assert!(!d.join("backup.bin").exists(), "refused before the backup");
}

#[test]
fn unknown_build_round_trip_fails_read_only() {
    let d = scratch("rt-fails");
    // a record this build's codec cannot hold as it is (see `corrupt`)
    let image = corrupt(UPSTREAM_CORPUS);
    let cfg = upstream(GIT).with_codeplug(&image);
    let (done, h) = run(cfg, &req(&d), "unknown\nwrite 1\n");
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert_eq!(sent(&h), 0, "{}", done.text());
    assert!(
        done.err.contains("back identically")
            && done.err.contains("at offset 0x")
            && done.err.contains(" byte"),
        "{}",
        done.text()
    );
    assert!(
        !done.err.contains("Type unknown"),
        "no prompt: {}",
        done.text()
    );
    // the offset and length, never bytes: the message names no run of hex digits longer than an offset
    let msg = done
        .err
        .lines()
        .find(|l| l.contains("at offset 0x"))
        .unwrap();
    let diff = round_trip(&Image::from_bytes(&image), Family::Upstream).unwrap_err();
    assert!(
        msg.contains(&format!("0x{:X}", diff.first)) && msg.contains(&diff.len.to_string()),
        "{msg}"
    );
    assert!(!msg.to_lowercase().contains("0xff 0x"), "{msg}");
}

#[test]
fn unknown_build_scripted_needs_flag() {
    let d = scratch("scripted");
    let cfg = upstream(GIT).with_codeplug(UPSTREAM_CORPUS);
    // a dry run shows the plan's hash (and the warning, without asking)
    let mut dry = req(&d);
    dry.dry_run = true;
    let (done, h) = run(cfg.clone(), &dry, "");
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(
        done.err.contains("not on rf-tui's known-good list"),
        "{}",
        done.text()
    );
    assert!(
        !done.err.contains("Type unknown"),
        "a dry run asks nothing: {}",
        done.text()
    );
    assert_eq!(sent(&h), 0);
    let hash = done
        .out
        .lines()
        .find_map(|l| l.strip_prefix("plan hash: "))
        .unwrap_or_else(|| panic!("no plan hash:\n{}", done.text()))
        .to_string();

    let mut scripted = req(&d);
    scripted.backup = Some(d.join("scripted-backup.bin"));
    scripted.yes = true;
    scripted.expect_plan = Some(hash);
    let (done, h) = run(cfg.clone(), &scripted, "");
    assert_eq!(done.code, EXIT_USAGE, "{}", done.text());
    assert!(
        done.err.contains("--accept-unknown-build"),
        "{}",
        done.text()
    );
    assert_eq!(sent(&h), 0, "{}", done.text());

    scripted.accept_unknown_build = true;
    scripted.backup = Some(d.join("accepted-backup.bin"));
    let (done, h) = run(cfg, &scripted, "");
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(sent(&h) > 0, "{}", done.text());
}

/// The flag and the dry run never skip the round trip: a codeplug that does not come back identically is refused
/// (exit 3, nothing sent) whatever else was given.
#[test]
fn unknown_build_flag_does_not_skip_round_trip() {
    let d = scratch("flag-rt");
    let cfg = upstream(GIT).with_codeplug(&corrupt(UPSTREAM_CORPUS));
    // the hash is never reached: the check refuses before the plan exists
    let hash = "0".repeat(64);
    let mut scripted = req(&d);
    scripted.yes = true;
    scripted.accept_unknown_build = true;
    scripted.expect_plan = Some(hash);
    let (done, h) = run(cfg.clone(), &scripted, "");
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(done.err.contains("back identically"), "{}", done.text());
    assert_eq!(sent(&h), 0, "{}", done.text());

    let mut dry = req(&d);
    dry.dry_run = true;
    dry.accept_unknown_build = true;
    let (done, h) = run(cfg, &dry, "");
    assert_eq!(done.code, EXIT_REFUSED, "{}", done.text());
    assert!(done.err.contains("back identically"), "{}", done.text());
    assert_eq!(sent(&h), 0, "{}", done.text());
}

/// Review focus 4: a codeplug holding a kind this build does not know. The check must keep its bytes (it re-encodes
/// to the same ones) rather than pass because the kind was dropped from both sides.
#[test]
fn round_trip_unknown_kind_bytes_kept() {
    let (key, tag) = tag_for_channel_1(UPSTREAM_CORPUS, 200);
    let image = with_entry(key, tag.clone());
    let have = Image::from_bytes(&image);
    // the model does see the tag, and the kind is one it does not know
    let cp = decode(&have, Family::Upstream);
    let ch = cp
        .channels()
        .iter()
        .find(|e| e.channel.number() == 1)
        .unwrap();
    assert_eq!(ch.kind_id(), Some(200), "the unknown kind is read as such");
    assert_eq!(ch.kind(), None, "and is no kind this build knows");
    // the re-encode carries the tag's bytes as they were
    let again = encode(&cp).unwrap();
    let sector: [u8; KV_SIZE] = again.bytes()[KV_ADDR..KV_ADDR + KV_SIZE]
        .try_into()
        .unwrap();
    let kept = parse_area(&sector)
        .entries
        .into_iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v);
    assert!(
        kept.as_deref() == Some(&tag[..]),
        "the tag's bytes were not kept"
    );
    assert_eq!(round_trip(&have, Family::Upstream), Ok(()));

    // and bytes a re-encode would change fail the check, naming where (see `corrupt`)
    let bad = Image::from_bytes(&corrupt(UPSTREAM_CORPUS));
    let e: RoundTripDiff = round_trip(&bad, Family::Upstream).unwrap_err();
    assert!(e.len > 0);
}

#[test]
fn known_good_build_no_unknown_prompt() {
    let d = scratch("known");
    let cfg = upstream("dd35ee19").with_codeplug(UPSTREAM_CORPUS);
    let (done, h) = run(cfg, &req(&d), "write 1\n");
    assert_eq!(done.code, 0, "{}", done.text());
    assert!(!done.err.contains("unknown"), "{}", done.text());
    assert!(!done.err.contains("known-good list"), "{}", done.text());
    assert!(sent(&h) > 0, "{}", done.text());
}

/// The corpus with something a decode-and-encode does not give back.
///
/// Channel 1's receive frequency with a byte that is no BCD digit pair: the record does not decode, so a re-encode
/// frees channel 1 (its in-use bit) where the radio holds it.
fn corrupt(img: &[u8]) -> Vec<u8> {
    let mut b = img.to_vec();
    b[dm32_codeplug::records::channel_offset(1).2 + 0x10] = 0x5A;
    b
}
