//! The DM-32's 16 MiB SPI NOR data flash and its flash map (boards/dm32/board.c :249-265).
//!
//! NOR semantics: an erase sets a 4 KB sector to `FF`, a program can only clear bits (the new byte is `old & new`),
//! and the board's driver refuses to erase or program below `write_floor` (`hrc_flash_cfg_t.write_floor`).

/// `STORAGE_SECTOR` (core/storage/storage.h :13): the erase unit.
pub const SECTOR: u32 = 4096;
/// `EE_IMAGE_SIZE` (core/cps/cps_openfw.c :25): the open-firmware "EEPROM" image.
pub const EE_IMAGE_SIZE: u32 = 0x1_0000;
/// `EE_VFO_A` (cps_openfw.c :24): the VFO A record in the EEPROM image.
pub const EE_VFO_A: u32 = 0x7590;
/// `CODEPLUG_OPENFW_CHANNEL_SIZE` (core/codeplug/codeplug.h :235).
pub const CHANNEL_SIZE: u32 = 56;

/// `hal_flash_map_t` as the DM-32 fills it (board.c :249-265), plus the driver's `write_floor` (:266-270).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlashMap {
    pub settings_addr: u32,
    pub settings_size: u32,
    /// Two sectors: J0 (header) and J1 (the new sector's copy).
    pub journal_addr: u32,
    pub openfw_eeprom: u32,
    pub openfw_flash: u32,
    pub openfw_end: u32,
    pub calibration_addr: u32,
    pub calibration_size: u32,
    pub native_addr: u32,
    pub native_size: u32,
    /// The staging area (`staging_addr`/`staging_size`): none on the DM-32 (board.c :249-265 leaves them 0). Only
    /// the fast protocol's range rule reads it (cps_fast.c :144-149).
    pub staging_addr: u32,
    pub staging_size: u32,
    pub write_floor: u32,
}

impl FlashMap {
    /// board.c :254-270 (satellite snapshots are not part of `writable()` and not modelled).
    pub fn dm32() -> Self {
        Self {
            settings_addr: 0x71_1000,
            settings_size: 0x8000,
            journal_addr: 0x71_9000,
            openfw_eeprom: 0x70_0000,
            openfw_flash: 0x72_0000,
            openfw_end: 0xF0_0000,
            calibration_addr: 0,
            calibration_size: 0,
            native_addr: 0xF0_0000,
            native_size: 0x10_0000,
            staging_addr: 0,
            staging_size: 0,
            write_floor: 0x70_0000,
        }
    }
}

/// `overlaps` (cps_openfw.c :352-355, storage.c :68-71), in u64 so a range at the top of the address space cannot wrap.
pub fn overlaps(a: u32, alen: u32, b: u32, blen: u32) -> bool {
    let (a, alen, b, blen) = (u64::from(a), u64::from(alen), u64::from(b), u64::from(blen));
    blen != 0 && a < b + blen && b < a + alen
}

/// The data flash. `None` from an operation is the driver's `false` (out of range, or below the write floor).
#[derive(Debug, Clone)]
pub struct Flash {
    pub data: Vec<u8>,
    pub write_floor: u32,
}

impl Flash {
    pub fn size(&self) -> u32 {
        self.data.len() as u32
    }

    fn range(&self, addr: u32, len: usize) -> Option<std::ops::Range<usize>> {
        let a = addr as usize;
        let end = a.checked_add(len)?;
        (end <= self.data.len()).then_some(a..end)
    }

    pub fn read(&self, addr: u32, len: usize) -> Option<&[u8]> {
        self.range(addr, len).map(|r| &self.data[r])
    }

    /// Erase the sector at `addr`; `part` of `SECTOR` bytes (from its start) for an erase a power cut stopped.
    pub fn erase_part(&mut self, addr: u32, part: usize) -> bool {
        if addr < self.write_floor || !addr.is_multiple_of(SECTOR) {
            return false;
        }
        match self.range(addr, SECTOR as usize) {
            Some(r) => {
                let s = r.start;
                self.data[s..s + part.min(SECTOR as usize)].fill(0xFF);
                true
            }
            None => false,
        }
    }

    pub fn erase(&mut self, addr: u32) -> bool {
        self.erase_part(addr, SECTOR as usize)
    }

    /// Program `bytes[..part]` at `addr` (NOR: bits only clear).
    pub fn program_part(&mut self, addr: u32, bytes: &[u8], part: usize) -> bool {
        if addr < self.write_floor {
            return false;
        }
        match self.range(addr, bytes.len()) {
            Some(r) => {
                for (d, s) in self.data[r].iter_mut().zip(bytes).take(part) {
                    *d &= *s;
                }
                true
            }
            None => false,
        }
    }

    pub fn program(&mut self, addr: u32, bytes: &[u8]) -> bool {
        self.program_part(addr, bytes, bytes.len())
    }
}
