#!/usr/bin/env bash
# Regenerate (or --check) the DMR ID database vectors in crates/dm32-codeplug/tests/fixtures/iddb/ for the synthetic
# record sets of iddb-synthetic.py (SYNTHETIC ONLY), from the firmware tree at the pinned commit:
#   - texts are cleaned by the web editor's iddb.js `clean` (iddb-js.sh --clean): the controller's ruling, ø -> o;
#   - the bytes and the read-back come from tools/iddb_write.py `encode_c` and tools/iddb_read.py (iddb-oracle.py)
#     over those cleaned texts (its own clean leaves them unchanged, so its `clean` field is iddb.js's);
#   - crossing.js.json, where encode_c misplaces a section past database offset 0x40000, is iddb.js's own encoder.
# Exits 3 when the tree, python3 or node isn't there or isn't pinned (tests/iddb.rs then skips its live check).
set -euo pipefail
. "$(dirname "$0")/lib.sh"
out="$root/crates/dm32-codeplug/tests/fixtures/iddb"

command -v python3 >/dev/null && command -v node >/dev/null || { echo "needs python3 and node" >&2; exit 3; }
require_pinned_firmware || exit 3

work="$(mktemp -d)"
trap 'rm -rf "$work" "$work.diff"' EXIT
mkdir "$work/out"
stage_firmware_js "$work/stage"
js() { node "$here/iddb-js.mjs" "$work/stage/js" "$@"; }
for s in synthetic unicode edges; do
	python3 -I -B "$here/iddb-synthetic.py" "$s" >"$work/out/$s.records.json"
	js --clean <"$work/out/$s.records.json" | python3 -I -B "$here/iddb-oracle.py" "$firmware" >"$work/out/$s.oracle.json"
done
# too large to commit as records and bytes: the rules are mirrored in tests/iddb.rs, the answers are digests
python3 -I -B "$here/iddb-synthetic.py" dictmax | js --clean | python3 -I -B "$here/iddb-oracle.py" "$firmware" --digest \
	>"$work/out/dictmax.oracle.json"
python3 -I -B "$here/iddb-synthetic.py" crossing | js --digest >"$work/out/crossing.js.json"

if [ "${1:-}" = "--check" ]; then
	if diff -r "$out" "$work/out" >"$work.diff" 2>&1; then
		echo "iddb vectors are up to date"
	else
		echo "iddb vectors differ from the firmware tree's output:" >&2
		head -n 20 "$work.diff" >&2
		exit 1
	fi
else
	mkdir -p "$out"
	cp "$work"/out/*.json "$out/"
	echo "wrote $out ($(ls "$out" | wc -l | tr -d ' ') files)"
fi
