//! `known-good-job --upstream DIR --list FILE [--regen FILE] [--dry-run]`: the daily job's walk (spec 4.1).
//!
//! Reads the list, reads upstream's history in DIR (a clone with `upstream/main` fetched) from the list's
//! `upstream_head` (or from before the oldest open `held_at`, so a waiver can release it) to `upstream/main`, walks it
//! with [`known_good::update`], writes the list back (not with `--dry-run`) and prints each held epoch as one JSON
//! line on stdout. The behaviour check is `regen.sh --check-at COMMIT` (default: this checkout's
//! `conformance/upstream/regen.sh`). A waiver counts only if the commit on the list's branch that added its `commit =`
//! line is the maintainer's ([`known_good::waiver_author_ok`]).
//!
//! `known-good-job --validate-update OLD NEW --held FILE --upstream DIR`: the workflow's `publish` job checks what
//! `check` wrote before it commits anything or opens an issue. `check` runs upstream's code, so its output is
//! untrusted. NEW must be a change the walk can make to OLD ([`known_good::validate_update`]): the commits it may add
//! are those on DIR's `upstream/main` first-parent line after the walk's baseline up to NEW's `upstream_head`, which
//! must be at or after OLD's and on `upstream/main`. FILE must be held lines the walk can print for NEW
//! ([`known_good::validate_held`]). `updated` may be at most 10 minutes ahead of this machine's clock. The walk's holds
//! are re-checked ([`known_good::validate_hits`]): for each epoch NEW adds to, every commit of its span is scanned in
//! order, its rule (a) hits read from DIR against its first parent, and the first with hits and no OLD waiver whose
//! author check passes on OLD's history is where the walk holds: no added git may be at or after it, or outside the
//! span. The walk's baseline and OLD's `upstream_head` must be on `upstream/main`'s first-parent line, and the epochs
//! must place as the walk places them, up to NEW's `upstream_head`. The author check reads OLD's history, so
//! OLD must be the list file as committed in a whole (not shallow) clone of the list's branch. A hold is released only
//! by a waiver that passes the same check. Only git reads DIR:
//! nothing in it is built or run.
//!
//! `known-good-job --canonical FILE`: prints the list in FILE as [`known_good::to_toml`] writes it. [`parse`] keeps
//! reading lists with keys it does not know (older clients must read newer lists), so TOML comments and unknown keys
//! in `check`'s output would pass the validator untouched; `publish` commits this form of the validated list instead.
//!
//! Exits 0 on success, 2 for bad arguments or an unreadable list, 3 when git or the behaviour check can't run (nothing
//! is written then), or when `--validate-update` refuses the update.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};

use known_good::watch::{self, FUNCTION_FILES, Hunk};
use known_good::{
    Area, Commit, Held, List, Waiver, hits, parse, to_toml, update, utc_stamp, validate_held,
    validate_hits, validate_update, waiver_author_ok,
};

const DEBUGLINK_MD: &str = "docs/spec/debuglink.md";
const BOARD_C: &str = "boards/dm32/board.c";

struct Args {
    upstream: PathBuf,
    list: PathBuf,
    regen: PathBuf,
    dry_run: bool,
}

/// `--validate-update OLD NEW --held FILE --upstream DIR`.
struct Validate {
    upstream: PathBuf,
    old: PathBuf,
    new: PathBuf,
    held: PathBuf,
}

enum Mode {
    Walk(Args),
    Validate(Validate),
    Canonical(PathBuf),
}

/// How far ahead of this machine's clock a list's `updated` may be when `--validate-update` checks it.
const UPDATED_MARGIN_SECS: u64 = 10 * 60;

fn usage() -> ! {
    eprintln!(
        "usage: known-good-job --upstream DIR --list FILE [--regen FILE] [--dry-run]\n       \
         known-good-job --validate-update OLD NEW --held FILE --upstream DIR\n       \
         known-good-job --canonical FILE"
    );
    exit(2)
}

