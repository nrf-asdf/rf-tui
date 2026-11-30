//! Flat codeplug image (port of image.js): file offset = STM32 wire address, EEPROM image at 0,
//! flash image at +0x20000. The DM-32UV adds [`DM32_PHYS_BASE`] on the wire only.

pub const CODEPLUG_SPAN: usize = 0x120000;
pub const FLASH_IMAGE_BASE: usize = 0x20000;
pub const DM32_PHYS_BASE: u32 = 0x700000;

/// Half-open file-offset ranges the editor reads: qdmr's ranges plus the settings area,
/// in address order (image.js EDITOR_REGIONS).
pub const EDITOR_REGIONS: [(usize, usize); 5] = [
    (0x80, 0x6060),
    (0x7500, 0xB000),
    (0xE000, 0xF000),
    (0x20000, 0x211A0),
    (0x9B000, 0xAEE60),
];

/// Half-open file-offset ranges inside [`EDITOR_REGIONS`] that a write never touches (transport.js `KEEP_OUT`): the
/// radio's settings block starts there (open-firmware-cps.md 7.1). The one definition: the stage 4 planner masks it
/// and `dm32_proto::guard::WriteGuard` refuses it independently.
pub const KEEP_OUT: [(usize, usize); 1] = [(0x604B, 0x6060)];

/// `Debug` is a summary (length, settings-area state and entry count), never the bytes: an image holds the
/// radio's secrets (traffic keys, system secrets, DMR Basic Privacy keys) as stored.
#[derive(Clone, PartialEq, Eq)]
pub struct Image(Vec<u8>);

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::kv::{KV_ADDR, KV_SIZE, parse_area};
        match self.0.get(KV_ADDR..KV_ADDR + KV_SIZE) {
            Some(s) => {
                let a = parse_area(s.try_into().expect("a sector"));
                write!(
                    f,
                    "Image {{ {} bytes, settings area {:?}, {} entries }}",
                    self.0.len(),
                    a.state,
                    a.entries.len()
                )
            }
            None => write!(f, "Image {{ {} bytes, no settings area }}", self.0.len()),
        }
    }
}

impl Image {
    /// Pad with 0xFF up to [`CODEPLUG_SPAN`]; longer input is kept whole (image.js
    /// `CodeplugImage.from` grows for a large ID DB).
    pub fn from_bytes(b: &[u8]) -> Image {
        let mut v = vec![0xFF; b.len().max(CODEPLUG_SPAN)];
        v[..b.len()].copy_from_slice(b);
        Image(v)
    }

    /// An empty codeplug (image.js:46-56): erased flash with the in-use bitmaps, zone area and
    /// list counts zeroed.
    pub fn blank() -> Image {
        let mut b = vec![0xFF; CODEPLUG_SPAN];
        b[0x3780..0x3790].fill(0);
        for bank in 1..8 {
            let a = FLASH_IMAGE_BASE + 0x7B1B0 + (bank - 1) * 0x1C10;
            b[a..a + 16].fill(0);
        }
        b[0x8010..0x8030 + 68 * 0xB0].fill(0);
        let l = FLASH_IMAGE_BASE + 0x8D620;
        b[l..l + 76].fill(0);
        Image(b)
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}
