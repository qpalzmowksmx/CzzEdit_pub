#!/bin/sh
set -eu

SCRIPT_DIR=$(CDPATH= cd -P -- "$(dirname -- "$0")" && pwd)
ROOT=$(CDPATH= cd -P -- "$SCRIPT_DIR/../.." && pwd)
VERSION="0.5.2-alpha"
ARCH="arm64"
APP_NAME="CzzEdit.app"
VOL_NAME="CzzEdit v${VERSION}"
DIST_DIR="$ROOT/dist"
DMG_PATH="$DIST_DIR/CzzEdit-${VERSION}-${ARCH}.dmg"

STAGE=$(mktemp -d /tmp/czzedit-dmg-stage.XXXXXX)
trap 'rm -rf "$STAGE"' EXIT

echo "=== 1. Ensure Rust release binaries ==="
(cd "$ROOT/versions/v0.5-rust" && cargo build --release --bin czzedit-server)
SERVER_BIN="$ROOT/versions/v0.5-rust/target/release/czzedit-server"
SYNC_BIN=""
if [ -d "$ROOT/sharing_&_Devices" ]; then
  (cd "$ROOT/sharing_&_Devices" && cargo build --release --bin czzedit-sync)
  SYNC_BIN="$ROOT/sharing_&_Devices/target/release/czzedit-sync"
fi

echo "=== 2. Compile Swift native WKWebView app ==="
APP_DIR="$STAGE/$APP_NAME"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources/bin" "$APP_DIR/Contents/Resources/web"
swiftc -O -target arm64-apple-macosx15.0 -framework AppKit -framework WebKit \
  "$SCRIPT_DIR/CzzEditLauncher.swift" \
  -o "$APP_DIR/Contents/MacOS/CzzEdit"

echo "=== 3. Generate AppIcon.icns ==="
ICON_PNG="$STAGE/icon_1024.png"
ICONSET="$STAGE/AppIcon.iconset"
mkdir -p "$ICONSET"
swift "$SCRIPT_DIR/generate_icon.swift" "$ICON_PNG"
for sz in 16 32 128 256 512; do
  sips -z "$sz" "$sz" "$ICON_PNG" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
  sz2=$((sz * 2))
  sips -z "$sz2" "$sz2" "$ICON_PNG" --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP_DIR/Contents/Resources/AppIcon.icns"

echo "=== 4. Assemble CzzEdit.app bundle ==="
cp "$SERVER_BIN" "$APP_DIR/Contents/Resources/bin/czzedit-server"
chmod +x "$APP_DIR/Contents/MacOS/CzzEdit" "$APP_DIR/Contents/Resources/bin/czzedit-server"
if [ -n "$SYNC_BIN" ] && [ -f "$SYNC_BIN" ]; then
  cp "$SYNC_BIN" "$APP_DIR/Contents/Resources/bin/czzedit-sync"
  chmod +x "$APP_DIR/Contents/Resources/bin/czzedit-sync"
fi
cp -R "$ROOT/shared/web/"* "$APP_DIR/Contents/Resources/web/"

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>ko</string>
  <key>CFBundleExecutable</key><string>CzzEdit</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundleIdentifier</key><string>com.czzedit.desktop</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>CzzEdit</string>
  <key>CFBundleDisplayName</key><string>CzzEdit</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><false/>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF

echo "=== 5. Ad-hoc sign and verify ==="
codesign --force --deep --sign - "$APP_DIR"
codesign --verify --deep --strict "$APP_DIR"

echo "=== 6. Build compressed UDZO DMG ==="
DMG_SRC="$STAGE/dmg-root"
mkdir -p "$DMG_SRC" "$DIST_DIR"
cp -R "$APP_DIR" "$DMG_SRC/$APP_NAME"
ln -s /Applications "$DMG_SRC/Applications"
rm -f "$DMG_PATH"
hdiutil create -volname "$VOL_NAME" -srcfolder "$DMG_SRC" -ov -format UDZO "$DMG_PATH" >/dev/null

ls -lh "$DMG_PATH"
echo "DMG READY: $DMG_PATH"