fn args() -> Mode {
    let mut upstream = None;
    let mut list = None;
    let mut validate = None;
    let mut held = None;
    let mut canonical = None;
    let mut regen =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/upstream/regen.sh");
    let mut dry_run = false;
    let mut it = std::env::args().skip(1);
    let next = |it: &mut std::iter::Skip<std::env::Args>| {
        PathBuf::from(it.next().unwrap_or_else(|| usage()))
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--upstream" => upstream = Some(next(&mut it)),
            "--list" => list = Some(next(&mut it)),
            "--regen" => regen = next(&mut it),
            "--dry-run" => dry_run = true,
            "--validate-update" => validate = Some((next(&mut it), next(&mut it))),
            "--held" => held = Some(next(&mut it)),
            "--canonical" => canonical = Some(next(&mut it)),
            _ => usage(),
        }
    }
    if let Some(file) = canonical {
        return match (upstream, list, validate, held, dry_run) {
            (None, None, None, None, false) => Mode::Canonical(file),
            _ => usage(),
        };
    }
    match (upstream, list, validate, held) {
        (Some(upstream), Some(list), None, None) => Mode::Walk(Args {
            upstream,
            list,
            regen,
            dry_run,
        }),
        (Some(upstream), None, Some((old, new)), Some(held)) if !dry_run => {
            Mode::Validate(Validate {
                upstream,
                old,
                new,
                held,
            })
        }
        _ => usage(),
    }
}

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("known-good-job: {msg}");
    exit(3)
}

/// `git -C dir args...`'s stdout, or `None` when it fails.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_or_fail(dir: &Path, args: &[&str]) -> String {
    git(dir, args).unwrap_or_else(|| {
        fail(format!(
            "git {} failed in {}",
            args.join(" "),
            dir.display()
        ))
    })
}

fn is_ancestor(dir: &Path, a: &str, b: &str) -> bool {
    git(dir, &["merge-base", "--is-ancestor", a, b]).is_some()
}

/// Where the walk's history starts (its baseline, `history[0]`): `upstream_head`, or the parent of the oldest
/// `held_at` of an open epoch when that is older.
fn baseline(dir: &Path, list: &List) -> String {
    let mut base = list.upstream_head.clone();
    for e in list
        .epochs
        .iter()
        .filter(|e| e.closed_by.is_empty() && !e.held_at.is_empty())
    {
        if let Some(parent) = git(dir, &["rev-parse", &format!("{}^", e.held_at)]) {
            let parent = parent.trim().to_string();
            if parent != base && is_ancestor(dir, &parent, &base) {
                base = parent;
            }
        }
    }
    base
}

/// The commits after `base` up to `head`, oldest first, along the first-parent line, with the paths each changed
/// against its first parent.
fn log(dir: &Path, base: &str, head: &str) -> Vec<(String, Vec<String>)> {
    let range = format!("{base}..{head}");
    let text = git_or_fail(
        dir,
        &[
            "log",
            "--reverse",
            "--first-parent",
            "--diff-merges=first-parent",
            // a rename is its old path deleted and its new path added: moving a watched file out is a hit
            "--no-renames",
            "--format=%x00%H",
            "--name-only",
            &range,
        ],
    );
    text.split('\0')
        .filter_map(|block| {
            let mut lines = block.lines().map(str::trim).filter(|l| !l.is_empty());
            let sha = lines.next()?.to_string();
            Some((sha, lines.map(String::from).collect()))
        })
        .collect()
}

fn show(dir: &Path, rev: &str, path: &str) -> Option<String> {
    git(dir, &["show", &format!("{rev}:{path}")])
}

/// The hunks of `path` in `sha`'s diff against its first parent; a diff git can't produce fails the job (exit 3)
/// rather than reading as "no hunks", which would be no hit.
fn diff_hunks(dir: &Path, sha: &str, path: &str) -> Vec<Hunk> {
    let d = git_or_fail(
        dir,
        &[
            "show",
            "-U0",
            "--format=",
            "--diff-merges=first-parent",
            "--no-renames",
            sha,
            "--",
            path,
        ],
    );
    watch::hunks(&d)
}

/// `path` at `rev`: `None` when the tree has no such file (added or deleted on this side); a file the tree has but
/// git can't read fails the job (exit 3).
fn show_side(dir: &Path, rev: &str, path: &str) -> Option<String> {
    let listed = git_or_fail(dir, &["ls-tree", "--name-only", rev, "--", path]);
    if listed.trim().is_empty() {
        return None;
    }
    Some(show(dir, rev, path).unwrap_or_else(|| fail(format!("can't read {path} at {rev}"))))
}

/// Reads one side of a diff: (that side's file, the hunks, whether it is the old side) to names.
type Reader<'a> = dyn Fn(&str, &[Hunk], bool) -> Vec<String> + 'a;

