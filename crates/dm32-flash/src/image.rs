//! A firmware image and its release manifest, checked before anything is sent to a radio.
//!
//! Three sets of rules, all of them:
//! - the release manifest (`rfoundry-release/1`): `tools/rfoundry/rfoundry/manifest.py` `verify`, which the web
//!   flasher's `site/static/js/flasher/manifest.js:34-60` ports (format, board, size, SHA-256, the ranges adding up
//!   to the image, one range at the application base, inside the application flash, clear of the bootloader and the
//!   codec slot unless the codec is included, codec profile `dm32-049`);
//! - the image refusals of `c7000.js` `target` (`c7000.js:257-261`: larger than the room before the codec slot,
//!   first word 0, first 64 bytes all one value) and the stock firmware magics (`manifest.js:41` "OutSecurityBin",
//!   and the DM-32's own "BFUV32-V2" file header, `tools/hrc7000_codec.py:35`);
//! - the image must carry one of the DM-32's board names as a C string (`stub/stubtool.py:621-632`
//!   `image_board_check`, which the web flasher lacks; stricter here: an image without the RadioFoundry mark is
//!   judged too).
//!
//! With no manifest, one is built from the image as `manifest.js` `forDevBuild` does, and labelled "no manifest".

use crate::map;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const FORMAT: &str = "rfoundry-release/1";
/// Manifests written before the project was renamed: the same layout.
pub const LEGACY_FORMATS: [&str; 1] = ["odr-release/1"];
/// The stock firmware files' magics: Baofeng's DM-32 updater file, and the one `manifest.js` refuses.
pub const STOCK_MAGICS: [&[u8]; 2] = [b"BFUV32-V2", b"OutSecurityBin"];

/// A number as a manifest writes it: JSON number, or a string `int(v, 0)` reads ("0x0300C000", "12288").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Num {
    Int(i64),
    Text(String),
}

