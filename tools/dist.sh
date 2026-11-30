#!/usr/bin/env bash
# Build release artifacts into dist/rf-tui-<version>-<target>[.exe] plus dist/SHA256SUMS.
# Usage: tools/dist.sh [--targets t1,t2,...]   (default: all five)
set -euo pipefail

ALL_TARGETS=(
  aarch64-apple-darwin
  x86_64-apple-darwin
  x86_64-unknown-linux-musl
  aarch64-unknown-linux-musl
  x86_64-pc-windows-gnu
)

targets=("${ALL_TARGETS[@]}")
while [ $# -gt 0 ]; do
  case "$1" in
    --targets) [ $# -ge 2 ] || { echo "dist: --targets needs a value" >&2; exit 2; }
               IFS=',' read -r -a targets <<<"$2"; shift 2 ;;
    --targets=*) IFS=',' read -r -a targets <<<"${1#--targets=}"; shift ;;
    -h|--help) sed -n '2,3p' "$0"; exit 0 ;;
    *) echo "dist: unknown argument: $1" >&2; exit 2 ;;
  esac
done

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

version="$(awk -F'"' '/^version[[:space:]]*=/ {print $2; exit}' Cargo.toml)"
[ -n "$version" ] || { echo "dist: cannot read version from Cargo.toml" >&2; exit 1; }

host="$(rustc -vV | awk '/^host:/ {print $2}')"

# --- Up-front toolchain check: collect everything missing, fail before building. ---
missing=()
installed_targets=""
have_rustup=0
if command -v rustup >/dev/null 2>&1; then
  have_rustup=1
  installed_targets="$(rustup target list --installed)"
fi
need_zigbuild=0
for t in "${targets[@]}"; do
  known=0
  for a in "${ALL_TARGETS[@]}"; do [ "$a" = "$t" ] && known=1; done
  [ "$known" = 1 ] || { echo "dist: unknown target: $t (known: ${ALL_TARGETS[*]})" >&2; exit 2; }
  case "$t" in
    *apple-darwin) ;;
    *) need_zigbuild=1 ;;
  esac
  if [ "$t" != "$host" ]; then
    if [ "$have_rustup" = 0 ]; then
      missing+=("rustup (target $t is not the host $host; Homebrew rust cannot add std for it)")
    elif ! grep -qx "$t" <<<"$installed_targets"; then
      missing+=("rustup target $t  ->  rustup target add $t")
    fi
  fi
done
if [ "$need_zigbuild" = 1 ]; then
  command -v zig >/dev/null 2>&1 || missing+=("zig  ->  brew install zig")
  cargo zigbuild --help >/dev/null 2>&1 || missing+=("cargo-zigbuild  ->  cargo install cargo-zigbuild")
fi
if [ "${#missing[@]}" -gt 0 ]; then
  echo "dist: missing toolchain pieces, nothing was built:" >&2
  printf '  - %s\n' "${missing[@]}" >&2
  exit 1
fi

# --- Build ---
mkdir -p dist
for t in "${targets[@]}"; do
  ext=""
  case "$t" in *windows*) ext=".exe" ;; esac
  echo "==> $t"
  case "$t" in
    *apple-darwin) cargo build --release --locked -p rf-tui --target "$t" ;;
    *)             cargo zigbuild --release --locked -p rf-tui --target "$t" ;;
  esac
  cp "target/$t/release/rf-tui$ext" "dist/rf-tui-$version-$t$ext"
done

# --- Checksums over everything for this version present in dist/ ---
(
  cd dist
  files=(rf-tui-"$version"-*)
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "${files[@]}" > SHA256SUMS
  else shasum -a 256 "${files[@]}" > SHA256SUMS; fi
)
echo "dist: wrote $(ls dist | grep -c "^rf-tui-$version-") artifact(s) and dist/SHA256SUMS"
