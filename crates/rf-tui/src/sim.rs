//! `--sim`: identify against the in-process simulated radio (firmware profile),
//! still behind the read-only guard.

use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::{Firmware, Timing, identify};
use dm32_sim::{SimConfig, SimRadio};

pub const SIM_PORT: &str = "sim:dm32-144fc773";

/// The upstream RadioFoundry simulated radio's port (`--port sim:upstream`, `--sim --upstream`).
pub const SIM_PORT_UPSTREAM: &str = "sim:upstream";

/// Drop-in for the real connect: identifies the simulated radio the port names (the fork's, or `upstream`'s).
pub fn connect(port: &str) -> Result<Firmware, String> {
    let upstream = crate::flash_cmd::parse_sim(port).is_ok_and(|o| o.upstream);
    let cfg = if upstream {
        SimConfig::upstream()
    } else {
        SimConfig::firmware_dm32()
    };
    let mut t = ReadOnlyGuard::new(SimRadio::new(cfg));
    identify(&mut t, &Timing::default()).map_err(|e| e.to_string())
}

/// The simulated radio: `--yes` may drive it without `RFTUI_ALLOW_SCRIPTED_WRITE=1` (gates.rs).
impl crate::gates::Simulated for SimRadio {
    const SIMULATED: bool = true;
}

/// The simulated radio as a flash command's port: a fresh radio per process. For the boot ROM path (recovery) the
/// radio is switched on at the first read, as the operator switches it on once the tool waits for the greeting (the
/// boot ROM path clears the line first, so a greeting sent earlier would be dropped).
pub struct SimPort {
    inner: SimRadio,
    handle: dm32_sim::SimHandle,
    switch_on: bool,
    /// [`crate::gates::Simulated::hold_switch_on`].
    held: bool,
}

impl SimPort {
    pub fn new(cfg: SimConfig, boot_rom: bool) -> Self {
        let inner = SimRadio::new(cfg);
        let handle = inner.handle();
        Self {
            inner,
            handle,
            switch_on: boot_rom,
            held: false,
        }
    }

    pub fn handle(&self) -> dm32_sim::SimHandle {
        self.handle.clone()
    }
}

impl dm32_proto::transport::Transport for SimPort {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.inner.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: std::time::Duration) -> std::io::Result<usize> {
        if !self.held && std::mem::take(&mut self.switch_on) {
            self.handle.power_cycle();
        }
        self.inner.read(buf, timeout)
    }
}

impl crate::gates::Simulated for SimPort {
    const SIMULATED: bool = true;
    fn hold_switch_on(&mut self, held: bool) {
        self.held = held;
    }
}

/// One command's port over a radio that outlives it (`flash_cmd::SimSession`, a TUI `--sim` session): as [`SimPort`],
/// the radio is switched on at the first read for the boot ROM path.
pub struct SessionPort<'a> {
    inner: &'a mut SimRadio,
    handle: &'a dm32_sim::SimHandle,
    switch_on: bool,
    held: bool,
}

impl<'a> SessionPort<'a> {
    pub(crate) fn new(
        inner: &'a mut SimRadio,
        handle: &'a dm32_sim::SimHandle,
        boot_rom: bool,
    ) -> Self {
        Self {
            inner,
            handle,
            switch_on: boot_rom,
            held: false,
        }
    }
}

impl dm32_proto::transport::Transport for SessionPort<'_> {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.inner.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: std::time::Duration) -> std::io::Result<usize> {
        if !self.held && std::mem::take(&mut self.switch_on) {
            self.handle.power_cycle();
        }
        self.inner.read(buf, timeout)
    }
}

impl crate::gates::Simulated for SessionPort<'_> {
    const SIMULATED: bool = true;
    fn hold_switch_on(&mut self, held: bool) {
        self.held = held;
    }
}
