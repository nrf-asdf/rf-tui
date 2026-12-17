//! `rf-tui live`: non-transmitting live control over the debug link, with the TX fence held (spec 5.2, 5.3).
//!
//! Read-only commands (`status`, `watch`, `tx-fence status`) identify the radio and read its views; they send no
//! control frame and leave the fence as it is. Control commands (`channel`, `zone`, `vfo`, `mode`, `power`, `tone`,
//! `key`)
//! check what they can before sending anything (the position exists, the radio is on the home screen), then open a
//! [`ControlSession`] (the fence set to block every transmission and confirmed in the view), re-check the fence
//! before every request, read the effect back from the view, and leave the fence blocking.

use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

use clap::{Args, Subcommand, ValueEnum};
use dm32_codeplug::fields::Tone;
use dm32_proto::guard::ReadOnlyGuard;
use dm32_proto::identify::Timing;
use dm32_proto::live::{Gesture, KeyAction, LiveError, RadioOp};
use dm32_proto::serial::{OpenError, open_readonly};
use dm32_proto::subtone::{self, Which};
use dm32_proto::transport::Transport;
use dm32_proto::view::{self, Fence};

use crate::confirm::{self, ConfirmError, Tty};
use crate::control::{
    ControlSession, Identified, LiveStatus, SessionError, identify_live, identify_live_view,
    read_status,
};
use crate::onair;

/// Bad flags, or a confirmation asked for without a terminal.
pub const EXIT_USAGE: i32 = 2;
/// Refused before the request was sent: the port, identify, a position that does not exist, not the home screen.
pub const EXIT_REFUSED: i32 = 3;
/// `tx-fence off`: the typed answer was not the word.
pub const EXIT_NOT_CONFIRMED: i32 = 5;
/// Sent, but the radio refused it or its view does not show the effect.
pub const EXIT_NOT_SEEN: i32 = 6;
/// The TX fence could not be set or confirmed blocking: no control frame was sent.
pub const EXIT_FENCE: i32 = 8;

/// The word `tx-fence off` asks for.
pub const FENCE_OFF_WORD: &str = onair::TRANSMIT_WORD;

pub const LIVE_EXIT_CODES: &str = "\
Exit codes:
  0  done, and the radio's view shows it (read-only commands: read)
  2  usage error (a tone not on the standard lists among them), or tx-fence off without a terminal on stdin and
     stdout
  3  refused before the request was sent: the port, identify (unknown firmware, not a DM-32), a channel or zone
     that does not exist, the radio not on its home screen (key), not in FM or talkaround / reverse on (tone). A
     --name that matches nothing also exits 3: the search moves through the zone (or the zones) and puts the radio
     back where it was
  5  tx-fence off: the typed answer was not the word
  6  sent, but the radio refused it or its view does not show the effect (tx-fence off: the fence was not seen
     lifted)
  8  the TX fence could not be set or confirmed blocking (or was lost and could not be set again). Every control
     command is sent only right after the fence was confirmed blocking, so none went out while it was not;
     earlier ones in the same command may have (the output says so, and where a search left the radio). 8 also when the command itself succeeded but the fence could not be confirmed
     afterwards (the command's own outcome is printed first)

While rf-tui controls the radio the TX fence blocks every transmission, the radio's own PTT included. It stays
blocking after the command: clear it with `rf-tui live tx-fence off` in your own terminal, or power-cycle the
radio.";

const FENCE_OFF_ABOUT: &str = "\
Lift the TX fence so the radio can transmit again: RADIO op 35 `[0, 0]`, then the radio's view read back.

You type the word `transmit` at a terminal: stdin and stdout must both be a terminal, and there is no --yes and no
environment variable. This guards against accidents (a script, a pipe, a pasted command), not against a determined
caller, who can run anything under a pseudo-terminal. A power cycle also clears the fence.";

#[derive(Args, Debug, Clone)]
pub struct PortArg {
    /// The radio's serial port.
    #[arg(long)]
    pub port: String,
}

#[derive(Subcommand, Debug, Clone)]
pub enum LiveCmd {
    /// Channel, zone, frequency, mode, CC / TS, RX / TX tones, RX / TX state, TX fence, last call heard, and the
    /// build (DMR test tone, voice capture, firmware git and release). Read-only.
    Status(StatusArgs),
    /// Go to a channel of the current zone: by position (1 = the first) or by name.
    Channel(SelectArgs),
    /// Go to a zone: by number (1 = the first) or by name.
    Zone(SelectArgs),
    /// Go to the VFO on a frequency (MHz, e.g. 145.500).
    Vfo(VfoArgs),
    /// Mode (temporary on a channel), with DMR colour code and timeslot.
    Mode(ModeArgs),
    /// Power (temporary on a channel): the lowest level, or the next.
    Power(PowerArgs),
    /// The TX, RX or both sub-audio tones (FM; temporary on a channel, saved on the VFO): off, CTCSS or DCS.
    #[command(long_about = TONE_ABOUT)]
    Tone(ToneArgs),
    /// A key press on the home screen: up, down or back only.
    Key(KeyArgs),
    /// Print received calls as they end: source, destination, duration, RSSI. Read-only.
    Watch(WatchArgs),
    /// The TX fence: show it, or lift it (typed confirmation).
    #[command(subcommand)]
    TxFence(FenceCmd),
    /// Rung F: with the TX fence blocking, PTT down for 1 s; the radio must refuse to key. Typed confirmation, as an
    /// on-air test; never lifts the fence. Exit codes as `rf-tui test --help`.
    #[command(hide = true, after_help = crate::test_cmd::TEST_EXIT_CODES)]
    ProbeRefusedPtt(PortArg),
}

#[derive(Args, Debug, Clone)]
pub struct StatusArgs {
    #[command(flatten)]
    pub port: PortArg,
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct SelectArgs {
    /// 1-based: the position in the zone (channel), or the zone's number (zone).
    #[arg(required_unless_present = "name", conflicts_with = "name")]
    pub n: Option<u32>,
    /// The name, as the radio shows it (case does not count).
    #[arg(long)]
    pub name: Option<String>,
    #[command(flatten)]
    pub port: PortArg,
}

#[derive(Args, Debug, Clone)]
pub struct VfoArgs {
    /// MHz, at most six decimals.
    #[arg(value_parser = parse_mhz)]
    pub mhz: u32,
    #[command(flatten)]
    pub port: PortArg,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeArg {
    Fm,
    Dmr,
}

#[derive(Args, Debug, Clone)]
pub struct ModeArgs {
    pub mode: ModeArg,
    /// DMR colour code, 0-15.
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=15))]
    pub cc: Option<u8>,
    /// DMR timeslot, 1 or 2.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=2))]
    pub ts: Option<u8>,
    #[command(flatten)]
    pub port: PortArg,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerArg {
    Low,
    Next,
}

#[derive(Args, Debug, Clone)]
pub struct PowerArgs {
    pub level: PowerArg,
    #[command(flatten)]
    pub port: PortArg,
}

const TONE_ABOUT: &str = "\
The TX, RX or both sub-audio tones: RADIO op 10, then the radio's channel view read back.

  rf-tui live tone --port P tx 88.5            CTCSS, Hz with at most one decimal
  rf-tui live tone --port P both dcs 023       DCS, the code in octal (leading zeros optional)
  rf-tui live tone --port P rx dcs 023 --inverted
  rf-tui live tone --port P both off

Only the standard tones are sent, the firmware's own lists (core/radio/tones.c): the 50 CTCSS tones from 67.0 to
254.1 Hz, and the 104 DCS codes from 023 to 754, each normal or inverted. Anything else exits 2 with nothing sent.

The radio takes a tone only in FM, and not while talkaround or reverse is on (a tone set then would not survive it
ending): either exits 3 with nothing sent. A tone already in force is reported `(already set)`, with nothing sent.

On a channel the tone is temporary: it lasts until the channel changes, like `live mode` and `live power`. On the VFO
it is the VFO's own setting: the radio saves it, so it stays until changed, a restart included (`both off` clears
it). The TX fence stays blocking: this sets the tone the next transmission would use, and transmits nothing.";

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhichArg {
    Tx,
    Rx,
    Both,
}

