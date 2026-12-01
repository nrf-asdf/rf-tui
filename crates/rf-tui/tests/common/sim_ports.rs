//! Ports over the simulated radio for the write command's tests: the one place a test may implement `Simulated`
//! (dm32-proto/tests/permit_callers.rs allows it here and in the crate's own sim and gate files only).

#![allow(dead_code)] // each test file that includes this uses some of it

use std::cell::{Cell, RefCell};
use std::rc::Rc;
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

/// Any port (a [`Shared`] one, say) claiming to be a real one: what `--yes` must refuse.
pub struct NotSimPort<P: Transport>(pub P);

impl<P: Transport> Transport for NotSimPort<P> {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.0.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.0.read(buf, timeout)
    }
}

impl<P: Transport> Simulated for NotSimPort<P> {
    const SIMULATED: bool = false;
}

/// The sim with every `C 5` turned into a `C 7` on the way (answered `-`, does nothing): a session end that never
/// comes, so the radio's DMR ID reader keeps the header it cached before the write.
pub struct DropC5(pub SimRadio);

impl Transport for DropC5 {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        if b.starts_with(&[0x43, 0x05]) {
            return self.0.write_all(&[0x43, 0x07]);
        }
        self.0.write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        self.0.read(buf, timeout)
    }
}

impl Simulated for DropC5 {
    const SIMULATED: bool = true;
}

/// One simulated radio that several commands run against in turn, as one cable would: each [`Shared::port`] is a fresh
/// transport over the same radio (a re-run after a power cut or a failure), with its own hook.
pub struct Shared {
    r: Rc<RefCell<SimRadio>>,
    pub h: SimHandle,
}

impl Shared {
    pub fn new(cfg: SimConfig) -> Self {
        let r = SimRadio::new(cfg);
        let h = r.handle();
        Self {
            r: Rc::new(RefCell::new(r)),
            h,
        }
    }

    /// A port over the radio; `f(bytes, handle)` runs before the radio sees each request.
    pub fn port<F: FnMut(&[u8], &SimHandle)>(&self, f: F) -> Port<F> {
        self.port_with_read(f, |_| {})
    }

    /// A port that also calls `rf(handle)` before every read (where a host stall between a reply and the next frame
    /// happens).
    pub fn port_with_read<F: FnMut(&[u8], &SimHandle)>(
        &self,
        f: F,
        rf: impl FnMut(&SimHandle) + 'static,
    ) -> Port<F> {
        Port {
            r: Rc::clone(&self.r),
            h: self.h.clone(),
            f,
            rf: Box::new(rf),
            rx: Rc::new(Cell::new(0)),
        }
    }
}

pub struct Port<F: FnMut(&[u8], &SimHandle)> {
    r: Rc<RefCell<SimRadio>>,
    h: SimHandle,
    f: F,
    rf: Box<dyn FnMut(&SimHandle)>,
    /// Bytes the host has read from the radio through this port.
    pub rx: Rc<Cell<usize>>,
}

impl<F: FnMut(&[u8], &SimHandle)> Transport for Port<F> {
    fn write_all(&mut self, b: &[u8]) -> std::io::Result<()> {
        (self.f)(b, &self.h);
        self.r.borrow_mut().write_all(b)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> std::io::Result<usize> {
        (self.rf)(&self.h);
        let n = self.r.borrow_mut().read(buf, timeout)?;
        self.rx.set(self.rx.get() + n);
        Ok(n)
    }
}

impl<F: FnMut(&[u8], &SimHandle)> Simulated for Port<F> {
    const SIMULATED: bool = true;
}
