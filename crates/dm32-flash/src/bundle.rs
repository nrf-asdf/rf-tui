//! `rfoundry-backup/1` bundles: a zip holding `backup.json`, `README.txt` and one file per part, laid out as the
//! firmware tree's web flasher writes them (`site/static/js/flasher/backup.js` `makeBundle`, `openBundle`;
//! `c7000ui.js` `saveBundle`). Both directions follow that code: what it writes we read, and what we write its
//! `openBundle` accepts (every listed file present, each SHA-256 matching, format `rfoundry-backup/1` or the older
//! `odr-backup/1`).
//!
//! The `parts` listing of `backup.json` is not a field of [`BundleMeta`]: it is derived from [`Bundle::parts`] on
//! write and checked against the files on read, so the two cannot disagree.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::de::{self, Deserializer};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// The format id this tool writes (`backup.js` `FORMAT`).
pub const FORMAT: &str = "rfoundry-backup/1";
/// Bundles made before the project was renamed: same layout (`backup.js` `LEGACY_FORMAT`).
pub const LEGACY_FORMAT: &str = "odr-backup/1";
/// Where the decoded calibration fallback copy lives in the data flash (design §5.8).
pub const CAL_FALLBACK_ADDR: u32 = 0x0071_0000;
/// The most one bundle file may inflate to (a full backup is about 17 MB): a zip bomb stops here.
const MAX_FILE: u64 = 64 << 20;
/// The most one bundle may inflate to in all, backup.json included.
const MAX_TOTAL: u64 = 256 << 20;

/// `what` of a part. The first four are what this stage writes; anything else a web bundle carries
/// (`c7000-nand`, `c7000-calibration-nand`, ...) is kept as it is and written back unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    Progmem,
    Calibration,
    Data,
    DataStart,
    Other(String),
}

impl What {
    pub fn as_str(&self) -> &str {
        match self {
            What::Progmem => "c7000-progmem",
            What::Calibration => "c7000-calibration",
            What::Data => "c7000-data",
            What::DataStart => "c7000-data-start",
            What::Other(s) => s,
        }
    }
    fn parse(s: &str) -> What {
        match s {
            "c7000-progmem" => What::Progmem,
            "c7000-calibration" => What::Calibration,
            "c7000-data" => What::Data,
            "c7000-data-start" => What::DataStart,
            o => What::Other(o.to_owned()),
        }
    }
}

impl Serialize for What {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}
impl<'de> Deserialize<'de> for What {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(What::parse(&String::deserialize(d)?))
    }
}

/// `backup.json` `tool`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    #[serde(default)]
    pub site: String,
    #[serde(default)]
    pub url: String,
}

/// `backup.json` `radio`. The web flasher writes `chip` as `null` (C7000 bundles) or `{"uid": ".."}`; here it is
/// the UID string, read from either shape and written in the web's `{"uid": ..}` shape.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Radio {
    #[serde(default)]
    pub board: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, with = "chip_uid")]
    pub chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jedec: Option<String>,
    /// SHA-256 of the bootloader (0xC000 bytes) when the tool knew it; the web flasher never writes this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bootloader_sha256: Option<String>,
}

mod chip_uid {
    use super::*;
    pub fn serialize<S: Serializer>(v: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            None => s.serialize_none(),
            Some(uid) => serde_json::json!({ "uid": uid }).serialize(s),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
        match Option::<Value>::deserialize(d)? {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(Value::Object(o)) => match o.get("uid") {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(_) => Err(de::Error::custom("radio.chip.uid is not a string")),
            },
            Some(_) => Err(de::Error::custom(
                "radio.chip is neither null, a string nor {uid}",
            )),
        }
    }
}

/// `backup.json` minus its `parts` listing. Field order is the order `makeBundle` writes them in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BundleMeta {
    pub format: String,
    pub created: String,
    #[serde(default)]
    pub tool: Tool,
    pub radio: Radio,
    pub firmware_now: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware_before: Option<Value>,
    #[serde(default)]
    pub contents: String,
    #[serde(default)]
    pub notes: Vec<String>,
    /// NAND sectors whose ECC failed (web C7000 NAND radios); kept so a web bundle written back is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nand_ecc: Option<Vec<String>>,
    /// rf-tui's own mark: taken while the radio may have held a half-written image (a flash journal recorded, or
    /// reached through the boot ROM). Such a bundle never satisfies the backup gate. Written only when true, so other
    /// bundles keep the web flasher's layout.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub taken_during_recovery: bool,
}

