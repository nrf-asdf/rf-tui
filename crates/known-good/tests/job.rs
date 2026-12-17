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
