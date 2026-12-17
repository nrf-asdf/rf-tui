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
use dm32_proto::version::RadioFamily;

use crate::flash_cmd::{CheckArgs, run_check};

/// The fork's release repo, from `UPSTREAM.lock` `[firmware] repo` (build.rs).
pub const REPO: &str = env!("DM32_FW_REPO");
/// Upstream RadioFoundry's release repo, from `UPSTREAM.lock` `[radiofoundry] repo` (build.rs).
pub const UPSTREAM_REPO: &str = env!("RF_UPSTREAM_REPO");
/// The file-name prefix of the DM-32's assets in an upstream release (`tools/release.py` writes one set per board).
const UPSTREAM_PREFIX: &str = "rfoundry-dm32-";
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
    /// The firmware family every release of this source is for (ruling R23 compares it with the radio's).
    fn family(&self) -> RadioFamily;
    fn list(&self) -> Result<Vec<Release>, String>;
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String>;
}

/// One family's GitHub releases, over HTTPS (rustls). Fetched only when asked, never on a timer; the User-Agent is
/// `rf-tui/<version>` and nothing else identifies the user.
pub struct GitHub {
    /// The repo's `https://github.com/<owner>/<name>` URL.
    pub repo: &'static str,
    pub family: RadioFamily,
}

impl GitHub {
    /// The DM32-nxdn-p25 fork's releases.
    pub fn fork() -> Self {
        GitHub {
            repo: REPO,
            family: RadioFamily::Fork,
        }
    }

    /// Upstream RadioFoundry's releases.
    pub fn upstream() -> Self {
        GitHub {
            repo: UPSTREAM_REPO,
            family: RadioFamily::Upstream,
        }
    }

    /// The source for a family (`None`: [`RadioFamily::Unknown`] has no releases).
    pub fn for_family(f: RadioFamily) -> Option<Self> {
        match f {
            RadioFamily::Fork => Some(Self::fork()),
            RadioFamily::Upstream => Some(Self::upstream()),
            RadioFamily::Unknown => None,
        }
    }
}

/// An upstream release tag (`tools/release_version.py`): `vYY.M` or `vYY.M.N`, with `bN` after it for a pre-release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpstreamTag {
    /// A `bN` tag: never offered (like a GitHub `prerelease`).
    pub pre: bool,
}

/// `^v(\d\d)\.([1-9]|1[0-2])(\.[1-9]\d*)?(b[1-9]\d*)?$`, or `None`.
pub fn upstream_tag(tag: &str) -> Option<UpstreamTag> {
    fn digits(s: &str) -> (&str, &str) {
        let n = s.bytes().take_while(u8::is_ascii_digit).count();
        s.split_at(n)
    }
    // a number with no leading zero and a value of at least 1
    fn positive(d: &str) -> bool {
        !d.is_empty() && !d.starts_with('0')
    }
    let s = tag.strip_prefix('v')?;
    let (yy, s) = digits(s);
    if yy.len() != 2 {
        return None;
    }
    let (month, mut s) = digits(s.strip_prefix('.')?);
    if !positive(month) || month.len() > 2 || month.parse::<u8>().ok()? > 12 {
        return None;
    }
    if let Some(r) = s.strip_prefix('.') {
        let (n, r) = digits(r);
        if !positive(n) {
            return None;
        }
        s = r;
    }
    let mut pre = false;
    if let Some(r) = s.strip_prefix('b') {
        let (n, r) = digits(r);
        if !positive(n) {
            return None;
        }
        pre = true;
        s = r;
    }
    s.is_empty().then_some(UpstreamTag { pre })
}

/// The User-Agent every request sends.
pub const USER_AGENT: &str = concat!("rf-tui/", env!("CARGO_PKG_VERSION"));

fn agent() -> ureq::Agent {
    agent_with(Duration::from_secs(10), Duration::from_secs(120))
}

/// An HTTPS-only agent: `step` limits each phase (resolve, connect, first response), `total` the whole request.
pub(crate) fn agent_with(step: Duration, total: Duration) -> ureq::Agent {
    let t = Some(step);
    ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_resolve(t)
        .timeout_connect(t)
        .timeout_recv_response(t)
        // a whole download, so a stalled body ends too
        .timeout_global(Some(total))
        // a redirect to plain HTTP is refused too
        .https_only(true)
        .build()
        .into()
}