impl From<WhichArg> for Which {
    fn from(w: WhichArg) -> Which {
        match w {
            WhichArg::Tx => Which::Tx,
            WhichArg::Rx => Which::Rx,
            WhichArg::Both => Which::Both,
        }
    }
}

#[derive(Args, Debug, Clone)]
pub struct ToneArgs {
    /// Which tone to set.
    pub which: WhichArg,
    /// `off`, a CTCSS tone in Hz with at most one decimal (88.5), or `dcs` followed by the code.
    pub tone: String,
    /// With `dcs`: the code, in octal (023).
    pub code: Option<String>,
    /// With `dcs`: the inverted code.
    #[arg(long)]
    pub inverted: bool,
    #[command(flatten)]
    pub port: PortArg,
}

/// The nearest standard entries to `v` (one, or the two either side when `v` falls between them), when `v` is within
/// `near` of one: a "did you mean" hint, or nothing.
fn nearest(list: &[u16], v: u32, near: u32, show: impl Fn(u16) -> String) -> String {
    let below = list.iter().rev().find(|&&x| u32::from(x) <= v);
    let above = list.iter().find(|&&x| u32::from(x) >= v);
    let close: Vec<String> = [below, above]
        .into_iter()
        .flatten()
        .filter(|&&x| u32::from(x).abs_diff(v) <= near)
        .map(|&x| show(x))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if close.is_empty() {
        String::new()
    } else {
        format!(" (did you mean {}?)", close.join(" or "))
    }
}

/// `live tone`'s tone, checked against the standard lists. `Err`: why it cannot be sent.
///
/// The words are case-blind. DCS: octal digits, leading zeros allowed (`23`, `023`, `0023`); the value must be a
/// standard code. CTCSS: Hz as a number with at most one decimal that counts (`88.5`, `88.50`, `088.5`, `100`); the
/// value must be a standard tone.
pub fn parse_tone_args(a: &ToneArgs) -> Result<Tone, String> {
    let word = a.tone.trim().to_ascii_lowercase();
    match word.as_str() {
        "off" => {
            if a.code.is_some() || a.inverted {
                return Err("`off` takes no code and no --inverted".into());
            }
            Ok(Tone::None)
        }
        "dcs" => {
            let Some(code) = a.code.as_deref().map(str::trim) else {
                return Err("`dcs` needs a code, in octal (e.g. `dcs 023`)".into());
            };
            let bad = |hint: String| {
                format!(
                    "`{code}` is not a standard DCS code: octal digits, 023 to 754, on the standard list{hint}"
                )
            };
            if code.is_empty() || !code.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
                return Err(bad(String::new()));
            }
            let digits = code.trim_start_matches('0');
            let value = if digits.is_empty() {
                Some(0)
            } else if digits.len() > 3 {
                None
            } else {
                u16::from_str_radix(digits, 8).ok()
            };
            let t = value.map(|code| Tone::Dcs {
                code,
                inverted: a.inverted,
            });
            match t {
                Some(t) if subtone::is_standard(&t) => Ok(t),
                _ => Err(bad(value.map_or(String::new(), |v| {
                    nearest(&subtone::DCS, u32::from(v), 0o10, |x| format!("{x:03o}"))
                }))),
            }
        }
        _ => {
            if a.code.is_some() {
                return Err(format!(
                    "a CTCSS tone takes no code (`{}`)",
                    a.code.as_deref().unwrap_or("")
                ));
            }
            if a.inverted {
                return Err("--inverted is for a DCS code only".into());
            }
            let bad = |hint: String| {
                format!(
                    "`{}` is not a standard CTCSS tone: Hz with at most one decimal, 67.0 to 254.1, on the standard \
                     list (or `off`, or `dcs` and a code){hint}",
                    a.tone
                )
            };
            let (int, frac) = word.split_once('.').unwrap_or((word.as_str(), ""));
            let frac = frac.trim_end_matches('0');
            let int = int.trim_start_matches('0');
            if !word.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                || word.bytes().filter(|&b| b == b'.').count() > 1
                || !word.bytes().any(|b| b.is_ascii_digit())
            {
                return Err(bad(String::new()));
            }
            if frac.len() > 1 {
                return Err(bad(String::new()));
            }
            if int.len() > 4 {
                return Err(bad(String::new()));
            }
            let tenths = int.parse::<u32>().unwrap_or(0) * 10
                + frac.bytes().next().map_or(0, |b| u32::from(b - b'0'));
            match u16::try_from(tenths).ok().map(Tone::Ctcss) {
                Some(t) if subtone::is_standard(&t) => Ok(t),
                _ => Err(bad(nearest(&subtone::CTCSS, tenths, 20, |x| {
                    format!("{}.{}", x / 10, x % 10)
                }))),
            }
        }
    }
}

/// Where a tone set by `live tone` lives. On a channel it is temporary (radio_sm.c `set_temporary`). On the VFO it is
/// the VFO's own setting: `tone_request` copies it into the VFO channel (radio_sm.c:9622-9625), `set_temporary` never
/// flags it there (:529, :539), and `persist_vfo` saves it after the request (:10154, :8296-8299), so it comes back
/// after a restart (`restore_vfo` :8256-8258).
pub fn tone_note(vfo: bool, port: &str) -> String {
    if vfo {
        format!(
            "(saved with the VFO: it stays until changed, a restart included; `rf-tui live tone --port {port} both off` \
             clears it)"
        )
    } else {
        "(temporary on a channel)".into()
    }
}

/// The `core` view's `split` (talkaround or reverse, radio-features.md 6.3): a tone set while one is on does not
/// survive it ending (radio_sm.c:9574, `split_apply` puts the channel's tones back), so `tone` refuses. No `split`
/// key: a build without talkaround and reverse (the fork's), nothing to refuse. A garbled value is refused, never
/// taken as off.
pub fn split_refusal(core: &view::Section) -> Option<String> {
    match core.get("split") {
        None | Some("0") => None,
        Some("1") => {
            Some("talkaround is on (split=1): a tone set now would not survive it ending".into())
        }
        Some("2") => {
            Some("reverse is on (split=2): a tone set now would not survive it ending".into())
        }
        Some(v) => Some(format!(
            "the view's talkaround / reverse state is `split={v}`, not one rf-tui knows"
        )),
    }
}

/// `live tone`'s outcome: both tones, `(already set)` when nothing was sent, then where the tone lives
/// ([`tone_note`]): a re-run on the VFO still says the tone is saved.
pub fn tone_line((rx, tx): (Tone, Tone), already: bool, note: &str) -> String {
    format!(
        "RX tone {}, TX tone {}{} {note}",
        tone_text(&rx),
        tone_text(&tx),
        if already { " (already set)" } else { "" }
    )
}

/// A tone as `live tone` and `live status` print it: `none`, `CTCSS 88.5 Hz`, `DCS 023N` / `DCS 023I`.
pub(crate) fn tone_text(t: &Tone) -> String {
    match *t {
        Tone::None => "none".into(),
        Tone::Ctcss(v) => format!("CTCSS {}.{} Hz", v / 10, v % 10),
        Tone::Dcs { code, inverted } => {
            format!("DCS {code:03o}{}", if inverted { 'I' } else { 'N' })
        }
    }
}

