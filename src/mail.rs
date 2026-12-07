//! Conversión entre bytes RFC 5322 y lo que necesita la aplicación: cabeceras
//! para la lista, cuerpo legible, adjuntos y construcción de mensajes salientes.

use crate::store::Header;
use mail_parser::{AddressList, MessageParser};

fn addr_list(l: Option<AddressList>) -> String {
    l.map(|l| {
        l.mailboxes()
            .filter_map(|m| {
                let a = m.address()?;
                Some(match m.name() {
                    Some(n) if !n.is_empty() && n != a => format!("{n} <{a}>"),
                    _ => a.to_string(),
                })
            })
            .collect::<Vec<_>>()
            .join(", ")
    })
    .unwrap_or_default()
}

fn text_list(l: Option<mail_parser::TextList>) -> String {
    l.map(|l| l.iter().map(|s| format!("<{s}>")).collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

/// Cabecera para la lista a partir de las cabeceras y el principio del cuerpo.
pub fn parse_header(uid: u32, raw: &[u8], seen: bool, flagged: bool, internal_date: i64) -> Header {
    let Some(m) = MessageParser::new().parse(raw) else {
        return Header { uid, seen, flagged, date: internal_date, ..Default::default() };
    };
    let (from_name, from_addr) = m
        .from()
        .and_then(|l| l.first())
        .map(|mb| (mb.name().unwrap_or("").to_string(), mb.address().unwrap_or("").to_string()))
        .unwrap_or_default();
    let date = m.date().map(|d| d.to_timestamp()).filter(|t| *t > 0).unwrap_or(internal_date);
    let has_attach = m
        .content_type()
        .map(|ct| {
            ct.ctype().eq_ignore_ascii_case("multipart")
                && ct.subtype().map(|s| s.eq_ignore_ascii_case("mixed")).unwrap_or(false)
        })
        .unwrap_or(false);
    let preview = m
        .body_text(0)
        .map(|t| t.into_owned())
        .or_else(|| m.body_html(0).map(|h| crate::util::html_to_text(&h)))
        .unwrap_or_default();
    Header {
        uid,
        message_id: m.message_id().map(|s| format!("<{s}>")).unwrap_or_default(),
        in_reply_to: text_list(m.in_reply_to()),
        refs: text_list(m.references()),
        from_name,
        from_addr,
        reply_to: addr_list(m.reply_to()),
        to_addrs: addr_list(m.to()),
        cc_addrs: addr_list(m.cc()),
        subject: m.subject().unwrap_or("").trim().to_string(),
        snippet: crate::util::snippet(&strip_quotes(&preview), 160),
        date,
        seen,
        flagged,
        has_attach,
    }
}

/// Quita líneas citadas para que la vista previa muestre lo nuevo.
fn strip_quotes(t: &str) -> String {
    t.lines()
        .filter(|l| !l.trim_start().starts_with('>'))
        .collect::<Vec<_>>()
        .join("\n")
}

pub struct Attachment {
    pub name: String,
    pub size: usize,
    pub index: usize,
}

pub struct Body {
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
    /// Invitación de calendario (text/calendar), si la trae.
    pub calendar: Option<String>,
}

pub fn parse_body(raw: &[u8]) -> Body {
    let Some(m) = MessageParser::new().parse(raw) else {
        return Body { text: String::from_utf8_lossy(raw).into_owned(), html: None, attachments: vec![], calendar: None };
    };
    let html = m.body_html(0).map(|h| h.into_owned());
    // Si el mensaje trae HTML, el texto plano a veces es pobre o falta: se usa el HTML.
    let plain = m.body_text(0).map(|t| t.into_owned()).filter(|t| !t.trim().is_empty());
    let text = match (&plain, &html) {
        (Some(p), Some(h)) if p.len() < 40 && h.len() > 200 => crate::util::html_to_text(h),
        (Some(p), _) => crate::util::tidy_text(p),
        (None, Some(h)) => crate::util::html_to_text(h),
        (None, None) => String::new(),
    };
    let attachments = m
        .attachments()
        .enumerate()
        .filter(|(_, p)| !p.is_inline() || p.attachment_name().is_some())
        .map(|(i, p)| Attachment {
            name: p.attachment_name().unwrap_or("adjunto").to_string(),
            size: p.decoded_len(),
            index: i,
        })
        .collect();
    let calendar = m
        .parts()

        .find(|p| {
            p.content_type().is_some_and(|ct| {
                ct.ctype().eq_ignore_ascii_case("text") && ct.subtype().is_some_and(|s| s.eq_ignore_ascii_case("calendar"))
            }) || p.attachment_name().is_some_and(|n| n.to_ascii_lowercase().ends_with(".ics"))
        })
        .map(|p| String::from_utf8_lossy(&p.decoded()).into_owned())
        .filter(|c| c.contains("BEGIN:VEVENT"));
    Body { text, html, attachments, calendar }
}

/// Partes incrustadas por su Content-ID (las de `cid:` en el HTML).
pub fn inline_parts(raw: &[u8], cids: &[String]) -> Vec<(String, Vec<u8>)> {
    let Some(m) = MessageParser::new().parse(raw) else { return vec![] };
    let mut out = Vec::new();
    for part in m.parts() {
        let Some(id) = part.content_id() else { continue };
        let id = id.trim_matches(['<', '>']);
        if cids.iter().any(|c| c == id) {
            out.push((id.to_string(), part.decoded().into_owned()));
        }
    }
    out
}

pub fn attachment_bytes(raw: &[u8], index: usize) -> Option<Vec<u8>> {
    let m = MessageParser::new().parse(raw)?;
    let out = m.attachments().nth(index).map(|p| p.decoded().into_owned());
    out
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Outgoing {
    pub from_name: String,
    pub from_addr: String,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub body: String,
    pub signature_html: String,
    pub in_reply_to: String,
    pub references: String,
    pub attachments: Vec<String>,
    /// HTML del mensaje citado (respuesta o reenvío), va debajo de la firma.
    pub quoted_html: String,
    pub quoted_text: String,
    /// Respuesta a una invitación (iCalendar con METHOD:REPLY).
    #[serde(default)]
    pub calendar: Option<String>,
}

fn mime_for(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "txt" | "log" | "md" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "json" => "application/json",
        "xml" => "application/xml",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "ics" => "text/calendar",
        "eml" => "message/rfc822",
        _ => "application/octet-stream",
    }
}

fn text_to_html(t: &str) -> String {
    let mut out = String::with_capacity(t.len() + 64);
    for (i, line) in t.lines().enumerate() {
        if i > 0 {
            out.push_str("<br>\n");
        }
        out.push_str(&crate::util::html_escape(line));
    }
    out
}

/// Borrador en bruto para guardarlo en el servidor. Puede no tener
/// destinatarios: se construye con uno provisional y se quita la cabecera.
pub fn build_draft(o: &Outgoing) -> Result<Vec<u8>, String> {
    let empty = o.to.trim().is_empty() && o.cc.trim().is_empty() && o.bcc.trim().is_empty();
    if !empty {
        return build(o).map(|m| m.formatted());
    }
    let mut tmp = o.clone();
    tmp.to = o.from_addr.clone();
    let raw = build(&tmp)?.formatted();
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut out = String::with_capacity(raw.len());
    let mut skipping = false;
    for line in head.split("\r\n") {
        if line.starts_with(' ') || line.starts_with('\t') {
            if !skipping {
                out.push_str(line);
                out.push_str("\r\n");
            }
            continue;
        }
        skipping = line.to_ascii_lowercase().starts_with("to:");
        if !skipping {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    out.push_str("\r\n");
    out.push_str(body);
    Ok(out.into_bytes())
}

pub fn build(o: &Outgoing) -> Result<lettre::Message, String> {
    use lettre::message::{header, Attachment as LAtt, Mailbox, Mailboxes, MultiPart, SinglePart};
    let from: Mailbox = if o.from_name.is_empty() {
        o.from_addr.parse()
    } else {
        format!("\"{}\" <{}>", o.from_name.replace('"', ""), o.from_addr).parse()
    }
    .map_err(|e| format!("Remitente no válido: {e}"))?;

    let parse_list = |s: &str, what: &str| -> Result<Option<Mailboxes>, String> {
        let s = s.trim().trim_end_matches(',');
        if s.is_empty() {
            return Ok(None);
        }
        s.parse::<Mailboxes>()
            .map(Some)
            .map_err(|e| format!("Dirección no válida en {what}: {e}"))
    };
    let mut b = lettre::Message::builder()
        .from(from)
        .subject(o.subject.clone())
        .date_now()
        .user_agent("ALarviMail".into());
    let to = parse_list(&o.to, "Para")?;
    let cc = parse_list(&o.cc, "Cc")?;
    let bcc = parse_list(&o.bcc, "Cco")?;
    if to.is_none() && cc.is_none() && bcc.is_none() {
        return Err("Falta al menos un destinatario".into());
    }
    if let Some(l) = to {
        b = b.mailbox(header::To::from(l));
    }
    if let Some(l) = cc {
        b = b.mailbox(header::Cc::from(l));
    }
    if let Some(l) = bcc {
        b = b.mailbox(header::Bcc::from(l));
    }
    if !o.in_reply_to.is_empty() {
        b = b.in_reply_to(o.in_reply_to.clone());
    }
    if !o.references.is_empty() {
        b = b.references(o.references.clone());
    }

    let sig_text = if o.signature_html.trim().is_empty() {
        String::new()
    } else {
        crate::util::html_to_text(&o.signature_html)
    };
    let mut text = o.body.trim_end().to_string();
    let mut html = format!(
        "<div style=\"font-family:Arial,Helvetica,sans-serif;font-size:14px\">{}</div>",
        text_to_html(&text)
    );
    if !sig_text.is_empty() {
        text.push_str("\n\n");
        text.push_str(&sig_text);
        html.push_str("<br><div class=\"signature\">");
        html.push_str(&o.signature_html);
        html.push_str("</div>");
    }
    if !o.quoted_text.is_empty() {
        text.push_str("\n\n");
        text.push_str(&o.quoted_text);
    }
    if !o.quoted_html.is_empty() {
        html.push_str("<br>");
        html.push_str(&o.quoted_html);
    }
    let html = format!("<!DOCTYPE html><html><head><meta charset=\"utf-8\"></head><body>{html}</body></html>");
    let mut alt = MultiPart::alternative()
        .singlepart(SinglePart::plain(text))
        .singlepart(SinglePart::html(html));
    if let Some(cal) = &o.calendar {
        let ct = header::ContentType::parse("text/calendar; method=REPLY; charset=UTF-8").map_err(|e| e.to_string())?;
        alt = alt.singlepart(SinglePart::builder().header(ct).body(cal.clone()));
    }

    let msg = if o.attachments.is_empty() {
        b.multipart(alt)
    } else {
        let mut mixed = MultiPart::mixed().multipart(alt);
        for path in &o.attachments {
            let bytes = std::fs::read(path).map_err(|e| format!("No se puede leer {path}: {e}"))?;
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "adjunto".into());
            let ct = header::ContentType::parse(mime_for(path)).unwrap_or(header::ContentType::TEXT_PLAIN);
            mixed = mixed.singlepart(LAtt::new(name).body(bytes, ct));
        }
        b.multipart(mixed)
    };
    msg.map_err(|e| format!("No se pudo construir el mensaje: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &[u8] = b"From: =?UTF-8?Q?Mar=C3=ADa?= <maria@example.com>\r\nTo: Ana <ana@example.com>, bob@example.com\r\nSubject: =?UTF-8?B?UHJ1ZWJh?= de correo\r\nMessage-ID: <abc@example.com>\r\nDate: Mon, 7 Dec 2026 10:00:00 +0100\r\nContent-Type: multipart/alternative; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHola, esto es una prueba.\r\n> citado\r\n--b1\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Hola, esto es una <b>prueba</b>.</p>\r\n--b1--\r\n";

    #[test]
    fn cabecera() {
        let h = parse_header(7, RAW, false, true, 0);
        assert_eq!(h.uid, 7);
        assert_eq!(h.from_name, "María");
        assert_eq!(h.from_addr, "maria@example.com");
        assert_eq!(h.subject, "Prueba de correo");
        assert_eq!(h.message_id, "<abc@example.com>");
        assert_eq!(h.snippet, "Hola, esto es una prueba.");
        assert!(h.to_addrs.contains("Ana <ana@example.com>"));
        assert!(h.flagged && !h.seen);
        assert!(h.date > 0);
    }

    #[test]
    fn cuerpo() {
        let b = parse_body(RAW);
        assert!(b.text.starts_with("Hola, esto es una prueba."));
        assert!(b.html.unwrap().contains("<b>prueba</b>"));
        assert!(b.attachments.is_empty());
    }

    #[test]
    fn construir_con_firma() {
        let o = Outgoing {
            from_name: "Yo".into(),
            from_addr: "yo@example.com".into(),
            to: "Ana <ana@example.com>, bob@example.com".into(),
            cc: String::new(),
            bcc: String::new(),
            subject: "Hola".into(),
            body: "Cuerpo".into(),
            signature_html: "--<br>Firma <b>Yo</b>".into(),
            in_reply_to: "<abc@example.com>".into(),
            references: "<abc@example.com>".into(),
            attachments: vec![],
            quoted_html: String::new(),
            quoted_text: String::new(),
            calendar: None,
        };
        let m = build(&o).unwrap();
        let s = String::from_utf8(m.formatted()).unwrap();
        assert!(s.contains("In-Reply-To: <abc@example.com>"));
        assert!(s.contains("Firma <b>Yo</b>"));
        let parsed = parse_body(&m.formatted());
        assert!(parsed.text.contains("Cuerpo"));
        assert!(parsed.text.contains("Firma"));
    }

    #[test]
    fn borrador_sin_destinatarios() {
        let o = Outgoing {
            from_addr: "yo@example.com".into(),
            subject: "Pendiente".into(),
            body: "Hola".into(),
            ..Default::default()
        };
        let raw = String::from_utf8(build_draft(&o).unwrap()).unwrap();
        let head = raw.split("\r\n\r\n").next().unwrap();
        assert!(!head.lines().any(|l| l.to_ascii_lowercase().starts_with("to:")));
        assert!(head.contains("Subject: Pendiente"));
        assert!(raw.contains("Hola"));
    }

    #[test]
    fn sin_destinatarios_falla() {
        let o = Outgoing {
            from_name: String::new(),
            from_addr: "yo@example.com".into(),
            to: String::new(),
            cc: String::new(),
            bcc: String::new(),
            subject: String::new(),
            body: String::new(),
            signature_html: String::new(),
            in_reply_to: String::new(),
            references: String::new(),
            attachments: vec![],
            quoted_html: String::new(),
            quoted_text: String::new(),
            calendar: None,
        };
        assert!(build(&o).is_err());
    }
}
