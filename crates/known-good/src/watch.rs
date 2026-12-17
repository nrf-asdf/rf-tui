//! What each area watches in upstream RadioFoundry (spec 4.1, rule a), and the text readers the daily job uses to
//! turn a commit into a [`crate::Commit`]: the DM-32 flash map from `boards/dm32/board.c`, the `debuglink.md` sections
//! a diff touches, and the C functions a diff touches in the handler files watched by function.
//!
//! Upstream paths are as at 7cdaf075. Paths the brief did not name are marked "added:" with the reason.

use crate::{Area, FlashMap};

/// A watched path rule.
enum Rule {
    /// Everything under this directory (ends in `/`).
    Dir(&'static str),
    /// This file.
    File(&'static str),
    /// A file in `dir` whose name starts with the prefix and ends with the suffix (no deeper path).
    Glob(&'static str, &'static str, &'static str),
}

/// Paths an area never watches although a rule matches them.
const CODEPLUG_EXCEPT: &[&str] = &[
    // the ID database's editor module is the iddb area's
    "site/static/js/codeplug/iddb.js",
];

const CODEPLUG: &[Rule] = &[
    Rule::Dir("core/codeplug/"),
    Rule::Dir("site/static/js/codeplug/"),
    Rule::Glob("docs/spec/", "codeplug-", ".md"),
    Rule::File("docs/spec/cps-protocol.md"),
    Rule::File("docs/spec/cps-fast.md"),
    // The CPS shim (cps-protocol.md 2): core/cps/cps_port.c runs the open-firmware CPS engine cps_openfw.c on the host
    // link; cps_fast.c and cps_lz4.c are the fast protocol (cps-fast.md) rf-tui's codeplug reads and writes use.
    Rule::Dir("core/cps/"),
    // added: the open-firmware CPS spec: the serial protocol and memory layout the shim implements
    Rule::File("docs/spec/open-firmware-cps.md"),
    // added: the mode records' layouts (nxdn-, p25-, ysf-, dmr-trunking-codeplug.md), stored in the image rf-tui writes
    Rule::Glob("docs/spec/", "", "-codeplug.md"),
    // added: family detection reads FORK_ONLY_TOKENS / UPSTREAM_ONLY_TOKENS (dm32-proto version.rs) from this file's
    // FEATURES switches: a switch renamed or moved between the families changes whether rf-tui knows the build at all
    Rule::File("config/features.mk"),
];

const IDDB: &[Rule] = &[
    Rule::File("docs/spec/iddb-compact.md"),
    Rule::Dir("core/iddb/"),
    Rule::File("site/static/js/codeplug/iddb.js"),
    // The IDDB command's handler (debuglink.c dispatches DL_CMD_IDDB to it)
    Rule::File("core/debuglink/debuglink_iddb.c"),
    // added: at 7cdaf075 the radio's ID database reader is here, not under core/iddb/ (which does not exist)
    Rule::File("core/codeplug/dmr_iddb.c"),
    Rule::File("core/codeplug/dmr_iddb.h"),
    // added: the command and STORAGE operation numbers (DL_CMD_*, DL_STORAGE_*)
    Rule::File("core/debuglink/debuglink_proto.h"),
    // added: family detection reads FORK_ONLY_TOKENS / UPSTREAM_ONLY_TOKENS (dm32-proto version.rs) from this file's
    // FEATURES switches: a switch renamed or moved between the families changes whether rf-tui knows the build at all
    Rule::File("config/features.mk"),
];

const LIVE: &[Rule] = &[
    // The TX fence (RADIO op 35, `tx_limit_set`; radio-features.md 3.1)
    Rule::File("core/radio/tx_limit.c"),
    Rule::File("core/radio/tx_limit.h"),
    // GET_VIEW: the core (txlim, the fence's read-back), channel and link sections rf-tui reads
    Rule::File("core/debuglink/debuglink_view.c"),
    // GET_VIEW: the dmr and dmr_call sections `test` reads
    Rule::File("core/debuglink/debuglink_view_dmr.c"),
    // GET_VIEW: the aprs and dmr_data sections onair's timers_clear reads before a transmission
    Rule::File("core/debuglink/debuglink_aprs.c"),
    Rule::File("core/debuglink/debuglink_dmr_data.c"),
    // RADIO's operation numbers (DL_OP_*) and the view section numbers (the X table)
    Rule::File("core/debuglink/debuglink.h"),
    // added: the command numbers (DL_CMD_*) of every command live sends
    Rule::File("core/debuglink/debuglink_proto.h"),
    // added: family detection reads FORK_ONLY_TOKENS / UPSTREAM_ONLY_TOKENS (dm32-proto version.rs) from this file's
    // FEATURES switches: a switch renamed or moved between the families changes whether rf-tui knows the build at all
    Rule::File("config/features.mk"),
];

/// `debuglink.md` sections, by name (the number after `### ` changes when a section is inserted before it).
const IDDB_SECTIONS: &[&str] = &["STORAGE", "IDDB"];

/// The commands `crates/rf-tui/src/control.rs`, `live_cmd.rs` and `test_cmd.rs` send, directly or through
/// `dm32_proto` (identify, view, live) and `onair`/`parrot`: VERSION 0x02 (identify, `live status`'s build), KEY 0x06,
/// PTT 0x07 (`test`), GET_VIEW 0x09, RADIO 0x0A (control ops, the TX fence op 35, the test tone op 33).
const LIVE_SECTIONS: &[&str] = &[
    "VERSION", "KEY", "PTT", "GET_VIEW", "RADIO",
    // added: `## 4. Safety`: the PTT time-out and key-hold caps live and test rely on
    "Safety",
];

/// Handler files watched by function (`path:function`), with `(file scope)` for an edit outside every function.
/// `debuglink.c` holds every small command's handler, so a whole-file watch would hold on any command's edit.
pub const FUNCTION_FILES: &[&str] = &[
    "core/debuglink/debuglink.c",
    "core/debuglink/debuglink_view_radio.c",
];

/// The file-scope marker [`functions_at`] gives for a line outside every function.
pub const FILE_SCOPE: &str = "(file scope)";

/// In `debuglink.c`, each area watches every function (the dispatch `serve`, the status and byte helpers, file scope)
/// except the other commands' `cmd_*` handlers: a helper or a new function is watched, which errs towards a hold.
const DEBUGLINK_C: &str = "core/debuglink/debuglink.c";
const IDDB_CMDS: &[&str] = &["cmd_storage"];
const LIVE_CMDS: &[&str] = &[
    "cmd_version",
    "cmd_key",
    "cmd_ptt",
    "cmd_get_view",
    "cmd_radio",
];

/// In `debuglink_view_radio.c`, live watches every function: `debuglink_radio_feature_op` (RADIO's feature
/// operations, DL_OP_P25 and on) and `debuglink_view_radio` (the `features` view onair's scan_state reads).
const VIEW_RADIO_C: &str = "core/debuglink/debuglink_view_radio.c";

fn rules(area: Area) -> &'static [Rule] {
    match area {
        Area::Codeplug => CODEPLUG,
        Area::Iddb => IDDB,
        Area::Live => LIVE,
    }
}

/// Whether `area` watches `path` (rule a's path filter).
pub fn path_watched(area: Area, path: &str) -> bool {
    if area == Area::Codeplug && CODEPLUG_EXCEPT.contains(&path) {
        return false;
    }
    rules(area).iter().any(|r| match *r {
        Rule::Dir(d) => path.starts_with(d),
        Rule::File(f) => path == f,
        Rule::Glob(dir, pre, suf) => path.strip_prefix(dir).is_some_and(|name| {
            !name.contains('/')
                && name.len() >= pre.len() + suf.len()
                && name.starts_with(pre)
                && name.ends_with(suf)
        }),
    })
}

/// Whether `area` watches the `debuglink.md` section headed `heading` (`3.13 STORAGE`, or `4. Safety`).
pub fn section_watched(area: Area, heading: &str) -> bool {
    let names = match area {
        Area::Codeplug => return false,
        Area::Iddb => IDDB_SECTIONS,
        Area::Live => LIVE_SECTIONS,
    };
    names.contains(&section_name(heading))
}

/// A heading without its number: `3.13 STORAGE` is `STORAGE`.
fn section_name(heading: &str) -> &str {
    let h = heading.trim();
    match h.split_once(' ') {
        Some((num, rest)) if num.bytes().all(|b| b.is_ascii_digit() || b == b'.') => rest.trim(),
        _ => h,
    }
}

/// Whether `area` watches the handler function `path:function` (see [`FUNCTION_FILES`]).
pub fn function_watched(area: Area, f: &str) -> bool {
    let Some((path, name)) = f.rsplit_once(':') else {
        return false;
    };
    let own = match area {
        Area::Codeplug => return false,
        Area::Iddb => IDDB_CMDS,
        Area::Live => LIVE_CMDS,
    };
    match path {
        DEBUGLINK_C => !name.starts_with("cmd_") || own.contains(&name),
        VIEW_RADIO_C => area == Area::Live,
        _ => false,
    }
}

/// Whether the area watches the DM-32 flash map values.
pub fn watches_flash_map(area: Area) -> bool {
    matches!(area, Area::Codeplug | Area::Iddb)
}

/// The DM-32's flash map from `boards/dm32/board.c`: the fields of the first `hal_flash_map_t` initialiser
/// (`board_flash_map` from 2241d78d4, `static const ... flash_map` before), or `None` when it or any of the six fields
/// can't be read.
pub fn parse_flash_map(board_c: &str) -> Option<FlashMap> {
    let start = board_c
        .lines()
        .find(|l| l.contains("hal_flash_map_t ") && l.trim_end().ends_with("= {"))
        .map(|l| l.as_ptr() as usize - board_c.as_ptr() as usize)?;
    let body = &board_c[start..];
    let body = &body[..body.find("};")?];
    let field = |name: &str| -> Option<u32> {
        let key = format!(".{name} =");
        let at = body.find(&key)? + key.len();
        let v = body[at..].split([',', '\n']).next()?.trim();
        let v = v.trim_end_matches(['u', 'U']);
        match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        }
    };
    Some(FlashMap {
        settings_addr: field("settings_addr")?,
        settings_size: field("settings_size")?,
        journal_addr: field("journal_addr")?,
        openfw_flash: field("openfw_flash")?,
        openfw_end: field("openfw_end")?,
        native_addr: field("native_addr")?,
    })
}

/// A hunk of a `-U0` diff: the old file's lines `old.0` .. `old.0 + old.1` and the new file's `new.0` .. `new.0 +
/// new.1` (1-based; a length of 0 means the hunk is between that line and the next).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hunk {
    pub old: (usize, usize),
    pub new: (usize, usize),
}

