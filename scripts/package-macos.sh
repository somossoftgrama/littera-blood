#!/usr/bin/env bash
# Build a macOS .app bundle and .dmg for littera on Blood.
# Run on macOS: the Blood core builds for arm64 Apple only, so the app is
# Apple Silicon only for now.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

bash "$ROOT/scripts/build-core.sh" macos-arm64

VERSION="$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' "$ROOT/littera-frontend/Cargo.toml" | head -n 1)"
VERSION="${VERSION:-0.1.0}"
APP_NAME="Littera Blood.app"
DMG_NAME="littera-blood-${VERSION}-arm64-apple-darwin.dmg"

cd "$ROOT/littera-frontend"
LITTERA_VT_DIR="$ROOT/dist/core/macos-arm64" cargo build --release --target aarch64-apple-darwin --bin littera

BIN="$ROOT/littera-frontend/target/aarch64-apple-darwin/release/littera"
[[ -f "$BIN" ]] || { echo "binary not found: $BIN" >&2; exit 1; }

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

APP_DIR="$STAGE/$APP_NAME"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$BIN" "$APP_DIR/Contents/MacOS/littera"
chmod +x "$APP_DIR/Contents/MacOS/littera"

echo "==> Drawing and converting the app icon"
ICON_PNG="$STAGE/icon.png"
"$BIN" --icon 1024 "$ICON_PNG"
if [[ -f "$ICON_PNG" ]] && command -v sips >/dev/null && command -v iconutil >/dev/null; then
  ICONSET="$STAGE/LitteraBlood.iconset"
  mkdir -p "$ICONSET"
  for sz in 16 32 128 256 512; do
    sips -z "$sz" "$sz" "$ICON_PNG" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
    sz2=$((sz * 2))
    sips -z "$sz2" "$sz2" "$ICON_PNG" --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
  done
  iconutil -c icns "$ICONSET" -o "$APP_DIR/Contents/Resources/LitteraBlood.icns"
fi

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>Littera Blood</string>
  <key>CFBundleExecutable</key>
  <string>littera</string>
  <key>CFBundleIconFile</key>
  <string>LitteraBlood</string>
  <key>CFBundleIdentifier</key>
  <string>com.softgrama.littera.blood</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Littera Blood</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key>
  <true/>
</dict>
</plist>
EOF

echo "==> Ad-hoc signing $APP_NAME"
codesign --force --deep --sign - "$APP_DIR"

echo "==> Packaging dist/$DMG_NAME"
DMG_ROOT="$STAGE/dmg"
mkdir -p "$DMG_ROOT" dist
cp -R "$APP_DIR" "$DMG_ROOT/$APP_NAME"
ln -s /Applications "$DMG_ROOT/Applications"

rm -f "$ROOT/dist/$DMG_NAME"
hdiutil create \
  -volname "Littera Blood ${VERSION}" \
  -srcfolder "$DMG_ROOT" \
  -ov -format UDZO \
  "$ROOT/dist/$DMG_NAME"

ls -lh "$ROOT/dist/$DMG_NAME"
