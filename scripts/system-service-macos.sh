#!/bin/bash
set -euo pipefail

label="io.entangle.computer-entangle.service"
agent_aqua_label="io.entangle.computer-entangle.agent"
agent_login_label="io.entangle.computer-entangle.loginwindow"
target="system/$label"
directory="/Library/ComputerEntangleService"
daemon="/Library/LaunchDaemons/$label.plist"
agent_aqua="/Library/LaunchAgents/$agent_aqua_label.plist"
agent_login="/Library/LaunchAgents/$agent_login_label.plist"
binary="$directory/entangle-service"

if [[ "$(id -u)" != "0" ]]; then
  echo "Run this command as an administrator with sudo." >&2
  exit 1
fi

console_uid() {
  local user
  user="$(stat -f%Su /dev/console 2>/dev/null || true)"
  if [[ -n "$user" && "$user" != "root" && "$user" != "loginwindow" ]]; then
    id -u "$user" 2>/dev/null || true
  fi
}

stop_agents() {
  local uid
  uid="$(console_uid)"
  if [[ -n "$uid" ]]; then
    launchctl bootout "gui/$uid/$agent_aqua_label" >/dev/null 2>&1 || true
  fi
  launchctl bootout "loginwindow/$agent_login_label" >/dev/null 2>&1 || true
}

start_agents() {
  local uid
  uid="$(console_uid)"
  if [[ -n "$uid" && -f "$agent_aqua" ]]; then
    launchctl enable "gui/$uid/$agent_aqua_label" >/dev/null 2>&1 || true
    if ! launchctl print "gui/$uid/$agent_aqua_label" >/dev/null 2>&1; then
      launchctl bootstrap "gui/$uid" "$agent_aqua" >/dev/null 2>&1 || true
    fi
  fi
}

stop_service() {
  stop_agents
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
  start_agents
}

install_plist() {
  local dest="$1"
  local content="$2"
  local tmp
  tmp="$(mktemp /private/tmp/entangle-service.XXXXXX)"
  printf '%s\n' "$content" > "$tmp"
  /usr/bin/plutil -lint "$tmp"
  install -o root -g wheel -m 0644 "$tmp" "$dest"
  rm -f "$tmp"
}

case "${1:-}" in
  install)
    script_dir="$(cd "$(dirname "$0")" && pwd)"
    source_binary="${3:-$script_dir/../MacOS/entangle-service}"
    if [[ ! -x "$source_binary" ]]; then
      echo "Service executable unavailable at: $source_binary" >&2
      exit 1
    fi
    for p in "$directory" "$directory/state" "$binary" "$daemon" "$agent_aqua" "$agent_login"; do
      if [[ -L "$p" ]]; then
        echo "Unexpected symbolic link at the service installation path: $p" >&2
        exit 1
      fi
    done

    stop_service
    install -d -o root -g wheel -m 0755 "$directory"
    install -d -o root -g wheel -m 0700 "$directory/state"
    install -o root -g wheel -m 0755 "$source_binary" "$binary"
    "$binary" init "${2:-Computer Entangle (system service)}"

    install_plist "$daemon" "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
  <key>Label</key><string>$label</string>
  <key>ProgramArguments</key><array><string>$binary</string><string>run</string></array>
  <key>KeepAlive</key><true/>
  <key>StandardErrorPath</key><string>$directory/state/service.log</string>
  <key>StandardOutPath</key><string>$directory/state/service.log</string>
</dict>
</plist>"

    install_plist "$agent_aqua" "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
  <key>Label</key><string>$agent_aqua_label</string>
  <key>ProgramArguments</key><array><string>$binary</string><string>agent</string><string>--session</string><string>aqua</string></array>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
</dict>
</plist>"

    install_plist "$agent_login" "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
  <key>Label</key><string>$agent_login_label</string>
  <key>ProgramArguments</key><array><string>$binary</string><string>agent</string><string>--session</string><string>loginwindow</string></array>
  <key>LimitLoadToSessionType</key><string>LoginWindow</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
</dict>
</plist>"

    start_service
    ;;
  enable) start_service ;;
  disable)
    launchctl disable "$target"
    stop_service
    ;;
  uninstall)
    stop_service
    rm -f "$daemon" "$agent_aqua" "$agent_login"
    ;;
  allow|revoke) "$binary" "$1" "${2:?Specify the paired device public key.}" ;;
  list|info) "$binary" "$1" ;;
  wan|policy) shift; "$binary" "$@" ;;
  *)
    echo "Usage: $0 install [name] [service-binary] | enable | disable | uninstall | allow <public-key> | revoke <public-key> | list | info | wan <set <url> [token] [stun] | disable | status> | policy uac <enable|disable|status>" >&2
    exit 2
    ;;
esac
