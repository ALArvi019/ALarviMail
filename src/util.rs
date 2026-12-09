//! Utilidades pequeñas: abrir URLs, diálogos de fichero y notificaciones con
//! las herramientas del escritorio (kdialog o zenity), para no cargar toolkits.

use chrono::{DateTime, Datelike, Local, TimeZone};
use std::process::{Command, Stdio};

pub fn open_url(url: &str) {
    let _ = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(reap);
}

/// Ejecuta `cmd` con `sh -c`, le pasa `input` por la entrada estándar y
/// devuelve su salida. Se usa para filtros externos como la traducción.
/// El PATH con las carpetas de programas del usuario: lanzada desde el menú,
/// la app hereda uno corto.
pub fn path_with_local_bin() -> String {
    let mut path = std::env::var("PATH").unwrap_or_default();
    if let Some(home) = dirs::home_dir() {
        for d in [".local/bin", "bin", ".cargo/bin"] {
            let d = home.join(d);
            if !path.split(':').any(|p| std::path::Path::new(p) == d) {
                path = format!("{}:{path}", d.display());
            }
        }
    }
    path
}

pub fn run_filter(cmd: &str, input: &str) -> Result<String, String> {
    use std::io::Write;
    let path = path_with_local_bin();
    let mut child = Command::new("sh")
        .env("PATH", path)
        .arg("-c")
        .arg(cmd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().ok_or("sin entrada estándar")?;
    let input = input.to_string();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let _ = writer.join();
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("el comando ha fallado");
        Err(line.chars().take(200).collect())
    }
}

/// Codifica un texto para usarlo dentro de una URL.
pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Hora local `HH:MM` de una marca de tiempo.
pub fn time_of_day(ts: i64) -> String {
    Local.timestamp_opt(ts, 0).single().map(|d| d.format("%H:%M").to_string()).unwrap_or_default()
}

/// Devuelve al sistema la memoria libre que el reservador de glibc se guarda,
/// tras soltar algo grande (imágenes, la ventana de redactar).
pub fn trim_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: malloc_trim solo reorganiza el montón de glibc y no toca
        // memoria en uso.
        unsafe {
            malloc_trim(0);
        }
    }
}

/// Ajusta el reservador de glibc para que la memoria vuelva al sistema.
///
/// Por defecto cada hilo puede tener su propia zona de memoria, y tras soltar
/// un bloque grande (el lienzo de un correo pintado) glibc sube el umbral a
/// partir del cual reserva aparte. Los siguientes bloques grandes caen
/// entonces dentro de esas zonas, que se fragmentan y no se devuelven. Con
/// umbrales fijos, cada bloque grande se pide y se devuelve entero al sistema.
pub fn tune_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn mallopt(param: i32, value: i32) -> i32;
        }
        const M_TRIM_THRESHOLD: i32 = -1;
        const M_MMAP_THRESHOLD: i32 = -3;
        const M_ARENA_MAX: i32 = -8;
        // SAFETY: mallopt solo cambia parámetros del reservador. Se llama al
        // empezar, antes de crear ningún hilo.
        unsafe {
            mallopt(M_ARENA_MAX, 2);
            mallopt(M_MMAP_THRESHOLD, 128 * 1024);
            mallopt(M_TRIM_THRESHOLD, 256 * 1024);
        }
    }
}

/// Recoge el proceso hijo en un hilo corto para no dejar zombis.
fn reap(mut child: std::process::Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// Aviso con botones. Espera en un hilo corto a que se pulse uno y llama a
/// `on_action` con su nombre. Si el escritorio no admite botones es un aviso normal.
pub fn notify_actions(title: &str, body: &str, actions: &[(&str, &str)], on_action: impl FnOnce(String) + Send + 'static) {
    let mut cmd = Command::new("notify-send");
    cmd.args(["-a", "ALarviMail", "-i", "mail-unread"]);
    for (name, label) in actions {
        cmd.arg(format!("--action={name}={label}"));
    }
    cmd.args([title, body]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let Ok(child) = cmd.spawn() else { return };
    let _ = std::thread::Builder::new().name("aviso".into()).stack_size(64 * 1024).spawn(move || {
        if let Ok(out) = child.wait_with_output() {
            let action = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !action.is_empty() {
                on_action(action);
            }
        }
    });
}

fn has(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
        .unwrap_or(false)
}

/// Selector de ficheros para adjuntar. Bloquea: llamar desde un hilo aparte.
pub fn pick_files() -> Vec<String> {
    let home = dirs::home_dir().unwrap_or_default();
    let out = if has("kdialog") {
        Command::new("kdialog")
            .args(["--getopenfilename", &home.to_string_lossy(), "--multiple", "--separate-output"])
            .output()
    } else if has("zenity") {
        Command::new("zenity")
            .args(["--file-selection", "--multiple", "--separator=\n"])
            .output()
    } else {
        return vec![];
    };
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.to_string())
            .collect(),
        _ => vec![],
    }
}