pub(crate) fn http_get(
    agent: &ureq::Agent,
    url: &str,
    accept: Option<&str>,
) -> Result<Vec<u8>, String> {
    http_get_status(agent, url, accept).map_err(|(e, _)| e)
}

/// [`http_get`], and on failure the HTTP status when the server answered with an error status (`HTTP 404`), so a
/// caller can tell a response it refuses from no response at all.
pub(crate) fn http_get_status(
    agent: &ureq::Agent,
    url: &str,
    accept: Option<&str>,
) -> Result<Vec<u8>, (String, Option<u16>)> {
    if !url.starts_with("https://") {
        return Err((format!("refusing a non-HTTPS URL: {url}"), None));
    }
    // every request rf-tui makes comes through here: with the network turned off, none goes out
    if crate::known_good_fetch::offline() {
        return Err((
            format!(
                "{} is set: rf-tui does not use the network",
                crate::known_good_fetch::OFFLINE_VAR
            ),
            None,
        ));
    }
    let mut req = agent.get(url);
    if let Some(a) = accept {
        req = req.header("Accept", a);
    }
    let mut resp = req.call().map_err(|e| match e {
        ureq::Error::StatusCode(c) => (format!("HTTP {c}"), Some(c)),
        other => (other.to_string(), None),
    })?;
    resp.body_mut()
        .with_config()
        .limit(MAX_BODY)
        .read_to_vec()
        .map_err(|e| (e.to_string(), None))
}

/// `list.json.<pid>-<n>.partial`: a partial list file no other writer (thread or process) uses at the same time.
fn list_partial_name() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("list.json.{}-{n}.partial", std::process::id())
}

/// Page `n` (from 1) of the release list of `repo`.
fn page_url_of(repo: &str, n: u32) -> Result<String, String> {
    Ok(format!("{}&page={n}", api_url(repo)?))
}

/// Page `n` of the fork's release list.
#[cfg(test)]
fn page_url(n: u32) -> Result<String, String> {
    page_url_of(REPO, n)
}

fn api_url(repo: &str) -> Result<String, String> {
    let path = repo
        .strip_prefix("https://github.com/")
        .ok_or_else(|| format!("release repo {repo:?} is not a github.com URL"))?;
    Ok(format!(
        "https://api.github.com/repos/{}/releases?per_page={PER_PAGE}",
        path.trim_end_matches('/')
    ))
}

/// [`list_paged_for`] for the fork: the release whose git is in `known` ends the paging.
pub fn list_paged(
    get: &dyn Fn(u32) -> Result<Vec<u8>, String>,
    known: &[String],
) -> Result<Vec<Release>, String> {
    list_paged_by(get, &|_| true, &|r| {
        r.git.as_ref().is_some_and(|g| known.contains(g))
    })
}

/// The release list of one family, page by page (`get(n)` is the body of page `n`, from 1). The fork ends at the
/// first page with a release whose git is known; upstream keeps only final tags ([`upstream_tag`]) and ends at the
/// first page with a tag that [`crate::compat::known_release`] knows (its git is in the manifest, not the tag).
/// Paging otherwise stops as [`list_paged_by`] says.
pub fn list_paged_for(
    family: RadioFamily,
    get: &dyn Fn(u32) -> Result<Vec<u8>, String>,
) -> Result<Vec<Release>, String> {
    debug_assert!(
        family != RadioFamily::Unknown,
        "RadioFamily::Unknown has no release source (GitHub::for_family gives None)"
    );
    match family {
        RadioFamily::Unknown => Err("no release source for an unknown firmware family".into()),
        RadioFamily::Upstream => list_paged_by(
            get,
            &|r| upstream_tag(&r.tag).is_some_and(|t| !t.pre),
            &|r| crate::compat::known_release(RadioFamily::Upstream, &r.tag),
        ),
        RadioFamily::Fork => {
            let known = crate::compat::known_gits(RadioFamily::Fork);
            list_paged(get, &known)
        }
    }
}

