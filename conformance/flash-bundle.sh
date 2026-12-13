#!/usr/bin/env bash
# Regenerate (or --check) the bundle fixtures in crates/dm32-flash/tests/fixtures/, both directions:
#   web-bundle.{zip,json}   web -> Rust: a synthetic bundle made by the firmware tree's own flasher/backup.js makeBundle
#   rust-bundle.{zip,json}  Rust -> web: dm32-flash's write_bundle (examples/make_bundle.rs), read by backup.js
#                           openBundle; the json is what openBundle returned, tests/bundle.rs holds Rust to it
# The tree is staged from the pinned commit.
# Exits 3 when the tree or Node isn't there or isn't pinned (tests/bundle.rs then still opens the committed fixture).
set -euo pipefail
. "$(dirname "$0")/lib.sh"
command -v node >/dev/null || { echo "no node" >&2; exit 3; }
require_pinned_firmware || exit 3
out="$root/crates/dm32-flash/tests/fixtures"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
stage_firmware_js "$work/stage"
node "$here/flash-bundle.mjs" "$work/stage/js" "$work/web-bundle.zip" >"$work/web-bundle.json"
export PATH="$user_home/.rustup/toolchains/1.97-aarch64-apple-darwin/bin:$PATH"
(cd "$root" && cargo run -q -p dm32-flash --example make_bundle -- "$work/rust-bundle.zip")
node "$here/flash-bundle.mjs" --open "$work/stage/js" "$work/rust-bundle.zip" >"$work/rust-bundle.json"
if [ "${1:-}" = "--check" ]; then
	for f in web-bundle.zip web-bundle.json rust-bundle.zip rust-bundle.json; do cmp "$work/$f" "$out/$f"; done
	echo "flash-bundle fixtures up to date (web -> Rust and Rust -> web)"
else
	mkdir -p "$out"
	cp "$work"/web-bundle.{zip,json} "$work"/rust-bundle.{zip,json} "$out/"
	echo "wrote $out/{web,rust}-bundle.{zip,json}"
fi
