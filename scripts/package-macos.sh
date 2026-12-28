#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

APP_NAME="Computer Entangle"
BUNDLE_ID="io.entangle.computer-entangle"
BIN_NAME="entangle-app"
SERVICE_BIN_NAME="entangle-service"
RAW_VERSION="${VERSION:-$(awk -F'"' '/^version =/{print $2; exit}' Cargo.toml)}"
VERSION="${RAW_VERSION#v}"
TARGET_ARCH="${TARGET_ARCH:-$(uname -m)}"
CODESIGN_IDENTITY="${CODESIGN_IDENTITY:--}"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"

DIST_DIR="$ROOT_DIR/dist"
APP_DIR="$DIST_DIR/${APP_NAME}.app"
DMG_STAGING="$DIST_DIR/dmg-staging"
DMG_NAME="Computer-Entangle-${VERSION}-macos-${TARGET_ARCH}.dmg"
DMG_PATH="$DIST_DIR/${DMG_NAME}"

build_target() {
  local rust_target="$1"
  echo "==> Building ${APP_NAME} v${VERSION} (${rust_target}, macOS >= ${MACOSX_DEPLOYMENT_TARGET}) in release mode..."
  if [[ "${OFFLINE:-0}" == "1" ]]; then
    cargo build -p entangle-app -p entangle-core --release --target "$rust_target" --offline
  else
    cargo build -p entangle-app -p entangle-core --release --target "$rust_target"
  fi
}

BIN_PATH=""
case "$TARGET_ARCH" in
  arm64|aarch64)
    TARGET_ARCH="arm64"
    DMG_NAME="Computer-Entangle-${VERSION}-macos-${TARGET_ARCH}.dmg"
    DMG_PATH="$DIST_DIR/${DMG_NAME}"
    build_target "aarch64-apple-darwin"
    BIN_PATH="target/aarch64-apple-darwin/release/${BIN_NAME}"
    ;;
  x86_64|amd64|intel)
    TARGET_ARCH="x86_64"
    DMG_NAME="Computer-Entangle-${VERSION}-macos-${TARGET_ARCH}.dmg"
    DMG_PATH="$DIST_DIR/${DMG_NAME}"
    build_target "x86_64-apple-darwin"
    BIN_PATH="target/x86_64-apple-darwin/release/${BIN_NAME}"
    ;;
  universal)
    build_target "aarch64-apple-darwin"
    build_target "x86_64-apple-darwin"
    mkdir -p "$DIST_DIR"
    BIN_PATH="$DIST_DIR/${BIN_NAME}-universal"
    lipo -create \
      "target/aarch64-apple-darwin/release/${BIN_NAME}" \
      "target/x86_64-apple-darwin/release/${BIN_NAME}" \
      -output "$BIN_PATH"
    ;;
  *)
    echo "Unsupported TARGET_ARCH: ${TARGET_ARCH} (expected arm64, x86_64, or universal)" >&2
    exit 1
    ;;
esac

echo "==> Assembling macOS .app bundle (${TARGET_ARCH})..."
rm -rf "$APP_DIR" "$DMG_STAGING" "$DMG_PATH"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$BIN_PATH" "$APP_DIR/Contents/MacOS/${BIN_NAME}"
chmod +x "$APP_DIR/Contents/MacOS/${BIN_NAME}"
if [[ "$TARGET_ARCH" == "universal" ]]; then
  lipo -create \
    "target/aarch64-apple-darwin/release/${SERVICE_BIN_NAME}" \
    "target/x86_64-apple-darwin/release/${SERVICE_BIN_NAME}" \
    -output "$APP_DIR/Contents/MacOS/${SERVICE_BIN_NAME}"
  rm -f "$BIN_PATH"
else
  cp "$(dirname "$BIN_PATH")/${SERVICE_BIN_NAME}" "$APP_DIR/Contents/MacOS/${SERVICE_BIN_NAME}"
fi
chmod +x "$APP_DIR/Contents/MacOS/${SERVICE_BIN_NAME}"
install -m 0755 scripts/system-service-macos.sh "$APP_DIR/Contents/Resources/system-service-macos.sh"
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
  <string>${MACOSX_DEPLOYMENT_TARGET}</string>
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
if [[ "$CODESIGN_IDENTITY" == "-" ]]; then
  codesign --force --deep --sign "-" "$APP_DIR"
elif [[ -n "${CODESIGN_KEYCHAIN:-}" ]]; then
  codesign --force --deep --timestamp=none --keychain "$CODESIGN_KEYCHAIN" --sign "$CODESIGN_IDENTITY" "$APP_DIR"
else
  codesign --force --deep --timestamp=none --sign "$CODESIGN_IDENTITY" "$APP_DIR"
fi
codesign -dvv "$APP_DIR" 2>&1 | grep -E "Identifier=|Authority=|Signature=|TeamIdentifier=" || true
codesign -d -r - "$APP_DIR" 2>&1 || true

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
