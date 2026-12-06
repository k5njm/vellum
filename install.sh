#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

cargo build --release --locked

mkdir -p "$HOME/.local/bin"
mkdir -p "$HOME/.local/share/applications"
mkdir -p "$HOME/.local/share/icons/hicolor/scalable/apps"

install -m 755 target/release/vellum "$HOME/.local/bin/vellum"
install -m 644 assets/vellum.desktop "$HOME/.local/share/applications/vellum.desktop"
install -m 644 assets/vellum.svg "$HOME/.local/share/icons/hicolor/scalable/apps/vellum.svg"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$HOME/.local/share/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1 && [[ -f "$HOME/.local/share/icons/hicolor/index.theme" ]]; then
    gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" || true
fi

echo "Installed vellum -> $HOME/.local/bin/vellum"
echo "Launcher entry   -> $HOME/.local/share/applications/vellum.desktop"
