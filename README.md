# ALarviMail

Cliente de correo nativo para Linux escrito en Rust. Se parece a Gmail, admite varias cuentas y su prioridad número uno es gastar la menor cantidad de memoria posible.

![ALarviMail en modo claro](docs/claro.png)

## Por qué

Los clientes de correo de escritorio actuales suelen ser una página web dentro de Electron: arrancan lentos, consumen cientos de megas de RAM y traen funciones que casi nadie usa. ALarviMail hace lo justo y lo hace con muy pocos recursos:

* Interfaz nativa con [Slint](https://slint.dev) y renderizado por software, sin navegador embebido ni contexto de GPU.
* Un hilo por cuenta con una sola conexión IMAP. Sin runtime asíncrono.
* Caché local en SQLite con la memoria limitada a unos 2 MB por conexión. La lista es virtual: solo existen en memoria las filas que se ven.
* Los correos HTML se muestran como texto legible. Si hace falta verlos tal cual, un botón los abre en el navegador.
* Los diálogos de archivos y las notificaciones usan las herramientas del escritorio (`kdialog`, `zenity`, `notify-send`), sin cargar otro toolkit.

Medido en un portátil con KDE en X11, versión release: unos 30 MB de RSS en total, de los que unos 5 MB son memoria propia de la aplicación. El resto son bibliotecas compartidas del sistema.

## Funciones

* Varias cuentas IMAP y SMTP, con vista unificada «Todas las cuentas» o por cuenta.
* Gmail con contraseña de aplicación o con OAuth2 (XOAUTH2) usando tu propio cliente de Google Cloud.
* Modo claro, oscuro o el del sistema.
* Buscador instantáneo sobre la caché local (SQLite FTS5, sin distinguir tildes) y, al pulsar Intro, búsqueda en el servidor (en Gmail con su misma sintaxis, `from:`, `has:attachment`...).
* Filtro de no leídos. La sincronización trae siempre todos los no leídos, aunque sean antiguos.
* Firma HTML por cuenta, que se puede quitar al redactar.
* Redactar, responder, responder a todos y reenviar, con Cc, Cco, adjuntos y autocompletado de direcciones.
* Archivar, eliminar, marcar como spam, destacar y marcar como no leído.
* Adjuntos: se descargan bajo demanda y se guardan donde elijas.
* Avisos de correo nuevo en el escritorio.
* Atajos de teclado al estilo Gmail.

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
| `Esc` | Cerrar diálogo o limpiar búsqueda |

## Instalación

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

El script compila en modo release y deja el binario en `~/.local/bin/alarvimail` y el lanzador en el menú de aplicaciones.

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
| Configuración y firmas | `~/.config/alarvimail/config.toml` (permisos 0600) |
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
```

## Desarrollo

```sh
cargo run -- --offline   # abre la interfaz con la caché, sin conectar
cargo test
```

Estructura:

* `src/main.rs`: estado de la interfaz y conexión con los hilos de las cuentas.
* `src/worker.rs`: hilo por cuenta, IMAP, SMTP y sincronización incremental por UID.
* `src/store.rs`: caché SQLite y búsqueda FTS5.
* `src/mail.rs`: lectura de mensajes y construcción de los salientes.
* `src/oauth.rs`: OAuth2 de Google con PKCE y redirección local.
* `ui/`: interfaz en Slint.

La hoja de ruta está en las [issues](https://github.com/ALArvi019/ALarviMail/issues).

## Licencia

GPL 3.0 o posterior. Los iconos son trazados de Material Icons (Apache 2.0).
