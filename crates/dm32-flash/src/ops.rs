//! The flash operations over a configured [`StubLink`]: the backup, the write (and restore) of a [`WritePlan`] with its
//! journal, the verify, the bootloader check, and the identity check after the restart. The gates that decide whether
//! any of it may run are `rf-tui`'s (`src/gates/flash.rs`); nothing here mints a [`crate::permit::FlashPermit`].
//!
//! - **Backup** ([`backup`]): the whole program flash (1 MB) and the calibration area of the data flash
//!   (0..0xC9000), each read checked sector by sector against the radio's own CRCs (SUMS: [`StubLink::read`]), the
//!   calibration found as `c7000.js` `findCalibration` (the page whose last byte is 2), else the decoded fallback copy
//!   at 0x710000 (`hardware-dm32.md` 10, line 1278: 0x175 bytes, header `00 40 00 47 FF FF FF FF`), else missing;
//!   optionally the whole 16 MB data flash.
//! - **Write** ([`write`]): the bootloader's SHA-256 (0xC000 bytes) first; the journal saved before the first sector;
//!   each planned sector written and its read-back CRC compared, up to 3 attempts (`stub.js` `writeProgram`); then a
//!   full SUMS verify of the whole target (every sector, written or not); the bootloader's SHA-256 again, a change
//!   reported loudly ([`check_bootloader`]); the journal removed only after all of that passed (`c7000ui.js`
//!   `guardedWrite`).
//! - **After the restart** ([`verify_after_restart`]): about 9 s, then VERSION; `git=` against the git string read
//!   from the image's own bytes ([`identity`]), and the codec present (`c7000ui.js` `doneView`: not `absent`/`none`).
//!   A radio that stays silent is [`After::Silent`] (the DM-32UV's host link is often silent after a stub reset: power
//!   cycle it and check again), never a success.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::bundle::{self, Bundle, BundleMeta, Calibration, Part, Radio, What};
use crate::journal::{Journal, JournalStore};
use crate::map;
use crate::plan::{APP_OFF, PROG_LEN, WritePlan, hex};
use crate::stub::{Mem, SECTOR, SectorSum, StubError, StubLink, StubWriter, WINDOW};
use dm32_proto::debuglink::CMD_VERSION;
use dm32_proto::lz4::crc32;
use dm32_proto::session::DebugLink;
use dm32_proto::transport::Transport;

/// The calibration area of the data flash: the stock codeplug's pages (`registry.json` "dm32" `calibration.area`).
pub const CAL_AREA: u32 = 0xC9000;
/// The id of the calibration page (its last byte).
pub const CAL_PAGE_ID: u8 = 2;
/// The decoded fallback copy: its length and header (`hardware-dm32.md` 1278).
pub const CAL_FALLBACK_LEN: usize = 0x175;
pub const CAL_FALLBACK_HEADER: [u8; 8] = [0x00, 0x40, 0x00, 0x47, 0xFF, 0xFF, 0xFF, 0xFF];
/// Attempts at one sector before the write stops (`stub.js` `writeProgram`).
pub const ATTEMPTS: usize = 3;

/// What a backup reads besides the program flash and the calibration.
#[derive(Debug, Clone, Copy, Default)]
pub struct BackupOpts {
    /// The whole 16 MB data flash (`data-memory.bin`): many minutes at 115200 baud.
    pub data_flash: bool,
    /// The radio may hold a half-written image (a flash journal is recorded, or it was reached through the boot ROM):
    /// the bundle is marked `taken_during_recovery` and never satisfies the backup gate.
    pub during_recovery: bool,
}

/// `XXXXXXXX-XXXXXXXX-XXXXXXXX`, as `rf-tui info` prints a chip UID.
pub fn uid_string(uid: &[u32; 3]) -> String {
    format!("{:08X}-{:08X}-{:08X}", uid[0], uid[1], uid[2])
}

/// The first 4 KB page from 0x1000 whose last byte is the calibration id, within [`CAL_AREA`] (`c7000.js`
/// `findCalibration`): its address, or `None`.
pub fn find_calibration(area: &[u8]) -> Option<u32> {
    let end = area.len().min(CAL_AREA as usize);
    (0x1000..)
        .step_by(0x1000)
        .take_while(|a| a + 0x1000 <= end)
        .find(|a| area[a + 0xFFF] == CAL_PAGE_ID)
        .map(|a| a as u32)
}

