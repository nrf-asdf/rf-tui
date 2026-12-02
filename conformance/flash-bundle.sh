#!/usr/bin/env bash
# Regenerate (or --check) crates/dm32-flash/tests/fixtures/web-bundle.zip and web-bundle.json: a synthetic bundle made by
# the firmware tree's own flasher/backup.js (flash-bundle.mjs). The tree is staged from the pinned commit.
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
if [ "${1:-}" = "--check" ]; then
	cmp "$work/web-bundle.zip" "$out/web-bundle.zip" && cmp "$work/web-bundle.json" "$out/web-bundle.json" && echo "flash-bundle fixture up to date"
else
	mkdir -p "$out"
	cp "$work/web-bundle.zip" "$work/web-bundle.json" "$out/"
	echo "wrote $out/web-bundle.{zip,json}"
fi
