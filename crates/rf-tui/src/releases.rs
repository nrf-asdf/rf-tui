//! Firmware releases from GitHub: list, cache, download, checks.
//!
//! The only network code in rf-tui. [`GitHub`] is the one real [`ReleaseSource`]; everything else takes a
//! `&dyn ReleaseSource`, so tests serve a fake and never touch the network. A downloaded `.bin` is used only after
//! its SHA-256 equals both its `SHA256SUMS` line and its manifest's `image.sha256`, and `flash check` (with the
//! manifest) accepts it ([`Cache::get`]).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use dm32_flash::image::Manifest;

use crate::flash_cmd::{CheckArgs, run_check};

/// The release repo, from `UPSTREAM.lock` `[firmware] repo` (build.rs).
pub const REPO: &str = env!("DM32_FW_REPO");
/// The family every release of [`REPO`] is for: the fork's releases (ruling R23 compares it with the radio's).
pub const RELEASE_FAMILY: dm32_proto::version::RadioFamily = dm32_proto::version::RadioFamily::Fork;
/// Releases per page of the list (GitHub's maximum).
const PER_PAGE: usize = 100;
/// Pages one refresh may ask for. The fork publishes several releases a day, so the release this rf-tui knows
/// can be far down the list; paging stops at the first page that holds one (or a short page, or this cap).
const MAX_PAGES: u32 = 10;
/// Largest download accepted (an image is under 1 MB; the biggest release asset is a zip of a few MB).
const MAX_BODY: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// Why this asset is never downloaded (a name that is not a plain file name, no name or URL in the JSON).
    #[serde(default)]
    pub unusable: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub tag: String,
    /// ISO 8601 UTC (`2026-11-29T21:00:00Z`): compares correctly as text.
    pub published: String,
    /// The tag's suffix after the last `-` when it is 8 hex characters.
    pub git: Option<String>,
    pub assets: Vec<Asset>,
    /// Why nothing of this release is downloaded (no tag, a tag that is not a plain name, not a release object).
    #[serde(default)]
    pub unusable: Option<String>,
}

/// Where releases come from. The one real source is [`GitHub`]; tests give a fake.
pub trait ReleaseSource {
    fn list(&self) -> Result<Vec<Release>, String>;
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String>;
}

/// The fork's GitHub releases, over HTTPS (rustls). Fetched only when asked, never on a timer; the User-Agent is
/// `rf-tui/<version>` and nothing else identifies the user.
pub struct GitHub;

/// The User-Agent every request sends.
pub const USER_AGENT: &str = concat!("rf-tui/", env!("CARGO_PKG_VERSION"));

fn agent() -> ureq::Agent {
    let t = Some(Duration::from_secs(10));
    ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_resolve(t)
        .timeout_connect(t)
        .timeout_recv_response(t)
        // a whole download, so a stalled body ends too
        .timeout_global(Some(Duration::from_secs(120)))
        // a redirect to plain HTTP is refused too
        .https_only(true)
        .build()
        .into()
}

fn http_get(url: &str, accept: Option<&str>) -> Result<Vec<u8>, String> {
    if !url.starts_with("https://") {
        return Err(format!("refusing a non-HTTPS URL: {url}"));
    }
    let mut req = agent().get(url);
    if let Some(a) = accept {
        req = req.header("Accept", a);
    }
    let mut resp = req.call().map_err(|e| match e {
        ureq::Error::StatusCode(c) => format!("HTTP {c}"),
        other => other.to_string(),
    })?;
    resp.body_mut()
        .with_config()
        .limit(MAX_BODY)
        .read_to_vec()
        .map_err(|e| e.to_string())
}

/// Page `n` (from 1) of the release list.
fn page_url(n: u32) -> Result<String, String> {
    Ok(format!("{}&page={n}", api_url()?))
}

fn api_url() -> Result<String, String> {
    let path = REPO
        .strip_prefix("https://github.com/")
        .ok_or_else(|| format!("release repo {REPO:?} is not a github.com URL"))?;
    Ok(format!(
        "https://api.github.com/repos/{}/releases?per_page={PER_PAGE}",
        path.trim_end_matches('/')
    ))
}

/// The release list, page by page (`get(n)` is the body of page `n`, from 1): pages are read until one holds a
/// release whose git is in `known`, a page is short (the end of the list), or `MAX_PAGES` were read. A failure on
/// any page is the error, so the cached list is shown instead (a list cut short before a known release would label
/// every release "not known" and replace the cached list). A tag already read (the list moved between pages) is
/// not added twice.
pub fn list_paged(
    get: &dyn Fn(u32) -> Result<Vec<u8>, String>,
    known: &[String],
) -> Result<Vec<Release>, String> {
    let mut out: Vec<Release> = Vec::new();
    for page in 1..=MAX_PAGES {
        let got = get(page).and_then(|b| parse_page(&b));
        let (rs, raw) = match got {
            Ok(x) => x,
            Err(e) if page == 1 => return Err(e),
            Err(e) => return Err(format!("page {page} of the release list: {e}")),
        };
        let found = rs
            .iter()
            .any(|r| r.git.as_ref().is_some_and(|g| known.contains(g)));
        for r in rs {
            if !out.iter().any(|o| o.tag == r.tag) {
                out.push(r);
            }
        }
        if found || raw < PER_PAGE {
            break;
        }
    }
    Ok(out)
}

impl ReleaseSource for GitHub {
    fn list(&self) -> Result<Vec<Release>, String> {
        let known = crate::compat::known_gits(dm32_proto::version::RadioFamily::Fork);
        list_paged(
            &|n| http_get(&page_url(n)?, Some("application/vnd.github+json")),
            &known,
        )
    }
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        http_get(url, None)
    }
}

/// `git` of a tag such as `v2026.11.29-144fc773`.
pub fn git_of_tag(tag: &str) -> Option<String> {
    let s = tag.rsplit('-').next()?;
    (tag.contains('-') && s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| s.to_string())
}

/// A name from the network that becomes a path component under the cache: a plain file name only.
fn safe_name(n: &str) -> Result<(), String> {
    if n.is_empty() || n == "." || n == ".." {
        return Err(format!("{n:?} is not a usable file name"));
    }
    if n.contains(['/', '\\', ':', '\0']) || Path::new(n).is_absolute() {
        return Err(format!(
            "{n:?} is not a plain file name (it has a path separator or a colon)"
        ));
    }
    Ok(())
}

