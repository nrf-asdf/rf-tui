//! What a write or a restore sends: the sectors whose CRC differs from the radio's, in the order they go.
//!
//! **Write** ([`plan_write`]): the image padded with 0xFF to whole sectors at the application base, as `c7000.js`
//! `target` builds it in keep mode (the codec slot's sectors and everything past the image stay as the radio has them),
//! only if the radio's codec slot passes `parse_slot` (stage 6 keeps the codec, never writes one). **Restore**
//! ([`plan_restore`]): the application area and the slot from a whole `program-memory.bin`, exactly (`c7000.js`
//! `restoreTarget`); the bootloader is never in a plan.
//!
//! **Order**: ascending, the first application sector (0x0300C000) last (`stub.js` `writeProgram`: "the first sector
//! of the application last, so the radio only has a start address when everything else is in place").
//!
//! **Not erased first** (design 5.6, the builder's call). The STM32 radios' stubs erase the application's first
//! sector before anything else, so a cut leaves an application their bootloader sees as invalid and refuses to start
//! (`docs/spec/stub-stm32f4.md:273`, `docs/spec/codec-placement.md:174`). That interlock rests on a bootloader that
//! checks what it starts. The DM-32's does not: the ROM jumps to the Baofeng bootloader, which starts the application
//! at 0x0300C000 "directly with code" (`docs/spec/hardware-dm32.md:69-71`; the image carries no checksum and no length
//! field, `:1364`), and nothing in the tree says what it does with an erased (0xFF) first sector. An erased start would
//! trade one unknown (old code jumping into a half-new image) for another (0xFF executed as code), and recovery is the
//! same either way: the boot ROM's serial window comes before the bootloader at every power-on (`hardware-dm32.md:69`,
//! 13.3), whatever the application area holds. Not shown safe, so not adopted: this is the web flasher's C7000 order
//! (`stub.js:807-809`, `:828`).

use sha2::{Digest, Sha256};

use crate::bundle::{Bundle, What};
use crate::image::{CheckedImage, git_of_image};
use crate::map;
use crate::slot::{SlotError, parse_slot};
use crate::stub::{SECTOR, SectorSum};
use dm32_proto::lz4::crc32;

/// The application's first byte as a program flash offset (what the stub takes): 0xC000.
pub const APP_OFF: u32 = map::BOOT_LEN;
/// The codec slot's first byte as a program flash offset: 0xE8000.
pub const SLOT_OFF: u32 = map::SLOT_BASE - map::PROG_BASE;
/// The program flash's length: 1 MB.
pub const PROG_LEN: u32 = map::PROG_END - map::PROG_BASE;
/// The string the DM-32's Baofeng bootloader carries in its first 48 KB (`registry.json` "dm32" `loader_id`,
/// `c7000.js` `bootloaderModel`).
pub const BOOTLOADER_ID: &[u8] = b"BFUV32-V2";

/// Seconds a sector's WRITE takes, for the estimate: 4096 + 14 bytes at 115200 baud (10 bits a byte, 0.357 s), a 4 KB
/// erase (about 50 ms) and 16 page programs (about 0.7 ms each), GD25Q80 typical figures; plus the read-back. An
/// estimate, not a measurement on a DM-32.
const SECS_PER_SECTOR: f64 = 0.42;
/// Seconds a SUMS window of 16 sectors takes (the check before and the verify after).
const SECS_PER_WINDOW: f64 = 0.06;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanKind {
    /// A firmware image over the application area, the codec slot kept.
    Write,
    /// A backup's application area and slot put back.
    Restore,
}

impl PlanKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PlanKind::Write => "write",
            PlanKind::Restore => "restore",
        }
    }
}

