# ALarviMail

Cliente de correo nativo para Linux escrito en Rust. Se parece a Gmail, admite varias cuentas y su prioridad número uno es gastar la menor cantidad de memoria posible.

![ALarviMail en modo claro](docs/claro.png)

## Por qué

Los clientes de correo de escritorio actuales suelen ser una página web dentro de Electron: arrancan lentos, consumen cientos de megas de RAM y traen funciones que casi nadie usa. ALarviMail hace lo justo y lo hace con muy pocos recursos:

* Interfaz nativa con [Slint](https://slint.dev) y renderizado por software, sin navegador embebido ni contexto de GPU.
* Un hilo por cuenta con una sola conexión IMAP. Sin runtime asíncrono.
* Caché local en SQLite con la memoria limitada a unos 2 MB por conexión. La lista es virtual: solo existen en memoria las filas que se ven.
* Los correos HTML se ven con su diseño, sin navegador embebido: litehtml los maqueta y los pinta en una imagen en un hilo aparte. Un botón cambia a la vista de texto, que se puede seleccionar y traducir.
* Los diálogos de archivos y las notificaciones usan las herramientas del escritorio (`kdialog`, `zenity`, `notify-send`), sin cargar otro toolkit.

Medido en un portátil con KDE en X11, versión release: unos 30 MB de RSS en total, de los que unos 5 MB son memoria propia de la aplicación. El resto son bibliotecas compartidas del sistema.

## Funciones

* Varias cuentas IMAP y SMTP, con vista unificada «Todas las cuentas» o por cuenta.
* Gmail con contraseña de aplicación o con OAuth2 (XOAUTH2) usando tu propio cliente de Google Cloud.
* Modo claro, oscuro o el del sistema.
* Buscador instantáneo sobre la caché local (SQLite FTS5, sin distinguir tildes) con los operadores de Gmail, y botón de filtros con los más usados. Al pulsar Intro, la misma búsqueda va al servidor.
* Filtro de no leídos. La sincronización trae siempre todos los no leídos, aunque sean antiguos.
* Correos HTML con su diseño (colores, tablas, botones e imágenes al pedirlas) y enlaces que se pueden pulsar. La vista de texto conserva negrita, cursiva, colores y enlaces. En Gmail, un botón abre el mensaje en su web.
* Redactar en una ventana aparte, que se puede mover mientras consultas otros correos. Cc, Cco, adjuntos (también arrastrándolos a la ventana) y sugerencias de direcciones de quien te escribe y de a quien escribes.
* Listas de destinatarios con nombre, por ejemplo una por cliente, que añaden de una vez Para y Cc.
* Cuenta atrás antes de enviar, de 15 segundos por defecto, para poder cancelar.
* Firma HTML por cuenta, plegada al redactar y que se puede quitar.
* Asistente de IA opcional: traducir el mensaje, redactar a partir de unas indicaciones y revisar ortografía y redacción. Usa el comando que configures.
* Selección múltiple con Ctrl y Mayús, y acciones en lote: archivar, eliminar, marcar como leído o no leído.
* Punto de estado de la sincronización, que parpadea mientras sincroniza y muestra la hora de la última.
* Adjuntos: se descargan bajo demanda y se guardan donde elijas.
* Avisos de correo nuevo en el escritorio.
* Ventana sin barra del sistema, con sus botones integrados, y atajos de teclado al estilo Gmail.

![ALarviMail en modo oscuro](docs/oscuro.png)

## Atajos de teclado

| Tecla | Acción |
| --- | --- |
| `j` / `k` o flechas | Siguiente o anterior |
| `c` | Redactar |
| `/` | Buscar |
| `r` | Responder |
| `a` | Responder a todos |
| `f` | Reenviar |
| `e` | Archivar |
| `#` o `Supr` | Eliminar |
| `s` | Destacar |
| `u` | Marcar como no leído |
| `!` | Spam |
| `Esc` | Cerrar diálogo, quitar la selección o limpiar la búsqueda |
| Ctrl + clic | Marcar o desmarcar un correo |
| Mayús + clic | Marcar un tramo de correos |
| `?` | Ayuda de atajos |

## Búsqueda

Lo que escribes se busca al momento en la caché local. Con Intro se pregunta también al servidor, y en Gmail con su misma sintaxis. En local se entienden estos operadores:

| Operador | Ejemplo |
| --- | --- |
| Remitente, destinatario, copia | `from:ana`, `to:luis@example.com`, `cc:equipo` |
| Asunto y nombre de adjunto | `subject:factura`, `filename:pdf` |
| Con adjuntos, leídos, destacados | `has:attachment`, `is:unread`, `is:read`, `is:starred` |
| Carpeta o etiqueta | `in:inbox`, `in:sent`, `in:trash`, `in:spam`, `in:anywhere`, `label:clientes` |
| Fechas | `after:2026/01/31`, `before:2026/03/01`, `newer_than:7d`, `older_than:1y` |
| Excluir una palabra | `-borrador` |

Con una caché de 50 000 mensajes, una búsqueda tarda unos 5 ms y la memoria apenas cambia: SQLite trabaja desde disco y solo se cargan las filas que se ven.

## Instalación

### Paquetes

En la página de [versiones](https://github.com/ALArvi019/ALarviMail/releases) hay un `.deb` (Debian, Ubuntu y derivadas), una AppImage para cualquier distribución y el binario suelto. Se generan solos al publicar una versión.

```sh
sudo apt install ./alarvimail_*_amd64.deb
# o
chmod +x ALarviMail-*-x86_64.AppImage && ./ALarviMail-*-x86_64.AppImage
```

### Desde el código

Necesitas Rust estable reciente (1.95 o superior) y las cabeceras de fontconfig:

```sh
# Debian, Ubuntu
sudo apt install build-essential pkg-config libfontconfig-dev
# Fedora
sudo dnf install gcc pkgconf fontconfig-devel
# Arch
sudo pacman -S base-devel fontconfig
```

Después:

```sh
git clone https://github.com/ALArvi019/ALarviMail.git
cd ALarviMail
./packaging/install.sh
```

El script compila en modo release, deja el binario en `~/.local/bin/alarvimail` y añade el lanzador con su icono al menú de aplicaciones. El lanzador lleva la ruta completa, así que funciona aunque `~/.local/bin` no esté en el PATH del escritorio. Para quitarlo todo, `./packaging/install.sh --uninstall` (la configuración y la caché se quedan).

### X11 y Wayland

Funciona en los dos. En Wayland se ha probado en una sesión de KWin: la ventana sin marco se mueve y redimensiona desde la propia app, y el identificador `io.github.alarvi019.ALarviMail` coincide con el del lanzador para que el escritorio le ponga su icono. Lo único que todavía no se puede hacer en Wayland es arrastrar ficheros sobre la ventana de redactar, porque la biblioteca de ventanas aún no lo ofrece ahí. El botón de adjuntar funciona igual.

## Añadir una cuenta

Pulsa `+` en la barra lateral. Al escribir el correo se rellenan solos los servidores de Gmail, Outlook, Yahoo e iCloud.

### Gmail o Google Workspace

Hay dos formas:

1. **Contraseña de aplicación.** Con la verificación en dos pasos activa, crea una en <https://myaccount.google.com/apppasswords> y pégala como contraseña. En Google Workspace tiene que permitirlo el administrador.
2. **OAuth2.** En [Google Cloud Console](https://console.cloud.google.com/apis/credentials) crea un proyecto, activa la Gmail API, configura la pantalla de consentimiento y crea un cliente OAuth de tipo «Aplicación de escritorio». Copia el ID y el secreto en el formulario y pulsa «Autorizar con Google». Se abre el navegador, y al aceptar la cuenta queda lista. El permiso que se pide es `https://mail.google.com/`, el único que sirve para IMAP y SMTP.

## Dónde se guarda cada cosa

Nada de esto va al repositorio:

| Qué | Dónde |
| --- | --- |
| Configuración, firmas, listas de destinatarios e IA | `~/.config/alarvimail/config.toml` (permisos 0600) |
| Contraseñas, tokens y secreto OAuth | Llavero del sistema (KWallet o GNOME Keyring, vía Secret Service). Si no hay llavero, `~/.local/share/alarvimail/secrets.toml` con permisos 0600 |
| Caché de correo | `~/.local/share/alarvimail/cache.sqlite3` |

Ejemplo de `config.toml`:

```toml
theme = "system"        # system, light o dark
poll_minutes = 2        # cada cuánto se comprueba el correo nuevo
initial_messages = 300  # mensajes por carpeta en la primera sincronización
notifications = true

[[accounts]]
id = "trabajo"
name = "Nombre Apellido"
email = "nombre@example.com"
imap_host = "imap.gmail.com"
imap_port = 993
smtp_host = "smtp.gmail.com"
smtp_port = 587
smtp_security = "starttls"   # starttls o tls
auth = "password"            # password u oauth_google
signature_html = "--<br>Nombre Apellido"
color = "#1a73e8"

# Listas de destinatarios: aparecen al redactar en «Listas».
[[recipient_lists]]
name = "Cliente Ejemplo"
to = "Ana <ana@example.com>, luis@example.com"
cc = "equipo@example.com"
```

Otras opciones:

```toml
send_delay = 15          # segundos de espera antes de enviar, 0 para enviar al momento
translate_to = "español" # idioma al que se traduce

# IA opcional. El comando recibe la petición completa por la entrada estándar y
# devuelve el texto por la salida. Se ejecuta con ~/.local/bin y ~/bin en el
# PATH, aunque la app se abra desde el menú. Sirve cualquier herramienta de línea de
# comandos que haga eso con el modelo que prefieras.
ai_command = "mi-ia --modelo barato"
ai_style = "Tono cordial y frases cortas."   # indicaciones que la IA respeta al redactar y revisar
```

Las listas y las indicaciones de la IA también se editan desde Ajustes.

## Desarrollo

```sh
cargo run -- --offline   # abre la interfaz con la caché, sin conectar
cargo test
./scripts/medir-ram.sh target/debug/alarvimail 25   # memoria con 5000 mensajes de prueba

# Tests de integración contra Dovecot (IMAP) y GreenMail (SMTP) en Docker
./scripts/servidores-prueba.sh
ALARVIMAIL_TEST_IMAP=127.0.0.1:31993 ALARVIMAIL_TEST_SMTP=127.0.0.1:3465 \
  ALARVIMAIL_TEST_PASSWORD=clave cargo test -- --ignored
./scripts/servidores-prueba.sh --parar

# Paquetes a partir del binario de release (quedan en dist/)
./scripts/paquete-deb.sh
./scripts/paquete-appimage.sh
```

La integración continua compila, pasa los tests y clippy, y mide la memoria en cada cambio: si la memoria propia pasa del límite, falla.

Estructura:

* `src/main.rs`: estado de la interfaz y conexión con los hilos de las cuentas.
* `src/worker.rs`: hilo por cuenta, IMAP, SMTP y sincronización incremental por UID.
* `src/store.rs`: caché SQLite y búsqueda FTS5.
* `src/mail.rs`: lectura de mensajes y construcción de los salientes.
* `src/rich.rs`: HTML y texto plano a texto con estilos para mostrarlos.
* `src/plugins.rs`: complementos externos que añaden botones al mensaje abierto (ver `docs/COMPLEMENTOS.md`).
* `src/htmlview.rs`: hilo que pinta los correos HTML con su diseño y resuelve los clics en enlaces.
* `src/oauth.rs`: OAuth2 de Google con PKCE y redirección local.
* `ui/`: interfaz en Slint. `compose.slint` es la ventana de redactar.

La hoja de ruta está en las [issues](https://github.com/ALArvi019/ALarviMail/issues).

## Licencia

GPL 3.0 o posterior. Los iconos son trazados de Material Icons (Apache 2.0).
