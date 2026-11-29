//! Scripted in-memory transport for tests (feature `test-util`).

use crate::transport::Transport;
use std::collections::VecDeque;
use std::io;
use std::time::Duration;

#[derive(Default)]
pub struct ScriptedTransport {
    script: Vec<(Vec<u8>, Vec<u8>)>,
    inbox: VecDeque<u8>,
    written: Vec<Vec<u8>>,
}

impl ScriptedTransport {
    pub fn new() -> Self {
        Self::default()
    }
    /// When exactly `request` is written, queue `reply`.
    pub fn on(&mut self, request: &[u8], reply: &[u8]) -> &mut Self {
        self.script.push((request.to_vec(), reply.to_vec()));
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
    pub fn written(&self) -> &[Vec<u8>] {
        &self.written
    }
}

impl Transport for ScriptedTransport {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.written.push(bytes.to_vec());
        if let Some((_, reply)) = self.script.iter().find(|(req, _)| req == bytes) {
            self.inbox.extend(reply);
        }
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
