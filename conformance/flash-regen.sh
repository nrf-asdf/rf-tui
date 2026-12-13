#!/usr/bin/env bash
# Regenerate (or --check) crates/dm32-flash/tests/fixtures/flash.oracle.json: the DM-32 board record, release-manifest
# verdicts, board-string verdicts and codec-slot verdicts of the firmware tree's own Python (flash-oracle.py), for
# synthetic images and a synthetic slot. The tree's tools/ and stub/ are staged from the pinned commit with git
# archive, never the working tree (which may be modified).
# Exits 3 when the tree or python3 isn't there or isn't pinned (tests/image.rs then skips its live check).
set -euo pipefail
. "$(dirname "$0")/lib.sh"
out="$root/crates/dm32-flash/tests/fixtures/flash.oracle.json"

command -v python3 >/dev/null || { echo "needs python3" >&2; exit 3; }
require_pinned_firmware || exit 3

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir "$work/tree"
git -C "$firmware" archive "$fw_want" tools stub | tar -x -C "$work/tree"
python3 -I -B "$here/flash-oracle.py" "$work/tree" >"$work/flash.oracle.json"

if [ "${1:-}" = "--check" ]; then
	if cmp -s "$out" "$work/flash.oracle.json"; then
		echo "flash vectors are up to date"
	else
		echo "flash vectors differ from the firmware tree's output: run conformance/flash-regen.sh" >&2
		diff "$out" "$work/flash.oracle.json" | head -n 20 >&2 || true
		exit 1
	fi
else
	mkdir -p "$(dirname "$out")"
	cp "$work/flash.oracle.json" "$out"
	echo "wrote $out"
fi
