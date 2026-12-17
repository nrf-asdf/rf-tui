//! The known-good list: which upstream RadioFoundry builds rf-tui may write to, per area (codeplug writes, ID
//! database writes, live control). rf-tui reads it to decide access; the daily job (Task 5) writes it.
//!
//! A build is known-good for an area when its 8-hex git (as VERSION's `git=` reports it) is in an epoch of that area
//! whose id the rf-tui build supports. The waivers are the job's input (it admits the commits they cover into an
//! epoch's `gits`); access never reads them.
//!
//! [`parse`] takes a file whole or not at all: a malformed file is never partly applied.

use serde::{Deserialize, Serialize};

pub mod watch;

/// What an epoch gates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Area {
    /// Codeplug writes (CLI, TUI, CSV import into a write).
    Codeplug,
    /// `iddb write`.
    Iddb,
    /// Live control and `test` (not `live status`, `watch` or `tx-fence status`, which are reads).
    Live,
}

impl Area {
    /// The area as the list names it: `codeplug`, `iddb` or `live`.
    pub fn name(self) -> &'static str {
        match self {
            Area::Codeplug => "codeplug",
            Area::Iddb => "iddb",
            Area::Live => "live",
        }
    }
}

/// The list, as [`parse`] accepts it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct List {
    /// Always 1: [`parse`] refuses any other.
    pub format: u32,
    /// When the list was written, RFC 3339 UTC as `YYYY-MM-DDTHH:MM:SSZ` (so that comparing the text compares the
    /// times: [`newest`]).
    pub updated: String,
    /// The newest upstream commit the job examined.
    pub upstream_head: String,
    #[serde(rename = "epoch", default, skip_serializing_if = "Vec::is_empty")]
    pub epochs: Vec<Epoch>,
    #[serde(rename = "waiver", default, skip_serializing_if = "Vec::is_empty")]
    pub waivers: Vec<Waiver>,
}

/// A run of upstream commits that keep one area's format.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Epoch {
    pub area: Area,
    /// `<area>-<n>`: an rf-tui build supports a fixed set of ids.
    pub id: String,
    /// The upstream commit the epoch starts at (40 hex).
    pub from: String,
    /// Every commit admitted, 8 lowercase hex as VERSION's `git=` reports it.
    pub gits: Vec<String>,
    /// A commit waiting for review, or empty.
    pub held_at: String,
    /// A commit marked as a format change (`port`), or empty.
    pub closed_by: String,
}

/// A reviewed rule (a) hit that is not a format change.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Waiver {
    pub area: Area,
    pub commit: String,
    pub by: String,
    pub note: String,
}

/// The list in `text`, or why it is refused: not TOML of this shape, `format` other than 1, an area this crate does
/// not know, `updated` not `YYYY-MM-DDTHH:MM:SSZ`, an epoch git that is not 8 lowercase hex, an epoch id that is not
/// its area's name, a dash and a number (`live` with `codeplug-1` would open the wrong area), or an id given twice.
/// Keys it does not know are ignored, not refused: an older client must keep reading a newer list. (So the job's
/// `publish` commits [`to_toml`] of the list it validated, never the file it was handed.)
pub fn parse(text: &str) -> Result<List, String> {
    let list: List =
        toml::from_str(text).map_err(|e| format!("the known-good list is malformed: {e}"))?;
    if list.format != 1 {
        return Err(format!(
            "the known-good list is format {}; this build reads format 1",
            list.format
        ));
    }
    if !is_utc_stamp(&list.updated) {
        return Err(format!(
            "the known-good list's updated {:?} is not an RFC 3339 UTC time (YYYY-MM-DDTHH:MM:SSZ)",
            list.updated
        ));
    }
    for (i, e) in list.epochs.iter().enumerate() {
        if id_number(e.area, &e.id).is_none() {
            return Err(format!(
                "the known-good list's epoch {:?} is in area {}: its id must be \"{}-<number>\"",
                e.id,
                e.area.name(),
                e.area.name()
            ));
        }
        if list.epochs[..i].iter().any(|o| o.id == e.id) {
            return Err(format!("the known-good list has epoch {} twice", e.id));
        }
        if let Some(g) = e.gits.iter().find(|g| !is_git8(g)) {
            return Err(format!(
                "the known-good list's epoch {} holds {g:?}, not 8 lowercase hex",
                e.id
            ));
        }
    }
    Ok(list)
}

/// The `<n>` of an epoch id `<area>-<n>` (decimal), or `None` when the id is not of that shape. Epochs of an area are
/// ordered by it: a later port has a higher number.
fn id_number(area: Area, id: &str) -> Option<u32> {
    let n = id.strip_prefix(area.name())?.strip_prefix('-')?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    n.parse().ok()
}

fn is_git8(g: &str) -> bool {
    g.len() == 8 && g.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `YYYY-MM-DDTHH:MM:SSZ`, digits where the pattern has them.
fn is_utc_stamp(s: &str) -> bool {
    const PATTERN: &[u8] = b"dddd-dd-ddTdd:dd:ddZ";
    s.len() == PATTERN.len()
        && s.bytes().zip(PATTERN).all(|(c, &p)| match p {
            b'd' => c.is_ascii_digit(),
            _ => c == p,
        })
}

/// The list with the later `updated` (never a file's mtime); `a` on a tie; the one there is when only one is.
pub fn newest<'a>(a: Option<&'a List>, b: Option<&'a List>) -> Option<&'a List> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if y.updated > x.updated { y } else { x }),
        (x, y) => x.or(y),
    }
}

/// Whether `git8` is in an epoch of `area` whose id is in `supported`.
pub fn is_known_good(list: &List, area: Area, git8: &str, supported: &[&str]) -> bool {
    list.epochs.iter().any(|e| {
        e.area == area && supported.contains(&e.id.as_str()) && e.gits.iter().any(|g| g == git8)
    })
}

/// The author a waiver must have been added by (global constraints): the maintainer's GitHub noreply address.
pub const WAIVER_AUTHOR: &str = "364610958+nrf-asdf@users.noreply.github.com";

/// The DM-32's flash map values (`boards/dm32/board.c` `board_flash_map`), checked by value (spec 4.1.1): an edit
/// elsewhere in `board.c` is not a break.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FlashMap {
    pub settings_addr: u32,
    pub settings_size: u32,
    pub journal_addr: u32,
    pub openfw_flash: u32,
    pub openfw_end: u32,
    pub native_addr: u32,
}

impl FlashMap {
    fn fields(&self) -> [(&'static str, u32); 6] {
        [
            ("settings_addr", self.settings_addr),
            ("settings_size", self.settings_size),
            ("journal_addr", self.journal_addr),
            ("openfw_flash", self.openfw_flash),
            ("openfw_end", self.openfw_end),
            ("native_addr", self.native_addr),
        ]
    }
}

/// One upstream commit as the walk sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    /// 40 hex.
    pub sha: String,
    /// The paths it changed (against its first parent).
    pub changed: Vec<String>,
    /// The `docs/spec/debuglink.md` headings its hunks fall under (`3.13 STORAGE`), old and new side.
    pub debuglink_sections: Vec<String>,
    /// The functions its hunks touch in [`watch::FUNCTION_FILES`], as `path:function` (`(file scope)` outside every
    /// function).
    pub functions: Vec<String>,
    /// The DM-32's flash map at this commit; all zero when `board.c` could not be read.
    pub flash_map: FlashMap,
}