impl Num {
    pub fn value(&self) -> Option<i64> {
        match self {
            Num::Int(n) => Some(*n),
            Num::Text(s) => {
                let t = s.trim();
                let (neg, t) = match t.strip_prefix('-') {
                    Some(r) => (true, r),
                    None => (false, t),
                };
                let lower = t.to_ascii_lowercase();
                let v = if let Some(h) = lower.strip_prefix("0x") {
                    i64::from_str_radix(&h.replace('_', ""), 16).ok()
                } else if let Some(o) = lower.strip_prefix("0o") {
                    i64::from_str_radix(&o.replace('_', ""), 8).ok()
                } else if let Some(b) = lower.strip_prefix("0b") {
                    i64::from_str_radix(&b.replace('_', ""), 2).ok()
                } else {
                    lower.parse::<i64>().ok()
                }?;
                Some(if neg { -v } else { v })
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestImage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Num>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRange {
    pub addr: Num,
    pub size: Num,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestWindow {
    pub addr: Num,
    pub size: Num,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestCodec {
    #[serde(default)]
    pub included: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sectors: Option<Vec<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<Vec<ManifestWindow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_supported: Option<bool>,
}

/// A release manifest (`rfoundry-release/1`, `docs/dev/release.md`; the layout `manifest.py` `generate` writes).
/// Fields a check needs are read leniently (missing is a refusal, not a parse error), as `verify` does.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_full: Option<String>,
    #[serde(default)]
    pub image: ManifestImage,
    #[serde(default)]
    pub ranges: Vec<ManifestRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sectors: Option<Vec<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<ManifestCodec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dev_build: bool,
    /// The release's build variant (e.g. `"full"`), matched against the radio's preset when a release is picked.
    /// Absent in older or custom manifests; no check reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

/// Where a checked image's manifest came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ManifestSource {
    /// Given with the image, and checked against it.
    Supplied,
    /// None was given: built from the image (`forDevBuild`).
    Built,
}

impl ManifestSource {
    /// How the manifest is labelled wherever it is shown.
    pub fn label(self) -> &'static str {
        match self {
            ManifestSource::Supplied => "manifest",
            ManifestSource::Built => "no manifest",
        }
    }
}

/// An image that passed every check, with its manifest and the git string found in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedImage {
    pub bytes: Vec<u8>,
    pub manifest: Manifest,
    pub manifest_source: ManifestSource,
    /// What the radio's VERSION will say as `git=` once it runs this image ([`git_of_image`]); None: not found, so
    /// the image's identity cannot be checked after a write.
    pub git: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImageError {
    // the image itself
    #[error("the file is empty or too short to be a firmware image")]
    Degenerate,
    #[error("the image is {0} bytes; the DM-32's application area holds at most {max} (it would run into the codec slot)", max = map::MAX_IMAGE)]
    TooLarge(usize),
    #[error("this file is not a firmware image (its first word is 0)")]
    FirstWordZero,
    #[error("this file is not a firmware image (its first 64 bytes are all one value)")]
    ConstantHead,
    #[error("this is a stock firmware file, not a RadioFoundry image")]
    StockFirmware,
    #[error("this image is not for the DM-32UV: it is for {}", if others.is_empty() { "another radio".to_string() } else { format!("the {}", others.join(", ")) })]
    NotForDm32 { others: Vec<String> },
    // its manifest
    #[error("unknown manifest format {0:?} (rf-tui reads {FORMAT})")]
    ManifestFormat(String),
    #[error("unknown radio {0:?} in the manifest")]
    UnknownBoard(String),
    #[error(
        "this image is for the {name}, but the radio is a {}: refusing",
        map::BOARD_NAME
    )]
    OtherBoard { id: String, name: String },
    #[error("the image is {image} bytes, the manifest says {manifest}")]
    SizeMismatch { image: usize, manifest: String },
    #[error(
        "the image's SHA-256 is {got}, the manifest says {want}: the files are damaged or don't belong together"
    )]
    Sha256Mismatch { got: String, want: String },
    #[error("the manifest's ranges don't add up to the image size")]
    RangesSum,
    #[error("the manifest lists {0} flash ranges; a release image is one, the application")]
    RangeCount(usize),
    #[error("the first range starts at 0x{0:08X}, not at the application base 0x{base:08X}", base = map::APP_BASE)]
    NotAtAppBase(u64),
    #[error("range 0x{addr:08X}+0x{size:X} is outside the application flash")]
    OutsideApp { addr: u64, size: u64 },
    #[error("range 0x{addr:08X}+0x{size:X} overlaps the bootloader")]
    OverlapsBootloader { addr: u64, size: u64 },
    #[error("range 0x{addr:08X}+0x{size:X} reaches into the codec slot (sector 1)")]
    ReachesCodec { addr: u64, size: u64 },
    #[error("the image expects codec profile {0}; rf-tui knows {p} for the DM-32UV", p = map::CODEC_PROFILE)]
    CodecProfile(String),
    #[error("the manifest's {0} is not a number")]
    BadNumber(&'static str),
}

fn hex_lower(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Check an image, and its manifest when there is one, before anything is sent. The image's own refusals come
/// first, then the manifest's (or, with none, a manifest built from the image, which passes the same checks).
pub fn check_image(bytes: &[u8], manifest: Option<&Manifest>) -> Result<CheckedImage, ImageError> {
    if bytes.len() < 4 {
        return Err(ImageError::Degenerate);
    }
    if STOCK_MAGICS.iter().any(|m| bytes.starts_with(m)) {
        return Err(ImageError::StockFirmware);
    }
    if bytes.len() > map::MAX_IMAGE as usize {
        return Err(ImageError::TooLarge(bytes.len()));
    }
    if bytes[..4] == [0; 4] {
        return Err(ImageError::FirstWordZero);
    }
    let head = &bytes[..bytes.len().min(64)];
    if head.iter().all(|&b| b == head[0]) {
        return Err(ImageError::ConstantHead);
    }
    board_check(bytes)?;
    let (manifest, manifest_source) = match manifest {
        Some(m) => (m.clone(), ManifestSource::Supplied),
        None => (dev_build_manifest(bytes), ManifestSource::Built),
    };
    verify_manifest(&manifest, bytes)?;
    Ok(CheckedImage {
        bytes: bytes.to_vec(),
        manifest,
        manifest_source,
        git: git_of_image(bytes),
    })
}

/// `stubtool.py` `image_board_check`: one of the DM-32's names as a C string, or the image is another radio's
/// (named when one of the other HR_C7000 boards' names is in it).
pub fn board_check(bytes: &[u8]) -> Result<(), ImageError> {
    let has = |name: &str| {
        let mut n = name.as_bytes().to_vec();
        n.push(0);
        bytes.windows(n.len()).any(|w| w == n.as_slice())
    };
    if map::DEBUGLINK_NAMES.iter().any(|n| has(n)) {
        return Ok(());
    }
    let others = map::OTHER_C7_BOARDS
        .iter()
        .filter(|(_, names)| names.iter().any(|n| has(n)))
        .map(|(model, _)| model.to_string())
        .collect();
    Err(ImageError::NotForDm32 { others })
}

/// `manifest.py` `verify(m, image, board_id="dm32")`, rule for rule and in its order.
pub fn verify_manifest(m: &Manifest, image: &[u8]) -> Result<(), ImageError> {
    let format = m.format.as_deref().unwrap_or("");
    if format != FORMAT && !LEGACY_FORMATS.contains(&format) {
        return Err(ImageError::ManifestFormat(format.to_string()));
    }
    let board = m.board.as_deref().unwrap_or("");
    if board != map::BOARD_ID {
        return Err(
            match map::OTHER_BOARDS.iter().find(|(id, _)| *id == board) {
                Some((id, name)) => ImageError::OtherBoard {
                    id: id.to_string(),
                    name: name.to_string(),
                },
                None => ImageError::UnknownBoard(board.to_string()),
            },
        );
    }
    let size = match &m.image.size {
        None => None,
        Some(n) => Some(n.value().ok_or(ImageError::BadNumber("image size"))?),
    };
    if size != Some(image.len() as i64) {
        return Err(ImageError::SizeMismatch {
            image: image.len(),
            manifest: size.map_or("nothing".into(), |s| s.to_string()),
        });
    }
    let got = hex_lower(&Sha256::digest(image));
    if m.image.sha256.as_deref() != Some(got.as_str()) {
        return Err(ImageError::Sha256Mismatch {
            got,
            want: m.image.sha256.clone().unwrap_or_default(),
        });
    }
    let mut ranges = Vec::with_capacity(m.ranges.len());
    for r in &m.ranges {
        let a = r
            .addr
            .value()
            .ok_or(ImageError::BadNumber("range address"))?;
        let n = r.size.value().ok_or(ImageError::BadNumber("range size"))?;
        ranges.push((a, n));
    }
    if ranges.is_empty() || ranges.iter().map(|r| r.1 as i128).sum::<i128>() != image.len() as i128
    {
        return Err(ImageError::RangesSum);
    }
    if ranges.len() != 1 {
        return Err(ImageError::RangeCount(ranges.len()));
    }
    let (addr, n) = ranges[0];
    if addr != map::APP_BASE as i64 {
        return Err(ImageError::NotAtAppBase(addr as u64));
    }
    let included = m.codec.as_ref().is_some_and(|c| c.included);
    check_range(addr as u64, n.max(0) as u64, included)?;
    if let Some(p) = m.codec.as_ref().and_then(|c| c.profile.as_deref())
        && !p.is_empty()
        && p != map::CODEC_PROFILE
    {
        return Err(ImageError::CodecProfile(p.to_string()));
    }
    Ok(())
}

/// One flash range against the board (`verify`'s loop): inside the application flash, clear of the bootloader, and
/// clear of the codec slot unless the manifest says the codec is included.
pub fn check_range(addr: u64, size: u64, codec_included: bool) -> Result<(), ImageError> {
    let end = addr + size;
    if addr < map::APP_BASE as u64 || end > map::PROG_END as u64 {
        return Err(ImageError::OutsideApp { addr, size });
    }
    if addr < (map::PROG_BASE + map::BOOT_LEN) as u64 && end > map::PROG_BASE as u64 {
        return Err(ImageError::OverlapsBootloader { addr, size });
    }
    // the DM-32 merges its codec rather than keeping one across a release (keep_codec_supported false): only a
    // range that overlaps the codec window itself conflicts (manifest.py codec_conflicts)
    if !codec_included && addr < map::SLOT_END as u64 && end > map::SLOT_BASE as u64 {
        return Err(ImageError::ReachesCodec { addr, size });
    }
    Ok(())
}

/// A manifest for an image that came without one: `manifest.js` `forDevBuild`.
pub fn dev_build_manifest(image: &[u8]) -> Manifest {
    Manifest {
        format: Some(FORMAT.into()),
        board: Some(map::BOARD_ID.into()),
        board_name: Some(map::BOARD_NAME.into()),
        version: Some("dev".into()),
        git: Some("unknown".into()),
        git_full: None,
        image: ManifestImage {
            file: Some("local".into()),
            size: Some(Num::Int(image.len() as i64)),
            sha256: Some(hex_lower(&Sha256::digest(image))),
        },
        ranges: vec![ManifestRange {
            addr: Num::Text(format!("0x{:08X}", map::APP_BASE)),
            size: Num::Int(image.len() as i64),
        }],
        sectors: None,
        codec: Some(ManifestCodec {
            included: false,
            profile: Some(map::CODEC_PROFILE.into()),
            sectors: None,
            windows: None,
            keep_supported: Some(false),
        }),
        features: Some(String::new()),
        toolchain: None,
        dev_build: true,
        variant: None,
    }
}

/// The string the radio's VERSION reports as `git=` once it runs this image, read from the image itself, or None.
///
/// How the build embeds it: VERSION's `git=` is the macro `RFOUNDRY_GIT` (`core/debuglink/debuglink.c:233`), which
/// the Makefile sets to `RFOUNDRY_VERSION`, the commit's 8-digit short hash with `-dirty` for a modified tree
/// (`Makefile:254-262`, passed at `Makefile:416`), or `unknown` without git. That bare literal has nothing around it
/// to find it by (and the linker merges it into the tail of a longer string), so it is read where the same macro is
/// pasted next to fixed text:
/// - `core/hostlink/hostlink.c:198` `" " RFOUNDRY_GIT` (the MMDVM description, with `CONFIG_HOTSPOT`): `\0 <git>\0`;
/// - `core/net/aprsis.c:96` `"... vers RadioFoundry " RFOUNDRY_GIT` (`CONFIG_NET_APRSIS`), into which the linker can
///   merge the hostlink string: `vers RadioFoundry <git>\0`;
/// - `core/net/net_services.c:171` `"\nfirmware: " RFOUNDRY_GIT "\ndmr_id: "` (mDNS or TFTP):
///   `\nfirmware: <git>\ndmr_id: `.
///
/// A git string is 7 to 40 lower-case hex digits, optionally `-dirty`. Every place found must agree; none, or two
/// that disagree, gives None (the identity is then "not checked", never assumed). A build with none of those three
/// features carries no findable git string. Checked against a real DM-32 build in `tests/image.rs`
/// `real_build_checks_and_names_its_git` when the firmware tree is present.
pub fn git_of_image(bytes: &[u8]) -> Option<String> {
    const MARKS: [(&[u8], &[u8]); 3] = [
        (b"\0 ", b"\0"),
        (b"vers RadioFoundry ", b"\0"),
        (b"\nfirmware: ", b"\ndmr_id: "),
    ];
    let mut found: Option<&[u8]> = None;
    for (pre, post) in MARKS {
        let mut from = 0;
        while let Some(i) = find(&bytes[from..], pre) {
            let start = from + i + pre.len();
            from = from + i + 1;
            let Some(git) = git_at(&bytes[start..], post) else {
                continue;
            };
            match found {
                None => found = Some(git),
                Some(f) if f == git => {}
                Some(_) => return None,
            }
        }
    }
    found.map(|g| String::from_utf8_lossy(g).into_owned())
}

/// The git string at the start of `b`, if one is there and `post` follows it.
fn git_at<'a>(b: &'a [u8], post: &[u8]) -> Option<&'a [u8]> {
    let hex = b
        .iter()
        .take_while(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
        .count();
    if !(7..=40).contains(&hex) {
        return None;
    }
    let end = if b[hex..].starts_with(b"-dirty") {
        hex + 6
    } else {
        hex
    };
    b[end..].starts_with(post).then(|| &b[..end])
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The release manifests' `"variant"` (e.g. `"full"`): optional, absent in older or custom manifests, and not
    /// written back when absent.
    #[test]
    fn manifest_variant_parses() {
        let m: Manifest = serde_json::from_str(r#"{"variant":"full"}"#).unwrap();
        assert_eq!(m.variant.as_deref(), Some("full"));
        let m: Manifest = serde_json::from_str(r#"{"git":"144fc773"}"#).unwrap();
        assert_eq!(m.variant, None);
        let back = serde_json::to_string(&m).unwrap();
        assert!(!back.contains("variant"), "{back}");
        assert!(
            !serde_json::to_string(&dev_build_manifest(&[0u8; 16]))
                .unwrap()
                .contains("variant")
        );
    }
}