fn parse_asset(v: &serde_json::Value) -> Asset {
    let name = v.get("name").and_then(|x| x.as_str());
    let url = v.get("browser_download_url").and_then(|x| x.as_str());
    let unusable = match (name, url) {
        (None, _) => Some("the asset has no name".to_string()),
        (_, None) => Some("the asset has no download URL".to_string()),
        (Some(n), Some(_)) => safe_name(n).err(),
    };
    Asset {
        name: name.unwrap_or_default().to_string(),
        url: url.unwrap_or_default().to_string(),
        size: v.get("size").and_then(|x| x.as_u64()).unwrap_or(0),
        unusable,
    }
}

fn parse_release(v: &serde_json::Value) -> Release {
    let tag = v.get("tag_name").and_then(|x| x.as_str());
    let unusable = match tag {
        _ if !v.is_object() => Some("not a release object".to_string()),
        None => Some("the release has no tag_name".to_string()),
        Some(t) => safe_name(t).err(),
    };
    Release {
        git: tag.and_then(git_of_tag),
        published: v
            .get("published_at")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string(),
        assets: v
            .get("assets")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().map(parse_asset).collect())
            .unwrap_or_default(),
        tag: tag.unwrap_or("(no tag)").to_string(),
        unusable,
    }
}

/// The GitHub `releases` response. Anything that is not a JSON array (an HTML error page, a `{"message": ...}`
/// object) is an error; inside the array, one malformed release or asset is marked `unusable` with its reason and
/// the rest of the list stands. Drafts and pre-releases are left out (spec §1: neither is installed).
pub fn parse_releases(body: &[u8]) -> Result<Vec<Release>, String> {
    parse_page(body).map(|(rs, _)| rs)
}

/// [`parse_releases`], plus how many entries the page held before drafts and pre-releases were left out.
fn parse_page(body: &[u8]) -> Result<(Vec<Release>, usize), String> {
    let v: serde_json::Value = serde_json::from_slice(body)
        .map_err(|e| format!("the release list is not valid JSON ({e})"))?;
    let arr = v
        .as_array()
        .ok_or_else(|| "the release list is not a JSON array".to_string())?;
    let rs = arr
        .iter()
        .filter(|r| {
            ["draft", "prerelease"]
                .iter()
                .all(|k| r.get(k).and_then(|d| d.as_bool()) != Some(true))
        })
        .map(parse_release)
        .collect();
    Ok((rs, arr.len()))
}

/// One firmware of a release: `<stem>.bin` and its `<stem>.json` manifest, with the release's `SHA256SUMS`.
/// (Not `dm32_proto::identify::Firmware`, which is what a radio reports.)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseFirmware {
    pub release: String,
    pub stem: String,
    pub bin: Option<Asset>,
    pub manifest: Option<Asset>,
    pub sums: Option<Asset>,
    /// Why this firmware is never downloaded (set by [`firmwares`]; `Cache::get` refuses it).
    pub unusable: Option<String>,
}

/// Pair each `<stem>.bin` with `<stem>.json`, in the order the stems first appear.
pub fn firmwares(r: &Release) -> Vec<ReleaseFirmware> {
    let sums = r.assets.iter().find(|a| a.name == "SHA256SUMS").cloned();
    let mut out: Vec<ReleaseFirmware> = Vec::new();
    for a in &r.assets {
        let (stem, is_bin) = if let Some(s) = a.name.strip_suffix(".bin") {
            (s, true)
        } else if let Some(s) = a.name.strip_suffix(".json") {
            (s, false)
        } else {
            continue;
        };
        let at = match out.iter().position(|f| f.stem == stem) {
            Some(i) => i,
            None => {
                out.push(ReleaseFirmware {
                    release: r.tag.clone(),
                    stem: stem.to_string(),
                    bin: None,
                    manifest: None,
                    sums: sums.clone(),
                    unusable: None,
                });
                out.len() - 1
            }
        };
        if is_bin {
            out[at].bin = Some(a.clone());
        } else {
            out[at].manifest = Some(a.clone());
        }
    }
    for f in &mut out {
        f.unusable = unusable_reason(r, f);
    }
    out
}

fn unusable_reason(r: &Release, f: &ReleaseFirmware) -> Option<String> {
    if let Some(u) = &r.unusable {
        return Some(u.clone());
    }
    let parts = [(".bin", &f.bin), ("manifest", &f.manifest)];
    for (what, a) in parts {
        match a {
            None => return Some(format!("no {what}")),
            Some(a) => {
                if let Some(u) = &a.unusable {
                    return Some(u.clone());
                }
            }
        }
    }
    match &f.sums {
        None => Some("the release has no SHA256SUMS".to_string()),
        Some(a) => a.unusable.clone(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    /// Its git is the one the radio reports.
    OnRadio,
    /// Its git is in the fork list, `compat::known_gits(RadioFamily::Fork)`.
    Known,
    /// Not known, and published after the newest known release.
    Newer,
    /// Not known, and published before the newest known release.
    Older,
    /// Not known, and no known release is in the list (or the dates tie): nothing to compare with.
    NotInList,
}

/// How a release stands against the radio and this rf-tui. `OnRadio` and `Known` can both apply; for a release
/// that is not known (a release with no date is `NotInList`), exactly one of `Newer` / `Older` / `NotInList` follows, by `published` against the newest
/// known release found in `list`.
pub fn label(
    r: &Release,
    radio_git: Option<&str>,
    known: &[String],
    list: &[Release],
) -> Vec<Known> {
    let is_known = |x: &Release| x.git.as_ref().is_some_and(|g| known.contains(g));
    let mut v = Vec::new();
    if radio_git.is_some() && r.git.as_deref() == radio_git {
        v.push(Known::OnRadio);
    }
    if is_known(r) {
        v.push(Known::Known);
    } else {
        let newest_known = list
            .iter()
            .filter(|x| is_known(x))
            .map(|x| x.published.as_str())
            .max();
        v.push(match newest_known {
            _ if r.published.is_empty() => Known::NotInList,
            Some(k) if r.published.as_str() > k => Known::Newer,
            Some(k) if r.published.as_str() < k => Known::Older,
            _ => Known::NotInList,
        });
    }
    v
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListResult {
    pub releases: Vec<Release>,
    /// `Some("offline: cached list from <time>")` when the list is the cached one.
    pub offline: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct ListFile {
    /// Seconds since the Unix epoch.
    fetched: u64,
    releases: Vec<Release>,
}

/// `YYYY-MM-DD HH:MM UTC` of a Unix time.
fn fmt_time(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60
    )
}

fn hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// The hash on the `SHA256SUMS` line for `name` (`<hash>  <name>`, or `<hash> *<name>`).
fn sums_line(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (h, n) = l.split_once(char::is_whitespace)?;
        (n.trim_start().trim_start_matches('*') == name).then(|| h.to_ascii_lowercase())
    })
}

/// `flash check` with the manifest: the stage 7a code path (`flash_cmd::run_check`), its refusals as one string.
fn flash_check(image: &Path, manifest: &Path) -> Result<(), String> {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_check(
        &CheckArgs {
            image: image.to_path_buf(),
            manifest: Some(manifest.to_path_buf()),
        },
        &mut out,
        &mut err,
    );
    if code == 0 {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&err);
    Err(format!(
        "flash check refused it: {}",
        why.trim().replace('\n', "; ")
    ))
}

fn manifest_sha(manifest: &[u8]) -> Result<String, String> {
    let m: Manifest = serde_json::from_slice(manifest)
        .map_err(|e| format!("the manifest is not a release manifest ({e})"))?;
    m.image
        .sha256
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| "the manifest has no image.sha256".to_string())
}