/// Back up the radio: program flash and calibration (and the data flash if asked), every read checked against the
/// radio's sums. The bundle records the chip UID when the connection knew one, the bootloader's SHA-256 and the
/// firmware VERSION reported. Not saved here (see [`save_bundle`]).
pub fn backup(link: &mut StubLink<'_>, opts: &BackupOpts) -> Result<Bundle, StubError> {
    let prog = link
        .read(Mem::Prog, 0, PROG_LEN as usize / SECTOR)?
        .concat();
    let data = if opts.data_flash {
        Some(
            link.read(Mem::Data, 0, Mem::Data.size() as usize / SECTOR)?
                .concat(),
        )
    } else {
        None
    };
    let area = match &data {
        Some(d) => d[..CAL_AREA as usize].to_vec(),
        None => link
            .read(Mem::Data, 0, CAL_AREA as usize / SECTOR)?
            .concat(),
    };
    let cal = match find_calibration(&area) {
        Some(addr) => Calibration::Found {
            addr,
            page: area[addr as usize..addr as usize + 0x1000].to_vec(),
        },
        None => {
            let fb = link.read(Mem::Data, bundle::CAL_FALLBACK_ADDR, 1)?;
            if fb[0][..8] == CAL_FALLBACK_HEADER {
                Calibration::Fallback(fb[0][..CAL_FALLBACK_LEN].to_vec())
            } else {
                Calibration::Missing
            }
        }
    };
    let origin = link.origin().clone();
    let radio = Radio {
        board: map::BOARD_ID.into(),
        name: map::BOARD_NAME.into(),
        model: map::MODEL.into(),
        chip: origin.chip_uid.as_ref().map(uid_string),
        jedec: link
            .jedec()
            .map(|j| format!("progmem {}, data {}", j.prog, j.data)),
        bootloader_sha256: Some(hex(&Sha256::digest(&prog[..APP_OFF as usize]))),
    };
    let firmware_now = match &origin.version {
        Some(v) => json!({
            "kind": "rfoundry",
            "git": v.git,
            "codec": v.codec,
            "features": v.features.join(","),
        }),
        None => json!({ "kind": "unknown", "version": null }),
    };
    let mut meta = BundleMeta::new(radio, firmware_now);
    if opts.during_recovery {
        meta.taken_during_recovery = true;
        meta.notes.push(
            "taken during a recovery: the radio may have held a half-written image; this bundle never satisfies \
             rf-tui's backup gate"
                .into(),
        );
    }
    meta.notes.push(format!(
        "rf-tui backup through the {} path: program flash 1 MB{}",
        match origin.how {
            crate::handoff::Entry::BootRom => "boot ROM",
            crate::handoff::Entry::DebugLink => "debug link",
            crate::handoff::Entry::AlreadyRunning => "running loader",
        },
        if data.is_some() {
            ", data flash 16 MB"
        } else {
            ""
        }
    ));
    let mut parts = vec![Part {
        file: "program-memory.bin".into(),
        what: What::Progmem,
        addr: map::PROG_BASE,
        complete: true,
        data: prog,
    }];
    if let Some(d) = data {
        parts.push(Part {
            file: "data-memory.bin".into(),
            what: What::Data,
            addr: 0,
            complete: true,
            data: d,
        });
    }
    Ok(Bundle::new(meta, parts).with_calibration(cal))
}

/// Save `b` in `dir` as `DM32UV_Backup_<UTC stamp>.zip` (`backup.js` `bundleName`'s shape, with the time), a `_2`,
/// `_3`, ... suffix when the name is taken: never overwrites ([`bundle::write_bundle`]), mode 0600.
pub fn save_bundle(dir: &Path, b: &Bundle) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let stamp: String = b
        .meta
        .created
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == 'T')
        .take(15)
        .collect();
    for n in 1..1000 {
        let name = if n == 1 {
            format!("DM32UV_Backup_{stamp}Z.zip")
        } else {
            format!("DM32UV_Backup_{stamp}Z_{n}.zip")
        };
        let p = dir.join(name);
        match bundle::write_bundle(&p, b) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            r => return r.map(|()| p),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free backup name in 999 tries",
    ))
}

