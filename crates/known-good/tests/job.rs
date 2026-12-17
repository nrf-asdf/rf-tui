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
