//! Configuración local en ~/.config/alarvimail/config.toml.
//! Aquí no se guarda ninguna contraseña ni token: eso va al llavero (ver secrets.rs).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AuthKind {
    /// Contraseña normal o contraseña de aplicación.
    #[default]
    Password,
    /// OAuth2 de Google (XOAUTH2) con un cliente propio del usuario.
    OauthGoogle,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SmtpSecurity {
    #[default]
    Starttls,
    Tls,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub email: String,
    pub imap_host: String,
    #[serde(default = "default_imap_port")]
    pub imap_port: u16,
    pub smtp_host: String,
    #[serde(default = "default_smtp_port")]
    pub smtp_port: u16,
    #[serde(default)]
    pub smtp_security: SmtpSecurity,
    #[serde(default)]
    pub auth: AuthKind,
    /// Usuario IMAP/SMTP si no coincide con el correo.
    #[serde(default)]
    pub username: Option<String>,
    /// Firma en HTML. Vacía si no hay firma.
    #[serde(default)]
    pub signature_html: String,
    /// Color del punto de la cuenta, en hexadecimal.
    #[serde(default = "default_color")]
    pub color: String,
    /// Guardar copia en Enviados por IMAP (Gmail ya lo hace solo).
    #[serde(default)]
    pub save_sent_copy: bool,
    /// Otras direcciones desde las que se puede enviar con esta cuenta,
    /// `Nombre <dir>` o solo la dirección. En Gmail tienen que estar dadas de
    /// alta en «Enviar como».
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

impl Account {
    pub fn login(&self) -> &str {
        self.username.as_deref().filter(|u| !u.is_empty()).unwrap_or(&self.email)
    }
    pub fn is_gmail(&self) -> bool {
        self.imap_host.ends_with("gmail.com") || self.imap_host.ends_with("googlemail.com")
    }
}

fn default_imap_port() -> u16 {
    993
}
fn default_smtp_port() -> u16 {
    587
}
fn default_color() -> String {
    "#1a73e8".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GoogleOauth {
    pub client_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// "system", "light" o "dark".
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Minutos entre comprobaciones de correo nuevo.
    #[serde(default = "default_poll")]
    pub poll_minutes: u64,
    /// Cuántos mensajes por carpeta se traen en la primera sincronización.
    #[serde(default = "default_initial")]
    pub initial_messages: u32,
    #[serde(default)]
    pub notifications: bool,
    #[serde(default)]
    pub google_oauth: Option<GoogleOauth>,
    /// Comando de IA: recibe la petición completa por la entrada estándar y
    /// devuelve la respuesta por la salida. Se usa para traducir, redactar y
    /// revisar. Sin él no aparecen esos botones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_command: Option<String>,
    /// Indicaciones de estilo que la IA respeta al redactar y revisar.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ai_style: String,
    /// Idioma de la interfaz: "system", "es" o "en".
    #[serde(default = "default_language")]
    pub language: String,
    /// Idioma al que se traduce.
    #[serde(default = "default_translate_to")]
    pub translate_to: String,
    /// Icono en la bandeja del sistema. Con él, cerrar la ventana la deja en
    /// segundo plano y siguen llegando los avisos.
    #[serde(default)]
    pub tray: bool,
    /// Escala de la interfaz (1.0 normal, 1.25, 1.5...). Sin ella se usa la del sistema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f32>,
    /// Tamaño de la interfaz respecto al del sistema, en %: -50 a +100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom: Option<i32>,
    /// Panel de lectura al lado de la lista; si no, el mensaje ocupa su sitio.
    #[serde(default = "default_true")]
    pub reading_pane: bool,
    /// Carpeta con la que se abre la aplicación, por su papel: «all» (Todos,
    /// en Gmail), «inbox», «flagged»… Si ninguna cuenta la tiene, la bandeja de entrada.
    #[serde(default = "default_start_view")]
    pub start_view: String,
    /// Agrupar la lista por conversaciones.
    #[serde(default = "default_true")]
    pub conversations: bool,
    /// Cuerpo del correo sobre fondo blanco aunque el tema sea oscuro, como
    /// lo pinta Gmail: los correos HTML están pensados para eso.
    #[serde(default)]
    pub light_body: bool,
    /// Correos HTML con su diseño, pintados como en el navegador. Si no, como texto.
    #[serde(default = "default_true")]
    pub html_view: bool,
    /// Remitentes cuyas imágenes se muestran sin preguntar.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images_from: Vec<String>,
    /// Ancho de la barra lateral y de la lista, en píxeles lógicos.
    #[serde(default = "default_nav_width")]
    pub nav_width: f32,
    #[serde(default = "default_list_width")]
    pub list_width: f32,
    /// Barra lateral oculta.
    #[serde(default)]
    pub nav_hidden: bool,
    /// Filas de la lista más bajas y sin extracto.
    #[serde(default)]
    pub compact: bool,
    /// Espacio máximo para cuerpos de mensajes en la caché, en MB. Los más
    /// antiguos se olvidan y se vuelven a descargar si se abren.
    #[serde(default = "default_cache_mb")]
    pub cache_body_mb: u64,
    /// Segundos de espera antes de enviar, para poder cancelar. 0 envía al momento.
    #[serde(default = "default_send_delay")]
    pub send_delay: u32,
    /// Listas de destinatarios para añadir de una vez al redactar.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recipient_lists: Vec<RecipientList>,
    #[serde(default)]
    pub accounts: Vec<Account>,
}

fn default_true() -> bool {
    true
}

fn default_cache_mb() -> u64 {
    300
}

fn default_send_delay() -> u32 {
    15
}

fn default_language() -> String {
    "system".into()
}

fn default_translate_to() -> String {
    "español".into()
}

/// Lista de destinatarios con nombre, por ejemplo los de un cliente.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecipientList {
    pub name: String,
    /// Direcciones separadas por comas.
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub cc: String,
}

fn default_nav_width() -> f32 {
    248.0
}
fn default_list_width() -> f32 {
    430.0
}
fn default_theme() -> String {
    "system".into()
}
fn default_start_view() -> String {
    "all".into()
}
fn default_poll() -> u64 {
    2
}
fn default_initial() -> u32 {
    300
}

impl Default for Config {
    fn default() -> Self {
        Config {
            theme: default_theme(),
            poll_minutes: default_poll(),
            initial_messages: default_initial(),
            notifications: true,
            google_oauth: None,
            ai_command: None,
            ai_style: String::new(),
            translate_to: default_translate_to(),
            language: default_language(),
            recipient_lists: vec![],
            send_delay: default_send_delay(),
            cache_body_mb: default_cache_mb(),
            reading_pane: true,
            scale: None,
            zoom: None,
            tray: false,
            compact: false,
            conversations: true,
            start_view: default_start_view(),
            light_body: false,
            html_view: true,
            images_from: Vec::new(),
            nav_width: default_nav_width(),
            list_width: default_list_width(),
            nav_hidden: false,
            accounts: vec![],
        }
    }
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("alarvimail")
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("alarvimail")
}

pub fn runtime_dir() -> PathBuf {
    dirs::runtime_dir()
        .or_else(dirs::cache_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("alarvimail")
}

impl Config {
    pub fn ai_enabled(&self) -> bool {
        self.ai_command.as_deref().is_some_and(|c| !c.trim().is_empty())
    }

    pub fn path() -> PathBuf {
        config_dir().join("config.toml")
    }

    pub fn load() -> Config {
        match std::fs::read_to_string(Self::path()) {
            Ok(s) => toml::from_str(&s).unwrap_or_else(|e| {
                eprintln!("config.toml no válido: {e}");
                Config::default()
            }),
            Err(_) => Config::default(),
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let dir = config_dir();
        std::fs::create_dir_all(&dir)?;
        let s = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = dir.join("config.toml.tmp");
        std::fs::write(&tmp, s)?;
        set_private(&tmp);
        std::fs::rename(tmp, Self::path())
    }

    pub fn account(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id == id)
    }
}

/// Permisos 0600: la config lleva la firma y datos de la cuenta.
pub fn set_private(p: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
}

/// Valores por defecto de servidores conocidos.
pub fn preset(email: &str) -> Option<(&'static str, u16, &'static str, u16, SmtpSecurity)> {
    let domain = email.rsplit('@').next()?.to_lowercase();
    match domain.as_str() {
        "gmail.com" | "googlemail.com" => {
            Some(("imap.gmail.com", 993, "smtp.gmail.com", 587, SmtpSecurity::Starttls))
        }
        "outlook.com" | "hotmail.com" | "live.com" | "outlook.es" | "hotmail.es" => Some((
            "outlook.office365.com",
            993,
            "smtp.office365.com",
            587,
            SmtpSecurity::Starttls,
        )),
        "yahoo.com" | "yahoo.es" => {
            Some(("imap.mail.yahoo.com", 993, "smtp.mail.yahoo.com", 465, SmtpSecurity::Tls))
        }
        "icloud.com" | "me.com" => {
            Some(("imap.mail.me.com", 993, "smtp.mail.me.com", 587, SmtpSecurity::Starttls))
        }
        _ => None,
    }
}
