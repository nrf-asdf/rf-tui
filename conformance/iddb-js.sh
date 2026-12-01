#!/usr/bin/env bash
# iddb-js.mjs over the firmware tree's web editor code at the pinned commit (staged to a temporary directory each
# run). Arguments and stdin pass through. Exits 3 when the tree or Node isn't there or isn't pinned.
set -euo pipefail
. "$(dirname "$0")/lib.sh"
command -v node >/dev/null || { echo "no node" >&2; exit 3; }
require_pinned_firmware || exit 3
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
stage_firmware_js "$work"
node "$here/iddb-js.mjs" "$work/js" "$@"
