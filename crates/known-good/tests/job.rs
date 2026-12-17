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
/// before the old `upstream_head`: the walk starts before the oldest hold). Returns (upstream, shas, OLD, NEW, held):
/// OLD is the list as committed in its repo, NEW the walked copy beside it.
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
    let held_lines = job_writes(&up, &list);
    // OLD stays the committed list (the validator reads the waivers' authors from its history), NEW beside it
    let new = list.with_file_name("new.toml");
    std::fs::copy(&list, &new).unwrap();
    git(
        list.parent().unwrap(),
        BOT,
        &["checkout", "-q", "--", "known-good.toml"],
    );
    let held = list.with_file_name("held.jsonl");
    std::fs::write(&held, held_lines).unwrap();
    (up, shas, list, new, held)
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

/// Through the binary (and so `range` as git lists it): a held epoch with no waiver for its hold may not gain the held
/// commit or a later one, even with `held_at` left as it was.
#[test]
fn validate_update_refuses_gits_past_an_unwaived_hold() {
    let edit = |d: &Path| write(d, "core/codeplug/codeplug_tag.c", "/* edited */\n");
    let two = |d: &Path| write(d, "README.md", "2\n");
    let three = |d: &Path| write(d, "README.md", "3\n");
    let (up, shas) = upstream("unwaived-up", &[&edit, &two, &three]);
    let list = list_repo(
        "unwaived-list",
        &shas[2],
        &epoch("codeplug-1", &shas[0], &shas[1]),
    );
    let old = std::fs::read_to_string(&list).unwrap();
    let held = list.with_file_name("held.jsonl");
    std::fs::write(&held, "").unwrap();
    let new = list.with_file_name("new.toml");
    for added in [vec![1], vec![3], vec![1, 2, 3]] {
        let gits: Vec<String> = std::iter::once(&shas[0])
            .chain(added.iter().map(|&i| &shas[i]))
            .map(|s| format!("\"{}\"", &s[..8]))
            .collect();
        let text = old
            .replacen(
                &format!("gits = [\"{}\"]", &shas[0][..8]),
                &format!("gits = [{}]", gits.join(", ")),
                1,
            )
            .replacen(
                &format!("upstream_head = \"{}\"", shas[2]),
                &format!("upstream_head = \"{}\"", shas[3]),
                1,
            );
        assert_ne!(text, old);
        std::fs::write(&new, text).unwrap();
        let o = validate(&up, &list, &new, &held);
        let err = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(3), "{added:?}: {err}");
        assert!(err.contains("at or after the hold"), "{added:?}: {err}");
    }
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

