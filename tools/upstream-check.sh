#!/bin/sh
# SPDX-License-Identifier: MIT
#
# Report what the three upstreams rf-tui is pinned to (UPSTREAM.lock) have done since the pins, and flag the
# commits that touch what rf-tui depends on: the codeplug layout, the settings area, the CPS shim and fast protocol,
# the debug link, the RAM stub and flasher, the ID database. Read-only: it clones into a cache directory and changes
# nothing in the repo or on any radio.
#
# Usage: tools/upstream-check.sh [--cache DIR] [--out FILE]
# Exit:  0 nothing new that touches rf-tui's interfaces (new commits elsewhere are listed, not flagged)
#        10 at least one commit touches a watched path: read the report before moving the radio to newer firmware
#        2 usage or fetch error
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cache="${XDG_CACHE_HOME:-$HOME/.cache}/rf-tui/upstream"
out=""
while [ $# -gt 0 ]; do
	case "$1" in
	--cache) cache="$2"; shift 2 ;;
	--out) out="$2"; shift 2 ;;
	-h|--help) sed -n '3,14p' "$0"; exit 0 ;;
	*) echo "unknown argument: $1" >&2; exit 2 ;;
	esac
done

lock="$root/UPSTREAM.lock"
# value KEY in [SECTION] of UPSTREAM.lock
val() { awk -v s="[$1]" -v k="$2" '$0==s{f=1;next} /^\[/{f=0} f && $1==k {gsub(/"/,"",$3); print $3}' "$lock"; }

# Paths whose change can break rf-tui (regular expressions over the changed file names).
watch_fw='(codeplug|cps|settings|kv|debuglink|hostlink|stub|iddb|storage|flash|boards/dm32|codec_slot|open-firmware-cps|cps-fast|iddb-compact|settings-store|stub-entry|debuglink\.md|records|fields)'
other='(stm32|f4stub|md380|md9600|dm1701|dm1801|db25d|uv380|mduv380|anytone|at-d|gd77|tytera|_test|tests/|testing/|i18n|\.po$)'
watch_web='(codeplug|flasher|editor|records|fields|kv|iddb|manifest|backup|stub|c7000)'

mkdir -p "$cache"
report=$(mktemp)
flag=0
now=$(date -u +%Y-%m-%dT%H:%MZ)
echo "# Upstream check, $now" >"$report"
echo >>"$report"
fwpin=$(val radiofoundry_firmware commit)
echo "Upstream firmware build pin (tools/build-upstream.sh): $(printf '%s' "$fwpin" | cut -c1-8)" >>"$report"
echo >>"$report"

check() { # name repo pin watch
	name=$1 repo=$2 pin=$3 watch=$4
	dir="$cache/$name"
	if [ -d "$dir/.git" ]; then
		git -C "$dir" fetch -q --filter=blob:none origin '+refs/heads/main:refs/remotes/origin/main' || { echo "fetch failed: $repo" >&2; exit 2; }
	else
		git clone -q --filter=blob:none --no-checkout "$repo" "$dir" || { echo "clone failed: $repo" >&2; exit 2; }
	fi
	head=$(git -C "$dir" rev-parse --short origin/main)
	n=$(git -C "$dir" rev-list --count "$pin..origin/main")
	echo "## $name: pinned $pin, upstream main $head, $n new commits" >>"$report"
	echo >>"$report"
	[ "$n" -eq 0 ] && { echo "Nothing new." >>"$report"; echo >>"$report"; return; }
	hits=0
	for c in $(git -C "$dir" rev-list --reverse "$pin..origin/main"); do
		files=$(git -C "$dir" diff-tree --no-commit-id --name-only -r -m "$c" | sort -u)
		# other radios' boards, stubs and tests don't affect the DM-32UV
		touched=$( { printf '%s\n' "$files" | grep -E -v '^boards/' | grep -E -v -i "$other" || true
			printf '%s\n' "$files" | grep -E '^boards/dm32/' || true; } |
			grep -E -i "$watch" | head -5 | tr '\n' ' ' || true)
		line=$(git -C "$dir" log -1 --format='%h %ad %s' --date=short "$c")
		if [ -n "$touched" ]; then
			echo "- **WATCH** $line — $touched" >>"$report"
			hits=$((hits + 1))
		else
			echo "- $line" >>"$report"
		fi
	done
	echo >>"$report"
	echo "$hits of $n touch watched paths." >>"$report"
	echo >>"$report"
	[ "$hits" -gt 0 ] && flag=1
	return 0
}

check firmware "$(val firmware repo)" "$(val firmware git)" "$watch_fw"
check radiofoundry "$(val radiofoundry repo)" "$(val radiofoundry commit)" "$watch_fw"
check web_app "$(val web_app repo)" "$(val web_app commit)" "$watch_web"

if [ "$flag" -eq 1 ]; then
	echo "Result: upstream changed something rf-tui depends on. Keep the radio on the pinned firmware until a" >>"$report"
	echo "reviewed UPSTREAM.lock bump (regenerated goldens, compat table) supports the new one." >>"$report"
else
	echo "Result: nothing new touches rf-tui's interfaces." >>"$report"
fi

if [ -n "$out" ]; then cp "$report" "$out"; fi
cat "$report"
rm -f "$report"
[ "$flag" -eq 1 ] && exit 10
exit 0
