//! Idioma de la interfaz. Los textos de Slint van traducidos dentro del
//! binario (i18n/<idioma>/LC_MESSAGES/alarvimail.po); los que salen de Rust
//! pasan por `t`, una tabla fija sin coste cuando el idioma es el español.

use std::sync::atomic::{AtomicBool, Ordering};

static ENGLISH: AtomicBool = AtomicBool::new(false);

/// `setting`: "es", "en" o "system" (según LANGUAGE, LC_ALL, LC_MESSAGES o LANG).
/// Hay que llamarla después de crear la primera ventana.
pub fn init(setting: &str) {
    let english = match setting {
        "en" => true,
        "es" => false,
        _ => {
            let lang = ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
                .iter()
                .find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()))
                .unwrap_or_default()
                .to_lowercase();
            !(lang.is_empty() || lang.starts_with("es") || lang == "c" || lang.starts_with("c."))
        }
    };
    ENGLISH.store(english, Ordering::Relaxed);
    if english {
        let _ = slint::select_bundled_translation("en");
    }
}

pub fn english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

/// Texto traducido. Los marcadores `{}` se rellenan con `f`.
pub fn t(es: &'static str) -> &'static str {
    if !english() {
        return es;
    }
    match es {
        // Carpetas y lista
        "Recibidos" => "Inbox",
        "Destacados" => "Starred",
        "Enviados" => "Sent",
        "Borradores" => "Drafts",
        "Todos" => "All mail",
        "Spam" => "Spam",
        "Papelera" => "Trash",
        "Etiquetas" => "Labels",
        "Todas las cuentas" => "All accounts",
        "Resultados de «{}»" => "Results for “{}”",
        "{}, sin leer" => "{}, unread",
        "Con adjuntos" => "With attachments",
        "No leídos" => "Unread",
        "Última semana" => "Last week",
        "Último mes" => "Last month",
        "De…" => "From…",
        "Para…" => "To…",
        // Redactar
        "Mensaje nuevo" => "New message",
        "Responder: {}" => "Reply: {}",
        "Reenviar: {}" => "Forward: {}",
        "Borrador" => "Draft",
        "Borrador: {}" => "Draft: {}",
        "---------- Mensaje reenviado ----------" => "---------- Forwarded message ----------",
        "De" => "From",
        "Fecha" => "Date",
        "Asunto" => "Subject",
        "Para" => "To",
        "El {}, {} escribió:" => "On {}, {} wrote:",
        "Añade una cuenta antes de escribir" => "Add an account before writing",
        "La IA ha fallado: {}" => "The AI failed: {}",
        "La IA no ha devuelto texto" => "The AI returned no text",
        "Sin conexión: el correo queda en la bandeja de salida y se enviará en cuanto se pueda." => {
            "Offline: the email stays in the outbox and will be sent as soon as possible."
        }
        "No se pudo guardar el borrador: {}" => "Could not save the draft: {}",
        "Añadidos: {}." => "Added: {}.",
        "Quitados: {}." => "Removed: {}.",
        "Las mismas personas, cambiadas entre Para y Cc." => "The same people, moved between To and Cc.",
        // Lectura
        "Abrir en Gmail" => "Open in Gmail",
        "Texto copiado" => "Text copied",
        "Ver en el navegador" => "Open in the browser",
        "No se pudo traducir: {}" => "Could not translate: {}",
        "La traducción ha llegado vacía" => "The translation came back empty",
        "El mensaje se borrará del servidor y no se podrá recuperar." => {
            "The message will be deleted from the server and cannot be recovered."
        }
        "{} mensajes se borrarán del servidor y no se podrán recuperar." => {
            "{} messages will be deleted from the server and cannot be recovered."
        }
        "Evento" => "Event",
        "Has respondido que sí" => "You replied yes",
        "Has respondido quizás" => "You replied maybe",
        "Has respondido que no" => "You replied no",
        "Aceptado" => "Accepted",
        "Provisional" => "Tentative",
        "Rechazado" => "Declined",
        "{} ha aceptado la invitación «{}»." => "{} has accepted the invitation “{}”.",
        "{} ha respondido quizás a la invitación «{}»." => "{} has replied maybe to the invitation “{}”.",
        "{} ha rechazado la invitación «{}»." => "{} has declined the invitation “{}”.",
        // Estado
        "{}: última sincronización {}" => "{}: last synced {}",
        "nunca" => "never",
        ", con error" => ", with error",
        "Se enviará el {}" => "Will be sent on {}",
        "Reintento el {}" => "Retry on {}",
        "Enviando…" => "Sending…",
        "No se pudo leer el mensaje guardado" => "Could not read the stored message",
        "No se pudo guardar la configuración: {}" => "Could not save the settings: {}",
        // Cuentas
        "El correo no es válido" => "The email address is not valid",
        "Falta la contraseña" => "The password is missing",
        "Faltan los servidores IMAP y SMTP" => "The IMAP and SMTP servers are missing",
        "Puerto IMAP no válido" => "Invalid IMAP port",
        "Puerto SMTP no válido" => "Invalid SMTP port",
        "Falta el ID de cliente de Google" => "The Google client ID is missing",
        "Autoriza la cuenta en el navegador que se acaba de abrir" => "Authorize the account in the browser that just opened",
        // Hilo de la cuenta
        "Conectando…" => "Connecting…",
        "Sincronizando {}…" => "Syncing {}…",
        "Esperando la autorización en el navegador…" => "Waiting for authorization in the browser…",
        "No hay mensajes más antiguos" => "No older messages",
        "Cargando mensajes antiguos…" => "Loading older messages…",
        "Guardando borrador…" => "Saving draft…",
        "Mensaje enviado" => "Message sent",
        "Buscando en el servidor…" => "Searching the server…",
        "Descargando adjunto…" => "Downloading attachment…",
        "Guardado en {}" => "Saved to {}",
        "{} correos nuevos en {}" => "{} new emails in {}",
        "Abrir" => "Open",
        "Marcar como leído" => "Mark as read",
        "Archivar" => "Archive",
        "Abrir ALarviMail" => "Open ALarviMail",
        "Sin conexión con {}: {}" => "Cannot connect to {}: {}",
        "Acceso rechazado: {}" => "Sign-in rejected: {}",
        "Falta la contraseña de la cuenta" => "The account password is missing",
        "La cuenta no está autorizada con Google" => "The account is not authorized with Google",
        "No se pudo enviar: {}" => "Could not send: {}",
        "Esta cuenta no tiene esa carpeta" => "This account does not have that folder",
        "Esta cuenta no tiene carpeta de borradores" => "This account has no drafts folder",
        // Cuerpo
        "[Mensaje recortado. Ábrelo en el navegador para verlo entero.]" => "[Message trimmed. Open it in the browser to see all of it.]",
        "todo el día" => "all day",
        // IA
        "español" => "English",
        _ => es,
    }
}

/// `t` con los `{}` rellenados en orden.
pub fn f(es: &'static str, args: &[&str]) -> String {
    let mut out = String::new();
    let mut rest = t(es);
    for a in args {
        match rest.find("{}") {
            Some(i) => {
                out.push_str(&rest[..i]);
                out.push_str(a);
                rest = &rest[i + 2..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rellena_y_traduce() {
        assert_eq!(f("Resultados de «{}»", &["hola"]), "Resultados de «hola»");
        ENGLISH.store(true, Ordering::Relaxed);
        assert_eq!(f("Resultados de «{}»", &["hola"]), "Results for “hola”");
        assert_eq!(t("Recibidos"), "Inbox");
        assert_eq!(t("texto sin traducir"), "texto sin traducir");
        ENGLISH.store(false, Ordering::Relaxed);
    }
}
