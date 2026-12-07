//! Complementos: programas externos que añaden botones al mensaje abierto,
//! con el mismo contrato que los de ALarviTerm (ver docs/COMPLEMENTOS.md).
//!
//! Cada uno es una carpeta en `~/.config/alarvimail/plugins` con su
//! `plugin.json`. Se ejecutan solo al abrir un mensaje o al pulsar uno de sus
//! botones, en un hilo corto y con tiempo límite: ninguno se queda en memoria.

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_ACTIONS: usize = 6;
/// Salida que se lee como mucho de un complemento.
const MAX_OUTPUT: u64 = 256 * 1024;

#[derive(Debug, Clone)]
pub struct Plugin {
    pub name: String,
    pub dir: PathBuf,
    pub command: Vec<String>,
    pub timeout: Duration,
}

#[derive(Deserialize)]
struct Manifest {
    name: Option<String>,
    command: CommandSpec,
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CommandSpec {
    One(String),
    Many(Vec<String>),
}

/// Lo que se cuenta a los complementos del mensaje abierto.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MessageInfo {
    pub id: i64,
    pub account: String,
    pub folder: String,
    pub from: String,
    pub from_name: String,
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub date: i64,
    pub message_id: String,
    /// Direcciones de los enlaces del cuerpo, como mucho 200.
    pub links: Vec<String>,
    /// Texto del cuerpo, recortado a 20 000 caracteres.
    pub text: String,
}

#[derive(Serialize)]
struct Input<'a> {
    version: u32,
    message: &'a MessageInfo,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Action {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub tone: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct StatusOut {
    #[serde(default)]
    actions: Vec<Action>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ActionOut {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub open_url: Option<String>,
}

/// Botón de un complemento para el mensaje abierto.
#[derive(Debug, Clone)]
pub struct Button {
    pub plugin: usize,
    pub action: Action,
}

pub fn dir() -> PathBuf {
    std::env::var_os("ALARVIMAIL_PLUGINS_DIR").map(PathBuf::from).unwrap_or_else(|| crate::config::config_dir().join("plugins"))
}

/// Complementos instalados, en orden alfabético de carpeta.
pub fn load() -> Vec<Plugin> {
    let Ok(rd) = std::fs::read_dir(dir()) else { return vec![] };
    let mut dirs: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
    dirs.sort();
    dirs.into_iter().filter_map(|d| load_one(&d)).collect()
}

fn load_one(dir: &Path) -> Option<Plugin> {
    let raw = std::fs::read_to_string(dir.join("plugin.json")).ok()?;
    let m: Manifest = match serde_json::from_str(&raw) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("complemento {}: plugin.json no válido: {e}", dir.display());
            return None;
        }
    };
    let mut command = match m.command {
        CommandSpec::One(s) => vec![s],
        CommandSpec::Many(v) => v,
    };
    let first = command.first()?.clone();
    // Una ruta relativa se busca en la carpeta del complemento; un nombre suelto, en el PATH.
    if first.contains('/') && !first.starts_with('/') {
        command[0] = dir.join(&first).to_string_lossy().into_owned();
    }
    Some(Plugin {
        name: m.name.unwrap_or_else(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
        dir: dir.to_path_buf(),
        command,
        timeout: Duration::from_secs(m.timeout.unwrap_or(10).clamp(1, 60)),
    })
}

/// Ejecuta `command <args>` con `input` por la entrada estándar y devuelve su salida.
fn run(p: &Plugin, args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    let mut child = Command::new(&p.command[0])
        .args(&p.command[1..])
        .args(args)
        .current_dir(&p.dir)
        .env("PATH", crate::util::path_with_local_bin())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{}: {e}", p.name))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    let mut stdout = child.stdout.take().ok_or("sin salida")?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = (&mut stdout).take(MAX_OUTPUT).read_to_end(&mut out);
        out
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > p.timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{}: no ha respondido a tiempo", p.name));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(e.to_string()),
        }
    }
    reader.join().map_err(|_| "salida perdida".to_string())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 48 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Botones que los complementos ofrecen para un mensaje.
pub fn buttons(plugins: &[Plugin], msg: &MessageInfo) -> Vec<Button> {
    let input = serde_json::to_vec(&Input { version: 1, message: msg }).unwrap_or_default();
    let mut out = Vec::new();
    for (i, p) in plugins.iter().enumerate() {
        let Ok(raw) = run(p, &["message"], &input) else { continue };
        let Ok(st) = serde_json::from_slice::<StatusOut>(&raw) else { continue };
        for a in st.actions.into_iter().filter(|a| valid_id(&a.id) && !a.label.trim().is_empty()).take(MAX_ACTIONS) {
            out.push(Button { plugin: i, action: a });
        }
    }
    out
}

/// Ejecuta la acción `id` de un complemento sobre el mensaje.
pub fn action(p: &Plugin, id: &str, msg: &MessageInfo) -> ActionOut {
    if !valid_id(id) {
        return ActionOut::default();
    }
    let input = serde_json::to_vec(&Input { version: 1, message: msg }).unwrap_or_default();
    match run(p, &["action", id], &input) {
        Ok(raw) => serde_json::from_slice(&raw)
            .unwrap_or(ActionOut { ok: false, message: Some(format!("{}: respuesta no válida", p.name)), open_url: None }),
        Err(e) => ActionOut { ok: false, message: Some(e), open_url: None },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ejecuta_un_complemento() {
        let dir = std::env::temp_dir().join(format!("alarvimail-plugin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plugin.json"), r#"{"name":"Prueba","command":["./p.sh"],"timeout":5}"#).unwrap();
        std::fs::write(
            dir.join("p.sh"),
            "#!/bin/sh\nin=$(cat)\ncase \"$1\" in\n message) case \"$in\" in *IM-12*) echo '{\"actions\":[{\"id\":\"abrir\",\"label\":\"Abrir IM-12\"},{\"id\":\"mal id\",\"label\":\"x\"}]}';; *) echo '{}';; esac;;\n action) echo \"{\\\"ok\\\":true,\\\"message\\\":\\\"hecho $2\\\"}\";;\nesac\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.join("p.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let p = load_one(&dir).unwrap();
        assert_eq!(p.name, "Prueba");
        let msg = MessageInfo { subject: "[JIRA] (IM-12) algo".into(), ..Default::default() };
        let b = buttons(std::slice::from_ref(&p), &msg);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].action.label, "Abrir IM-12");
        let other = MessageInfo { subject: "nada".into(), ..Default::default() };
        assert!(buttons(std::slice::from_ref(&p), &other).is_empty());
        let r = action(&p, "abrir", &msg);
        assert!(r.ok);
        assert_eq!(r.message.as_deref(), Some("hecho abrir"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