/// The hunks of a unified diff of one file (`@@ -a[,b] +c[,d] @@` lines).
pub fn hunks(diff: &str) -> Vec<Hunk> {
    fn range(s: &str) -> Option<(usize, usize)> {
        let (a, b) = s.split_once(',').unwrap_or((s, "1"));
        Some((a.parse().ok()?, b.parse().ok()?))
    }
    diff.lines()
        .filter_map(|l| {
            let rest = l.strip_prefix("@@ -")?;
            let (old, rest) = rest.split_once(" +")?;
            let new = rest.split(' ').next()?;
            Some(Hunk {
                old: range(old)?,
                new: range(new)?,
            })
        })
        .collect()
}

/// The lines a hunk side covers; for an empty side, the line before the gap (or line 1).
fn covered((start, len): (usize, usize)) -> std::ops::RangeInclusive<usize> {
    if len == 0 {
        start.max(1)..=start.max(1)
    } else {
        start..=start + len - 1
    }
}

/// The `### ` (or `## `) headings the given hunk sides fall under in `text`, without the `#`s, in order, once each.
/// `side` picks the old or the new range of each hunk; `text` must be that side's file.
pub fn headings_at(text: &str, hunks: &[Hunk], old_side: bool) -> Vec<String> {
    let mut current = Vec::new();
    let mut heading = String::new();
    for l in text.lines() {
        if let Some(h) = l.strip_prefix("### ").or_else(|| l.strip_prefix("## ")) {
            heading = h.trim().to_string();
        }
        current.push(heading.clone());
    }
    let mut out: Vec<String> = Vec::new();
    for h in hunks {
        for line in covered(if old_side { h.old } else { h.new }) {
            if let Some(s) = current.get(line - 1)
                && !s.is_empty()
                && !out.contains(s)
            {
                out.push(s.clone());
            }
        }
    }
    out
}