/// The radio's sums for `count` program flash sectors from `base`, in windows of [`WINDOW`].
pub fn sums_over(
    link: &mut StubLink<'_>,
    base: u32,
    count: usize,
) -> Result<Vec<SectorSum>, StubError> {
    let mut out = Vec::with_capacity(count);
    for w in (0..count).step_by(WINDOW) {
        let n = WINDOW.min(count - w);
        out.extend(link.sums(Mem::Prog, base + (w * SECTOR) as u32, n)?);
    }
    Ok(out)
}

/// The radio's codec slot (0x030E8000 to the end of the program flash), read and checked.
pub fn read_slot(link: &mut StubLink<'_>) -> Result<Vec<u8>, StubError> {
    let off = crate::plan::SLOT_OFF;
    Ok(link
        .read(Mem::Prog, off, (PROG_LEN - off) as usize / SECTOR)?
        .concat())
}

/// SHA-256 of the bootloader (program flash 0..0xC000), hex.
pub fn bootloader_sha256(link: &mut StubLink<'_>) -> Result<String, StubError> {
    let b = link.read(Mem::Prog, 0, APP_OFF as usize / SECTOR)?.concat();
    Ok(hex(&Sha256::digest(&b)))
}

/// The bootloader's hash after a write must be its hash before (`c7000ui.js` `guardedWrite`).
pub fn check_bootloader(before: &str, after: &str) -> Result<(), WriteError> {
    if before == after {
        Ok(())
    } else {
        Err(WriteError::BootloaderChanged {
            before: before.into(),
            after: after.into(),
            unrecorded: None,
        })
    }
}

/// Where a write is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// The sector being written (program flash offset).
    pub addr: u32,
    /// Sectors written so far, and of how many.
    pub done: usize,
    pub total: usize,
    /// 1 for a first write, 2 and 3 for a sector written again after a wrong read-back.
    pub attempt: usize,
}

/// A write that ran and verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteReport {
    /// The sectors written, in order.
    pub written: Vec<u32>,
    /// Sectors of the target the radio already held.
    pub same: usize,
    /// Writes repeated after a wrong read-back.
    pub rewrites: usize,
    /// The bootloader's SHA-256, the same before and after.
    pub bootloader_sha256: String,
    /// Sectors the full verify compared (the whole target).
    pub verified: usize,
}

#[derive(Debug)]
pub enum WriteError {
    /// The stub failed (no reply: a power cut or a pulled cable; a refusal), at a sector or around the write.
    Stub { addr: Option<u32>, err: StubError },
    /// A sector read back wrong after [`ATTEMPTS`] writes.
    ReadBack { addr: u32, attempts: usize },
    /// The full verify found sectors that differ from the plan.
    Verify { sectors: Vec<u32> },
    BootloaderChanged {
        before: String,
        after: String,
        /// Why the failure could not be recorded in the journal (`None`: recorded, or not yet tried).
        unrecorded: Option<String>,
    },
    /// The journal could not be written or removed.
    Journal(io::Error),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let abs = |a: u32| map::PROG_BASE + a;
        match self {
            WriteError::Stub { addr: Some(a), err } => {
                write!(f, "writing sector 0x{:08X}: {err}", abs(*a))
            }
            WriteError::Stub { addr: None, err } => write!(f, "{err}"),
            WriteError::ReadBack { addr, attempts } => write!(
                f,
                "sector 0x{:08X} reads back wrong after {attempts} writes: the write stopped there",
                abs(*addr)
            ),
            WriteError::Verify { sectors } => write!(
                f,
                "verify after write: sectors differ at {}",
                sectors
                    .iter()
                    .map(|a| format!("0x{:08X}", abs(*a)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            WriteError::BootloaderChanged {
                before,
                after,
                unrecorded,
            } => {
                write!(
                    f,
                    "BOOTLOADER CHANGED: its SHA-256 was {before} before the write and is {after} after. No write is \
                     ever sent below 0x0300C000 (the plan, the stub writer and the stub all refuse it), so this is a \
                     read fault or a radio fault: do not switch the radio off, keep this output and report it"
                )?;
                if let Some(e) = unrecorded {
                    write!(
                        f,
                        ". The failure could NOT be recorded in the flash journal ({e}): do not flash this radio \
                         again until it has been looked at"
                    )?;
                }
                Ok(())
            }
            WriteError::Journal(e) => write!(f, "the flash journal: {e}"),
        }
    }
}

impl std::error::Error for WriteError {}

/// A write that failed: why, and how many WRITE requests had gone out (0: nothing was written to the flash).
#[derive(Debug)]
pub struct WriteFailure {
    pub error: WriteError,
    pub sent: usize,
}

impl fmt::Display for WriteFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.error)
    }
}