/// An epoch held at a commit, for the job to report (one issue per held commit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub area: Area,
    pub sha: String,
    /// The paths, sections, functions or flash map fields that hit, or `behaviour`.
    pub reasons: Vec<String>,
}

/// Why `c` breaks `area`'s epoch under rule (a), given the commit before it: the watched paths it changed, the
/// watched `debuglink.md` sections and handler functions it touched, and the flash map fields whose value changed.
/// Empty when it doesn't.
pub fn hits(area: Area, prev: &Commit, c: &Commit) -> Vec<String> {
    let mut out: Vec<String> = c
        .changed
        .iter()
        .filter(|p| watch::path_watched(area, p))
        .cloned()
        .collect();
    out.extend(
        c.debuglink_sections
            .iter()
            .filter(|s| watch::section_watched(area, s))
            .map(|s| format!("docs/spec/debuglink.md {s}")),
    );
    out.extend(
        c.functions
            .iter()
            .filter(|f| watch::function_watched(area, f))
            .cloned(),
    );
    if watch::watches_flash_map(area) {
        if c.flash_map == FlashMap::default() {
            out.push("flash map: boards/dm32/board.c's board_flash_map not readable".into());
        } else {
            for ((name, was), (_, now)) in prev
                .flash_map
                .fields()
                .into_iter()
                .zip(c.flash_map.fields())
            {
                if was != now {
                    out.push(format!("flash map {name} {was:#x} -> {now:#x}"));
                }
            }
        }
    }
    out
}

/// The walk of [`update_at`], stamped with the current UTC time.
pub fn update(
    list: &List,
    history: &[Commit],
    behaviour_ok: &dyn Fn(&str) -> bool,
    waivers_ok: &dyn Fn(&Waiver) -> bool,
) -> (List, Vec<Held>) {
    update_at(list, history, behaviour_ok, waivers_ok, &utc_now())
}

/// Extends or holds each open epoch over `history` and returns the new list and every epoch held after the walk.
///
/// `history` is oldest first and contiguous. `history[0]` is the baseline: already examined, never walked, only the
/// commit before `history[1]` (its flash map is the one `history[1]`'s is compared with). The job starts it at
/// `upstream_head`, or before the oldest open `held_at` so a waiver can release a held commit.
///
/// - An epoch covers the commits after its `from` and before the next epoch's `from` (by position in `history`; a
///   `from` not in it is taken to be at or before the baseline). Epochs of an area are ordered by their id's number
///   (`codeplug-2` after `codeplug-1`), never by their place in the file; the job checks that the `from`s' git
///   ancestry agrees before it calls this.
/// - Closed epochs (`closed_by`) are left exactly as they are.
/// - Walking oldest first, a commit already in `gits` is skipped. A commit with [`hits`] holds the epoch unless a
///   waiver for (area, commit) passes `waivers_ok`; one without is admitted. A held epoch admits nothing after its
///   `held_at`: the walk stops there. At an existing `held_at` with no rule (a) hit the hold was the behaviour check's:
///   a waiver for (area, commit) that passes `waivers_ok` releases it the same way (and the commit is then exempt from
///   this walk's bisect); without one it stays held and is not checked again.
/// - Codeplug only, and only the newest codeplug epoch (rf-tui's committed goldens are its port, so an older epoch's
///   commits would always differ): `behaviour_ok` runs at the last commit the walk admitted; if it fails, a bisect
///   over the commits admitted in this walk (less one released from a behaviour hold by a waiver) finds the first
///   failing one, which holds the epoch with reason `behaviour`, and it and everything after it are not admitted.
/// - `upstream_head` becomes the last commit of `history`, and `updated` becomes `now` (or stays, if it is later).
pub fn update_at(
    list: &List,
    history: &[Commit],
    behaviour_ok: &dyn Fn(&str) -> bool,
    waivers_ok: &dyn Fn(&Waiver) -> bool,
    now: &str,
) -> (List, Vec<Held>) {
    let mut out = list.clone();
    let mut held = Vec::new();
    if history.is_empty() {
        return (out, held);
    }
    let pos = |sha: &str| history.iter().position(|c| c.sha == sha).unwrap_or(0);
    for area in [Area::Codeplug, Area::Iddb, Area::Live] {
        // this area's epochs, ordered by id number (parse guarantees one, once each)
        let mut order: Vec<usize> = (0..out.epochs.len())
            .filter(|&i| out.epochs[i].area == area)
            .collect();
        order.sort_by_key(|&i| id_number(area, &out.epochs[i].id).unwrap_or(u32::MAX));
        for (k, &ei) in order.iter().enumerate() {
            if !out.epochs[ei].closed_by.is_empty() {
                continue;
            }
            let start = pos(&out.epochs[ei].from) + 1;
            let end = order
                .get(k + 1)
                .map_or(history.len(), |&n| pos(&out.epochs[n].from));
            let e = &out.epochs[ei];
            let (admitted, hold, released) = walk(
                area,
                e,
                history,
                start.max(1),
                end,
                &list.waivers,
                waivers_ok,
            );
            // the committed goldens are the newest codeplug epoch's port: only its commits are checked against them
            let newest = k + 1 == order.len();
            let (admitted, hold) = match (area, admitted.last()) {
                (Area::Codeplug, Some(&last))
                    if newest && Some(last) != released && !behaviour_ok(&history[last].sha) =>
                {
                    // bisect over the candidates (not the commit a waiver released): the last fails; find the first
                    let cands: Vec<usize> = admitted
                        .iter()
                        .copied()
                        .filter(|&i| Some(i) != released)
                        .collect();
                    let (mut lo, mut hi) = (0, cands.len() - 1);
                    while lo < hi {
                        let mid = (lo + hi) / 2;
                        if behaviour_ok(&history[cands[mid]].sha) {
                            lo = mid + 1;
                        } else {
                            hi = mid;
                        }
                    }
                    let bad = cands[hi];
                    (
                        admitted.iter().copied().take_while(|&i| i != bad).collect(),
                        Some((history[bad].sha.clone(), vec!["behaviour".to_string()])),
                    )
                }
                _ => (admitted, hold),
            };
            let e = &mut out.epochs[ei];
            for i in admitted {
                let g = git8(&history[i].sha);
                if !e.gits.contains(&g) {
                    e.gits.push(g);
                }
            }
            match hold {
                Some((sha, reasons)) => {
                    e.held_at = sha.clone();
                    held.push(Held { area, sha, reasons });
                }
                None => e.held_at.clear(),
            }
        }
    }
    if let Some(last) = history.last() {
        out.upstream_head = last.sha.clone();
    }
    if now > out.updated.as_str() {
        out.updated = now.to_string();
    }
    (out, held)
}

/// What one epoch's walk found: the indices newly admitted, the hold (commit, reasons) if any, and the index of a
/// commit a waiver released from a behaviour hold.
type Walked = (Vec<usize>, Option<(String, Vec<String>)>, Option<usize>);