/// A plan: what the radio should hold from [`WritePlan::base`] (whole sectors) and the sectors to send to get there.
#[derive(Debug, Clone, PartialEq)]
pub struct WritePlan {
    pub kind: PlanKind,
    /// Program flash offset of `target`'s first byte (always [`APP_OFF`]).
    pub base: u32,
    /// What the radio holds from `base` once the plan has run: whole sectors.
    pub target: Vec<u8>,
    /// Program flash offsets of the sectors to write, in the order they go (ascending, [`APP_OFF`] last).
    pub sectors: Vec<u32>,
    pub bytes: usize,
    /// The write's estimated time on the wire and in the flash (not the backup's or the restart's).
    pub est_secs: f64,
    /// SHA-256 over the plan ([`WritePlan::hash`]'s rule in [`hash_of`]): what `--expect-plan` compares.
    pub hash: String,
    /// SHA-256 of `target`.
    pub target_sha256: String,
    /// What VERSION's `git=` should say after a restart, read from the bytes written ([`git_of_image`]); `None`: the
    /// identity can't be checked.
    pub git: Option<String>,
}

impl WritePlan {
    /// The sector at program flash offset `off` as the plan wants it.
    pub fn sector(&self, off: u32) -> &[u8; SECTOR] {
        let i = (off - self.base) as usize;
        self.target[i..i + SECTOR]
            .try_into()
            .expect("a sector inside the target")
    }

    /// Sectors the target covers (written or not).
    pub fn span(&self) -> usize {
        self.target.len() / SECTOR
    }

    pub fn is_empty(&self) -> bool {
        self.sectors.is_empty()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error(
        "the radio's codec slot is not valid ({0}): writing this image would leave the radio without DMR voice, and \
         this stage only keeps a codec (writing one comes with the stock-firmware paths): nothing was written"
    )]
    Slot(SlotError),
    #[error(
        "the radio's sector sums cover {got} sectors, the plan {want}: not planning on a partial read"
    )]
    Sums { want: usize, got: usize },
    #[error("the backup has no program memory (program-memory.bin): there is nothing to restore")]
    NoProgmem,
    #[error(
        "the backup's program memory is {len} bytes, not the whole 1 MB, or is marked incomplete: not a whole program \
         memory backup"
    )]
    NotWholeProgmem { len: usize },
}

/// The image at the application base, padded with 0xFF to whole sectors (`c7000.js` `target`, keep mode).
pub fn target_of_image(image: &CheckedImage) -> Vec<u8> {
    let mut t = image.bytes.clone();
    t.resize(image.bytes.len().div_ceil(SECTOR) * SECTOR, 0xFF);
    t
}

/// The write plan for `image`: `have` is the radio's sums over the target's sectors from [`APP_OFF`], `slot` the
/// radio's codec slot as read (from 0x030E8000), which must pass `parse_slot` (it is kept, never written).
pub fn plan_write(
    uid: Option<[u32; 3]>,
    have: &[SectorSum],
    image: &CheckedImage,
    slot: &[u8],
) -> Result<WritePlan, PlanError> {
    parse_slot(slot).map_err(PlanError::Slot)?;
    let target = target_of_image(image);
    build(PlanKind::Write, uid, target, have, image.git.clone())
}

/// The application area and slot of a whole program memory backup (`c7000.js` `restoreTarget`).
pub fn restore_target(bundle: &Bundle) -> Result<&[u8], PlanError> {
    let p = bundle.part(&What::Progmem).ok_or(PlanError::NoProgmem)?;
    if p.data.len() != PROG_LEN as usize || !p.complete || p.addr != map::PROG_BASE {
        return Err(PlanError::NotWholeProgmem { len: p.data.len() });
    }
    Ok(&p.data[APP_OFF as usize..])
}

/// The restore plan for `bundle`: `have` is the radio's sums over 0xC000..0x100000 (244 sectors). The identity is
/// the git string in the restored application area, when one is found there and agrees with itself.
pub fn plan_restore(
    uid: Option<[u32; 3]>,
    bundle: &Bundle,
    have: &[SectorSum],
) -> Result<WritePlan, PlanError> {
    let target = restore_target(bundle)?.to_vec();
    let git = git_of_image(&target[..(SLOT_OFF - APP_OFF) as usize]);
    build(PlanKind::Restore, uid, target, have, git)
}

/// The marks an open-firmware application carries (`c7000.js` `analyze`: `RFOUNDRY_MARK`, `LEGACY_MARK`).
pub const OPEN_FIRMWARE_MARKS: [&[u8]; 2] = [b"RadioFoundry", b"OpenDigitalRadio"];

