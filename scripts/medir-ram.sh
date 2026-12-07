#!/usr/bin/env bash
# Mide la memoria de ALarviMail con una caché de prueba de 5000 mensajes.
#
#   scripts/medir-ram.sh [binario] [límite en MB de memoria propia]
#
# Arranca la app sin conexión en una pantalla virtual (xvfb-run), abre un
# mensaje y lee /proc/PID/smaps_rollup. Falla si la memoria propia (Anonymous)
# pasa del límite. Todo va a una carpeta temporal: no toca tu configuración.
set -euo pipefail
bin="${1:-target/release/alarvimail}"
limit_mb="${2:-30}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
export XDG_CONFIG_HOME="$tmp/cfg" XDG_DATA_HOME="$tmp/data" XDG_RUNTIME_DIR="$tmp/run"
mkdir -p "$XDG_CONFIG_HOME/alarvimail" "$XDG_DATA_HOME" "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"
cat > "$XDG_CONFIG_HOME/alarvimail/config.toml" <<'TOML'
theme = "light"
[[accounts]]
id = "prueba"
name = "Prueba"
email = "prueba@example.com"
imap_host = "imap.example.com"
imap_port = 993
smtp_host = "smtp.example.com"
smtp_port = 587
TOML

run() {
  xvfb-run -a -s "-screen 0 1400x900x24" sh -c "
    '$bin' --offline >/dev/null 2>&1 & pid=\$!
    sleep ${1}
    awk '/^Rss|^Anonymous/{print \$1, \$2}' /proc/\$pid/smaps_rollup > '$tmp/mem'
    kill \$pid"
}

# Primera vez: crea la caché vacía. Después se llena con mensajes de prueba.
run 3
python3 - "$XDG_DATA_HOME/alarvimail/cache.sqlite3" <<'PY'
import random, sqlite3, sys
c = sqlite3.connect(sys.argv[1])
c.execute("INSERT OR IGNORE INTO folders(account, name, role) VALUES ('prueba', 'INBOX', 'inbox')")
words = "informe presupuesto reunión factura proyecto cliente servidor entrega revisión semana".split()
random.seed(1)
rows = []
for i in range(5000):
    body = " ".join(random.choices(words, k=150))
    rows.append(("prueba", "INBOX", i + 1, f"<m{i}@example.com>", "Remitente", "r@example.com", "prueba@example.com",
                 " ".join(random.choices(words, k=5)), body[:140], 1765000000 - i * 600, i % 7 != 0, body if i % 2 else None))
c.executemany("INSERT INTO messages(account, folder, uid, message_id, from_name, from_addr, to_addrs, subject, snippet, date, seen, body_text) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)", rows)
c.commit()
PY
run 5
rss=$(awk '/^Rss/{print int($2/1024)}' "$tmp/mem")
anon=$(awk '/^Anonymous/{print int($2/1024)}' "$tmp/mem")
echo "Memoria con 5000 mensajes: ${rss} MB en total, ${anon} MB propia (límite ${limit_mb} MB)."
if [ "$anon" -gt "$limit_mb" ]; then
  echo "La memoria propia pasa del límite." >&2
  exit 1
fi