/// The top-level C functions in `text`: (name, first line, last line), 1-based. A function starts at a line in column
/// 0 that has a `(` (its signature), has a `{` before any `;` (else it was a prototype), and ends at the next `}` in
/// column 0.
fn c_functions(text: &str) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    // (name, first line, body seen)
    let mut open: Option<(String, usize, bool)> = None;
    for (i, l) in text.lines().enumerate() {
        let n = i + 1;
        match &mut open {
            None => {
                if l.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                    && let Some(paren) = l.find('(')
                    && let Some(name) = l[..paren]
                        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .next_back()
                    && !name.is_empty()
                {
                    let body = l.contains('{');
                    if body || !l.trim_end().ends_with(';') {
                        open = Some((name.to_string(), n, body));
                    }
                }
            }
            Some((_, _, body @ false)) => {
                if l.contains('{') {
                    *body = true;
                } else if l.trim_end().ends_with(';') {
                    open = None; // a prototype over several lines
                }
            }
            Some((name, start, true)) => {
                if l.starts_with('}') {
                    out.push((std::mem::take(name), *start, n));
                    open = None;
                }
            }
        }
    }
    out
}

/// The functions of `text` the given hunk sides touch, as `path:function`, with [`FILE_SCOPE`] for a line outside
/// every function, in order, once each.
pub fn functions_at(path: &str, text: &str, hunks: &[Hunk], old_side: bool) -> Vec<String> {
    let funcs = c_functions(text);
    let mut out: Vec<String> = Vec::new();
    for h in hunks {
        for line in covered(if old_side { h.old } else { h.new }) {
            let name = funcs
                .iter()
                .find(|(_, a, b)| (*a..=*b).contains(&line))
                .map_or(FILE_SCOPE, |(n, _, _)| n.as_str());
            let f = format!("{path}:{name}");
            if !out.contains(&f) {
                out.push(f);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert!(path_watched(Area::Codeplug, "core/codeplug/codeplug_tag.c"));
        assert!(path_watched(
            Area::Codeplug,
            "site/static/js/codeplug/model.js"
        ));
        assert!(!path_watched(
            Area::Codeplug,
            "site/static/js/codeplug/iddb.js"
        ));
        assert!(path_watched(Area::Iddb, "site/static/js/codeplug/iddb.js"));
        assert!(path_watched(
            Area::Codeplug,
            "docs/spec/codeplug-settings.md"
        ));
        assert!(path_watched(Area::Codeplug, "docs/spec/nxdn-codeplug.md"));
        assert!(!path_watched(
            Area::Codeplug,
            "docs/spec/dm32-stock-codeplug.md.orig"
        ));
        assert!(!path_watched(Area::Codeplug, "docs/spec/sub/codeplug-x.md"));
        assert!(!path_watched(Area::Codeplug, "docs/spec/codeplug.md"));
        assert!(path_watched(Area::Codeplug, "core/cps/cps_port.c"));
        assert!(!path_watched(Area::Codeplug, "boards/dm32/board.c"));
        assert!(path_watched(Area::Live, "core/radio/tx_limit.c"));
        assert!(!path_watched(Area::Live, "core/radio/radio_sm.c"));
    }

    /// Family detection reads `config/features.mk`'s switches (`FORK_ONLY_TOKENS`, `UPSTREAM_ONLY_TOKENS`): every
    /// area depends on telling upstream from the fork.
    #[test]
    fn features_mk_watched_by_every_area() {
        for area in [Area::Codeplug, Area::Iddb, Area::Live] {
            assert!(path_watched(area, "config/features.mk"), "{}", area.name());
            assert!(!path_watched(area, "config/other.mk"), "{}", area.name());
        }
    }

    #[test]
    fn live_handlers() {
        // views onair/parrot read before transmitting
        assert!(path_watched(Area::Live, "core/debuglink/debuglink_aprs.c"));
        assert!(path_watched(
            Area::Live,
            "core/debuglink/debuglink_dmr_data.c"
        ));
        assert!(function_watched(
            Area::Live,
            "core/debuglink/debuglink_view_radio.c:debuglink_view_radio"
        ));
        // debuglink.c: everything but another command's handler
        let dl = |f: &str| format!("core/debuglink/debuglink.c:{f}");
        for f in [
            "cmd_radio",
            "cmd_get_view",
            "serve",
            "inject_status",
            "status_only",
            "get_u32",
            "(file scope)",
        ] {
            assert!(function_watched(Area::Live, &dl(f)), "live {f}");
        }
        for f in ["cmd_storage", "cmd_screenshot", "cmd_read_mem"] {
            assert!(!function_watched(Area::Live, &dl(f)), "live {f}");
        }
        for f in ["cmd_storage", "serve", "status_only", "(file scope)"] {
            assert!(function_watched(Area::Iddb, &dl(f)), "iddb {f}");
        }
        for f in ["cmd_radio", "cmd_key"] {
            assert!(!function_watched(Area::Iddb, &dl(f)), "iddb {f}");
        }
        assert!(!function_watched(Area::Codeplug, &dl("serve")));
    }

    #[test]
    fn sections_by_name() {
        assert!(section_watched(Area::Iddb, "3.13 STORAGE"));
        assert!(section_watched(Area::Iddb, "3.23 IDDB"));
        assert!(section_watched(Area::Iddb, "3.14 STORAGE"));
        assert!(!section_watched(Area::Iddb, "3.8 RADIO"));
        assert!(section_watched(Area::Live, "3.8 RADIO"));
        assert!(section_watched(Area::Live, "4. Safety"));
        assert!(!section_watched(Area::Live, "3.13 STORAGE"));
        assert!(!section_watched(Area::Codeplug, "3.20 CODEPLUG"));
    }

    const BOARD: &str = "#ifndef X\nconst hal_flash_map_t board_flash_map = {\n\t.settings_addr = 0x711000u,\n\t.settings_size = 0x008000u,\t// 8 sectors\n\t.journal_addr = 0x719000u,\n\t.satellite_addr = CONFIG_SATELLITE_TLE ? 0x71B000u : 0u,\n\t.openfw_eeprom = 0x700000u,\n\t.openfw_flash = 0x720000u,\n\t.openfw_end = 0xF00000u,\n\t.calibration_addr = 0,\n\t.native_addr = 0xF00000u,\n\t.native_size = 0x100000u,\n};\n";

    #[test]
    fn flash_map_read() {
        let m = parse_flash_map(BOARD).unwrap();
        assert_eq!(
            m,
            FlashMap {
                settings_addr: 0x711000,
                settings_size: 0x8000,
                journal_addr: 0x719000,
                openfw_flash: 0x720000,
                openfw_end: 0xF00000,
                native_addr: 0xF00000,
            }
        );
        assert!(parse_flash_map(&BOARD.replace("\t.openfw_end = 0xF00000u,\n", "")).is_none());
        assert!(parse_flash_map("nothing").is_none());
        // before 2241d78d4
        let old = BOARD.replace(
            "const hal_flash_map_t board_flash_map",
            "static const hal_flash_map_t flash_map",
        );
        assert_eq!(parse_flash_map(&old), Some(m));
        // a declaration or a pointer to it is not the initialiser
        let decl = format!(
            "extern const hal_flash_map_t board_flash_map;\n.map = &board_flash_map,\n{BOARD}"
        );
        assert_eq!(parse_flash_map(&decl), Some(m));
    }

    #[test]
    fn hunks_headings_functions() {
        let d = "diff --git a/x b/x\n@@ -464,6 +464,7 @@ At most\n x\n@@ -10 +11,0 @@\n";
        assert_eq!(
            hunks(d),
            [
                Hunk {
                    old: (464, 6),
                    new: (464, 7)
                },
                Hunk {
                    old: (10, 1),
                    new: (11, 0)
                }
            ]
        );
        let md =
            "# T\n## 3. Commands\n| table |\n### 3.1 VERSION\na\n#### Sub\nb\n### 3.2 KEY\nc\n";
        let h = [
            Hunk {
                old: (3, 1),
                new: (3, 1),
            },
            Hunk {
                old: (7, 1),
                new: (7, 1),
            },
        ];
        assert_eq!(headings_at(md, &h, false), ["3. Commands", "3.1 VERSION"]);
        let c = "#include <x.h>\nstatic int a;\nstatic size_t cmd_key(const uint8_t *req)\n{\n\treturn 0;\n}\n\nvoid f(void);\nstatic size_t cmd_ptt(int x,\n\tint y)\n{\n}\n";
        let h = [
            Hunk {
                old: (0, 0),
                new: (5, 1),
            },
            Hunk {
                old: (0, 0),
                new: (2, 1),
            },
            Hunk {
                old: (0, 0),
                new: (10, 0),
            },
        ];
        assert_eq!(
            functions_at("d.c", c, &h, false),
            ["d.c:cmd_key", "d.c:(file scope)", "d.c:cmd_ptt"]
        );
    }
}
