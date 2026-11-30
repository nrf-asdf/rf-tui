//! The plain-terminal commands: `ports` and `identify`.

use std::io::Write;

use clap::{Args, Subcommand};
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::{Firmware, IdentifyError, Timing, identify};
use dm32_proto::ports::{PortInfo, list_ports};
use dm32_proto::serial::{OpenError, SerialTransport};
use dm32_proto::transport::Transport;
use serde::Serialize;

use crate::compat::{Access, access_for, describe};

#[derive(Subcommand)]
pub enum Command {
    /// List serial ports, likely programming cables first.
    Ports {
        #[arg(long)]
        json: bool,
    },
    /// Identify the radio's firmware and say whether this build may write to it.
    Identify(IdentifyArgs),
}

#[derive(Args)]
pub struct IdentifyArgs {
    #[arg(long)]
    pub port: String,
    #[arg(long)]
    pub json: bool,
}

pub const EXIT_NO_ANSWER: i32 = 2;
pub const EXIT_OPEN_ERROR: i32 = 3;

pub fn run(cmd: Command) -> i32 {
    let (stdout, stderr) = (std::io::stdout(), std::io::stderr());
    let (mut out, mut err) = (stdout.lock(), stderr.lock());
    match cmd {
        Command::Ports { json } => run_ports(&list_ports(), json, &mut out),
        Command::Identify(a) => run_identify_with(
            |p| {
                let t = SerialTransport::open(p)?;
                Ok(Box::new(ReadOnlyGuard::new(t)) as Box<dyn Transport>)
            },
            &a.port,
            a.json,
            &Timing::default(),
            &mut out,
            &mut err,
        ),
    }
}

#[derive(Serialize)]
struct PortJson<'a> {
    path: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    vid: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    product: Option<&'a str>,
    likely_cable: bool,
}

pub fn run_ports(ports: &[PortInfo], json: bool, out: &mut dyn Write) -> i32 {
    if json {
        let v: Vec<PortJson> = ports
            .iter()
            .map(|p| PortJson {
                path: &p.path,
                vid: p.vid,
                pid: p.pid,
                product: p.product.as_deref(),
                likely_cable: p.likely_cable,
            })
            .collect();
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string(&v).expect("serialize ports")
        );
    } else {
        for p in ports {
            let ids = match (p.vid, p.pid) {
                (Some(v), Some(d)) => format!("{v:04x}:{d:04x}"),
                _ => "----:----".to_string(),
            };
            let _ = writeln!(
                out,
                "{}  {}  {}{}",
                p.path,
                ids,
                p.product.as_deref().unwrap_or("-"),
                if p.likely_cable { "  [cable]" } else { "" }
            );
        }
    }
    0
}

#[derive(Serialize, Default)]
struct IdentifyJson {
    firmware: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    board: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    git: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    build: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    access: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn nonempty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

/// Runs `identify` over whatever `open` returns. Returns the process exit
/// code: 0 identified, 2 no answer, 3 open error (or other io failure).
pub fn run_identify_with(
    open: impl FnOnce(&str) -> Result<Box<dyn Transport>, OpenError>,
    port: &str,
    json: bool,
    timing: &Timing,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut t = match open(port) {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return EXIT_OPEN_ERROR;
        }
    };
    let fw = match identify(&mut *t, timing) {
        Ok(fw) => fw,
        Err(IdentifyError::NoAnswer) => {
            let _ = writeln!(err, "{}", IdentifyError::NoAnswer);
            return EXIT_NO_ANSWER;
        }
        Err(e @ IdentifyError::Io(_)) => {
            let _ = writeln!(err, "{e}");
            return EXIT_OPEN_ERROR;
        }
    };
    let access = access_for(&fw);
    let desc = describe(&access);

    if json {
        let mut j = match &fw {
            Firmware::OpenFw { version, info, .. } => IdentifyJson {
                firmware: "openfw",
                board: nonempty(&version.board),
                git: nonempty(&version.git),
                build: info.as_ref().and_then(|i| nonempty(&i.build)),
                codec: version.codec.clone(),
                preset: version.preset.clone(),
                ..Default::default()
            },
            Firmware::Stock { model } => IdentifyJson {
                firmware: "stock",
                model: Some(model.clone()),
                ..Default::default()
            },
        };
        match &access {
            Access::ReadWrite => j.access = "read-write",
            Access::ReadOnly(_) => {
                j.access = "read-only";
                j.reason = Some(desc);
            }
        }
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string(&j).expect("serialize identify")
        );
    } else {
        match &fw {
            Firmware::OpenFw { version, info, .. } => {
                let _ = writeln!(out, "firmware: open");
                let _ = writeln!(out, "board:    {}", version.board);
                let _ = writeln!(out, "git:      {}", version.git);
                if let Some(i) = info {
                    let _ = writeln!(out, "build:    {}", i.build);
                }
                if let Some(c) = &version.codec {
                    let _ = writeln!(out, "codec:    {c}");
                }
                if let Some(p) = &version.preset {
                    let _ = writeln!(out, "preset:   {p}");
                }
            }
            Firmware::Stock { model } => {
                let _ = writeln!(out, "firmware: stock");
                let _ = writeln!(out, "model:    {model}");
            }
        }
        let _ = writeln!(out, "access: {desc}");
    }
    0
}
