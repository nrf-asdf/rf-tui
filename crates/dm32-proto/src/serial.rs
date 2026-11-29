//! Real serial transport (115200 8N1) and open-error classification.

use crate::transport::{Transport, drain};
use std::io::{self, Read, Write};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows,
    Unix,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenErrorKind {
    Busy,
    PermissionDenied,
    NotFound,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    #[error("port busy: another program has it open (the web flasher holds it while open)")]
    Busy(String),
    #[error(
        "permission denied: add your user to the dialout group (uucp on Arch), then log out and in"
    )]
    PermissionDenied(String),
    #[error("no such port")]
    NotFound(String),
    #[error("{0}")]
    Other(String),
}

pub fn classify_open_error_for(os: Os, kind: io::ErrorKind, raw: Option<i32>) -> OpenErrorKind {
    match (os, raw) {
        (_, Some(16)) => OpenErrorKind::Busy,
        (Os::Windows, Some(5)) => OpenErrorKind::Busy,
        (Os::Unix, Some(13)) => OpenErrorKind::PermissionDenied,
        (_, Some(2)) => OpenErrorKind::NotFound,
        _ => match kind {
            io::ErrorKind::NotFound => OpenErrorKind::NotFound,
            io::ErrorKind::PermissionDenied if os == Os::Unix => OpenErrorKind::PermissionDenied,
            io::ErrorKind::PermissionDenied => OpenErrorKind::Busy,
            _ => OpenErrorKind::Other,
        },
    }
}

pub fn classify_open_error(kind: io::ErrorKind, raw_os_error: Option<i32>) -> OpenErrorKind {
    let os = if cfg!(windows) { Os::Windows } else { Os::Unix };
    classify_open_error_for(os, kind, raw_os_error)
}

pub struct SerialTransport {
    port: Box<dyn serialport::SerialPort>,
}

impl SerialTransport {
    pub fn open(path: &str) -> Result<SerialTransport, OpenError> {
        let mut port = serialport::new(path, 115_200)
            .data_bits(serialport::DataBits::Eight)
            .parity(serialport::Parity::None)
            .stop_bits(serialport::StopBits::One)
            .flow_control(serialport::FlowControl::None)
            .timeout(Duration::from_millis(50))
            .open()
            .map_err(|e| map_open_error(path, &e))?;
        let other = |e: serialport::Error| OpenError::Other(e.to_string());
        port.write_data_terminal_ready(false).map_err(other)?;
        port.write_request_to_send(false).map_err(other)?;
        let mut t = SerialTransport { port };
        drain(&mut t, Duration::from_millis(200)).map_err(|e| OpenError::Other(e.to_string()))?;
        Ok(t)
    }
}

fn map_open_error(path: &str, e: &serialport::Error) -> OpenError {
    let (kind, raw) = match &e.kind {
        serialport::ErrorKind::NoDevice => (io::ErrorKind::NotFound, None),
        serialport::ErrorKind::Io(k) => (*k, None),
        _ => (io::ErrorKind::Other, None),
    };
    // serialport erases the raw errno; recover it from the message when it carries one.
    let raw = raw.or_else(|| errno_from_description(&e.description));
    match classify_open_error(kind, raw) {
        OpenErrorKind::Busy => OpenError::Busy(path.to_string()),
        OpenErrorKind::PermissionDenied => OpenError::PermissionDenied(path.to_string()),
        OpenErrorKind::NotFound => OpenError::NotFound(path.to_string()),
        OpenErrorKind::Other => OpenError::Other(e.to_string()),
    }
}

fn errno_from_description(d: &str) -> Option<i32> {
    let l = d.to_ascii_lowercase();
    if l.contains("busy") { Some(16) } else { None }
}

impl Transport for SerialTransport {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.port.write_all(bytes)?;
        self.port.flush()
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.port.set_timeout(timeout).map_err(io::Error::from)?;
        match self.port.read(buf) {
            Ok(n) => Ok(n),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => Ok(0),
            Err(e) => Err(e),
        }
    }
}