/// The release list and the downloaded firmwares, under `<data_dir>/firmware`.
pub struct Cache {
    dir: PathBuf,
}

/// Newest `published` first. GitHub does not list strictly by date. The sort is stable, so a tie keeps the source
/// order; an empty `published` sorts last.
fn sort_newest_first(releases: &mut [Release]) {
    releases.sort_by(
        |a, b| match (a.published.is_empty(), b.published.is_empty()) {
            (true, true) => std::cmp::Ordering::Equal,
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            (false, false) => b.published.cmp(&a.published),
        },
    );
}

impl Cache {
    /// `dir` is `<data_dir>/firmware` (tests pass a temp dir).
    pub fn new(dir: PathBuf) -> Self {
        Cache { dir }
    }

    fn list_path(&self) -> PathBuf {
        self.dir.join("list.json")
    }

    fn read_list(&self) -> Option<ListFile> {
        serde_json::from_slice(&fs::read(self.list_path()).ok()?).ok()
    }

    /// Fetch the list ([`ReleaseSource::list`]) and keep it as the last good one. A failed fetch (offline, 403, 5xx, malformed)
    /// gives the cached list with `offline` set, or `no releases cached yet: <why>` when there is none.
    pub fn list(&self, src: &dyn ReleaseSource) -> Result<ListResult, String> {
        match src.list() {
            Ok(mut releases) => {
                sort_newest_first(&mut releases);
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                // a cache that cannot be written costs the next offline start, not this refresh
                if fs::create_dir_all(&self.dir).is_ok() {
                    let f = ListFile {
                        fetched: now,
                        releases: releases.clone(),
                    };
                    if let Ok(b) = serde_json::to_vec(&f) {
                        let p = self.dir.join("list.json.partial");
                        if fs::write(&p, b).is_ok() && fs::rename(&p, self.list_path()).is_err() {
                            let _ = fs::remove_file(&p);
                        }
                    }
                }
                Ok(ListResult {
                    releases,
                    offline: None,
                })
            }
            Err(why) => match self.read_list() {
                Some(f) => {
                    // a list cached before the sort existed
                    let mut releases = f.releases;
                    sort_newest_first(&mut releases);
                    Ok(ListResult {
                        offline: Some(format!("offline: cached list from {}", fmt_time(f.fetched))),
                        releases,
                    })
                }
                None => Err(format!("no releases cached yet: {why}")),
            },
        }
    }

