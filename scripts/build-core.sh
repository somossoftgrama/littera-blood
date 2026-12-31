#!/usr/bin/env bash
# Build the Blood terminal core as a static library for one platform.
# Usage: scripts/build-core.sh <linux-x64|linux-arm64|macos-arm64>
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET="${1:?usage: build-core.sh <linux-x64|linux-arm64|macos-arm64>}"
OUT="$ROOT/dist/core/$TARGET"
mkdir -p "$OUT"

export PATH="${BLOOD_BIN_DIR:-$HOME/.blood/bin}:$PATH"
command -v blood >/dev/null 2>&1 || { echo "blood toolchain not found in PATH" >&2; exit 1; }

cd "$ROOT/littera-vt"
blood build littera_vt.littera_vt_new --release --emit staticlib --target "$TARGET" -o "$OUT/liblittera_vt.a"
ls -l "$OUT/liblittera_vt.a"
