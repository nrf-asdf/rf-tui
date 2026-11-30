//! Real serial transport (115200 8N1) and open-error classification.

use crate::guard::ReadOnlyGuard;
use crate::transport::{Transport, drain_bounded};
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
    pub(crate) fn open(path: &str) -> Result<SerialTransport, OpenError> {
        let mut port = serialport::new(path, 115_200)
            .data_bits(serialport::DataBits::Eight)
            .parity(serialport::Parity::None)
            .stop_bits(serialport::StopBits::One)
            .flow_control(serialport::FlowControl::None)
            .dtr_on_open(false)
            .timeout(Duration::from_millis(50))
            .open()
            .map_err(|e| map_open_error(path, &e))?;
        let other = |e: serialport::Error| OpenError::Other(e.to_string());
        port.write_data_terminal_ready(false).map_err(other)?;
        port.write_request_to_send(false).map_err(other)?;
        let mut t = SerialTransport { port };
        drain_after_open(&mut t).map_err(|e| OpenError::Other(e.to_string()))?;
        Ok(t)
    }
}

/// Discards whatever the line is already sending when the port is opened.
/// Bounded: a port that never goes quiet (wrong device, a logger) cannot hang `open`.
pub fn drain_after_open(t: &mut dyn Transport) -> io::Result<usize> {
    drain_bounded(t, Duration::from_millis(200), Duration::from_millis(500))
}

/// Opens `path` behind the read-only guard. The one place the guard is applied.
pub fn open_readonly(path: &str) -> Result<ReadOnlyGuard<SerialTransport>, OpenError> {
    SerialTransport::open(path).map(ReadOnlyGuard::new)
}

/// Pure decision from a `serialport` open error. `serialport` reports an
/// exclusively-locked port (unix) or an access-denied COM port (Windows) as
/// `NoDevice`, so existence of the port is what separates Busy from NotFound.
pub fn classify_serialport_error(
    os: Os,
    kind: &serialport::ErrorKind,
    port_exists: bool,
) -> OpenErrorKind {
    match kind {
        serialport::ErrorKind::NoDevice if port_exists => OpenErrorKind::Busy,
        serialport::ErrorKind::NoDevice => OpenErrorKind::NotFound,
        serialport::ErrorKind::Io(k) => classify_open_error_for(os, *k, None),
        _ => OpenErrorKind::Other,
    }
}

fn port_exists(path: &str) -> bool {
    if cfg!(windows) {
        serialport::available_ports()
            .unwrap_or_default()
            .iter()
            .any(|p| p.port_name.eq_ignore_ascii_case(path))
    } else {
        std::path::Path::new(path).exists()
    }
}

fn map_open_error(path: &str, e: &serialport::Error) -> OpenError {
    let os = if cfg!(windows) { Os::Windows } else { Os::Unix };
    let exists = matches!(e.kind, serialport::ErrorKind::NoDevice) && port_exists(path);
    match classify_serialport_error(os, &e.kind, exists) {
        OpenErrorKind::Busy => OpenError::Busy(path.to_string()),
        OpenErrorKind::PermissionDenied => OpenError::PermissionDenied(path.to_string()),
        OpenErrorKind::NotFound => OpenError::NotFound(path.to_string()),
        OpenErrorKind::Other => OpenError::Other(e.to_string()),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn existing_non_serial_path_is_not_reported_missing() {
        let p = std::env::temp_dir().join(format!("dm32-notaport-{}", std::process::id()));
        std::fs::write(&p, b"x").unwrap();
        let r = SerialTransport::open(p.to_str().unwrap());
        std::fs::remove_file(&p).unwrap();
        assert!(
            !matches!(r, Err(OpenError::NotFound(_))),
            "got NotFound for an existing path"
        );
    }
}