    /// Write `bytes` to `path` through `path.partial`.
    fn put(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        let t = PathBuf::from(format!("{}.partial", path.display()));
        if let Some(d) = path.parent() {
            fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let r = fs::write(&t, bytes)
            .and_then(|()| fs::rename(&t, path))
            .map_err(|e| format!("{}: {e}", path.display()));
        if r.is_err() {
            let _ = fs::remove_file(&t);
        }
        r
    }

    /// An asset's bytes from `<tag>/<name>` when cached and `ok(bytes)`, else fetched and cached.
    fn cached(
        &self,
        src: &dyn ReleaseSource,
        fw: &ReleaseFirmware,
        a: &Asset,
        what: &str,
        ok: &dyn Fn(&[u8]) -> bool,
    ) -> Result<Vec<u8>, String> {
        if let Some(u) = &fw.unusable {
            return Err(format!("{} is unusable: {u}", fw.stem));
        }
        safe_name(&fw.release)?;
        safe_name(&a.name)?;
        let p = self.dir.join(&fw.release).join(&a.name);
        if let Ok(b) = fs::read(&p)
            && ok(&b)
        {
            return Ok(b);
        }
        let b = src.fetch(&a.url)?;
        if !ok(&b) {
            return Err(format!("{}: not a {what}", a.name));
        }
        self.put(&p, &b)?;
        Ok(b)
    }

    fn manifest_bytes(
        &self,
        src: &dyn ReleaseSource,
        fw: &ReleaseFirmware,
    ) -> Result<Vec<u8>, String> {
        let a = fw
            .manifest
            .as_ref()
            .ok_or_else(|| format!("{} has no manifest", fw.stem))?;
        let ok = |b: &[u8]| serde_json::from_slice::<Manifest>(b).is_ok();
        self.cached(src, fw, a, "release manifest", &ok)
    }

    /// The manifest of a firmware (for its variant): read from `<tag>/<name>` when cached, else fetched once and
    /// kept there, so [`preferred`] is free after the first time and works offline. [`Cache::get`] reuses it.
    pub fn manifest(
        &self,
        src: &dyn ReleaseSource,
        fw: &ReleaseFirmware,
    ) -> Result<Manifest, String> {
        let b = self.manifest_bytes(src, fw)?;
        serde_json::from_slice(&b).map_err(|e| format!("not a release manifest ({e})"))
    }

    /// Whether `fw` can be downloaded at all, known up front from the (cached) `SHA256SUMS`: `Err(why)` for a
    /// firmware the list marks unusable and for a `.bin` with no `SHA256SUMS` line (`no SHA256SUMS line for
    /// <name>`). Costs at most one small request per release.
    pub fn usable(&self, src: &dyn ReleaseSource, fw: &ReleaseFirmware) -> Result<(), String> {
        self.sums_hash(src, fw).map(|_| ())
    }

    /// The hash on the `.bin`'s `SHA256SUMS` line. The sums are kept in `<tag>/SHA256SUMS`; a kept copy with no
    /// line for this file is fetched again once (it may predate the file).
    fn sums_hash(&self, src: &dyn ReleaseSource, fw: &ReleaseFirmware) -> Result<String, String> {
        if let Some(u) = &fw.unusable {
            return Err(format!("{} is unusable: {u}", fw.stem));
        }
        let bin = fw
            .bin
            .as_ref()
            .ok_or_else(|| format!("{} has no .bin in release {}", fw.stem, fw.release))?;
        let a = fw.sums.as_ref().ok_or_else(|| {
            format!(
                "release {} has no SHA256SUMS: refusing to use {}",
                fw.release, bin.name
            )
        })?;
        safe_name(&fw.release)?;
        safe_name(&a.name)?;
        let p = self.dir.join(&fw.release).join(&a.name);
        if let Ok(b) = fs::read(&p)
            && let Some(h) = sums_line(&String::from_utf8_lossy(&b), &bin.name)
        {
            return Ok(h);
        }
        let b = src.fetch(&a.url)?;
        // kept even when it has no line for this file: the next firmware of the release may
        self.put(&p, &b)?;
        sums_line(&String::from_utf8_lossy(&b), &bin.name)
            .ok_or_else(|| format!("no SHA256SUMS line for {}", bin.name))
    }

    /// The `.bin` and manifest paths of a firmware, downloaded when not cached, and checked: its SHA-256 equals its
    /// `SHA256SUMS` line and its manifest's `image.sha256`, and `flash check` accepts it with the manifest. Order:
    /// manifest (cached), sums (cached), the sums line (refused before the `.bin` is fetched), then the `.bin`
    /// as `<name>.partial`, renamed only after every check; any failure deletes the partial and says which check
    /// failed. A cached pair is checked again and, if damaged, replaced. Names that are not plain file names
    /// are refused here too, whatever the list says.
    pub fn get(
        &self,
        src: &dyn ReleaseSource,
        fw: &ReleaseFirmware,
    ) -> Result<(PathBuf, PathBuf), String> {
        if let Some(u) = &fw.unusable {
            return Err(format!("{} is unusable: {u}", fw.stem));
        }
        let missing = |what: &str| format!("{} has no {what} in release {}", fw.stem, fw.release);
        let bin_a = fw.bin.as_ref().ok_or_else(|| missing(".bin"))?;
        let man_a = fw.manifest.as_ref().ok_or_else(|| missing("manifest"))?;
        for n in [&fw.release, &bin_a.name, &man_a.name] {
            safe_name(n)?;
        }
        let dir = self.dir.join(&fw.release);
        let (bin_p, man_p) = (dir.join(&bin_a.name), dir.join(&man_a.name));
        let bin_t = dir.join(format!("{}.partial", bin_a.name));

        if bin_p.is_file() && man_p.is_file() {
            let ok = fs::read(&bin_p)
                .ok()
                .zip(fs::read(&man_p).ok())
                .is_some_and(|(b, m)| manifest_sha(&m).is_ok_and(|s| s == hex(&b)))
                && flash_check(&bin_p, &man_p).is_ok();
            if ok {
                return Ok((bin_p, man_p));
            }
            // only the bin: a manifest that is the wrong one is dropped below, once the sums say so
            let _ = fs::remove_file(&bin_p);
        }

        let manifest = self.manifest_bytes(src, fw)?;
        let line = self.sums_hash(src, fw)?;
        let r = (|| {
            let bin = src.fetch(&bin_a.url)?;
            let got = hex(&bin);
            if line != got {
                return Err(format!(
                    "SHA-256 of {} is {got}, SHA256SUMS says {line}: not using it",
                    bin_a.name
                ));
            }
            let want = manifest_sha(&manifest)?;
            if want != got {
                return Err(format!(
                    "SHA-256 of {} is {got}, its manifest says {want}: not using it",
                    bin_a.name
                ));
            }
            fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            fs::write(&bin_t, &bin).map_err(|e| format!("{}: {e}", bin_t.display()))?;
            flash_check(&bin_t, &man_p)?;
            fs::rename(&bin_t, &bin_p).map_err(|e| format!("{}: {e}", bin_p.display()))
        })();
        if let Err(e) = r {
            let _ = fs::remove_file(&bin_t);
            // a manifest that disagrees with the bin (or that flash check refused) is not kept
            if e.contains("manifest") || e.contains("flash check") {
                let _ = fs::remove_file(&man_p);
            }
            return Err(e);
        }
        Ok((bin_p, man_p))
    }
}

/// The firmware to offer first for a variant preset (`None`: `full`). The variant is learned from each manifest
/// (`variant_of`, e.g. `|f| cache.manifest(src, f).ok()?.variant`, which reads the cached manifest or fetches it
/// once); asked in order and stopping at the first match, so the common case costs one
/// request. A manifest that can't be read (`None`) is skipped.
pub fn preferred<'a>(
    fws: &'a [ReleaseFirmware],
    preset: Option<&str>,
    variant_of: &mut dyn FnMut(&ReleaseFirmware) -> Option<String>,
) -> Option<&'a ReleaseFirmware> {
    let want = preset.unwrap_or("full");
    fws.iter()
        .find(|f| variant_of(f).is_some_and(|v| v == want))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    const API: &str = include_str!("../tests/fixtures/releases/api.json");
    const TAG: &str = "v2026.11.29-144fc773";
    const STEM: &str = "rfoundry-dm32-2026.11.29-144fc773";

    fn hex(b: &[u8]) -> String {
        Sha256::digest(b)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect()
    }

    /// A tiny image that `flash check` accepts: nonzero varied head, a DM-32 board name.
    fn image() -> Vec<u8> {
        let mut v: Vec<u8> = (1..=64u8).collect();
        v.extend_from_slice(b"DM-32UV\0");
        v.extend_from_slice(b"git=144fc773\0");
        v
    }

    fn manifest_for(img: &[u8], variant: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "format": "rfoundry-release/1", "board": "dm32", "git": "144fc773",
            "image": {"file": format!("{STEM}.bin"), "size": img.len(), "sha256": hex(img)},
            "ranges": [{"addr": "0x0300C000", "size": img.len()}],
            "codec": {"included": false, "profile": "dm32-049"},
            "variant": variant,
        }))
        .unwrap()
    }

    struct Fake {
        list: Result<Vec<Release>, String>,
        files: RefCell<HashMap<String, Vec<u8>>>,
        fetches: Cell<usize>,
        log: RefCell<Vec<String>>,
    }

    impl ReleaseSource for Fake {
        fn list(&self) -> Result<Vec<Release>, String> {
            self.list.clone()
        }
        fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
            self.fetches.set(self.fetches.get() + 1);
            self.log.borrow_mut().push(url.to_string());
            self.files
                .borrow()
                .get(url)
                .cloned()
                .ok_or_else(|| format!("404 {url}"))
        }
    }

    fn url(name: &str) -> String {
        format!("https://example.invalid/{TAG}/{name}")
    }

    /// A one-release source serving `img` with the given manifest and sums bodies.
    fn serve(img: &[u8], manifest: Vec<u8>, sums: String) -> (Fake, ReleaseFirmware) {
        let names = [
            format!("{STEM}.bin"),
            format!("{STEM}.json"),
            "SHA256SUMS".to_string(),
        ];
        let asset = |n: &String| Asset {
            name: n.clone(),
            url: url(n),
            size: 1,
            unusable: None,
        };
        let rel = Release {
            tag: TAG.into(),
            published: "2026-11-29T21:00:00Z".into(),
            git: Some("144fc773".into()),
            assets: names.iter().map(asset).collect(),
            unusable: None,
        };
        let mut files = HashMap::new();
        files.insert(url(&names[0]), img.to_vec());
        files.insert(url(&names[1]), manifest);
        files.insert(url(&names[2]), sums.into_bytes());
        let fw = firmwares(&rel).remove(0);
        (
            Fake {
                list: Ok(vec![rel]),
                files: RefCell::new(files),
                fetches: Cell::new(0),
                log: RefCell::new(Vec::new()),
            },
            fw,
        )
    }

    fn good() -> (Fake, ReleaseFirmware, Vec<u8>) {
        let img = image();
        let sums = format!("{}  {STEM}.bin\n", hex(&img));
        let (f, fw) = serve(&img, manifest_for(&img, "full"), sums);
        (f, fw, img)
    }

    fn rel(tag: &str, published: &str) -> Release {
        Release {
            tag: tag.into(),
            published: published.into(),
            git: git_of_tag(tag),
            assets: vec![],
            unusable: None,
        }
    }

    #[test]
    fn lists_and_pairs_assets() {
        let rs = parse_releases(API.as_bytes()).unwrap();
        assert_eq!(rs.len(), 2);
        assert_eq!(rs[0].tag, TAG);
        assert_eq!(rs[0].git.as_deref(), Some("144fc773"));
        assert_eq!(rs[1].git.as_deref(), Some("a62baffb"));
        assert_eq!(rs[0].published, "2026-11-29T21:00:00Z");
        let fws = firmwares(&rs[0]);
        assert_eq!(fws.len(), 2);
        assert_eq!(fws[0].stem, STEM);
        assert_eq!(fws[0].release, TAG);
        assert_eq!(fws[0].bin.as_ref().unwrap().name, format!("{STEM}.bin"));
        assert_eq!(
            fws[0].manifest.as_ref().unwrap().name,
            format!("{STEM}.json")
        );
        assert_eq!(fws[0].sums.as_ref().unwrap().name, "SHA256SUMS");
        assert!(fws[0].bin.as_ref().unwrap().url.starts_with("https://"));
        // a stem with only one half pairs with None
        let mut r = rs[0].clone();
        r.assets.retain(|a| a.name != format!("{STEM}.json"));
        assert!(firmwares(&r)[0].manifest.is_none());
        // a tag that does not end in 8 hex chars has no git
        let odd =
            parse_releases(br#"[{"tag_name":"v9-zzz","published_at":"x","assets":[]}]"#).unwrap();
        assert_eq!(odd[0].git, None);
    }

    #[test]
    fn drafts_and_prereleases_are_left_out() {
        let rs = parse_releases(
            br#"[{"tag_name":"v4-dddddddd","published_at":"x","prerelease":true,"assets":[]},
                 {"tag_name":"v3-cccccccc","published_at":"x","draft":true,"assets":[]},
                 {"tag_name":"v2-bbbbbbbb","published_at":"x","prerelease":false,"draft":false,"assets":[]},
                 {"tag_name":"v1-aaaaaaaa","published_at":"x","assets":[]}]"#,
        )
        .unwrap();
        let tags: Vec<&str> = rs.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(tags, ["v2-bbbbbbbb", "v1-aaaaaaaa"]);
    }

    #[test]
    fn labels_on_radio_known_newer() {
        let list = vec![
            rel("v3-cccccccc", "2026-12-03T00:00:00Z"),
            rel("v2-144fc773", "2026-11-29T21:00:00Z"),
            rel("v1-a62baffb", "2026-11-29T10:00:00Z"),
        ];
        let known = vec!["144fc773".to_string()];
        let l = |i: usize, radio: Option<&str>| label(&list[i], radio, &known, &list);
        assert_eq!(l(0, Some("144fc773")), vec![Known::Newer]);
        assert_eq!(l(1, Some("144fc773")), vec![Known::OnRadio, Known::Known]);
        assert_eq!(l(1, None), vec![Known::Known]);
        assert_eq!(l(2, Some("144fc773")), vec![Known::Older]);
        assert_eq!(l(0, Some("a62baffb")), vec![Known::Newer]);
        assert_eq!(l(2, Some("a62baffb")), vec![Known::OnRadio, Known::Older]);
        // no known release in the list: nothing to compare against
        let none: Vec<String> = vec![];
        assert_eq!(label(&list[0], None, &none, &list), vec![Known::NotInList]);
    }

    #[test]
    fn list_is_newest_published_first() {
        let order = |rs: &[Release]| rs.iter().map(|r| r.tag.clone()).collect::<Vec<_>>();
        let (mut f, _, _) = good();
        f.list = Ok(vec![
            rel("v2026.11.01-00000001", ""),
            rel("v2026.11.29-c70c7700", "2026-11-29T01:13:45Z"),
            rel("v2026.11.29-a62baffb", "2026-11-29T23:21:03Z"),
            rel("v2026.11.20-00000002", "2026-11-20T00:00:00Z"),
            rel("v2026.11.20-00000003", "2026-11-20T00:00:00Z"),
        ]);
        let want = [
            "v2026.11.29-a62baffb",
            "v2026.11.29-c70c7700",
            "v2026.11.20-00000002",
            "v2026.11.20-00000003", // a tie keeps the source order
            "v2026.11.01-00000001", // no date: last
        ];
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        assert_eq!(order(&c.list(&f).unwrap().releases), want);
        // the cached list comes back in the same order
        f.list = Err("offline".into());
        let again = c.list(&f).unwrap();
        assert!(again.offline.is_some());
        assert_eq!(order(&again.releases), want);
    }

    #[test]
    fn api_403_falls_back_to_cache() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let (mut f, _, _) = good();
        let first = c.list(&f).unwrap();
        assert_eq!(first.offline, None);
        f.list = Err("HTTP 403: rate limit exceeded".into());
        let again = c.list(&f).unwrap();
        assert_eq!(again.releases, first.releases);
        let msg = again.offline.unwrap();
        assert!(msg.starts_with("offline: cached list from "), "{msg}");
    }

    struct Raw(Vec<u8>);
    impl ReleaseSource for Raw {
        fn list(&self) -> Result<Vec<Release>, String> {
            parse_releases(&self.0)
        }
        fn fetch(&self, _: &str) -> Result<Vec<u8>, String> {
            Err("no".into())
        }
    }

    #[test]
    fn malformed_json_falls_back() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let ok = c.list(&Raw(API.as_bytes().to_vec())).unwrap();
        for bad in [
            &b"<html>rate limited</html>"[..],
            b"",
            b"{\"message\":\"x\"}",
        ] {
            let r = c.list(&Raw(bad.to_vec())).unwrap();
            assert_eq!(r.releases, ok.releases);
            assert!(r.offline.is_some());
        }
    }

    #[test]
    fn no_cache_and_offline_says_so() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().join("firmware"));
        let (mut f, _, _) = good();
        f.list = Err("HTTP 403".into());
        let e = c.list(&f).unwrap_err();
        assert_eq!(e, "no releases cached yet: HTTP 403");
        // a corrupt cache file is the same as none
        std::fs::create_dir_all(d.path().join("firmware")).unwrap();
        std::fs::write(d.path().join("firmware/list.json"), b"garbage").unwrap();
        assert!(
            c.list(&f)
                .unwrap_err()
                .starts_with("no releases cached yet")
        );
    }

    #[test]
    fn get_downloads_checks_and_caches() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let (f, fw, img) = good();
        let (bin, json) = c.get(&f, &fw).unwrap();
        assert_eq!(std::fs::read(&bin).unwrap(), img);
        assert!(json.is_file());
        assert!(bin.starts_with(d.path().join(TAG)));
        let leftovers: Vec<_> = std::fs::read_dir(d.path().join(TAG))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".partial"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn sha_mismatch_with_sums_refused() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let img = image();
        let sums = format!("{}  {STEM}.bin\n", hex(b"something else"));
        let (f, fw) = serve(&img, manifest_for(&img, "full"), sums);
        let e = c.get(&f, &fw).unwrap_err();
        assert!(e.contains("SHA256SUMS"), "{e}");
        assert!(!d.path().join(TAG).join(format!("{STEM}.bin")).exists());
        assert!(
            !d.path()
                .join(TAG)
                .join(format!("{STEM}.bin.partial"))
                .exists()
        );
        // a missing line is a refusal too
        let (f, fw) = serve(&img, manifest_for(&img, "full"), "00  other.bin\n".into());
        assert!(c.get(&f, &fw).unwrap_err().contains("SHA256SUMS"));
    }

    #[test]
    fn sha_mismatch_with_manifest_refused() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let img = image();
        let mut other = img.clone();
        other[0] ^= 0xff;
        // the sums line matches the bin; the manifest describes a different image
        let sums = format!("{}  {STEM}.bin\n", hex(&img));
        let (f, fw) = serve(&img, manifest_for(&other, "full"), sums);
        let e = c.get(&f, &fw).unwrap_err();
        assert!(e.contains("manifest"), "{e}");
        assert!(!d.path().join(TAG).join(format!("{STEM}.bin")).exists());
        assert!(!d.path().join(TAG).join(format!("{STEM}.json")).exists());
    }

    #[test]
    fn flash_check_refusal_is_reported_and_cleans_up() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        // sums and manifest agree with the bytes, but the bytes are not a DM-32 image
        let img: Vec<u8> = (1..=100u8).collect();
        let sums = format!("{}  {STEM}.bin\n", hex(&img));
        let (f, fw) = serve(&img, manifest_for(&img, "full"), sums);
        let e = c.get(&f, &fw).unwrap_err();
        assert!(e.contains("flash check"), "{e}");
        assert!(!d.path().join(TAG).join(format!("{STEM}.bin")).exists());
    }

    #[test]
    fn partial_is_never_used() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let (f, fw, img) = good();
        let t = d.path().join(TAG);
        std::fs::create_dir_all(&t).unwrap();
        std::fs::write(t.join(format!("{STEM}.bin.partial")), b"half a download").unwrap();
        std::fs::write(t.join(format!("{STEM}.json.partial")), b"{").unwrap();
        let (bin, _) = c.get(&f, &fw).unwrap();
        assert_eq!(std::fs::read(&bin).unwrap(), img);
        assert!(!t.join(format!("{STEM}.bin.partial")).exists());
        // a failed fetch leaves no final file and a retry replaces the partial
        let (f2, fw2, _) = good();
        let d2 = tempfile::tempdir().unwrap();
        let c2 = Cache::new(d2.path().to_path_buf());
        f2.files.borrow_mut().remove(&url(&format!("{STEM}.bin")));
        assert!(c2.get(&f2, &fw2).is_err());
        assert!(!d2.path().join(TAG).join(format!("{STEM}.bin")).exists());
    }

    #[test]
    fn cached_firmware_not_refetched() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let (f, fw, _) = good();
        c.get(&f, &fw).unwrap();
        let n = f.fetches.get();
        assert_eq!(n, 3);
        c.get(&f, &fw).unwrap();
        assert_eq!(f.fetches.get(), n);
        // a cached file that was damaged is refused, deleted and fetched again
        let bin = d.path().join(TAG).join(format!("{STEM}.bin"));
        std::fs::write(&bin, b"damaged").unwrap();
        let (bin2, _) = c.get(&f, &fw).unwrap();
        // the manifest and sums are cached: only the bin is fetched again
        assert_eq!(f.fetches.get(), n + 1);
        assert_eq!(std::fs::read(bin2).unwrap(), image());
    }

    #[test]
    fn preferred_matches_preset() {
        let rs = parse_releases(API.as_bytes()).unwrap();
        let fws = firmwares(&rs[0]);
        let variant = |fw: &ReleaseFirmware| {
            Some(
                if fw.stem.contains("dmr-fm") {
                    "dmr-fm"
                } else {
                    "full"
                }
                .to_string(),
            )
        };
        let mut asked = 0;
        let mut v = |fw: &ReleaseFirmware| {
            asked += 1;
            variant(fw)
        };
        assert_eq!(
            preferred(&fws, Some("dmr-fm"), &mut v).unwrap().stem,
            fws[1].stem
        );
        assert_eq!(preferred(&fws, None, &mut v).unwrap().stem, fws[0].stem);
        assert!(preferred(&fws, Some("cw"), &mut v).is_none());
        assert!(asked > 0);
        // a manifest that cannot be read is skipped, not fatal
        let mut none = |_: &ReleaseFirmware| None;
        assert!(preferred(&fws, None, &mut none).is_none());
    }

    #[test]
    fn time_and_sums_helpers() {
        assert_eq!(fmt_time(0), "1970-01-01 00:00 UTC");
        assert_eq!(fmt_time(1_795_985_618), "2026-11-29 20:53 UTC");
        let sums = "AB12  one.bin\ncd34 *two.bin\n";
        assert_eq!(sums_line(sums, "one.bin").as_deref(), Some("ab12"));
        assert_eq!(sums_line(sums, "two.bin").as_deref(), Some("cd34"));
        assert_eq!(sums_line(sums, "three.bin"), None);
    }

    #[test]
    fn manifest_cached_and_preferred_works_offline() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let (f, fw, _) = good();
        let m = c.manifest(&f, &fw).unwrap();
        assert_eq!(m.variant.as_deref(), Some("full"));
        assert!(d.path().join(TAG).join(format!("{STEM}.json")).is_file());
        assert_eq!(f.fetches.get(), 1);
        // offline: every fetch fails, the variant still comes from disk
        f.files.borrow_mut().clear();
        assert_eq!(
            c.manifest(&f, &fw).unwrap().variant.as_deref(),
            Some("full")
        );
        let fws = [fw.clone()];
        let mut v = |x: &ReleaseFirmware| c.manifest(&f, x).ok()?.variant;
        assert_eq!(preferred(&fws, None, &mut v).unwrap().stem, STEM);
        // get reuses the cached manifest: online again, it fetches only the sums and the bin
        let (f2, fw2, _) = good();
        c.get(&f2, &fw2).unwrap();
        assert!(!f2.log.borrow().iter().any(|u| u.ends_with(".json")));
        // a cached manifest that is not a manifest is fetched again
        std::fs::write(d.path().join(TAG).join(format!("{STEM}.json")), b"junk").unwrap();
        let (f3, fw3, _) = good();
        assert!(c.manifest(&f3, &fw3).is_ok());
        assert_eq!(f3.fetches.get(), 1);
    }

    #[test]
    fn malformed_release_is_unusable_not_fatal() {
        let body = serde_json::json!([
            {"tag_name": "v1-aaaaaaaa", "published_at": "2026-11-01T00:00:00Z", "assets": [
                {"name": "a.bin", "browser_download_url": "https://x/a.bin", "size": 1},
                {"name": "b.bin", "size": 1},
                {"browser_download_url": "https://x/c"}]},
            {"published_at": "2026-11-02T00:00:00Z", "assets": []},
            42,
            {"tag_name": "v3-bbbbbbbb", "assets": [
                {"name": "s.bin", "browser_download_url": "https://x/s.bin"},
                {"name": "s.json", "browser_download_url": "https://x/s.json"},
                {"name": "SHA256SUMS", "browser_download_url": "https://x/S"}]}
        ]);
        let rs = parse_releases(body.to_string().as_bytes()).unwrap();
        assert_eq!(rs.len(), 4);
        assert_eq!(rs[0].unusable, None);
        assert_eq!(rs[0].assets[0].unusable, None);
        assert!(
            rs[0].assets[1]
                .unusable
                .as_ref()
                .unwrap()
                .contains("no download URL")
        );
        assert!(
            rs[0].assets[2]
                .unusable
                .as_ref()
                .unwrap()
                .contains("no name")
        );
        assert!(rs[1].unusable.as_ref().unwrap().contains("no tag_name"));
        assert!(rs[2].unusable.is_some());
        // the good release with a bad asset: that firmware is unusable with its reason, the list is not offline
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let r = c.list(&Raw(body.to_string().into_bytes())).unwrap();
        assert_eq!(r.offline, None);
        assert_eq!(r.releases.len(), 4);
        // no published date: not "older"
        let list = vec![
            rel("v2-144fc773", "2026-11-29T21:00:00Z"),
            rel("v3-bbbbbbbb", ""),
        ];
        let known = vec!["144fc773".to_string()];
        assert_eq!(label(&list[1], None, &known, &list), vec![Known::NotInList]);
        // firmwares of the undated release: usable (a date is not a path), the no-tag one: not
        let fws = firmwares(&rs[3]);
        assert_eq!(fws[0].unusable, None);
        assert!(firmwares(&rs[1]).is_empty());
        let mut bad = rs[0].clone();
        bad.assets = vec![
            Asset {
                name: "x.bin".into(),
                url: "https://x/x.bin".into(),
                size: 1,
                unusable: Some("why".into()),
            },
            Asset {
                name: "x.json".into(),
                url: "https://x/x.json".into(),
                size: 1,
                unusable: None,
            },
        ];
        assert_eq!(firmwares(&bad)[0].unusable.as_deref(), Some("why"));
    }

    #[test]
    fn path_escaping_names_refused() {
        for n in [
            "",
            ".",
            "..",
            "../x",
            "a/b",
            "a\\b",
            "/etc/passwd",
            "C:x",
            "x\0y",
        ] {
            assert!(safe_name(n).is_err(), "{n:?}");
        }
        assert!(safe_name("v2026.11.29-144fc773").is_ok());
        assert!(safe_name("rfoundry-dm32-2026.11.29-144fc773.bin").is_ok());
        // through the parser
        let body = serde_json::json!([
            {"tag_name": "../evil", "published_at": "x", "assets": []},
            {"tag_name": "v1-aaaaaaaa", "published_at": "x", "assets": [
                {"name": "../../x.bin", "browser_download_url": "https://x/a"}]}
        ]);
        let rs = parse_releases(body.to_string().as_bytes()).unwrap();
        assert!(rs[0].unusable.is_some());
        assert!(rs[1].assets[0].unusable.is_some());
        // and a list.json that was edited by hand: get checks again, and writes nothing outside the cache
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("firmware");
        let c = Cache::new(root.clone());
        let (f, mut fw, _) = good();
        fw.release = "../escaped".into();
        assert!(c.get(&f, &fw).is_err());
        assert!(c.manifest(&f, &fw).is_err());
        assert!(c.usable(&f, &fw).is_err());
        let (f, mut fw, _) = good();
        fw.bin.as_mut().unwrap().name = "/abs/x.bin".into();
        assert!(c.get(&f, &fw).is_err());
        assert_eq!(f.fetches.get(), 0);
        assert!(!d.path().join("escaped").exists() && !root.exists());
    }

    #[test]
    fn no_sums_line_never_fetches_the_bin() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let img = image();
        let (f, fw) = serve(&img, manifest_for(&img, "full"), "00  other.bin\n".into());
        let e = c.get(&f, &fw).unwrap_err();
        assert_eq!(e, format!("no SHA256SUMS line for {STEM}.bin"));
        assert!(
            !f.log.borrow().iter().any(|u| u.ends_with(".bin")),
            "{:?}",
            f.log
        );
        assert_eq!(c.usable(&f, &fw).unwrap_err(), e);
        // a good one is usable up front, and its sums are then cached
        let (g, gw, _) = good();
        assert!(c.usable(&g, &gw).is_ok());
        let n = g.fetches.get();
        assert!(c.usable(&g, &gw).is_ok());
        assert_eq!(g.fetches.get(), n);
    }

    /// A page of `n` releases whose gits are `{page:02x}{i:06x}` (none known), with `extra` appended.
    fn page_json(page: u32, n: usize, extra: &[&str]) -> Vec<u8> {
        let mut v: Vec<String> = (0..n)
            .map(|i| format!(r#"{{"tag_name":"v2026.12.01-{page:02x}{i:06x}","published_at":"2026-12-01T00:00:00Z","assets":[]}}"#))
            .collect();
        v.extend(extra.iter().map(|t| {
            format!(r#"{{"tag_name":"{t}","published_at":"2026-11-29T21:00:00Z","assets":[]}}"#)
        }));
        format!("[{}]", v.join(",")).into_bytes()
    }

    #[test]
    fn list_pages_until_a_known_release() {
        let known = vec!["144fc773".to_string()];
        let asked = RefCell::new(Vec::new());
        let get = |n: u32| {
            asked.borrow_mut().push(n);
            Ok(match n {
                1 => page_json(1, PER_PAGE, &[]),
                2 => page_json(2, PER_PAGE - 1, &["v2026.11.29-144fc773"]),
                _ => page_json(n, PER_PAGE, &[]),
            })
        };
        let rs = list_paged(&get, &known).unwrap();
        assert_eq!(*asked.borrow(), vec![1, 2]);
        assert_eq!(rs.len(), 2 * PER_PAGE);
        let k = rs
            .iter()
            .find(|r| r.git.as_deref() == Some("144fc773"))
            .unwrap();
        assert_eq!(label(&rs[0], None, &known, &rs), vec![Known::Newer]);
        assert_eq!(label(k, None, &known, &rs), vec![Known::Known]);
    }

    #[test]
    fn list_pages_stop_at_short_page_and_cap() {
        let none: Vec<String> = vec![];
        let asked = RefCell::new(Vec::new());
        let short = |n: u32| {
            asked.borrow_mut().push(n);
            Ok(page_json(n, if n == 1 { PER_PAGE } else { 3 }, &[]))
        };
        assert_eq!(list_paged(&short, &none).unwrap().len(), PER_PAGE + 3);
        assert_eq!(*asked.borrow(), vec![1, 2]);
        asked.borrow_mut().clear();
        let full = |n: u32| {
            asked.borrow_mut().push(n);
            Ok(page_json(n, PER_PAGE, &[]))
        };
        assert_eq!(
            list_paged(&full, &none).unwrap().len(),
            MAX_PAGES as usize * PER_PAGE
        );
        assert_eq!(asked.borrow().len(), MAX_PAGES as usize);
    }

    #[test]
    fn list_pages_any_failure_is_the_error() {
        // a list cut short would label everything "not known" and replace the cache: the cached list is shown instead
        let none: Vec<String> = vec![];
        let first_fails = |_: u32| -> Result<Vec<u8>, String> { Err("HTTP 403".into()) };
        assert_eq!(list_paged(&first_fails, &none).unwrap_err(), "HTTP 403");
        let bad_first = |_: u32| Ok(b"<html>".to_vec());
        assert!(list_paged(&bad_first, &none).is_err());
        let second_fails = |n: u32| {
            if n == 1 {
                Ok(page_json(1, PER_PAGE, &[]))
            } else {
                Err("HTTP 502".into())
            }
        };
        assert_eq!(
            list_paged(&second_fails, &none).unwrap_err(),
            "page 2 of the release list: HTTP 502"
        );
        let second_bad = |n: u32| {
            Ok(if n == 1 {
                page_json(1, PER_PAGE, &[])
            } else {
                b"{}".to_vec()
            })
        };
        assert!(
            list_paged(&second_bad, &none)
                .unwrap_err()
                .starts_with("page 2 of the release list: ")
        );
    }

    #[test]
    fn list_pages_drop_a_repeated_tag() {
        // a release published between two pages pushes page 1's last entry onto page 2
        let known = vec!["144fc773".to_string()];
        let get = |n: u32| {
            Ok(if n == 1 {
                page_json(1, PER_PAGE, &[])
            } else {
                let last = format!(
                    r#"{{"tag_name":"v2026.12.01-01{:06x}","published_at":"2026-12-01T00:00:00Z","assets":[]}}"#,
                    PER_PAGE - 1
                );
                let k = r#"{"tag_name":"v2026.11.29-144fc773","published_at":"2026-11-29T21:00:00Z","assets":[]}"#;
                format!("[{last},{k}]").into_bytes()
            })
        };
        let rs = list_paged(&get, &known).unwrap();
        assert_eq!(rs.len(), PER_PAGE + 1);
        assert_eq!(rs.last().unwrap().git.as_deref(), Some("144fc773"));
    }

    #[test]
    fn page_url_asks_for_one_page_of_100() {
        let u = page_url(3).unwrap();
        assert!(u.starts_with("https://api.github.com/repos/"), "{u}");
        assert!(u.ends_with("/releases?per_page=100&page=3"), "{u}");
    }

    #[test]
    fn prereleases_count_toward_a_full_page() {
        // page 1 is full (99 releases and a pre-release): it is not the end of the list
        let none: Vec<String> = vec![];
        let asked = RefCell::new(Vec::new());
        let get = |n: u32| {
            asked.borrow_mut().push(n);
            if n == 1 {
                let b = String::from_utf8(page_json(1, PER_PAGE - 1, &[])).unwrap();
                let pre = r#"{"tag_name":"v2026.12.01-pre","prerelease":true,"assets":[]}"#;
                Ok(format!("{},{pre}]", b.trim_end_matches(']')).into_bytes())
            } else {
                Ok(page_json(n, 1, &[]))
            }
        };
        assert_eq!(list_paged(&get, &none).unwrap().len(), PER_PAGE);
        assert_eq!(*asked.borrow(), vec![1, 2]);
    }
}
