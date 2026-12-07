//! OAuth2 de Google para IMAP y SMTP (XOAUTH2), flujo de aplicación de
//! escritorio con redirección a 127.0.0.1 y PKCE. El cliente OAuth lo crea el
//! propio usuario en su Google Cloud: el ID va en config.toml y el secreto en
//! el llavero, nunca en el repositorio.

use base64::Engine;
use sha2::Digest;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const SCOPE: &str = "https://mail.google.com/";

#[derive(serde::Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    expires_in: Option<u64>,
    refresh_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

fn agent() -> ureq::Agent {
    use ureq::tls::{TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).build())
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into()
}

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn urldecode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 2;
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn token_request(form: &[(&str, &str)]) -> Result<TokenResponse, String> {
    let mut resp = agent()
        .post(TOKEN_URL)
        .send_form(form.iter().copied())
        .map_err(|e| format!("Sin conexión con Google: {e}"))?;
    let t: TokenResponse = resp
        .body_mut()
        .read_json()
        .map_err(|e| format!("Respuesta de Google no válida: {e}"))?;
    if let Some(err) = t.error {
        return Err(format!(
            "Google rechazó el token: {err} {}",
            t.error_description.unwrap_or_default()
        ));
    }
    Ok(t)
}

/// Abre el navegador, espera la autorización y devuelve el refresh token.
pub fn authorize(client_id: &str, client_secret: &str, email: &str) -> Result<String, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    let verifier = b64url(&rand::random::<[u8; 32]>());
    let challenge = b64url(&sha2::Sha256::digest(verifier.as_bytes()));
    let state = b64url(&rand::random::<[u8; 16]>());
    let url = format!(
        "{AUTH_URL}?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&code_challenge={}&code_challenge_method=S256&state={}&login_hint={}",
        urlencode(client_id),
        urlencode(&redirect),
        urlencode(SCOPE),
        challenge,
        state,
        urlencode(email)
    );
    crate::util::open_url(&url);

    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(300);
    let code = loop {
        if Instant::now() > deadline {
            return Err("Tiempo agotado esperando la autorización de Google".into());
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let mut line = String::new();
                let _ = BufReader::new(&stream).read_line(&mut line);
                let path = line.split_whitespace().nth(1).unwrap_or("");
                let query = path.split_once('?').map(|x| x.1).unwrap_or("");
                let mut code = None;
                let mut got_state = None;
                let mut error = None;
                for kv in query.split('&') {
                    if let Some((k, v)) = kv.split_once('=') {
                        match k {
                            "code" => code = Some(urldecode(v)),
                            "state" => got_state = Some(urldecode(v)),
                            "error" => error = Some(urldecode(v)),
                            _ => {}
                        }
                    }
                }
                let ok = code.is_some() && got_state.as_deref() == Some(state.as_str());
                let body = if ok {
                    "<h2>ALarviMail</h2><p>Cuenta autorizada. Ya puedes cerrar esta pesta&ntilde;a.</p>"
                } else {
                    "<h2>ALarviMail</h2><p>No se pudo autorizar la cuenta.</p>"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                if let Some(e) = error {
                    return Err(format!("Autorización cancelada: {e}"));
                }
                if ok {
                    break code.unwrap();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(200))
            }
            Err(e) => return Err(e.to_string()),
        }
    };

    let t = token_request(&[
        ("code", &code),
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("redirect_uri", &redirect),
        ("grant_type", "authorization_code"),
        ("code_verifier", &verifier),
    ])?;
    t.refresh_token
        .ok_or_else(|| "Google no devolvió refresh token".to_string())
}

/// Token de acceso en memoria, se renueva solo cuando caduca.
#[derive(Default)]
pub struct AccessToken {
    token: String,
    expires: Option<Instant>,
}

impl AccessToken {
    pub fn get(
        &mut self,
        client_id: &str,
        client_secret: &str,
        refresh_token: &str,
    ) -> Result<String, String> {
        if let Some(exp) = self.expires {
            if Instant::now() + Duration::from_secs(60) < exp {
                return Ok(self.token.clone());
            }
        }
        let t = token_request(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
        ])?;
        self.token = t.access_token.ok_or("Google no devolvió access token")?;
        self.expires = Some(Instant::now() + Duration::from_secs(t.expires_in.unwrap_or(3600)));
        Ok(self.token.clone())
    }

    pub fn invalidate(&mut self) {
        self.expires = None;
    }
}
