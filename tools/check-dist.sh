#!/usr/bin/env bash
# Verify artifacts in dist/ with file(1). Checks only artifacts that exist, reports
# missing ones, fails only if an existing artifact fails its check.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
version="$(awk -F'"' '/^version[[:space:]]*=/ {print $2; exit}' Cargo.toml)"
host="$(rustc -vV | awk '/^host:/ {print $2}')"

fail=0
present=0
missing=()

# check <target> <extension> <regex pattern, all must match>
check() {
  local t="$1" ext="$2"; shift 2
  local f="dist/rf-tui-$version-$t$ext"
  if [ ! -f "$f" ]; then missing+=("$t"); return; fi
  present=$((present+1))
  local desc; desc="$(file -b "$f")"
  local ok=1 p
  for p in "$@"; do
    grep -Eq "$p" <<<"$desc" || ok=0
  done
  if [ "$ok" = 1 ]; then echo "ok    $t: $desc"
  else echo "FAIL  $t: $desc (expected: $*)" >&2; fail=1; fi
}

check aarch64-apple-darwin ""      'Mach-O 64-bit executable arm64'
check x86_64-apple-darwin ""       'Mach-O 64-bit executable x86_64'
check x86_64-unknown-linux-musl "" 'statically linked|static-pie linked' 'x86-64'
check aarch64-unknown-linux-musl "" 'statically linked|static-pie linked' 'ARM aarch64'
check x86_64-pc-windows-gnu .exe   'PE32\+ executable' 'x86-64'

# Host-native binary must run --version.
hostbin="dist/rf-tui-$version-$host"
if [ -x "$hostbin" ]; then
  out="$("$hostbin" --version)" && echo "ok    host $host runs: $out" \
    || { echo "FAIL  host binary --version failed" >&2; fail=1; }
else
  echo "skip  no host-native artifact for $host (cannot run --version)"
fi

# SHA256SUMS consistency
if [ -f dist/SHA256SUMS ]; then
  if (cd dist && { command -v sha256sum >/dev/null && sha256sum -c SHA256SUMS >/dev/null || shasum -a 256 -c SHA256SUMS >/dev/null; }); then
    echo "ok    SHA256SUMS verifies"
  else echo "FAIL  SHA256SUMS mismatch" >&2; fail=1; fi
else
  [ "$present" -gt 0 ] && { echo "FAIL  dist/SHA256SUMS missing" >&2; fail=1; }
fi

[ "${#missing[@]}" -gt 0 ] && echo "missing (not checked): ${missing[*]}"
echo "check-dist: $present artifact(s) checked, $([ $fail = 0 ] && echo PASS || echo FAIL)"
exit "$fail"
