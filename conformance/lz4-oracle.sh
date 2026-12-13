#!/usr/bin/env bash
# The firmware tree's LZ4 codecs at the pinned commit (UPSTREAM.lock [radiofoundry]), staged to a temporary directory
# each run from the commit (never the working tree, which may be modified), as oracles for crates/dm32-proto/src/lz4.rs:
#   lz4-oracle.sh c-enc | c-dec    the radio's own core/cps/cps_lz4.c, compiled with cc and lz4-oracle.c
#   lz4-oracle.sh py-enc | py-dec  stub/stubtool.py lz4_encode / lz4_block (tools/cps_fast.py's), via lz4-oracle.py
# Hex lines on stdin, one answer line each on stdout (see the two drivers). Exits 3 when the tree, cc or python3 isn't
# there or isn't pinned (tests/lz4.rs then skips its oracle checks).
set -euo pipefail
. "$(dirname "$0")/lib.sh"

mode="${1:-}"
case "$mode" in
c-enc | c-dec) command -v cc >/dev/null || { echo "no cc" >&2; exit 3; } ;;
py-enc | py-dec) command -v python3 >/dev/null || { echo "no python3" >&2; exit 3; } ;;
*) echo "usage: lz4-oracle.sh c-enc|c-dec|py-enc|py-dec < hex lines" >&2; exit 2 ;;
esac
require_pinned_firmware || exit 3

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
case "$mode" in
c-*)
	git -C "$firmware" archive "$fw_want" core/cps/cps_lz4.c core/cps/cps_lz4.h | tar -x -C "$work"
	cc -std=c99 -O1 -Wall -Werror -I "$work/core" -o "$work/lz4-oracle" "$here/lz4-oracle.c" "$work/core/cps/cps_lz4.c"
	"$work/lz4-oracle" "${mode#c-}"
	;;
py-*)
	git -C "$firmware" archive "$fw_want" stub/stubtool.py tools/rfoundry | tar -x -C "$work"
	python3 -I -B "$here/lz4-oracle.py" "$work" "${mode#py-}"
	;;
esac
