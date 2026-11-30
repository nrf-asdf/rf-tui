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

# Host OS (DIST_HOST_OS is a test-only override to simulate another host).
host_os="${DIST_HOST_OS:-$(uname -s)}"
if [ "$host_os" = Darwin ]; then
  default_targets=("${ALL_TARGETS[@]}")
else
  default_targets=(x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-pc-windows-gnu)
fi
targets=("${default_targets[@]}")
targets_arg=""
targets_given=0
while [ $# -gt 0 ]; do
  case "$1" in
    --targets) targets_given=1; [ $# -ge 2 ] || { echo "dist: --targets needs a value" >&2; exit 2; }
               targets_arg="$2"; shift 2 ;;
    --targets=*) targets_given=1; targets_arg="${1#--targets=}"; shift ;;
    -h|--help) sed -n '2,3p' "$0"; exit 0 ;;
    *) echo "dist: unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [ "$targets_given" = 1 ]; then
  [ -n "$targets_arg" ] || { echo "dist: --targets value is empty" >&2; exit 2; }
  IFS=',' read -r -a targets <<<"$targets_arg"
fi

for tool in cargo rustc; do
  command -v "$tool" >/dev/null 2>&1 || { echo "dist: $tool not found on PATH; install a Rust toolchain (https://rustup.rs)" >&2; exit 1; }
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
    *apple-darwin)
      if [ "$host_os" != Darwin ]; then
        echo "dist: cannot build $t on a $host_os host: build macOS targets on a Mac" >&2
        exit 1
      fi ;;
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
  command -v zig >/dev/null 2>&1 || missing+=("zig  ->  brew install zig (macOS) or your package manager / https://ziglang.org/download (Linux)")
  cargo zigbuild --help >/dev/null 2>&1 || missing+=("cargo-zigbuild  ->  cargo install cargo-zigbuild")
fi
if [ "${#missing[@]}" -gt 0 ]; then
  echo "dist: missing toolchain pieces, nothing was built:" >&2
  printf '  - %s\n' "${missing[@]}" >&2
  exit 1
fi

# --- Build ---
mkdir -p dist
# Start clean so nothing stale (other versions, earlier runs) can be checksummed.
rm -f dist/rf-tui-* dist/SHA256SUMS
built=()
for t in "${targets[@]}"; do
  ext=""
  case "$t" in *windows*) ext=".exe" ;; esac
  echo "==> $t"
  case "$t" in
    *apple-darwin) cargo build --release --locked -p rf-tui --target "$t" ;;
    *)             cargo zigbuild --release --locked -p rf-tui --target "$t" ;;
  esac
  cp "target/$t/release/rf-tui$ext" "dist/rf-tui-$version-$t$ext"
  built+=("rf-tui-$version-$t$ext")
done

# --- Checksums over only the artifacts built in this run (not stale files in dist/) ---
(
  cd dist
  files=("${built[@]}")
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "${files[@]}" > SHA256SUMS
  else shasum -a 256 "${files[@]}" > SHA256SUMS; fi
)
echo "dist: wrote ${#built[@]} artifact(s) and dist/SHA256SUMS"
