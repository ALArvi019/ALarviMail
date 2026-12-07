#!/bin/sh
# Compila en modo release e instala para el usuario actual (sin sudo).
set -e
cd "$(dirname "$0")/.."
cargo build --release
install -Dm755 target/release/alarvimail "$HOME/.local/bin/alarvimail"
install -Dm644 packaging/alarvimail.desktop "$HOME/.local/share/applications/alarvimail.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database "$HOME/.local/share/applications" || true
echo "ALarviMail instalado en $HOME/.local/bin/alarvimail"