impl BundleMeta {
    /// A new meta for this tool, stamped now.
    pub fn new(radio: Radio, firmware_now: Value) -> BundleMeta {
        BundleMeta {
            format: FORMAT.to_owned(),
            created: now_iso(),
            tool: Tool {
                site: concat!("rf-tui ", env!("CARGO_PKG_VERSION")).to_owned(),
                url: String::new(),
            },
            radio,
            firmware_now,
            firmware_before: None,
            contents: String::new(),
            notes: Vec::new(),
            nand_ecc: None,
            taken_during_recovery: false,
        }
    }
}

/// One file of the bundle and its `parts[]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub file: String,
    pub what: What,
    pub addr: u32,
    pub complete: bool,
    pub data: Vec<u8>,
}

impl Part {
    pub fn sha256(&self) -> String {
        hex(&Sha256::digest(&self.data))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    pub meta: BundleMeta,
    pub parts: Vec<Part>,
}

/// The factory calibration as a backup found it. Only `Found` lets the backup gate pass without a typed override.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Calibration {
    /// The page with id 2, found in 0x1000-0xC8FFF of the data flash at `addr`.
    Found {
        addr: u32,
        page: Vec<u8>,
    },
    /// Only the decoded copy at 0x710000.
    Fallback(Vec<u8>),
    Missing,
}

impl Bundle {
    pub fn new(meta: BundleMeta, parts: Vec<Part>) -> Bundle {
        Bundle { meta, parts }
    }

    pub fn part(&self, what: &What) -> Option<&Part> {
        self.parts.iter().find(|p| &p.what == what)
    }

    /// Record the calibration outcome: the part (if any), a line in `notes`, and `contents` rebuilt from the parts.
    /// A fallback copy is stored labelled (`complete: false`, address 0x710000); a missing one stores nothing.
    pub fn with_calibration(mut self, cal: Calibration) -> Bundle {
        self.parts.retain(|p| p.what != What::Calibration);
        let note = match cal {
            Calibration::Found { addr, page } => {
                self.parts.push(Part {
                    file: "calibration.bin".into(),
                    what: What::Calibration,
                    addr,
                    complete: true,
                    data: page,
                });
                format!("calibration: found (page id 2) at data flash 0x{addr:08X}")
            }
            Calibration::Fallback(bytes) => {
                self.parts.push(Part {
                    file: "calibration.bin".into(),
                    what: What::Calibration,
                    addr: CAL_FALLBACK_ADDR,
                    complete: false,
                    data: bytes,
                });
                format!(
                    "calibration: FALLBACK only, the decoded copy at data flash 0x{CAL_FALLBACK_ADDR:08X}; the page with id 2 was not found"
                )
            }
            Calibration::Missing => {
                "calibration: MISSING, neither the page with id 2 nor the fallback copy was found"
                    .to_owned()
            }
        };
        self.meta.notes.retain(|n| !n.starts_with("calibration: "));
        self.meta.notes.push(note);
        self.meta.contents = self
            .parts
            .iter()
            .map(|p| p.what.as_str())
            .collect::<Vec<_>>()
            .join("+");
        self
    }

    /// What the bundle holds for the calibration, read back from its parts.
    pub fn calibration(&self) -> Calibration {
        match self.part(&What::Calibration) {
            None => Calibration::Missing,
            Some(p) if p.addr == CAL_FALLBACK_ADDR && !p.complete => {
                Calibration::Fallback(p.data.clone())
            }
            Some(p) => Calibration::Found {
                addr: p.addr,
                page: p.data.clone(),
            },
        }
    }
}