/// A commit as the walk needs it: its flash map, and for the files it changed, the debuglink sections and watched
/// functions its hunks touch (old side read at its first parent, new side at itself).
fn commit(dir: &Path, sha: &str, changed: Vec<String>) -> Commit {
    let flash_map = show(dir, sha, BOARD_C)
        .and_then(|t| watch::parse_flash_map(&t))
        .unwrap_or_default();
    let parent = format!("{sha}^");
    let sides = |path: &str, read: &Reader| -> Vec<String> {
        let hunks = diff_hunks(dir, sha, path);
        let mut out = Vec::new();
        for (rev, old) in [(parent.as_str(), true), (sha, false)] {
            if let Some(text) = show_side(dir, rev, path) {
                for s in read(&text, &hunks, old) {
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
        }
        out
    };
    let debuglink_sections = if changed.iter().any(|p| p == DEBUGLINK_MD) {
        sides(DEBUGLINK_MD, &|t, h, old| watch::headings_at(t, h, old))
    } else {
        vec![]
    };
    let mut functions = Vec::new();
    for f in FUNCTION_FILES
        .iter()
        .filter(|f| changed.iter().any(|p| p == *f))
    {
        for s in sides(f, &|t, h, old| watch::functions_at(f, t, h, old)) {
            if !functions.contains(&s) {
                functions.push(s);
            }
        }
    }
    Commit {
        sha: sha.to_string(),
        changed,
        debuglink_sections,
        functions,
        flash_map,
    }
}

/// Why an epoch's `from` can't be placed, if one can't: each must be on upstream/main (an ancestor of `head`, the walk's
/// last commit), at or before the baseline or on the walked first-parent line (`walked`, the commits after the
/// baseline), and, within an area, in the order of the ids' numbers (the order [`known_good::update`] walks them in),
/// each `from` at or after the previous one. The walk fails on it (exit 3); `--validate-update` refuses, with NEW's
/// `upstream_head` as `head`, so that a head cut short can't leave a newer epoch's `from` out of reach and stretch its
/// span back over the older epoch's commits.
fn place_epochs(
    dir: &Path,
    list: &List,
    base: &str,
    head: &str,
    walked: &[&str],
) -> Result<(), String> {
    for e in &list.epochs {
        if !is_ancestor(dir, &e.from, head) {
            return Err(format!(
                "epoch {}'s from {} is not on upstream/main at or before {head}",
                e.id, e.from
            ));
        }
        if !is_ancestor(dir, &e.from, base) && !walked.contains(&e.from.as_str()) {
            return Err(format!(
                "epoch {}'s from {} is not on upstream/main's first-parent line",
                e.id, e.from
            ));
        }
    }
    let number = |id: &str| id.rsplit_once('-').and_then(|(_, n)| n.parse::<u32>().ok());
    for area in [Area::Codeplug, Area::Iddb, Area::Live] {
        let mut es: Vec<_> = list.epochs.iter().filter(|e| e.area == area).collect();
        es.sort_by_key(|e| number(&e.id));
        for w in es.windows(2) {
            if !is_ancestor(dir, &w[0].from, &w[1].from) {
                return Err(format!(
                    "epoch {} starts at {}, which is not at or after {}'s from {}",
                    w[1].id, w[1].from, w[0].id, w[0].from
                ));
            }
        }
    }
    Ok(())
}

/// Whether waiver `w` counts: the commit on the list's branch that added its `commit = "..."` line to `list_name` (in
/// the repo at `list_dir`) is the maintainer's ([`waiver_author_ok`]).
fn waiver_ok(list_dir: &Path, list_name: &str, w: &Waiver) -> bool {
    if !w.commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let pattern = format!("commit *= *\"{}", w.commit);
    git(
        list_dir,
        &["log", "--format=%ae", "-G", &pattern, "--", list_name],
    )
    .is_some_and(|out| waiver_author_ok(&out))
}

/// The directory and file name of a list path (`known-good.toml` alone is in `.`).
fn list_location(list: &Path) -> (&Path, String) {
    let dir = list
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = list
        .file_name()
        .unwrap_or_else(|| usage())
        .to_string_lossy()
        .into_owned();
    (dir, name)
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn held_json(h: &Held) -> String {
    let reasons: Vec<String> = h.reasons.iter().map(|r| json_str(r)).collect();
    format!(
        "{{\"area\":{},\"sha\":{},\"reasons\":[{}]}}",
        json_str(h.area.name()),
        json_str(&h.sha),
        reasons.join(",")
    )
}

/// `--validate-update`: exits 3 with the reason when NEW is not a change the walk can make to OLD, or the held lines
/// are not ones it can print.
fn validate(v: &Validate) {
    let read = |p: &Path| -> List {
        let text =
            std::fs::read_to_string(p).unwrap_or_else(|e| fail(format!("{}: {e}", p.display())));
        parse(&text).unwrap_or_else(|e| fail(format!("{}: {e}", p.display())))
    };
    let (old, new) = (read(&v.old), read(&v.new));
    let held = std::fs::read_to_string(&v.held)
        .unwrap_or_else(|e| fail(format!("{}: {e}", v.held.display())));
    let dir = v.upstream.as_path();
    let main = git_or_fail(dir, &["rev-parse", "upstream/main"])
        .trim()
        .to_string();
    for sha in [&old.upstream_head, &new.upstream_head] {
        if sha.len() != 40 || !sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            fail(format!(
                "refused: upstream_head {sha:?} is not 40 lowercase hex"
            ));
        }
    }
    if !is_ancestor(dir, &new.upstream_head, &main) {
        fail(format!(
            "refused: the new upstream_head {} is not on upstream/main {main}",
            new.upstream_head
        ));
    }
    if !is_ancestor(dir, &old.upstream_head, &new.upstream_head) {
        fail(format!(
            "refused: the new upstream_head {} is not at or after the old one {}",
            new.upstream_head, old.upstream_head
        ));
    }
    // the commits the walk could have examined, oldest first (validate_update places a hold by its position): from its
    // baseline (before the oldest open hold, as `main` computes it, so a waiver's release of a commit before the old
    // head is allowed) to the new head, first-parent
    let base = baseline(dir, &old);
    let range: Vec<String> = git_or_fail(
        dir,
        &[
            "rev-list",
            "--reverse",
            "--first-parent",
            &format!("{base}..{}", new.upstream_head),
        ],
    )
    .lines()
    .map(|l| l.trim().to_string())
    .filter(|l| !l.is_empty())
    .collect();
    // the walk compares the first commit after its baseline with the baseline, the re-check below with the commit's
    // first parent: the same commit only when the baseline is on upstream/main's first-parent line
    if let Some(first) = range.first() {
        let parent = git_or_fail(dir, &["rev-parse", &format!("{first}^")])
            .trim()
            .to_string();
        if parent != base {
            fail(format!(
                "refused: the walk's baseline {base} is not on upstream/main's first-parent line (the first commit \
                 after it, {first}, has first parent {parent})"
            ));
        }
    }
    // NEW's head is where this walk stopped: the baseline or a commit on upstream/main's first-parent line after it (an
    // ancestor of upstream/main merged in from a side branch is one the walk never examines)
    if new.upstream_head != base
        && !git_or_fail(
            dir,
            &["rev-list", "--first-parent", &format!("{base}..{main}")],
        )
        .lines()
        .any(|l| l.trim() == new.upstream_head)
    {
        fail(format!(
            "refused: the new upstream_head {} is not on upstream/main's first-parent line after the walk's baseline \
             {base}",
            new.upstream_head
        ));
    }
    // OLD's head is where the last walk stopped: on the line the walk examines, at the baseline or after it
    if old.upstream_head != base && !range.contains(&old.upstream_head) {
        fail(format!(
            "refused: the old upstream_head {} is not on upstream/main's first-parent line from the walk's baseline \
             {base} to the new head {}",
            old.upstream_head, new.upstream_head
        ));
    }
    // the epochs placed as the walk places them, against the history up to NEW's head
    let walked: Vec<&str> = range.iter().map(String::as_str).collect();
    if let Err(e) = place_epochs(dir, &new, &base, &new.upstream_head, &walked) {
        fail(format!("refused: {e}"));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let latest = utc_stamp(now + UPDATED_MARGIN_SECS);
    // the waivers' authors come from OLD's own history (the `known-good` branch, which must be whole: a shallow
    // clone's one commit would read as the author of every waiver); a hold is released only by a waiver that passes
    let (list_dir, list_name) = list_location(&v.old);
    if git_or_fail(list_dir, &["rev-parse", "--is-shallow-repository"]).trim() != "false" {
        fail(format!(
            "refused: {} is in a shallow clone: the waivers' authors can't be read from its history",
            v.old.display()
        ));
    }
    let waivers_ok = |w: &Waiver| waiver_ok(list_dir, &list_name, w);
    if let Err(e) = validate_update(&old, &new, &range, &latest, &waivers_ok) {
        fail(format!("refused: {}: {e}", v.new.display()));
    }
    // the walk's holds, re-checked: its rule (a) scan over each added-to epoch's span, from git alone
    let read: RefCell<HashMap<String, (Commit, Commit)>> = RefCell::new(HashMap::new());
    let hits_at = |area: Area, sha: &str| -> Vec<String> {
        if !read.borrow().contains_key(sha) {
            let parent = git_or_fail(dir, &["rev-parse", &format!("{sha}^")])
                .trim()
                .to_string();
            let changed = log(dir, &parent, sha)
                .into_iter()
                .find(|(s, _)| s == sha)
                .map(|(_, c)| c)
                .unwrap_or_else(|| fail(format!("can't list what {sha} changed")));
            let pair = (commit(dir, &parent, vec![]), commit(dir, sha, changed));
            read.borrow_mut().insert(sha.to_string(), pair);
        }
        let read = read.borrow();
        let (prev, c) = &read[sha];
        hits(area, prev, c)
    };
    if let Err(e) = validate_hits(&old, &new, &range, &hits_at, &waivers_ok) {
        fail(format!("refused: {}: {e}", v.new.display()));
    }
    if let Err(e) = validate_held(&held, &new) {
        fail(format!("refused: {}: {e}", v.held.display()));
    }
    eprintln!("known-good-job: the update is one the walk can make");
}

fn main() {
    let a = match args() {
        Mode::Walk(a) => a,
        Mode::Validate(v) => {
            validate(&v);
            return;
        }
        Mode::Canonical(file) => {
            let list = std::fs::read_to_string(&file)
                .map_err(|e| e.to_string())
                .and_then(|t| parse(&t))
                .unwrap_or_else(|e| {
                    eprintln!("known-good-job: {}: {e}", file.display());
                    exit(2)
                });
            print!("{}", to_toml(&list));
            return;
        }
    };
    let text = std::fs::read_to_string(&a.list).unwrap_or_else(|e| {
        eprintln!("known-good-job: {}: {e}", a.list.display());
        exit(2)
    });
    let list = parse(&text).unwrap_or_else(|e| {
        eprintln!("known-good-job: {}: {e}", a.list.display());
        exit(2)
    });
    let dir = a.upstream.as_path();
    let head = git_or_fail(dir, &["rev-parse", "upstream/main"])
        .trim()
        .to_string();
    let base = baseline(dir, &list);
    if !is_ancestor(dir, &base, &head) {
        fail(format!("{base} is not an ancestor of upstream/main {head}"));
    }
    let mut history = vec![commit(dir, &base, vec![])];
    for (sha, changed) in log(dir, &base, &head) {
        history.push(commit(dir, &sha, changed));
    }
    let walked: Vec<&str> = history[1..].iter().map(|c| c.sha.as_str()).collect();
    if let Err(e) = place_epochs(dir, &list, &base, &head, &walked) {
        fail(e);
    }

    // the behaviour check, once per commit
    let checked: RefCell<HashMap<String, bool>> = RefCell::new(HashMap::new());
    let behaviour_ok = |sha: &str| -> bool {
        if let Some(&r) = checked.borrow().get(sha) {
            return r;
        }
        let status = Command::new(&a.regen)
            .arg("--check-at")
            .arg(sha)
            .env("DM32_UPSTREAM_DIR", dir)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap_or_else(|e| fail(format!("{}: {e}", a.regen.display())));
        let r = match status.code() {
            Some(0) => true,
            Some(1) => false,
            _ => fail(format!(
                "{} --check-at {sha} could not run ({status})",
                a.regen.display()
            )),
        };
        checked.borrow_mut().insert(sha.to_string(), r);
        r
    };

    // a waiver counts if the maintainer's commit added its `commit = "..."` line on the list's branch
    let (list_dir, list_name) = list_location(&a.list);
    let waivers_ok = |w: &Waiver| waiver_ok(list_dir, &list_name, w);

    let (out, held) = update(&list, &history, &behaviour_ok, &waivers_ok);
    if !a.dry_run {
        std::fs::write(&a.list, to_toml(&out))
            .unwrap_or_else(|e| fail(format!("{}: {e}", a.list.display())));
    }
    for h in &held {
        println!("{}", held_json(h));
    }
}