/// Whether a whole program memory's application area (0x0300C000 up to the codec slot) is open firmware: it carries
/// one of [`OPEN_FIRMWARE_MARKS`] (`c7000.js` `analyze`'s "rfoundry"). Anything else is stock, empty or unknown.
pub fn runs_open_firmware(progmem: &[u8]) -> bool {
    let app = &progmem[APP_OFF as usize..(SLOT_OFF as usize).min(progmem.len())];
    OPEN_FIRMWARE_MARKS
        .iter()
        .any(|m| app.windows(m.len()).any(|w| w == *m))
}

/// Which radio a program memory's bootloader says it is, by its ID string in the first 48 KB: the DM-32's board id, or
/// `None` (`c7000.js` `bootloaderModel`).
pub fn bootloader_model(progmem: &[u8]) -> Option<&'static str> {
    let head = &progmem[..progmem.len().min(APP_OFF as usize)];
    head.windows(BOOTLOADER_ID.len())
        .any(|w| w == BOOTLOADER_ID)
        .then_some(map::BOARD_ID)
}

fn build(
    kind: PlanKind,
    uid: Option<[u32; 3]>,
    target: Vec<u8>,
    have: &[SectorSum],
    git: Option<String>,
) -> Result<WritePlan, PlanError> {
    let span = target.len() / SECTOR;
    if have.len() != span {
        return Err(PlanError::Sums {
            want: span,
            got: have.len(),
        });
    }
    let base = APP_OFF;
    let differing: Vec<u32> = target
        .chunks(SECTOR)
        .zip(have)
        .enumerate()
        .filter(|(_, (want, h))| crc32(want) != h.crc)
        .map(|(i, _)| base + (i * SECTOR) as u32)
        .collect();
    let sectors = order(differing);
    let target_sha256 = hex(&Sha256::digest(&target));
    let hash = hash_of(kind, uid, base, &target_sha256, &sectors);
    let windows = span.div_ceil(crate::stub::WINDOW);
    Ok(WritePlan {
        kind,
        base,
        bytes: sectors.len() * SECTOR,
        est_secs: sectors.len() as f64 * SECS_PER_SECTOR + 2.0 * windows as f64 * SECS_PER_WINDOW,
        hash,
        target_sha256,
        target,
        sectors,
        git,
    })
}

/// Ascending, the first application sector last.
fn order(mut differing: Vec<u32>) -> Vec<u32> {
    differing.sort_unstable();
    if let Some(i) = differing.iter().position(|&a| a == APP_OFF) {
        differing.remove(i);
        differing.push(APP_OFF);
    }
    differing
}

/// The plan's hash: SHA-256 over `dm32-tui flash plan v1\n`, the kind (`write` / `restore`) and a newline, the chip
/// UID (`U` and its three u32 LE, or `N` when the connection knows none: the boot ROM path), the base (u32 LE), the
/// target's SHA-256 (32 bytes), then each sector to write in order (u32 LE). As stage 4's `plan_hash`, the UID binds a
/// dry run's hash to its radio: `--expect-plan` from radio A never approves the same write on radio B, and a boot ROM
/// run (no UID) needs a dry run of its own.
pub fn hash_of(
    kind: PlanKind,
    uid: Option<[u32; 3]>,
    base: u32,
    target_sha256: &str,
    sectors: &[u32],
) -> String {
    let mut h = Sha256::new();
    h.update(b"dm32-tui flash plan v1\n");
    h.update(kind.as_str().as_bytes());
    h.update(b"\n");
    match uid {
        Some(u) => {
            h.update(b"U");
            for w in u {
                h.update(w.to_le_bytes());
            }
        }
        None => h.update(b"N"),
    }
    h.update(base.to_le_bytes());
    h.update(unhex(target_sha256));
    for s in sectors {
        h.update(s.to_le_bytes());
    }
    hex(&h.finalize())
}

pub(crate) fn hex(b: &[u8]) -> String {
    use std::fmt::Write as _;
    b.iter()
        .fold(String::with_capacity(b.len() * 2), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .filter_map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok())
        .collect()
}
