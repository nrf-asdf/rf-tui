//! The DM-32UV's program flash, from the board record the firmware tree generates its tools from
//! (`tools/rfoundry/rfoundry/registry.json` "dm32", `stub/stubtool.py` APP_START/APP_END/SECTOR,
//! `tools/hrc7000_codec.py` BOARDS). `tests/image.rs` `map_matches_board_record` holds every value here to the
//! oracle's copy of that record.
//!
//! ```text
//! 0x03000000  bootloader (48 KB, never written)
//! 0x0300C000  application (at most 0xDC000 bytes)
//! 0x030E8000  codec slot (96 KB, kept)
//! 0x03100000  end of the 1 MB program flash
//! ```

/// The program flash's first byte (the board's `rom_base`).
pub const PROG_BASE: u32 = 0x0300_0000;
/// The bootloader's length: 0x03000000..0x0300C000 is the board's one protected range.
pub const BOOT_LEN: u32 = 0xC000;
/// Where the application starts (`app_base`).
pub const APP_BASE: u32 = PROG_BASE + BOOT_LEN;
/// The codec slot (`codec_slot`, the board's one codec window and its sector 1).
pub const SLOT_BASE: u32 = 0x030E_8000;
pub const SLOT_END: u32 = 0x0310_0000;
/// One past the program flash's last byte (`flash_end`): 1 MB.
pub const PROG_END: u32 = 0x0310_0000;
/// The unit the stub checksums, reads and writes.
pub const SECTOR: u32 = 4096;
/// The largest image: the application area up to the codec slot.
pub const MAX_IMAGE: u32 = SLOT_BASE - APP_BASE;

/// The board's id in release manifests.
pub const BOARD_ID: &str = "dm32";
/// Its name in manifests and messages.
pub const BOARD_NAME: &str = "Baofeng DM-32UV";
pub const MODEL: &str = "DM-32UV";
/// The names a RadioFoundry build for it carries (`board_t .name`, the debug link's `board=`), each as a C string.
pub const DEBUGLINK_NAMES: [&str; 3] = ["DM-32UV", "DM-32", "dm32"];
/// The codec profile a DM-32 release expects (`codec.id`).
pub const CODEC_PROFILE: &str = "dm32-049";
/// The RAM window the slot's code runs in (`codec_run`), and the modem SRAM window its tables go to
/// (`codec_tables`): [lo, hi).
pub const CODEC_RUN: [u32; 2] = [0x0004_3A00, 0x0005_8000];
pub const CODEC_TABLES: [u32; 2] = [0x1800_0E48, 0x1800_3E38];

/// The other boards the registry knows (id, name): a manifest for one of them is another radio's image, as
/// `manifest.py` `verify` tells it from a board it does not know at all.
pub const OTHER_BOARDS: [(&str, &str); 7] = [
    ("db25d", "Radioddity DB25-D PRO"),
    ("dm1701", "Baofeng DM-1701"),
    ("dm1801pro", "Baofeng DM-1801 Pro"),
    ("md380", "TYT MD-380"),
    ("md9600", "TYT MD-9600"),
    ("mduv380", "TYT MD-UV380"),
    ("rt10", "Retevis RT10"),
];

/// The other HR_C7000 boards `stubtool.py` knows (model, the names their builds carry), by board id: an image
/// carrying one of these names and none of ours is that radio's (`image_board_check`).
pub const OTHER_C7_BOARDS: [(&str, &[&str]); 3] = [
    ("DB25-D PRO", &["DB25-D", "DB25-D PRO", "db25d"]),
    ("DM-1801 Pro", &["DM-1801 Pro", "DM-1801Pro", "dm1801pro"]),
    ("RT10", &["RT10", "rt10"]),
];
