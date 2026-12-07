//! Cuerpo del mensaje con formato para el `StyledText` de Slint.
//!
//! Slint entiende un subconjunto de Markdown (negrita, cursiva, tachado y
//! enlaces). Aquí se pasa el HTML o el texto plano del correo a ese
//! subconjunto, sin navegador embebido: html2text hace el trabajo duro y solo
//! se conservan los estilos que Slint sabe pintar. Todo lo demás va escapado
//! para que nunca se interprete como Markdown.

use html2text::render::RichAnnotation;

/// Espacio de anchura cero. Rodea el texto con estilo para que los
/// delimitadores `**`, `*` y `~~` abran y cierren siempre, aunque el texto
/// empiece o acabe en signo de puntuación.
const ZW: char = '\u{200B}';
/// Una línea vacía se pinta como un párrafo con un espacio duro.
const BLANK: &str = "\u{a0}";

#[derive(Default, Clone, PartialEq)]
struct Style {
    strong: bool,
    em: bool,
    strike: bool,
    link: Option<String>,
    /// Color del texto, `#rrggbb`, solo si se lee bien sobre el fondo.
    color: Option<String>,
}

impl Style {
    fn plain(&self) -> bool {
        !self.strong && !self.em && !self.strike && self.link.is_none() && self.color.is_none()
    }
}

/// Luminancia relativa (WCAG) de un color.
fn luminance(r: u8, g: u8, b: u8) -> f32 {
    let ch = |c: u8| {
        let c = c as f32 / 255.0;
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b)
}

/// El color del correo si contrasta lo bastante con el fondo, y si no
/// es casi el color normal del texto (entonces sobra).
fn readable(r: u8, g: u8, b: u8, light: bool) -> Option<String> {
    let l = luminance(r, g, b);
    let (bg, text) = if light { (1.0, luminance(0x1f, 0x1f, 0x1f)) } else { (luminance(0x1f, 0x1f, 0x1f), luminance(0xe3, 0xe3, 0xe3)) };
    let ratio = |a: f32, b: f32| (a.max(b) + 0.05) / (a.min(b) + 0.05);
    if ratio(l, bg) < 3.0 || ratio(l, text) < 1.25 {
        return None;
    }
    Some(format!("#{r:02x}{g:02x}{b:02x}"))
}