fn tone_json(t: &Tone) -> serde_json::Value {
    match *t {
        Tone::None => serde_json::json!({"kind": "none"}),
        Tone::Ctcss(v) => serde_json::json!({"kind": "ctcss", "hz": f64::from(v) / 10.0}),
        Tone::Dcs { code, inverted } => {
            serde_json::json!({"kind": "dcs", "code": format!("{code:03o}"), "inverted": inverted})
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyArg {
    Up,
    Down,
    Back,
}

#[derive(Args, Debug, Clone)]
pub struct KeyArgs {
    pub action: KeyArg,
    /// A long press.
    #[arg(long)]
    pub long: bool,
    #[command(flatten)]
    pub port: PortArg,
}

#[derive(Args, Debug, Clone)]
pub struct WatchArgs {
    /// Stop after this many seconds (default: run until interrupted).
    #[arg(long = "for")]
    pub secs: Option<u64>,
    #[arg(long)]
    pub json: bool,
    #[command(flatten)]
    pub port: PortArg,
}

#[derive(Subcommand, Debug, Clone)]
pub enum FenceCmd {
    /// Show the TX fence. Read-only.
    Status(PortArg),
    #[command(
        about = "Lift the TX fence (typed confirmation; guards against accidents, not a determined caller)"
    )]
    #[command(long_about = FENCE_OFF_ABOUT)]
    Off(PortArg),
}

/// MHz as `145.5` or `145.500000`, to Hz without floating point.
pub fn parse_mhz(s: &str) -> Result<u32, String> {
    let bad = || format!("`{s}` is not a frequency in MHz (e.g. 145.500)");
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    if int.is_empty()
        || frac.len() > 6
        || !int.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let mhz: u64 = int.parse().map_err(|_| bad())?;
    let frac: u64 = format!("{frac:0<6}").parse().map_err(|_| bad())?;
    let hz = mhz
        .checked_mul(1_000_000)
        .and_then(|h| h.checked_add(frac))
        .and_then(|h| u32::try_from(h).ok())
        .filter(|h| *h > 0)
        .ok_or_else(bad)?;
    Ok(hz)
}

fn mhz(hz: u32) -> String {
    format!("{}.{:06}", hz / 1_000_000, hz % 1_000_000)
}

/// What the commands need besides the port: identify's timing, the reply timeout, the terminal for `tx-fence off`
/// and how often `watch` polls.
pub struct LiveEnv<'a> {
    pub timing: Timing,
    pub timeout: Duration,
    /// Standard input, and whether it is a terminal.
    pub input: Tty<&'a mut dyn BufRead>,
    /// Whether standard output (`out`) is a terminal.
    pub stdout_tty: bool,
    pub poll: Duration,
    /// The on-air tests: whether to stop (Ctrl-C was pressed). The real commands read [`onair::interrupted`].
    pub stop: &'a dyn Fn() -> bool,
    /// The on-air tests: run right after the operator typed the word (the real commands install the Ctrl-C handler
    /// there, so Ctrl-C at the prompt still ends the program). An `Err` refuses the test.
    pub on_confirmed: &'a dyn Fn() -> Result<(), String>,
    /// The known-good list live control is decided by ([`crate::known_good_fetch::ensure_fresh`]'s in the commands).
    pub known_good: crate::compat::List,
}

impl LiveCmd {
    fn port(&self) -> &str {
        match self {
            LiveCmd::Status(a) => &a.port.port,
            LiveCmd::Channel(a) | LiveCmd::Zone(a) => &a.port.port,
            LiveCmd::Vfo(a) => &a.port.port,
            LiveCmd::Mode(a) => &a.port.port,
            LiveCmd::Power(a) => &a.port.port,
            LiveCmd::Tone(a) => &a.port.port,
            LiveCmd::Key(a) => &a.port.port,
            LiveCmd::Watch(a) => &a.port.port,
            LiveCmd::TxFence(FenceCmd::Status(p) | FenceCmd::Off(p)) => &p.port,
            LiveCmd::ProbeRefusedPtt(p) => &p.port,
        }
    }
}

/// `live` on a real serial port.
pub fn run(cmd: LiveCmd, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut stdin = confirm::stdin();
    let mut env = LiveEnv {
        timing: Timing::default(),
        timeout: Duration::from_millis(1000),
        input: stdin.as_dyn(),
        stdout_tty: confirm::stdout_is_tty(),
        poll: Duration::from_millis(250),
        stop: &onair::interrupted,
        on_confirmed: &onair::install_interrupt_handler,
        known_good: crate::known_good_fetch::ensure_fresh_real(err),
    };
    run_live_with(open_readonly, &cmd, &mut env, out, err)
}

/// `live` over whatever `open` returns (the sim in tests). Returns the exit code ([`LIVE_EXIT_CODES`]).
pub fn run_live_with<T: Transport>(
    open: impl FnOnce(&str) -> Result<ReadOnlyGuard<T>, OpenError>,
    cmd: &LiveCmd,
    env: &mut LiveEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    // flags that cannot be met, and the terminal check, before the port is opened
    if let LiveCmd::Mode(a) = cmd
        && a.mode == ModeArg::Fm
        && (a.cc.is_some() || a.ts.is_some())
    {
        let _ = writeln!(err, "--cc and --ts are DMR settings: not with fm");
        return EXIT_USAGE;
    }
    let tone = match cmd {
        LiveCmd::Tone(a) => match parse_tone_args(a) {
            Ok(t) => Some(t),
            Err(e) => {
                let _ = writeln!(err, "{e}; nothing was sent");
                return EXIT_USAGE;
            }
        },
        _ => None,
    };
    if let LiveCmd::ProbeRefusedPtt(_) = cmd
        && let Some(code) = crate::test_cmd::terminal_refusal(env, err)
    {
        return code;
    }
    if let LiveCmd::TxFence(FenceCmd::Off(_)) = cmd {
        let which = if !env.input.is_tty() {
            Some("stdin")
        } else if !env.stdout_tty {
            Some("stdout")
        } else {
            None
        };
        if let Some(w) = which {
            let _ = writeln!(
                err,
                "{}. Run `rf-tui live tx-fence off` yourself, in your own terminal. Nothing was sent",
                ConfirmError::NotATerminal(w)
            );
            return EXIT_USAGE;
        }
    }
    let mut port = match open(cmd.port()) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return EXIT_REFUSED;
        }
    };
    // `status`, `watch` and `tx-fence status` only read: they need no `live` epoch (spec 4.1, 6.1), and never get an
    // `Identified`
    if let LiveCmd::Status(_) | LiveCmd::Watch(_) | LiveCmd::TxFence(FenceCmd::Status(_)) = cmd {
        if let Err(e) = identify_live_view(&mut port, &env.timing, &env.known_good) {
            return session_exit(e, false, err);
        }
        return view_cmd(&mut port, cmd, env, out, err);
    }
    let id = match identify_live(&mut port, &env.timing, &env.known_good) {
        Ok(id) => id,
        Err(e) => return session_exit(e, false, err),
    };
    let timeout = env.timeout;
    // a control command needs one channel to stay put: refused, with nothing sent, while the radio scans
    if matches!(
        cmd,
        LiveCmd::Zone(_)
            | LiveCmd::Channel(_)
            | LiveCmd::Vfo(_)
            | LiveCmd::Mode(_)
            | LiveCmd::Power(_)
            | LiveCmd::Tone(_)
            | LiveCmd::Key(_)
    ) {
        match crate::onair::scan_state(&mut port, timeout) {
            Ok(st) => {
                if let Some(why) = st.refusal() {
                    return refuse(err, &why);
                }
            }
            Err(e) => {
                return refuse(
                    err,
                    &format!("could not tell whether the radio is scanning ({e})"),
                );
            }
        }
    }
    match cmd {
        LiveCmd::Status(_) | LiveCmd::Watch(_) | LiveCmd::TxFence(FenceCmd::Status(_)) => {
            unreachable!("the read-only subcommands returned above")
        }
        LiveCmd::TxFence(FenceCmd::Off(_)) => fence_off(port, id, env, out, err),
        LiveCmd::ProbeRefusedPtt(_) => crate::test_cmd::probe_refused_ptt(port, id, env, out, err),
        LiveCmd::Channel(a) => channel(port, id, a, timeout, out, err),
        LiveCmd::Zone(a) => zone(port, id, a, timeout, out, err),
        LiveCmd::Vfo(a) => control(
            port,
            id,
            timeout,
            err,
            |_, _| Ok(()),
            |s, (), err| vfo(s, a.mhz, out, err),
        ),
        LiveCmd::Mode(a) => control(
            port,
            id,
            timeout,
            err,
            |_, _| Ok(()),
            |s, (), err| mode(s, a, out, err),
        ),
        LiveCmd::Power(a) => control(
            port,
            id,
            timeout,
            err,
            |_, _| Ok(()),
            |s, (), err| power(s, a.level, out, err),
        ),
        LiveCmd::Tone(a) => {
            let t = tone.expect("parsed above");
            control(
                port,
                id,
                timeout,
                err,
                |p, err| {
                    // radio_sm.c tone_request drops a tone outside FM after the OK: refused here, nothing sent
                    let st = status_or_refuse(p, timeout, err)?;
                    if st.mode != "fm" {
                        return Err(refuse(
                            err,
                            &format!("a tone is an FM setting, and the radio is in {}", st.mode),
                        ));
                    }
                    let core = view::read_section(p, timeout, view::SECTION_CORE, "core")
                        .map_err(|e| refuse(err, &format!("reading the core view: {e}")))?;
                    if let Some(why) = split_refusal(&core) {
                        return Err(refuse(err, &why));
                    }
                    let tones = read_tones(p, timeout)
                        .map_err(|e| refuse(err, &format!("reading the channel view: {e}")))?;
                    Ok((st.vfo, tones))
                },
                |s, (vfo, now), err| {
                    let note = tone_note(vfo, &a.port.port);
                    set_tone(s, a.which.into(), t, now, &note, timeout, out, err)
                },
            )
        }
        LiveCmd::Key(a) => key(port, id, a, timeout, out, err),
    }
}