impl std::error::Error for WriteFailure {}

impl From<StubError> for WriteError {
    fn from(err: StubError) -> Self {
        WriteError::Stub { addr: None, err }
    }
}

/// Run `plan` through the writer (see the module docs for the order). `journal` is saved to `store` before the
/// first sector when there is anything to write, and `store` is cleared once the verify and the bootloader check have
/// passed; any failure leaves it in place for recovery. A changed bootloader is recorded in the journal (its
/// `failure`), so no re-run can clear it.
pub fn write(
    mut w: StubWriter<'_, '_>,
    plan: &WritePlan,
    store: &JournalStore,
    journal: &Journal,
    progress: &mut dyn FnMut(Progress),
) -> Result<WriteReport, WriteFailure> {
    let mut sent = 0;
    let fail = |error: WriteError, sent: usize| WriteFailure { error, sent };
    // a recovery through the boot ROM knows no chip UID: the interrupted run's, for the same image, is kept
    let mut journal = journal.clone();
    if journal.chip_uid.is_none()
        && let Ok(Some(old)) = store.load()
        && old.kind == journal.kind
        && old.image_sha256 == journal.image_sha256
    {
        journal.chip_uid = old.chip_uid;
    }
    let journal = &journal;
    let before = bootloader_sha256(w.link()).map_err(|e| fail(e.into(), 0))?;
    if !plan.is_empty() {
        store
            .save(journal)
            .map_err(|e| fail(WriteError::Journal(e), 0))?;
    }
    let total = plan.sectors.len();
    let mut rewrites = 0;
    for (i, &a) in plan.sectors.iter().enumerate() {
        let sec = plan.sector(a);
        let want = crc32(sec);
        for attempt in 1..=ATTEMPTS {
            progress(Progress {
                addr: a,
                done: i,
                total,
                attempt,
            });
            sent += 1;
            let crc = w
                .write_sector(a, sec)
                .map_err(|err| fail(WriteError::Stub { addr: Some(a), err }, sent))?;
            if crc == want {
                break;
            }
            if attempt == ATTEMPTS {
                return Err(fail(
                    WriteError::ReadBack {
                        addr: a,
                        attempts: ATTEMPTS,
                    },
                    sent,
                ));
            }
            rewrites += 1;
        }
    }
    progress(Progress {
        addr: plan.sectors.last().copied().unwrap_or(plan.base),
        done: total,
        total,
        attempt: 0,
    });
    let sums = sums_over(w.link(), plan.base, plan.span()).map_err(|e| fail(e.into(), sent))?;
    assert_eq!(sums.len(), plan.span(), "sums_over answers every sector");
    let bad: Vec<u32> = plan
        .target
        .chunks(SECTOR)
        .zip(&sums)
        .enumerate()
        .filter(|(_, (want, s))| crc32(want) != s.crc)
        .map(|(i, _)| plan.base + (i * SECTOR) as u32)
        .collect();
    if !bad.is_empty() {
        return Err(fail(WriteError::Verify { sectors: bad }, sent));
    }
    let after = bootloader_sha256(w.link()).map_err(|e| fail(e.into(), sent))?;
    if let Err(mut e) = check_bootloader(&before, &after) {
        // kept, with the failure in it: a re-run (which would find nothing to write) must not erase it
        let mut j = journal.clone();
        j.failure = Some(e.to_string());
        if let (Err(why), WriteError::BootloaderChanged { unrecorded, .. }) =
            (store.save(&j), &mut e)
        {
            *unrecorded = Some(why.to_string());
        }
        return Err(fail(e, sent));
    }
    store
        .clear()
        .map_err(|e| fail(WriteError::Journal(e), sent))?;
    Ok(WriteReport {
        written: plan.sectors.clone(),
        same: plan.span() - total,
        rewrites,
        bootloader_sha256: after,
        verified: plan.span(),
    })
}

