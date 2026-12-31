#!/usr/bin/env bash
# Build and package littera for a Linux target.
# Usage: scripts/package-linux.sh [x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TRIPLE="${1:-x86_64-unknown-linux-gnu}"
case "$TRIPLE" in
  x86_64-unknown-linux-gnu) CORE=linux-x64 ;;
  aarch64-unknown-linux-gnu) CORE=linux-arm64 ;;
  *) echo "unsupported triple: $TRIPLE" >&2; exit 1 ;;
esac

bash "$ROOT/scripts/build-core.sh" "$CORE"

if [[ -n "${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER:-}" ]]; then
  export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER
fi
if [[ "$TRIPLE" == aarch64-unknown-linux-gnu && -z "${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER:-}" ]]; then
  if command -v aarch64-linux-gnu-gcc >/dev/null 2>&1; then
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
  fi
fi

VERSION="$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' "$ROOT/littera-frontend/Cargo.toml" | head -n 1)"
VERSION="${VERSION:-0.1.0}"

cd "$ROOT/littera-frontend"
LITTERA_VT_DIR="$ROOT/dist/core/$CORE" cargo build --release --target "$TRIPLE" --bin littera

BIN="$ROOT/littera-frontend/target/$TRIPLE/release/littera"
[[ -f "$BIN" ]] || { echo "binary not found: $BIN" >&2; exit 1; }

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
NAME="littera-blood-${VERSION}-${TRIPLE}"
mkdir -p "$STAGE/$NAME"
cp "$BIN" "$STAGE/$NAME/littera"
cp "$ROOT/littera-frontend/README.md" "$STAGE/$NAME/README.md"

mkdir -p "$ROOT/dist"
OUT="$ROOT/dist/${NAME}.tar.gz"
tar -C "$STAGE" -czf "$OUT" "$NAME"
ls -lh "$OUT"
