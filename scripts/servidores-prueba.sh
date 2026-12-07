#!/usr/bin/env bash
# Servidores de correo de prueba para los tests de integración:
# Dovecot (IMAP, puerto 31993) y GreenMail (SMTP, puerto 3465), usuario
# «prueba» y contraseña «clave». Con --parar los quita.
#
#   scripts/servidores-prueba.sh
#   ALARVIMAIL_TEST_IMAP=127.0.0.1:31993 ALARVIMAIL_TEST_SMTP=127.0.0.1:3465 \
#     ALARVIMAIL_TEST_PASSWORD=clave cargo test -- --ignored
set -euo pipefail
if [ "${1:-}" = "--parar" ]; then
  docker stop alarvimail-dovecot alarvimail-greenmail >/dev/null 2>&1 || true
  exit 0
fi
docker run -d --rm --name alarvimail-dovecot -e USER_PASSWORD=clave \
  -p 127.0.0.1:31993:31993 dovecot/dovecot:2.4.5 >/dev/null
docker run -d --rm --name alarvimail-greenmail \
  -e GREENMAIL_OPTS='-Dgreenmail.setup.test.smtps -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users=prueba:clave@localhost' \
  -p 127.0.0.1:3465:3465 greenmail/standalone:2.1.2 >/dev/null
echo "Esperando a los servidores..."
for _ in $(seq 30); do
  if (exec 3<>/dev/tcp/127.0.0.1/31993) 2>/dev/null && (exec 3<>/dev/tcp/127.0.0.1/3465) 2>/dev/null; then
    echo "Listos: IMAP en 127.0.0.1:31993 y SMTP en 127.0.0.1:3465."
    exit 0
  fi
  sleep 1
done
echo "Los servidores no han arrancado." >&2
exit 1
