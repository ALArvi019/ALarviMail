#!/usr/bin/env bash
# Crea la AppImage a partir del binario ya compilado en modo release.
#
#   scripts/paquete-appimage.sh [binario] [versión]
#
# Deja dist/ALarviMail-VERSIÓN-x86_64.AppImage. Descarga appimagetool en
# ~/.cache si no está. Las bibliotecas del sistema (fontconfig, OpenSSL, X11,
# Wayland) no se incluyen: están en cualquier escritorio actual.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bin="${1:-$root/target/release/alarvimail}"
version="${2:-$(grep -m1 '^version' "$root/Cargo.toml" | cut -d'"' -f2)}"
app_id="io.github.alarvi019.ALarviMail"
tool="${APPIMAGETOOL:-$HOME/.cache/appimagetool-x86_64.AppImage}"
if [ ! -x "$tool" ]; then
  mkdir -p "$(dirname "$tool")"
  curl -fsSL -o "$tool" https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
  chmod +x "$tool"
fi
appdir="$(mktemp -d)/ALarviMail.AppDir"
trap 'rm -rf "$(dirname "$appdir")"' EXIT
install -Dm755 "$bin" "$appdir/usr/bin/alarvimail"
sed "s|^Exec=.*|Exec=alarvimail %U|" "$root/packaging/$app_id.desktop" > "$appdir/$app_id.desktop"
install -Dm644 "$appdir/$app_id.desktop" "$appdir/usr/share/applications/$app_id.desktop"
for size in "$root"/packaging/icons/hicolor/*/; do
  install -Dm644 "$size/apps/$app_id.png" "$appdir/usr/share/icons/hicolor/$(basename "$size")/apps/$app_id.png"
done
cp "$root/packaging/icons/hicolor/256x256/apps/$app_id.png" "$appdir/$app_id.png"
cat > "$appdir/AppRun" <<'RUN'
#!/bin/sh
here="$(dirname "$(readlink -f "$0")")"
exec "$here/usr/bin/alarvimail" "$@"
RUN
chmod 755 "$appdir/AppRun"
mkdir -p "$root/dist"
out="$root/dist/ALarviMail-$version-x86_64.AppImage"
ARCH=x86_64 "$tool" --appimage-extract-and-run "$appdir" "$out" >/dev/null 2>&1 || ARCH=x86_64 "$tool" "$appdir" "$out" >/dev/null
echo "$out"
