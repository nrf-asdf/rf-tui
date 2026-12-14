//! R3 Task 5: upstream RadioFoundry's images end to end on the simulator, through the same entry points the binary
//! and the TUI use: a fake upstream release source -> the release cache (list, usable, download, verify) -> `flash
//! write` with the pre-flash migration check -> `flash verify` -> `identify` and `codeplug show`.
//!
//! Synthetic data only (the conformance corpora and `synthetic_app` images). No network, no real port; `HOME` points
//! into a scratch dir.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use dm32_codeplug::Family;
use dm32_codeplug::image::Image;
use dm32_codeplug::model::{decode, encode};
use dm32_proto::identify::Firmware;
use dm32_proto::version::RadioFamily;
use dm32_sim::SimConfig;
use rf_tui::codeplug_cmd::{
    CodeplugCmd, CodeplugDone, CodeplugIo, ReadArgs, Source, What, run_show_with, run_with_session,
};
use rf_tui::compat::{codeplug_family, radio_family};
use rf_tui::flash_cmd::{
    FlashCmd, FlashIo, SimSession, VerifyArgs, WriteArgs, run_with_session as flash_with_session,
    sim_session_cfg,
};
use rf_tui::gates::EXIT_REFUSED;
use rf_tui::releases::{
    Asset, Cache, Release, ReleaseFirmware, ReleaseSource, firmwares, preferred,
};
use sha2::{Digest, Sha256};

const CORPUS: &[u8] = include_bytes!("../../../conformance/codeplug/corpus.bin");
const UPSTREAM: &[u8] = include_bytes!("../../../conformance/codeplug-upstream/corpus.bin");
const FORK_GIT: &str = "144fc773";
const UPSTREAM_GIT: &str = "dd35ee19";
const TAG: &str = "v26.11";
const STEM: &str = "rfoundry-dm32-v26.11";

struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The lock every test holds, and `HOME` at a fresh scratch dir for it.
fn home(name: &str) -> (MutexGuard<'static, ()>, Scratch) {
    static LOCK: Mutex<()> = Mutex::new(());
    let g = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let d = std::env::temp_dir().join(format!("dm32-r3-e2e-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    // SAFETY: every test in this binary holds LOCK while it runs, so no other thread reads the environment meanwhile
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("HOME", &d);
        std::env::remove_var("RFTUI_ALLOW_SCRIPTED_WRITE");
    }
    (g, Scratch(d))
}

fn sha(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// Upstream RadioFoundry's releases as a fake source serves them: the list and every asset's bytes by URL.
struct FakeUpstream {
    list: Vec<Release>,
    files: HashMap<String, Vec<u8>>,
    fetched: std::sync::Arc<Mutex<Vec<String>>>,
}

impl ReleaseSource for FakeUpstream {
    fn family(&self) -> RadioFamily {
        RadioFamily::Upstream
    }
    fn list(&self) -> Result<Vec<Release>, String> {
        Ok(self.list.clone())
    }
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        self.fetched.lock().unwrap().push(url.to_string());
        self.files
            .get(url)
            .cloned()
            .ok_or_else(|| format!("HTTP 404 {url}"))
    }
}

/// One release `v26.11` with a DM-32 image (git `dd35ee19`, manifest, `SHA256SUMS`) and another board's image (never
/// offered).
fn fake_upstream() -> (FakeUpstream, Vec<u8>) {
    let img = dm32_sim::synthetic_app(UPSTREAM_GIT, 0x8000, 9);
    let mut m = serde_json::to_value(dm32_flash::image::dev_build_manifest(&img)).unwrap();
    m["dev_build"] = false.into();
    m["git"] = UPSTREAM_GIT.into();
    m["version"] = TAG.into();
    m["format"] = "rfoundry-release/1".into();
    m["board"] = "dm32".into();
    m["image"]["file"] = format!("{STEM}.bin").into();
    m["variant"] = "full".into();
    let other = b"another board's image".to_vec();
    let url = |n: &str| format!("https://fake.invalid/{TAG}/{n}");
    let mut files = HashMap::new();
    let mut assets = Vec::new();
    for (name, bytes) in [
        (format!("{STEM}.bin"), img.clone()),
        (format!("{STEM}.json"), serde_json::to_vec(&m).unwrap()),
        (
            "SHA256SUMS".to_string(),
            format!("{}  {STEM}.bin\n", sha(&img)).into_bytes(),
        ),
        ("rfoundry-other-v26.11.bin".to_string(), other),
    ] {
        files.insert(url(&name), bytes.clone());
        assets.push(Asset {
            name: name.clone(),
            url: url(&name),
            size: bytes.len() as u64,
            unusable: None,
        });
    }
    (
        FakeUpstream {
            list: vec![Release {
                tag: TAG.into(),
                published: "2026-12-10T10:00:00Z".into(),
                git: Some(UPSTREAM_GIT.into()),
                assets,
                unusable: None,
            }],
            files,
            fetched: Default::default(),
        },
        img,
    )
}

/// The upstream release picked and downloaded through the cache (the TUI picker's steps): listed, its DM-32
/// firmware chosen, checked usable, downloaded and verified. The image's and the manifest's paths.
fn pick_and_download(cache: &Cache, src: &FakeUpstream) -> (PathBuf, PathBuf, ReleaseFirmware) {
    let listed = cache.list(src).unwrap();
    assert_eq!(listed.releases.len(), 1);
    let fws = firmwares(&listed.releases[0], RadioFamily::Upstream);
    assert_eq!(fws.len(), 1, "only the DM-32's image is offered: {fws:?}");
    let fw = preferred(&fws, None, &mut |f| cache.manifest(src, f).ok()?.variant)
        .expect("the full variant")
        .clone();
    cache.usable(src, &fw).unwrap();
    let (bin, man) = cache.get(src, &fw).unwrap();
    (bin, man, fw)
}

fn session(f: Family, image: &[u8]) -> SimSession {
    sim_session_cfg("sim", |mut c| {
        if f == Family::Upstream {
            let u = SimConfig::upstream();
            c.version_text = u.version_text;
            c.program_flash = u.program_flash;
        }
        c.with_codeplug(image)
    })
    .unwrap()
}

struct Flashing {
    done: rf_tui::gates::flash::Flashed,
    out: String,
    err: String,
}

impl Flashing {
    fn text(&self) -> String {
        format!("{}\n--- stderr ---\n{}", self.out, self.err)
    }
}

fn flash(cmd: FlashCmd, typed: &str, s: &SimSession) -> Flashing {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut confirm = Cursor::new(typed.as_bytes().to_vec());
    let done = flash_with_session(
        cmd,
        FlashIo {
            confirm: &mut confirm,
            out: &mut out,
            err: &mut err,
            rom_countdown: false,
        },
        s,
    );
    Flashing {
        done,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

fn write_cmd(bin: &Path, man: &Path, dry_run: bool, accept: bool) -> FlashCmd {
    FlashCmd::Write(WriteArgs {
        port: "sim".into(),
        any_cable: false,
        image: bin.to_path_buf(),
        slow_cable: false,
        manifest: Some(man.to_path_buf()),
        backup: true,
        use_backup: None,
        data_flash: false,
        dry_run,
        yes: false,
        expect_plan: None,
        accept_clear_transmit: accept,
    })
}

fn verify_cmd(bin: &Path, man: &Path) -> FlashCmd {
    FlashCmd::Verify(VerifyArgs {
        port: "sim".into(),
        any_cable: false,
        image: bin.to_path_buf(),
        manifest: Some(man.to_path_buf()),
    })
}

/// A write that went through: the radio was written and verified byte for byte. The sim then stays silent after the
/// loader's reset (as a real radio does), so the run ends with exit 7 and the power-cycle advice; the operator's
/// step comes before the next command ([`SimSession::identify`]).
fn assert_written(w: &Flashing) {
    assert!(w.done.report.is_some(), "{}", w.text());
    assert!(w.out.contains("verified all"), "{}", w.text());
    assert_eq!(w.done.code, 7, "{}", w.text());
    assert!(
        w.err.contains("switch the radio off and on"),
        "{}",
        w.text()
    );
}

/// The sector count a dry run plans ("plan: N of M sectors differ").
fn planned(f: &Flashing) -> usize {
    f.out
        .lines()
        .find_map(|l| l.strip_prefix("plan: "))
        .and_then(|l| l.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no plan line: {}", f.text()))
}

fn family_now(s: &SimSession) -> (Option<RadioFamily>, String) {
    let fw = s.identify().unwrap();
    let git = match &fw {
        Firmware::OpenFw { version, .. } => version.git.clone(),
        other => panic!("{other:?}"),
    };
    (radio_family(&fw), git)
}

/// The radio's codeplug read through the session (`codeplug read`), then `codeplug show --json` of that file with
/// `family` as `--family` (what `show --port` does with the family the radio identified as): (exit code, stdout, stderr).
fn read_and_show(s: &SimSession, dir: &Path, family: Family) -> (i32, serde_json::Value) {
    let out = dir.join(format!("read-{}.bin", family.name()));
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let mut confirm = Cursor::new(Vec::new());
    let done: CodeplugDone = run_with_session(
        CodeplugCmd::Read(ReadArgs {
            port: "sim".into(),
            out: out.clone(),
            cps: false,
        }),
        CodeplugIo {
            confirm: &mut confirm,
            out: &mut o,
            err: &mut e,
        },
        s,
    );
    assert_eq!(done.code, 0, "{}", String::from_utf8_lossy(&e));
    let (mut o, mut e) = (Vec::new(), Vec::new());
    let code = run_show_with(
        Source::File(out),
        What::Channels,
        true,
        Some(family),
        &mut o,
        &mut e,
    );
    let mut v: serde_json::Value = serde_json::from_slice(&o).unwrap_or_default();
    // `show` adds `has_secret` to each system; every other field is the decode's own
    if let Some(a) = v["systems"].as_array_mut() {
        for x in a {
            x.as_object_mut().unwrap().remove("has_secret");
        }
    }
    (code, v)
}

/// A codeplug decoded as `f`, as the JSON `show` prints it.
fn decoded(img: &[u8], f: Family) -> serde_json::Value {
    serde_json::to_value(decode(&Image::from_bytes(img), f)).unwrap()
}

/// The fork's corpus without its AM and parked-kind channels: no marker of either family (plain FM/DMR).
fn plain() -> Vec<u8> {
    let mut cp = decode(&Image::from_bytes(CORPUS), Family::Fork);
    for n in [22, 23, 24, 25, 26] {
        cp.remove_channel(n).unwrap();
    }
    encode(&cp).unwrap().bytes().to_vec()
}

/// Upstream's corpus without the records only the fork's signs mark: upstream's own codeplug.
fn upstream_image() -> Vec<u8> {
    let mut cp = decode(&Image::from_bytes(UPSTREAM), Family::Fork);
    for n in [46, 52] {
        cp.remove_channel(n).unwrap();
    }
    while !cp.keyring().keys().is_empty() {
        cp.remove_key(0).unwrap();
    }
    encode(&cp).unwrap().bytes().to_vec()
}

/// A fake upstream release with one DM-32 image: picked, downloaded, verified (SHA256SUMS, manifest, `flash check`),
/// written to an upstream sim radio, and `flash verify` passes. Nothing fetched for the other board's image, the
/// release kept under upstream's own cache dir.
#[test]
fn upstream_release_to_install_on_sim() {
    let (_g, h) = home("up-install");
    let (src, img) = fake_upstream();
    let cache_dir = h.join("firmware");
    let cache = Cache::new(cache_dir.clone());
    let (bin, man, fw) = pick_and_download(&cache, &src);
    assert_eq!(fw.stem, STEM);
    assert_eq!(std::fs::read(&bin).unwrap(), img);
    assert!(
        bin.starts_with(cache_dir.join("RadioFoundry-RadioFoundry").join(TAG)),
        "upstream's own cache dir: {}",
        bin.display()
    );
    assert!(
        !src.fetched
            .lock()
            .unwrap()
            .iter()
            .any(|u| u.contains("other")),
        "another board's image is never downloaded"
    );

    // the radio runs upstream already, a different build of it: a same-family install
    let s = session(Family::Upstream, &upstream_image());
    let before = s.handle().program_flash();
    assert_ne!(
        &before[0xC000..0xC000 + img.len()],
        &img[..],
        "the image is not on the radio yet"
    );
    let dry = flash(write_cmd(&bin, &man, true, false), "", &s);
    assert_eq!(dry.done.code, 0, "{}", dry.text());
    assert!(dry.out.contains("plan hash "), "{}", dry.text());
    assert!(
        !dry.out.contains("warning: this firmware is for"),
        "same family: no warning\n{}",
        dry.text()
    );
    let n = planned(&dry);
    let w = flash(
        write_cmd(&bin, &man, false, false),
        &format!("write {n}\n"),
        &s,
    );
    assert_written(&w);
    let after = s.handle().program_flash();
    assert_ne!(after, before, "the write changed the program flash");
    assert_eq!(&after[0xC000..0xC000 + img.len()], &img[..]);
    let v = flash(verify_cmd(&bin, &man), "", &s);
    assert_eq!(v.done.code, 0, "{}", v.text());
    assert_eq!(
        family_now(&s),
        (Some(RadioFamily::Upstream), UPSTREAM_GIT.into())
    );
}

/// A fork radio with a plain codeplug takes the upstream image (one dry run, then the typed write); the radio then
/// identifies as upstream, `flash verify` passes, and `codeplug show` reads its codeplug with upstream's meanings.
#[test]
fn fork_to_upstream_whole_path() {
    let (_g, h) = home("fork-to-up");
    let (src, img) = fake_upstream();
    let cache = Cache::new(h.join("firmware"));
    let (bin, man, _) = pick_and_download(&cache, &src);
    assert_eq!(std::fs::read(&bin).unwrap(), img);

    let s = session(Family::Fork, &plain());
    assert_eq!(family_now(&s), (Some(RadioFamily::Fork), FORK_GIT.into()));
    let fork_view = read_and_show(&s, &h, Family::Fork);
    assert_eq!(fork_view.0, 0);

    let dry = flash(write_cmd(&bin, &man, true, false), "", &s);
    assert_eq!(dry.done.code, 0, "{}", dry.text());
    // the family warning line, the migration check and the plan; nothing written
    assert!(
        dry.out.lines().any(|l| l.starts_with(
            "warning: this firmware is for upstream RadioFoundry, the radio runs the DM32-nxdn-p25 fork"
        )),
        "{}",
        dry.text()
    );
    assert!(dry.out.contains("migration check"), "{}", dry.text());
    assert!(dry.out.contains("plan hash "), "{}", dry.text());
    assert!(
        dry.out.contains("dry run: nothing was written"),
        "{}",
        dry.text()
    );
    assert_eq!(family_now(&s).1, FORK_GIT, "a dry run writes nothing");

    let n = planned(&dry);
    let w = flash(
        write_cmd(&bin, &man, false, false),
        &format!("write {n}\n"),
        &s,
    );
    assert_written(&w);
    assert!(
        w.done.plan.as_ref().unwrap().accepted.is_empty(),
        "a plain codeplug has no class (a) hit"
    );

    let (now, git) = family_now(&s);
    assert_eq!(
        (now, git.as_str()),
        (Some(RadioFamily::Upstream), UPSTREAM_GIT)
    );
    let v = flash(verify_cmd(&bin, &man), "", &s);
    assert_eq!(v.done.code, 0, "{}", v.text());

    // the same codeplug bytes, now read with upstream's meanings (the radio's family decides)
    let image = s.handle().image();
    let radio_family = codeplug_family(now).expect("a known family");
    assert_eq!(radio_family, Family::Upstream);
    let (code, up_view) = read_and_show(&s, &h, radio_family);
    assert_eq!(code, 0);
    assert_eq!(up_view, decoded(&image, radio_family));
    assert_eq!(fork_view.1, decoded(&image, Family::Fork));
    // a plain FM/DMR codeplug reads alike in both families: nothing in it changes meaning (no class (a) hit)
    assert_eq!(up_view, fork_view.1);
}

/// An upstream radio whose codeplug is upstream's (class (a): U2, the NXDN scrambler) is offered the fork's image: refused
/// (exit 3) without the typed acceptance, nothing sent, no backup; a dry run lists the hits without refusing; typing
/// `clear 1` writes it (the accepted hits are in the plan), leaving the radio on the fork.
#[test]
fn upstream_to_fork_u2_refused_then_accepted() {
    let (_g, h) = home("up-to-fork");
    // the upstream radio holds an upstream-marked codeplug that upstream's U2 (NXDN scrambler) would clear on the fork
    let s = session(Family::Upstream, UPSTREAM);
    let fork_img = dm32_sim::synthetic_app(FORK_GIT, 0x8000, 7);
    let m = serde_json::to_vec(&dm32_flash::image::dev_build_manifest(&fork_img)).unwrap();
    let (bin, man) = (h.join("fork.bin"), h.join("fork.json"));
    std::fs::write(&bin, &fork_img).unwrap();
    std::fs::write(&man, &m).unwrap();

    let before = s.handle().program_flash();
    // the write without the acceptance (the TUI's entry asks `clear N`; `write 8` is not it): refused, nothing sent,
    // no backup
    let refused = flash(write_cmd(&bin, &man, false, false), "write 8\n", &s);
    assert_eq!(refused.done.code, EXIT_REFUSED, "{}", refused.text());
    assert!(refused.done.report.is_none());
    assert!(refused.done.bundle.is_none(), "{}", refused.text());
    assert!(
        s.handle().stub_frames().is_empty(),
        "the loader was not sent"
    );
    assert_eq!(s.handle().program_flash(), before, "nothing written");
    assert!(
        refused.err.contains("the class (a) hits were not accepted"),
        "{}",
        refused.text()
    );
    assert!(
        dry_hint_ok(&refused),
        "the hit is listed with its id\n{}",
        refused.text()
    );

    // a dry run lists the hits without refusing (ruling 8.2) and names the acceptance
    let dry = flash(write_cmd(&bin, &man, true, false), "", &s);
    assert_eq!(dry.done.code, 0, "{}", dry.text());
    assert!(dry.out.contains("  U2 "), "U2 listed:\n{}", dry.text());
    assert!(dry.out.contains("plan hash "), "{}", dry.text());
    let plan = dry.done.plan.as_ref().expect("plan shown");
    assert!(plan.accepted.iter().any(|x| x.id == "U2"));
    assert_eq!(s.handle().program_flash(), before);

    // accepted: written, the accepted hits in the plan
    let n = planned(&dry);
    let ok = flash(
        write_cmd(&bin, &man, false, false),
        &format!("clear 1\nwrite {n}\n"),
        &s,
    );
    assert_written(&ok);
    let ids: Vec<&str> = ok
        .done
        .plan
        .as_ref()
        .unwrap()
        .accepted
        .iter()
        .map(|x| x.id)
        .collect();
    assert!(ids.contains(&"U2"), "{ids:?}");
    // the dry run's hash already binds the class (a) set (ruling 8.2): the same hash then passes `--expect-plan`
    assert_eq!(ok.done.plan.as_ref().unwrap().hash, plan_hash_plain(&dry));
    assert_eq!(family_now(&s), (Some(RadioFamily::Fork), FORK_GIT.into()));
}

fn dry_hint_ok(f: &Flashing) -> bool {
    f.out.contains("  U2 channel 46")
}

/// The plan hash a dry run printed.
fn plan_hash_plain(f: &Flashing) -> String {
    f.out
        .lines()
        .find_map(|l| l.strip_prefix("plan hash "))
        .unwrap()
        .to_string()
}
