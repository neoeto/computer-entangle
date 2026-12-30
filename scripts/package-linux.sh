#!/usr/bin/env bash
set -euo pipefail

# Build and package Computer Entangle for Linux (entangle-host CLI + entangle-app GUI).
# Produces:
#   - dist/Computer-Entangle-<version>-linux-<arch>.tar.gz
#   - dist/computer-entangle_<version>_<deb_arch>.deb (when dpkg-deb is installed)

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

VERSION="${VERSION:-$(awk -F'"' '/^version *= *"/ {print $2; exit}' Cargo.toml)}"
ARCH="$(uname -m)"
STAGE_NAME="Computer-Entangle-${VERSION}-linux-${ARCH}"
STAGE_DIR="dist/${STAGE_NAME}"

echo "Building Computer Entangle v${VERSION} for Linux (${ARCH})..."
cargo build --release -p entangle-core --bin entangle-host
cargo build --release -p entangle-app --bin entangle-app

rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR/bin" "$STAGE_DIR/systemd"

cp target/release/entangle-host "$STAGE_DIR/bin/entangle-host"
cp target/release/entangle-app "$STAGE_DIR/bin/entangle-app"
cp assets/icon.png "$STAGE_DIR/computer-entangle.png"
chmod +x "$STAGE_DIR/bin/entangle-host" "$STAGE_DIR/bin/entangle-app"

cat > "$STAGE_DIR/systemd/entangle-host.service" <<'EOF'
[Unit]
Description=Computer Entangle User Host Daemon
After=graphical-session.target network-online.target

[Service]
Type=simple
ExecStart=%h/.local/bin/entangle-host run
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
EOF

cat > "$STAGE_DIR/README-linux.txt" <<'EOF'
Computer Entangle for Linux
===========================

Binaries:
  - bin/entangle-host : Zero-GUI host daemon (works on X11, Wayland, and --headless servers)
  - bin/entangle-app  : Full desktop GUI (controller + host, D-Bus StatusNotifierItem tray)

Quick start (Host CLI):
  ./bin/entangle-host run
  ./bin/entangle-host run --headless   # Display-less servers (files + remote PTY)
  ./bin/entangle-host info

Optional systemd user daemon:
  install -Dm755 bin/entangle-host ~/.local/bin/entangle-host
  install -Dm644 systemd/entangle-host.service ~/.config/systemd/user/entangle-host.service
  systemctl --user daemon-reload
  systemctl --user enable --now entangle-host.service

Runtime dependencies (Ubuntu/Debian):
  sudo apt install libasound2t64 libpipewire-0.3-0 libxkbcommon0
EOF

mkdir -p dist
tar -C dist -czf "dist/${STAGE_NAME}.tar.gz" "${STAGE_NAME}"
echo "Created dist/${STAGE_NAME}.tar.gz"

if command -v dpkg-deb >/dev/null 2>&1; then
  case "$ARCH" in
    x86_64) DEB_ARCH="amd64" ;;
    aarch64|arm64) DEB_ARCH="arm64" ;;
    *) DEB_ARCH="$ARCH" ;;
  esac
  DEB_ROOT="dist/deb-${VERSION}-${DEB_ARCH}"
  rm -rf "$DEB_ROOT"
  mkdir -p \
    "$DEB_ROOT/DEBIAN" \
    "$DEB_ROOT/usr/bin" \
    "$DEB_ROOT/usr/share/applications" \
    "$DEB_ROOT/usr/share/icons/hicolor/256x256/apps" \
    "$DEB_ROOT/usr/lib/systemd/user"

  cp "$STAGE_DIR/bin/entangle-host" "$DEB_ROOT/usr/bin/entangle-host"
  cp "$STAGE_DIR/bin/entangle-app" "$DEB_ROOT/usr/bin/entangle-app"
  cp assets/icon-256.png "$DEB_ROOT/usr/share/icons/hicolor/256x256/apps/computer-entangle.png"
  sed 's|%h/.local/bin/entangle-host|/usr/bin/entangle-host|' \
    "$STAGE_DIR/systemd/entangle-host.service" \
    > "$DEB_ROOT/usr/lib/systemd/user/entangle-host.service"

  cat > "$DEB_ROOT/usr/share/applications/computer-entangle.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Computer Entangle
Comment=Low-latency remote desktop host and controller
Exec=/usr/bin/entangle-app
Icon=computer-entangle
Terminal=false
Categories=Network;RemoteAccess;
EOF

  cat > "$DEB_ROOT/DEBIAN/control" <<EOF
Package: computer-entangle
Version: ${VERSION}
Section: net
Priority: optional
Architecture: ${DEB_ARCH}
Maintainer: Computer Entangle Contributors
Depends: libc6, libxkbcommon0, libasound2 | libasound2t64, libpipewire-0.3-0
Description: Pure-Rust low-latency remote desktop host and controller
 Includes entangle-host (zero-GUI host daemon for X11/Wayland/headless)
 and entangle-app (full desktop GUI).
EOF

  dpkg-deb --build "$DEB_ROOT" "dist/computer-entangle_${VERSION}_${DEB_ARCH}.deb"
  rm -rf "$DEB_ROOT"
  echo "Created dist/computer-entangle_${VERSION}_${DEB_ARCH}.deb"
fi
