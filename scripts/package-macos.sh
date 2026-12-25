#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

APP_NAME="Computer Entangle"
BUNDLE_ID="io.entangle.computer-entangle"
BIN_NAME="entangle-app"
RAW_VERSION="${VERSION:-$(awk -F'"' '/^version =/{print $2; exit}' Cargo.toml)}"
VERSION="${RAW_VERSION#v}"
ARCH="$(uname -m)"
CODESIGN_IDENTITY="${CODESIGN_IDENTITY:--}"

DIST_DIR="$ROOT_DIR/dist"
APP_DIR="$DIST_DIR/${APP_NAME}.app"
DMG_STAGING="$DIST_DIR/dmg-staging"
DMG_NAME="Computer-Entangle-${VERSION}-macos-${ARCH}.dmg"
DMG_PATH="$DIST_DIR/${DMG_NAME}"

echo "==> Building ${APP_NAME} v${VERSION} (${ARCH}) in release mode..."
if [[ "${OFFLINE:-0}" == "1" ]]; then
  cargo build -p entangle-app --release --offline
else
  cargo build -p entangle-app --release
fi

echo "==> Assembling macOS .app bundle..."
rm -rf "$APP_DIR" "$DMG_STAGING" "$DMG_PATH"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "target/release/${BIN_NAME}" "$APP_DIR/Contents/MacOS/${BIN_NAME}"
chmod +x "$APP_DIR/Contents/MacOS/${BIN_NAME}"
cp "assets/icon.icns" "$APP_DIR/Contents/Resources/icon.icns"

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh_CN</string>
  <key>CFBundleDisplayName</key>
  <string>${APP_NAME}</string>
  <key>CFBundleExecutable</key>
  <string>${BIN_NAME}</string>
  <key>CFBundleIconFile</key>
  <string>icon.icns</string>
  <key>CFBundleIdentifier</key>
  <string>${BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>${APP_NAME}</string>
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
  <key>NSLocalNetworkUsageDescription</key>
  <string>Computer Entangle 需要局域网权限以自动发现同一网络中的设备并建立低延迟直连。</string>
  <key>NSBonjourServices</key>
  <array>
    <string>_entangle._udp</string>
  </array>
</dict>
</plist>
EOF

echo "==> Code-signing bundle (identity: ${CODESIGN_IDENTITY})..."
codesign --force --deep --sign "$CODESIGN_IDENTITY" "$APP_DIR"

echo "==> Creating DMG installer (${DMG_NAME})..."
mkdir -p "$DMG_STAGING"
cp -R "$APP_DIR" "$DMG_STAGING/"
ln -s /Applications "$DMG_STAGING/Applications"

hdiutil create \
  -volname "$APP_NAME" \
  -srcfolder "$DMG_STAGING" \
  -ov \
  -format UDZO \
  "$DMG_PATH"

rm -rf "$DMG_STAGING"

echo "==> Done!"
echo "    App Bundle : $APP_DIR"
echo "    DMG Image  : $DMG_PATH"
ls -lh "$DMG_PATH"