/// Selector para guardar un adjunto. Bloquea: llamar desde un hilo aparte.
pub fn pick_save(name: &str) -> Option<String> {
    let start = dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_default()
        .join(name);
    let out = if has("kdialog") {
        Command::new("kdialog")
            .args(["--getsavefilename", &start.to_string_lossy()])
            .output()
    } else if has("zenity") {
        Command::new("zenity")
            .args(["--file-selection", "--save", "--confirm-overwrite", "--filename", &start.to_string_lossy()])
            .output()
    } else {
        return Some(start.to_string_lossy().into_owned());
    };
    match out {
        Ok(o) if o.status.success() => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            (!s.is_empty()).then_some(s)
        }
        _ => None,
    }
}

const MONTHS: [&str; 12] = [
    "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic",
];
const MONTHS_EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn month(m0: u32) -> &'static str {
    if crate::i18n::english() { MONTHS_EN[m0 as usize] } else { MONTHS[m0 as usize] }
}

/// Fecha corta al estilo Gmail: hora si es hoy, día y mes si es este año.
pub fn short_date(ts: i64) -> String {
    let Some(d) = Local.timestamp_opt(ts, 0).single() else {
        return String::new();
    };
    let now = Local::now();
    if d.date_naive() == now.date_naive() {
        d.format("%H:%M").to_string()
    } else if d.year() == now.year() {
        // Días anteriores: el día y la hora.
        if crate::i18n::english() {
            format!("{} {}, {}", month(d.month0()), d.day(), d.format("%H:%M"))
        } else {
            format!("{} {}, {}", d.day(), month(d.month0()), d.format("%H:%M"))
        }
    } else {
        d.format("%d/%m/%y, %H:%M").to_string()
    }
}

pub fn long_date(ts: i64) -> String {
    let Some(d): Option<DateTime<Local>> = Local.timestamp_opt(ts, 0).single() else {
        return String::new();
    };
    if crate::i18n::english() {
        return format!("{} {}, {}, {}", month(d.month0()), d.day(), d.year(), d.format("%H:%M"));
    }
    format!("{} {} {}, {}", d.day(), month(d.month0()), d.year(), d.format("%H:%M"))
}

pub fn html_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            _ => o.push(c),
        }
    }
    o
}

/// HTML a texto plano legible, sin envolver líneas (lo hace la interfaz).
pub fn html_to_text(html: &str) -> String {
    let raw = html2text::config::plain_no_decorate()
        .raw_mode(true)
        .no_link_wrapping()
        .link_footnotes(false)
        .string_from_read(html.as_bytes(), 100_000)
        .unwrap_or_default();
    tidy_text(&raw)
}

/// Quita espacios sobrantes y deja como mucho una línea en blanco seguida.
pub fn tidy_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = 0;
    for line in s.lines() {
        let l = line.trim_end().replace('\u{a0}', " ");
        let l = l.trim_end();
        if l.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
            out.push('\n');
        } else {
            blank = 0;
            out.push_str(l);
            out.push('\n');
        }
    }
    out.trim().to_string()
}

/// Enlaces http(s) de un HTML, sin repetir, en orden de aparición.
pub fn extract_links(html: &str, max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(i) = lower[pos..].find("href=") {
        let start = pos + i + 5;
        pos = start;
        let Some(q) = html[start..].chars().next() else { break };
        let (s, end) = if q == '"' || q == '\'' {
            match html[start + 1..].find(q) {
                Some(e) => (start + 1, start + 1 + e),
                None => break,
            }
        } else {
            let e = html[start..]
                .find(|c: char| c.is_whitespace() || c == '>')
                .unwrap_or(html.len() - start);
            (start, start + e)
        };
        let url = html[s..end].replace("&amp;", "&");
        if (url.starts_with("http://") || url.starts_with("https://")) && !out.contains(&url) {
            out.push(url);
            if out.len() >= max {
                break;
            }
        }
    }
    out
}

