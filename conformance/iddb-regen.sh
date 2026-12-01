#!/usr/bin/env bash
# Regenerate (or --check) the DMR ID database vectors in crates/dm32-codeplug/tests/fixtures/iddb/ from the firmware
# tree's own encoder and reader (iddb-oracle.py), for the synthetic record sets of iddb-synthetic.py. SYNTHETIC ONLY.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
out="$root/crates/dm32-codeplug/tests/fixtures/iddb"

require_pinned_firmware || exit 1

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
for s in synthetic unicode edges; do
	python3 -I "$here/iddb-synthetic.py" "$s" >"$work/$s.records.json"
	python3 -I "$here/iddb-oracle.py" "$firmware" <"$work/$s.records.json" >"$work/$s.oracle.json"
done
# too large to commit as records and bytes: the rule is mirrored in tests/iddb.rs, the oracle's answer is a digest
python3 -I "$here/iddb-synthetic.py" dictmax | python3 -I "$here/iddb-oracle.py" "$firmware" --digest >"$work/dictmax.oracle.json"

if [ "${1:-}" = "--check" ]; then
	if diff -r "$out" "$work" >"$work.diff" 2>&1; then
		echo "iddb vectors are up to date"
	else
		echo "iddb vectors differ from the firmware tree's output:" >&2
		head -n 20 "$work.diff" >&2
		rm -f "$work.diff"
		exit 1
	fi
	rm -f "$work.diff"
else
	mkdir -p "$out"
	cp "$work"/*.json "$out/"
	echo "wrote $out ($(ls "$out" | wc -l | tr -d ' ') files)"
fi
