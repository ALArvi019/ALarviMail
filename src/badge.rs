//! Número de correos sin leer en el icono de la barra de tareas.
//!
//! Usa la señal `com.canonical.Unity.LauncherEntry`, que entienden el gestor
//! de tareas de KDE Plasma, el dock de Ubuntu y otros. La conexión al bus de
//! sesión se abre una sola vez y se mantiene: Plasma borra el número cuando
//! quien lo puso desaparece del bus.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use zbus::zvariant::Value;

const APP_URI: &str = "application://io.github.alarvi019.ALarviMail.desktop";
const PATH: &str = "/io/github/alarvi019/ALarviMail/launcher";

fn connection() -> Option<&'static zbus::blocking::Connection> {
    static CONN: OnceLock<Option<zbus::blocking::Connection>> = OnceLock::new();
    CONN.get_or_init(|| zbus::blocking::Connection::session().ok()).as_ref()
}

/// Pone el número en el icono, o lo quita con 0.
pub fn set(count: u32) {
    static LAST: AtomicU32 = AtomicU32::new(u32::MAX);
    if LAST.swap(count, Ordering::Relaxed) == count {
        return;
    }
    let Some(conn) = connection() else { return };
    let mut props: HashMap<&str, Value> = HashMap::new();
    props.insert("count", Value::from(count as i64));
    props.insert("count-visible", Value::from(count > 0));
    let _ = conn.emit_signal(None::<&str>, PATH, "com.canonical.Unity.LauncherEntry", "Update", &(APP_URI, props));
}