/// The radio's identity after the restart, against the image written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    /// VERSION's `git=` is the git string found in the image.
    Matched,
    /// It is something else: what the radio says.
    Mismatch(String),
    /// The image carries no git string to compare (never counted as a match).
    NotChecked,
}

impl fmt::Display for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Identity::Matched => f.write_str("identity matched (VERSION git= is the image's own git string)"),
            Identity::Mismatch(g) => write!(
                f,
                "IDENTITY MISMATCH: the radio says git={g}, which is not the git string in the image written"
            ),
            Identity::NotChecked => f.write_str(
                "identity not checked: the image carries no git string to compare VERSION's git= with (the flash \
                 contents were verified byte for byte)",
            ),
        }
    }
}

/// `version_git` (VERSION's `git=`) against the git string read from the image (`None`: not found in it).
pub fn identity(image_git: Option<&str>, version_git: &str) -> Identity {
    match image_git {
        None => Identity::NotChecked,
        Some(g) if g == version_git => Identity::Matched,
        Some(_) => Identity::Mismatch(version_git.to_owned()),
    }
}

/// Whether VERSION's `codec=` says a codec is there (`c7000ui.js` `doneView`: present and not `absent` or `none`).
pub fn codec_present(codec: Option<&str>) -> bool {
    matches!(codec, Some(c) if !c.is_empty() && c != "absent" && c != "none")
}

/// What the radio said after the restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum After {
    Answered {
        identity: Identity,
        git: String,
        codec: Option<String>,
    },
    /// Nothing answered VERSION: power-cycle the radio and check again.
    Silent,
}

impl After {
    /// Identity matched and a codec present: (2) and (3) of the success rule (design 5.7).
    pub fn is_success(&self) -> bool {
        matches!(self, After::Answered { identity: Identity::Matched, codec, .. } if codec_present(codec.as_deref()))
    }
}

/// The waits after the stub's restart.
#[derive(Debug, Clone, Copy)]
pub struct RestartTiming {
    /// Before the first VERSION: the boot ROM's window and the firmware's start (design 5.7: about 9 s).
    pub boot_wait: Duration,
    /// How long VERSION is tried after that.
    pub probe_for: Duration,
    /// Each VERSION's wait for its reply.
    pub reply: Duration,
}

impl Default for RestartTiming {
    fn default() -> Self {
        Self {
            boot_wait: Duration::from_secs(9),
            probe_for: Duration::from_secs(6),
            reply: Duration::from_secs(1),
        }
    }
}

/// After the stub's restart (the link is gone): wait, then VERSION until it answers or the time is up; its `git=`
/// against `image_git` and its codec.
pub fn verify_after_restart(
    t: &mut dyn Transport,
    image_git: Option<&str>,
    timing: &RestartTiming,
) -> After {
    std::thread::sleep(timing.boot_wait);
    probe(t, image_git, timing)
}

/// The seq of the VERSION probe: the first from 0x41 (above every stub op, as the hand-off's own probe) whose frame
/// holds no stream hazard (`handoff::clean_seq`).
pub fn probe_seq() -> u8 {
    crate::handoff::clean_seq(0x41, CMD_VERSION, &[]).expect("some seq frames VERSION cleanly")
}

/// VERSION until it answers or `timing.probe_for` passes (no initial wait: after a power cycle the caller has waited).
pub fn probe(t: &mut dyn Transport, image_git: Option<&str>, timing: &RestartTiming) -> After {
    let until = Instant::now() + timing.probe_for;
    loop {
        if let Ok(r) = DebugLink::new(&mut *t, timing.reply)
            .with_seq(probe_seq())
            .request(CMD_VERSION, &[])
            && let Some(v) = std::str::from_utf8(&r)
                .ok()
                .and_then(|s| dm32_proto::version::parse(s).ok())
        {
            return After::Answered {
                identity: identity(image_git, &v.git),
                git: v.git,
                codec: v.codec,
            };
        }
        if Instant::now() >= until {
            return After::Silent;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
