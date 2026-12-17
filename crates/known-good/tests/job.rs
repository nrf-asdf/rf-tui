//! `known-good-job`'s git plumbing against throwaway repos under the target dir: renames, the waiver author lookup,
//! an unreadable diff and epochs it can't place. No network; the behaviour check is `true`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const MAINTAINER: &str = "364610958+nrf-asdf@users.noreply.github.com";
const BOT: &str = "41898282+github-actions[bot]@users.noreply.github.com";

const BOARD: &str = "const hal_flash_map_t board_flash_map = {\n\t.settings_addr = 0x711000u,\n\t.settings_size = 0x008000u,\n\t.journal_addr = 0x719000u,\n\t.openfw_flash = 0x720000u,\n\t.openfw_end = 0xF00000u,\n\t.native_addr = 0xF00000u,\n};\n";

const DEBUGLINK_C: &str = "#include \"debuglink.h\"\n\nstatic size_t cmd_screenshot(void)\n{\n\treturn 0;\n}\n\nstatic size_t cmd_radio(void)\n{\n\treturn 1;\n}\n";

fn dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("job")
        .join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn git(dir: &Path, email: &str, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", &format!("user.email={email}")])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(dir: &Path, path: &str, text: &str) {
    let p = dir.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// An upstream repo with commit 0 (board.c, a codeplug file, debuglink.c); `then` makes the later commits. Returns
/// the shas, oldest first, and points `upstream/main` at the last.
fn upstream(name: &str, then: &[&dyn Fn(&Path)]) -> (PathBuf, Vec<String>) {
    let d = dir(name);
    git(&d, "u@example.com", &["init", "-q"]);
    write(&d, "boards/dm32/board.c", BOARD);
    write(
        &d,
        "core/codeplug/codeplug_tag.c",
        &"/* a codeplug file */\n".repeat(20),
    );
    write(&d, "core/debuglink/debuglink.c", DEBUGLINK_C);
    git(&d, "u@example.com", &["add", "-A"]);
    git(&d, "u@example.com", &["commit", "-qm", "c0"]);
    let mut shas = vec![git(&d, "u@example.com", &["rev-parse", "HEAD"])];
    for (i, f) in then.iter().enumerate() {
        f(&d);
        git(&d, "u@example.com", &["add", "-A"]);
        git(
            &d,
            "u@example.com",
            &["commit", "-qm", &format!("c{}", i + 1)],
        );
        shas.push(git(&d, "u@example.com", &["rev-parse", "HEAD"]));
    }
    git(
        &d,
        "u@example.com",
        &["update-ref", "refs/remotes/upstream/main", "HEAD"],
    );
    (d, shas)
}

fn epoch(id: &str, from: &str, held_at: &str) -> String {
    let area = id.rsplit_once('-').unwrap().0;
    format!(
        "[[epoch]]\narea = \"{area}\"\nid = \"{id}\"\nfrom = \"{from}\"\ngits = [\"{}\"]\nheld_at = \"{held_at}\"\nclosed_by = \"\"\n",
        &from[..8]
    )
}

/// A list repo whose first commit (by the job) holds `epochs`; returns the list's path.
fn list_repo(name: &str, head: &str, epochs: &str) -> PathBuf {
    let d = dir(name);
    git(&d, BOT, &["init", "-q"]);
    write(
        &d,
        "known-good.toml",
        &format!(
            "format = 1\nupdated = \"2026-12-17T00:00:00Z\"\nupstream_head = \"{head}\"\n{epochs}"
        ),
    );
    git(&d, BOT, &["add", "-A"]);
    git(&d, BOT, &["commit", "-qm", "job run"]);
    d.join("known-good.toml")
}

fn add_waiver(list: &Path, email: &str, commit: &str) {
    let mut text = std::fs::read_to_string(list).unwrap();
    text += &format!(
        "[[waiver]]\narea = \"codeplug\"\ncommit = \"{commit}\"\nby = \"nrf-asdf\"\nnote = \"t\"\n"
    );
    std::fs::write(list, text).unwrap();
    git(list.parent().unwrap(), email, &["commit", "-qam", "waiver"]);
}

fn job(upstream: &Path, list: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_known-good-job"))
        .arg("--upstream")
        .arg(upstream)
        .arg("--list")
        .arg(list)
        .args(["--regen", "true", "--dry-run"])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    assert!(
        o.status.success(),
        "exit {:?}: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn rename_out_of_watched_path_holds() {
    let mv = |d: &Path| {
        std::fs::create_dir_all(d.join("core/other")).unwrap();
        std::fs::rename(
            d.join("core/codeplug/codeplug_tag.c"),
            d.join("core/other/codeplug_tag.c"),
        )
        .unwrap();
    };
    let (up, shas) = upstream("rename-up", &[&mv]);
    let list = list_repo("rename-list", &shas[0], &epoch("codeplug-1", &shas[0], ""));
    let out = stdout(&job(&up, &list));
    assert!(
        out.contains(&format!("\"sha\":\"{}\"", shas[1]))
            && out.contains("core/codeplug/codeplug_tag.c"),
        "{out}"
    );
}

#[test]
fn waiver_author_from_the_list_branch() {
    let edit = |d: &Path| write(d, "core/codeplug/codeplug_tag.c", "/* edited */\n");
    for (email, released) in [
        (MAINTAINER, true),
        ("someone@example.com", false),
        (BOT, false),
    ] {
        let (up, shas) = upstream("waiver-up", &[&edit]);
        // the job held codeplug-1 at commit 1 (its own commit writes held_at = "<sha>"), then the waiver landed
        let list = list_repo(
            "waiver-list",
            &shas[1],
            &epoch("codeplug-1", &shas[0], &shas[1]),
        );
        add_waiver(&list, email, &shas[1]);
        let out = stdout(&job(&up, &list));
        assert_eq!(out.is_empty(), released, "{email}: {out}");
    }
}

#[test]
fn unreadable_diff_fails() {
    let edit = |d: &Path| {
        write(
            d,
            "core/debuglink/debuglink.c",
            &DEBUGLINK_C.replace("return 1", "return 2"),
        )
    };
    let (up, shas) = upstream("unreadable-up", &[&edit]);
    // lose the edited file's blob: its diff can't be read, but the commit's name list still can
    let blob = git(
        &up,
        "u@example.com",
        &[
            "rev-parse",
            &format!("{}:core/debuglink/debuglink.c", shas[1]),
        ],
    );
    std::fs::remove_file(up.join(".git/objects").join(&blob[..2]).join(&blob[2..])).unwrap();
    let list = list_repo("unreadable-list", &shas[0], &epoch("live-1", &shas[0], ""));
    let o = job(&up, &list);
    assert_eq!(
        o.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
}

#[test]
fn unplaceable_epoch_fails() {
    let one = |d: &Path| write(d, "README.md", "1\n");
    let two = |d: &Path| write(d, "README.md", "2\n");
    let (up, shas) = upstream("place-up", &[&one, &two]);
    // a from the clone doesn't have
    let nowhere = "0123456789abcdef0123456789abcdef01234567";
    let list = list_repo(
        "place-list",
        &shas[0],
        &(epoch("codeplug-1", &shas[0], "") + &epoch("codeplug-2", nowhere, "")),
    );
    assert_eq!(job(&up, &list).status.code(), Some(3));
    // ids that disagree with the froms' ancestry: codeplug-2 starts before codeplug-1
    let list = list_repo(
        "place-list",
        &shas[0],
        &(epoch("codeplug-1", &shas[1], "") + &epoch("codeplug-2", &shas[0], "")),
    );
    assert_eq!(job(&up, &list).status.code(), Some(3));
    // in order, the job runs
    let list = list_repo(
        "place-list",
        &shas[0],
        &(epoch("codeplug-1", &shas[0], "") + &epoch("codeplug-2", &shas[1], "")),
    );
    stdout(&job(&up, &list));
}

/// `known-good-job --validate-update OLD NEW --held FILE --upstream DIR`: `publish`'s check of what `check` wrote.
fn validate(upstream: &Path, old: &Path, new: &Path, held: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_known-good-job"))
        .arg("--validate-update")
        .arg(old)
        .arg(new)
        .arg("--held")
        .arg(held)
        .arg("--upstream")
        .arg(upstream)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap()
}

/// The job run for real (it writes the list back): its held lines.
fn job_writes(upstream: &Path, list: &Path) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_known-good-job"))
        .arg("--upstream")
        .arg(upstream)
        .arg("--list")
        .arg(list)
        .args(["--regen", "true"])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    stdout(&o)
}

/// An upstream whose commit 1 edits a codeplug file and 2 and 3 do not; the old list examined up to commit 2 and holds
/// codeplug-1 at 1, with the maintainer's waiver for it. The job releases 1 and admits 1 to 3 (1 and 2 are at or
/// before the old `upstream_head`: the walk starts before the oldest hold). Returns (upstream, shas, OLD, NEW, held).
fn walked_release(name: &str) -> (PathBuf, Vec<String>, PathBuf, PathBuf, PathBuf) {
    let edit = |d: &Path| write(d, "core/codeplug/codeplug_tag.c", "/* edited */\n");
    let two = |d: &Path| write(d, "README.md", "2\n");
    let three = |d: &Path| write(d, "README.md", "3\n");
    let (up, shas) = upstream(&format!("{name}-up"), &[&edit, &two, &three]);
    let list = list_repo(
        &format!("{name}-list"),
        &shas[2],
        &epoch("codeplug-1", &shas[0], &shas[1]),
    );
    add_waiver(&list, MAINTAINER, &shas[1]);
    let old = list.with_file_name("old.toml");
    std::fs::copy(&list, &old).unwrap();
    let held_lines = job_writes(&up, &list);
    let held = list.with_file_name("held.jsonl");
    std::fs::write(&held, held_lines).unwrap();
    (up, shas, old, list, held)
}

#[test]
fn validate_update_accepts_the_walk_and_a_waiver_release() {
    let (up, shas, old, new, held) = walked_release("validate-ok");
    let text = std::fs::read_to_string(&new).unwrap();
    for s in &shas[1..] {
        assert!(text.contains(&s[..8]), "{s} admitted: {text}");
    }
    let o = validate(&up, &old, &new, &held);
    assert!(
        o.status.success(),
        "exit {:?}: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn validate_update_rejects_what_the_walk_cannot_write() {
    let (up, shas, old, new, held) = walked_release("validate-bad");
    let walked = std::fs::read_to_string(&new).unwrap();
    // a commit off upstream/main's first-parent line
    let tree = git(
        &up,
        "u@example.com",
        &["rev-parse", &format!("{}^{{tree}}", shas[0])],
    );
    let side = git(
        &up,
        "u@example.com",
        &["commit-tree", &tree, "-p", &shas[0], "-m", "side"],
    );
    let bad = |what: &str, why: &str, text: String, held_text: Option<&str>| {
        let n = new.with_file_name("bad.toml");
        std::fs::write(&n, text).unwrap();
        let h = new.with_file_name("bad-held.jsonl");
        std::fs::write(
            &h,
            held_text.map_or_else(|| std::fs::read_to_string(&held).unwrap(), String::from),
        )
        .unwrap();
        let o = validate(&up, &old, &n, &h);
        let err = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(3), "{what}: {err}");
        assert!(err.contains(why), "{what}: {err}");
    };
    bad(
        "a git off upstream/main",
        "not an upstream commit the walk examined",
        walked.replacen(
            &format!("\"{}\"", &shas[3][..8]),
            &format!("\"{}\", \"{}\"", &shas[3][..8], &side[..8]),
            1,
        ),
        None,
    );
    bad(
        "upstream_head off upstream/main",
        "is not on upstream/main",
        walked.replacen(
            &format!("upstream_head = \"{}\"", shas[3]),
            &format!("upstream_head = \"{side}\""),
            1,
        ),
        None,
    );
    bad(
        "a waiver dropped",
        "the waivers changed",
        walked[..walked.find("[[waiver]]").unwrap()].to_string(),
        None,
    );
    bad("not a list", "malformed", "format = ".into(), None);
    bad(
        "a held line for no hold",
        "no codeplug epoch in the new list is held at",
        walked.clone(),
        Some(&format!(
            "{{\"area\":\"codeplug\",\"sha\":\"{}\",\"reasons\":[\"r\"]}}\n",
            shas[2]
        )),
    );
}

/// Through git: a `board.c` the job cannot parse holds codeplug and iddb at that commit, not live.
#[test]
fn unparseable_board_c_holds() {
    let garble = |d: &Path| write(d, "boards/dm32/board.c", "/* the map moved elsewhere */\n");
    let (up, shas) = upstream("board-up", &[&garble]);
    let list = list_repo(
        "board-list",
        &shas[0],
        &(epoch("codeplug-1", &shas[0], "")
            + &epoch("iddb-1", &shas[0], "")
            + &epoch("live-1", &shas[0], "")),
    );
    let out = stdout(&job(&up, &list));
    for area in ["codeplug", "iddb"] {
        assert!(
            out.lines()
                .any(|l| l.contains(&format!("\"area\":\"{area}\""))
                    && l.contains(&shas[1])
                    && l.contains("not readable")),
            "{area}: {out}"
        );
    }
    assert!(!out.contains("\"live\""), "{out}");
}
