//! Install from a release (stage 7b spec §3.3): the fork's release list, a release's firmwares (the radio's preset
//! first), and the download, all on a worker thread so the network never blocks the screen. Every check of a
//! downloaded file is [`Cache::get`]'s (`SHA256SUMS`, the manifest's `image.sha256`, `flash check`); the install then
//! runs `flash check` again and the write's gates, as for a custom file. Rendering is in [`super::flasher_ui`].

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use dm32_proto::identify::Firmware;

use crate::app::{Action, App, LogLine};
use crate::compat::known_gits;
use crate::flash_cmd::SIM_DIR;
use crate::gates::flash::default_data_dir;
use crate::releases::{
    Cache, Known, ListResult, Release, ReleaseFirmware, ReleaseSource, firmwares, label, preferred,
};
use crate::tui::flasher::Field;
use dm32_proto::version::RadioFamily;

/// Said while network work runs, for whatever it refuses (an operation, quitting, leaving the port).
pub const DOWNLOADING: &str = "a download is running: wait for it to finish";
/// What the UI says (message and log) when the network worker ends without a result (it panicked).
pub const WORKER_GONE: &str = "the download's worker stopped without a result";

/// The release source every worker shares (`GitHub` in the binary, a fake in tests).
pub type SharedSource = Arc<dyn ReleaseSource + Send + Sync>;

/// One firmware of the open release, as offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantRow {
    pub fw: ReleaseFirmware,
    /// Its manifest's `variant` (`None`: unknown, or the manifest could not be read).
    pub variant: Option<String>,
    /// Why it is not offered (the list's mark, or [`Cache::usable`]'s refusal).
    pub unusable: Option<String>,
}

/// The open release's firmwares: the one for the radio's preset first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variants {
    pub release: Release,
    pub rows: Vec<VariantRow>,
    pub row: usize,
    /// The preset matched: the radio's, `full` when it reports none.
    pub preset: String,
    /// `no <preset> build in this release` when none matches.
    pub missing: Option<String>,
}

/// The release picker's state; the list stays between openings (`r` asks again).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picker {
    /// Shown in place of the Install form.
    pub open: bool,
    /// The list has been asked for at least once.
    pub listed: bool,
    pub releases: Vec<Release>,
    /// `offline: cached list from <time>` when the list is the cached one.
    pub offline: Option<String>,
    /// Why there is no list (`no releases cached yet: …`).
    pub error: Option<String>,
    pub row: usize,
    pub variants: Option<Variants>,
}

/// The release a downloaded firmware came from: what the Install form shows, with its labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    pub tag: String,
    pub stem: String,
    pub labels: Vec<Known>,
}

/// What the worker sends back.
pub enum NetEvent {
    /// A progress line for the log.
    Line(String),
    Listed(Result<ListResult, String>),
    Variants(Variants),
    Got {
        picked: Picked,
        result: Result<(PathBuf, PathBuf), String>,
    },
}

/// Network work in flight. While it is `Some` in [`App::fetching`], the app is busy.
pub struct NetJob {
    pub events: Receiver<NetEvent>,
    /// Its result arrived (a worker that ends without one stopped on an error).
    pub done: bool,
    /// A download (not a list or a release's firmwares): its source cannot be switched away from.
    download: bool,
}

impl NetJob {
    pub fn is_download(&self) -> bool {
        self.download
    }
}

/// The words of a label on a release row.
pub fn label_text(k: Known) -> &'static str {
    match k {
        Known::OnRadio => "on the radio",
        Known::Known => "known to this rf-tui",
        Known::Newer => "newer than this rf-tui knows",
        Known::Older => "older than this rf-tui knows",
        Known::NotInList => "not known to this rf-tui",
    }
}

/// What the Install form says before Run about a release this rf-tui does not know: the newer label of the global
/// constraints (the fork list, `known_gits(RadioFamily::Fork)`, in brackets), or the same sentence with "older" or "not known to".
pub fn warning(labels: &[Known]) -> Option<String> {
    warning_for(RadioFamily::Fork, labels)
}

