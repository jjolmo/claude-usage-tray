#!/usr/bin/env bash
# Builds and installs the native Linux tray. The Python app in this folder
# stays for the settings dialog and for macOS/Windows.
set -euo pipefail
cd "$(dirname "$0")"
REPO="$PWD"
[ -x .venv/bin/python ] || { python3 -m venv .venv && .venv/bin/pip install -q -r requirements.txt; }
# BoringSSL's bindings need the C headers that ship with GCC.
GI=$(ls -d /usr/lib/gcc/x86_64-linux-gnu/*/include 2>/dev/null | tail -1 || true)
(cd native && BINDGEN_EXTRA_CLANG_ARGS="${GI:+-I$GI}" cargo build --release)
BIN="$HOME/.local/bin"
mkdir -p "$BIN" "$HOME/.config/autostart"
pkill -x claude-usage-tr 2>/dev/null || true
pkill -f "$REPO/claude_tray.py" 2>/dev/null || true
install -m755 native/target/release/claude-usage-tray "$BIN/claude-usage-tray"
printf '#!/bin/sh\nexec "%s/run.sh" --settings\n' "$REPO" > "$BIN/claude-usage-tray-settings"
chmod 755 "$BIN/claude-usage-tray-settings"
cat > "$HOME/.config/autostart/claude-usage-tray.desktop" <<DESK
[Desktop Entry]
Type=Application
Name=Claude Usage Tray
Exec=$BIN/claude-usage-tray
Icon=$REPO/assets/icon.png
Terminal=false
X-GNOME-Autostart-enabled=true
DESK
setsid "$BIN/claude-usage-tray" >/dev/null 2>&1 < /dev/null &
echo "Installed $BIN/claude-usage-tray"