/// `live status`, `live watch` and `live tx-fence status`: reads only, after [`identify_live_view`].
fn view_cmd<T: Transport>(
    port: &mut ReadOnlyGuard<T>,
    cmd: &LiveCmd,
    env: &LiveEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let timeout = env.timeout;
    match cmd {
        LiveCmd::Status(a) => match read_status(port, timeout) {
            Ok(s) => {
                let build = view::read_build(port, timeout).map_err(|e| e.to_string());
                let scan = crate::onair::scan_state(port, timeout);
                let tones = read_tones(port, timeout).map_err(|e| e.to_string());
                print_status(&s, &build, &scan, &tones, a.json, out);
                0
            }
            Err(e) => {
                let _ = writeln!(err, "reading the radio's view: {e}");
                EXIT_REFUSED
            }
        },
        LiveCmd::Watch(a) => watch(port, a, env, out, err),
        LiveCmd::TxFence(FenceCmd::Status(_)) => match view::read_core(port, timeout) {
            Ok(c) => {
                let _ = writeln!(out, "tx fence: {}", fence_text(c.fence, c.refused));
                0
            }
            Err(e) => {
                let _ = writeln!(err, "reading the core view: {e}");
                EXIT_REFUSED
            }
        },
        _ => unreachable!("only status, watch and tx-fence status are view commands"),
    }
}

pub(crate) fn fence_text(f: Fence, refused: u32) -> String {
    let r = format!("{refused} keyings refused since the radio started");
    match f {
        Fence::BlockAll => format!("blocking every transmission ({r})"),
        Fence::Off => format!("off ({r})"),
        Fence::List(n) => format!("open on {n} frequencies only ({r})"),
    }
}

pub(crate) const FENCE_LEFT: &str = "TX fence left blocking: the radio will not transmit, its own PTT included, until you run \
`rf-tui live tx-fence off` in your own terminal (it asks you to type a word) or power-cycle the radio.";

/// The exit code for a session error, with its message. `sent`: a control request may have gone out.
pub(crate) fn session_exit(e: SessionError, sent: bool, err: &mut dyn Write) -> i32 {
    match e {
        SessionError::Refused(w) => {
            let _ = writeln!(err, "refused: {w}; nothing was sent");
            EXIT_REFUSED
        }
        SessionError::FenceLost(w) => {
            let _ = writeln!(
                err,
                "stopped: the TX fence could not be confirmed blocking ({w}); {}",
                if sent {
                    "this request was not sent; earlier requests in this command were"
                } else {
                    "no control command was sent"
                }
            );
            EXIT_FENCE
        }
        SessionError::Control(LiveError::Refused { guard, what }) => {
            let _ = writeln!(
                err,
                "refused by the {guard} guard: {what}; that request was not sent"
            );
            EXIT_REFUSED
        }
        SessionError::Control(e) => {
            let _ = writeln!(err, "the radio did not take the request: {e}");
            EXIT_NOT_SEEN
        }
        SessionError::View(e) => {
            let _ = writeln!(err, "reading the radio's view: {e}");
            if sent { EXIT_NOT_SEEN } else { EXIT_REFUSED }
        }
    }
}

/// A control command: `pre` checks what it can with reads only (an `Err` exit code means nothing was sent), then
/// the session opens (the fence blocking and confirmed) and `act` runs. Says the fence is left blocking.
fn control<T: Transport, P>(
    mut port: ReadOnlyGuard<T>,
    id: Identified,
    timeout: Duration,
    err: &mut dyn Write,
    pre: impl FnOnce(&mut dyn Transport, &mut dyn Write) -> Result<P, i32>,
    act: impl FnOnce(&mut ControlSession<T>, P, &mut dyn Write) -> i32,
) -> i32 {
    let p = match pre(&mut port, err) {
        Ok(p) => p,
        Err(c) => return c,
    };
    let mut s = match ControlSession::open_identified(port, id, timeout) {
        Ok(s) => s,
        Err(e) => return session_exit(e, false, err),
    };
    let code = act(&mut s, p, err);
    // The fence is checked once more, after the last request and its read-back: a restart during or after the
    // command would have cleared it, and nothing since looked.
    let last = if code == EXIT_FENCE {
        None
    } else {
        Some(s.ensure_fence())
    };
    for why in s.reblock_reasons() {
        let _ = writeln!(err, "note: the TX fence was set again: {why}");
    }
    match last {
        Some(Ok(())) => {
            let _ = writeln!(err, "{FENCE_LEFT}");
        }
        Some(Err(e)) => {
            let _ = writeln!(err, "{FENCE_UNKNOWN} ({e})");
            // the command's own outcome is printed above; a script must never read success while the fence may
            // be off
            return EXIT_FENCE;
        }
        None => {
            let _ = writeln!(err, "{FENCE_UNKNOWN}");
        }
    }
    code
}

pub(crate) const FENCE_UNKNOWN: &str = "TX fence state unknown: it could not be confirmed blocking at the end, so it may be \
off and the radio may be able to transmit. Check it with `rf-tui live tx-fence status`";

pub(crate) fn refuse(err: &mut dyn Write, what: &str) -> i32 {
    let _ = writeln!(err, "refused: {what}; nothing was sent");
    EXIT_REFUSED
}

fn status_or_refuse(
    t: &mut dyn Transport,
    timeout: Duration,
    err: &mut dyn Write,
) -> Result<LiveStatus, i32> {
    read_status(t, timeout).map_err(|e| {
        let _ = writeln!(err, "reading the radio's view: {e}; nothing was sent");
        EXIT_REFUSED
    })
}