/// [`warning`] against `family`'s known list (the release source's family).
pub fn warning_for(family: RadioFamily, labels: &[Known]) -> Option<String> {
    let what = labels.iter().find_map(|k| match k {
        Known::Newer => Some("newer than this rf-tui knows"),
        Known::Older => Some("older than this rf-tui knows"),
        Known::NotInList => Some("not known to this rf-tui"),
        _ => None,
    })?;
    Some(format!(
        "{what} ({}): codeplug editing becomes read-only until rf-tui is updated",
        known_gits(family).join(", ")
    ))
}

/// The family the connected radio runs (`None`: not identified, or stock firmware).
fn radio_family_of(app: &App) -> Option<RadioFamily> {
    app.firmware.as_ref().and_then(crate::compat::radio_family)
}

/// Ruling R23, on a release row: the releases are the source's family (`app.release_source().family()`), so on a radio that runs the other
/// family each says so, beside its other labels. `None`: the same family, or the radio's not known.
pub fn family_label(app: &App) -> Option<String> {
    let release = crate::compat::codeplug_family(Some(app.release_source().family()))?;
    let radio = crate::compat::codeplug_family(radio_family_of(app))?;
    (release != radio).then(|| {
        format!(
            "warning: for {}, the radio runs {}",
            crate::codeplug_cmd::family_title(release),
            crate::codeplug_cmd::family_title(radio)
        )
    })
}

/// Ruling R23, before the Run that would install a release: the release is for one family and the radio runs the
/// other ([`crate::compat::cross_family_warning`]): the install runs the migration check itself (before the loader).
pub fn family_warning(app: &App) -> Option<String> {
    crate::compat::cross_family_warning(
        Some(app.release_source().family()),
        radio_family_of(app),
        crate::compat::FamilyCheck::OnRun,
    )
}

/// `<data_dir>/firmware`, or `<data_dir>/sim/firmware` on a simulated session (as the sim backups).
pub fn firmware_dir(app: &App) -> Option<PathBuf> {
    let base = app.data_dir.clone().or_else(default_data_dir)?;
    let base = if app.session.is_some() {
        base.join(SIM_DIR)
    } else {
        base
    };
    Some(base.join("firmware"))
}

/// The radio's preset, `full` when it reports none (what [`preferred`] matches).
fn preset_of(app: &App) -> Option<String> {
    match &app.firmware {
        Some(Firmware::OpenFw { version, .. }) => version.preset.clone(),
        _ => None,
    }
}

fn radio_git(app: &App) -> Option<String> {
    match &app.firmware {
        Some(Firmware::OpenFw { version, .. }) => Some(version.git.clone()),
        _ => None,
    }
}

/// A source that tells the log what it fetches.
struct Logged<'a> {
    inner: &'a dyn ReleaseSource,
    tx: &'a Sender<NetEvent>,
}

impl Logged<'_> {
    fn say(&self, s: String) {
        let _ = self.tx.send(NetEvent::Line(s));
    }
}

impl ReleaseSource for Logged<'_> {
    fn family(&self) -> RadioFamily {
        self.inner.family()
    }
    fn list(&self) -> Result<Vec<Release>, String> {
        self.say("asking for the release list".into());
        let r = self.inner.list();
        match &r {
            Ok(l) => self.say(format!("  {} releases", l.len())),
            Err(e) => self.say(format!("  failed: {e}")),
        }
        r
    }
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        self.say(format!("fetching {url}"));
        let r = self.inner.fetch(url);
        match &r {
            Ok(b) => self.say(format!("  {} bytes", b.len())),
            Err(e) => self.say(format!("  failed: {e}")),
        }
        r
    }
}

