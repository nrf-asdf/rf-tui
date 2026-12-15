#!/bin/sh
# SPDX-License-Identifier: MIT
#
# Build the pinned upstream DM-32 firmware image (UPSTREAM.lock [radiofoundry_firmware]) from a RadioFoundry clone,
# reproducibly and without touching the clone: a shared, detached checkout of the pin in a temp dir is built and then
# removed. The result is the release trio (rfoundry-dm32-dev-<git8>.bin, .json, SHA256SUMS) that `flash check` accepts.
#
# Usage: tools/build-upstream.sh [--clone DIR] [--toolchain BIN_DIR] [--out DIR]
#   --clone      a RadioFoundry clone holding the pin (default ~/Projects/github.com/RadioFoundry/RadioFoundry)
#   --toolchain  the csky-elf cross toolchain's bin dir (default: $RFOUNDRY_CROSS_BIN, else csky-elf-gcc on PATH)
#   --out        where the three files go; absent or empty (default ~/.local/share/rf-tui/images/upstream-<git8>/)
# Environment: RFTUI_BIN is the rf-tui used for `flash check` (default: rf-tui on PATH).
# Exit:  0 built and verified (the image's SHA-256 is printed)
#        1 the build or the verification failed
#        2 usage
#        3 the clone, the pinned commit, the toolchain, python, git, make, shasum or rf-tui is missing
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
lock="$root/UPSTREAM.lock"
clone="$HOME/Projects/github.com/RadioFoundry/RadioFoundry"
toolchain="${RFOUNDRY_CROSS_BIN:-}"
out=""
while [ $# -gt 0 ]; do
	case "$1" in
	--clone|--toolchain|--out)
		[ $# -ge 2 ] || { echo "$1 needs a value" >&2; exit 2; }
		case "$1" in --clone) clone="$2" ;; --toolchain) toolchain="$2" ;; --out) out="$2" ;; esac
		shift 2 ;;
	-h|--help) sed -n '3,16p' "$0"; exit 0 ;;
	*) echo "unknown argument: $1" >&2; exit 2 ;;
	esac
done

# value KEY in [radiofoundry_firmware] of UPSTREAM.lock
val() { awk -v s="[radiofoundry_firmware]" -v k="$1" '$0==s{f=1;next} /^\[/{f=0} f && $1==k {gsub(/"/,"",$3); print $3}' "$lock"; }
commit=$(val commit)
case "$commit" in
*[!0-9a-f]*|"") echo "UPSTREAM.lock: [radiofoundry_firmware] commit is not a hex commit id" >&2; exit 2 ;;
esac
[ "${#commit}" -eq 40 ] || { echo "UPSTREAM.lock: [radiofoundry_firmware] commit is not 40 hex digits" >&2; exit 2; }
git8=$(printf '%s' "$commit" | cut -c1-8)

if [ -z "$out" ]; then
	# the binary moves an old data dir on its first start: never create the new one ahead of that
	for old in radiofoundry-tui dm32-tui; do
		if [ -d "$HOME/.local/share/$old" ] && [ ! -e "$HOME/.local/share/rf-tui" ]; then
			echo "$HOME/.local/share/$old is the old data dir: run rf-tui once (it moves the old data dir), or pass --out" >&2
			exit 3
		fi
	done
	out="$HOME/.local/share/rf-tui/images/upstream-$git8"
fi
case "$out" in /*) ;; *) out="$PWD/$out" ;; esac
# no trailing slashes ("/" itself stays, and is refused below: it is not empty)
while [ "$out" != "/" ] && [ "${out%/}" != "$out" ]; do out=${out%/}; done
if [ -e "$out" ] && { [ ! -d "$out" ] || [ -n "$(ls -A "$out")" ]; }; then
	echo "refusing: $out exists and is not an empty directory" >&2
	exit 1
fi

[ -e "$clone/.git" ] || [ -f "$clone/HEAD" ] || { echo "no RadioFoundry clone at $clone" >&2; exit 3; }
git -C "$clone" cat-file -e "$commit^{commit}" 2>/dev/null || { echo "$clone does not hold commit $commit (fetch it there first)" >&2; exit 3; }
if [ -n "$toolchain" ]; then
	[ -x "$toolchain/csky-elf-gcc" ] || { echo "no csky-elf-gcc in $toolchain" >&2; exit 3; }
else
	command -v csky-elf-gcc >/dev/null 2>&1 || { echo "csky-elf-gcc not on PATH (pass --toolchain or set RFOUNDRY_CROSS_BIN)" >&2; exit 3; }
fi
for tool in git make shasum; do
	command -v "$tool" >/dev/null 2>&1 || { echo "$tool not found" >&2; exit 3; }
done
command -v python3 >/dev/null 2>&1 || { echo "python3 not found" >&2; exit 3; }
rftui="${RFTUI_BIN:-rf-tui}"
command -v "$rftui" >/dev/null 2>&1 || { echo "rf-tui not found (set RFTUI_BIN)" >&2; exit 3; }

# absolute paths, before the working directory changes
clone=$(cd "$clone" && pwd)
case "$rftui" in */*) rftui="$(cd "$(dirname "$rftui")" && pwd)/$(basename "$rftui")" ;; esac
if [ -n "$toolchain" ]; then toolchain=$(cd "$toolchain" && pwd); fi

work=$(mktemp -d "${TMPDIR:-/tmp}/rftui-build-upstream.XXXXXX")
stage=""
trap 'rm -rf "$work" ${stage:+"$stage"}' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

echo "== checking out $git8 from $clone"
git clone -q --shared --no-checkout "$clone" "$work/rf" || exit 1
cd "$work/rf"
git checkout -q --detach "$commit" || exit 1
# the pin's Makefile refuses without third_party/, even for the DM-32
git submodule update --init --depth 1 -q || exit 1

echo "== building BOARD=dm32"
jobs=$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 2)
if [ -n "$toolchain" ]; then PATH="$toolchain:$PATH"; export PATH; fi
make BOARD=dm32 BUILD_SOURCE=local BUILD_SOURCE_REPO=RadioFoundry/RadioFoundry -j"$jobs" || exit 1

echo "== packaging dev-$git8"
py=$(sh tools/rfoundry_python.sh 2>/dev/null) || py=python3
[ -n "$py" ] || py=python3
mkdir "$work/out"
"$py" tools/release.py --board dm32 --version "dev-$git8" --out "$work/out" || exit 1

echo "== verifying"
bin="rfoundry-dm32-dev-$git8.bin"
json="rfoundry-dm32-dev-$git8.json"
(cd "$work/out" && shasum -a 256 -c SHA256SUMS) || exit 1
"$rftui" flash check "$work/out/$bin" --manifest "$work/out/$json" || exit 1

# Only a verified build reaches OUT, in one rename from a staging dir beside it (on OUT's filesystem). Nothing is
# created before this point, so a failed build leaves no new directories. A signal between the rmdir of an existing
# empty OUT and the mv can leave OUT absent: accepted, a retry just builds again.
mkdir -p "$(dirname "$out")" || exit 1
stage="$out.partial.$$"
mkdir "$stage" || exit 1
cp "$work/out/$bin" "$work/out/$json" "$work/out/SHA256SUMS" "$stage/" || exit 1
preexisting=0
if [ -d "$out" ]; then preexisting=1; rmdir "$out" || exit 1; fi
if ! mv "$stage" "$out"; then
	if [ "$preexisting" -eq 1 ]; then mkdir "$out" || true; fi
	exit 1
fi
stage=""

echo "image: $out/$bin"
echo "sha256: $(shasum -a 256 "$out/$bin" | cut -d' ' -f1)"
