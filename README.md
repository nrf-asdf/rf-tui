# rf-tui

A Rust terminal UI for programming and flashing the Baofeng DM-32UV radio.

Status: stage 1 in progress. Upstream revisions are pinned in `UPSTREAM.lock`.

    cargo run -p rf-tui -- --version

## Usage

    rf-tui                              # the terminal UI: pick a port, see the radio's identity
    rf-tui --sim                        # the TUI against a simulated radio (no hardware)
    rf-tui ports [--json]               # list serial ports, likely programming cables first
    rf-tui identify --port PATH [--json]  # identify the firmware and report access

`--sim` only applies to the TUI; combining it with a subcommand is a usage error. In the
TUI, `q` or Ctrl-C quits, `Esc` goes back, `r` refreshes the port list.

Stage 1 is identify-only: the guard in `dm32-proto` refuses to send anything but the
identification requests, so these commands cannot change the radio.

### Exit codes (`identify`)

| code | meaning |
|------|---------|
| 0 | identified |
| 2 | the radio gave no answer |
| 3 | the port could not be opened, or an I/O error occurred |

clap usage errors (bad flags) also exit 2; 2 was kept for "no answer" per the plan.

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