/// Start `work` on a worker with the app's source and cache dir. Refused while other network work or an operation
/// runs, or when there is no data dir.
fn spawn(
    app: &mut App,
    download: bool,
    work: impl FnOnce(&dyn ReleaseSource, &Cache, &Sender<NetEvent>) + Send + 'static,
) {
    if app.fetching.is_some() {
        app.message = Some(DOWNLOADING.into());
        return;
    }
    if app.op.is_some() {
        app.message = Some(crate::app::OP_RUNNING.into());
        return;
    }
    let Some(dir) = firmware_dir(app) else {
        app.message = Some("no data directory for the firmware cache".into());
        return;
    };
    let (tx, rx) = mpsc::channel();
    let src = Arc::clone(app.release_source());
    let started = std::thread::Builder::new()
        .name(crate::tui::op::NET_THREAD.into())
        .spawn(move || {
            let logged = Logged {
                inner: &*src,
                tx: &tx,
            };
            work(&logged, &Cache::new(dir), &tx);
        });
    if let Err(e) = started {
        app.message = Some(format!("the download's worker could not be started: {e}"));
        return;
    }
    app.fetching = Some(NetJob {
        events: rx,
        done: false,
        download,
    });
}

/// Ask for the release list (`Cache::list`: the release pages, the cached list when it fails).
pub fn refresh(app: &mut App) {
    app.flasher.picker.listed = true;
    spawn(app, false, |src, cache, tx| {
        let _ = tx.send(NetEvent::Listed(cache.list(src)));
    });
}

/// Show the picker (Install, source `release`); the first time, the list is asked for.
pub fn open(app: &mut App) {
    let p = &mut app.flasher.picker;
    p.open = true;
    p.variants = None;
    if !p.listed {
        refresh(app);
    }
}

/// Open the selected release: its firmwares, each with its variant (from its manifest) and whether it can be used
/// ([`Cache::usable`]), the radio's preset first.
fn open_release(app: &mut App) {
    let p = &app.flasher.picker;
    let Some(r) = p.releases.get(p.row).cloned() else {
        return;
    };
    if let Some(u) = &r.unusable {
        app.message = Some(format!("{}: unusable: {u}", r.tag));
        return;
    }
    let preset = preset_of(app);
    spawn(app, false, move |src, cache, tx| {
        let fws = firmwares(&r, src.family());
        let mut rows: Vec<VariantRow> = fws
            .iter()
            .map(|fw| {
                let variant = match &fw.unusable {
                    Some(_) => None,
                    None => cache.manifest(src, fw).ok().and_then(|m| m.variant),
                };
                let unusable = fw.unusable.clone().or_else(|| cache.usable(src, fw).err());
                VariantRow {
                    fw: fw.clone(),
                    variant,
                    unusable,
                }
            })
            .collect();
        let want = preset.clone().unwrap_or_else(|| "full".into());
        let first = {
            let mut variant_of = |f: &ReleaseFirmware| {
                rows.iter()
                    .find(|r| r.fw.stem == f.stem && r.unusable.is_none())
                    .and_then(|r| r.variant.clone())
            };
            preferred(&fws, preset.as_deref(), &mut variant_of).map(|f| f.stem.clone())
        };
        let missing = match &first {
            Some(stem) => {
                let i = rows.iter().position(|r| &r.fw.stem == stem).unwrap_or(0);
                let row = rows.remove(i);
                rows.insert(0, row);
                None
            }
            None => Some(format!("no {want} build in this release")),
        };
        let _ = tx.send(NetEvent::Variants(Variants {
            release: r,
            rows,
            row: 0,
            preset: want,
            missing,
        }));
    });
}