/// Lista de direcciones `Nombre <a@b>, c@d` a pares (nombre, dirección).
/// Respeta las comas dentro de comillas.
pub fn parse_addresses(s: &str) -> Vec<(String, String)> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut angle = false;
    for ch in s.chars() {
        match ch {
            '"' => quoted = !quoted,
            '<' => angle = true,
            '>' => angle = false,
            ',' | ';' if !quoted && !angle => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(ch);
    }
    parts.push(cur);
    parts
        .into_iter()
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() {
                return None;
            }
            match (p.rfind('<'), p.rfind('>')) {
                (Some(a), Some(b)) if a < b => {
                    let name = p[..a].trim().trim_matches('"').trim().to_string();
                    Some((name, p[a + 1..b].trim().to_string()))
                }
                _ => Some((String::new(), p.trim_matches(['<', '>', '"']).to_string())),
            }
        })
        .filter(|(_, a)| a.contains('@'))
        .collect()
}

/// Primeras palabras del cuerpo para la vista previa de la lista.
pub fn snippet(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(max + 4);
    let mut last_space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            if !last_space && !out.is_empty() {
                out.push(' ');
            }
            last_space = true;
        } else if c == '\u{200c}' || c == '\u{34f}' || c == '\u{ad}' || c == '\u{feff}' {
            continue;
        } else {
            out.push(c);
            last_space = false;
        }
        if out.chars().count() >= max {
            break;
        }
    }
    out.trim().to_string()
}

pub fn human_size(n: usize) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.0} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    }
}

/// Decodifica nombres de carpeta IMAP en UTF-7 modificado (RFC 3501) para mostrarlos.
pub fn decode_mutf7(s: &str) -> String {
    use base64::Engine;
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(j) = after.find('-') else {
            out.push_str(&rest[i..]);
            return out;
        };
        let enc = &after[..j];
        if enc.is_empty() {
            out.push('&');
        } else {
            let b64 = enc.replace(',', "/");
            match base64::engine::general_purpose::STANDARD_NO_PAD.decode(b64.as_bytes()) {
                Ok(bytes) => {
                    let units: Vec<u16> = bytes.chunks(2).filter(|c| c.len() == 2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                    out.push_str(&String::from_utf16_lossy(&units));
                }
                Err(_) => out.push_str(&rest[i..i + 1 + j + 1]),
            }
        }
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direcciones() {
        let v = parse_addresses("\"Gómez, Ana\" <ana@example.com>, luis@example.org; Bea <bea@example.net>, basura");
        assert_eq!(v.len(), 3);
        assert_eq!(v[0], ("Gómez, Ana".into(), "ana@example.com".into()));
        assert_eq!(v[1].1, "luis@example.org");
        assert_eq!(v[2].0, "Bea");
    }

    #[test]
    fn mutf7() {
        assert_eq!(decode_mutf7("INBOX"), "INBOX");
        assert_eq!(decode_mutf7("[Gmail]/Enviados"), "[Gmail]/Enviados");
        assert_eq!(decode_mutf7("Facturaci&APM-n"), "Facturación");
        assert_eq!(decode_mutf7("A&-B"), "A&B");
    }

    #[test]
    fn snippet_compacta_espacios() {
        assert_eq!(snippet("  hola\n\n  mundo  ", 50), "hola mundo");
        assert_eq!(snippet("abcdef", 3), "abc");
    }

    #[test]
    fn enlaces() {
        let l = extract_links(r#"<a href="https://a.com/x?a=1&amp;b=2">x</a><a href='http://b.org'>y</a><a href="mailto:z@z">z</a><a href="https://a.com/x?a=1&amp;b=2">dup</a>"#, 10);
        assert_eq!(l, vec!["https://a.com/x?a=1&b=2", "http://b.org"]);
    }

    #[test]
    fn html_a_texto() {
        let t = html_to_text("<p>Hola <b>Ana</b></p><p>Adiós</p>");
        assert!(t.contains("Hola Ana"), "{t:?}");
        assert!(t.contains("Adiós"));
    }
}
