//! Secretos (contraseñas y tokens) en el llavero del sistema (Secret Service:
//! KWallet o GNOME Keyring). Si no hay llavero, se usa un fichero 0600 en
//! ~/.local/share/alarvimail/secrets.toml como último recurso.

use std::collections::BTreeMap;

const SERVICE: &str = "alarvimail";

fn fallback_path() -> std::path::PathBuf {
    crate::config::data_dir().join("secrets.toml")
}

fn fallback_load() -> BTreeMap<String, String> {
    std::fs::read_to_string(fallback_path())
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

fn fallback_store(map: &BTreeMap<String, String>) {
    let p = fallback_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(s) = toml::to_string(map) {
        if std::fs::write(&p, s).is_ok() {
            crate::config::set_private(&p);
        }
    }
}

pub fn set(key: &str, value: &str) {
    let ok = keyring::Entry::new(SERVICE, key)
        .and_then(|e| e.set_password(value))
        .is_ok();
    let mut map = fallback_load();
    if ok {
        if map.remove(key).is_some() {
            fallback_store(&map);
        }
    } else {
        map.insert(key.to_string(), value.to_string());
        fallback_store(&map);
    }
}

pub fn get(key: &str) -> Option<String> {
    if let Ok(v) = keyring::Entry::new(SERVICE, key).and_then(|e| e.get_password()) {
        return Some(v);
    }
    fallback_load().remove(key)
}

pub fn delete(key: &str) {
    if let Ok(e) = keyring::Entry::new(SERVICE, key) {
        let _ = e.delete_credential();
    }
    let mut map = fallback_load();
    if map.remove(key).is_some() {
        fallback_store(&map);
    }
}

pub fn password_key(account_id: &str) -> String {
    format!("{account_id}:password")
}
pub fn refresh_key(account_id: &str) -> String {
    format!("{account_id}:refresh_token")
}
pub const GOOGLE_SECRET_KEY: &str = "google-oauth:client_secret";
