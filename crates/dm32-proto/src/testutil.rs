//! Scripted in-memory transport for tests (feature `test-util`).

use crate::transport::Transport;
use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct ScriptedTransport {
    script: Vec<(Vec<u8>, Option<usize>, Vec<u8>)>,
    inbox: VecDeque<u8>,
    written: Vec<Vec<u8>>,
    write_times: Vec<Instant>,
    realtime: bool,
}

impl ScriptedTransport {
    pub fn new() -> Self {
        Self::default()
    }
    /// When exactly `request` is written, queue `reply`.
    pub fn on(&mut self, request: &[u8], reply: &[u8]) -> &mut Self {
        self.script.push((request.to_vec(), None, reply.to_vec()));
        self
    }
    /// When `request` is written for the `n`th time (1-based), queue `reply`.
    pub fn on_nth(&mut self, request: &[u8], n: usize, reply: &[u8]) -> &mut Self {
        self.script
            .push((request.to_vec(), Some(n), reply.to_vec()));
        self
    }
    /// Answer nothing (clears any scripted replies).
    pub fn silent(&mut self) {
        self.script.clear();
    }
    /// Queue bytes for reading now.
    pub fn noise(&mut self, bytes: &[u8]) {
        self.inbox.extend(bytes);
    }
    /// Make an empty `read` really wait out its timeout, as a serial port does.
    pub fn realtime(&mut self) -> &mut Self {
        self.realtime = true;
        self
    }
    /// When each entry of `written()` was written.
    pub fn write_times(&self) -> &[Instant] {
        &self.write_times
    }
    pub fn written(&self) -> &[Vec<u8>] {
        &self.written
    }
}

impl Transport for ScriptedTransport {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.written.push(bytes.to_vec());
        self.write_times.push(Instant::now());
        let count = self
            .written
            .iter()
            .filter(|w| w.as_slice() == bytes)
            .count();
        if let Some((_, _, reply)) = self
            .script
            .iter()
            .find(|(req, nth, _)| req == bytes && nth.is_none_or(|n| n == count))
        {
            self.inbox.extend(reply);
        }
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        if self.realtime && self.inbox.is_empty() {
            std::thread::sleep(timeout);
        }
        let n = buf.len().min(self.inbox.len());
        for slot in buf.iter_mut().take(n) {
            *slot = self.inbox.pop_front().unwrap();
        }
        Ok(n)
    }
}

/// Emits `byte` every `interval` forever and ignores writes. `read` really
/// waits: until the next byte is due, or the caller's timeout if sooner.
pub struct NoisyTransport {
    interval: Duration,
    byte: u8,
    next_due: Instant,
}

impl NoisyTransport {
    pub fn new(interval: Duration, byte: u8) -> Self {
        Self {
            interval,
            byte,
            next_due: Instant::now() + interval,
        }
    }
}

impl Transport for NoisyTransport {
    fn write_all(&mut self, _bytes: &[u8]) -> io::Result<()> {
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let until_due = self.next_due.saturating_duration_since(Instant::now());
        if timeout < until_due {
            std::thread::sleep(timeout);
            return Ok(0);
        }
        std::thread::sleep(until_due);
        self.next_due = Instant::now() + self.interval;
        if buf.is_empty() {
            return Ok(0);
        }
        buf[0] = self.byte;
        Ok(1)
    }
}

/// Replays a recorded conversation: each write must equal the next recorded request
/// byte for byte (panics otherwise, showing both), and then that reply becomes readable.
pub struct ReplayTransport {
    exchanges: VecDeque<(Vec<u8>, Vec<u8>)>,
    inbox: VecDeque<u8>,
}

impl ReplayTransport {
    pub fn new(exchanges: Vec<(Vec<u8>, Vec<u8>)>) -> Self {
        Self {
            exchanges: exchanges.into(),
            inbox: VecDeque::new(),
        }
    }
    /// Exchanges not yet consumed by a write.
    pub fn remaining(&self) -> usize {
        self.exchanges.len()
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Transport for ReplayTransport {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let Some((tx, rx)) = self.exchanges.pop_front() else {
            panic!(
                "unexpected write after the recorded exchanges: {}",
                hex(bytes)
            );
        };
        assert!(
            tx == bytes,
            "request differs from the recording\n  sent:     {}\n  recorded: {}",
            hex(bytes),
            hex(&tx)
        );
        self.inbox.extend(rx);
        Ok(())
    }
    fn read(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        let n = buf.len().min(self.inbox.len());
        for slot in buf.iter_mut().take(n) {
            *slot = self.inbox.pop_front().unwrap();
        }
        Ok(n)
    }
}

/// The test token for `guard::WriteGuard::new_for_test`. Feature `test-util` only. It is not a write permit's proof
/// (`guard::GatesPassed`): with it, a guard takes only a `guard::TestTransport`, never a serial port.
pub struct TestGates;

impl crate::guard::TestTransport for ScriptedTransport {}
impl crate::guard::TestTransport for NoisyTransport {}
impl crate::guard::TestTransport for ReplayTransport {}
