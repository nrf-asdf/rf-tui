//! Ports over the simulated radio for the write command's tests: the one place a test may implement `Simulated`
//! (dm32-proto/tests/permit_callers.rs allows it here and in the crate's own sim and gate files only).

use std::time::Duration;

use dm32_proto::transport::Transport;
use dm32_sim::{SimConfig, SimHandle, SimRadio};
use rf_tui::gates::Simulated;

/// A transport over the sim that calls `f(bytes, handle)` before the radio sees each request: the cable's other end
/// changes (another radio, a keypad edit, a VFO tune, a lock).
pub struct Swap<F: FnMut(&[u8], &SimHandle)> {
    inner: SimRadio,
    h: SimHandle,
    f: F,
}

impl<F: FnMut(&[u8], &SimHandle)> Swap<F> {
    pub fn new(cfg: SimConfig, f: F) -> (Self, SimHandle) {
        let inner = SimRadio::new(cfg);
        let h = inner.handle();
        (
            Self {
                inner,
                h: h.clone(),
                f,
            },
            h,
        )
    }
}

/// `f(n, handle)` before the radio sees its nth INFO_CHIP (chip UID) request. The write reads the UID before and after
/// its fresh read (1 and 2) and once more after the confirmation (3).
pub fn on_uid(
    cfg: SimConfig,
    mut f: impl FnMut(u32, &SimHandle),
) -> (Swap<impl FnMut(&[u8], &SimHandle)>, SimHandle) {
    let mut n = 0;
    Swap::new(cfg, move |b, h| {
        if b.len() > 3 && b[..3] == [0xA5, 0x5A, 0x0B] {
            n += 1;
            f(n, h);
        }
    })
}

impl<F: FnMut(&[u8], &SimHandle)> Transport for Swap<F> {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        (self.f)(b, &self.h);
        self.inner.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.inner.read(buf, timeout)
    }
}

impl<F: FnMut(&[u8], &SimHandle)> Simulated for Swap<F> {
    const SIMULATED: bool = true;
}

/// The sim's radio, claiming to be a real port: what `--yes` must refuse.
pub struct NotSim(pub SimRadio);

impl Transport for NotSim {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.0.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.0.read(buf, timeout)
    }
}

impl Simulated for NotSim {
    const SIMULATED: bool = false;
}
