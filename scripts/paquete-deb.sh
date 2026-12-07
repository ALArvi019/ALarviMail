#!/usr/bin/env bash
# Crea el paquete .deb a partir del binario ya compilado en modo release.
#
#   scripts/paquete-deb.sh [binario] [versión]
#
# Deja dist/alarvimail_VERSIÓN_amd64.deb. Instala el binario en /usr/bin, el
# lanzador, los iconos y el manejador de mailto:.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bin="${1:-$root/target/release/alarvimail}"
version="${2:-$(grep -m1 '^version' "$root/Cargo.toml" | cut -d'"' -f2)}"
app_id="io.github.alarvi019.ALarviMail"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

install -Dm755 "$bin" "$stage/usr/bin/alarvimail"
sed "s|^Exec=.*|Exec=/usr/bin/alarvimail %U|" "$root/packaging/$app_id.desktop" \
  | install -Dm644 /dev/stdin "$stage/usr/share/applications/$app_id.desktop"
for size in "$root"/packaging/icons/hicolor/*/; do
  install -Dm644 "$size/apps/$app_id.png" "$stage/usr/share/icons/hicolor/$(basename "$size")/apps/$app_id.png"
done
install -Dm644 "$root/LICENSE" "$stage/usr/share/doc/alarvimail/copyright"

size_kb=$(du -sk "$stage/usr" | cut -f1)
mkdir -p "$stage/DEBIAN"
cat > "$stage/DEBIAN/control" <<CONTROL
Package: alarvimail
Version: $version
Section: mail
Priority: optional
Architecture: amd64
Installed-Size: $size_kb
Depends: libc6 (>= 2.35), libfontconfig1, libssl3 | libssl3t64, libxkbcommon0, libxkbcommon-x11-0, libx11-6, libxcursor1, libxrandr2, libxi6
Recommends: libwayland-client0, libnotify-bin, kdialog | zenity, xdg-utils
Maintainer: ALArvi019 <5780489+ALArvi019@users.noreply.github.com>
Homepage: https://github.com/ALArvi019/ALarviMail
Description: Cliente de correo ligero con estilo Gmail
 Cliente de correo nativo para Linux escrito en Rust y Slint, con varias
 cuentas IMAP y SMTP, búsqueda instantánea, conversaciones y modo oscuro.
 Su prioridad es gastar la menor memoria posible.
CONTROL
cat > "$stage/DEBIAN/postinst" <<'POST'
#!/bin/sh
set -e
command -v update-desktop-database >/dev/null && update-desktop-database -q /usr/share/applications || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t /usr/share/icons/hicolor || true
POST
chmod 755 "$stage/DEBIAN/postinst"

mkdir -p "$root/dist"
out="$root/dist/alarvimail_${version}_amd64.deb"
dpkg-deb --root-owner-group --build "$stage" "$out" >/dev/null
echo "$out"
