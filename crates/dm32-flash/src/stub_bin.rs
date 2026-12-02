//! The universal HR_C7000 RAM stub, embedded, and the checks made before it is sent.
//!
//! `stub/c7000-stub.bin` is the image between the `STUB UNIV` markers of the firmware tree's `stub/stubtool.py`
//! (`STUB_UNIV_B64`, zlib-compressed base64), extracted by `conformance/flash-stub.sh` from the commit
//! `UPSTREAM.lock` pins under `[radiofoundry]`; [`STUB_SHA256`] is the hash `stubtool.py` states for it
//! (`STUB_UNIV_SHA256`), and `tests/stub_frames.rs` holds the bytes to it. Licence and source: `NOTICE`.
//!
//! The image copies itself from wherever it was loaded to its run address, read from its parameter block (`UCFG` at
//! 0x80, `univ_layout`), so one image serves every way in: the boot ROM loads it at [`BOOT_ROM_LOAD`], a running
//! RadioFoundry at the span its STUB INFO reports. The tree names two spans for that (0x44000 in
//! `docs/spec/hardware-dm32.md` 17.2, 0x17000 in `stubtool.py`'s legacy table); dm32-flash takes the radio's INFO
//! answer as the truth and refuses an image that does not fit it ([`check_univ_load`]).

/// The image `stubtool.py` embeds as the universal stub (protocol 7: it has WRITE).
pub const STUB: &[u8] = include_bytes!("../stub/c7000-stub.bin");

/// `stubtool.py` `STUB_UNIV_SHA256`, copied in full: the embedded image must hash to it.
pub const STUB_SHA256: &str = "eae5b98615d67ba465061c84a5fb209a902333dc700671ce4ca69a05eb4aaee9";

/// The HR_C7000's main SRAM, [lo, hi) (`stubtool.py` / `stub.js` `SRAM`; hardware-dm32.md 2).
pub const SRAM: [u32; 2] = [0x0001_0000, 0x0005_8000];

/// Where the boot ROM path loads the stub and starts it (`stubtool.py` `LOAD_ADDR`; hardware-dm32.md 17.2: "the same
/// image is what the serial boot ROM loads at 0x10000").
pub const BOOT_ROM_LOAD: u32 = 0x0001_0000;

/// The parameter block's LED pins (u32 little endian each, red then green; `stubtool.py` `UCFG_LED`).
pub const UCFG_LED: usize = 0xA8;

/// [run, end) of a universal stub image, from its parameter block (`UCFG` at 0x80, layout 2 or later, block size at
/// least 0x40), or `None` for anything else (`stubtool.py` `univ_layout`).
pub fn univ_layout(image: &[u8]) -> Option<(u32, u32)> {
    if image.len() < 0xC0 || &image[0x80..0x84] != b"UCFG" {
        return None;
    }
    let u16le = |o: usize| u16::from_le_bytes([image[o], image[o + 1]]);
    let u32le = |o: usize| u32::from_le_bytes(image[o..o + 4].try_into().expect("4 bytes"));
    if u16le(0x84) < 2 || u16le(0x86) < 0x40 {
        return None;
    }
    Some((u32le(0xB8), u32le(0xBC)))
}

/// Why a stub image may not be loaded where it would go: nothing has been sent when one of these is returned.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FitError {
    #[error("this is not a universal stub image (no parameter block at offset 0x80)")]
    NotUniversal,
    #[error("the stub's RAM 0x{run:X}-0x{end:X} is not inside SRAM")]
    RunOutsideSram { run: u32, end: u32 },
    #[error("load address 0x{load:X}: the {len}-byte stub must land 4-byte aligned inside SRAM")]
    BadLoad { load: u32, len: usize },
    #[error(
        "the {len}-byte stub does not fit the 0x{lo:X}-0x{hi:X} the firmware offers (its STUB INFO span); nothing was \
         sent"
    )]
    OutsideWindow { len: usize, lo: u32, hi: u64 },
    #[error("loading the stub at 0x{load:X} overlaps its run address 0x{run:X}")]
    OverlapsRun { load: u32, run: u32 },
}

/// The checks `stubtool.py` `check_univ_load` (and `stub.js` `univFits`) make before the stub is sent: its run area
/// inside SRAM, the image 4-byte aligned inside SRAM and inside `window` = (base, size) when the firmware offers one,
/// and no overlap between the loaded copy and the copy its entry code makes at the run address. Returns [run, end).
pub fn check_univ_load(
    image: &[u8],
    load: u32,
    window: Option<(u32, u32)>,
) -> Result<(u32, u32), FitError> {
    let (run, end) = univ_layout(image).ok_or(FitError::NotUniversal)?;
    let n = image.len() as u64;
    let (run64, end64, load64) = (u64::from(run), u64::from(end), u64::from(load));
    let sram = (u64::from(SRAM[0]), u64::from(SRAM[1]));
    if !(sram.0 <= run64 && run64 + n <= end64 && end64 <= sram.1) {
        return Err(FitError::RunOutsideSram { run, end });
    }
    if !load.is_multiple_of(4) || load64 < sram.0 || load64 + n > sram.1 {
        return Err(FitError::BadLoad {
            load,
            len: image.len(),
        });
    }
    if let Some((base, size)) = window {
        let hi = u64::from(base) + u64::from(size);
        if load64 < u64::from(base) || load64 + n > hi {
            return Err(FitError::OutsideWindow {
                len: image.len(),
                lo: base,
                hi,
            });
        }
    }
    if load != run && load64 < run64 + n && run64 < load64 + n {
        return Err(FitError::OverlapsRun { load, run });
    }
    Ok((run, end))
}

/// The stub with `red` / `green` as its LED pins in the parameter block (`stubtool.py` `univ_for_board`): the stub
/// drives its LED pins from its first instruction, before CONFIG. The image as it is when it has no parameter block.
pub fn univ_for_board(image: &[u8], red: u8, green: u8) -> Vec<u8> {
    let mut out = image.to_vec();
    if univ_layout(image).is_some() {
        out[UCFG_LED..UCFG_LED + 4].copy_from_slice(&u32::from(red).to_le_bytes());
        out[UCFG_LED + 4..UCFG_LED + 8].copy_from_slice(&u32::from(green).to_le_bytes());
    }
    out
}
