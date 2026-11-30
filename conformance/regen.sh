#!/usr/bin/env bash
# Regenerate (or --check) conformance/traces/fakecps-dm32.json from the web app's own FakeCpsRadio.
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

if [ "${1:-}" = "--check" ]; then
	node "$here/regen.mjs" "$work/js" "$work/trace.json" "$want"
	if cmp -s "$work/trace.json" "$trace"; then
		echo "conformance trace is up to date"
	else
		echo "conformance trace differs from the web app's output:" >&2
		diff "$trace" "$work/trace.json" >&2 || true
		exit 1
	fi
else
	mkdir -p "$here/traces"
	node "$here/regen.mjs" "$work/js" "$trace" "$want"
	echo "wrote $trace ($(grep -c '"tx"' "$trace") exchanges)"
fi
