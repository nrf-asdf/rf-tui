# rf-tui

A Rust terminal UI for programming and flashing the Baofeng DM-32UV radio.

Status: stage 1 in progress. Upstream revisions are pinned in `UPSTREAM.lock`.

    cargo run -p rf-tui -- --version

## Release builds

    tools/dist.sh [--targets t1,t2]   # writes dist/rf-tui-<version>-<target>[.exe] and dist/SHA256SUMS
    tools/check-dist.sh               # file(1) checks on whatever artifacts exist, plus --version

Targets: `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-musl`,
`aarch64-unknown-linux-musl` (static), `x86_64-pc-windows-gnu`. macOS targets use
`cargo build`; Linux and Windows use `cargo zigbuild`.

The non-host targets need rustup (with each target added), zig and cargo-zigbuild.
Homebrew `rust` alone can only build the host target. These cross targets are **not yet
verified on this Mac**: the toolchain is not installed here, and only `aarch64-apple-darwin`
has been built and checked. `dist.sh` checks for the tools up front and names anything missing.

Licensed under MIT; see `LICENSE` and `NOTICE`.