/// Download and check the selected firmware (`Cache::get`); the form is filled when it arrives.
fn download(app: &mut App) {
    let Some(v) = &app.flasher.picker.variants else {
        return;
    };
    let Some(row) = v.rows.get(v.row) else {
        return;
    };
    if let Some(u) = &row.unusable {
        app.message = Some(format!("{}: unusable: {u}", row.fw.stem));
        return;
    }
    let fw = row.fw.clone();
    let picked = Picked {
        tag: v.release.tag.clone(),
        stem: fw.stem.clone(),
        labels: label(
            &v.release,
            radio_git(app).as_deref(),
            &known_gits(app.release_source().family()),
            &app.flasher.picker.releases,
        ),
    };
    spawn(app, true, move |src, cache, tx| {
        let _ = tx.send(NetEvent::Line(format!(
            "{}: {} (checked against SHA256SUMS, its manifest and flash check before use)",
            picked.tag, picked.stem
        )));
        let result = cache.get(src, &fw);
        let _ = tx.send(NetEvent::Got { picked, result });
    });
}

/// The picker's keys (Install, source `release`, the picker open). Nothing is started while network work runs; Esc
/// still goes back unless a download is in flight.
pub fn update(app: &mut App, action: Action) {
    // Esc is free while only a list or a release's firmwares loads: the form's `source` can then be switched
    let leaving = action == Action::Back && app.fetching.as_ref().is_some_and(|j| !j.is_download());
    if app.fetching.is_some() && !leaving {
        app.message = Some(DOWNLOADING.into());
        return;
    }
    let p = &mut app.flasher.picker;
    match (&mut p.variants, action) {
        (Some(v), Action::Up) => v.row = v.row.saturating_sub(1),
        (Some(v), Action::Down) => v.row = (v.row + 1).min(v.rows.len().saturating_sub(1)),
        (Some(_), Action::Select) => download(app),
        (Some(_), Action::Back) => p.variants = None,
        (None, Action::Up) => p.row = p.row.saturating_sub(1),
        (None, Action::Down) => p.row = (p.row + 1).min(p.releases.len().saturating_sub(1)),
        (None, Action::Select) => open_release(app),
        (None, Action::Back) => p.open = false,
        (_, Action::Refresh) => {
            p.variants = None;
            refresh(app);
        }
        _ => {}
    }
}

/// Move what the worker has sent into the app (never blocks; called every tick).
pub fn poll(app: &mut App) {
    loop {
        let Some(job) = &app.fetching else { return };
        let ev = match job.events.try_recv() {
            Ok(ev) => ev,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                if !job.done {
                    app.push_log(LogLine {
                        text: WORKER_GONE.into(),
                        err: true,
                    });
                    app.message = Some(WORKER_GONE.into());
                }
                app.fetching = None;
                return;
            }
        };
        if !matches!(ev, NetEvent::Line(_))
            && let Some(job) = &mut app.fetching
        {
            job.done = true;
        }
        match ev {
            NetEvent::Line(text) => app.push_log(LogLine { text, err: false }),
            NetEvent::Listed(r) => {
                let p = &mut app.flasher.picker;
                match r {
                    Ok(l) => {
                        p.releases = l.releases;
                        p.offline = l.offline;
                        p.error = None;
                    }
                    Err(e) => {
                        p.releases.clear();
                        p.offline = None;
                        p.error = Some(e);
                    }
                }
                p.row = p.row.min(p.releases.len().saturating_sub(1));
            }
            NetEvent::Variants(v) => app.flasher.picker.variants = Some(v),
            NetEvent::Got { picked, result } => match result {
                Ok((bin, json)) => {
                    app.push_log(LogLine {
                        text: format!("checked and cached: {}", bin.display()),
                        err: false,
                    });
                    let f = &mut app.flasher;
                    f.forms.install.set_files(&bin, Some(&json));
                    f.forms.install.release = Some(picked);
                    f.picker.open = false;
                    f.picker.variants = None;
                    f.select_field(Field::Run);
                }
                Err(e) => {
                    app.push_log(LogLine {
                        text: format!("{}: not used: {e}", picked.stem),
                        err: true,
                    });
                    app.message = Some(format!("{}: {e}", picked.stem));
                }
            },
        }
    }
}