/// The `run:` script of the step named `name` in `.github/workflows/known-good.yml`, dedented: the workflow's own
/// shell, so these tests run what `publish` runs.
fn workflow_step(name: &str) -> String {
    let yml = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/known-good.yml"),
    )
    .unwrap();
    let lines: Vec<&str> = yml.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.trim() == format!("- name: {name}"))
        .unwrap_or_else(|| panic!("known-good.yml has no step named {name:?}"));
    let step_indent = lines[at].len() - lines[at].trim_start().len();
    let run = (at + 1..lines.len())
        .take_while(|&i| {
            let l = lines[i];
            l.trim().is_empty() || l.len() - l.trim_start().len() > step_indent
        })
        .find(|&i| lines[i].trim() == "run: |")
        .unwrap_or_else(|| panic!("step {name:?} has no `run: |` block"));
    let key_indent = lines[run].len() - lines[run].trim_start().len();
    let body: Vec<&str> = lines[run + 1..]
        .iter()
        .take_while(|l| l.trim().is_empty() || l.len() - l.trim_start().len() > key_indent)
        .copied()
        .collect();
    let indent = body
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    body.iter()
        .map(|l| l.get(indent..).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

/// Runs a workflow step's script with bash in `cwd`, with `RUNNER_TEMP` (holding `out/`) and `GITHUB_OUTPUT` set.
fn run_step(script: &str, cwd: &Path, runner_temp: &Path) -> Output {
    Command::new("bash")
        .arg("-c")
        .arg(script)
        .current_dir(cwd)
        .env("RUNNER_TEMP", runner_temp)
        .env("GITHUB_OUTPUT", runner_temp.join("github-output"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap()
}

/// `check` runs upstream's code, so the `list-sha` it hands `publish` is untrusted. `publish` fetches `known-good`
/// from origin and goes on only when `list-sha` is exactly the branch's tip: not an older commit, not one that merely
/// descends from the tip (a commit GitHub would serve from a fork through cross-fork object references), and not
/// the tip of a clone that went stale while the run was going.
#[test]
fn publish_bases_on_the_branch_tip_only() {
    let script = workflow_step("The list is still at the commit check read");
    // origin: a bare repo whose known-good branch has k0 then k1
    let work = dir("tip-work");
    git(&work, BOT, &["init", "-q", "-b", "known-good"]);
    write(&work, "known-good.toml", "format = 1\n");
    git(&work, BOT, &["add", "-A"]);
    git(&work, BOT, &["commit", "-qm", "k0"]);
    let k0 = git(&work, BOT, &["rev-parse", "HEAD"]);
    write(&work, "known-good.toml", "format = 1\n# k1\n");
    git(&work, BOT, &["commit", "-qam", "k1"]);
    let k1 = git(&work, BOT, &["rev-parse", "HEAD"]);
    let origin = dir("tip-origin");
    git(&origin, BOT, &["init", "-q", "--bare"]);
    git(
        &work,
        BOT,
        &[
            "push",
            "-q",
            origin.to_str().unwrap(),
            "known-good:refs/heads/known-good",
        ],
    );
    // a commit on top of the tip that is fetchable from origin but not on the branch (a fork's pull request ref)
    write(&work, "known-good.toml", "format = 1\n# attacker\n");
    git(&work, BOT, &["commit", "-qam", "attacker"]);
    let child = git(&work, BOT, &["rev-parse", "HEAD"]);
    git(
        &work,
        BOT,
        &[
            "push",
            "-q",
            origin.to_str().unwrap(),
            "HEAD:refs/pull/1/head",
        ],
    );
    let clone = |name: &str| -> PathBuf {
        let d = dir(name);
        std::fs::remove_dir(&d).unwrap();
        git(
            d.parent().unwrap(),
            BOT,
            &[
                "clone",
                "-q",
                "--branch",
                "known-good",
                origin.to_str().unwrap(),
                d.to_str().unwrap(),
            ],
        );
        // the clone has the attacker's commit too, as a checkout of it would
        git(&d, BOT, &["fetch", "-q", "origin", "refs/pull/1/head"]);
        d
    };
    let temp = |sha: &str| -> PathBuf {
        let t = dir("tip-temp");
        std::fs::create_dir_all(t.join("out")).unwrap();
        std::fs::write(t.join("out/list-sha"), format!("{sha}\n")).unwrap();
        t
    };

    // the tip: accepted, and the list is checked out at it
    let list = clone("tip-list");
    let o = run_step(&script, &list, &temp(&k1));
    assert!(
        o.status.success(),
        "the tip refused: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(git(&list, BOT, &["rev-parse", "HEAD"]), k1);

    for (what, sha) in [
        ("an older commit", k0.as_str()),
        ("a descendant of the tip", child.as_str()),
        ("not a hash", "HEAD"),
        ("a short hash", &k1[..8]),
    ] {
        let list = clone("tip-list");
        let o = run_step(&script, &list, &temp(sha));
        assert!(
            !o.status.success(),
            "{what} let through: {}",
            String::from_utf8_lossy(&o.stdout)
        );
    }

    // someone pushed to known-good after this clone was made: origin's tip is fetched, and check's commit is no
    // longer it
    let list = clone("tip-list");
    git(&work, BOT, &["reset", "-q", "--hard", &k1]);
    write(&work, "known-good.toml", "format = 1\n# a waiver\n");
    git(&work, MAINTAINER, &["commit", "-qam", "waiver"]);
    git(
        &work,
        BOT,
        &[
            "push",
            "-q",
            origin.to_str().unwrap(),
            "known-good:refs/heads/known-good",
        ],
    );
    let o = run_step(&script, &list, &temp(&k1));
    assert!(
        !o.status.success(),
        "a stale tip let through: {}",
        String::from_utf8_lossy(&o.stdout)
    );
}

/// `known-good-job --canonical FILE`: the list as [`known_good::to_toml`] writes it. What `check` wrote may carry TOML
/// comments and keys this build does not know; `parse` lets them through (older clients must read newer lists), so
/// `publish` commits only the canonical form of what it validated.
#[test]
fn canonical_drops_what_the_validator_did_not_read() {
    let d = dir("canonical");
    let head = "a".repeat(40);
    let text = format!(
        "# check could write anything here\nformat = 1\nupdated = \"2026-12-17T00:00:00Z\"\nupstream_head = \"{head}\"\n\
         smuggled = \"top level\"\n\
         [[epoch]]\narea = \"codeplug\"\nid = \"codeplug-1\"\nfrom = \"{head}\"\ngits = [\"aaaaaaaa\"]\nheld_at = \"\"\nclosed_by = \"\"\n\
         extra = 1 # in an epoch\n\
         [[waiver]]\narea = \"codeplug\"\ncommit = \"aaaaaaaa\"\nby = \"nrf-asdf\"\nnote = \"t\"\nalso = true\n"
    );
    let f = d.join("new.toml");
    std::fs::write(&f, &text).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_known-good-job"))
        .arg("--canonical")
        .arg(&f)
        .output()
        .unwrap();
    let out = stdout(&o);
    let parsed = known_good::parse(&text).unwrap();
    assert_eq!(out, known_good::to_toml(&parsed));
    for gone in ["#", "smuggled", "extra", "also"] {
        assert!(!out.contains(gone), "{gone} kept: {out}");
    }
    // a file that is not a list: nothing on stdout, exit 2
    std::fs::write(&f, "format = ").unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_known-good-job"))
        .arg("--canonical")
        .arg(&f)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(o.stdout.is_empty());
}

/// `publish`'s own steps, after the validator: the list it pushes to `known-good` is the canonical form of `check`'s
/// file, not the file itself.
#[test]
fn publish_commits_the_canonical_list() {
    let head = "b".repeat(40);
    let base = format!(
        "format = 1\nupdated = \"2026-12-17T00:00:00Z\"\nupstream_head = \"{head}\"\n\
         [[epoch]]\narea = \"live\"\nid = \"live-1\"\nfrom = \"{head}\"\ngits = [\"bbbbbbbb\"]\nheld_at = \"\"\nclosed_by = \"\"\n"
    );
    // origin's known-good, as a job run left it (canonical)
    let work = dir("publish-work");
    git(&work, BOT, &["init", "-q", "-b", "known-good"]);
    write(
        &work,
        "known-good.toml",
        &known_good::to_toml(&known_good::parse(&base).unwrap()),
    );
    git(&work, BOT, &["add", "-A"]);
    git(&work, BOT, &["commit", "-qm", "k0"]);
    let origin = dir("publish-origin");
    git(&origin, BOT, &["init", "-q", "--bare"]);
    git(
        &work,
        BOT,
        &[
            "push",
            "-q",
            origin.to_str().unwrap(),
            "known-good:refs/heads/known-good",
        ],
    );
    // publish's workspace: the validator at src/target/release, the list cloned at list/
    let ws = dir("publish-ws");
    std::fs::create_dir_all(ws.join("src/target/release")).unwrap();
    std::fs::copy(
        env!("CARGO_BIN_EXE_known-good-job"),
        ws.join("src/target/release/known-good-job"),
    )
    .unwrap();
    git(
        &ws,
        BOT,
        &[
            "clone",
            "-q",
            "--branch",
            "known-good",
            origin.to_str().unwrap(),
            "list",
        ],
    );
    // check's output: one more git, a comment and an unknown key
    let temp = dir("publish-temp");
    std::fs::create_dir_all(temp.join("out")).unwrap();
    let new = base
        .replacen("2026-12-17T00:00:00Z", "2026-12-18T00:00:00Z", 1)
        .replacen(
            "gits = [\"bbbbbbbb\"]",
            "gits = [\"bbbbbbbb\", \"cccccccc\"]",
            1,
        )
        + "# a comment\nsmuggled = 1\n";
    std::fs::write(temp.join("out/known-good.toml"), &new).unwrap();
    let ok = |o: Output, what: &str| {
        assert!(
            o.status.success(),
            "{what}: {}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
    };
    ok(
        run_step(&workflow_step("The list's canonical form"), &ws, &temp),
        "canonical",
    );
    ok(
        run_step(&workflow_step("Commit the list"), &ws.join("list"), &temp),
        "commit",
    );
    let pushed = git(&origin, BOT, &["show", "known-good:known-good.toml"]);
    let want = known_good::to_toml(&known_good::parse(&new).unwrap());
    assert_eq!(pushed, want.trim_end());
    assert!(
        !pushed.contains("smuggled") && !pushed.contains('#'),
        "{pushed}"
    );
}

// ---- publish's trusted re-check of the walk's holds ----
//
// `check` alone ran the walk, so `publish` recomputes the rule (a) hits (paths, flash map, debuglink sections and
// functions) of every git added to an epoch, against its first parent, with main's code: a hit is admitted only under
// an OLD waiver for (area, commit) whose author check passes on the list branch's history.

/// `old` (a list committed in its list repo) changed by `f`, written beside it as new.toml, with an empty held.jsonl.
/// Returns (NEW, held).
fn changed(old: &Path, f: impl FnOnce(&mut known_good::List)) -> (PathBuf, PathBuf) {
    let mut list = known_good::parse(&std::fs::read_to_string(old).unwrap()).unwrap();
    f(&mut list);
    let new = old.with_file_name("new.toml");
    std::fs::write(&new, known_good::to_toml(&list)).unwrap();
    let held = old.with_file_name("held.jsonl");
    std::fs::write(&held, "").unwrap();
    (new, held)
}

/// Adds the 8-hex gits of `shas` to epoch `id`.
fn add_gits(list: &mut known_good::List, id: &str, shas: &[&String]) {
    let e = list.epochs.iter_mut().find(|e| e.id == id).unwrap();
    e.gits.extend(shas.iter().map(|s| s[..8].to_string()));
}

fn refused(o: &Output, needles: &[&str]) {
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(3), "not refused: {err}");
    for n in needles {
        assert!(err.contains(n), "{n:?} not in: {err}");
    }
}

fn accepted(o: &Output) {
    assert!(
        o.status.success(),
        "refused: exit {:?}: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
}

fn codeplug_edit(text: &'static str) -> impl Fn(&Path) {
    move |d: &Path| write(d, "core/codeplug/codeplug_tag.c", text)
}

#[test]
fn recheck_refuses_a_hit_with_no_hold() {
    let edit = codeplug_edit("/* edited */\n");
    let (up, shas) = upstream("recheck-nohold-up", &[&edit]);
    let old = list_repo(
        "recheck-nohold-list",
        &shas[0],
        &epoch("codeplug-1", &shas[0], ""),
    );
    // check left the hold out: c1 added, nothing held
    let (new, held) = changed(&old, |l| {
        add_gits(l, "codeplug-1", &[&shas[1]]);
        l.upstream_head = shas[1].clone();
    });
    refused(
        &validate(&up, &old, &new, &held),
        &["codeplug-1", &shas[1], "core/codeplug/codeplug_tag.c"],
    );
}

#[test]
fn recheck_refuses_a_hit_after_a_waiver_release() {
    let edit = codeplug_edit("/* edited */\n");
    let two = |d: &Path| write(d, "README.md", "2\n");
    let again = codeplug_edit("/* edited again */\n");
    let (up, shas) = upstream("recheck-after-up", &[&edit, &two, &again]);
    let old = list_repo(
        "recheck-after-list",
        &shas[2],
        &epoch("codeplug-1", &shas[0], &shas[1]),
    );
    add_waiver(&old, MAINTAINER, &shas[1]);
    // the waiver releases c1; the walk must hold again at c3, but check carried on past it
    let (new, held) = changed(&old, |l| {
        add_gits(l, "codeplug-1", &[&shas[1], &shas[2], &shas[3]]);
        l.epochs[0].held_at.clear();
        l.upstream_head = shas[3].clone();
    });
    refused(
        &validate(&up, &old, &new, &held),
        &["codeplug-1", &shas[3], "core/codeplug/codeplug_tag.c"],
    );
}

#[test]
fn recheck_refuses_a_waiver_whose_author_check_fails() {
    let edit = codeplug_edit("/* edited */\n");
    for email in ["someone@example.com", BOT] {
        let (up, shas) = upstream("recheck-author-up", &[&edit]);
        // no hold in OLD (so only the re-check stands between c1 and the list), but a waiver naming c1 that someone
        // other than the maintainer added: a hold held there would refuse the release itself
        let old = list_repo(
            "recheck-author-list",
            &shas[0],
            &epoch("codeplug-1", &shas[0], ""),
        );
        add_waiver(&old, email, &shas[1]);
        let (new, held) = changed(&old, |l| {
            add_gits(l, "codeplug-1", &[&shas[1]]);
            l.upstream_head = shas[1].clone();
        });
        refused(
            &validate(&up, &old, &new, &held),
            &["codeplug-1", &shas[1], "core/codeplug/codeplug_tag.c"],
        );
    }
}

#[test]
fn recheck_accepts_commits_with_no_hits() {
    let one = |d: &Path| write(d, "README.md", "1\n");
    let two = |d: &Path| write(d, "docs/other.md", "2\n");
    let (up, shas) = upstream("recheck-clean-up", &[&one, &two]);
    let old = list_repo(
        "recheck-clean-list",
        &shas[0],
        &(epoch("codeplug-1", &shas[0], "")
            + &epoch("iddb-1", &shas[0], "")
            + &epoch("live-1", &shas[0], "")),
    );
    let (new, held) = changed(&old, |l| {
        for id in ["codeplug-1", "iddb-1", "live-1"] {
            add_gits(l, id, &[&shas[1], &shas[2]]);
        }
        l.upstream_head = shas[2].clone();
    });
    accepted(&validate(&up, &old, &new, &held));
}

#[test]
fn recheck_accepts_a_hit_under_the_maintainers_waiver() {
    let edit = codeplug_edit("/* edited */\n");
    let (up, shas) = upstream("recheck-waived-up", &[&edit]);
    let old = list_repo(
        "recheck-waived-list",
        &shas[1],
        &epoch("codeplug-1", &shas[0], &shas[1]),
    );
    add_waiver(&old, MAINTAINER, &shas[1][..8]);
    let (new, held) = changed(&old, |l| {
        add_gits(l, "codeplug-1", &[&shas[1]]);
        l.epochs[0].held_at.clear();
    });
    accepted(&validate(&up, &old, &new, &held));
}

/// Hits are per area: a codeplug edit holds codeplug, and live admits it.
#[test]
fn recheck_reads_hits_per_area() {
    let edit = codeplug_edit("/* edited */\n");
    let (up, shas) = upstream("recheck-area-up", &[&edit]);
    let old = list_repo(
        "recheck-area-list",
        &shas[0],
        &(epoch("codeplug-1", &shas[0], "") + &epoch("live-1", &shas[0], "")),
    );
    let (new, held) = changed(&old, |l| {
        add_gits(l, "live-1", &[&shas[1]]);
        l.epochs[0].held_at = shas[1].clone();
        l.upstream_head = shas[1].clone();
    });
    accepted(&validate(&up, &old, &new, &held));
}

/// A legitimate run is never refused: the real walk over a fixture with a waiver release, a live-only hit, a later
/// codeplug hit and a flash map change, validated against the list it read.
#[test]
fn recheck_accepts_the_jobs_own_output() {
    let edit = codeplug_edit("/* edited */\n");
    let two = |d: &Path| write(d, "README.md", "2\n");
    let radio = |d: &Path| {
        write(
            d,
            "core/debuglink/debuglink.c",
            &DEBUGLINK_C.replace("return 1", "return 2"),
        )
    };
    let shot = |d: &Path| {
        write(
            d,
            "core/debuglink/debuglink.c",
            &DEBUGLINK_C
                .replace("return 1", "return 2")
                .replace("return 0", "return 3"),
        )
    };
    let map = |d: &Path| {
        write(
            d,
            "boards/dm32/board.c",
            &BOARD.replace("0x719000u", "0x71a000u"),
        )
    };
    let (up, shas) = upstream("recheck-job-up", &[&edit, &two, &radio, &shot, &map]);
    let list = list_repo(
        "recheck-job-list",
        &shas[2],
        &(epoch("codeplug-1", &shas[0], &shas[1])
            + &epoch("iddb-1", &shas[0], "")
            + &epoch("live-1", &shas[0], "")),
    );
    add_waiver(&list, MAINTAINER, &shas[1]);
    let held_lines = job_writes(&up, &list);
    let new = list.with_file_name("new.toml");
    std::fs::copy(&list, &new).unwrap();
    git(
        list.parent().unwrap(),
        BOT,
        &["checkout", "-q", "--", "known-good.toml"],
    );
    let held = list.with_file_name("held.jsonl");
    std::fs::write(&held, &held_lines).unwrap();
    let text = std::fs::read_to_string(&new).unwrap();
    // the walk did what this fixture is for: codeplug and iddb held at the flash map change, live at cmd_radio
    for (area, at) in [("codeplug", 5), ("iddb", 5), ("live", 3)] {
        assert!(
            held_lines.contains(&format!("\"area\":\"{area}\",\"sha\":\"{}\"", shas[at])),
            "{area} at c{at}: {held_lines}"
        );
    }
    assert!(text.contains(&shas[4][..8]), "{text}");
    accepted(&validate(&up, &list, &new, &held));
}

/// The waiver author lookup reads the list branch's history: a shallow clone would credit every waiver to its one
/// commit's author, so the validator refuses to run on one.
#[test]
fn recheck_refuses_a_shallow_list_history() {
    let edit = codeplug_edit("/* edited */\n");
    let (up, shas) = upstream("recheck-shallow-up", &[&edit]);
    let full = list_repo(
        "recheck-shallow-full",
        &shas[1],
        &epoch("codeplug-1", &shas[0], &shas[1]),
    );
    add_waiver(&full, MAINTAINER, &shas[1]);
    let d = dir("recheck-shallow-list");
    std::fs::remove_dir(&d).unwrap();
    git(
        d.parent().unwrap(),
        BOT,
        &[
            "clone",
            "-q",
            "--depth",
            "1",
            &format!("file://{}", full.parent().unwrap().display()),
            d.to_str().unwrap(),
        ],
    );
    let old = d.join("known-good.toml");
    let (new, held) = changed(&old, |l| {
        add_gits(l, "codeplug-1", &[&shas[1]]);
        l.epochs[0].held_at.clear();
    });
    refused(&validate(&up, &old, &new, &held), &["shallow"]);
}

/// `publish` validates against its own checkout of `known-good`, whose history the waiver author lookup reads: the
/// checkout must be whole (the validator refuses a shallow one, so without this every run would fail).
#[test]
fn publish_checks_out_the_whole_list_history() {
    let yml = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/known-good.yml"),
    )
    .unwrap();
    let publish = &yml[yml.find("\n  publish:\n").expect("a publish job")..];
    let list = publish
        .split("- uses: ")
        .find(|s| s.starts_with("actions/checkout@") && s.contains("path: list"))
        .expect("publish checks out the list");
    assert!(list.contains("fetch-depth: 0"), "{list}");
}

/// A hold is released only by a waiver the maintainer added, as the walk reads it: one naming the hold that fails the
/// author check lets `check` neither clear the hold nor move it on, with or without adding a commit after it.
#[test]
fn hold_release_needs_an_author_checked_waiver() {
    let edit = codeplug_edit("/* edited */\n");
    let two = |d: &Path| write(d, "README.md", "2\n");
    let again = codeplug_edit("/* edited again */\n");
    for email in ["someone@example.com", BOT] {
        let (up, shas) = upstream("release-author-up", &[&edit, &two, &again]);
        let old = list_repo(
            "release-author-list",
            &shas[1],
            &epoch("codeplug-1", &shas[0], &shas[1]),
        );
        add_waiver(&old, email, &shas[1]);
        type Change<'a> = Box<dyn Fn(&mut known_good::List) + 'a>;
        let cases: [(&str, Change); 3] = [
            ("cleared", Box::new(|l| l.epochs[0].held_at.clear())),
            (
                "moved on",
                Box::new(|l| l.epochs[0].held_at = shas[3].clone()),
            ),
            (
                "cleared, a later commit added",
                Box::new(|l| {
                    l.epochs[0].held_at.clear();
                    add_gits(l, "codeplug-1", &[&shas[2]]);
                }),
            ),
        ];
        for (what, f) in cases {
            let (new, held) = changed(&old, |l| {
                f(l);
                l.upstream_head = shas[3].clone();
            });
            let o = validate(&up, &old, &new, &held);
            let err = String::from_utf8_lossy(&o.stderr);
            assert_eq!(o.status.code(), Some(3), "{email} {what}: {err}");
            assert!(err.contains(&shas[1]), "{email} {what}: {err}");
        }
    }
}

/// The re-check scans every commit of the epoch's span, not only the ones `check` added: leaving a hit out and adding
/// a clean commit after it is refused.
#[test]
fn recheck_refuses_a_skipped_hit() {
    let one = |d: &Path| write(d, "README.md", "1\n");
    let edit = codeplug_edit("/* edited */\n");
    let three = |d: &Path| write(d, "README.md", "3\n");
    let (up, shas) = upstream("recheck-skip-up", &[&one, &edit, &three]);
    let old = list_repo(
        "recheck-skip-list",
        &shas[0],
        &epoch("codeplug-1", &shas[0], ""),
    );
    for held_at in ["", shas[2].as_str()] {
        let (new, held) = changed(&old, |l| {
            add_gits(l, "codeplug-1", &[&shas[1], &shas[3]]);
            l.epochs[0].held_at = held_at.to_string();
            l.upstream_head = shas[3].clone();
        });
        refused(
            &validate(&up, &old, &new, &held),
            &[
                "codeplug-1",
                &shas[3][..8],
                &shas[2],
                "core/codeplug/codeplug_tag.c",
            ],
        );
    }
}

/// The same after a waiver releases a hold: the next hit Y holds again, and nothing past it may be added.
#[test]
fn recheck_refuses_a_skipped_hit_after_a_waiver_release() {
    let edit = codeplug_edit("/* edited */\n");
    let again = codeplug_edit("/* edited again */\n");
    let three = |d: &Path| write(d, "README.md", "3\n");
    let (up, shas) = upstream("recheck-skip-release-up", &[&edit, &again, &three]);
    let old = list_repo(
        "recheck-skip-release-list",
        &shas[1],
        &epoch("codeplug-1", &shas[0], &shas[1]),
    );
    add_waiver(&old, MAINTAINER, &shas[1]);
    let (new, held) = changed(&old, |l| {
        add_gits(l, "codeplug-1", &[&shas[1], &shas[3]]);
        l.epochs[0].held_at.clear();
        l.upstream_head = shas[3].clone();
    });
    refused(
        &validate(&up, &old, &new, &held),
        &["codeplug-1", &shas[3][..8], &shas[2]],
    );
}

/// An added git must be in its epoch's span, as the walk reads it: an older open hold in another area pulls the
/// baseline back, but codeplug-2 still may not gain a commit from before its `from`.
#[test]
fn recheck_confines_added_gits_to_the_epochs_span() {
    let radio = |d: &Path| {
        write(
            d,
            "core/debuglink/debuglink.c",
            &DEBUGLINK_C.replace("return 1", "return 2"),
        )
    };
    let two = |d: &Path| write(d, "README.md", "2\n");
    let three = |d: &Path| write(d, "README.md", "3\n");
    let four = |d: &Path| write(d, "README.md", "4\n");
    let (up, shas) = upstream("recheck-span-up", &[&radio, &two, &three, &four]);
    let closed = epoch("codeplug-1", &shas[0], "")
        .replace("closed_by = \"\"", &format!("closed_by = \"{}\"", shas[2]));
    let newer = epoch("codeplug-2", &shas[2], "").replace(
        &format!("gits = [\"{}\"]", &shas[2][..8]),
        &format!("gits = [\"{}\", \"{}\"]", &shas[2][..8], &shas[3][..8]),
    );
    // live-1 held at c1 with no waiver: the walk's baseline is c0
    let old = list_repo(
        "recheck-span-list",
        &shas[3],
        &(closed + &newer + &epoch("live-1", &shas[0], &shas[1])),
    );
    let (new, held) = changed(&old, |l| {
        add_gits(l, "codeplug-2", &[&shas[1], &shas[4]]);
        l.upstream_head = shas[4].clone();
    });
    refused(
        &validate(&up, &old, &new, &held),
        &["codeplug-2", &shas[1][..8]],
    );
    // c4 alone is in its span: accepted
    let (new, held) = changed(&old, |l| {
        add_gits(l, "codeplug-2", &[&shas[4]]);
        l.upstream_head = shas[4].clone();
    });
    accepted(&validate(&up, &old, &new, &held));
}

/// The walk compares the first commit after its baseline with the baseline, the re-check with the commit's first
/// parent: they agree only when the baseline is on upstream/main's first-parent line, so the validator refuses
/// otherwise.
#[test]
fn recheck_refuses_a_baseline_off_the_first_parent_line() {
    let (up, shas) = upstream("recheck-fp-up", &[]);
    let u = "u@example.com";
    git(&up, u, &["checkout", "-q", "-b", "side"]);
    write(&up, "side.md", "s\n");
    git(&up, u, &["add", "-A"]);
    git(&up, u, &["commit", "-qm", "s1"]);
    let side = git(&up, u, &["rev-parse", "HEAD"]);
    git(&up, u, &["checkout", "-q", "main"]);
    write(&up, "README.md", "1\n");
    git(&up, u, &["add", "-A"]);
    git(&up, u, &["commit", "-qm", "c1"]);
    git(&up, u, &["merge", "-q", "--no-ff", "side", "-m", "m"]);
    let merge = git(&up, u, &["rev-parse", "HEAD"]);
    git(
        &up,
        u,
        &["update-ref", "refs/remotes/upstream/main", "HEAD"],
    );
    let old = list_repo("recheck-fp-list", &side, &epoch("live-1", &shas[0], ""));
    let (new, held) = changed(&old, |l| l.upstream_head = merge.clone());
    refused(&validate(&up, &old, &new, &held), &["first-parent"]);
}

/// The validator places the epochs as the walk does: a tampered `check` that stops `upstream_head` short of a newer
/// epoch's `from` (a port the maintainer pushed after the last run) must not make that epoch's span reach back over
/// the older epoch's commits.
#[test]
fn validate_places_epochs_as_the_walk_does() {
    let one = |d: &Path| write(d, "README.md", "1\n");
    let two = |d: &Path| write(d, "README.md", "2\n");
    let port = codeplug_edit("/* new format */\n");
    let four = |d: &Path| write(d, "README.md", "4\n");
    let (up, shas) = upstream("place-trunc-up", &[&one, &two, &port, &four]);
    let closed = epoch("codeplug-1", &shas[0], "")
        .replace("closed_by = \"\"", &format!("closed_by = \"{}\"", shas[3]))
        .replace(
            &format!("gits = [\"{}\"]", &shas[0][..8]),
            &format!("gits = [\"{}\", \"{}\"]", &shas[0][..8], &shas[1][..8]),
        );
    let old = list_repo(
        "place-trunc-list",
        &shas[1],
        &(closed + &epoch("codeplug-2", &shas[3], "")),
    );
    // c2 is codeplug-1's era: the head cut short at it puts codeplug-2's from out of reach
    let (new, held) = changed(&old, |l| {
        add_gits(l, "codeplug-2", &[&shas[2]]);
        l.upstream_head = shas[2].clone();
    });
    refused(&validate(&up, &old, &new, &held), &["codeplug-2", &shas[3]]);
    // the honest update, to the real head: c4 into codeplug-2
    let (new, held) = changed(&old, |l| {
        add_gits(l, "codeplug-2", &[&shas[4]]);
        l.upstream_head = shas[4].clone();
    });
    accepted(&validate(&up, &old, &new, &held));
}

/// OLD's `upstream_head` must be on the first-parent line the walk examined (the baseline or after it), even when an
/// older hold pulls the baseline back past it.
#[test]
fn validate_refuses_an_old_head_off_the_first_parent_line() {
    let (up, shas) = upstream("oldhead-fp-up", &[&|d: &Path| write(d, "README.md", "1\n")]);
    let u = "u@example.com";
    git(&up, u, &["checkout", "-q", "-b", "side"]);
    write(&up, "side.md", "s\n");
    git(&up, u, &["add", "-A"]);
    git(&up, u, &["commit", "-qm", "s"]);
    let side = git(&up, u, &["rev-parse", "HEAD"]);
    git(&up, u, &["checkout", "-q", "main"]);
    write(&up, "README.md", "2\n");
    git(&up, u, &["add", "-A"]);
    git(&up, u, &["commit", "-qm", "c2"]);
    git(&up, u, &["merge", "-q", "--no-ff", "side", "-m", "m"]);
    let merge = git(&up, u, &["rev-parse", "HEAD"]);
    git(
        &up,
        u,
        &["update-ref", "refs/remotes/upstream/main", "HEAD"],
    );
    // live-1 held at c1: the baseline is c0, and the old head (on the side branch) is not on the line from it
    let old = list_repo(
        "oldhead-fp-list",
        &side,
        &epoch("live-1", &shas[0], &shas[1]),
    );
    let (new, held) = changed(&old, |l| l.upstream_head = merge.clone());
    refused(&validate(&up, &old, &new, &held), &["first-parent", &side]);
}

/// The head never goes back.
#[test]
fn validate_refuses_a_head_that_goes_back() {
    let one = |d: &Path| write(d, "README.md", "1\n");
    let two = |d: &Path| write(d, "README.md", "2\n");
    let (up, shas) = upstream("head-back-up", &[&one, &two]);
    let old = list_repo("head-back-list", &shas[2], &epoch("live-1", &shas[0], ""));
    let (new, held) = changed(&old, |l| l.upstream_head = shas[1].clone());
    refused(&validate(&up, &old, &new, &held), &["not at or after"]);
}

/// A hold outside its epoch's span stays held and admits nothing in the walk, waiver or not: so too here.
#[test]
fn recheck_keeps_a_hold_outside_its_span() {
    let edit = codeplug_edit("/* edited */\n");
    let two = |d: &Path| write(d, "README.md", "2\n");
    let three = |d: &Path| write(d, "README.md", "3\n");
    let (up, shas) = upstream("hold-span-up", &[&edit, &two, &three]);
    // codeplug-1 starts at c2 but is held at c1, before its from; the maintainer waived c1
    let old = list_repo(
        "hold-span-list",
        &shas[2],
        &epoch("codeplug-1", &shas[2], &shas[1]),
    );
    add_waiver(&old, MAINTAINER, &shas[1]);
    let (new, held) = changed(&old, |l| {
        add_gits(l, "codeplug-1", &[&shas[3]]);
        l.epochs[0].held_at.clear();
        l.upstream_head = shas[3].clone();
    });
    refused(&validate(&up, &old, &new, &held), &["codeplug-1", &shas[1]]);
}

/// NEW's `upstream_head` must be on upstream/main's first-parent line from the baseline: a side-branch commit merged
/// later is an ancestor of upstream/main, but the walk never examines it, and a list stopped there would wedge every
/// later run.
#[test]
fn validate_refuses_a_new_head_off_the_first_parent_line() {
    let (up, shas) = upstream("newhead-fp-up", &[]);
    let u = "u@example.com";
    git(&up, u, &["checkout", "-q", "-b", "side"]);
    write(&up, "side.md", "s\n");
    git(&up, u, &["add", "-A"]);
    git(&up, u, &["commit", "-qm", "s1"]);
    let s1 = git(&up, u, &["rev-parse", "HEAD"]);
    git(&up, u, &["checkout", "-q", "main"]);
    write(&up, "README.md", "1\n");
    git(&up, u, &["add", "-A"]);
    git(&up, u, &["commit", "-qm", "c1"]);
    git(&up, u, &["merge", "-q", "--no-ff", "side", "-m", "m"]);
    git(
        &up,
        u,
        &["update-ref", "refs/remotes/upstream/main", "HEAD"],
    );
    let old = list_repo(
        "newhead-fp-list",
        &shas[0],
        &epoch("codeplug-1", &shas[0], ""),
    );
    let (new, held) = changed(&old, |l| {
        add_gits(l, "codeplug-1", &[&s1]);
        l.upstream_head = s1.clone();
    });
    refused(&validate(&up, &old, &new, &held), &["first-parent", &s1]);
}