/// Reads the status until `done` holds (the radio core takes requests from a queue), at most `tries` times.
fn wait_for<T: Transport>(
    s: &mut ControlSession<T>,
    tries: u32,
    done: impl Fn(&LiveStatus) -> bool,
) -> Result<(bool, LiveStatus), SessionError> {
    let mut st = s.status()?;
    for _ in 1..tries {
        if done(&st) {
            return Ok((true, st));
        }
        st = s.status()?;
    }
    Ok((done(&st), st))
}

const TRIES: u32 = 6;

pub(crate) fn where_text(s: &LiveStatus) -> String {
    format!(
        "zone {} `{}`, channel {}/{} `{}` (#{}), RX {} MHz",
        s.zone_index + 1,
        s.zone_name,
        s.zone_pos + 1,
        s.zone_size,
        s.channel_name,
        s.channel_number,
        mhz(s.rx_hz)
    )
}

fn not_seen(err: &mut dyn Write, what: &str, st: &LiveStatus) -> i32 {
    let _ = writeln!(
        err,
        "sent, but the radio's view does not show it: {what}; the view shows {}",
        where_text(st)
    );
    EXIT_NOT_SEEN
}

/// One request through the session (the fence checked first), then the view until `done`: `Ok((seen, view))`.
fn request_and_poll<T: Transport>(
    s: &mut ControlSession<T>,
    op: RadioOp,
    done: impl Fn(&LiveStatus) -> bool,
    err: &mut dyn Write,
) -> Result<(bool, LiveStatus), i32> {
    if let Err(e) = s.command(|g| g.radio(op)) {
        let sent = s.commands_sent() > 0 || !matches!(e, SessionError::FenceLost(_));
        return Err(session_exit(e, sent, err));
    }
    wait_for(s, TRIES, done).map_err(|e| session_exit(e, true, err))
}