/// One epoch's walk over `history[start..end]`.
fn walk(
    area: Area,
    e: &Epoch,
    history: &[Commit],
    start: usize,
    end: usize,
    waivers: &[Waiver],
    waivers_ok: &dyn Fn(&Waiver) -> bool,
) -> Walked {
    let mut admitted = Vec::new();
    let mut released = None;
    let waived = |sha: &str| {
        waivers
            .iter()
            .any(|w| w.area == area && waiver_names(w, sha) && waivers_ok(w))
    };
    if !e.held_at.is_empty()
        && !history[start.min(history.len())..end.max(start)]
            .iter()
            .any(|c| c.sha == e.held_at)
    {
        // held at a commit this history doesn't reach: stays held, nothing admitted
        return (
            admitted,
            Some((e.held_at.clone(), vec!["held (not in this history)".into()])),
            None,
        );
    }
    for i in start..end {
        let c = &history[i];
        if e.gits.contains(&git8(&c.sha)) {
            continue;
        }
        let reasons = hits(area, &history[i - 1], c);
        if reasons.is_empty() {
            if c.sha == e.held_at {
                // a behaviour hold: a waiver releases it, as it does a rule (a) hit
                if !waived(&c.sha) {
                    return (
                        admitted,
                        Some((c.sha.clone(), vec!["behaviour".into()])),
                        released,
                    );
                }
                released = Some(i);
            }
            admitted.push(i);
        } else if waived(&c.sha) {
            admitted.push(i);
        } else {
            return (admitted, Some((c.sha.clone(), reasons)), released);
        }
    }
    (admitted, None, released)
}

/// Whether the waiver's `commit` names `sha`: the full hash, or a prefix of at least 8 hex.
fn waiver_names(w: &Waiver, sha: &str) -> bool {
    w.commit.len() >= 8 && sha.starts_with(&w.commit)
}

/// A commit's 8-hex git, as VERSION's `git=` reports it.
fn git8(sha: &str) -> String {
    sha.chars().take(8).collect::<String>().to_ascii_lowercase()
}

/// Whether a waiver counts, from the author emails of the commits on the list's branch that added or removed its
/// `commit = "..."` line, newest first (`git log --format=%ae -G...`): the oldest, the one that added it, must be
/// [`WAIVER_AUTHOR`]. A waiver the job (or anyone else) added is ignored, even if the maintainer edited it later.
pub fn waiver_author_ok(log: &str) -> bool {
    log.lines().map(str::trim).rfind(|l| !l.is_empty()) == Some(WAIVER_AUTHOR)
}

/// Checks a list the daily job's `check` step wrote (`new`) against the one it read (`old`), before `publish` commits
/// it. `check` runs upstream's code, so `new` is untrusted: only the changes the walk can make are allowed.
///
/// `range` is every upstream commit (40 hex) the walk could have examined, oldest first: `upstream/main`'s first-parent
/// line after
/// the walk's baseline (the job's `baseline`: `old.upstream_head`, or before the oldest open `held_at` when that is
/// older, so a waiver can release a held commit) up to `new.upstream_head`. The caller checks the ancestry (old head at
/// or before new head, new head on `upstream/main`). `latest` is the latest `updated` allowed (now plus a margin).
///
/// Allowed: `format` unchanged; the same epochs in the same order with the same id, area, `from` and `closed_by`;
/// a closed epoch (`closed_by` set) exactly as it was, `gits` and `held_at` included; each open epoch's `gits` only
/// grows (the old ones first, in order) and every added git is the 8-hex prefix of a commit in `range`; `held_at`
/// unchanged, set where it was empty to a commit in `range`, or, when one of `old`'s waivers for the epoch's area names
/// the old `held_at` (its `commit` a prefix of at least 8 hex, as the walk reads it), cleared or moved to a commit in
/// `range` (a hold is released only by a waiver, and only one that passes `waivers_ok`: the walk's author check);
/// while that waiver is missing, no git of the held commit or of one
/// after it in `range` added to the epoch (of any commit, when the held commit is not in `range`); `upstream_head` unchanged or a commit in
/// `range`; the waivers identical, field by field and in order (the job rewrites the file with [`to_toml`], so the
/// maintainer's own formatting of a waiver is not kept byte for byte); `updated` no earlier than `old`'s and no later
/// than `latest`.
pub fn validate_update(
    old: &List,
    new: &List,
    range: &[String],
    latest: &str,
    waivers_ok: &dyn Fn(&Waiver) -> bool,
) -> Result<(), String> {
    // a hold is released only as the walk releases it: by a waiver for its area naming it that passes `waivers_ok`
    let releases = |area: Area, held_at: &str| {
        old.waivers
            .iter()
            .any(|w| w.area == area && waiver_names(w, held_at) && waivers_ok(w))
    };
    let in_range = |sha: &str| range.iter().any(|r| r == sha);
    if new.format != old.format {
        return Err(format!(
            "format changed from {} to {}",
            old.format, new.format
        ));
    }
    if new.epochs.len() != old.epochs.len() {
        return Err(format!(
            "the epochs changed: {} before, {} after",
            old.epochs.len(),
            new.epochs.len()
        ));
    }
    for (o, n) in old.epochs.iter().zip(&new.epochs) {
        if (o.area, &o.id, &o.from, &o.closed_by) != (n.area, &n.id, &n.from, &n.closed_by) {
            return Err(format!(
                "epoch {} changed its id, area, from or closed_by (now {} {} from {} closed_by {:?})",
                o.id,
                n.id,
                n.area.name(),
                n.from,
                n.closed_by
            ));
        }
        if !o.closed_by.is_empty() && (n.gits != o.gits || n.held_at != o.held_at) {
            return Err(format!(
                "epoch {} is closed (closed_by {}): its gits and held_at may not change",
                o.id, o.closed_by
            ));
        }
        if n.gits.len() < o.gits.len() || n.gits[..o.gits.len()] != o.gits[..] {
            return Err(format!("epoch {}'s gits lost or reordered an entry", o.id));
        }
        // spec 4.1.2: a held epoch admits nothing from its held commit on until a waiver names the hold (access reads
        // only `gits`, so a hold that stays in `held_at` while `gits` grows past it would be no hold at all)
        let unwaived_hold = (!o.held_at.is_empty() && !releases(o.area, &o.held_at))
            .then(|| range.iter().position(|r| *r == o.held_at));
        for (i, g) in n.gits.iter().enumerate().skip(o.gits.len()) {
            if let Some(held) = unwaived_hold {
                let past = range
                    .iter()
                    .enumerate()
                    .any(|(k, r)| r.starts_with(g.as_str()) && held.is_none_or(|h| k >= h));
                if past {
                    return Err(format!(
                        "epoch {} is held at {} with no waiver the maintainer added naming it, but added {g}, at or after the hold",
                        o.id, o.held_at
                    ));
                }
            }
            if n.gits[..i].contains(g) {
                return Err(format!("epoch {} lists {g} twice", o.id));
            }
            if !range.iter().any(|r| r.starts_with(g.as_str())) {
                return Err(format!(
                    "epoch {} added {g}, which is not an upstream commit the walk examined",
                    o.id
                ));
            }
        }
        if n.held_at != o.held_at && !o.held_at.is_empty() && !releases(o.area, &o.held_at) {
            return Err(format!(
                "epoch {}'s hold at {} was released, but the list has no {} waiver the maintainer added naming it",
                o.id,
                o.held_at,
                o.area.name()
            ));
        }
        if n.held_at != o.held_at && !n.held_at.is_empty() && !in_range(&n.held_at) {
            return Err(format!(
                "epoch {}'s held_at moved to {:?}, which is not an upstream commit the walk examined",
                o.id, n.held_at
            ));
        }
    }
    if new.upstream_head != old.upstream_head && !in_range(&new.upstream_head) {
        return Err(format!(
            "upstream_head moved to {:?}, which is not after {} on upstream/main",
            new.upstream_head, old.upstream_head
        ));
    }
    if new.waivers != old.waivers {
        return Err("the waivers changed: the job never writes a waiver".into());
    }
    if new.updated < old.updated {
        return Err(format!(
            "updated went back from {} to {}",
            old.updated, new.updated
        ));
    }
    if new.updated.as_str() > latest {
        return Err(format!("updated {} is later than {latest}", new.updated));
    }
    Ok(())
}

