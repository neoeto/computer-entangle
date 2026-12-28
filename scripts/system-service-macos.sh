#!/bin/bash
set -euo pipefail

label="io.entangle.computer-entangle.service"
target="system/$label"
directory="/Library/ComputerEntangleService"
daemon="/Library/LaunchDaemons/$label.plist"
binary="$directory/entangle-service"

if [[ "$(id -u)" != "0" ]]; then
  echo "Run this command as an administrator with sudo." >&2
  exit 1
fi

stop_service() {
  if launchctl print "$target" >/dev/null 2>&1; then
    launchctl bootout "$target"
  fi
}

start_service() {
  if [[ ! -f "$daemon" ]]; then
    echo "Install the service first." >&2
    exit 1
  fi
  launchctl enable "$target"
  if ! launchctl print "$target" >/dev/null 2>&1; then
    launchctl bootstrap system "$daemon"
  fi
}

case "${1:-}" in
  install)
    script_dir="$(cd "$(dirname "$0")" && pwd)"
    source_binary="${3:-$script_dir/../MacOS/entangle-service}"
    if [[ ! -x "$source_binary" ]]; then
      echo "Service executable unavailable at: $source_binary" >&2
      exit 1
    fi
    if [[ -L "$directory" || -L "$directory/state" || -L "$binary" || -L "$daemon" ]]; then
      echo "Unexpected symbolic link at the service installation path." >&2
      exit 1
    fi

    stop_service
    install -d -o root -g wheel -m 0755 "$directory"
    install -d -o root -g wheel -m 0700 "$directory/state"
    install -o root -g wheel -m 0755 "$source_binary" "$binary"
    "$binary" init "${2:-Computer Entangle (system service)}"
    plist="$(mktemp /private/tmp/entangle-service.XXXXXX)"
    trap 'rm -f "$plist"' EXIT
    cat > "$plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$label</string>
  <key>ProgramArguments</key><array><string>$binary</string><string>run</string></array>
  <key>KeepAlive</key><true/>
  <key>StandardErrorPath</key><string>$directory/state/service.log</string>
  <key>StandardOutPath</key><string>$directory/state/service.log</string>
</dict>
</plist>
PLIST
    /usr/bin/plutil -lint "$plist"
    install -o root -g wheel -m 0644 "$plist" "$daemon"
    start_service
    ;;
  enable) start_service ;;
  disable)
    launchctl disable "$target"
    stop_service
    ;;
  uninstall)
    stop_service
    rm -f "$daemon"
    ;;
  allow|revoke) "$binary" "$1" "${2:?Specify the paired device public key.}" ;;
  list|info) "$binary" "$1" ;;
  *)
    echo "Usage: $0 install [name] [service-binary] | enable | disable | uninstall | allow <public-key> | revoke <public-key> | list | info" >&2
    exit 2
    ;;
esac
