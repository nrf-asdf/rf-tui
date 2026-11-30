#!/usr/bin/env bash
# Regenerate (or --check) the conformance goldens from the web app's own modules:
# traces/fakecps-dm32.json (FakeCpsRadio), traces/write-fakecps.json (its CPS writer) and codeplug/ (the codeplug corpus).
set -euo pipefail
. "$(dirname "$0")/lib.sh"
trace="$here/traces/fakecps-dm32.json"

require_pinned_webapp || exit 1

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
stage_js "$work/js"

# Everything regen.mjs writes, relative to conformance/
goldens="traces/fakecps-dm32.json traces/write-fakecps.json codeplug"

if [ "${1:-}" = "--check" ]; then
	node "$here/regen.mjs" "$work/js" "$work/out" "$want"
	status=0
	for g in $goldens; do
		if ! diff -r -x decode-local.sh "$here/$g" "$work/out/$g" >"$work/diff" 2>&1; then
			echo "conformance golden $g differs from the web app's output:" >&2
			head -n 40 "$work/diff" >&2
			status=1
		fi
	done
	if [ "$status" = 0 ]; then
		echo "conformance goldens are up to date"
	fi
	exit "$status"
else
	node "$here/regen.mjs" "$work/js" "$here" "$want"
	echo "wrote $trace ($(grep -c '"tx"' "$trace") exchanges)"
	echo "wrote $here/codeplug ($(find "$here/codeplug" -type f | wc -l | tr -d ' ') files)"
fi