/// The release list, page by page (`get(n)` is the body of page `n`, from 1): releases that fail `keep` are
/// dropped; pages are read until one holds a release that `is_known`, a page is short (the end of the list), or
/// `MAX_PAGES` were read. A failure on any page is the error, so the cached list is shown instead (a list cut
/// short before a known release would label every release "not known" and replace the cached list). A tag already
/// read (the list moved between pages) is not added twice.
fn list_paged_by(
    get: &dyn Fn(u32) -> Result<Vec<u8>, String>,
    keep: &dyn Fn(&Release) -> bool,
    is_known: &dyn Fn(&Release) -> bool,
) -> Result<Vec<Release>, String> {
    let mut out: Vec<Release> = Vec::new();
    for page in 1..=MAX_PAGES {
        let got = get(page).and_then(|b| parse_page(&b));
        let (rs, raw) = match got {
            Ok(x) => x,
            Err(e) if page == 1 => return Err(e),
            Err(e) => return Err(format!("page {page} of the release list: {e}")),
        };
        let rs: Vec<Release> = rs.into_iter().filter(|r| keep(r)).collect();
        let found = rs.iter().any(is_known);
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
    fn family(&self) -> RadioFamily {
        self.family
    }
    fn list(&self) -> Result<Vec<Release>, String> {
        list_paged_for(self.family, &|n| {
            http_get(
                &agent(),
                &page_url_of(self.repo, n)?,
                Some("application/vnd.github+json"),
            )
        })
    }
    fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        http_get(&agent(), url, None)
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
    /// The build variant, once known from the manifest (the list cannot tell: the asset names do not carry it).
    pub variant: Option<String>,
    /// Why this firmware is never downloaded (set by [`firmwares`]; `Cache::get` refuses it).
    pub unusable: Option<String>,
}

/// Pair each `<stem>.bin` with `<stem>.json`, in the order the stems first appear. For [`RadioFamily::Upstream`]
/// only the DM-32's assets (`rfoundry-dm32-<version>` and `rfoundry-dm32-<variant>-<value>-<version>`, the version
/// being the release's tag) are offered, the plain one first; another board's assets are not.
pub fn firmwares(r: &Release, family: RadioFamily) -> Vec<ReleaseFirmware> {
    let upstream = family == RadioFamily::Upstream;
    let sums = r.assets.iter().find(|a| a.name == "SHA256SUMS").cloned();
    let mut out: Vec<ReleaseFirmware> = Vec::new();
    for a in &r.assets {
        if upstream && !a.name.starts_with(UPSTREAM_PREFIX) {
            continue;
        }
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
                    variant: None,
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
    if upstream {
        let plain = format!("{UPSTREAM_PREFIX}{}", r.tag);
        // a stem that does not end in the release's tag is not a build of this release
        out.retain(|f| f.stem == plain || f.stem.ends_with(&format!("-{}", r.tag)));
        // stable: the plain build first, the others in the order they appear
        out.sort_by_key(|f| f.stem != plain);
    }
    for f in &mut out {
        f.unusable = unusable_reason(r, f);
    }
    out
}

/// A manifest of an upstream release must be a DM-32's: format `rfoundry-release/1`, board `dm32`, a `git` of
/// 8 hex characters (it is the release's git, which the tag does not carry).
fn check_upstream_manifest(m: &Manifest) -> Result<String, String> {
    match m.format.as_deref() {
        Some("rfoundry-release/1") => {}
        other => {
            return Err(format!(
                "the manifest's format is {other:?}, not \"rfoundry-release/1\""
            ));
        }
    }
    match m.board.as_deref() {
        Some("dm32") => {}
        other => {
            return Err(format!(
                "the manifest is for board {other:?}, not \"dm32\" (the DM-32UV)"
            ));
        }
    }
    match m.git.as_deref() {
        Some(g) if g.len() == 8 && g.bytes().all(|b| b.is_ascii_hexdigit()) => {
            Ok(g.to_ascii_lowercase())
        }
        other => Err(format!(
            "the manifest's git is {other:?}, not 8 hex characters"
        )),
    }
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

/// `<owner>-<name>` of a GitHub repo URL, as a plain directory name.
fn repo_key(repo: &str) -> String {
    repo.trim_end_matches('/')
        .rsplit('/')
        .take(2)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("-")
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

    /// Where a family's releases are kept. The fork's stay where they always were (`<dir>/<tag>/`, `<dir>/list.json`:
    /// nothing is moved); upstream's are keyed by repo, `<dir>/<owner>-<name>/<tag>/`, so a tag of one source never
    /// reads as the other's.
    fn root(&self, family: RadioFamily) -> PathBuf {
        match family {
            RadioFamily::Fork => self.dir.clone(),
            RadioFamily::Upstream => self.dir.join(repo_key(UPSTREAM_REPO)),
            RadioFamily::Unknown => self.dir.join("unknown"),
        }
    }

    fn list_path(&self, family: RadioFamily) -> PathBuf {
        self.root(family).join("list.json")
    }

    fn read_list(&self, family: RadioFamily) -> Option<ListFile> {
        serde_json::from_slice(&fs::read(self.list_path(family)).ok()?).ok()
    }

    /// Fill the git of an upstream release (its tag does not carry one) from its cached DM-32 manifest, when that
    /// is there and is a DM-32's. Nothing is fetched: a release not opened yet keeps `None`.
    fn fill_git(&self, family: RadioFamily, r: &mut Release) {
        if family != RadioFamily::Upstream || r.git.is_some() || r.unusable.is_some() {
            return;
        }
        for fw in firmwares(r, family) {
            let Some(a) = fw.manifest.as_ref().filter(|_| fw.unusable.is_none()) else {
                continue;
            };
            let p = self.root(family).join(&r.tag).join(&a.name);
            if let Some(g) = fs::read(&p)
                .ok()
                .and_then(|b| serde_json::from_slice::<Manifest>(&b).ok())
                .and_then(|m| check_upstream_manifest(&m).ok())
            {
                r.git = Some(g);
                return;
            }
        }
    }

    /// Fetch the list ([`ReleaseSource::list`]) and keep it as the last good one. A failed fetch (offline, 403, 5xx, malformed)
    /// gives the cached list with `offline` set, or `no releases cached yet: <why>` when there is none.
    pub fn list(&self, src: &dyn ReleaseSource) -> Result<ListResult, String> {
        let family = src.family();
        match src.list() {
            Ok(mut releases) => {
                sort_newest_first(&mut releases);
                releases.iter_mut().for_each(|r| self.fill_git(family, r));
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                // a cache that cannot be written costs the next offline start, not this refresh
                let root = self.root(family);
                if fs::create_dir_all(&root).is_ok() {
                    let f = ListFile {
                        fetched: now,
                        releases: releases.clone(),
                    };
                    if let Ok(b) = serde_json::to_vec(&f) {
                        // a name of this writer's own: two list workers for one source (a re-switch in the
                        // TUI) never write into each other's partial; the rename keeps the list whole
                        let p = root.join(list_partial_name());
                        if fs::write(&p, b)
                            .and_then(|()| fs::rename(&p, self.list_path(family)))
                            .is_err()
                        {
                            let _ = fs::remove_file(&p);
                        }
                    }
                }
                Ok(ListResult {
                    releases,
                    offline: None,
                })
            }
            Err(why) => match self.read_list(family) {
                Some(f) => {
                    // a list cached before the sort existed
                    let mut releases = f.releases;
                    sort_newest_first(&mut releases);
                    releases.iter_mut().for_each(|r| self.fill_git(family, r));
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
        let p = self.root(src.family()).join(&fw.release).join(&a.name);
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
        let b = self.cached(src, fw, a, "release manifest", &ok)?;
        if src.family() == RadioFamily::Upstream {
            // read here, not in `ok`: a manifest of another board is refused with its reason, not fetched again
            let m: Manifest = serde_json::from_slice(&b)
                .map_err(|e| format!("the manifest is not a release manifest ({e})"))?;
            check_upstream_manifest(&m).map_err(|e| format!("{}: {e}", a.name))?;
        }
        Ok(b)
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
        self.sums_hash(src, fw)?;
        if src.family() == RadioFamily::Upstream {
            // an upstream asset is a DM-32's only if its manifest says so
            self.manifest_bytes(src, fw)?;
        }
        Ok(())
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
        let p = self.root(src.family()).join(&fw.release).join(&a.name);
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
        let dir = self.root(src.family()).join(&fw.release);
        let (bin_p, man_p) = (dir.join(&bin_a.name), dir.join(&man_a.name));
        let bin_t = dir.join(format!("{}.partial", bin_a.name));

        if bin_p.is_file() && man_p.is_file() {
            let ok = fs::read(&bin_p)
                .ok()
                .zip(fs::read(&man_p).ok())
                .is_some_and(|(b, m)| manifest_sha(&m).is_ok_and(|s| s == hex(&b)))
                && (src.family() != RadioFamily::Upstream || self.manifest_bytes(src, fw).is_ok())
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
        fn family(&self) -> dm32_proto::version::RadioFamily {
            dm32_proto::version::RadioFamily::Fork
        }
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
        let fw = firmwares(&rel, RadioFamily::Fork).remove(0);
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
        let fws = firmwares(&rs[0], RadioFamily::Fork);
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
        assert!(firmwares(&r, RadioFamily::Fork)[0].manifest.is_none());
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
        fn family(&self) -> dm32_proto::version::RadioFamily {
            dm32_proto::version::RadioFamily::Fork
        }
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

    /// R3 final review: two list writers for one source each write their own partial (a fixed name let two list
    /// workers of a TUI re-switch write into one file); the rename keeps the list whole.
    #[test]
    fn list_partials_are_per_writer() {
        let names: Vec<String> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..4).map(|_| s.spawn(list_partial_name)).collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let mut uniq = names.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), names.len(), "{names:?}");
        for n in &names {
            assert!(
                n.starts_with("list.json.") && n.ends_with(".partial"),
                "{n}"
            );
        }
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
        let fws = firmwares(&rs[0], RadioFamily::Fork);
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
        let fws = firmwares(&rs[3], RadioFamily::Fork);
        assert_eq!(fws[0].unusable, None);
        assert!(firmwares(&rs[1], RadioFamily::Fork).is_empty());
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
        assert_eq!(
            firmwares(&bad, RadioFamily::Fork)[0].unusable.as_deref(),
            Some("why")
        );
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

    // ---- release sources per family ----

    #[test]
    fn upstream_tag_rule() {
        let fin = Some(UpstreamTag { pre: false });
        let pre = Some(UpstreamTag { pre: true });
        assert_eq!(upstream_tag("v26.11"), fin);
        assert_eq!(upstream_tag("v26.11.2"), fin);
        assert_eq!(upstream_tag("v26.1"), fin);
        assert_eq!(upstream_tag("v26.12b1"), pre);
        assert_eq!(upstream_tag("v26.12.3b2"), pre);
        for bad in [
            "v26.13",
            "v2026.11.29-144fc773",
            "26.11",
            "v26.011",
            "v26.0",
            "v26.11.0",
            "v26.11.02",
            "v26.12b0",
            "v26.12b",
            "v6.11",
            "v26.11b1.2",
            "v26.11 ",
            "",
        ] {
            assert_eq!(upstream_tag(bad), None, "{bad}");
        }
    }

    /// The same fake, as upstream's source.
    struct Up(Fake);
    impl ReleaseSource for Up {
        fn family(&self) -> RadioFamily {
            RadioFamily::Upstream
        }
        fn list(&self) -> Result<Vec<Release>, String> {
            self.0.list()
        }
        fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
            self.0.fetch(url)
        }
    }

    const UTAG: &str = "v26.11";

    fn up_manifest(board: &str, git: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "format": "rfoundry-release/1", "board": board, "board_name": "DM-32UV",
            "version": UTAG, "git": git,
            "image": {"file": "x.bin", "size": 1, "sha256": "00"},
            "codec": {"included": false}, "variant": "full",
        }))
        .unwrap()
    }

    fn up_release(names: &[&str]) -> Release {
        parse_release(&serde_json::json!({
            "tag_name": UTAG, "published_at": "2026-12-01T00:00:00Z",
            "assets": names.iter().map(|n| serde_json::json!({
                "name": n, "browser_download_url": format!("https://example.invalid/{UTAG}/{n}"), "size": 1
            })).collect::<Vec<_>>(),
        }))
    }

    fn up_source(rel: &Release, files: &[(&str, Vec<u8>)]) -> Up {
        Up(Fake {
            list: Ok(vec![rel.clone()]),
            files: RefCell::new(
                files
                    .iter()
                    .map(|(n, b)| (format!("https://example.invalid/{UTAG}/{n}"), b.clone()))
                    .collect(),
            ),
            fetches: Cell::new(0),
            log: RefCell::new(Vec::new()),
        })
    }

    #[test]
    fn upstream_release_offers_only_dm32() {
        let r = up_release(&[
            "rfoundry-dm32-v26.11.bin",
            "rfoundry-dm32-v26.11.json",
            "rfoundry-dm32-amateur-x-v26.11.bin",
            "rfoundry-dm32-amateur-x-v26.11.json",
            "rfoundry-md380-v26.11.bin",
            "rfoundry-md380-v26.11.json",
            "SHA256SUMS",
            "../evil.bin",
        ]);
        let fws = firmwares(&r, RadioFamily::Upstream);
        let stems: Vec<_> = fws.iter().map(|f| f.stem.as_str()).collect();
        assert_eq!(
            stems,
            ["rfoundry-dm32-v26.11", "rfoundry-dm32-amateur-x-v26.11"]
        );
        assert!(fws.iter().all(|f| f.unusable.is_none() && f.sums.is_some()));
        // the plain one is first even when it is listed second
        let r2 = up_release(&[
            "rfoundry-dm32-amateur-x-v26.11.bin",
            "rfoundry-dm32-amateur-x-v26.11.json",
            "rfoundry-dm32-v26.11.bin",
            "rfoundry-dm32-v26.11.json",
            "SHA256SUMS",
        ]);
        assert_eq!(
            firmwares(&r2, RadioFamily::Upstream)[0].stem,
            "rfoundry-dm32-v26.11"
        );
        // the fork's rule offers everything, as before
        assert_eq!(firmwares(&r, RadioFamily::Fork).len(), 4);
        // the bad name is unusable, with its reason, and never offered as a firmware
        let evil = r.assets.iter().find(|a| a.name == "../evil.bin").unwrap();
        assert!(
            evil.unusable
                .as_deref()
                .unwrap()
                .contains("not a plain file name")
        );
        let sneaky = up_release(&[
            "rfoundry-dm32-../x.bin",
            "rfoundry-dm32-../x.json",
            "SHA256SUMS",
        ]);
        // a stem that does not end in the tag is not offered
        assert!(firmwares(&sneaky, RadioFamily::Upstream).is_empty());
        let sneaky = up_release(&["rfoundry-dm32-a/b-v26.11.bin", "SHA256SUMS"]);
        let f = &firmwares(&sneaky, RadioFamily::Upstream)[0];
        assert!(
            f.unusable
                .as_deref()
                .unwrap()
                .contains("not a plain file name")
        );

        // a manifest that is another board's, or has a git that is not 8 hex, makes that firmware unusable
        for (board, git, why) in [
            ("md380", "dd35ee19", "board"),
            ("dm32", "xyz", "git"),
            ("dm32", "dd35ee1", "git"),
        ] {
            let d = tempfile::tempdir().unwrap();
            let c = Cache::new(d.path().to_path_buf());
            let src = up_source(
                &r,
                &[
                    ("rfoundry-dm32-v26.11.json", up_manifest(board, git)),
                    ("SHA256SUMS", b"00  rfoundry-dm32-v26.11.bin\n".to_vec()),
                ],
            );
            let fw = &fws[0];
            let e = c.manifest(&src, fw).unwrap_err();
            assert!(e.contains(why), "{e}");
            assert!(c.usable(&src, fw).unwrap_err().contains(why));
            assert!(c.get(&src, fw).unwrap_err().contains(why));
            // refused on the manifest alone: the image is never fetched
            assert!(
                src.0.log.borrow().iter().all(|u| !u.ends_with(".bin")),
                "{:?}",
                src.0.log.borrow()
            );
        }
    }

    #[test]
    fn upstream_git_from_manifest() {
        let r = up_release(&[
            "rfoundry-dm32-v26.11.bin",
            "rfoundry-dm32-v26.11.json",
            "SHA256SUMS",
        ]);
        assert_eq!(r.git, None);
        let src = up_source(
            &r,
            &[("rfoundry-dm32-v26.11.json", up_manifest("dm32", "dd35ee19"))],
        );
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        // not opened yet: no git
        assert_eq!(c.list(&src).unwrap().releases[0].git, None);
        let fw = firmwares(&r, RadioFamily::Upstream).remove(0);
        let m = c.manifest(&src, &fw).unwrap();
        assert_eq!(m.variant.as_deref(), Some("full"));
        let listed = c.list(&src).unwrap().releases;
        assert_eq!(listed[0].git.as_deref(), Some("dd35ee19"));
        let known = crate::compat::known_gits(RadioFamily::Upstream);
        assert_eq!(label(&listed[0], None, &known, &listed), vec![Known::Known]);
        assert_eq!(
            label(&listed[0], Some("dd35ee19"), &known, &listed),
            vec![Known::OnRadio, Known::Known]
        );
        // the cached manifest is under the upstream repo's own directory, not the fork's `<tag>/`
        assert!(!d.path().join(UTAG).exists());
        assert!(
            d.path()
                .join(repo_key(UPSTREAM_REPO))
                .join(UTAG)
                .join("rfoundry-dm32-v26.11.json")
                .is_file()
        );
        // the filled git also comes back offline
        let off = Up(Fake {
            list: Err("offline".into()),
            files: RefCell::new(HashMap::new()),
            fetches: Cell::new(0),
            log: RefCell::new(Vec::new()),
        });
        let l = c.list(&off).unwrap();
        assert!(l.offline.is_some());
        assert_eq!(l.releases[0].git.as_deref(), Some("dd35ee19"));
    }

    #[test]
    fn upstream_paging_without_known_release_stops_at_ten() {
        let asked = RefCell::new(0u32);
        let get = |n: u32| {
            *asked.borrow_mut() += 1;
            let v: Vec<String> = (0..PER_PAGE)
                .map(|i| {
                    format!(
                        r#"{{"tag_name":"v26.{}.{}","published_at":"2026-12-01T00:00:00Z","assets":[]}}"#,
                        1 + (n - 1) % 12,
                        1 + i
                    )
                })
                .collect();
            Ok(format!("[{}]", v.join(",")).into_bytes())
        };
        let rs = list_paged_for(RadioFamily::Upstream, &get).unwrap();
        assert_eq!(*asked.borrow(), MAX_PAGES);
        assert!(!rs.is_empty());
        // pre-releases and tags that are not upstream's never get in
        let mixed = |_: u32| {
            Ok(br#"[{"tag_name":"v26.12b1","assets":[]},{"tag_name":"v2026.11.29-144fc773","assets":[]},{"tag_name":"v26.11","assets":[]}]"#.to_vec())
        };
        let rs = list_paged_for(RadioFamily::Upstream, &mixed).unwrap();
        assert_eq!(
            rs.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(),
            ["v26.11"]
        );
    }

    #[test]
    fn fork_source_unchanged() {
        let g = GitHub::fork();
        assert_eq!((g.repo, g.family), (REPO, RadioFamily::Fork));
        assert_eq!(g.family(), RadioFamily::Fork);
        let u = GitHub::upstream();
        assert_eq!((u.repo, u.family), (UPSTREAM_REPO, RadioFamily::Upstream));
        assert!(UPSTREAM_REPO.ends_with("RadioFoundry/RadioFoundry"));
        assert_eq!(GitHub::for_family(RadioFamily::Fork).unwrap().repo, REPO);
        assert_eq!(
            GitHub::for_family(RadioFamily::Upstream).unwrap().repo,
            UPSTREAM_REPO
        );
        assert!(GitHub::for_family(RadioFamily::Unknown).is_none());
        assert_eq!(
            page_url_of(UPSTREAM_REPO, 2).unwrap(),
            "https://api.github.com/repos/RadioFoundry/RadioFoundry/releases?per_page=100&page=2"
        );
        // the fork stays at <dir>/<tag>/, as before the families
        let (f, fw, _) = good();
        let d = tempfile::tempdir().unwrap();
        let (bin, _) = Cache::new(d.path().to_path_buf()).get(&f, &fw).unwrap();
        assert!(bin.starts_with(d.path().join(TAG)));
        // and the fork's paging is still decided by known gits
        let known = vec!["144fc773".to_string()];
        let get = |n: u32| Ok(page_json(n, 1, &["v2026.11.29-144fc773"]));
        assert_eq!(list_paged_for(RadioFamily::Fork, &get).unwrap().len(), 2);
        assert_eq!(list_paged(&get, &known).unwrap().len(), 2);
    }

    /// An upstream DM-32 release `v26.11` serving `img`, its manifest (git `dd35ee19`) and the given sums line hash.
    fn up_full(img: &[u8], sums_hash: &str) -> (Up, ReleaseFirmware) {
        let name = "rfoundry-dm32-v26.11";
        let mut m: serde_json::Value =
            serde_json::from_slice(&up_manifest("dm32", "dd35ee19")).unwrap();
        m["image"] = serde_json::json!({"file": format!("{name}.bin"), "size": img.len(), "sha256": hex(img)});
        m["ranges"] = serde_json::json!([{"addr": "0x0300C000", "size": img.len()}]);
        let r = up_release(&[
            &format!("{name}.bin"),
            &format!("{name}.json"),
            "SHA256SUMS",
        ]);
        let src = up_source(
            &r,
            &[
                (&format!("{name}.bin"), img.to_vec()),
                (&format!("{name}.json"), serde_json::to_vec(&m).unwrap()),
                (
                    "SHA256SUMS",
                    format!("{sums_hash}  {name}.bin\n").into_bytes(),
                ),
            ],
        );
        let fw = firmwares(&r, RadioFamily::Upstream).remove(0);
        (src, fw)
    }

    #[test]
    fn upstream_get_downloads_checks_and_caches() {
        let img = image();
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let (src, fw) = up_full(&img, &hex(&img));
        let (bin, json) = c.get(&src, &fw).unwrap();
        let home = d.path().join(repo_key(UPSTREAM_REPO)).join(UTAG);
        assert!(bin.starts_with(&home) && json.starts_with(&home));
        assert_eq!(std::fs::read(&bin).unwrap(), img);
        assert!(home.join("SHA256SUMS").is_file());
        // cached: a second get fetches nothing
        let n = src.0.fetches.get();
        c.get(&src, &fw).unwrap();
        assert_eq!(src.0.fetches.get(), n);

        // a tampered .bin (the sums and manifest are for the good one): refused, nothing kept
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let (src, fw) = up_full(&img, &hex(&img));
        let mut bad = img.clone();
        bad[3] ^= 0xff;
        src.0.files.borrow_mut().insert(
            format!("https://example.invalid/{UTAG}/rfoundry-dm32-v26.11.bin"),
            bad,
        );
        let e = c.get(&src, &fw).unwrap_err();
        assert!(e.contains("SHA256SUMS"), "{e}");
        let home = d.path().join(repo_key(UPSTREAM_REPO)).join(UTAG);
        assert!(!home.join("rfoundry-dm32-v26.11.bin").exists());
        assert!(!home.join("rfoundry-dm32-v26.11.bin.partial").exists());

        // a wrong SHA256SUMS line: the fetched .bin is refused and not kept
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let (src, fw) = up_full(&img, &hex(b"something else"));
        let e = c.get(&src, &fw).unwrap_err();
        assert!(e.contains("SHA256SUMS"), "{e}");
        let home = d.path().join(repo_key(UPSTREAM_REPO)).join(UTAG);
        assert!(!home.join("rfoundry-dm32-v26.11.bin").exists());
    }

    #[test]
    fn one_cache_keeps_the_two_sources_apart() {
        let d = tempfile::tempdir().unwrap();
        let c = Cache::new(d.path().to_path_buf());
        let name = "rfoundry-dm32-v26.11";
        let img_up = image();
        let mut img_fork = image();
        img_fork[5] ^= 0x55;
        let (up, fw_up) = up_full(&img_up, &hex(&img_up));
        // the fork's fake: the same tag and asset names, other bytes, manifest git 144fc773
        let mut m: serde_json::Value =
            serde_json::from_slice(&up_manifest("dm32", "144fc773")).unwrap();
        m["image"] = serde_json::json!({"file": format!("{name}.bin"), "size": img_fork.len(), "sha256": hex(&img_fork)});
        m["ranges"] = serde_json::json!([{"addr": "0x0300C000", "size": img_fork.len()}]);
        let r = up_release(&[
            &format!("{name}.bin"),
            &format!("{name}.json"),
            "SHA256SUMS",
        ]);
        let fork = up_source(
            &r,
            &[
                (&format!("{name}.bin"), img_fork.clone()),
                (&format!("{name}.json"), serde_json::to_vec(&m).unwrap()),
                (
                    "SHA256SUMS",
                    format!("{}  {name}.bin\n", hex(&img_fork)).into_bytes(),
                ),
            ],
        )
        .0;
        let fw_fork = firmwares(&r, RadioFamily::Fork).remove(0);
        let (b_fork, _) = c.get(&fork, &fw_fork).unwrap();
        let (b_up, _) = c.get(&up, &fw_up).unwrap();
        assert_ne!(b_fork, b_up);
        assert_eq!(std::fs::read(&b_fork).unwrap(), img_fork);
        assert_eq!(std::fs::read(&b_up).unwrap(), img_up);
        // again, from the cache: still each its own
        assert_eq!(
            std::fs::read(c.get(&fork, &fw_fork).unwrap().0).unwrap(),
            img_fork
        );
        assert_eq!(
            std::fs::read(c.get(&up, &fw_up).unwrap().0).unwrap(),
            img_up
        );
        // the lists are kept apart too
        c.list(&fork).unwrap();
        c.list(&up).unwrap();
        let (lf, lu) = (
            d.path().join("list.json"),
            d.path().join(repo_key(UPSTREAM_REPO)).join("list.json"),
        );
        assert!(lf.is_file() && lu.is_file());
        assert_ne!(std::fs::read(lf).unwrap(), std::fs::read(lu).unwrap());
    }
}