/// `publish`'s own re-check of the walk's holds, after [`validate_update`] passed: `check` alone ran the walk, so a
/// tampered `check` could leave a hold out, skip a commit that should have held and add one after it, or carry on past
/// a later hit once a waiver released an earlier one. So the rule (a) part of the walk is run again here.
///
/// `range` is as for [`validate_update`]: the commits after the walk's baseline, oldest first, on upstream/main's
/// first-parent line (the caller checks that the baseline is on it, so each commit's first parent is the one before
/// it, as in the walk's history). For each epoch `new` adds gits to, its span is the walk's: the commits after its
/// `from` and before the next epoch of its area's `from` (ordered by id number; a `from` not in `range` is at or
/// before the baseline). Over that span, oldest first, skipping commits already in `old`'s `gits` as the walk does,
/// `hits_at(area, sha)` ([`hits`] for the area against the commit's first parent, computed by the caller from git
/// alone) finds the first commit with hits that no waiver of `old`'s for (area, commit) covers, as the walk reads a
/// waiver and with its author check (`waivers_ok`). Every added git must name commits inside the span and before
/// that commit; the walk holds there.
///
/// The behaviour check is not re-run (it needs upstream's code): a change with no rule (a) hit is taken on `check`'s
/// word.
pub fn validate_hits(
    old: &List,
    new: &List,
    range: &[String],
    hits_at: &dyn Fn(Area, &str) -> Vec<String>,
    waivers_ok: &dyn Fn(&Waiver) -> bool,
) -> Result<(), String> {
    // positions as the walk's history has them: 0 is the baseline, range[i] is i + 1
    let pos = |sha: &str| range.iter().position(|r| r == sha).map_or(0, |i| i + 1);
    let len = range.len() + 1;
    let waived = |area: Area, sha: &str| {
        old.waivers
            .iter()
            .any(|w| w.area == area && waiver_names(w, sha) && waivers_ok(w))
    };
    for area in [Area::Codeplug, Area::Iddb, Area::Live] {
        let mut order: Vec<&Epoch> = new.epochs.iter().filter(|e| e.area == area).collect();
        order.sort_by_key(|e| id_number(area, &e.id).unwrap_or(u32::MAX));
        for (k, n) in order.iter().enumerate() {
            let Some(o) = old.epochs.iter().find(|o| o.id == n.id) else {
                return Err(format!("epoch {} is not in the old list", n.id));
            };
            let added: Vec<&String> = n.gits.iter().filter(|g| !o.gits.contains(g)).collect();
            let start = pos(&n.from) + 1;
            let end = order.get(k + 1).map_or(len, |m| pos(&m.from));
            // a hold outside the span stays as it is and admits nothing, waiver or not, as in the walk
            if !o.held_at.is_empty()
                && !(start..end).any(|h| range[h - 1] == o.held_at)
                && (!added.is_empty() || n.held_at != o.held_at)
            {
                return Err(format!(
                    "epoch {} is held at {}, outside its span: the walk keeps that hold and adds nothing",
                    n.id, o.held_at
                ));
            }
            if added.is_empty() {
                continue;
            }
            // the walk's rule (a) scan: where it holds, and why
            let mut stop = end;
            let mut hold = None;
            for h in start..end {
                let sha = &range[h - 1];
                if o.gits.contains(&git8(sha)) {
                    continue;
                }
                let reasons = hits_at(area, sha);
                if !reasons.is_empty() && !waived(area, sha) {
                    stop = h;
                    hold = Some((sha, reasons));
                    break;
                }
            }
            for g in added {
                // Every commit in `range` with this git8 must be one the walk could admit. Two commits sharing 8 hex
                // are refused if either is not, where the walk admits the git through the one in its span: stricter
                // than the walk, never looser.
                let at: Vec<usize> = (1..len)
                    .filter(|&h| range[h - 1].starts_with(g.as_str()))
                    .collect();
                if at.is_empty() {
                    return Err(format!(
                        "epoch {} added {g}, which is not an upstream commit the walk examined",
                        n.id
                    ));
                }
                if let Some(&h) = at.iter().find(|&&h| h < start || h >= end) {
                    return Err(format!(
                        "epoch {} added {g}, but upstream commit {} is outside its span (after its from {}, before \
                         the next {} epoch's from)",
                        n.id,
                        range[h - 1],
                        n.from,
                        area.name()
                    ));
                }
                if let (Some(&h), Some((sha, reasons))) = (at.iter().find(|&&h| h >= stop), &hold) {
                    return Err(format!(
                        "epoch {} added {g} (upstream commit {}), at or after upstream commit {sha}, which hits {} \
                         ({}) and no {} waiver the maintainer added names it",
                        n.id,
                        range[h - 1],
                        area.name(),
                        reasons.join(", "),
                        area.name()
                    ));
                }
            }
        }
    }
    Ok(())
}

/// The most lines `held.jsonl` may have: more than this many holds in one run is not a believable walk.
pub const HELD_MAX_LINES: usize = 20;
/// The longest reason a held line may give, in characters.
pub const HELD_REASON_MAX: usize = 200;
/// The most reasons one held line may give.
pub const HELD_REASONS_MAX: usize = 50;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeldLine {
    area: Area,
    sha: String,
    reasons: Vec<String>,
}