/// Texto alternativo de una imagen sin pintar: algunos correos lo traen
/// con las entidades escapadas dos veces (`&amp;#x2192;`).
fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("&#") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 2..];
        let decoded = tail.find(';').filter(|&e| e <= 8).and_then(|e| {
            let num = &tail[..e];
            let code = match num.strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok()?,
                None => num.parse().ok()?,
            };
            Some((char::from_u32(code)?, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &tail[e + 1..];
            }
            None => {
                out.push_str("&#");
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Un `<div></div>` vacío separa líneas en el navegador (lo usan para dejar
/// aire entre dos textos), pero html2text no lo pinta y los textos se pegan.
fn empty_blocks_to_breaks(html: &str) -> std::borrow::Cow<'_, str> {
    let lower = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut last = 0;
    let mut from = 0;
    while let Some(i) = lower[from..].find("<div").map(|i| i + from) {
        from = i + 4;
        let Some(gt) = lower[i..].find('>').map(|g| g + i) else { break };
        if lower[gt + 1..].starts_with("</div>") {
            out.push_str(&html[last..i]);
            out.push_str("<br>");
            last = gt + 7;
            from = last;
        }
    }
    if last == 0 {
        return std::borrow::Cow::Borrowed(html);
    }
    out.push_str(&html[last..]);
    std::borrow::Cow::Owned(out)
}

/// HTML a Markdown de Slint. `max_chars` limita el texto visible y `light`
/// dice si el fondo es claro, para quedarse solo con los colores legibles.
pub fn from_html(html: &str, max_chars: usize, light: bool) -> String {
    let lines = match html2text::config::rich()
        .use_doc_css()
        .raw_mode(true)
        .no_link_wrapping()
        .lines_from_read(empty_blocks_to_breaks(html).as_bytes(), 100_000)
    {
        Ok(l) => l,
        Err(_) => return from_plain(&crate::util::html_to_text(html), max_chars),
    };
    let mut doc = Doc::new(max_chars);
    for line in &lines {
        let mut segs: Vec<(String, Style)> = Vec::new();
        for ts in line.tagged_strings() {
            let mut st = Style::default();
            let mut image = false;
            for a in &ts.tag {
                match a {
                    RichAnnotation::Strong => st.strong = true,
                    RichAnnotation::Emphasis => st.em = true,
                    RichAnnotation::Strikeout => st.strike = true,
                    RichAnnotation::Link(u) => st.link = safe_url(u),
                    RichAnnotation::Image(_) => image = true,
                    RichAnnotation::Colour(c) => st.color = readable(c.r, c.g, c.b, light),
                    _ => {}
                }
            }
            let mut text = ts.s.clone();
            if image {
                text = decode_entities(&text);
                // Las imágenes que no se pintan dejan su texto alternativo en gris.
                if st.link.is_none() && text.trim().chars().count() > 2 {
                    st.color = Some(if light { "#80868b" } else { "#7c7f84" }.to_string());
                }
            }
            if st.link.is_some() {
                st.color = None;
            }
            match segs.last_mut() {
                Some((t, s)) if *s == st => t.push_str(&text),
                _ => segs.push((text, st)),
            }
        }
        heading(&mut segs);
        if !doc.line(&segs) {
            break;
        }
    }
    doc.finish()
}

/// Texto plano a Markdown de Slint, con las direcciones web como enlaces.
pub fn from_plain(text: &str, max_chars: usize) -> String {
    let mut doc = Doc::new(max_chars);
    for line in text.lines() {
        let mut segs: Vec<(String, Style)> = Vec::new();
        let mut rest = line;
        while let Some(i) = find_url(rest) {
            if i > 0 {
                segs.push((rest[..i].to_string(), Style::default()));
            }
            let tail = &rest[i..];
            let mut end = tail.find(|c: char| c.is_whitespace() || c == '<' || c == '>' || c == '"').unwrap_or(tail.len());
            while end > 0 && tail[..end].ends_with(['.', ',', ';', ':', ')', ']', '!', '?', '\'']) {
                end -= 1;
            }
            let url = &tail[..end];
            segs.push((url.to_string(), Style { link: safe_url(url), ..Default::default() }));
            rest = &tail[end..];
            if end == 0 {
                segs.push((rest.chars().next().map(String::from).unwrap_or_default(), Style::default()));
                rest = &rest[rest.chars().next().map(char::len_utf8).unwrap_or(0)..];
            }
        }
        if !rest.is_empty() {
            segs.push((rest.to_string(), Style::default()));
        }
        if !doc.line(&segs) {
            break;
        }
    }
    doc.finish()
}

fn find_url(s: &str) -> Option<usize> {
    match (s.find("https://"), s.find("http://")) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Solo se enlazan direcciones web y de correo.
fn safe_url(u: &str) -> Option<String> {
    let u = u.trim();
    let lower = u.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")) {
        return None;
    }
    let mut out = String::with_capacity(u.len());
    for c in u.chars() {
        match c {
            ' ' => out.push_str("%20"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '\\' => out.push_str("%5C"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    Some(out)
}

/// html2text marca los títulos con `#`. Se quita la marca y el título va en negrita.
fn heading(segs: &mut [(String, Style)]) {
    let Some((first, _)) = segs.first() else { return };
    let hashes = first.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 || !first[hashes..].starts_with(' ') {
        return;
    }
    segs[0].0.drain(..hashes + 1);
    for (_, s) in segs.iter_mut() {
        s.strong = true;
    }
}

struct Doc {
    out: String,
    left: usize,
    blank: bool,
    started: bool,
}

impl Doc {
    fn new(max_chars: usize) -> Self {
        Doc { out: String::new(), left: max_chars, blank: false, started: false }
    }

    /// Añade una línea como párrafo. Devuelve false al llegar al límite.
    fn line(&mut self, segs: &[(String, Style)]) -> bool {
        let empty = segs.iter().all(|(t, _)| t.trim().is_empty());
        if empty {
            // Como mucho una línea en blanco seguida, y ninguna al principio.
            if self.started && !self.blank {
                self.blank = true;
                self.para(BLANK);
            }
            return true;
        }
        self.blank = false;
        self.started = true;
        let mut p = String::new();
        let mut at_start = true;
        let mut prev_styled = false;
        for (i, (text, st)) in segs.iter().enumerate() {
            let mut text = text.replace('\t', "    ").replace('\u{a0}', " ");
            if i == segs.len() - 1 {
                text.truncate(text.trim_end().len());
            }
            if at_start {
                // Sangría con espacios duros: cuatro espacios serían un bloque de código.
                let n = text.len() - text.trim_start().len();
                p.extend(std::iter::repeat_n(BLANK, n));
                text.drain(..n);
                if let Some(r) = text.strip_prefix("* ") {
                    text = format!("• {r}");
                }
                if text.is_empty() {
                    continue;
                }
                at_start = false;
            }
            let count = text.chars().count();
            if count > self.left {
                text = text.chars().take(self.left).collect();
            }
            self.left -= text.chars().count();
            if st.plain() {
                escape_into(&mut p, &text);
                prev_styled = false;
            } else {
                if prev_styled {
                    p.push(ZW);
                }
                styled_into(&mut p, &text, st);
                prev_styled = true;
            }
            if self.left == 0 {
                break;
            }
        }
        self.para(&p);
        if self.left == 0 {
            self.para("");
            let mut note = String::new();
            escape_into(&mut note, crate::i18n::t("[Mensaje recortado. Ábrelo en el navegador para verlo entero.]"));
            self.para(&note);
            return false;
        }
        true
    }

    fn para(&mut self, p: &str) {
        if p.is_empty() {
            return;
        }
        self.out.push_str(p);
        self.out.push_str("\n\n");
    }

    fn finish(mut self) -> String {
        while self.out.ends_with(&format!("{BLANK}\n\n")) {
            self.out.truncate(self.out.len() - BLANK.len() - 2);
        }
        self.out
    }
}

fn styled_into(p: &mut String, text: &str, st: &Style) {
    let core = text.trim();
    if core.is_empty() {
        escape_into(p, text);
        return;
    }
    let lead = &text[..text.len() - text.trim_start().len()];
    let trail = &text[text.trim_end().len()..];
    escape_into(p, lead);
    let marks: String = [(st.strike, "~~"), (st.strong, "**"), (st.em, "*")]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, m)| *m)
        .collect();
    if let Some(c) = &st.color {
        p.push_str("<font color=\"");
        p.push_str(c);
        p.push_str("\">");
    }
    if st.link.is_some() {
        p.push('[');
    }
    p.push_str(&marks);
    p.push(ZW);
    escape_into(p, core);
    p.push(ZW);
    p.extend(marks.chars().rev());
    if let Some(u) = &st.link {
        p.push_str("](<");
        p.push_str(u);
        p.push_str(">)");
    }
    if st.color.is_some() {
        p.push_str("</font>");
    }
    escape_into(p, trail);
}

/// Escapa toda la puntuación ASCII: así ningún carácter del correo se lee como Markdown.
fn escape_into(p: &mut String, s: &str) {
    for c in s.chars() {
        if c.is_ascii_punctuation() {
            p.push('\\');
        }
        p.push(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parses(md: &str) {
        if let Err(e) = slint::StyledText::from_markdown(md) {
            panic!("no se pudo leer {md:?}: {e}");
        }
    }

    #[test]
    fn html_con_estilos() {
        let md = from_html(
            "<h2>Hola (equipo)</h2><p>Esto es <b>muy</b> <i>importante</i>, mira <a href=\"https://example.com/a?b=1&c=2\">el enlace</a>.</p>\
             <ul><li>uno</li><li>dos *raro* _x_ `y` #z</li></ul><blockquote>cita</blockquote>\
             <p><b>(entre paréntesis)</b><b><i>doble</i></b> <s>tachado</s> <a href=\"javascript:alert(1)\">malo</a></p>\
             <table><tr><td>a</td><td>b</td></tr></table><img src=\"x.png\" alt=\"logo\">\
             <p style=\"color:#de350b\">rojo</p><p style=\"color:#fafafa\">casi blanco</p>\
             <span style=\"display:none\">oculto</span><img src=\"f.png\" alt=\"&amp;#x2192;\">",
            100_000,
            true,
        );
        parses(&md);
        assert!(md.contains("](<https://example.com/a?b=1&c=2>)"));
        assert!(md.contains("**"));
        assert!(!md.contains("javascript"));
        assert!(md.contains("<font color=\"#de350b\">"));
        assert!(!md.contains("#fafafa"));
        assert!(!md.contains("oculto"));
        assert!(md.contains('→'));
    }

    #[test]
    fn div_vacio_separa_lineas() {
        assert_eq!(empty_blocks_to_breaks("a<DIV style=\"height:1em\"></div>b<div>c</div>"), "a<br>b<div>c</div>");
        let md = from_html("<span>uno</span><div style=\"height:0.5em\"></div><span>dos</span>", 1000, true);
        assert!(!md.contains("unodos"));
    }

    #[test]
    fn entidades_en_texto_alternativo() {
        assert_eq!(decode_entities("a&#x2192;b&#65;&#zz;"), "a→bA&#zz;");
    }

    #[test]
    fn texto_plano_con_enlaces() {
        let md = from_plain("Hola,\n\n\n\n    sangría con * y # y 1. lista\nVer https://example.com/x_(y). Fin\n> cita <b>", 100_000);
        parses(&md);
        assert!(md.contains("[\u{200B}https"));
    }

    #[test]
    fn recorta_mensajes_largos() {
        let md = from_plain(&"palabra ".repeat(1000), 50);
        parses(&md);
        assert!(md.contains("recortado"));
    }
}

