#!/usr/bin/env bash
# Regenerate (or --check) the conformance goldens from the web app's own modules:
# traces/fakecps-dm32.json (FakeCpsRadio) and codeplug/ (the codeplug corpus).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(dirname "$here")"
webapp="${DM32_WEBAPP_DIR:-$HOME/Projects/github.com/donttellmeimcute/dm32-web-cps-flasher}"
trace="$here/traces/fakecps-dm32.json"

want="$(awk -F'"' '/^\[/{s=($0=="[web_app]")} s && /^commit *=/{print $2}' "$root/UPSTREAM.lock")"
have="$(git -C "$webapp" rev-parse --short=7 HEAD)"
if [ -z "$want" ] || [ "$want" != "$have" ]; then
	echo "web app at $webapp is $have, UPSTREAM.lock pins ${want:-?}" >&2
	exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cp -R "$webapp/static/js" "$work/js"
# Drop the cache-busting ?v= from imports, or Node loads one module under two URLs (as generator/test.sh does).
find "$work/js" -name '*.js' -exec sed -i.bak -E 's/(\.js)\?v=[0-9a-f]+"/\1"/g' {} +
find "$work/js" -name '*.bak' -delete

# Everything regen.mjs writes, relative to conformance/
goldens="traces/fakecps-dm32.json codeplug"

if [ "${1:-}" = "--check" ]; then
	node "$here/regen.mjs" "$work/js" "$work/out" "$want"
	status=0
	for g in $goldens; do
		if ! diff -r "$here/$g" "$work/out/$g" >"$work/diff" 2>&1; then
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
