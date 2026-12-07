#!/usr/bin/env bash
# Instala ALarviMail para el usuario actual, sin permisos de administrador.
#
#   packaging/install.sh               compila e instala en ~/.local
#   packaging/install.sh --uninstall   retira lo instalado
#   PREFIX=/otra/ruta packaging/install.sh
#   ALARVIMAIL_MAILTO=1 packaging/install.sh   además abre los mailto: con ALarviMail
#
# Copia el binario, la entrada del menú de aplicaciones y el icono. No toca la
# configuración ni el correo guardado en ~/.config y ~/.local/share/alarvimail.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
prefix="${PREFIX:-$HOME/.local}"
app_id="io.github.alarvi019.ALarviMail"

bin="$prefix/bin/alarvimail"
apps="$prefix/share/applications"
desktop="$apps/$app_id.desktop"
icons="$prefix/share/icons/hicolor"

refresh_caches() {
  command -v update-desktop-database >/dev/null && update-desktop-database "$apps" 2>/dev/null || true
  command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$icons" 2>/dev/null || true
  # KDE guarda los iconos ya pintados: sin esto seguiría mostrando el anterior.
  rm -f "$HOME/.cache/icon-cache.kcache"
  command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1 || true
  command -v kbuildsycoca5 >/dev/null && kbuildsycoca5 >/dev/null 2>&1 || true
}

if [ "${1:-}" = "--uninstall" ]; then
  rm -f "$bin" "$desktop" "$apps/alarvimail.desktop"
  rm -f "$icons"/*/apps/"$app_id".png
  refresh_caches
  echo "ALarviMail desinstalado de $prefix."
  echo "Tu configuración y la caché de correo siguen en ~/.config/alarvimail y ~/.local/share/alarvimail."
  exit 0
fi

echo "Compilando en modo release..."
(cd "$root" && cargo build --release)

# Sin sobrescribir en el sitio: si la aplicación está abierta, cambiarle el
# binario por debajo la tumbaría.
install -d "$(dirname "$bin")"
cp --remove-destination "$root/target/release/alarvimail" "$bin"
chmod 755 "$bin"

for size in "$root"/packaging/icons/hicolor/*/; do
  install -Dm644 "$size/apps/$app_id.png" "$icons/$(basename "$size")/apps/$app_id.png"
done

install -d "$apps"
# Lanzador de versiones anteriores, con otro nombre.
rm -f "$apps/alarvimail.desktop"
# Ruta absoluta: el lanzador del escritorio puede no tener ~/.local/bin en el PATH.
sed "s|^Exec=.*|Exec=$bin %U|" "$root/packaging/$app_id.desktop" > "$desktop"

refresh_caches
# Abrir los enlaces mailto: con ALarviMail si no hay otro programa elegido, o
# siempre con ALARVIMAIL_MAILTO=1.
if command -v xdg-mime >/dev/null; then
  current="$(xdg-mime query default x-scheme-handler/mailto 2>/dev/null || true)"
  if [ -z "$current" ] || [ "${ALARVIMAIL_MAILTO:-0}" = "1" ]; then
    xdg-mime default "$app_id.desktop" x-scheme-handler/mailto
    echo "Los enlaces mailto: se abren con ALarviMail."
  elif [ "$current" != "$app_id.desktop" ]; then
    echo "Los enlaces mailto: los abre $current. Para usar ALarviMail: ALARVIMAIL_MAILTO=1 $0"
  fi
fi
echo "ALarviMail instalado en $bin."
case ":$PATH:" in
  *":$(dirname "$bin"):"*) ;;
  *) echo "Aviso: $(dirname "$bin") no está en tu PATH. El menú de aplicaciones funciona igual." ;;
esac