/// Checks the job's `held.jsonl` (one JSON object per line, as the job prints them) before `publish` opens issues
/// from it: every line parses as `{"area", "sha", "reasons"}` and nothing else; `area` is codeplug, iddb or live;
/// `sha` is 40 lowercase hex and is the `held_at` of an epoch of that area in `new`; each reason is a short string
/// ([`HELD_REASON_MAX`] characters, no control characters, no backtick: the issue quotes it in one); at most
/// [`HELD_MAX_LINES`] lines. A blank line is refused, except that the file may end with a newline.
pub fn validate_held(text: &str, new: &List) -> Result<(), String> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() > HELD_MAX_LINES {
        return Err(format!(
            "held.jsonl has {} lines; at most {HELD_MAX_LINES}",
            lines.len()
        ));
    }
    for (i, line) in lines.iter().enumerate() {
        let n = i + 1;
        let h: HeldLine =
            serde_json::from_str(line).map_err(|e| format!("held.jsonl line {n}: {e}"))?;
        if h.sha.len() != 40
            || !h
                .sha
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(format!(
                "held.jsonl line {n}: sha {:?} is not 40 lowercase hex",
                h.sha
            ));
        }
        if !new
            .epochs
            .iter()
            .any(|e| e.area == h.area && e.held_at == h.sha)
        {
            return Err(format!(
                "held.jsonl line {n}: no {} epoch in the new list is held at {}",
                h.area.name(),
                h.sha
            ));
        }
        if h.reasons.len() > HELD_REASONS_MAX {
            return Err(format!(
                "held.jsonl line {n}: {} reasons; at most {HELD_REASONS_MAX}",
                h.reasons.len()
            ));
        }
        for r in &h.reasons {
            if r.is_empty()
                || r.chars().count() > HELD_REASON_MAX
                || r.chars().any(|c| c.is_control() || c == '`')
            {
                return Err(format!(
                    "held.jsonl line {n}: reason {r:?} is not a short plain string"
                ));
            }
        }
    }
    Ok(())
}

/// The list as TOML [`parse`] reads back.
pub fn to_toml(list: &List) -> String {
    toml::to_string(list).expect("a List always serialises")
}

/// How far ahead of the clock a list's `updated` may be before the list is ignored: a typo or a poisoned value would
/// otherwise win every comparison by `updated` until then. A client applies it to every list it reads, and build.rs
/// to the list it is asked to embed.
pub const MAX_AHEAD_SECS: u64 = 24 * 3600;

/// Why `list` is refused at `now` (Unix seconds): its `updated` more than [`MAX_AHEAD_SECS`] ahead of it.
pub fn too_far_ahead(list: &List, now: u64) -> Option<String> {
    let updated = stamp_secs(&list.updated)?;
    (updated > now + MAX_AHEAD_SECS)
        .then(|| format!("its updated {} is in the future", list.updated))
}

/// What build.rs embeds, given the committed seed and a list handed in through `KNOWN_GOOD_FILE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Embed {
    /// The candidate: it parses, is newer than the seed and not too far ahead of the build's clock.
    Candidate,
    /// The seed: the candidate is not newer.
    NotNewer,
    /// The seed: the candidate is dated more than [`MAX_AHEAD_SECS`] ahead of the build's clock (why).
    Future(String),
}

/// Which list a build embeds at `now` (Unix seconds): the candidate only when it parses, its `updated` is later than
/// the seed's, and it is not more than a day ahead of `now`. `Err`: the candidate (or the seed) is not a list.
pub fn embed_choice(seed: &str, candidate: &str, now: u64) -> Result<Embed, String> {
    let cand = parse(candidate)?;
    let seed = parse(seed)?;
    if let Some(why) = too_far_ahead(&cand, now) {
        return Ok(Embed::Future(why));
    }
    Ok(if cand.updated > seed.updated {
        Embed::Candidate
    } else {
        Embed::NotNewer
    })
}

/// Unix seconds of a `YYYY-MM-DDTHH:MM:SSZ` stamp (what [`parse`] guarantees `updated` to be), or `None` when it is
/// not one.
pub fn stamp_secs(s: &str) -> Option<u64> {
    if !is_utc_stamp(s) {
        return None;
    }
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (hh, mm, ss) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    // days from civil (Hinnant)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()
}

/// Now, as `YYYY-MM-DDTHH:MM:SSZ` in UTC.
pub fn utc_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    utc_stamp(secs)
}

