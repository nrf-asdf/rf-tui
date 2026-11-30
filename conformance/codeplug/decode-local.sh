#!/usr/bin/env bash
# decode-local.sh IMAGE OUTDIR: decode a local codeplug image with the web app's own JS (the pinned checkout, as
# regen.sh uses) and write OUTDIR/decoded.json (with kv_state), OUTDIR/encoded.bin (the JS
# encode(decode(image))), OUTDIR/redacted.bin and redacted-encoded.bin (the JS withoutSecrets of the image and of
# encoded.bin), OUTDIR/validate.json (the JS validate of the model: codes, locations, params, no messages) and
# OUTDIR/{contacts,rx-group-lists,zones,channels}.csv, for
# crates/dm32-codeplug/tests/real_codeplug.rs. The image is a real person's data: it is read in place, never copied,
# and OUTDIR must be empty (or absent) and outside this repo.
set -euo pipefail
. "$(dirname "$0")/../lib.sh"

if [ "$#" != 2 ]; then
	echo "usage: $0 IMAGE OUTDIR" >&2
	exit 2
fi
image="$1"
out="$2"
[ -f "$image" ] || { echo "no such image: $image" >&2; exit 2; }
if [ -e "$out" ] && { [ ! -d "$out" ] || [ -n "$(ls -A "$out")" ]; }; then
	echo "refusing to write into $out: not an empty directory" >&2
	exit 3
fi
mkdir -p "$out"
outabs="$(cd "$out" && pwd -P)"
case "$outabs/" in
"$(cd "$root" && pwd -P)"/*)
	echo "refusing: $outabs is inside the repo, and the outputs hold a real codeplug" >&2
	rmdir "$outabs"
	exit 3
	;;
esac

require_pinned_webapp
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
stage_js "$work/js"
node "$here/codeplug-decode.mjs" "$work/js" "$image" "$outabs"
echo "wrote $outabs/decoded.json, encoded.bin, redacted.bin, redacted-encoded.bin, validate.json and 6 CSVs"
