#!/usr/bin/env bash
# Install Voicer for the current user (no sudo): binary, menu entry, icon.
# Uninstall: packaging/install.sh --uninstall
set -euo pipefail
cd "$(dirname "$0")/.."

BIN_DIR="$HOME/.local/bin"
APP_DIR="$HOME/.local/share/applications"
ICON_DIR="$HOME/.local/share/icons/hicolor/scalable/apps"

if [[ "${1:-}" == "--uninstall" ]]; then
    rm -f "$BIN_DIR/voicer" "$APP_DIR/voicer.desktop" "$ICON_DIR/voicer.svg"
    update-desktop-database -q "$APP_DIR" 2>/dev/null || true
    echo "Voicer removed. Your recordings are kept in ~/.local/share/voicer."
    exit 0
fi

timeout 1800 cargo build --release -p voicer
mkdir -p "$BIN_DIR" "$APP_DIR" "$ICON_DIR"
install -m 755 target/release/voicer "$BIN_DIR/voicer.new"
strip "$BIN_DIR/voicer.new"
mv "$BIN_DIR/voicer.new" "$BIN_DIR/voicer"          # atomic replace, safe while running
install -m 644 packaging/voicer.svg "$ICON_DIR/voicer.svg"
sed "s|@BIN@|$BIN_DIR/voicer|" packaging/voicer.desktop > "$APP_DIR/voicer.desktop"
chmod 644 "$APP_DIR/voicer.desktop"
update-desktop-database -q "$APP_DIR" 2>/dev/null || true
gtk-update-icon-cache -q -t "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
echo "Voicer installed: $(du -h "$BIN_DIR/voicer" | cut -f1) at $BIN_DIR/voicer"
