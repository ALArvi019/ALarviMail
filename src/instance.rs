//! Una sola instancia por usuario. La primera escucha en un socket local; las
//! siguientes le pasan lo que traen (un enlace mailto: o nada) y terminan, así
//! nunca hay dos copias con sus propias conexiones al servidor.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

fn socket_path() -> PathBuf {
    crate::config::runtime_dir().join("instancia.sock")
}

/// Si ya hay una instancia, le manda `msg` y devuelve true.
pub fn forward(msg: &str) -> bool {
    match UnixStream::connect(socket_path()) {
        Ok(mut s) => {
            let _ = writeln!(s, "{msg}");
            true
        }
        Err(_) => false,
    }
}

/// Escucha a las instancias siguientes en un hilo. `on_msg` recibe cada línea.
pub fn listen(on_msg: impl Fn(String) + Send + 'static) {
    let path = socket_path();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    // Un socket que quedó de una ejecución anterior.
    let _ = std::fs::remove_file(&path);
    let Ok(listener) = UnixListener::bind(&path) else { return };
    crate::config::set_private(&path);
    let _ = std::thread::Builder::new()
        .name("instancia".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut line = String::new();
                if BufReader::new(stream).read_line(&mut line).is_ok() {
                    on_msg(line.trim().to_string());
                }
            }
        });
}

/// Datos de un enlace mailto:.
#[derive(Debug, Default, PartialEq)]
pub struct Mailto {
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub body: String,
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_mailto(uri: &str) -> Option<Mailto> {
    let rest = uri.strip_prefix("mailto:").or_else(|| uri.strip_prefix("MAILTO:"))?;
    let (to, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut m = Mailto { to: decode(to), ..Default::default() };
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = decode(&v.replace('+', "%20"));
        match k.to_ascii_lowercase().as_str() {
            "to" => m.to = if m.to.is_empty() { v } else { format!("{}, {v}", m.to) },
            "cc" => m.cc = v,
            "bcc" => m.bcc = v,
            "subject" => m.subject = v,
            "body" => m.body = v,
            _ => {}
        }
    }
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailto() {
        let m = parse_mailto("mailto:ana@example.com?subject=Hola%20Ana&cc=luis@example.com&body=L%C3%ADnea+1%0AL2").unwrap();
        assert_eq!(m.to, "ana@example.com");
        assert_eq!(m.subject, "Hola Ana");
        assert_eq!(m.cc, "luis@example.com");
        assert_eq!(m.body, "Línea 1\nL2");
        assert!(parse_mailto("http://x").is_none());
    }
}
