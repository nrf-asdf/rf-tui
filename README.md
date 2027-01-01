# rf-tui

**rf-tui is an independent, unofficial tool for radios running RadioFoundry firmware. It is not part of, and not endorsed by, the RadioFoundry project.** It supports the Baofeng DM-32UV running RadioFoundry firmware and the DM32-nxdn-p25 fork.

A Rust terminal UI for programming and flashing the Baofeng DM-32UV radio.

rf-tui is open source under the MIT licence, the same licence as RadioFoundry itself. See `LICENSE`, and `NOTICE` for
the upstream projects it builds on and their copyright holders.

## Install

Download the file for your computer from the
[latest release](https://github.com/nrf-asdf/rf-tui/releases/latest):

| Computer | File |
|---|---|
| Mac with Apple silicon (M1 and later) | `rf-tui-<version>-aarch64-apple-darwin.tar.gz` |
| Mac with an Intel processor | `rf-tui-<version>-x86_64-apple-darwin.tar.gz` |
| Linux, x86_64 | `rf-tui-<version>-x86_64-unknown-linux-musl.tar.gz` |
| Linux, ARM64 (Raspberry Pi 4 and 5 on a 64-bit OS, among others) | `rf-tui-<version>-aarch64-unknown-linux-musl.tar.gz` |
| Windows 10 or 11, x86_64 | `rf-tui-<version>-x86_64-pc-windows-gnu.zip` |

Each archive holds the program (`rf-tui`, or `rf-tui.exe` on Windows), this README, `LICENSE` and `NOTICE`.
`SHA256SUMS` on the same page lets you check the download: `shasum -a 256 -c SHA256SUMS --ignore-missing` on a Mac,
`sha256sum -c SHA256SUMS --ignore-missing` on Linux.

**Mac and Linux:** unpack the archive and put `rf-tui` somewhere on your `PATH`, for example:

    tar xzf rf-tui-<version>-<target>.tar.gz
    mkdir -p ~/.local/bin
    mv rf-tui-<version>-<target>/rf-tui ~/.local/bin/

The builds are not signed. On a Mac, if Gatekeeper says it can't check the developer, run
`xattr -d com.apple.quarantine ~/.local/bin/rf-tui` once. On Linux, see [Linux serial access](#linux-serial-access)
before plugging in the cable.

**Windows:** unzip it and run `rf-tui.exe` from Windows Terminal or PowerShell (it is a terminal program, so
double-clicking it is not the way in). SmartScreen may warn that the program is unrecognised, because it is not signed.

Check it runs with `rf-tui --version`, then try the terminal UI with no radio at all: `rf-tui --sim`.

**From source** (Rust from rustup; `rust-toolchain.toml` picks the version):

    cargo install --locked --path crates/rf-tui

Bugs and questions about rf-tui go to [this repository's issues](https://github.com/nrf-asdf/rf-tui/issues),
not to RadioFoundry's.

## Earlier names

This tool was renamed, and its earlier commands no longer exist: install and run `rf-tui` (see [Install](#install)). The scripted-write switch was renamed too: `DM32_ALLOW_SCRIPTED_WRITE` is now `RFTUI_ALLOW_SCRIPTED_WRITE`, and the old name is refused (exit 2, nothing sent) even if the new one is set. The refusal applies only to `--yes` on a real port without `--dry-run`; no other command reads the old name. The data dir moved as well: see [The data dir](#the-data-dir).

Upstream revisions are pinned in `UPSTREAM.lock`; `rf-tui --version` names the ones this build was ported against.

## Usage

    rf-tui                              # the terminal UI: back up, install firmware, restore, recover, verify
    rf-tui --sim                        # the TUI against a simulated radio (no hardware)
    rf-tui --sim --upstream             # the same, with a simulated upstream RadioFoundry radio
    rf-tui ports [--json]               # list serial ports, likely programming cables first
    rf-tui identify --port PATH [--json]  # identify the firmware and report access
    rf-tui info --port PATH [--json]      # chip UID, storage layout, flash ID (open firmware)
    rf-tui dump --port PATH --out FILE [--range eeprom|openfw|all|ADDR:LEN]
    rf-tui codeplug read --port PATH --out FILE
    rf-tui codeplug show (--port PATH | --file FILE) [--what channels|zones|contacts|rx-lists|general|systems|keyring|dtmf|aprs] [--json]
    rf-tui codeplug export-csv (--port PATH | --file FILE) --out DIR
    rf-tui codeplug validate (--port PATH | --file FILE) [--json]
    rf-tui codeplug import-csv --file IMG --csv DIR|FILE... --out NEW.bin [--json] [--strict]
    rf-tui codeplug write --port PATH --file NEW.bin [--keep-identity] [--backup PATH] [--dry-run] [--replace-keys] [--family fork|upstream] [--accept-clear-transmit] [--accept-unknown-build] [--yes --expect-plan SHA256]
    rf-tui live status|channel|zone|vfo|mode|power|key|watch|tx-fence ... --port PATH   # see `live` below
    rf-tui test parrot --port PATH --channel N|NAME [--seconds S] [--compare]   # TRANSMITS: see `test` below
    rf-tui test key --port PATH [--seconds S] [--tone | --burst] [--transmit]            # TRANSMITS: see `test` below
    rf-tui iddb build --csv user.csv [--countries LIST] --out DB [--port PATH | --openfw-end ADDR]
    rf-tui iddb show (--port PATH | --file DB [--samples N])
    rf-tui iddb lookup --port PATH ID...
    rf-tui iddb write --port PATH --file DB [--backup PATH] [--dry-run] [--yes --expect-plan SHA256]
    rf-tui flash check IMAGE [--manifest M]                                # offline
    rf-tui flash backup|write|restore|recover|verify --port P ...          # P: a serial port, or sim

### The data dir

`~/.local/share/rf-tui` (`%LOCALAPPDATA%\rf-tui` on Windows), called `<data_dir>` below:

    radios/<UID>/backups/    each radio's backups, the UID as `info` prints it (XXXXXXXX-XXXXXXXX-XXXXXXXX)
    unsorted/backups/        backups whose radio could not be told (no chip UID known when they were taken)
    codeplugs/               the editor's images (-from-radio.bin, -to-radio.bin, saved images): shared
    iddb/                    RadioID's lists (`user-<YYYYMMDD>.csv`) and the databases built from them
                             (`db-<YYYYMMDD>-<hash|all>.bin`); the newest two of each are kept
    firmware/  images/  drafts/  sim/  bench.jsonl  flash-journal.json
    transmit-log.jsonl       one JSON line per `test key` run that reached its plan (typed, --transmit or declined)
    settings.txt             your settings (see Settings below); picker-last-folder.txt beside it

A backup goes in its radio's folder only when the command taking it has already read the radio's chip UID: the
`codeplug write` and `iddb write` backups (the UID their gates read) and flash bundles (the UID the loader hand-off
reports). Nothing extra is read from the radio to file one. A flash backup through the boot ROM knows no UID and goes
in `unsorted/backups/`. The TUI's Backups list shows every radio's folder and `unsorted`; using a backup still checks
the bundle's chip UID against the radio's, so another radio's bundle is refused as before.

On the first start after the rename, a data folder left by an earlier name of this tool (in `~/.local/share`, or
`%LOCALAPPDATA%` on Windows) is moved here once, with a notice on stderr. If there is more than one, the one holding a
flash journal is chosen, else the most recent name's. Its `backups/` are sorted: flash bundles by the chip UID in their
`backup.json` into `radios/<UID>/backups/`, everything else into `unsorted/backups/`; nothing is overwritten. While the
chosen old dir holds a flash journal it is not moved and stays the data dir: finish the pending write or recovery first,
and it moves on a later start. Any other old dir is left alone, and a notice names it. A
`backups/` left in the data dir (a sort that was interrupted) is sorted on every start, except while a flash journal
is recorded.

#### Settings

`<data_dir>/settings.txt` keeps a few choices so you don't have to make them every time. It is plain text, one `name = value`
per line and `#` lines as comments, that you can edit by hand, or change from the TUI's **Settings** tab, which saves each change at once. There is no file until you change
a setting, and the same file is used with `--sim`.

    # local or utc: the times the TUI shows
    times = local
    # off or on: slow cable mode on the boot ROM path (the TUI's forms start with it, and the flash commands use it)
    slow_cable = off
    # the radio search tries this port first and asks no "which radio?" when it finds one there; empty: search
    port = /dev/cu.usbserial-10
    # last (the folder a file was picked from last) or a folder: where the file picker opens
    picker_start = last
    # iddb build without --countries; empty means every country
    countries = New Zealand, Australia

A command-line flag always wins. When a setting changes what a command does, the command says so on stderr, for
example `slow cable mode: on (from settings)`. A line rf-tui can't use is skipped and named once (on stderr, or on the
TUI's status line and the Settings tab), and it is kept in the file as you wrote it. No setting skips a confirmation
or a gate: `--yes`, `--any-cable` and the `--accept-...` flags are never settings. The CLI's `--port` is still
required.

`--sim` only applies to the TUI; combining it with a subcommand is a usage error. `--upstream` picks the simulated
upstream RadioFoundry radio (an upstream dd35ee19 build) instead of the fork's, and is valid only with `--sim`. In the
TUI, `q` or Ctrl-C quits, `Esc` goes back, `r` refreshes the port list. See [The terminal UI](#the-terminal-ui).

Every command but `codeplug write` and `iddb write` is read-only towards the radio: the guard in `dm32-proto` refuses to send anything
but identification and read requests, and every port is opened read-only, so these commands cannot change the radio.
`codeplug import-csv` is offline: it reads a file and writes a new file. `codeplug write` is the one command that
writes the codeplug, and only after its eight gates have passed (see [`codeplug write`](#codeplug-write)); `iddb write`
writes the DMR ID database through the same gates (see [`iddb`](#iddb-the-dmr-id-database)). `live` changes what the
radio is doing (never its stored settings or codeplug) and never transmits: see [`live`](#live). `test` is the one
command that transmits, and only after you type `transmit` at a terminal: see [`test`](#test-on-air-tests).

### The terminal UI

    rf-tui          # a real port
    rf-tui --sim    # a simulated radio: its backups, firmware cache, codeplugs and draft live under <data_dir>/sim
    rf-tui --sim --upstream   # a simulated upstream RadioFoundry radio: the same, under <data_dir>/sim-upstream

Six tabs, switched with Tab / Shift-Tab: **Flasher**, **Codeplug**, **DMR IDs**, **Radio**, **Settings** and **About**. A status bar always shows the port,
the link, the radio's firmware (git, preset), its access (read & write / read-only) and `sim`. Keys: `j`/`k` or the
arrows move, Enter picks or runs, Esc goes back, `r` refreshes, PgUp/PgDn scroll the log. Needs a terminal of at least
80x24.

- **DMR IDs**: writes the DMR ID database to every radio plugged in, one list for all of them (see
  [`iddb`](#iddb-the-dmr-id-database)). Keys: `g` get the latest list, `c` countries, `f` pick a user.csv, `w` write,
  `r` rescan.
- **Radio**: pick the port; the radio is identified read-only. Every Flasher step runs on this port, so pick it first.
- **Settings**: the settings file's five settings (see [Settings](#settings)); Enter changes the one chosen, and it is
  saved at once.
- **Flasher**: the steps Backup, Install, Restore, Recover, Verify, and the Backups list: every radio's backups, each
  row labelled with its radio (the last four hex digits of its chip UID, as `...XXXX`) or `unsorted` (Enter on a
  backup takes it to Restore). Each step's form shows the exact `rf-tui flash …` command it runs; the command runs the same code as the
  CLI, its output streams into the log, and its result is shown above the log.
  **Path fields** (Install's `file` and `manifest`, Recover's `file` and `manifest`, Verify's `file` and `manifest`):
  Enter opens the same file picker the Codeplug tab's `f` uses (keys as there). It starts in `<data_dir>/images/`
  for a firmware image or a recovery file, and in `<data_dir>/firmware/` for a manifest (the data dir, else home,
  when that folder isn't there yet), with rows for `images`, `downloaded releases` and `home` (and `backups (by
  radio)` on Recover's `file`). It lists `.bin` files for an image, `.json` for a manifest, `.bin` and `.zip` for
  Recover's `file` (Ctrl+A shows every file). A field that already holds a path opens with it typed (the picker's
  path mode, whatever the path starts with: Backspace edits it, Enter chooses it). Pasting a path, or dragging a file
  into the terminal, types it there too (quotes and the line end dropped). Enter on a file puts its path in the
  field; Esc leaves the field as it was. Delete or Backspace on a `manifest` field (they are optional) clears it.
  Folders named by a chip UID are drawn as `...XXXX` everywhere in the picker. Restore's `bundle`, and the `backup` fields, still cycle the saved backups.
- **Install** takes its firmware from one of three sources (Enter on `source` switches; the first Enter goes to the
  radio's family's releases (upstream's when the radio's family is not known), then it cycles; the form opens on custom file so nothing is fetched until a release source is picked):
  - **release**: the fork's GitHub releases (`UPSTREAM.lock` `[firmware] repo`), fetched when you pick this source
    or press `r`, never on a timer: pages of 100 until one holds a release this rf-tui knows, at most ten. Each
    release shows its tag, date, git and labels (on the radio, known to this rf-tui, newer or older than this
    rf-tui knows). Offline, the last list is shown with `offline: cached list from <time>`. Enter on a release
    lists its firmwares, the one for the radio's preset first; Enter on one downloads its `.bin` and `.json` into
    `<data_dir>/firmware/<tag>/` and uses it only after its SHA-256 equals both its `SHA256SUMS` line and its
    manifest, and `flash check` accepts it. A release this rf-tui does not know is labelled before Run (codeplug
    editing becomes read-only until rf-tui is updated). On a radio that runs upstream RadioFoundry every
    release row also says `warning: for the DM32-nxdn-p25 fork, the radio runs upstream RadioFoundry`, and a warning
    before Run says the radio's codeplug will be read with the other family's meanings once it runs it (run
    `codeplug migrate-check` first); it warns, it does not block. A release or firmware that can't be used is listed with
    the reason and can't be picked.
  - **upstream release**: upstream RadioFoundry's GitHub releases (`UPSTREAM.lock` `[radiofoundry] repo`), listed and
    downloaded as the fork's are, into `<data_dir>/firmware/RadioFoundry-RadioFoundry/<tag>/`. Only `vYY.M[.N]`
    releases are offered (a `bN` pre-release never is), and only `rfoundry-dm32-*` assets whose manifest says format
    `rfoundry-release/1` and board `dm32`; another board's asset is never offered or downloaded. A release that is not
    there yet shows `no upstream RadioFoundry release yet (custom file works)`. Until one is published, build the
    image yourself with `tools/build-upstream.sh` (below) and use it as a custom file. Installing a firmware of the
    other family than the radio's shows the same family warning, and Run reads the radio's codeplug first and asks
    the migration check's typed `clear N` for any class (a) hit (Plan only lists the hits without asking).
  - **custom file**: type (or paste) the `.bin`'s path and, optionally, its manifest's.
- **Writes still need the typed word.** Run on Install runs `flash check`, then `flash write --backup` (a fresh
  backup, then the plan); the log asks for `write N` and nothing is written until you type it in the input line.
  Esc there is no answer: nothing is written. The TUI never passes `--yes`. Restore and Recover ask their typed words
  (`write N`, `restore NAME` for an unproven bundle, `use NAME` for an existing backup) the same way.
- While an operation or a download runs, `q` and Ctrl-C only say to wait for it, and the port can't be changed.
- **Codeplug**: an editor for the six tables a ham changes day to day: channels, zones, contacts, RX group lists,
  DTMF contacts and APRS, plus the Problems list (`validate`, live after every edit; Enter goes to the record). A
  record's form shows every CSV column as `Header: value`; Enter edits one in the input line, and the value goes
  through the same parser as `import-csv` (a refused value shows its message and changes nothing). While the
  codeplug's settings area cannot be read or was written by newer firmware (`bad` or `newer` in `codeplug show`), a
  channel's Mode cannot be set to a mode stored there (NXDN, P25, P25T, T3, YSF, AM, M17, D-STAR): the edit is
  refused and says why (storing it would replace an unreadable area and any keys it holds; a newer area is never
  rewritten, so the mode would be lost). Keys (the help
  line shows them): `a` add, `d` duplicate, `x`/Del delete (asks, naming what the removal clears), `R` renumber the
  table, `u` undo, Ctrl-R redo, `p` Problems, and:
  - **Members.** Enter on a zone's `Channels` field or an RX list's `Contacts` field opens the member picker: on the
    left the channels (or contacts) not yet in it, as `number name` in number order; on the right its members in
    order with the count against the most it holds (`n/80` for a zone, `n/32` for an RX list). A member that names
    no record shows as `missing #n (kept)` and stays until you remove it. Keys while it is open (every key is the
    picker's: `q`, `o`, `f` and Tab never reach the tab): Tab switch side; `/` filter the left column (case-insensitive;
    Enter keeps the filter, Esc clears it); ↑/↓ (or `k`/`j`) PgUp/PgDn move; Space add the selected one to the end
    (left; refused with a message when full) or remove it (right); `[` / `]` move the selected member up / down
    (right); Enter save (one undo step, then Problems and the draft as after any edit); Esc cancel. `e` on the field
    edits the members as text instead (names or numbers joined by `|`), as before.
  - `o` **open the radio's codeplug** (nothing to type): runs `codeplug read` into
    `<data_dir>/codeplugs/<YYYYMMDDTHHMMSSZ>-from-radio.bin`, then opens it. With a port picked on the Radio tab it
    reads that radio; if that radio can't be read (stock firmware, or not identified) it says why and opens the file
    picker instead; it never looks on other ports then. With no port picked it looks for one: only on DM-32 cable
    ports (the CH340, USB `1a86:7523`; the simulated radio in `--sim`), each opened read-only and identified, the
    Radio tab's own identify and nothing else (the status bar shows `looking for a radio on <port>`). Other serial
    adapters (FTDI, PL2303, CP210x) are never probed. One readable radio: it becomes the picked port, as if picked on
    the Radio tab, and is read. Several: a list asks which (port, firmware family and version; never the chip UID).
    None: the file picker, with a note saying why (each cable port and its reason, or `no DM-32 cable found`, naming
    other serial adapters to pick on the Radio tab).
  - `f` **open a file** from the file picker, also with a radio attached. It starts in `<data_dir>/codeplugs/` (the
    data dir, else home, when that folder isn't there yet) and lists, newest first, the files the editor can open
    (by length, as `codeplug --file` takes them) with their time (local), kind (`from radio`, `to radio`,
    `backup before write`), name and size; folders first, and rows at the top for `backups (by radio)`
    (`<data_dir>/radios/`, each radio's folder shown as `...XXXX`), `unsorted backups` and `home`. Keys: ↑/↓
    PgUp/PgDn Home/End move; Enter opens the file or enters the folder; ← or Backspace (with no filter) the parent;
    typing filters the folder by name; `/`, `~` (or, on Windows, `C:` or `\\`) first types a path instead (Tab completes a
    name, Enter opens it), and a pasted path or a file dragged into the terminal does the same;
    Ctrl+A shows every file; Esc closes it, opening nothing. Every key is the picker's while it is open.
  - For both, unsaved edits ask y/n first, before any port is searched or the picker shown. The codeplug is read
    with one firmware family's meanings (the status line says which: `fork codeplug` or `upstream codeplug`): from
    the radio, the radio's family; a file, the family its contents show, or the radio's when they show neither (a
    plain FM/DMR codeplug). When that leaves it open (a plain file and no radio of a known family, a file with signs
    of both families, a read from a radio whose family this build cannot tell), the tab asks: `f` the fork, `u`
    upstream, `n` or Esc opens nothing.
  - `s` **save** the image (default `<data_dir>/codeplugs/<YYYYMMDDTHHMMSSZ>.bin`; 0600; a file that is there asks
    before it is overwritten). Refused while the tables have errors; errors elsewhere (general settings, systems,
    which this editor cannot fix) ask y/n first.
  - `w` **write** to the radio: refused while the tables have errors, an operation runs, or the radio is read-only
    (with the reason). Otherwise `k` (`--keep-identity`) and `r` (`--replace-keys`) toggle the options (both off),
    Enter runs `codeplug write --file <data_dir>/codeplugs/<…>-to-radio.bin` with every gate: a fresh backup, then
    the plan and `write N` on the Flasher tab's log and input line, as an install's. Esc there is a dry run:
    nothing is written and the edits stay unsaved. Only a write (or a radio that already held it) clears them.
    A codeplug of the other family than the radio's goes with `--family`, so the write runs the migration check
    (see `codeplug write`) and lists its hits in the log; when any is class (a) (a channel that may transmit in the
    clear on this radio), it asks you to type `clear N` (N the number of them) before the plan, and anything else
    stops it with nothing written. The write's options say so beforehand.
  - **The draft.** After each edit (at most once a second) the model, with every key byte taken out, is saved to
    `<data_dir>/drafts/current.bin` and `current.json`; a crash or quit loses nothing. At the next start it asks
    whether to restore it, and says whether its key bytes come back (from the image it was opened from, when that is
    unchanged). A draft restored without them can be edited but not saved or written: open from the radio, then redo
    the edits, and so is one whose edits moved a Basic Privacy channel's number (a renumber, a duplicate, a delete
    then a new channel at that number), whose key could not be put back for certain. The draft records the family
    the codeplug was read as and comes back as that family's whatever the radio runs then, so writing it to a radio
    of the other family runs the migration check (a draft from before R2 records none: restoring it asks f or u, the fork or upstream, never assuming the fork). A draft
    declined at start stays on disk until your next edit replaces it; an undo back to the state saved or written
    removes it. The draft file
    starts with a `DM32-TUI DRAFT, NO KEY BYTES` line: every `codeplug --file` command (and `f`) refuses a copy of it
    wherever it is. Quitting with unsaved edits asks y/n (the question says whether the draft was saved; when it
    could not be, quitting loses the edits; a second Ctrl-C quits). Edits made in the last second before the TUI is
    killed by a signal may not reach the draft. When the codeplug's settings area cannot be read or is from a newer
    build, the draft holds that area erased and a restore puts it back from the image it was opened from; if that
    file is gone or changed, the draft restores with its whole settings area erased, not just without its keys (so
    it cannot be saved or written either).
  - **Key bytes on disk.** The images under `<data_dir>/codeplugs/` (`-from-radio.bin` read by `o`, `-to-radio.bin`
    written by `w`, and your saves) hold the radio's full key bytes. They are mode 0600 and are never removed: they
    accumulate, so delete the ones you no longer need.

### Known-good upstream builds

Upstream RadioFoundry changes daily, so rf-tui writes to an upstream build only when a **known-good list** says that
build still has the formats this release was ported to, one area at a time: `codeplug`, `iddb` (the ID database)
and `live` (live control). A daily job publishes the list as `known-good.toml` on this repo's `known-good` branch;
a build the job has not admitted, or has held for review, is read-only for that area. The fork's access is not
affected (it still comes from `compat.toml`).

- The list is downloaded from GitHub (HTTPS, 3 s limit) and cached as `<data_dir>/known-good.toml`. The
  command-line commands that decide access (`identify`, `codeplug write`, `iddb write`, `live`, `test`) refresh it
  only when the cache is missing or this machine last fetched the list more than 24 hours ago (recorded in
  `<data_dir>/known-good.fetched`; any response counts, the same list, an HTTP error status such as 404, or a list
  refused as malformed or future-dated, while no response, a network failure or a timeout, does not), and never
  fail because of it: offline, they print one `note: known-good list not refreshed (...); using the list of <date>`
  and go on. The terminal UI
  fetches it in the background at start and never waits for it before the first screen.
- A copy is compiled in, so a first run with no network still decides. Whichever of the cache and the compiled-in
  copy has the later `updated` is used (never the file's modification time); a malformed file is ignored whole, and so
  is a list whose `updated` is more than a day in the future.
- **A build that is not on the list** keeps `codeplug` writable, but only after a round trip. rf-tui decodes the
  codeplug it has just read from the radio, encodes it back and compares the two. If they differ anywhere a write may
  change, the radio stays read-only for the codeplug (exit 3, the message names the offset and how many bytes, never
  the bytes). If they match, it prints a warning that it cannot know what newer firmware does with new fields, and
  asks you to type `unknown` (anything else: exit 5, nothing sent). A scripted write (`--yes --expect-plan`) also
  needs `--accept-unknown-build`, else exit 2. A dry run shows the warning and asks nothing. In the terminal UI the
  word is typed on the input line, before `write N`. `iddb` and `live` have no such fallback: a build not on the list
  stays read-only there. `live status`, `live watch` and `live tx-fence status` only read, so they work on such a
  build (they still need the debug link, a DM-32, programming not locked and a family rf-tui can tell); every
  subcommand that sends a control request (`tx-fence off` included), and `test`, needs the `live` area. Nothing here
  changes the fork.
- **Offline mode.** With `RF_TUI_OFFLINE` set to any non-empty value, rf-tui does not use the network at all: no
  known-good refresh (the cached and compiled-in lists decide, with no note), no background refresh in the terminal
  UI, and no release list or download. `rf-tui known-good refresh` then exits 3 and says so.
- `rf-tui known-good refresh` fetches it now and prints `known-good list <updated>, upstream head <8hex>, N builds`.
  The About tab shows the upstream repo, which list is in use (`embedded` or `downloaded`), its date, upstream head and
  how many builds it holds. For an upstream radio, `identify` and the Radio tab add `upstream <git>, known-good (list
  <date>)` (or `known-good for codeplug`, or `not on the known-good list`), and the status bar shows `known-good
  <date>` in place of `read & write`. For a build not on the list, `identify` and the Radio tab show `read-only
  (codeplug writable after a round-trip check)`, and the status bar its short form, `read-only, round-trip`. In the
  terminal UI a failed background refresh is noted in the status line.

### Exit codes (`identify`, `info`, `dump`, `codeplug`)

| code | meaning |
|------|---------|
| 0 | ok (`validate`: no errors; warnings do not count) |
| 2 | `identify` and `info`: the radio gave no answer (also clap usage errors, such as bad flags); `codeplug`: no `--family` where the firmware family cannot be told (a file with signs of both families, a radio of a family this build cannot tell; `migrate-check` also a file with signs of neither) |
| 3 | the port could not be opened, or an I/O, debug-link or dump error occurred; `validate` and `import-csv`: the codeplug has error-level problems; a refusal to overwrite |
| 4 | `migrate-check`: a class (a) hit (a channel that may transmit in the clear on the other family); `import-csv`: validation passed but a safety check or the encoder refused the codeplug: an integrity problem (a reference to a record that is not there, two records with one number, a key slot out of range or shared), a redacted model, settings area full, a channel mode that needs an unreadable settings area rewritten, or fields of another type |

`codeplug write` has its own codes (0 and 2-7): see [`codeplug write`](#codeplug-write).

`dump` only ever exits 0 or 3; `codeplug` exits 0, 2 (`--family` needed), 3 or (`import-csv`, `migrate-check`) 4: a radio that does not answer is a
failed read there (3), and `validate --port`, which identifies the radio first, exits 3 on no answer too, as `read`
does. The same table is in
`rf-tui codeplug --help`.

### `info`

Identifies the radio first. Stock firmware is reported and exits 0 (`--json` prints
`{"firmware":"stock","model":"DP570UV"}`). Open firmware prints
the board and git hash, `uid: XXXXXXXX-XXXXXXXX-XXXXXXXX`, `storage: ours|foreign|none`
with the settings, journal and calibration spans (for example `settings 0x711000+0x8000`),
and `flash id: 0x4018`. `--json` gives the same fields as one object with `0x...` hex
strings. A radio that answered only through the CPS shim has no debug link: exit 3.

### `dump`

Reads a range of the 16 MiB SPI flash to a file, 4096 bytes per request, with progress on
stderr. `--range` is `eeprom` (default, `0x700000:0x10000`), `openfw` (`0x700000:0x800000`),
`all` (`0:0x1000000`) or `ADDR:LEN` in area-1 physical addresses (decimal or `0x` hex).

- **Never overwrites.** It refuses at the start if `FILE` or `FILE.partial` exists. Data goes
  to `FILE.partial` (created exclusively, mode 0600 on Unix, so a dump is not world-readable),
  and `wrote FILE (N bytes) sha256 <hex>` is printed once it is committed to `FILE`.
- **Errors name the address.** Any failure (a refusal, no reply, an I/O error on the cable or
  on the file) prints `dump failed at 0xADDR: ...; N bytes kept in FILE.partial`. The
  `.partial` file is kept, `FILE` is not created, exit code 3. Delete the `.partial` before
  retrying.
- **No-replace commit.** After the last byte the data is fsynced and moved to `FILE` without
  replacing anything that appeared there during the dump. In order: `link()` plus removing
  the `.partial` (atomic), then an atomic no-replace rename (`renamex_np` with `RENAME_EXCL`
  on macOS, `renameat2` with `RENAME_NOREPLACE` on Linux, `MoveFileExW` without the replace
  flag on Windows), and finally, where the filesystem supports neither, a check that `FILE`
  does not exist (a dangling symlink counts) immediately followed by a plain `rename`.
  That last step is not atomic: the race window is microseconds instead of the whole dump.
  SMB shares such as the UniFi UNAS return ENOTSUP for both `link()` and `RENAME_EXCL`, so
  dumps written straight to a NAS use the last step.
- If `FILE` exists at commit time, it is left untouched, `.partial` is kept with the full
  dump, and the exit code is 3. If the move fails for any other reason you get
  `dump complete but could not commit atomically; rename FILE.partial to FILE yourself`, exit 3.
- After a successful commit, a leftover `.partial` that could not be removed is reported as a warning.

### `codeplug`

Codeplug access (exit codes: see the table above).

Two firmware families read some codeplug bytes differently: the DM32-nxdn-p25 fork and upstream RadioFoundry.
`show`, `export-csv`, `validate` and `import-csv` take `--family fork|upstream`. Without it, over `--port` the
radio's family is used (identify first; a radio whose family this build cannot tell needs `--family`), and for
`--file` the family the image's contents show. A file that shows neither (a plain FM/DMR codeplug) is read as the
fork's by `show`, `export-csv` and `validate`, with a note on stderr naming `--family upstream`; `import-csv` writes
a file, so it refuses (exit 2, nothing written) until `--family fork|upstream` says which. A file that shows both is refused (exit 2) until
`--family` says which.

A fork channel in a listen band (65-137 MHz) that allows transmit, read as upstream's, is shown receive-only (TX
equal to RX), as upstream's editor shows it; its stored bytes are kept as they are, still allowing transmit on a
fork radio, unless you edit the channel. `migrate-check --to upstream` lists such channels (B14).

On upstream, channel kinds are shown and never edited: T3, P25, P25T, NXDN, DMR AES and, since upstream `7cdaf075`,
YSF (upstream's kind 103; the fork's YSF is kind 6, so neither family reads the other's YSF channels as YSF). Upstream's
editor also imports and exports CHIRP CSV files (since `96c6ba2be` keeping air-band AM channels); rf-tui has no CHIRP
import, so that part of upstream's editor has nothing here to follow. YSF channels of the other family's id are a
sign of that family in a file, and `migrate-check` lists them (`B15` the fork's YSF read by upstream, `U9` upstream's
read by the fork). The flasher's pin, `UPSTREAM.lock [radiofoundry]`, stays at `e89121e9`: it fixes the RAM stub rf-tui
uploads to flash firmware, and upstream rebuilt that stub after it (the GCC 15 move), so it moves only with a stub
change verified on a radio.

- `codeplug read` reads the editor's regions (about 176 KB, roughly 17 s) at physical
  `0x700000` plus offset, one request chain per region, and writes a 0x120000-byte image with
  everything else `0xFF`. It uses the same writer as `dump`: never overwrites, writes
  `FILE.partial` (0600) then commits without replacing. The whole image is read into memory
  first and `FILE.partial` is created only after that succeeded, so a failed read, or Ctrl-C
  during it, leaves no file behind to block the retry (about 17 s): the message is
  `codeplug read failed at 0xADDR: ...; nothing was saved`. The same applies, with
  `FILE.partial` removed again, if writing the image fails. If the image holds no codeplug
  records (an empty codeplug, or the radio runs stock firmware) it is still written, with a warning. If `FILE.partial` cannot be removed, the message says it
  is incomplete and to delete it. Once the whole image has been
  written, `FILE.partial` is complete and correct, and three failures keep it, each saying so
  and exiting 3: the sync fails (`codeplug read complete but could not sync FILE.partial: ...;
  the complete image is in FILE.partial — check the disk, then rename it yourself`), `FILE`
  appeared meanwhile (`codeplug read complete, but FILE now exists and was not overwritten; the
  complete image is in FILE.partial; rename it yourself or delete it`), or the commit fails (`codeplug read complete but could
  not commit atomically; rename FILE.partial to FILE yourself`). If the commit succeeds but
  the leftover `FILE.partial` cannot be removed, a warning names it. It prints the sha256 and runs no identify.
- `codeplug show` lists `--what channels` (default), `zones`, `contacts`, `rx-lists`,
  `general`, `systems`, `keyring`, `dtmf` or `aprs` from the radio (`--port`, read in memory, nothing saved) or a file (`--file`).
  Channel columns: `Number Name Mode Kind RX MHz TX MHz Power Tones/CC TS Contact`. Kind is the channel's
  digital kind's short name (`T3`, `P25`, `P25T`, `NXDN`, `AES`, `YSF`, ...; `kind N` for a kind the codeplug's family does
  not know; empty for a plain FM/DMR channel); on the fork Mode names the kind too, on upstream it is the base
  record's `FM` or `DMR`. Power is the channel's power level. The first line states
  the settings area: `valid`, `empty`, `bad (not a valid RFKV area; not decoded)` or `newer (not decoded)`.
  `--json` prints the whole decoded model (the settings-area line then goes to stderr).
  `systems` shows number, type, name, own ID, entry count and whether a secret is present (yes/no;
  taken from the stored model, bytes never read out; `--json` carries it as `has_secret`).
  `keyring` shows slot, algorithm and ID only. No key, system secret or Basic Privacy key is ever
  printed: `show` and `export-csv` work from a redacted model.
- `codeplug export-csv --out DIR` writes `contacts.csv`, `rx-group-lists.csv`, `dtmf-contacts.csv`,
  `aprs.csv`, `channels.csv` and `zones.csv` (the web app's format), each through the safe writer
  (`.partial`, 0600, no-replace commit). It creates `DIR`, and refuses before writing anything
  if any of the six files (or its `.partial`) already exists.
- `codeplug validate (--file IMG | --port PATH)` runs the web app's validation on the codeplug as
  stored and prints one line per problem (`level: Table #item field: code: message`) and
  `N errors, M warnings`; `--json` prints `{errors, warnings, problems[]}`. Exit 0 without errors,
  3 with. Only codes, locations and messages are printed, never key bytes. As in the web app's
  editor, `--file` validates with no radio connected, while `--port` is a connected radio: its
  VERSION features (read-only identify, before the read) say which channel modes it runs, and a
  channel of a mode it lacks warns `mode_not_in_radio`. A radio that answers only through the CPS
  shim reports no features, so every channel of a mode warns. A radio on the stock firmware exits 3
  at identify (`the radio runs the stock firmware: the codeplug cannot be read here`), as does a radio
  that gives no answer; nothing is read.
- `codeplug migrate-check --file IMG --to fork|upstream [--family fork|upstream]` lists what reads differently
  when a codeplug made for one family goes to a radio of the other, by safety class: (a) transmits in the clear
  where the other family encrypts, (b) changes RF behaviour (power, squelch, mode, ID, transmit allowed,
  frequency), (c) cosmetic or parsing. Each hit names its row (`A1` ... `C3` fork to upstream, `U1` ... `U9`
  upstream to fork) and its record (`channel 12 "Name"`; power and squelch are one line each listing the channels).
  An image with signs of both families is always checked, even read as the family of `--to`. Exit 0 with no class
  (a) hit, 4 with one, 3 when the file cannot be read; without `--family`, a file that shows neither family or
  both exits 2. Only record numbers, names and key IDs are printed.
- `codeplug import-csv --file IMG --csv DIR|FILE... --out NEW.bin` imports CSV files as the web
  app's Import does, then writes a new image. `--csv` takes a directory (its `*.csv`) or
  individual files, matched to tables by their columns; files that match none are listed and
  ignored. It prints, per file, the added / updated / removed counts and every problem with row,
  column, code and message (unknown columns too). It then validates the very model it built
  (never a redacted copy) and:
  - if no file matches a table (`not_a_table`) it writes nothing and exits 3;
  - with any error-level problem it prints them, writes **nothing** (not even `.partial`) and exits 3;
  - if the integrity pass finds a state only a direct write to the model's fields can make (a reference
    to a record that is not there, two records with one number, a key slot of 0x400 or more or shared by two
    keys), or the encoder refuses (settings area full, fields of another type, or a channel mode that would have to
    be stored in a settings area that cannot be read, replacing it and any keys it holds), it writes nothing and
    exits 4;
  - into a settings area newer firmware wrote, it writes the image with that area unchanged and warns that
    systems and channel modes are not saved, as the web app does (exit 0);
    a redacted model is never encoded either (it would lack its secrets), and exits 4 too;
  - otherwise it prints warnings (they never block) and writes the **complete** image, keys
    included, with the safe writer (never overwrites, `NEW.bin.partial`, 0600, fsync). Treat
    `NEW.bin` as secret as the radio's own codeplug. `--json` prints one object (files, problems,
    warnings, status, sha256) with no key bytes.

  Import problems (a cell that is not a value, a name that matches no record) do not block, as in the
  web app: the row is skipped or the cell left alone, the image is written and the exit code is 0. A
  one-line summary always goes to stderr (`N import problems (K rows skipped), M unknown columns -- see
  above`). When a channel of a mode the editor does not know became plain (the CSV has no word for
  its mode, so its mode tag is dropped), one more stderr line lists those channels by number only:
  `note: 1 channel of a mode the editor does not know became plain (the mode tag is dropped): 30`.
  With `--strict` any import problem, or any column the editor does not use, refuses instead: exit 3, nothing written.
  The base `--file` must be a full codeplug image, as `codeplug read` writes: anything else (a 64 KiB
  EEPROM dump, a 16 MiB flash dump, a file shorter than 0xAEE60 bytes) is refused with exit 3 and
  `import-csv needs a full codeplug image (from `codeplug read`); FILE is a <kind>; nothing was written`.
  A 16 MiB dump's codeplug window may well hold everything the model needs, but the write path takes the image
  `codeplug read` makes, which keeps the rule simple. A directory given to `--csv` skips dotfiles (macOS
  `._name.csv` forks); a CSV that is not UTF-8 (an Excel export, UTF-16) is refused by name -- `FILE is not UTF-8 text
  (an Excel export? save it as CSV UTF-8)` -- exit 3, nothing written. A leftover `OUT.partial` from `import-csv` or `export-csv`
  is always incomplete (they never keep a complete one) and the message says to delete it. `read` and
  `dump` can keep a complete `.partial`, so their message says to rename it if the earlier run said it
  kept the complete image there, and otherwise to delete it.

  Examples:

        rf-tui codeplug read --port /dev/cu.usbserial-X --out cp.bin
        rf-tui codeplug export-csv --file cp.bin --out csv/
        $EDITOR csv/channels.csv
        rf-tui codeplug validate --file cp.bin
        rf-tui codeplug import-csv --file cp.bin --csv csv/ --out cp-new.bin

  CSV cannot carry systems or keyring keys: the web app's CSV has no columns for them. An import
  leaves them as they are in the base image; to change them use the editor. Neither can it carry a
  channel of a mode the editor does not know: importing the export of the web app's own golden
  `corpus.bin` (which has one such channel and one channel naming an APRS record that is not stored)
  exits 0 with 0 added and 0 removed, reports the dangling APRS reference as one `unknown_ref`
  problem, and brings the unknown-mode channel back as a plain channel (its mode tag is dropped).

`--file` is classified by length, as the web app's editor does: 0xAEE60 bytes (the USB network
`codeplug.bin`) or more is a codeplug image, padded with `0xFF` to 0x120000 if shorter; exactly
16 MiB is a flash dump (the window `0x700000`+0x120000; the web app keeps it up to the end of
its DMR ID database, this is cut at 0x120000, which holds every table shown here); exactly
64 KiB is an EEPROM dump, padded with `0xFF` and reported with a warning that banks 1-7,
contacts and RX lists are missing; any other length is an error. Every file, and every image read
with `--port`, is also checked for open-firmware codeplug records; if there are none (an empty
codeplug, or stock firmware) a warning says so, and the command carries on. The exception is
`validate --port`, which identifies the radio before reading: on stock firmware it exits 3 there
and reads nothing.

### `codeplug write`

    rf-tui codeplug write --port PATH --file NEW.bin [--keep-identity] [--backup PATH] [--dry-run] [--replace-keys] [--yes --expect-plan SHA256]
    rf-tui live status|channel|zone|vfo|mode|power|key|watch|tx-fence ... --port PATH   # see `live` below

Writes a full codeplug image (from `codeplug read`, or from `import-csv` on one) to the radio, sending only the
bytes that differ from what the radio holds. Before anything is sent, in this order (the file is read and checked,
and, when `--backup PATH` is given, that path checked free, before the port is opened; the default backup path is checked at gate 7, before anything is sent):

1. **identify**: open firmware over the debug link, at a version this build knows (see below), programming not
   locked, a DM-32 board (`DM-32`, `DM-32UV`, `dm32`);
2. **validate and encode** the file, with the radio's features, as the web app does before a write (error-level
   problems refuse; warnings do not); the file is read with the radio's firmware family's meanings, and that
   family's validation (and, at step 5, settings-area merge) applies, whatever family it was made for;
   - **the migration check**, for a file made for the other family than the radio's: the family its contents show
     decides, whatever `--family` says (a `--family` that contradicts them is noted on stderr and does not skip the
     check). A file that shows neither family (a plain FM/DMR codeplug) has no known provenance and is checked as if
     made for the other family, listing its class (a) hits only (`migrate-check` lists the rest); one that shows both
     needs `--family` (exit 2, before the port is opened) and is checked whatever it is read as. Its report is
     printed as `migrate-check` prints it. A class (a) hit (a channel that may transmit in the clear on this radio)
     refuses the write, exit 3, nothing sent, unless `--accept-clear-transmit` is given; class (b) and (c) hits are
     listed and do not stop it. A file made for the radio's own family runs no check, and its plan and hash are
     exactly as before. A plain FM/DMR codeplug has no class (a) hit, so it writes as it always did;
3. **storage**: the radio's settings region is RadioFoundry's and it has a flash map (a region still holding the
   original firmware's data is refused: prepare it with the web app's Codeplug Editor), and it keeps its codeplug at
   `0x700000`;
4. **a fresh read**: the chip UID, the editor regions, the chip UID again (a change means another radio: it reads
   again, and refuses on a second change);
5. **the settings area** (0xE000) merged as the web app merges it for a file sent as it is; a conflict refuses, and
   so does an area the radio would acknowledge and silently not write. A write that would delete or replace a
   traffic key the radio holds is refused unless `--replace-keys` is given (adding a key needs no flag), and so is
   one that replaces an unreadable (Bad) settings area, whose keys cannot be named;
6. **the plan**: the sectors and runs that differ. The radio's live VFO (0x7590-0x7600) as read is kept, never the
   file's, and goes with any write of sector 0x7000. If nothing differs: `the radio already holds this codeplug`,
   exit 0, nothing sent;
7. **the backup**: the fresh read, saved through the same safe writer as `read` (never overwrites, 0600), to
   `--backup PATH` or `<data_dir>/radios/<UID>/backups/codeplug-before-write-<UTC time>.bin` (`-2`, `-3`, ... before
   `.bin` when a backup of the same second is there). If it cannot be saved, nothing is sent;
8. **the typed confirmation**: the radio (board and the last four hex digits of its chip UID), the file, whether
   `--keep-identity` is on, the plan (sectors, bytes, each run's address and length and what it touches, such as
   `channel 1 (RX frequency, TX frequency)`, `zone 2`, `settings area`), the plan hash, the estimated time (about
   0.85 s for a one-sector edit, about 1.8 KB/s for a large write), the traffic keys the write adds, deletes or
   replaces (algorithm and ID, never key bytes), a warning if the radio's settings area is unreadable and will be
   replaced, and `Don't touch the radio until the write finishes (a VFO change in that window is reverted). Keep it
   connected and on.` You type `write N` (N the number of sectors) to go on. With `--dry-run`, with no answer, or
   when stdin is not a terminal, it stops there: a dry run, exit 0, nothing sent. An interactive confirmation needs
   stdout on the terminal too (that is where the plan is printed); otherwise exit 2. After the answer the chip UID
   is read once more (a radio swapped while the prompt waited refuses) and every planned sector is read again whole:
   if anything in it changed (an edit on the keypad, a VFO tune), `the radio changed while the prompt waited;
   nothing was sent; run the write again`, exit 3. What the re-read cannot catch: every planned sector is read
   again before the first is written, so a change to a planned byte between its sector's re-read and that sector's
   write is overwritten with the approved bytes. That window is milliseconds for a one-sector plan, and roughly
   (N-1) x 0.4-0.85 s for the last of N sectors; this is what "don't touch the radio" is for.

An empty plan stops at gate 6, before the backup: `the radio already holds this codeplug`, no backup file, exit 0.

The write then sends each sector (`X 1`, `X 2` frames, `X 3`; one retry per sector as the web app does), reads every
written sector back whole and compares it, and only then ends the session (`C 5`). If the write or the verify
fails, the message says so plainly: the radio will load what it now holds when its session ends; write it again
(each sector is wholly old or wholly new, and a new run plans from a fresh read, so it converges). If the radio
refused the first `X 1` (programming locked, say), it says that nothing was committed.

#### Scripted writes: the plan hash

Every dry run and confirmation prints `plan hash: <sha256>`: SHA-256 over the runs (each address, length and bytes,
in order) and the radio's chip UID, and, for a write across the families with `--accept-clear-transmit`, the class
(a) hits it accepted (each hit's row and record): `--expect-plan` then binds the accepted hits too, and a dry run
needs the same flag to show that hash. A plan with no accepted hit has the hash it always had. The hash covers
exactly what will be sent (and the radio's UID), not what the radio held. A radio change inside a planned run is
overwritten with the approved bytes. `--expect-plan SHA256` refuses (exit 3, nothing sent) unless the freshly built
plan's hash is that one.

`--yes` skips the typed confirmation. It exists for scripted tests against the simulated radio; on a real port it is
refused (exit 2) unless `RFTUI_ALLOW_SCRIPTED_WRITE=1` is set in the environment **and** `--expect-plan` is given. The
workflow for a controller driving a write on the operator's behalf:

1. `rf-tui codeplug write --port PATH --file NEW.bin --dry-run` (this saves a backup too);
2. show the operator the plan and its hash, and get their approval of exactly that plan;
3. `RFTUI_ALLOW_SCRIPTED_WRITE=1 rf-tui codeplug write --port PATH --file NEW.bin --yes --expect-plan HASH`.

If the file changed in between, or the radio changed outside the planned runs in a way that changes the plan (or is
another radio), step 3 builds another plan, its hash differs, and nothing is sent. A change on the radio inside a
planned run gives the same plan and is overwritten with the approved bytes; a change elsewhere in a planned sector
is caught by the re-read after the answer.

| code | meaning |
|------|---------|
| 0 | written and verified; or nothing sent: a dry run, no confirmation, or the radio already holds the codeplug |
| 2 | usage error (bad flags, `--yes` on a real port without `RFTUI_ALLOW_SCRIPTED_WRITE=1` and `--expect-plan`, an interactive confirmation with stdout not a terminal, a file with signs of both firmware families without `--family`, or `--yes` on a build not on the known-good list without `--accept-unknown-build`); nothing sent |
| 3 | refused or failed before anything was sent: a gate (identify, validation errors, class (a) migration hits without `--accept-clear-transmit`, storage, chip UID, settings area and keys, plan), the file, the port, the read, the backup, a plan hash other than `--expect-plan`, or the radio changed while the prompt waited |
| 4 | the codeplug passed validation but a safety check or the encoder refused it (as `import-csv`); nothing sent |
| 5 | the typed answer was not `write N` (or not `unknown`, for an upstream build not on the known-good list); nothing sent |
| 6 | the write or its read-back verify failed after sending: the radio will load what it now holds when its session ends; write it again (the backup holds what it held before) |
| 7 | written and verified, but ending the session (`C 5`) failed: the radio loads the new codeplug when its session ends or it restarts |

The same table is in `rf-tui codeplug write --help`.

### `iddb`: the DMR ID database

    rf-tui iddb build --csv user.csv [--countries LIST] --out DB [--port PATH | --openfw-end ADDR]
    rf-tui iddb show (--port PATH | --file DB [--samples N])
    rf-tui iddb lookup --port PATH ID...
    rf-tui iddb write --port PATH --file DB [--backup PATH] [--dry-run] [--yes --expect-plan SHA256]

The radio shows a name for every DMR ID it hears from a database in its flash (format C, iddb-compact.md in the
firmware tree). `build` makes one offline from RadioID.net's `user.csv` (you download it): each user's text is
`CALLSIGN FIRST_NAME CITY` (empty parts dropped), folded to the radio's alphabet as the web editor's `iddb.js` does,
at most 48 characters, the first row of each ID kept; `--countries` keeps only those countries (RadioID's `COUNTRY`
column, any case, comma-separated). It reports the users, pages and bytes; with `--openfw-end` (or `--port`, which
reads it from the radio) it also checks the fit, and a database that doesn't fit is refused with the number of users
(the lowest IDs) that would. The worldwide list (318,916 users on 2026-12-01) is 1,153 pages, 4.7 MB, of the
DM-32UV's 1,896.

**In the TUI**, the DMR IDs tab opens every radio plugged in and looks at each one read-only: its firmware, what it
holds and its room. `g` downloads RadioID's list to `<data_dir>/iddb/`, `f` picks a user.csv instead, and `c` sets the
countries (prefilled from the Settings tab). `w` checks each radio and asks one confirmation, `write <total>`. Each
radio then keeps its own gates and its own backup, exactly as `iddb write` does. `q` stops every radio between pages.

**The database file** is the database space as the radio's reader addresses it and nothing else: database offset 0
(page 0, the header) on, in whole 4096-byte pages, no header of its own. Offset `o` goes to image `0x50000 + o` below
0x40000 (area 1, physical 0x750000) and `0xD8000 + o - 0x40000` after (area 2, physical 0x7D8000, up to the radio's
`openfw_end`). `build` writes it with mode 0600 and never overwrites: it names people. No command prints a user's
text unless asked (`show --samples N`, `lookup`).

`show --port` asks the radio's own reader (the debug link's IDDB command, ID 0): `format C, N records`, `format N,
...` or `no database`, and the room from CODEPLUG INFO. `lookup` asks for IDs (an ID whose bytes could be misread
by the CPS shim as a write is said so and not sent).

`write` takes a radio running upstream RadioFoundry when its build is on rf-tui's known-good list for `iddb` (the
DM-32's storage claim is the fork's on both); any other upstream build is refused (exit 3, nothing sent).

`write` runs `codeplug write`'s gates where they apply: identify, storage, then the radio's `openfw_end` from
CODEPLUG INFO (op 0, the only fast-protocol request rf-tui sends; a radio that does not answer it, or reports one
past 0xF00000 or off a page boundary, or puts `openfw_flash` elsewhere than 0x720000, where the areas are counted
from, is refused), the fit, the chip UID and a fresh read of area 1 and area 2 up to
the new database's end, the plan (the pages that differ), the backup of that read (a database file: `iddb write
--file BACKUP` puts it back; never overwrites, 0600, default `<data_dir>/radios/<UID>/backups/iddb-before-write-<UTC
time>.bin`), the plan and its hash, the typed `write N` (N page writes), the chip UID and every planned page read
again. A page that can't be framed safely for the CPS shim is named, and the write refused with nothing sent. The
write guard admits whole pages of the two database areas only, never the codeplug, the settings ring, the journal or
the native codeplug at 0xF00000.

The order (iddb-compact.md 4.3): page 0 erased first and read back (a write frame cut short is still acknowledged,
so the erase is checked before anything else is sent; if it did not take, the write stops there: the radio has its
old database or none), then the session ended (`C 5`) so the radio reads its now erased header again: from then on
the radio has no database, and the calls it hears during the write show no names (its reader caches the header and
reads it again only when a writing session ends, so without this `C 5` it would look calls up with the old header
against pages being rewritten); every other changed page, each read back whole and compared; page 0 written last and
read back; the session closed (`C 5`) again; and only then the check, because the radio reads the new header only
after a writing session ends: the radio's lookup must show the file's format and record count and the file's text
for a few of its IDs. Each `C 5` also reloads the codeplug and drops a stored "use anyway" of a foreign codeplug, as
`codeplug write`'s does. Progress goes to stderr: page writes done
and total, elapsed and time left (the read-back still to come included), and a line every 256 KB of every read.
Ctrl-C is seen between pages and between the pages of a read-back, and the message says what the radio then holds. A first worldwide load is about 1,155 page writes, some 45-50 minutes
over the guarded link, plus reading the pages before, again after the confirmation, and back after the write (about
7 minutes each at 115200 baud): **about 70 minutes in all**. **Ctrl-C between pages** stops it; so does any failure: the
radio then has no database (it shows no names, never wrong ones) until `iddb write` runs again, which reads the radio
afresh and converges; but that re-run reads the radio's pages again before it writes anything (about 21 minutes for
a worldwide database), so a stop is expensive. **Run it with the radio on a powered USB port** (a powered hub or the
computer's own port, not a bus-powered hub or a sleeping dock), the radio charged, and the computer awake: the radio
ends its session after 10 s of quiet, so a computer that sleeps mid-write stops it. On macOS the write keeps the Mac
awake itself from the confirmation on (`caffeinate -dimsu -w <its pid>`, ended with the write; if caffeinate can't
be started it says so and recommends running under `caffeinate -dimsu`); elsewhere it reminds you to keep the machine
awake.
Scripted writes take `--yes --expect-plan` and `RFTUI_ALLOW_SCRIPTED_WRITE=1` exactly as `codeplug write`.

| code | meaning |
|------|---------|
| 0 | written, verified and looked up; or nothing sent (a dry run, no confirmation, the radio already holds it) |
| 2 | usage (`--yes` on a real port without `RFTUI_ALLOW_SCRIPTED_WRITE=1` and `--expect-plan`); nothing sent |
| 3 | refused or failed before anything was sent: a gate, the file, the fit, an unframable page, the backup, a plan hash other than `--expect-plan`, the radio changed while the prompt waited |
| 5 | the typed answer was not `write N`; nothing sent |
| 6 | the write failed after sending (a failure or Ctrl-C): see the message for the radio's state; write again |
| 7 | written and verified, but `C 5` failed: restart the radio |
| 8 | written, verified and closed, but the radio's lookup does not show the database as written |

`build`, `show` and `lookup` exit 0, or 3 on any failure.

### `flash`: the firmware flasher

    rf-tui flash check IMAGE [--manifest M]
    rf-tui flash backup  --port sim [--data-flash] [--out FILE]
    rf-tui flash write   --port sim IMAGE [--manifest M] [--backup | --use-backup BUNDLE] [--dry-run] [--accept-clear-transmit] [--yes --expect-plan SHA256]
    rf-tui flash restore --port sim BUNDLE [--backup | --use-backup BUNDLE] [--dry-run] [--accept-clear-transmit] [--yes --expect-plan SHA256 [--accept-unproven]]
    rf-tui flash recover --port sim FILE [--manifest M] [--use-backup BUNDLE] [--dry-run] [--accept-clear-transmit] [--yes --expect-plan SHA256 [--accept-unproven]]
    rf-tui flash verify  --port sim IMAGE [--manifest M]

**Stage 6 built and proved the flasher against the simulator; stage 7a lets it take a real port.** Every `flash`
command except `check` and `bench` takes `--port P`: `sim[:cut=N,latency=MS]` is one fresh simulated radio per process (`sim:upstream` is the upstream RadioFoundry radio,
whose VERSION is synthetic until a capture from a real radio exists; the options combine, `sim:upstream,cut=3`, but
naming both builds, `sim:upstream,dm32-144fc773`, is a usage error, exit 2)
(`cut=N` cuts the power during the N+1th sector write, to try `recover`), and a real port is checked first (the DM-32's
cable, 1a86:7523 unless `--any-cable`; a read-only identify must find the open firmware; stock firmware is refused).
The real-radio ladder (stage 7a): every rung, 1 to 7, passed on a real DM-32UV on 2026-12-03, and the radio ended on release 144fc773, as it started.

- `check` is offline: it prints the image's size and sectors, the git string the radio's VERSION will report (or
  "none: identity can't be checked after a write"), whether the manifest was supplied or built from the image ("no
  manifest"), and every reason the image would be refused (exit 3).
- `backup` saves program flash and calibration as an `rfoundry-backup/1` bundle (mode 0600, never overwritten) under
  `<data_dir>/radios/<UID>/backups/` (through the boot ROM, which knows no UID: `<data_dir>/unsorted/backups/`);
  `--out FILE` also copies it there.
- `write` shows a plan (the differing 4 KB sectors, bytes, an estimate, a plan hash) and stops there as a dry run
  unless you type `write N` at a terminal, or pass `--yes --expect-plan HASH`. The backup is mandatory: `--backup` makes
  one now, `--use-backup BUNDLE` names an existing one (you also type `use NAME`). The bootloader and calibration are
  never written; the radio's codec is kept; the flash is verified sector by sector and the radio's `git=` is compared
  with the image's. When the image is for the other firmware family than the radio runs (its git in the known list,
  else its manifest's feature switches), the plan says so in one `warning: this firmware is for ...` line: the
  radio's codeplug will then be read with the other family's meanings, and the migration check below it reads it
  first. Before the loader is sent, such a write (and a `restore` of a bundle of the other family, and a `recover` of a
  radio whose firmware still answers identify, before the boot ROM's prompts) reads the radio's codeplug into memory
  and runs the migration check on it (both families known): a channel
  that may transmit in the clear on the other family (class (a)) refuses the write (exit 3, nothing sent, no backup)
  unless `--accept-clear-transmit` is given (in the TUI, the typed `clear N`), and a dry run lists the hits without
  refusing, its plan hash binding them. On a radio without the fast protocol that read adds about 13 s, not counted
  in the plan's estimate.
  A dry run that lists class (a) hits records them in `<data_dir>/migration-pending.json`, for the radio (its chip
  UID) and the family the codeplug would be read as, not for the image: if the radio's restart after the dry run
  fails, the loader keeps running and the next run can't read the codeplug, so any write, restore or recover to that
  family then refuses (exit 3) unless the hits are accepted (this radio's record, or one whose radio is not known).
  Such a run lists every record that may be this radio's, and `clear N` counts all their hits. Completing an install
  does not clear records: a write clears only the records it listed and had accepted, and, when it reads and checks
  the radio's codeplug itself, that radio's records (by chip UID). A record file that can't be read refuses such a run, naming the file: delete it
  after checking the radio's codeplug.
- `restore` puts a bundle's application and codec slot back, with the same backup gate. A bundle that can't prove it
  came from this radio (no chip UID: the web flasher's, or the boot ROM path) needs the typed `restore NAME`, or
  `--accept-unproven` with `--yes`. A bundle with no RadioFoundry application is refused: restore to stock comes in a
  later stage.
- `recover` finishes an interrupted write or restore through the boot ROM from the journal
  (`<data_dir>/flash-journal.json`); give it the image (or the bundle) the journal was writing. It says
  "switch the radio off, then on now" when it starts waiting (up to 120 s). With no journal, name a backup with
  `--use-backup BUNDLE` (you type `use NAME`). A recovery dry run restarts the radio, so the real run needs another
  power cycle.
- A write that fails part way with the radio still powered leaves the loader running: the same command again attaches
  to it and writes only what differs.
- The DM-32UV's host link stays silent after the loader's reset (every time, per the web flasher), so a good write
  ends with exit 7 and a request to power-cycle the radio; then `verify --port P IMAGE` checks that the radio runs the
  image's git string with a codec (exit 0). The simulator the CLI drives behaves the same way.
- Once the loader has run, **DMR voice is off until the radio restarts**. A command that got that far restarts the
  radio itself and says so; wait about 10 s before the next one.

Exit codes of `write`, `restore` and `recover`: 0 written and verified, identity matched (or nothing sent: a dry run);
2 usage (a real port, a bad flag); 3 refused before anything was written (including a failure before the first
sector); 5 the typed answer was wrong; 6 the write failed after sectors were sent (the journal stays: run it again, or
`recover`); 7 written and verified (or nothing to write: the radio already held it) but the radio's answer after the
restart is not a success (silent: power-cycle it and run `verify`; identity not matched; no codec). `verify` exits 0,
2, 3 or 7; `check` 0 or 3; `backup` 0, 2 or 3.

### `live`

Live control over the debug link (open firmware, a firmware this build knows, a DM-32), never transmitting:

    rf-tui live status --port PATH [--json]           # zone, channel, frequency, mode, CC / TS, power, RX / TX tones, TX fence, last call, the build (test tone, voice capture, firmware git)
    rf-tui live channel (N | --name NAME) --port PATH  # N: the position in the current zone, 1 = the first
    rf-tui live zone (N | --name NAME) --port PATH     # N: the zone's number, 1 = the first
    rf-tui live vfo MHZ --port PATH                    # the VFO, on a frequency (e.g. 145.500)
    rf-tui live mode fm|dmr [--cc N] [--ts 1|2] --port PATH   # temporary on a channel
    rf-tui live power low|next --port PATH             # temporary on a channel
    rf-tui live tone tx|rx|both (off | HZ | dcs CODE [--inverted]) --port PATH   # FM; temporary on a channel, saved on the VFO
    rf-tui live key up|down|back [--long] --port PATH  # home screen only
    rf-tui live watch [--for SECS] [--json] --port PATH   # print received calls as they end
    rf-tui live tx-fence status|off --port PATH

**The TX fence.** While rf-tui controls the radio, the radio's test TX limit (RADIO op 35, RAM only) blocks every
transmission, its own PTT included: a key press or a request can then never key the transmitter. Before its first
control request a command sets the fence and reads the radio's `core` view back to confirm it; before every later
request it checks the fence again (a restart clears it; the radio's clock going backwards also shows a restart) and
sets it again or stops, and checks it once more after the last request: the command ends by saying the fence is
blocking, or that its state is unknown (it may be off) when it could not confirm it. **The fence stays blocking when
the command ends**, so a crash or a pulled cable never leaves
the radio able to transmit under scripted control. To transmit by hand again, run `rf-tui live tx-fence off` in
your own terminal (type `transmit` when asked) or power-cycle the radio. `status`, `watch` and `tx-fence status`
only read: they leave the fence as it is.

`tx-fence off` needs stdin and stdout to be a terminal, and has no `--yes` and no environment variable. That guards
against accidents (a script, a pipe, a pasted command), not against a determined caller. After the word it sets and
confirms the fence blocking (as every control command does), then lifts it (RADIO op 35 `[0, 0]`, through the same
transmit permission the on-air tests use) and reads the radio's view back: exit 0 only when it shows the fence off,
6 when it does not.

`key` sends only up, down and back, and only while the radio shows its home screen (checked before the fence is set
and again right before the key): no key press can reach a menu. `--name` matches the name the radio shows, case
aside; the view names only the channel (or zone) on view, so a name search moves through the zone (or the zones)
and, if nothing matches, puts the radio back where it was.

`tone` sets the TX, RX or both sub-audio tones (RADIO op 10) and reads them back from the radio's `channel` view
(`ch.rx_tone` / `ch.tx_tone`): `tone tx 88.5` (CTCSS, Hz with at most one decimal), `tone both dcs 023` (DCS, the
code in octal, leading zeros optional), `tone rx dcs 023 --inverted`, `tone both off`. Only the standard tones go
out, the firmware's own lists (`core/radio/tones.c`: 50 CTCSS tones from 67.0 to 254.1 Hz, 104 DCS codes from 023 to
754); anything else exits 2 with nothing sent, with the nearest standard tone suggested. The radio takes a tone only
in FM, and a tone set during talkaround or reverse would not survive it ending (the `core` view's `split`): either
exits 3 with nothing sent. A tone already in force is reported `(already set)` and nothing is sent. **Where the tone
lives depends on what the radio is on.** On a channel it is temporary, like `mode` and `power`: it ends when the
channel changes. On the VFO it is the VFO's own setting, which the radio saves: it stays until changed, a restart
included, so clear it with `tone both off`. Either way the TX fence stays blocking: it sets the tone the next
transmission would use and transmits nothing.

| code | meaning |
|------|---------|
| 0 | done, and the radio's view shows it (read-only commands: read) |
| 2 | usage error (a tone not on the standard lists among them), or `tx-fence off` without a terminal on stdin and stdout |
| 3 | refused before the request was sent: the port, identify, a channel or zone that does not exist, not the home screen (`key`), not in FM or talkaround / reverse on (`tone`); also a `--name` that matched nothing (after the search put the radio back) |
| 5 | `tx-fence off`: the typed answer was not the word |
| 6 | sent, but the radio refused it or its view does not show the effect |
| 8 | the TX fence could not be set or confirmed blocking. Every control command is sent only right after the fence was confirmed blocking, so none went out while it was not; earlier ones in the same command may have (the output says so, and where a search left the radio). Also when the command itself succeeded but the fence could not be confirmed afterwards (its own outcome is printed first) |

The same table is in `rf-tui live --help`.

### `test` (on-air tests)

**These transmit.** Only the licensed operator runs one, when they direct that test, at that time. Every test asks
for the typed word in the operator's own terminal, except `test key --transmit`, which the operator gives on the
command line for bench scripts into a dummy load (below): it drops the terminal and the prompt, not the operator's
responsibility.

    rf-tui test parrot --port PATH --channel N|NAME [--seconds S] [--compare]
    rf-tui test key --port PATH [--seconds S] [--tone | --burst] [--transmit]

`parrot` keys up on a DMR channel of the current zone (by position or name) whose talk target is a parrot (an echo
service such as 9990), for `--seconds` (2-8, default 3), and passes only on the radio's own evidence that it
received and played the echo.

`key` keys up **where the radio is now**, for a bench test into a dummy load: its channel or the VFO, FM or DMR. It
does not move the radio. PTT is held for `--seconds` (1-9, default 3; the radio's own PTT time-out is that plus
300 ms), on the microphone, or with `--tone` on the DMR test tone (DMR only, and only when the build has the test
tone; refused otherwise, exit 3, nothing sent). The fence opens to the one frequency the radio keys on, the TX
frequency in the radio's view (on a repeater channel not the RX frequency: the plan shows both). It passes (exit 0)
when the radio's `core` view showed it transmitting (`state=tx`) during the hold and the fence refused nothing
(`txlim.refused` unchanged); otherwise it fails (exit 9) and says what was and was not seen. The output gives the TX
frequency, mode, power, how long the radio was seen transmitting (timed by the host's own polls, about every
250 ms) and the fence's state at the end. Refused with nothing sent: a mode other than FM or DMR, talkaround or
reverse on, no TX frequency. Between the plan and PTT down the radio must stay where it was (the same channel or the
VFO, the same RX and TX frequency, mode and power): moved before the fence is lifted, the test is refused (exit 3,
nothing transmitted); moved after it (seen in the last read right before PTT down), PTT is not sent, the fence is
blocked again and confirmed, and the test stops with exit 10. `--tone` is checked again on the read the plan is built
from.

**`key --burst`** keys FM with the firmware's steady 1750 Hz tone (RADIO op 23, TONE_BURST) in place of the
microphone: a clean carrier for measuring the transmit frequency on a bench. The plan says `audio: a steady 1750 Hz
tone (RADIO op 23), not the microphone`. The tone is sent only after PTT down and a `core` read showing the radio
transmitting (`state=tx`; op 23 would key the radio by itself otherwise), with the hold as its `max_ms`, and it is
turned off after PTT up and the fence re-blocked. The pass then also needs the radio's `features` view to show
`tone_burst=1` during the hold (otherwise exit 9, saying so). A tone the radio refuses to start stops the test
(PTT up, fence re-blocked, tone off tried; exit 10). A tone that cannot be turned off is reported, not exit 10:
PTT up already ends it in the firmware. Refused with nothing sent (exit 3): `--burst` in DMR, or on a build without
the tone burst (its VERSION has no `tone_burst_max_ms`); `--burst` with `--tone` is a usage error.

**The power level is put back after the test.** The test reads the power level before it lowers it to the lowest (on
the VFO that is the VFO's own setting), and once PTT is up and the fence is blocked again (or was never lifted: a
refusal after the lowering, a declined confirmation) it waits for the radio's view to show it idle (PTT up is not
the end of the over: a DMR tail or an FM end tone keeps it on air; it waits up to 4 s), then steps the level back,
one RADIO op 7 step at a time, each seen in the radio's view (down from a higher level, up from a lower), and says
`power: put back to <name> (level k of n), as found`. On a channel the test's lowest power is temporary anyway: a
channel change or a restart reverts it. Nothing is sent when the radio is already at the level found. When the fence
state is unknown at the end (exit 8), PTT up could not be confirmed, or the test itself panicked, the radio is left
alone and the output says so (check it with `rf-tui live status`). A level that cannot be put back (the radio still
on air after 4 s, a step refused) is reported (`power: NOT put back (...)`, and a warning on stderr) with the
command that sets it, `rf-tui live power next`; it never changes the exit code.

**`key --transmit` removes the operator-at-a-terminal guard.** It puts the confirmation on the command line, so a
bench script can key the radio into a dummy load: no terminal is needed, nothing is asked, and whatever runs the
command transmits. It is meant for bench use into a dummy load only, and **you, the licensed operator, stay
responsible for every transmission it makes**, exactly as if you had typed the word. It gives up only the typed
word: the plan is still printed in full (followed by a line saying it was confirmed by `--transmit`), and the
lowest power, the fence opened to the one TX frequency, `--seconds` 1-9, every check before PTT, the interrupt
handling (Ctrl-C or SIGTERM before the lift: nothing lifted; after it: PTT released, fence re-blocked and
confirmed) and the exit codes are the same. `--transmit` exists on `test key` only: `parrot` and the refused-PTT
probe always ask at a terminal.

**The transmit log.** Every `key` run that reaches the plan (typed, `--transmit`, or declined) appends one JSON line
to `transmit-log.jsonl` in the data dir: `time_utc`, `port`, `tx_hz`, `rx_hz`, `mode`, `power`, `seconds`,
`confirmed_by` (`typed`, `flag` or `declined`), `exit_code`, `audio` (`mic`, `test tone` or `burst 1750 Hz`),
`power_after` (the power level's name read back after it was put back, null when not read) and `tx_seen_ms` (null when transmitting was never seen; `exit_code` is `"panic"` for a run that panicked after the plan, logged before the panic goes on).

When it keyed, the line also says when, in UTC (RFC 3339, truncated to the millisecond, always the same width,
`2027-01-01T10:00:00.120Z`, as `time_utc` is; null for a moment that did not happen,
and all null for a run that panicked during the test, whose evidence is lost; a panic after it, in the power
restore, keeps them). Each is when the radio's answer came back, so the
radio acted up to one serial round-trip earlier: `ptt_down_utc` (the radio answered PTT down), `tx_first_seen_utc`
and `tx_last_seen_utc` (the first and the last read of the radio's own status that showed it transmitting;
`tx_seen_ms` is the time between them), `ptt_up_utc` (the radio answered PTT up; null when the release failed), and
`radio_uptime_ms` with `radio_uptime_at_utc` (the radio's own clock, read about once a second during the hold, at its
last reading, and when that was). `poll_ms` is how often the hold reads the radio's status (250): the first seen time
can be up to that after the radio started sending and the last up to that before it stopped, so the radio was on air
a little longer than the seen window, and an FM or DMR tail after PTT up is not in it. The times come from the
computer's clock, so they are as good as its clock sync. `ptt_sent` says whether PTT down was sent: true even when the
radio's answer never came back (no `ptt_down_utc`, yet it may have keyed: a link lost mid-key), false when it was not
(refused, declined, or stopped before PTT down, exit 10 included), null when that is not known (a run that
panicked before the test had ended; a panic after it, in the power restore, still says true or false). The line also carries the four checks below, each null
when not given: `tag`, `expect_hz`, `expect_mode` and `not_after_utc`. A run
refused before the plan is not logged.

**Checks for a bench script.** Four optional flags, each refusing rather than keying somewhere it should not:
`--tag ID` puts a label (1-64 letters, digits, `.` `_` `-` `:`) in the run's log line, so a script can find its own
line. `--expect-hz 432450000` and `--expect-mode fm|dmr` refuse, with nothing sent, unless the radio's TX frequency
(exactly, in Hz) and mode are those; they are checked on the read the plan is made from, and the test already refuses
to key if the radio has moved from the plan by PTT down, so a retune between the script's own read and the run
cannot key. `--not-after 2027-01-01T10:00:00Z` (RFC 3339 with its offset) is the last moment the fence may be lifted
or PTT go down: refused with nothing sent when already past, refused after the confirmation with the fence not lifted
(exit 3), and stopped right before PTT down with no PTT (exit 10); a key already under way runs its `--seconds`. The
time is this computer's clock, so the limit is as good as its clock sync. The
plan is preceded by a `checks:` line naming the ones given. The log is written only to a regular file (or a new one): anything else in
its place, a FIFO for one, is skipped with a warning, never waited on. A log that cannot be written gives a warning on stderr and never
changes the run or its exit code.

The firmware's TX fence gates every keying `key` can make: PTT (from the debug link as from the radio's own key) is
denied when the fence does not allow the view's TX frequency, in FM and DMR, on a channel and on the VFO (the VFO is
the radio's working channel while it is in use), and every keying of the transmitter checks the fence again on the
frequency it keys.

Every test runs the same frame:

1. Read-only checks: the radio idle on a channel (DMR for `parrot`; for `key`, the channel or VFO it is on), not
   receive-only, the talk target not the
   radio's own ID, and nothing of the radio's own waiting to go out (DMR data, an emergency, APRS, roaming).
2. The power set to the lowest level (stepped down, each step read back).
3. **The plan**: frequency (and, for `key`, the RX frequency), power, mode, CC / TS, talk target, test tone or
   microphone, how long PTT is held and the radio's own PTT time-out (hold + 300 ms), **how long it can be on air**
   (the time-out plus up to ~1.8 s of DMR tail after release; in FM, plus whatever FM tail the radio is set to send), the number of key-ups, and that you are responsible for the transmission. You type
   `transmit` (stdin and stdout must be terminals; no `--yes`, no environment variable; this guards against
   accidents, not against a determined caller). The one exception is `key --transmit` (above), which takes the
   flag as the confirmation and removes that guard.
4. Checked again after your answer (the frequency, mode, colour code, time slot, talk target and the lowest power),
   plus: no APRS beacon or ARS registration due within the test's window + 10 s.
5. The TX fence lifted to the channel's (or the VFO's) TX frequency only (read back), the DMR test tone on (or the
   microphone, said in the plan: `parrot` when the build has none, `key` without `--tone`). Right before PTT down: no scan running, the radio's clock not gone back
   since the last fence check (a restart clears the fence and reverts the test's low power), and, read last, the
   radio idle with the fence as lifted, the power still the lowest, and the same mode, TX frequency and place
   (channel or VFO; for `key`, the same channel and RX frequency) as the plan; otherwise no PTT (exit 10). Then PTT down,
   held, with the `core` and `link` views read throughout.
6. **On every way out the program controls** (done, an error, a transport failure, Ctrl-C, SIGTERM or SIGHUP such
   as a closed terminal or a dropped SSH session, a panic in the test): PTT released first, then the fence
   re-blocked, then the test tone off (or, for `key --burst`, the 1750 Hz tone off), then the fence confirmed blocking in the radio's view. Each step is reported
   (after a panic, on stderr before the panic goes on). Re-blocking does not cut a DMR keying the radio already
   armed: releasing PTT does. A failed DMR test-tone off never exits 0 (10: the radio is left on the test tone).
   **What it cannot cover:** if the process is killed outright (SIGKILL, the computer losing power, on Windows
   closing the console window) or the cable is pulled, nothing more is sent: the radio's own PTT time-out (the hold
   + 300 ms) ends the keying, the fence stays open on the test frequency until the radio is power-cycled or a later
   `live` control command re-blocks it (`live tx-fence status` shows it), and the DMR test tone (RADIO op 33, RAM
   only) stays selected in place of the microphone until a power cycle. Ctrl-C after you type the word but before the fence is lifted stops with nothing lifted
   (exit 3).
7. `parrot`: with the fence blocking again, the radio's call view is read about every 250 ms for 10 s (and 2 s more, so an
   echo ending just too late is named as late). **Pass** needs, on the
   same channel with no restart: the radio seen transmitting (`core` `state=tx`) during the hold and no keying
   refused by the fence over the test (`txlim.refused` unchanged); the played-call count up; a played **private
   call from the talk target to this radio's own ID** (not from it) ending within 10 s of PTT up, heard as one
   continuous call for at least half the PTT time less 1 s (the radio shows a call only after its first second; the
   length is timed by the host's own polls, never from our own transmission). A call from any other station is
   reported, never counted, and that includes the talk target answering another ID: with `hear_all` set the radio
   plays private calls to other IDs too. The evidence is printed either way.

`--compare` (needs voice capture and the test tone in the build; refused otherwise, nothing sent) also captures the
echoed voice frames and prints what was caught. It is informational: this build does not check the test tone's
pattern, and the pass does not depend on it.

| code | meaning |
|------|---------|
| 0 | pass |
| 3 | refused before anything was transmitted (the port, identify, not a terminal (`key --transmit` needs none), the channel, pending traffic or a timer due, the power, `--compare` unsupported; `key`: not FM or DMR, talkaround / reverse on, `--tone` in FM or without the test tone, `--burst` in DMR or without the tone burst, the radio moved after the plan) |
| 5 | the typed answer was not `transmit` |
| 8 | the TX fence could not be confirmed blocking at the end (it may be open): check with `live tx-fence status` or power-cycle |
| 9 | fail: it transmitted, and the radio's evidence does not show a pass |
| 10 | an error after the fence was lifted: PTT released, fence re-blocked and confirmed (each step reported) |

The same table is in `rf-tui test --help`. The fence is left blocking when the test ends, as after `live`.

### Live control and on-air tests: the operator's rules

**The operator rule.** The licensed operator is in charge. Nothing transmits unless they type `transmit` at a terminal
(stdin and stdout both terminals) after reading the plan; there is no `--yes`, no environment variable and no plan
hash. Be honest about what that is: it guards against accidents (a script, a pipe, a pasted command, an agent
running commands), **not against a determined caller**, who can run anything under a pseudo-terminal. The rule is
that only the operator runs a test, when they direct it. **The one exception is `test key --transmit`**, the
operator's choice for bench scripts into a dummy load: it takes the flag as the confirmation, so it removes even the
accident guard. Anything that can run the command with that flag keys the radio. The operator stays responsible for
every transmission it makes; use it only on a bench into a dummy load.

**Pick the port by its USB ID, never by a remembered path.** `rf-tui ports` lists every serial port with its
`VID:PID` and marks the programming cable (the CH340, `1a86:7523`) `[cable]`, first in the list (`--json`:
`"likely_cable": true`). Use the path it shows on this plug-in: a device path such as `/dev/cu.usbserial-…` can
change when the cable is moved to another socket or another hub.

**Run on-air tests from your own terminal.** `test parrot`, `test key` and `live probe-refused-ptt` refuse (exit 3,
nothing sent, the port not even opened) when stdin or stdout is not a terminal. Do not run them through a script, a
pipe or another program; read the plan they print, then type the word yourself. `test key --transmit` is the only
form that runs without a terminal (above).

**Which commands touch the fence.** `live status`, `live watch` and `live tx-fence status` only read: they never set
or clear the fence. The first control command (`channel`, `zone`, `vfo`, `mode`, `power`, `key`) sets it to block
every transmission and confirms it in the radio's view before its first request, and every control request after
that goes out only while the fence is confirmed blocking.

**The fence stays blocking when a command ends**, after `live` and after `test`. The radio will not transmit, its
own PTT included, until you clear it: `rf-tui live tx-fence status --port P` shows it; `rf-tui live tx-fence off
--port P`, typed in your own terminal (you type `transmit`), lifts it; or power-cycle the radio (the fence is in RAM
only, so a restart clears it).

**What a kill, a power loss or a pulled cable leaves behind.** Ctrl-C, SIGTERM and SIGHUP go through the same
release / re-block path as a normal end. What the program cannot catch: SIGKILL, the computer losing power, a pulled
cable, and on Windows closing the console window (`CTRL_CLOSE_EVENT`: Windows ends the process a few seconds later
whatever it is doing, and this program does not handle that event, so it gets no cleanup; stop a test with Ctrl-C
instead):

- During a `live` control command: the fence was set before the first request, so the radio is left blocking. Nothing
  to undo but the fence itself (above).
- During an on-air test, after the fence was lifted (SIGKILL, the computer losing power, the console window closed
  on Windows, the cable pulled): nothing more is sent. If PTT was down, the radio's own PTT time-out (the hold +
  300 ms) ends the keying, and a DMR over can stay on air up to ~1.8 s after that. The fence is left **open on the
  test frequency only** (`tx-fence status` shows `open on 1 frequencies only`) until the radio is power-cycled or a
  later `live` control command blocks it again. The DMR test tone (RADIO op 33) stays selected in place of the
  microphone until the radio is power-cycled (it is RAM only, so a power cycle clears it; nothing else does): power-cycle
  before using the radio by hand. The test exits 8 (fence state unknown) when it is still running to say so.
- The radio losing power or restarting: the fence is cleared (RAM), so the radio can transmit by hand again; a
  running `live` command sees the restart (the fence off, or the radio's clock gone back) and sets the fence again
  before its next request, or stops with exit 8.

**How long a test can be on air (the on-air bound).** Per key-up: PTT is held for `--seconds` (`parrot` 2-8, `key`
1-9, default 3), the radio's own PTT time-out is that plus 300 ms, and after release a DMR over can stay on air up
to ~1.8 s more (the firmware's tail: up to 4 superframes plus 5 bursts, 1.74 s). So the default parrot test is on
air at most about 3.3 + 1.8 = 5.1 s, the longest parrot (8 s) about 10.1 s, and the longest DMR `key` (9 s) about
11.1 s. An FM `key` adds whatever FM tail the radio is set to send after release (a roger beep or end tone, an
MDC-1200 ID, a DCS tail). The plan printed before the question states the bound for that run. Each test keys up
exactly once, at the lowest power.

**Exit codes at a glance** (the full tables are above, and in `--help`):

| code | `live` | `test` (and `live probe-refused-ptt`) |
|------|--------|--------|
| 0 | done, seen in the view | pass |
| 2 | usage, or `tx-fence off` without a terminal | (usage) |
| 3 | refused, nothing sent | refused, nothing transmitted (also: not a terminal) |
| 5 | `tx-fence off`: wrong word | wrong word, nothing transmitted |
| 6 | sent, the view does not show it | |
| 8 | the fence could not be confirmed blocking: check `tx-fence status`, or power-cycle | the same |
| 9 | | fail: transmitted, no valid echo (`key`: not seen transmitting, or the fence refused a keying) |
| 10 | | an error after the fence was lifted: released, re-blocked and confirmed (each step printed) |

The real-radio rungs (read-only probe; control without TX; the refused key-up; the parrot) and these failure modes
are rehearsed end to end against the simulated radio in `crates/rf-tui/tests/live_e2e.rs`.

### Read-only vs read & write

`identify` reports `read & write` only when this build knows the firmware well enough to
write to it (the git hashes in `crates/rf-tui/compat.toml`). Otherwise it reports
`read-only` with one of five reasons:

- **unknown firmware**: open firmware whose git hash this build was not ported against.
- **unknown family**: the radio's VERSION reply does not say whether it runs the DM32-nxdn-p25 fork or upstream
  RadioFoundry. Codeplug writes, database writes and live control are refused; identify, every flash command (the
  flasher is the way out of an unknown build) and codeplug reads are not (`show`, `validate` and `export-csv` then
  need `--family`).
- **stock firmware**: the original Baofeng firmware; install the open firmware first.
- **programming locked**: the radio's own lock is on (Settings > My radio).
- **lock state unknown**: the radio answered only through the CPS shim, which cannot
  report the lock, so the build will not assume it is unlocked.

### Building the upstream image

`UPSTREAM.lock [radiofoundry_firmware]` pins the RadioFoundry commit whose DM-32 firmware this rf-tui is
tested with. `tools/build-upstream.sh` builds that image from a RadioFoundry clone without modifying the clone: it
checks the pin out detached into a temp dir (a shared clone, with the pin's submodules), builds `BOARD=dm32`, packages
it with the pin's own `tools/release.py` as `dev-<git8>`, and then verifies it (`shasum -c`, `flash check` with the
manifest). It prints the image's SHA-256.

    tools/build-upstream.sh [--clone DIR] [--toolchain BIN_DIR] [--out DIR]

`--clone` defaults to `~/Projects/github.com/RadioFoundry/RadioFoundry`; `--toolchain` is the csky-elf cross
toolchain's `bin` directory (default `$RFOUNDRY_CROSS_BIN`, else `csky-elf-gcc` on `PATH`); `--out` defaults to
`$HOME/.local/share/rf-tui/images/upstream-<git8>/` on macOS and Linux (elsewhere pass `--out`; the
default is refused while only a data folder left by an earlier name of this tool exists: run rf-tui once first, it moves the folder) and must be absent
or empty. Nothing reaches it unless the build verified, so a failure leaves it untouched. `RFTUI_BIN` names the rf-tui used for the
check. It needs the network for the submodules. Exit codes: 0 built and verified, 1 build or verification failed (or
`--out` is not empty), 2 usage, 3 the clone, the pinned commit, the toolchain, python, git, make, shasum or rf-tui (`RFTUI_BIN`)
is missing, or the default `--out` is refused as above.

### Linux serial access

On Linux your user needs access to the serial device: add yourself to the `dialout` group
(`uucp` on Arch), then log out and in. A permission error says so.

## Developer notes

`.cargo/config.toml` points `HOME` and `LOCALAPPDATA` of every process cargo runs at `target/test-home`, so tests
never reach your real data dir. This holds only when cargo runs inside the repo tree: cargo finds `.cargo/config.toml`
from the working directory, so `cargo test --manifest-path ...` from elsewhere is NOT isolated.

Never drive a real radio through `cargo run`: it runs with the test home under `target/`, so a backup or flash
journal written there would be lost on `cargo clean`. Use the installed binary.

### End-to-end tests (the real binary in a terminal)

    cargo test -p rf-tui --test e2e_pty

`crates/rf-tui/tests/e2e_pty.rs` starts the built `rf-tui --sim` in a pseudo-terminal
(160×45, `TERM=xterm-256color`, `HOME` a fresh dir under `target/tmp/e2e-pty/<test>`), sends the keys a terminal
sends (arrows, Enter, Esc, Tab, typed text) and reads the screen back through a terminal parser (`vt100`): open
from the simulated radio, edit a channel, the zone member picker, write and read back, a draft surviving a kill.
The harness is `tests/support/pty.rs`. Every wait times out (10 s by default) and a failure prints the last screen.
Unix only: on Windows the file is `#![cfg(unix)]` and compiles to no tests at all; on Unix they need a
pseudo-terminal (`/dev/ptmx`) and fail, rather than skip, without one. The in-process
tests (`tests/tui_editor.rs`) check the state behind the same flows.

## Release builds

    tools/dist.sh [--targets t1,t2]   # writes dist/rf-tui-<version>-<target>[.exe] and dist/SHA256SUMS
    tools/check-dist.sh               # file(1) checks on whatever artifacts exist, plus --version

Targets: `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-musl`,
`aarch64-unknown-linux-musl` (static), `x86_64-pc-windows-gnu`. macOS targets use
`cargo build`; Linux and Windows use `cargo zigbuild`.

The non-host targets need rustup (with each target added), zig and cargo-zigbuild.
Homebrew `rust` alone can only build the host target. All five targets are built and
checked on the maintainer's Mac, with rustup, zig and cargo-zigbuild provisioned with Ansible. `dist.sh` checks for the tools up front and names anything missing.

Licensed under MIT, like RadioFoundry; see `LICENSE` and `NOTICE`.
