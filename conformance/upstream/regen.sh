#!/usr/bin/env bash
# Regenerate (or --check) the upstream codeplug oracle's goldens in conformance/codeplug-upstream/ from upstream
# RadioFoundry's own editor: site/static/js (and site/i18n/en.json) at the commit UPSTREAM.lock [radiofoundry_site]
# pins, taken from the local clone with git archive (never its working tree, which may move). See regen.mjs for what
# each golden holds. Some cases start from the fork oracle's committed conformance/codeplug/{corpus,modes-corpus}.bin
# and csv/: a fork image or export read by upstream's editor.
# --check-at COMMIT (the known-good job's behaviour check, spec 4.1 rule b): stage upstream at COMMIT (40 hex) instead
# of the pin and compare with the committed goldens through compare.mjs, which ignores upstream_commit and a message's
# wording when its key and place are unchanged; the first 40 lines of the normalised differences go to stderr.
# Exits 3 when node or the pinned clone isn't there (tests/upstream_oracle.rs then skips), or with --check-at when the
# clone lacks COMMIT; 1 for a malformed pin or goldens that differ (with --check-at, also upstream's editor failing
# under regen.mjs at COMMIT); 2 for an unknown argument (nothing is written).
set -euo pipefail
. "$(dirname "$0")/../lib.sh"
out="$here/codeplug-upstream"

usage="usage: $0 [--check | --check-at COMMIT]"
at=""
case "${1:-}" in
	"" | --check) [ "$#" -le 1 ] || { echo "$usage" >&2; exit 2; } ;;
	--check-at)
		[ "$#" -eq 2 ] && [[ "$2" =~ ^[0-9a-f]{40}$ ]] || { echo "$usage (COMMIT: 40 hex)" >&2; exit 2; }
		at="$2" ;;
	*) echo "$usage" >&2; exit 2 ;;
esac
command -v node >/dev/null || { echo "needs node" >&2; exit 3; }
if [ -n "$at" ]; then
	# the clone at COMMIT, not at the pin: stage_upstream_site reads $up_want
	git -C "$upstream_site" rev-parse --git-dir >/dev/null 2>&1 || { echo "no upstream RadioFoundry clone at $upstream_site" >&2; exit 3; }
	git -C "$upstream_site" cat-file -e "$at^{commit}" 2>/dev/null || { echo "upstream clone at $upstream_site lacks $at" >&2; exit 3; }
	up_want="$at"
else
	# a malformed pin is an error (exit 1), not a missing clone (exit 3, which the Rust test skips)
	rc=0; require_pinned_upstream_site || rc=$?
	[ "$rc" = 0 ] || { [ "$rc" = 2 ] && exit 1; exit 3; }
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
stage_upstream_site "$work/stage"
if [ -n "$at" ]; then
	# upstream's editor changed so that regen.mjs can't drive it: a difference, not a missing tool
	if ! node "$here/upstream/regen.mjs" "$work/stage/js" "$work/stage/en.json" "$work/out" "$up_want" >"$work/log" 2>&1; then
		echo "upstream's editor at $at fails under regen.mjs:" >&2
		head -n 40 "$work/log" >&2
		exit 1
	fi
	if node "$here/upstream/compare.mjs" "$out" "$work/out" >"$work/diff" 2>&1; then
		echo "upstream's editor at $at gives the committed goldens"
	else
		echo "upstream's editor at $at gives goldens that differ from the committed ones:" >&2
		head -n 40 "$work/diff" >&2
		exit 1
	fi
	exit 0
fi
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
