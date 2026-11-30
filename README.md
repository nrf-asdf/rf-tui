# rf-tui

A Rust terminal UI for programming and flashing the Baofeng DM-32UV radio.

Status: stage 1 in progress. Upstream revisions are pinned in `UPSTREAM.lock`.

    cargo run -p rf-tui -- --version

## Usage

    rf-tui                              # the terminal UI: pick a port, see the radio's identity
    rf-tui --sim                        # the TUI against a simulated radio (no hardware)
    rf-tui ports [--json]               # list serial ports, likely programming cables first
    rf-tui identify --port PATH [--json]  # identify the firmware and report access
    rf-tui info --port PATH [--json]      # chip UID, storage layout, flash ID (open firmware)
    rf-tui dump --port PATH --out FILE [--range eeprom|openfw|all|ADDR:LEN]

`--sim` only applies to the TUI; combining it with a subcommand is a usage error. In the
TUI, `q` or Ctrl-C quits, `Esc` goes back, `r` refreshes the port list.

All commands are read-only: the guard in `dm32-proto` refuses to send anything but
identification and read requests, so these commands cannot change the radio.

### Exit codes (`identify`)

| code | meaning |
|------|---------|
| 0 | identified |
| 2 | the radio gave no answer |
| 3 | the port could not be opened, or an I/O error occurred |

clap usage errors (bad flags) also exit 2; 2 was kept for "no answer" per the plan.

### `info`

Identifies the radio first. Stock firmware is reported and exits 0. Open firmware prints
the board and git hash, `uid: XXXXXXXX-XXXXXXXX-XXXXXXXX`, `storage: ours|foreign|none`
with the settings, journal and calibration spans (for example `settings 0x711000+0x8000`),
and `flash id: 0x4018`. `--json` gives the same fields as one object with `0x...` hex
strings. Exit codes: 0 ok, 2 no answer, 3 the port could not be opened or the debug link
failed (the error is printed).

### `dump`

Reads a range of the 16 MiB SPI flash to a file, 4096 bytes per request, with progress on
stderr. `--range` is `eeprom` (default, `0x700000:0x10000`), `openfw` (`0x700000:0x800000`),
`all` (`0:0x1000000`) or `ADDR:LEN` in area-1 physical addresses (decimal or `0x` hex).

`dump` never overwrites. It refuses if `FILE` or `FILE.partial` exists. Data is written to
`FILE.partial` (created exclusively); only after the last byte is it fsynced and renamed to
`FILE`, and `wrote FILE (N bytes) sha256 <hex>` is printed. On any failure (the radio
refuses a read, no reply, the cable is unplugged) the error names the address, the
`.partial` file is kept with the bytes read so far, `FILE` is not created, and the exit
code is 3. Delete the `.partial` before retrying. Exit codes: 0 success, 3 failure.

### Read-only vs read & write

`identify` reports `read & write` only when this build knows the firmware well enough to
write to it (the git hashes in `crates/rf-tui/compat.toml`). Otherwise it reports
`read-only` with one of four reasons:

- **unknown firmware**: open firmware whose git hash this build was not ported against.
- **stock firmware**: the original Baofeng firmware; install the open firmware first.
- **programming locked**: the radio's own lock is on (Settings > My radio).
- **lock state unknown**: the radio answered only through the CPS shim, which cannot
  report the lock, so the build will not assume it is unlocked.

### Linux serial access

On Linux your user needs access to the serial device: add yourself to the `dialout` group
(`uucp` on Arch), then log out and in. A permission error says so.

## Release builds

    tools/dist.sh [--targets t1,t2]   # writes dist/rf-tui-<version>-<target>[.exe] and dist/SHA256SUMS
    tools/check-dist.sh               # file(1) checks on whatever artifacts exist, plus --version

Targets: `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-musl`,
`aarch64-unknown-linux-musl` (static), `x86_64-pc-windows-gnu`. macOS targets use
`cargo build`; Linux and Windows use `cargo zigbuild`.

The non-host targets need rustup (with each target added), zig and cargo-zigbuild.
Homebrew `rust` alone can only build the host target. All five targets are built and
checked on the maintainer's Mac, with rustup, zig and cargo-zigbuild provisioned with Ansible. `dist.sh` checks for the tools up front and names anything missing.

Licensed under MIT; see `LICENSE` and `NOTICE`.
