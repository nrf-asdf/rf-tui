#!/usr/bin/env bash
# Regenerate (or --check) the upstream codeplug oracle's goldens in conformance/codeplug-upstream/ from upstream
# RadioFoundry's own editor: site/static/js (and site/i18n/en.json) at the commit UPSTREAM.lock [radiofoundry_site]
# pins, taken from the local clone with git archive (never its working tree, which may move). See regen.mjs for what
# each golden holds. Some cases start from the fork oracle's committed conformance/codeplug/{corpus,modes-corpus}.bin
# and csv/: a fork image or export read by upstream's editor.
# Exits 3 when node or the pinned clone isn't there (tests/upstream_oracle.rs then skips); 1 for a malformed pin or
# goldens that differ; 2 for an unknown argument (nothing is written).
set -euo pipefail
. "$(dirname "$0")/../lib.sh"
out="$here/codeplug-upstream"

case "${1:-}" in
	"" | --check) ;;
	*) echo "usage: $0 [--check]" >&2; exit 2 ;;
esac
[ "$#" -le 1 ] || { echo "usage: $0 [--check]" >&2; exit 2; }
command -v node >/dev/null || { echo "needs node" >&2; exit 3; }
# a malformed pin is an error (exit 1), not a missing clone (exit 3, which the Rust test skips)
rc=0; require_pinned_upstream_site || rc=$?
[ "$rc" = 0 ] || { [ "$rc" = 2 ] && exit 1; exit 3; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
stage_upstream_site "$work/stage"
node "$here/upstream/regen.mjs" "$work/stage/js" "$work/stage/en.json" "$work/out" "$up_want"

if [ "${1:-}" = "--check" ]; then
	if diff -r "$out" "$work/out" >"$work/diff" 2>&1; then
		echo "upstream oracle goldens are up to date"
	else
		echo "upstream oracle goldens differ from upstream's editor at $up_want:" >&2
		head -n 40 "$work/diff" >&2
		exit 1
	fi
else
	rm -rf "$out"
	mkdir -p "$out"
	cp -R "$work/out/." "$out/"
	echo "wrote $out ($(find "$out" -type f | wc -l | tr -d ' ') files)"
fi
