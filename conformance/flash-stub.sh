#!/usr/bin/env bash
# Extract (or --check) crates/dm32-flash/stub/c7000-stub.bin: the universal C7000 RAM stub embedded in the firmware
# tree's stub/stubtool.py (the STUB UNIV block), checked against the SHA-256 stubtool.py states (flash-stub.py).
# stubtool.py is staged from the pinned commit with git archive, never the working tree (which may be modified).
# Exits 3 when the tree or python3 isn't there or isn't pinned (tests/stub_frames.rs then skips its live check).
set -euo pipefail
. "$(dirname "$0")/lib.sh"
out="$root/crates/dm32-flash/stub/c7000-stub.bin"

command -v python3 >/dev/null || { echo "needs python3" >&2; exit 3; }
require_pinned_firmware || exit 3

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir "$work/tree"
git -C "$firmware" archive "$fw_want" stub/stubtool.py | tar -x -C "$work/tree"
python3 -I -B "$here/flash-stub.py" "$work/tree/stub/stubtool.py" "$work/c7000-stub.bin" >/dev/null

if [ "${1:-}" = "--check" ]; then
	if cmp -s "$out" "$work/c7000-stub.bin"; then
		echo "the embedded stub is the pinned stubtool.py's"
	else
		echo "crates/dm32-flash/stub/c7000-stub.bin differs from the pinned stubtool.py's STUB UNIV image: run conformance/flash-stub.sh" >&2
		exit 1
	fi
else
	mkdir -p "$(dirname "$out")"
	cp "$work/c7000-stub.bin" "$out"
	echo "wrote $out"
fi