/// Unix seconds as `YYYY-MM-DDTHH:MM:SSZ` (civil from days, H. Hinnant's algorithm).
pub fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    /// The unit tests take every waiver as the maintainer's; job.rs checks the author lookup through git.
    fn any_author(_: &Waiver) -> bool {
        true
    }

    use super::*;

    fn list(updated: &str, epochs: &str) -> String {
        format!(
            "format = 1\nupdated = \"{updated}\"\nupstream_head = \"{}\"\n{epochs}",
            "a".repeat(40)
        )
    }

    fn epoch(area: &str, id: &str, gits: &str) -> String {
        format!(
            "[[epoch]]\narea = \"{area}\"\nid = \"{id}\"\nfrom = \"{}\"\ngits = [{gits}]\nheld_at = \"\"\nclosed_by = \"\"\n",
            "b".repeat(40)
        )
    }

    #[test]
    fn parse_reads_epochs_and_waivers() {
        let text = list(
            "2026-12-17T00:00:00Z",
            &epoch("iddb", "iddb-1", "\"dd35ee19\""),
        ) + "[[waiver]]\narea = \"live\"\ncommit = \"3059a85d\"\nby = \"nrf-asdf\"\nnote = \"no change\"\n";
        let l = parse(&text).unwrap();
        assert_eq!(l.format, 1);
        assert_eq!(l.updated, "2026-12-17T00:00:00Z");
        assert_eq!(l.epochs.len(), 1);
        assert_eq!(l.epochs[0].area, Area::Iddb);
        assert_eq!(l.epochs[0].gits, ["dd35ee19"]);
        assert_eq!(l.waivers.len(), 1);
        assert_eq!(l.waivers[0].area, Area::Live);
        // no waivers at all is the usual case
        let l = parse(&list("2026-12-17T00:00:00Z", "")).unwrap();
        assert!(l.epochs.is_empty() && l.waivers.is_empty());
    }

    /// An older client keeps reading a newer list: keys it does not know are ignored, at every level.
    #[test]
    fn parse_ignores_unknown_keys() {
        let plain = list(
            "2026-12-17T00:00:00Z",
            &epoch("iddb", "iddb-1", "\"dd35ee19\""),
        );
        let newer = plain.replacen("format = 1\n", "format = 1\nsigned_by = \"x\"\n", 1)
            + "since = \"later\"\n";
        assert_eq!(parse(&newer).unwrap(), parse(&plain).unwrap());
    }

    #[test]
    fn parse_rejects_bad_format() {
        let ok = list(
            "2026-12-17T00:00:00Z",
            &epoch("codeplug", "codeplug-0", "\"dd35ee19\""),
        );
        assert!(parse(&ok).is_ok());
        for bad in ["format = 2", "format = 0"] {
            let e = parse(&ok.replacen("format = 1", bad, 1)).unwrap_err();
            assert!(e.contains("format"), "{e}");
        }
        // an area this build does not know
        let e = parse(&ok.replacen("\"codeplug\"", "\"settings\"", 1)).unwrap_err();
        assert!(e.contains("settings"), "{e}");
        // not TOML at all, a missing key, an updated that is not RFC 3339 UTC
        assert!(parse("format = ").is_err());
        assert!(parse(&ok.replacen("upstream_head", "head", 1)).is_err());
        assert!(parse(&ok.replacen("2026-12-17T00:00:00Z", "2026-12-17", 1)).is_err());
        assert!(
            parse(&ok.replacen("2026-12-17T00:00:00Z", "2026-12-17T00:00:00+13:00", 1)).is_err()
        );
    }

    #[test]
    fn parse_rejects_bad_git() {
        for bad in [
            "\"DD35EE19\"",
            "\"dd35ee1\"",
            "\"dd35ee190\"",
            "\"dd35ee1g\"",
            "\"\"",
        ] {
            let text = list(
                "2026-12-17T00:00:00Z",
                &epoch("codeplug", "codeplug-0", &format!("\"7cdaf075\", {bad}")),
            );
            assert!(parse(&text).is_err(), "{bad}");
        }
    }

    #[test]
    fn newest_updated_wins() {
        let older = parse(&list("2026-12-17T00:00:00Z", "")).unwrap();
        let newer = parse(&list("2026-12-18T00:00:00Z", "")).unwrap();
        assert_eq!(newest(Some(&older), Some(&newer)), Some(&newer));
        assert_eq!(newest(Some(&newer), Some(&older)), Some(&newer));
        assert_eq!(newest(Some(&older), None), Some(&older));
        assert_eq!(newest(None, Some(&older)), Some(&older));
        assert_eq!(newest(None, None), None);
    }

    #[test]
    fn known_good_needs_supported_id() {
        let l = parse(&list(
            "2026-12-17T00:00:00Z",
            &(epoch("codeplug", "codeplug-9", "\"0badc0de\"")
                + &epoch("codeplug", "codeplug-1", "\"7cdaf075\"")
                + &epoch("iddb", "iddb-1", "\"0badc0de\"")),
        ))
        .unwrap();
        assert!(!is_known_good(
            &l,
            Area::Codeplug,
            "0badc0de",
            &["codeplug-1"]
        ));
        assert!(is_known_good(
            &l,
            Area::Codeplug,
            "0badc0de",
            &["codeplug-1", "codeplug-9"]
        ));
        assert!(is_known_good(
            &l,
            Area::Codeplug,
            "7cdaf075",
            &["codeplug-1"]
        ));
        // the area is checked on its own: an iddb epoch says nothing about live
        assert!(is_known_good(&l, Area::Iddb, "0badc0de", &["iddb-1"]));
        assert!(!is_known_good(
            &l,
            Area::Live,
            "0badc0de",
            &["iddb-1", "live-1"]
        ));
        assert!(!is_known_good(
            &l,
            Area::Codeplug,
            "deadbeef",
            &["codeplug-1", "codeplug-9"]
        ));
    }

    #[test]
    fn parse_rejects_id_of_another_area() {
        // a mislabelled entry would open the wrong area
        let text = list(
            "2026-12-17T00:00:00Z",
            &epoch("live", "codeplug-1", "\"dd35ee19\""),
        );
        let e = parse(&text).unwrap_err();
        assert!(e.contains("codeplug-1") && e.contains("live"), "{e}");
        // the prefix is the whole area name and its dash
        for bad in ["live1", "liv-1", "", "iddb-1"] {
            let text = list("2026-12-17T00:00:00Z", &epoch("live", bad, "\"dd35ee19\""));
            assert!(parse(&text).is_err(), "{bad}");
        }
        let text = list(
            "2026-12-17T00:00:00Z",
            &epoch("live", "live-1", "\"dd35ee19\""),
        );
        assert!(parse(&text).is_ok());
        // the rest is a decimal number, and an id appears once
        for bad in ["live-", "live-x", "live-1a", "live--1"] {
            let text = list("2026-12-17T00:00:00Z", &epoch("live", bad, "\"dd35ee19\""));
            assert!(parse(&text).is_err(), "{bad}");
        }
        let twice = list(
            "2026-12-17T00:00:00Z",
            &(epoch("live", "live-1", "\"dd35ee19\"") + &epoch("live", "live-1", "\"7cdaf075\"")),
        );
        assert!(parse(&twice).unwrap_err().contains("live-1"));
        // the embedded seed complies
        assert!(parse(include_str!("../../rf-tui/known-good.toml")).is_ok());
    }

    #[test]
    fn utc_stamps() {
        assert_eq!(utc_stamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            utc_stamp(1_797_465_600 + 6 * 3600 + 61),
            "2026-12-17T06:01:01Z"
        );
        assert_eq!(utc_stamp(951_782_400), "2000-02-29T00:00:00Z");
        assert!(is_utc_stamp(&utc_now()));
    }

    #[test]
    fn to_toml_round_trips() {
        let text = list(
            "2026-12-17T00:00:00Z",
            &epoch("iddb", "iddb-1", "\"dd35ee19\""),
        ) + "[[waiver]]\narea = \"iddb\"\ncommit = \"3059a85d\"\nby = \"nrf-asdf\"\nnote = \"no change\"\n";
        let l = parse(&text).unwrap();
        assert_eq!(parse(&to_toml(&l)).unwrap(), l);
        let seed = parse(include_str!("../../rf-tui/known-good.toml")).unwrap();
        let text = to_toml(&seed);
        assert_eq!(parse(&text).unwrap(), seed);
        // the maintainer adds a waiver by appending a [[waiver]] table: no `waiver = []` may be in the way
        let waived = text
            + "[[waiver]]\narea = \"live\"\ncommit = \"3059a85d\"\nby = \"nrf-asdf\"\nnote = \"x\"\n";
        assert_eq!(parse(&waived).unwrap().waivers.len(), 1);
    }

    // ---- validate_update / validate_held: what `publish` lets through from `check` ----

    const H0: &str = "1111111111111111111111111111111111111111";
    const H1: &str = "2222222222222222222222222222222222222222";
    const H2: &str = "3333333333333333333333333333333333333333";
    const LATEST: &str = "2026-12-18T06:10:00Z";

    fn old_list() -> List {
        parse(&format!(
            "format = 1\nupdated = \"2026-12-17T06:00:00Z\"\nupstream_head = \"{H0}\"\n\
             [[epoch]]\narea = \"codeplug\"\nid = \"codeplug-1\"\nfrom = \"{H0}\"\ngits = [\"11111111\"]\n\
             held_at = \"\"\nclosed_by = \"\"\n\
             [[epoch]]\narea = \"live\"\nid = \"live-1\"\nfrom = \"{H0}\"\ngits = [\"11111111\"]\n\
             held_at = \"\"\nclosed_by = \"\"\n\
             [[waiver]]\narea = \"live\"\ncommit = \"0badc0de\"\nby = \"nrf-asdf\"\nnote = \"reviewed\"\n"
        ))
        .unwrap()
    }

    /// What a walk over H1, H2 gives: codeplug admits both, live is held at H2.
    fn walked() -> List {
        let mut n = old_list();
        n.updated = "2026-12-18T06:00:00Z".into();
        n.upstream_head = H2.into();
        n.epochs[0]
            .gits
            .extend(["22222222".into(), "33333333".into()]);
        n.epochs[1].gits.push("22222222".into());
        n.epochs[1].held_at = H2.into();
        n
    }

    fn range() -> Vec<String> {
        vec![H1.into(), H2.into()]
    }

    #[test]
    fn validate_update_accepts_a_walk() {
        assert_eq!(
            validate_update(&old_list(), &walked(), &range(), LATEST, &any_author),
            Ok(())
        );
        // nothing new upstream: only updated moved
        let mut n = old_list();
        n.updated = "2026-12-18T06:00:00Z".into();
        assert_eq!(
            validate_update(&old_list(), &n, &[], LATEST, &any_author),
            Ok(())
        );
        // a hold cleared: OLD has the waiver that names it
        let o = held_with_waiver("33333333");
        let mut n = o.clone();
        n.epochs[1].held_at.clear();
        n.epochs[1].gits.push("33333333".into());
        assert_eq!(
            validate_update(&o, &n, &range(), LATEST, &any_author),
            Ok(())
        );
    }

    /// [`walked`] (live held at H2) as the list the next run reads, with the maintainer's live waiver for `commit`.
    fn held_with_waiver(commit: &str) -> List {
        let mut o = walked();
        o.waivers.push(Waiver {
            area: Area::Live,
            commit: commit.into(),
            by: "nrf-asdf".into(),
            note: "reviewed".into(),
        });
        o
    }

    /// A hold is released only by a waiver: OLD must have one for that area naming the old `held_at` (its full hash,
    /// or a prefix of at least 8 hex) before NEW may clear the hold or move it past.
    #[test]
    fn validate_update_releases_a_hold_only_with_a_waiver() {
        let h3 = "4444444444444444444444444444444444444444";
        let range3 = || vec![H1.to_string(), H2.to_string(), h3.to_string()];
        let cleared = |o: &List| {
            let mut n = o.clone();
            n.epochs[1].held_at.clear();
            n.epochs[1].gits.push("33333333".into());
            n
        };
        let moved = |o: &List| {
            let mut n = cleared(o);
            n.epochs[1].held_at = h3.into();
            n
        };
        // no waiver at all (OLD's only waiver is for another commit)
        let o = walked();
        for (what, n) in [("cleared", cleared(&o)), ("moved", moved(&o))] {
            let e = validate_update(&o, &n, &range3(), LATEST, &any_author)
                .expect_err(&format!("a hold {what} with no waiver was let through"));
            assert!(e.contains("waiver"), "{what}: {e}");
        }
        // a waiver for the commit, but in another area
        let mut o = held_with_waiver("33333333");
        o.waivers.last_mut().unwrap().area = Area::Codeplug;
        assert!(validate_update(&o, &cleared(&o), &range3(), LATEST, &any_author).is_err());
        // a prefix shorter than 8 hex does not name it, nor does another commit's
        for commit in ["3333333", "33333334"] {
            let o = held_with_waiver(commit);
            assert!(
                validate_update(&o, &cleared(&o), &range3(), LATEST, &any_author).is_err(),
                "{commit}"
            );
        }
        // the full hash and an 8-hex prefix both name it: cleared, or moved to a later hit
        for commit in [H2, "33333333", "333333333333"] {
            let o = held_with_waiver(commit);
            assert_eq!(
                validate_update(&o, &cleared(&o), &range3(), LATEST, &any_author),
                Ok(()),
                "{commit}"
            );
            assert_eq!(
                validate_update(&o, &moved(&o), &range3(), LATEST, &any_author),
                Ok(()),
                "{commit}"
            );
        }
        // an unchanged hold needs nothing, and so does a new one where there was none
        let o = walked();
        let mut n = o.clone();
        n.updated = "2026-12-18T06:05:00Z".into();
        assert_eq!(
            validate_update(&o, &n, &range3(), LATEST, &any_author),
            Ok(())
        );
        n.epochs[0].held_at = h3.into();
        assert_eq!(
            validate_update(&o, &n, &range3(), LATEST, &any_author),
            Ok(())
        );
    }

    /// Spec 4.1.2: while an epoch is held, later commits are examined but not added. Access reads only `gits`, so a
    /// held epoch may not gain the held commit or any after it unless OLD has a waiver naming the hold, even when
    /// `held_at` itself is left as it was.
    #[test]
    fn validate_update_adds_nothing_past_an_unwaived_hold() {
        let h3 = "4444444444444444444444444444444444444444";
        let range3 = || vec![H1.to_string(), H2.to_string(), h3.to_string()];
        // live-1 held at H2 (walked()); OLD has no waiver naming it
        let o = walked();
        for (what, add) in [
            ("the held commit", vec!["33333333"]),
            ("a commit after it", vec!["44444444"]),
            ("both", vec!["33333333", "44444444"]),
        ] {
            let mut n = o.clone();
            n.epochs[1].gits.extend(add.iter().map(|g| g.to_string()));
            let e = validate_update(&o, &n, &range3(), LATEST, &any_author).expect_err(&format!(
                "{what} added past an unwaived hold was let through"
            ));
            assert!(e.contains("held"), "{what}: {e}");
        }
        // a hold at a commit the range does not reach: nothing may be added to that epoch
        let mut o2 = walked();
        o2.epochs[1].held_at = "f".repeat(40);
        let mut n = o2.clone();
        n.epochs[1].gits.push("33333333".into());
        assert!(validate_update(&o2, &n, &range3(), LATEST, &any_author).is_err());
        // a commit before the hold, added in the same run, is fine
        let mut o3 = walked();
        o3.epochs[1].gits.truncate(1);
        let mut n = o3.clone();
        n.epochs[1].gits.push("22222222".into());
        assert_eq!(
            validate_update(&o3, &n, &range3(), LATEST, &any_author),
            Ok(())
        );
        // with the maintainer's waiver for the hold: released, and the walk goes on past it
        let o = held_with_waiver("33333333");
        let mut n = o.clone();
        n.epochs[1]
            .gits
            .extend(["33333333".into(), "44444444".into()]);
        n.epochs[1].held_at.clear();
        assert_eq!(
            validate_update(&o, &n, &range3(), LATEST, &any_author),
            Ok(())
        );
        // the other epochs are not held: they grow as before
        let o = walked();
        let mut n = o.clone();
        n.epochs[0].gits.push("44444444".into());
        assert_eq!(
            validate_update(&o, &n, &range3(), LATEST, &any_author),
            Ok(())
        );
    }

    /// A closed epoch (`closed_by` set) is left exactly as it is: its `gits` and `held_at` do not change.
    #[test]
    fn validate_update_freezes_a_closed_epoch() {
        let mut o = walked();
        o.epochs[0].closed_by = H1.into();
        let cases: Vec<(&str, Change)> = vec![
            ("gits grew", |l| l.epochs[0].gits.push("44444444".into())),
            ("held", |l| {
                l.epochs[0].held_at = "4444444444444444444444444444444444444444".into()
            }),
        ];
        let range3 = vec![
            H1.to_string(),
            H2.to_string(),
            "4444444444444444444444444444444444444444".to_string(),
        ];
        for (what, change) in cases {
            let mut n = o.clone();
            change(&mut n);
            let e = validate_update(&o, &n, &range3, LATEST, &any_author)
                .expect_err(&format!("a closed epoch's {what} was let through"));
            assert!(e.contains("closed"), "{what}: {e}");
        }
        // a closed epoch that was held stays held, and may not be cleared even with a waiver
        let mut o = held_with_waiver("33333333");
        o.epochs[1].closed_by = H1.into();
        let mut n = o.clone();
        n.epochs[1].held_at.clear();
        assert!(validate_update(&o, &n, &range3, LATEST, &any_author).is_err());
        // untouched, it passes
        assert_eq!(
            validate_update(&o, &o.clone(), &range3, LATEST, &any_author),
            Ok(())
        );
    }

    /// One edit to a walked list.
    type Change = fn(&mut List);

    #[test]
    fn validate_update_rejects_each_change_the_walk_cannot_make() {
        let cases: Vec<(&str, Change)> = vec![
            ("format", |l| l.format = 2),
            ("epochs", |l| {
                l.epochs.pop();
            }),
            ("epochs", |l| {
                let e = l.epochs[0].clone();
                l.epochs.push(Epoch {
                    id: "codeplug-2".into(),
                    ..e
                });
            }),
            ("id", |l| l.epochs[0].id = "codeplug-9".into()),
            ("area", |l| {
                l.epochs[1].area = Area::Iddb;
                l.epochs[1].id = "iddb-1".into();
            }),
            ("from", |l| l.epochs[0].from = H1.into()),
            ("closed_by", |l| l.epochs[0].closed_by = H1.into()),
            ("gits lost", |l| {
                l.epochs[0].gits.remove(0);
            }),
            ("gits reordered", |l| l.epochs[0].gits.swap(0, 1)),
            ("git not examined", |l| {
                l.epochs[0].gits.push("0badc0de".into())
            }),
            ("git twice", |l| l.epochs[0].gits.push("22222222".into())),
            ("held_at elsewhere", |l| {
                l.epochs[0].held_at = "f".repeat(40)
            }),
            ("upstream_head elsewhere", |l| {
                l.upstream_head = "f".repeat(40)
            }),
            ("waiver edited", |l| l.waivers[0].note = "x".into()),
            ("waiver dropped", |l| l.waivers.clear()),
            ("waiver added", |l| {
                let w = l.waivers[0].clone();
                l.waivers.push(Waiver {
                    area: Area::Codeplug,
                    ..w
                });
            }),
            ("updated back", |l| {
                l.updated = "2026-12-16T00:00:00Z".into()
            }),
            ("updated future", |l| {
                l.updated = "2026-12-18T06:10:01Z".into()
            }),
        ];
        for (what, change) in cases {
            let mut n = walked();
            change(&mut n);
            assert!(
                validate_update(&old_list(), &n, &range(), LATEST, &any_author).is_err(),
                "{what} was let through"
            );
        }
    }

    #[test]
    fn validate_held_accepts_the_jobs_lines() {
        let n = walked();
        let line = format!(
            "{{\"area\":\"live\",\"sha\":\"{H2}\",\"reasons\":[\"docs/spec/debuglink.md 3.13 STORAGE\",\"flash map openfw_end 0xf00000 -> 0xf10000\"]}}\n"
        );
        assert_eq!(validate_held(&line, &n), Ok(()));
        assert_eq!(validate_held("", &n), Ok(()));
    }

    #[test]
    fn validate_held_rejects_bad_lines() {
        let n = walked();
        let ok = |reasons: &str| {
            format!("{{\"area\":\"live\",\"sha\":\"{H2}\",\"reasons\":[{reasons}]}}")
        };
        let long = format!("\"{}\"", "a".repeat(HELD_REASON_MAX + 1));
        let many = vec!["\"r\""; HELD_REASONS_MAX + 1].join(",");
        let bad = [
            ("not json", "held".to_string()),
            ("blank line", format!("\n{}", ok("\"r\""))),
            ("area", ok("\"r\"").replace("\"live\"", "\"settings\"")),
            ("short sha", ok("\"r\"").replace(H2, "33333333")),
            ("upper sha", ok("\"r\"").replace(H2, &H2.replace('3', "A"))),
            ("sha not held", ok("\"r\"").replace(H2, H1)),
            (
                "area not held there",
                ok("\"r\"").replace("\"live\"", "\"codeplug\""),
            ),
            ("extra key", ok("\"r\"").replace("{", "{\"title\":\"x\",")),
            ("reason not a string", ok("1")),
            ("empty reason", ok("\"\"")),
            ("long reason", ok(&long)),
            ("too many reasons", ok(&many)),
            ("control char", ok("\"a\\nb\"")),
            ("backtick", ok("\"a`b\"")),
            (
                "too many lines",
                vec![ok("\"r\""); HELD_MAX_LINES + 1].join("\n"),
            ),
        ];
        for (what, text) in bad {
            assert!(
                validate_held(&text, &n).is_err(),
                "{what} was let through: {text}"
            );
        }
        // twenty lines is the limit, not over it
        let twenty = vec![ok("\"r\""); HELD_MAX_LINES].join("\n");
        assert_eq!(validate_held(&twenty, &n), Ok(()));
    }

    /// build.rs embeds a list handed in through `KNOWN_GOOD_FILE` only when it is newer than the committed seed and
    /// not more than a day ahead of the build's clock (the rule a client applies to a list it reads).
    #[test]
    fn embed_choice_refuses_a_future_list() {
        let seed = include_str!("../../rf-tui/known-good.toml");
        let seed_updated = parse(seed).unwrap().updated;
        let at = |secs: u64| list(&utc_stamp(secs), "");
        let s = stamp_secs(&seed_updated).unwrap();
        let now = s + 3600;
        // newer than the seed and not ahead of now: embedded
        assert_eq!(embed_choice(seed, &at(s + 60), now), Ok(Embed::Candidate));
        // up to a day ahead (a clock a little behind) is still taken
        assert_eq!(
            embed_choice(seed, &at(now + MAX_AHEAD_SECS), now),
            Ok(Embed::Candidate)
        );
        // more than a day ahead: the seed, with the reason
        match embed_choice(seed, &at(now + MAX_AHEAD_SECS + 1), now) {
            Ok(Embed::Future(why)) => assert!(why.contains("in the future"), "{why}"),
            other => panic!("a list two days ahead was not refused: {other:?}"),
        }
        // the seed's own date, or older: not newer
        assert_eq!(embed_choice(seed, &at(s), now), Ok(Embed::NotNewer));
        assert_eq!(embed_choice(seed, &at(s - 1), now), Ok(Embed::NotNewer));
        // not a list
        assert!(embed_choice(seed, "format = ", now).is_err());
    }

    #[test]
    fn stamp_secs_inverts_utc_stamp() {
        for secs in [0, 951_782_400, 1_797_465_600 + 6 * 3600 + 61, 4_102_444_799] {
            assert_eq!(stamp_secs(&utc_stamp(secs)), Some(secs));
        }
        assert_eq!(stamp_secs("2026-12-17"), None);
    }

    #[test]
    fn area_names() {
        assert_eq!(Area::Codeplug.name(), "codeplug");
        assert_eq!(Area::Iddb.name(), "iddb");
        assert_eq!(Area::Live.name(), "live");
    }
}