/// [`request_and_poll`], with the view not showing `what` an error (exit 6).
fn request_and_see<T: Transport>(
    s: &mut ControlSession<T>,
    op: RadioOp,
    what: &str,
    done: impl Fn(&LiveStatus) -> bool,
    err: &mut dyn Write,
) -> Result<LiveStatus, i32> {
    match request_and_poll(s, op, done, err)? {
        (true, st) => Ok(st),
        (false, st) => Err(not_seen(err, what, &st)),
    }
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

fn channel<T: Transport>(
    port: ReadOnlyGuard<T>,
    id: Identified,
    a: &SelectArgs,
    timeout: Duration,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let pre = |t: &mut dyn Transport, err: &mut dyn Write| {
        let st = status_or_refuse(t, timeout, err)?;
        if st.vfo {
            return Err(refuse(err, "the radio is in the VFO, not on a channel"));
        }
        if let Some(n) = a.n
            && (n == 0 || n > st.zone_size)
        {
            return Err(refuse(
                err,
                &format!(
                    "unknown channel: zone `{}` has {} channels, there is no position {n}",
                    st.zone_name, st.zone_size
                ),
            ));
        }
        Ok(st)
    };
    control(
        port,
        id,
        timeout,
        err,
        pre,
        |s, start, err| match go_to_channel(s, &start, a.n, a.name.as_deref(), err) {
            Ok((st, already)) => {
                let _ = writeln!(
                    out,
                    "{}{}",
                    where_text(&st),
                    if already { " (already there)" } else { "" }
                );
                0
            }
            Err(c) => c,
        },
    )
}

/// Go to a channel of the current zone (`start` is where the radio is): by position `n` (1-based), or by `name`
/// (a walk through the zone, the radio put back where it was when nothing matches). `Ok((where, already there))`;
/// `Err(exit code)` with its reason printed.
pub(crate) fn go_to_channel<T: Transport>(
    s: &mut ControlSession<T>,
    start: &LiveStatus,
    n: Option<u32>,
    name: Option<&str>,
    err: &mut dyn Write,
) -> Result<(LiveStatus, bool), i32> {
    if let Some(n) = n {
        if n == 0 || n > start.zone_size {
            let _ = writeln!(
                err,
                "unknown channel: zone `{}` has {} channels, there is no position {n}",
                start.zone_name, start.zone_size
            );
            return Err(EXIT_REFUSED);
        }
        let p = n - 1;
        return request_and_see(
            s,
            RadioOp::ZonePos(p as u16),
            &format!("position {n} in the zone"),
            |st| st.zone_pos == p,
            err,
        )
        .map(|st| (st, false));
    }
    let name = name.unwrap_or_default();
    if same_name(&start.channel_name, name) {
        return Ok((start.clone(), true));
    }
    // Walk the zone: the view names only the channel on view.
    for p in (0..start.zone_size).filter(|p| *p != start.zone_pos) {
        match request_and_see(
            s,
            RadioOp::ZonePos(p as u16),
            &format!("position {} in the zone", p + 1),
            |st| st.zone_pos == p,
            err,
        ) {
            Ok(st) if same_name(&st.channel_name, name) => return Ok((st, false)),
            Ok(_) => {}
            Err(c) => return Err(walk_failed(s, start, false, c, err)),
        }
    }
    if let Err(c) = back_to(s, start, false, err) {
        return Err(walk_failed(s, start, false, c, err));
    }
    let _ = writeln!(
        err,
        "unknown channel: no channel named `{name}` in zone `{}` (the search went through its {} channels and put \
         the radio back on `{}`)",
        start.zone_name, start.zone_size, start.channel_name
    );
    Err(EXIT_REFUSED)
}

/// A `--name` search stopped partway (exit `code`, its reason already printed): the radio may have been moved from
/// `start`. Tries to put it back (the fence checked first, as for every request), then says where it is, from the
/// view if it can still be read.
fn walk_failed<T: Transport>(
    s: &mut ControlSession<T>,
    start: &LiveStatus,
    zone: bool,
    code: i32,
    err: &mut dyn Write,
) -> i32 {
    let _ = writeln!(
        err,
        "the search stopped partway; it started on {}. Trying to put the radio back",
        where_text(start)
    );
    // its own failure, if any, is printed by `request_and_see`; the view read below says where the radio is
    let _ = back_to(s, start, zone, err);
    match s.status() {
        Ok(st) if st.zone_index == start.zone_index && st.zone_pos == start.zone_pos => {
            let _ = writeln!(
                err,
                "the radio is back where it started: {}",
                where_text(&st)
            );
        }
        Ok(st) => {
            let _ = writeln!(
                err,
                "the radio was moved and is not back where it started: it is on {}",
                where_text(&st)
            );
        }
        Err(e) => {
            let _ = writeln!(
                err,
                "the radio may have been moved and is not known to be back: its position could not be read ({e})"
            );
        }
    }
    code
}

/// Back to where `start` was (zone too when `zone`), confirmed in the view. `Err(code)` when that failed.
fn back_to<T: Transport>(
    s: &mut ControlSession<T>,
    start: &LiveStatus,
    zone: bool,
    err: &mut dyn Write,
) -> Result<i32, i32> {
    if zone {
        let z = start.zone_index;
        request_and_see(
            s,
            RadioOp::Zone(z as u16),
            "back to the starting zone",
            |st| st.zone_index == z,
            err,
        )?;
    }
    let (z, p) = (start.zone_index, start.zone_pos);
    request_and_see(
        s,
        RadioOp::ZonePos(p as u16),
        "back to the starting channel",
        |st| st.zone_index == z && st.zone_pos == p,
        err,
    )?;
    Ok(0)
}

fn zone<T: Transport>(
    port: ReadOnlyGuard<T>,
    id: Identified,
    a: &SelectArgs,
    timeout: Duration,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let pre = |t: &mut dyn Transport, err: &mut dyn Write| {
        let st = status_or_refuse(t, timeout, err)?;
        if st.vfo {
            return Err(refuse(err, "the radio is in the VFO, not on a channel"));
        }
        if let Some(n) = a.n
            && (n == 0 || n > st.zone_count)
        {
            return Err(refuse(
                err,
                &format!(
                    "unknown zone: the radio has {} zones, there is no zone {n}",
                    st.zone_count
                ),
            ));
        }
        Ok(st)
    };
    control(port, id, timeout, err, pre, |s, start, err| {
        let go = |s: &mut ControlSession<T>, z: u32, err: &mut dyn Write| {
            request_and_see(
                s,
                RadioOp::Zone(z as u16),
                &format!("zone {}", z + 1),
                |st| st.zone_index == z,
                err,
            )
        };
        if let Some(n) = a.n {
            return match go(s, n - 1, err) {
                Ok(st) => {
                    let _ = writeln!(out, "{}", where_text(&st));
                    0
                }
                Err(c) => c,
            };
        }
        let name = a.name.as_deref().unwrap_or_default();
        if same_name(&start.zone_name, name) {
            let _ = writeln!(out, "{} (already there)", where_text(&start));
            return 0;
        }
        // Walk the zones: the view names only the zone on view. The radio does not go to an empty zone; skip it.
        for z in (0..start.zone_count).filter(|z| *z != start.zone_index) {
            match request_and_poll(s, RadioOp::Zone(z as u16), |st| st.zone_index == z, err) {
                Ok((true, st)) if same_name(&st.zone_name, name) => {
                    let _ = writeln!(out, "{}", where_text(&st));
                    return 0;
                }
                Ok(_) => {}
                Err(c) => return walk_failed(s, &start, true, c, err),
            }
        }
        if let Err(c) = back_to(s, &start, true, err) {
            return walk_failed(s, &start, true, c, err);
        }
        let _ = writeln!(
            err,
            "unknown zone: no zone named `{name}` (the search went through the radio's {} zones and put it back on \
             `{}`, `{}`)",
            start.zone_count, start.zone_name, start.channel_name
        );
        EXIT_REFUSED
    })
}

fn vfo<T: Transport>(
    s: &mut ControlSession<T>,
    hz: u32,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    if let Err(c) = request_and_see(s, RadioOp::Vfo(true), "the VFO on", |st| st.vfo, err) {
        return c;
    }
    match request_and_see(
        s,
        RadioOp::VfoSet(hz),
        &format!("the VFO on {} MHz", mhz(hz)),
        |st| st.vfo && st.rx_hz == hz,
        err,
    ) {
        Ok(st) => {
            let _ = writeln!(
                out,
                "VFO, RX {} MHz, TX {} MHz",
                mhz(st.rx_hz),
                mhz(st.tx_hz)
            );
            0
        }
        Err(c) => c,
    }
}

fn mode<T: Transport>(
    s: &mut ControlSession<T>,
    a: &ModeArgs,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let (m, word) = match a.mode {
        ModeArg::Fm => (0, "fm"),
        ModeArg::Dmr => (1, "dmr"),
    };
    let op = RadioOp::Mode {
        mode: m,
        cc: a.cc.unwrap_or(0xFF),
        ts: a.ts.unwrap_or(0),
    };
    let (cc, ts) = (a.cc.map(u32::from), a.ts.map(u32::from));
    match request_and_see(
        s,
        op,
        &format!("mode {word}"),
        |st| {
            st.mode == word
                && cc.is_none_or(|c| st.cc == Some(c))
                && ts.is_none_or(|t| st.ts == Some(t))
        },
        err,
    ) {
        Ok(st) => {
            let _ = write!(out, "mode {}", st.mode);
            if let (Some(c), Some(t)) = (st.cc, st.ts) {
                let _ = write!(out, ", CC {c}, TS {t}");
            }
            let _ = writeln!(out);
            0
        }
        Err(c) => c,
    }
}

fn power<T: Transport>(
    s: &mut ControlSession<T>,
    level: PowerArg,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut st = match s.status() {
        Ok(st) => st,
        Err(e) => return session_exit(e, false, err),
    };
    let count = st.power_count.max(1);
    match level {
        PowerArg::Next => {
            let want = (st.power + 1) % count;
            match request_and_see(
                s,
                RadioOp::Power(1),
                "the next power level",
                |x| x.power == want,
                err,
            ) {
                Ok(x) => st = x,
                Err(c) => return c,
            }
        }
        PowerArg::Low => {
            // one step at a time, each seen in the view (op 7 wraps)
            for _ in 0..count {
                if st.power == 0 {
                    break;
                }
                let want = st.power - 1;
                match request_and_see(
                    s,
                    RadioOp::Power(-1),
                    "a lower power level",
                    |x| x.power == want,
                    err,
                ) {
                    Ok(x) => st = x,
                    Err(c) => return c,
                }
            }
            if st.power != 0 {
                return not_seen(err, "the lowest power level", &st);
            }
        }
    }
    let _ = writeln!(out, "power {} ({} of {count})", st.power_name, st.power + 1);
    0
}

/// The channel view's (RX, TX) tones. Read only where they are needed (`tone`, `status`): every other poll stays
/// as short as it was.
fn read_tones(t: &mut dyn Transport, timeout: Duration) -> Result<(Tone, Tone), view::ViewError> {
    view::read_channel(t, timeout).map(|c| (c.rx_tone, c.tx_tone))
}

#[allow(clippy::too_many_arguments)]
fn set_tone<T: Transport>(
    s: &mut ControlSession<T>,
    which: Which,
    t: Tone,
    now: (Tone, Tone),
    note: &str,
    timeout: Duration,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let side = match which {
        Which::Tx => "TX tone",
        Which::Rx => "RX tone",
        Which::Both => "RX and TX tones",
    };
    let seen = |(rx, tx): (Tone, Tone)| (!which.rx() || rx == t) && (!which.tx() || tx == t);
    if seen(now) {
        // as `channel` and `zone` say "(already there)": nothing to send
        let _ = writeln!(out, "{}", tone_line(now, true, note));
        return 0;
    }
    if let Err(e) = s.command(|g| g.radio(RadioOp::tone(which, t))) {
        let sent = s.commands_sent() > 0 || !matches!(e, SessionError::FenceLost(_));
        return session_exit(e, sent, err);
    }
    // the radio core takes requests from a queue: the view, until it shows the tone, at most TRIES times
    let mut tones = (Tone::None, Tone::None);
    for _ in 0..TRIES {
        tones = match read_tones(s.port(), timeout) {
            Ok(x) => x,
            Err(e) => return session_exit(SessionError::View(e), true, err),
        };
        if seen(tones) {
            let _ = writeln!(out, "{}", tone_line(tones, false, note));
            return 0;
        }
    }
    let at = match s.status() {
        Ok(st) => format!(", mode {}, {}", st.mode, where_text(&st)),
        Err(_) => String::new(),
    };
    let _ = writeln!(
        err,
        "sent, but the radio's view does not show it: {side} {}; the view shows RX tone {}, TX tone {}{at}",
        tone_text(&t),
        tone_text(&tones.0),
        tone_text(&tones.1),
    );
    EXIT_NOT_SEEN
}

fn key<T: Transport>(
    port: ReadOnlyGuard<T>,
    id: Identified,
    a: &KeyArgs,
    timeout: Duration,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let home = |t: &mut dyn Transport, err: &mut dyn Write| -> Result<(), i32> {
        match view::read_link(t, timeout) {
            Ok(l) if l.screen == "home" => Ok(()),
            Ok(l) => Err(refuse(
                err,
                &format!(
                    "the radio is on screen `{}`, not home: a key is sent only on the home screen",
                    l.screen
                ),
            )),
            Err(e) => Err(refuse(err, &format!("reading the link view: {e}"))),
        }
    };
    let pre = |t: &mut dyn Transport, err: &mut dyn Write| {
        home(t, err)?;
        status_or_refuse(t, timeout, err)
    };
    control(port, id, timeout, err, pre, |s, start, err| {
        let action = match a.action {
            KeyArg::Up => KeyAction::Up,
            KeyArg::Down => KeyAction::Down,
            KeyArg::Back => KeyAction::Back,
        };
        let g = if a.long {
            Gesture::Long
        } else {
            Gesture::Press
        };
        // the fence, then the home screen again, right before the key
        let check = |t: &mut dyn Transport| match view::read_link(t, timeout) {
            Ok(l) if l.screen == "home" => Ok(()),
            Ok(l) => Err(format!(
                "the radio is on screen `{}`, not home: a key is sent only on the home screen",
                l.screen
            )),
            Err(e) => Err(format!("reading the link view: {e}")),
        };
        if let Err(e) = s.key_if(action, g, check) {
            let sent = matches!(e, SessionError::Control(_));
            return session_exit(e, sent, err);
        }
        // up and down move between channels on the home screen: see it when the zone has more than one
        let moves = action != KeyAction::Back && !start.vfo && start.zone_size > 1;
        let r = wait_for(s, TRIES, |st| {
            !moves || st.zone_pos != start.zone_pos || st.zone_index != start.zone_index
        });
        match r {
            Ok((true, st)) => {
                let _ = writeln!(out, "key {:?} sent; {}", a.action, where_text(&st));
                0
            }
            Ok((false, st)) => not_seen(err, "the channel to move", &st),
            Err(e) => session_exit(e, true, err),
        }
    })
}

/// The status, and the build (`live status` reads it for rung D: the test tone, voice capture, the firmware).
fn print_status(
    s: &LiveStatus,
    build: &Result<view::Build, String>,
    scan: &Result<crate::onair::ScanState, String>,
    tones: &Result<(Tone, Tone), String>,
    json: bool,
    out: &mut dyn Write,
) {
    let fence = match s.fence {
        Fence::BlockAll => "block".to_string(),
        Fence::Off => "off".to_string(),
        Fence::List(n) => format!("list:{n}"),
    };
    if json {
        let call = |c: &view::Call| serde_json::json!({"src": c.src, "dst": c.dst, "group": c.group, "ms": c.ms, "rssi_dbm": c.rssi_dbm});
        let v = serde_json::json!({
            "state": s.state,
            "fence": fence,
            "fence_refused": s.refused,
            "mode": s.mode,
            "vfo": s.vfo,
            "zone": {"number": s.zone_index + 1, "of": s.zone_count, "name": s.zone_name},
            "channel": {"position": s.zone_pos + 1, "of": s.zone_size, "number": s.channel_number,
                        "name": s.channel_name},
            "rx_hz": s.rx_hz,
            "tx_hz": s.tx_hz,
            "power": {"level": s.power + 1, "of": s.power_count, "name": s.power_name},
            "cc": s.cc,
            "ts": s.ts,
            "tones": match tones {
                Ok((rx, tx)) => serde_json::json!({"rx": tone_json(rx), "tx": tone_json(tx)}),
                Err(e) => serde_json::json!({"error": e}),
            },
            "screen": s.screen,
            "scan": match scan {
                Ok(crate::onair::ScanState::Off) => serde_json::json!({"state": "off"}),
                Ok(crate::onair::ScanState::Scanning(v)) => serde_json::json!({"state": v}),
                Ok(crate::onair::ScanState::Dual { a, b }) => {
                    serde_json::json!({"state": "dual", "dual": {"a": a, "b": b}})
                }
                Err(e) => serde_json::json!({"error": e}),
            },
            "uptime_ms": s.uptime_ms,
            "call": s.call.as_ref().map(call),
            "last": s.last.map(|l| serde_json::json!({"src": l.src, "dst": l.dst, "group": l.group,
                                                      "heard_at_ms": l.heard_at_ms})),
            "features": build.as_ref().ok().map(|b| serde_json::json!({
                "test_tone": b.features.test_tone, "voice_capture": b.features.voice_capture})),
            "firmware": build.as_ref().ok().map(|b| serde_json::json!({"git": b.git, "release": b.release})),
            "build_error": build.as_ref().err(),
        });
        let _ = writeln!(out, "{v}");
        return;
    }
    let _ = writeln!(
        out,
        "zone:     {}/{} {}",
        s.zone_index + 1,
        s.zone_count,
        s.zone_name
    );
    if s.vfo {
        let _ = writeln!(out, "channel:  VFO");
    } else {
        let _ = writeln!(
            out,
            "channel:  {}/{} {} (#{})",
            s.zone_pos + 1,
            s.zone_size,
            s.channel_name,
            s.channel_number
        );
    }
    let _ = writeln!(out, "rx / tx:  {} / {} MHz", mhz(s.rx_hz), mhz(s.tx_hz));
    let _ = write!(out, "mode:     {}", s.mode);
    if let (Some(c), Some(t)) = (s.cc, s.ts) {
        let _ = write!(out, ", CC {c}, TS {t}");
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "power:    {} ({} of {})",
        s.power_name,
        s.power + 1,
        s.power_count
    );
    match tones {
        Ok((rx, tx)) => {
            let _ = writeln!(out, "tones:    RX {}, TX {}", tone_text(rx), tone_text(tx));
        }
        Err(e) => {
            let _ = writeln!(out, "tones:    could not be read ({e})");
        }
    }
    let _ = writeln!(out, "state:    {}", s.state);
    let _ = writeln!(out, "tx fence: {}", fence_text(s.fence, s.refused));
    let _ = writeln!(out, "screen:   {}", s.screen);
    match scan {
        Ok(st) => {
            let _ = writeln!(out, "scan:     {}", st.text());
        }
        Err(e) => {
            let _ = writeln!(out, "scan:     could not be read ({e})");
        }
    }
    match build {
        Ok(b) => {
            let yes = |v: bool| if v { "yes" } else { "no" };
            let _ = writeln!(
                out,
                "features: test tone {} (DMR in VERSION features), voice capture {} (vcap.built)",
                yes(b.features.test_tone),
                yes(b.features.voice_capture)
            );
            let _ = writeln!(
                out,
                "firmware: git {}{}",
                if b.git.is_empty() { "?" } else { &b.git },
                b.release
                    .as_deref()
                    .map_or(String::new(), |r| format!(", release {r}"))
            );
        }
        Err(e) => {
            let _ = writeln!(out, "features: could not be read ({e})");
        }
    }
    match (&s.call, &s.last) {
        (Some(c), _) => {
            let _ = writeln!(out, "call:     {} (now)", call_text(c.src, c.dst, c.group));
        }
        (None, Some(l)) => {
            let _ = writeln!(out, "last:     {}", call_text(l.src, l.dst, l.group));
        }
        (None, None) => {
            let _ = writeln!(out, "last:     none heard");
        }
    }
}

fn call_text(src: u32, dst: u32, group: bool) -> String {
    format!(
        "src={src} dst={dst} {}",
        if group { "group" } else { "private" }
    )
}

/// A received call being followed.
#[derive(Debug, Clone, Copy)]
struct Heard {
    src: u32,
    dst: u32,
    group: bool,
    first: Instant,
    last: Instant,
    max_ms: u32,
    peak_rssi: Option<i32>,
}

impl Heard {
    fn who(&self) -> (u32, u32, bool) {
        (self.src, self.dst, self.group)
    }

    fn same(&self, src: u32, dst: u32, group: bool) -> bool {
        (self.src, self.dst, self.group) == (src, dst, group)
    }

    /// The longer of the radio's `call.ms` (published in whole seconds) and the time this poll saw it.
    fn ms(&self) -> u32 {
        let seen =
            u32::try_from(self.last.duration_since(self.first).as_millis()).unwrap_or(u32::MAX);
        self.max_ms.max(seen)
    }
}

/// One call: `(src, dst, group)`, its length (`None`: not known), its peak RSSI, still going.
fn print_call(
    out: &mut dyn Write,
    json: bool,
    (src, dst, group): (u32, u32, bool),
    ms: Option<u32>,
    rssi: Option<i32>,
    ongoing: bool,
) {
    if json {
        let v = serde_json::json!({"src": src, "dst": dst, "group": group, "ms": ms, "rssi_dbm": rssi,
                                   "ongoing": ongoing});
        let _ = writeln!(out, "{v}");
    } else {
        let _ = write!(out, "call {}", call_text(src, dst, group));
        match ms {
            Some(ms) => {
                let _ = write!(out, " ms={ms}");
            }
            None => {
                let _ = write!(out, " ms=? (under a second, seen only once it ended)");
            }
        }
        if let Some(r) = rssi {
            let _ = write!(out, " rssi={r}dBm");
        }
        if ongoing {
            let _ = write!(out, " (still going)");
        }
        let _ = writeln!(out);
    }
    let _ = out.flush();
}

/// `watch` gives up after this many failed reads in a row.
const WATCH_MAX_ERRORS: u32 = 5;

/// `watch`: polls `dmr_call` every `env.poll` and prints each received call once it ends (our own transmissions
/// left out: `call.*` shows those too). A call too short for `call.*` to show (`call.ms` is published in whole
/// seconds) still shows in `last.*` once it ends, without a duration.
fn watch<T: Transport>(
    port: &mut ReadOnlyGuard<T>,
    a: &WatchArgs,
    env: &LiveEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let timeout = env.timeout;
    let mut own = None;
    for i in 1..=WATCH_MAX_ERRORS {
        match view::read_dmr(port, timeout) {
            Ok(d) => {
                own = Some(d.own_id);
                break;
            }
            Err(e) if i == WATCH_MAX_ERRORS => {
                let _ = writeln!(
                    err,
                    "warning: the radio's own DMR ID could not be read ({e}): its own transmissions may be printed \
                     as received calls"
                );
            }
            Err(_) => std::thread::sleep(env.poll),
        }
    }
    let started = Instant::now();
    let deadline = a.secs.map(|s| started + Duration::from_secs(s));
    let mut cur: Option<Heard> = None;
    let mut ended: Option<Heard> = None;
    let mut last_at: Option<u32> = None;
    let mut first = true;
    let mut uptime: Option<u64> = None;
    let mut failures = 0u32;
    loop {
        let read = view::read_dmr_call_view(port, timeout)
            .and_then(|v| view::read_link(port, timeout).map(|l| (v, l)));
        let (v, link) = match read {
            Ok(r) => {
                failures = 0;
                r
            }
            Err(e) => {
                // one dropped reply must not end a long watch: report it, give up only after several in a row
                failures += 1;
                let _ = writeln!(
                    err,
                    "reading the radio's view failed ({failures} of {WATCH_MAX_ERRORS} in a row): {e}"
                );
                if failures >= WATCH_MAX_ERRORS {
                    let _ = writeln!(err, "stopped watching: the radio does not answer");
                    return EXIT_REFUSED;
                }
                std::thread::sleep(env.poll);
                continue;
            }
        };
        let now = Instant::now();
        if uptime.is_some_and(|u| link.uptime_ms < u) {
            // a restart: the call in progress is cut, and the radio's TX fence is cleared
            let fence = view::read_core(port, timeout)
                .map(|c| fence_text(c.fence, c.refused))
                .unwrap_or_else(|e| format!("unknown ({e})"));
            let after = now.duration_since(started).as_secs_f64();
            if a.json {
                let j = serde_json::json!({"event": "restart", "after_s": after,
                                           "uptime_ms": link.uptime_ms, "fence": fence});
                let _ = writeln!(out, "{j}");
            } else {
                let _ = writeln!(
                    out,
                    "radio restarted {after:.1} s into the watch (its clock went back from {} ms to {} ms); TX \
                     fence now: {fence}",
                    uptime.unwrap_or_default(),
                    link.uptime_ms
                );
            }
            let _ = out.flush();
            cur = None;
            ended = None;
        }
        uptime = Some(link.uptime_ms);
        match v.call.filter(|c| own != Some(c.src)) {
            Some(c) => match &mut cur {
                Some(h) if h.same(c.src, c.dst, c.group) => {
                    h.last = now;
                    h.max_ms = h.max_ms.max(c.ms);
                    h.peak_rssi = match (h.peak_rssi, c.rssi_dbm) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                }
                _ => {
                    if let Some(h) = cur.take() {
                        print_call(out, a.json, h.who(), Some(h.ms()), h.peak_rssi, false);
                        ended = Some(h);
                    }
                    cur = Some(Heard {
                        src: c.src,
                        dst: c.dst,
                        group: c.group,
                        first: now,
                        last: now,
                        max_ms: c.ms,
                        peak_rssi: c.rssi_dbm,
                    });
                }
            },
            None => {
                if let Some(h) = cur.take() {
                    print_call(out, a.json, h.who(), Some(h.ms()), h.peak_rssi, false);
                    ended = Some(h);
                }
            }
        }
        let at = v.last.map(|l| l.heard_at_ms);
        if first {
            // a call heard before the watch started is not printed
            last_at = at;
            first = false;
        } else if at != last_at {
            last_at = at;
            if let Some(l) = v.last {
                let seen = ended.is_some_and(|h| h.same(l.src, l.dst, l.group))
                    || cur.is_some_and(|h| h.same(l.src, l.dst, l.group));
                if !seen && own != Some(l.src) {
                    print_call(out, a.json, (l.src, l.dst, l.group), None, None, false);
                }
                ended = None;
            }
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            if let Some(h) = cur {
                print_call(out, a.json, h.who(), Some(h.ms()), h.peak_rssi, true);
            }
            return 0;
        }
        std::thread::sleep(env.poll);
    }
}

/// `tx-fence off`: shows the fence, asks for the typed word, then opens a control session (the fence set and
/// confirmed blocking first, as for every control command) and lifts it with the transmit permission
/// ([`onair::lift_fence`]), confirmed in the view.
fn fence_off<T: Transport>(
    mut port: ReadOnlyGuard<T>,
    id: Identified,
    env: &mut LiveEnv<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let core = match view::read_core(&mut port, env.timeout) {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(err, "reading the core view: {e}; nothing was sent");
            return EXIT_REFUSED;
        }
    };
    let _ = writeln!(out, "tx fence: {}", fence_text(core.fence, core.refused));
    if core.fence == Fence::Off {
        let _ = writeln!(out, "nothing to lift: the radio may already transmit");
        return 0;
    }
    let _ = writeln!(
        out,
        "Lifting the fence lets the radio transmit again: its own PTT, and anything it sends by itself. You, the \
         operator, are responsible for what it transmits."
    );
    let mut o = Tty::new(&mut *out, env.stdout_tty);
    let ok = match onair::confirm_transmit(&mut env.input, &mut o) {
        Ok(ok) => ok,
        Err(e @ ConfirmError::NotATerminal(_)) => {
            let _ = writeln!(err, "{e}; nothing was sent");
            return EXIT_USAGE;
        }
        Err(e) => {
            let _ = writeln!(err, "{e}; nothing was sent, the fence is still on");
            return EXIT_NOT_CONFIRMED;
        }
    };
    let mut s = match ControlSession::open_identified(port, id, env.timeout) {
        Ok(s) => s,
        Err(e) => {
            drop(ok);
            return session_exit(e, false, err);
        }
    };
    match onair::lift_fence(&mut s, ok) {
        Ok(()) => {
            let _ = writeln!(
                out,
                "tx fence: off. The radio may transmit again, its own PTT included"
            );
            0
        }
        Err(e) => {
            let _ = writeln!(err, "lifting the TX fence: {e}");
            let _ = writeln!(
                err,
                "{}",
                match view::read_core(s.port(), env.timeout) {
                    Ok(c) => format!("tx fence now: {}", fence_text(c.fence, c.refused)),
                    Err(e) => format!("tx fence now: unknown ({e})"),
                }
            );
            EXIT_NOT_SEEN
        }
    }
}