#[derive(Debug, Error)]
pub enum BundleError {
    #[error("cannot read the backup: {0}")]
    Io(#[from] io::Error),
    #[error("this file is not a backup created by the radio programming utility ({0})")]
    NotABundle(String),
    #[error("unknown backup format {0}")]
    UnknownFormat(String),
    #[error("{0} is missing from the backup file")]
    MissingPart(String),
    #[error("{0} does not match its checksum; the backup file is damaged")]
    Tampered(String),
    #[error("{0} is bigger than the backup file allows")]
    TooBig(String),
    #[error("the backup lists {0} twice")]
    Duplicate(String),
    #[error("the backup lists a file name that is not a plain name: {0:?}")]
    BadName(String),
}

/// `backup.json` as it is on disk: the meta, then `parts`.
#[derive(Serialize, Deserialize)]
struct Listing {
    #[serde(flatten)]
    meta: BundleMeta,
    parts: Vec<ListedPart>,
}

#[derive(Serialize, Deserialize)]
struct ListedPart {
    file: String,
    what: What,
    addr: Value,
    size: u64,
    sha256: String,
    complete: bool,
}

/// `hex(n)` of `bytes.js`: `0x` and 8 upper-case digits.
fn hex_addr(a: u32) -> String {
    format!("0x{a:08X}")
}

/// `Number(p.addr)`: a `0x..` string, a decimal string or a number.
fn parse_addr(v: &Value) -> Option<u32> {
    match v {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            Some(h) => u32::from_str_radix(h, 16).ok(),
            None => s.parse().ok(),
        },
        _ => None,
    }
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write as _;
    b.iter()
        .fold(String::with_capacity(b.len() * 2), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ`, the shape `Date.toISOString()` gives.
pub fn now_iso() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    iso_from_unix_ms(d.as_millis() as i64)
}

fn iso_from_unix_ms(ms: i64) -> String {
    let (secs, milli) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil from days (Howard Hinnant)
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
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{milli:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn readme(meta: &BundleMeta, parts: &[(&Part, String)]) -> String {
    let name = if meta.radio.name.is_empty() {
        &meta.radio.model
    } else {
        &meta.radio.name
    };
    let mut lines = vec![format!("RadioFoundry backup of a {name}, {}", meta.created)];
    if let Some(uid) = &meta.radio.chip {
        lines.push(format!("Chip UID {uid}"));
    }
    lines.push(format!(
        "Firmware when the backup was taken: {}",
        describe_firmware(&meta.firmware_now)
    ));
    lines.extend([
        String::new(),
        "Keep this file. The RadioFoundry radio programming utility (Restore) can restore the radio from it.".into(),
        "It contains your radio's calibration and codeplug. Do not share it.".into(),
        String::new(),
    ]);
    for (p, sha) in parts {
        let incomplete = if p.complete { "" } else { " (incomplete read)" };
        lines.push(format!(
            "{}: {} at {}, {} bytes{incomplete}, sha256 {sha}",
            p.file,
            p.what.as_str(),
            hex_addr(p.addr),
            p.data.len()
        ));
    }
    lines.join("\n") + "\n"
}

/// `describeFirmware` of `backup.js`.
fn describe_firmware(f: &Value) -> String {
    let s = |k: &str| f.get(k).and_then(Value::as_str);
    match f.get("kind").and_then(Value::as_str) {
        Some("rfoundry") | Some("odr") => format!(
            "RadioFoundry {} (codec {})",
            s("git").unwrap_or(""),
            s("codec").unwrap_or("?")
        )
        .replace("RadioFoundry  (", "RadioFoundry ("),
        Some("stock") => format!("stock {}", s("version").unwrap_or("(version unknown)")),
        _ => "unknown".to_owned(),
    }
}

/// Build the zip in memory. Entries in the order of `makeBundle`: `backup.json`, `README.txt`, the parts.
fn build_zip(b: &Bundle) -> io::Result<Vec<u8>> {
    let mut seen = std::collections::HashSet::new();
    for p in &b.parts {
        if p.file.is_empty()
            || p.file.contains(['/', '\\'])
            || p.file.contains("..")
            || p.file == "backup.json"
            || p.file == "README.txt"
            || !seen.insert(&p.file)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("bad or duplicate part file name {:?}", p.file),
            ));
        }
    }
    let mut whats = std::collections::HashSet::new();
    if let Some(p) = b.parts.iter().find(|p| !whats.insert(p.what.as_str())) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("two parts are {}", p.what.as_str()),
        ));
    }
    let shas: Vec<(&Part, String)> = b.parts.iter().map(|p| (p, p.sha256())).collect();
    let listing = Listing {
        meta: BundleMeta {
            format: FORMAT.to_owned(),
            ..b.meta.clone()
        },
        parts: shas
            .iter()
            .map(|(p, sha)| ListedPart {
                file: p.file.clone(),
                what: p.what.clone(),
                addr: Value::String(hex_addr(p.addr)),
                size: p.data.len() as u64,
                sha256: sha.clone(),
                complete: p.complete,
            })
            .collect(),
    };
    // JSON.stringify(doc, null, 1): one space per level
    let mut json = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
    listing
        .serialize(&mut serde_json::Serializer::with_formatter(&mut json, fmt))
        .map_err(io::Error::other)?;

    let mut z = ZipWriter::new(io::Cursor::new(Vec::new()));
    // Deflate when it helps and the file is over 256 bytes, as `zip.js` does
    let mut add = |name: &str, data: &[u8]| -> io::Result<()> {
        let method = if data.len() > 256 {
            CompressionMethod::Deflated
        } else {
            CompressionMethod::Stored
        };
        let opts = SimpleFileOptions::default()
            .compression_method(method)
            .large_file(false);
        z.start_file(name, opts).map_err(io::Error::other)?;
        z.write_all(data)
    };
    add("backup.json", &json)?;
    add("README.txt", readme(&b.meta, &shas).as_bytes())?;
    for p in &b.parts {
        add(&p.file, &p.data)?;
    }
    Ok(z.finish().map_err(io::Error::other)?.into_inner())
}

/// Write the bundle to `path`: refuses an existing path, mode 0600 on unix, written to `PATH.partial` and then
/// linked into place so a racing writer cannot be overwritten. A failure leaves nothing behind.
pub fn write_bundle(path: &Path, b: &Bundle) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists; a backup is never overwritten", path.display()),
        ));
    }
    let bytes = build_zip(b)?;
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    // a PATH.partial that is already there is not ours: fail on it and leave it alone
    let mut f = o.open(&partial)?;
    let result = (|| {
        f.write_all(&bytes)?;
        f.sync_all()?;
        // hard_link fails if `path` appeared meanwhile; rename would silently replace it, so a filesystem
        // without hard links is refused rather than trusted with the pre-check alone
        match fs::hard_link(&partial, path) {
            Ok(()) => fs::remove_file(&partial),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
            Err(e) => Err(io::Error::new(
                e.kind(),
                format!(
                    "cannot place {} without risking an overwrite (hard link failed: {e})",
                    path.display()
                ),
            )),
        }
    })();
    drop(f);
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

/// Read a bundle back (`openBundle`): every listed file must be present and match its SHA-256.
pub fn open_bundle(path: &Path) -> Result<Bundle, BundleError> {
    open_limited(path, MAX_FILE, MAX_TOTAL)
}

fn open_limited(path: &Path, max_file: u64, max_total: u64) -> Result<Bundle, BundleError> {
    let bad = |e: &dyn std::fmt::Display| BundleError::NotABundle(e.to_string());
    let mut zip =
        ZipArchive::new(io::BufReader::new(fs::File::open(path)?)).map_err(|e| bad(&e))?;
    // name -> index
    let names: HashMap<String, usize> = (0..zip.len())
        .filter_map(|i| zip.name_for_index(i).map(|n| (n.to_owned(), i)))
        .collect();
    let top =
        bundle_folder(&names).ok_or_else(|| BundleError::NotABundle("no backup.json".into()))?;
    let mut total = 0u64;
    let mut read = |name: &str| -> Result<Option<Vec<u8>>, BundleError> {
        let Some(&i) = names.get(name) else {
            return Ok(None);
        };
        let f = zip.by_index(i).map_err(|e| bad(&e))?;
        let mut out = Vec::new();
        f.take(max_file + 1)
            .read_to_end(&mut out)
            .map_err(|e| bad(&e))?; // the zip crate checks the CRC at the end
        total += out.len() as u64;
        if out.len() as u64 > max_file || total > max_total {
            return Err(BundleError::TooBig(name.to_owned()));
        }
        Ok(Some(out))
    };
    let doc = read(&format!("{top}backup.json"))?
        .ok_or_else(|| BundleError::NotABundle("no backup.json".into()))?;
    let listing: Listing =
        serde_json::from_slice(&doc).map_err(|e| bad(&format_args!("backup.json: {e}")))?;
    let format = listing.meta.format.clone();
    if format != FORMAT && format != LEGACY_FORMAT {
        return Err(BundleError::UnknownFormat(format));
    }
    let mut meta = listing.meta;
    meta.format = format;
    for fw in std::iter::once(&mut meta.firmware_now).chain(meta.firmware_before.as_mut()) {
        if fw.get("kind").and_then(Value::as_str) == Some("odr") {
            fw["kind"] = Value::String("rfoundry".into());
        }
    }
    let mut parts: Vec<Part> = Vec::new();
    let mut files = std::collections::HashSet::new();
    let mut whats = std::collections::HashSet::new();
    // names first: no lookup of a path outside the bundle's own folder, and nothing is inflated twice
    for p in &listing.parts {
        if p.file.is_empty() || p.file.contains(['/', '\\']) || p.file.contains("..") {
            return Err(BundleError::BadName(p.file.clone()));
        }
        if !files.insert(p.file.as_str()) {
            return Err(BundleError::Duplicate(p.file.clone()));
        }
        if !whats.insert(p.what.as_str().to_owned()) {
            return Err(BundleError::Duplicate(p.what.as_str().to_owned()));
        }
    }
    for p in listing.parts {
        let data = read(&format!("{top}{}", p.file))?
            .ok_or_else(|| BundleError::MissingPart(p.file.clone()))?;
        if hex(&Sha256::digest(&data)) != p.sha256.to_ascii_lowercase()
            || data.len() as u64 != p.size
        {
            return Err(BundleError::Tampered(p.file));
        }
        let addr =
            parse_addr(&p.addr).ok_or_else(|| bad(&format_args!("{}: bad address", p.file)))?;
        parts.push(Part {
            file: p.file,
            what: p.what,
            addr,
            complete: p.complete,
            data,
        });
    }
    Ok(Bundle { meta, parts })
}

/// `bundleFolder` of `backup.js`: where `backup.json` is, `""` at the top, `"name/"` for a backup zipped inside a
/// folder (macOS Compress), `None` when there is none or several.
fn bundle_folder(names: &HashMap<String, usize>) -> Option<String> {
    if names.contains_key("backup.json") {
        return Some(String::new());
    }
    let mut found = names
        .keys()
        .filter(|k| !k.starts_with("__MACOSX/") && k.ends_with("/backup.json"));
    let one = found.next()?;
    found
        .next()
        .is_none()
        .then(|| one[..one.len() - "backup.json".len()].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn total_inflated_size_is_capped() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("b.zip");
        let part = |n: &str, w: What| Part {
            file: n.into(),
            what: w,
            addr: 0,
            complete: true,
            data: vec![7; 1000],
        };
        let meta = BundleMeta::new(Radio::default(), serde_json::json!({}));
        let b = Bundle::new(
            meta,
            vec![part("a.bin", What::Progmem), part("b.bin", What::Data)],
        );
        write_bundle(&p, &b).unwrap();
        assert!(open_limited(&p, 5000, 1_000_000).is_ok());
        // each file is within the per-file cap, the two together are not within the total
        assert!(matches!(
            open_limited(&p, 5000, 2000),
            Err(BundleError::TooBig(_))
        ));
        assert!(matches!(
            open_limited(&p, 500, 1_000_000),
            Err(BundleError::TooBig(_))
        ));
    }

    #[test]
    fn iso_matches_to_iso_string() {
        assert_eq!(
            iso_from_unix_ms(1_796_207_400_000),
            "2026-12-02T10:30:00.000Z"
        );
        assert_eq!(iso_from_unix_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            iso_from_unix_ms(951_782_400_123),
            "2000-02-29T00:00:00.123Z"
        );
    }
}
