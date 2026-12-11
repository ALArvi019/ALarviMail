//! Correos HTML pintados con su diseño, como en un navegador, pero sin
//! navegador: litehtml maqueta el HTML y el CSS y lo pinta en una imagen en
//! memoria (tiny-skia y cosmic-text), que la interfaz muestra tal cual.
//!
//! Todo ocurre en un hilo propio que guarda las fuentes del sistema entre un
//! correo y otro. Con la imagen van los rectángulos de cada enlace, así la
//! interfaz sabe sin volver a maquetar qué hay bajo el ratón.

use litehtml::pixbuf::PixbufContainer;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// Alto máximo que se pinta, en píxeles lógicos. Lo que pase de ahí se lee en
/// la vista de texto: una imagen más alta gastaría demasiada memoria.
const MAX_HEIGHT: f32 = 6000.0;
/// Enlaces que se siguen como mucho en un correo.
const MAX_LINKS: usize = 400;
/// Cuánto más ancho que el hueco se deja maquetar un correo de ancho fijo
/// antes de cortarlo: más, y se encogería demasiado para leerse.
const MAX_SHRINK: f32 = 2.0;
/// Imágenes de hasta este tamaño cuentan como iconos en el modo oscuro.
const ICON_MAX: u32 = 96;

/// Zona de un enlace en el correo pintado, en píxeles lógicos.
pub struct Link {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub url: String,
}

pub struct Rendered {
    pub id: i64,
    pub gen: u64,
    /// Tamaño lógico al que se ha maquetado. Si el correo pide más ancho del
    /// que hay, es mayor que el pedido y la interfaz lo muestra encogido.
    pub width: f32,
    /// Píxeles reales, RGB sobre fondo blanco.
    pub px_width: u32,
    pub px_height: u32,
    /// Escala de pantalla con la que se ha pintado: los píxeles reales
    /// divididos por ella dan el tamaño exacto en la interfaz, sin reescalar.
    pub scale: f32,
    pub rgb: Vec<u8>,
    /// El correo era más alto que lo pintado.
    pub truncated: bool,
    pub links: Vec<Link>,
}

impl Rendered {
    /// No se ha podido pintar: sin píxeles.
    fn failed(id: i64, gen: u64) -> Self {
        Rendered { id, gen, width: 0.0, px_width: 0, px_height: 0, scale: 1.0, rgb: vec![], truncated: false, links: vec![] }
    }

    pub fn is_failed(&self) -> bool {
        self.px_width == 0 || self.px_height == 0
    }
}

/// Citas del mensaje anterior y firmas, como las pliega Gmail.
const QUOTE_CSS: &str = ".gmail_quote, .gmail_quote_container, .gmail_extra, .gmail_signature, .gmail_signature_prefix, \
    blockquote[type=cite], .moz-cite-prefix, .moz-signature, .yahoo_quoted, #divRplyFwdMsg, #appendonsend \
    { display: none !important; }";

/// Si el correo trae citas o firmas que se pueden plegar.
pub fn has_quotes(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    ["gmail_quote", "gmail_signature", "type=\"cite\"", "moz-cite-prefix", "moz-signature", "yahoo_quoted", "divrplyfwdmsg"]
        .iter()
        .any(|m| lower.contains(m))
}

/// El enlace que hay en `(x, y)`, si hay alguno.
pub fn link_at(links: &[Link], x: f32, y: f32) -> Option<&str> {
    links.iter().find(|l| x >= l.x && x < l.x + l.w && y >= l.y && y < l.y + l.h).map(|l| l.url.as_str())
}

/// Texto seleccionado con el ratón y sus rectángulos, en píxeles lógicos.
pub struct Selected {
    pub id: i64,
    pub text: String,
    pub rects: Vec<(f32, f32, f32, f32)>,
}

enum Msg {
    Render(Req),
    /// Selección de `(x0, y0)` a `(x1, y1)`, en coordenadas del correo maquetado.
    Select { id: i64, x0: f32, y0: f32, x1: f32, y1: f32 },
}

struct Req {
    id: i64,
    gen: u64,
    html: Arc<String>,
    width: f32,
    scale: f32,
    images: Vec<(String, Arc<Vec<u8>>)>,
    dark: bool,
    collapse: bool,
}

pub struct HtmlView {
    tx: Sender<Msg>,
}

impl HtmlView {
    /// `done` recibe cada correo pintado y `selected` cada selección de texto.
    pub fn new(done: impl Fn(Rendered) + Send + 'static, selected: impl Fn(Selected) + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let _ = std::thread::Builder::new().name("html".into()).spawn(move || run(rx, done, selected));
        HtmlView { tx }
    }

    /// Selecciona el texto entre dos puntos del correo ya pintado.
    pub fn select(&self, id: i64, x0: f32, y0: f32, x1: f32, y1: f32) {
        let _ = self.tx.send(Msg::Select { id, x0, y0, x1, y1 });
    }

    /// `dark`: pasar el correo a fondo oscuro, con los colores adaptados.
    /// `collapse`: plegar las citas y las firmas.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        id: i64,
        gen: u64,
        html: Arc<String>,
        width: f32,
        scale: f32,
        images: Vec<(String, Arc<Vec<u8>>)>,
        dark: bool,
        collapse: bool,
    ) {
        let _ = self.tx.send(Msg::Render(Req { id, gen, html, width, scale, images, dark, collapse }));
    }
}

/// El correo ya preparado: HTML saneado con un `id` en cada enlace y en
/// cada imagen, las direcciones de los enlaces y cuántas imágenes hay.
struct Prepared {
    id: i64,
    html: String,
    /// El mismo HTML con los colores pasados a oscuro, si se ha pedido.
    dark: Option<String>,
    urls: Vec<String>,
}

/// Tiempo sin trabajo tras el que se suelta la memoria del hilo.
const IDLE: std::time::Duration = std::time::Duration::from_secs(60);

/// Pintar correos no corre prisa: el hilo cede la CPU al resto de programas.
fn lower_priority() {
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" {
            fn setpriority(which: i32, who: u32, prio: i32) -> i32;
        }
        // SAFETY: con PRIO_PROCESS (0) y who 0, Linux cambia solo la
        // prioridad del hilo que llama.
        unsafe {
            setpriority(0, 0, 10);
        }
    }
}

/// Lo último pintado: con qué variante y a qué ancho, para la selección.
struct Painted {
    id: i64,
    dark: bool,
    collapse: bool,
    width: f32,
}

fn run(rx: Receiver<Msg>, done: impl Fn(Rendered), selected: impl Fn(Selected)) {
    let mut container: Option<PixbufContainer> = None;
    let mut had_images = false;
    let mut prepared: Option<Prepared> = None;
    let mut painted: Option<Painted> = None;
    lower_priority();
    loop {
        // Sin trabajo durante un minuto se sueltan las fuentes y el lienzo, y
        // la memoria vuelve al sistema. El siguiente correo los carga de nuevo.
        let first = match rx.recv_timeout(IDLE) {
            Ok(m) => m,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if container.take().is_some() {
                    prepared = None;
                    painted = None;
                    had_images = false;
                    crate::util::trim_memory();
                }
                continue;
            }
            Err(_) => break,
        };
        // Al redimensionar o arrastrar llegan muchas peticiones seguidas:
        // vale la última de cada tipo.
        let mut render = None;
        let mut select = None;
        for msg in std::iter::once(first).chain(rx.try_iter()) {
            match msg {
                Msg::Render(r) => render = Some(r),
                s @ Msg::Select { .. } => select = Some(s),
            }
        }
        if let (Some(Msg::Select { id, x0, y0, x1, y1 }), Some(c), Some(p), Some(pt)) =
            (&select, container.as_mut(), prepared.as_ref(), painted.as_ref())
        {
            if render.is_none() && pt.id == *id && p.id == *id {
                let html = if pt.dark { p.dark.as_deref().unwrap_or(&p.html) } else { &p.html };
                selected(select_text(c, html, pt, *id, (*x0, *y0), (*x1, *y1)));
            }
        }
        let Some(req) = render else { continue };
        let (id, gen) = (req.id, req.gen);
        // Un correo que no se puede pintar no tumba el hilo: se avisa con
        // un resultado vacío y la interfaz lo enseña como texto.
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            render_one(req, &mut container, &mut had_images, &mut prepared, &mut painted)
        }));
        match out {
            Ok(Some(r)) => done(r),
            Ok(None) => done(Rendered::failed(id, gen)),
            Err(_) => {
                container = None;
                prepared = None;
                painted = None;
                had_images = false;
                done(Rendered::failed(id, gen));
            }
        }
    }
}

/// Limpia el HTML del correo, que ya llega decodificado a UTF-8. La marca
/// de orden de bytes va delante para que litehtml no vuelva a decodificarlo
/// con el charset que declare el `<meta>`, como el iso-8859-1 de Outlook.
fn clean_html(html: &str) -> String {
    let mut raw = Vec::with_capacity(html.len() + 3);
    raw.extend_from_slice(b"\xEF\xBB\xBF");
    raw.extend_from_slice(html.as_bytes());
    litehtml::email::prepare_email_html(&raw, None, None).html
}

fn render_one(
    req: Req,
    container: &mut Option<PixbufContainer>,
    had_images: &mut bool,
    prepared: &mut Option<Prepared>,
    painted: &mut Option<Painted>,
) -> Option<Rendered> {
    let same = prepared.as_ref().is_some_and(|p| p.id == req.id);
    if !same {
        let clean = clean_html(&req.html);
        let (html, urls) = mark_links(&break_long_words(&clean));
        *prepared = Some(Prepared { id: req.id, html, dark: None, urls });
    }
    if req.dark {
        if let Some(p) = prepared.as_mut().filter(|p| p.dark.is_none()) {
            p.dark = Some(dark_html(&p.html));
        }
    }
    // Las imágenes se quedan en el contenedor: se empieza otro si el
    // correo anterior las tenía, para no ir acumulándolas.
    if *had_images && !same {
        *container = None;
        *had_images = false;
    }
    let c = container.get_or_insert_with(|| PixbufContainer::new_with_scale(1, 1, req.scale));
    *had_images |= !req.images.is_empty();
    for (url, bytes) in &req.images {
        // En oscuro, los iconos con transparencia (flechas, glifos negros)
        // se invierten para no desaparecer sobre el fondo. Las fotos no.
        match req.dark.then(|| dark_icon(bytes)).flatten() {
            Some(png) => c.load_image_data(url, &png),
            None => c.load_image_data(url, bytes),
        }
    }
    let p = prepared.as_ref()?;
    let r = paint(c, &req, p)?;
    *painted = Some(Painted { id: req.id, dark: req.dark, collapse: req.collapse, width: r.width });
    Some(r)
}

/// El texto entre dos puntos del correo, con la misma maquetación que lo pintado.
fn select_text(c: &mut PixbufContainer, html: &str, pt: &Painted, id: i64, a: (f32, f32), b: (f32, f32)) -> Selected {
    let measure = c.text_measure_fn();
    let mut out = Selected { id, text: String::new(), rects: Vec::new() };
    if let Ok(mut doc) = litehtml::Document::from_html(html, c, None, pt.collapse.then_some(QUOTE_CSS)) {
        let _ = doc.render(pt.width);
        let mut sel = litehtml::selection::Selection::new();
        sel.start_at(&doc, &measure, a.0, a.1, a.0, a.1);
        sel.extend_to(&doc, &measure, b.0, b.1, b.0, b.1);
        out.text = sel.selected_text().unwrap_or_default();
        out.rects = sel.rectangles().iter().map(|r| (r.x, r.y, r.width, r.height)).collect();
    }
    out
}

/// Pone `id="alarvi-lkN"` en cada `<a href>` para encontrarlo después de
/// maquetar, y devuelve las direcciones en el mismo orden.
fn mark_links(html: &str) -> (String, Vec<String>) {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len() + 256);
    let mut urls = Vec::new();
    let mut last = 0;
    let mut from = 0;
    while let Some(i) = lower[from..].find("<a").map(|i| i + from) {
        from = i + 2;
        if !lower[from..].starts_with(|c: char| c.is_whitespace()) {
            continue;
        }
        let Some(end) = lower[i..].find('>').map(|e| e + i) else { break };
        let tag = &html[i..end];
        let Some(h) = tag.to_ascii_lowercase().find("href=") else { continue };
        let rest = &tag[h + 5..];
        let url = match rest.chars().next() {
            Some(q @ ('"' | '\'')) => rest[1..].split(q).next().unwrap_or(""),
            _ => rest.split(|c: char| c.is_whitespace()).next().unwrap_or(""),
        };
        let url = url.trim().replace("&amp;", "&");
        if url.is_empty() || urls.len() >= MAX_LINKS {
            continue;
        }
        // El primer atributo repetido es el que vale, así que va delante.
        out.push_str(&html[last..i + 2]);
        out.push_str(&format!(" id=\"alarvi-lk{}\"", urls.len()));
        last = i + 2;
        urls.push(url);
    }
    out.push_str(&html[last..]);
    (out, urls)
}

/// Mete `<wbr>` en las palabras muy largas sin espacios (direcciones web,
/// identificadores): litehtml no sabe partirlas, el correo se maqueta más
/// ancho de lo que es y se descuadra. Nunca dentro de etiquetas, estilos,
/// scripts ni entidades.
fn break_long_words(html: &str) -> String {
    const SOFT: usize = 24;
    const HARD: usize = 40;
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() + 256);
    let mut run = 0usize;
    let mut i = 0;
    let mut last = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'<' => {
                // Saltar la etiqueta entera, y el contenido de style y script.
                let end = lower[i..].find('>').map(|e| i + e + 1).unwrap_or(bytes.len());
                let tag = &lower[i..end];
                let skip_to = ["style", "script"].iter().find_map(|t| {
                    tag.starts_with(&format!("<{t}")).then(|| lower[end..].find(&format!("</{t}")).map(|e| end + e).unwrap_or(bytes.len()))
                });
                i = skip_to.unwrap_or(end);
                run = 0;
            }
            b'&' => {
                // Una entidad cuenta como un carácter y no se parte.
                let end = html[i..].find(';').filter(|e| *e <= 10).map(|e| i + e + 1).unwrap_or(i + 1);
                i = end;
                run += 1;
            }
            c if c.is_ascii_whitespace() => {
                i += 1;
                run = 0;
            }
            c => {
                let len = html[i..].chars().next().map(char::len_utf8).unwrap_or(1);
                i += len;
                run += 1;
                if (run >= SOFT && matches!(c, b'/' | b'.' | b'-' | b':' | b'_' | b'?' | b'&' | b'=' | b',')) || run >= HARD {
                    out.push_str(&html[last..i]);
                    out.push_str("<wbr>");
                    last = i;
                    run = 0;
                }
            }
        }
    }
    out.push_str(&html[last..]);
    out
}

/// Un color pasado a oscuro: se invierte su luminosidad (HSL) y se conservan
/// el tono y la saturación. El blanco queda en el gris de fondo de la app y
/// el negro en texto claro. Con `text`, los colores vivos oscuros (enlaces,
/// texto de color) se aclaran del todo para leerse sobre el fondo. Sin él,
/// para fondos y bordes, los colores vivos claros (un botón amarillo) se
/// oscurecen, porque el texto que llevan encima pasa a claro.
fn dark_rgb(rgb: [u8; 3], text: bool) -> [u8; 3] {
    const LOW: f32 = 0.122; // #1f1f1f
    const HIGH: f32 = 0.92;
    let [r, g, b] = rgb.map(|v| v as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let l2 = LOW + (1.0 - l) * (HIGH - LOW);
    let d = max - min;
    if d < 1e-3 {
        let v = (l2 * 255.0).round() as u8;
        return [v, v, v];
    }
    let l2 = match (d > 0.25, text, l < 0.5) {
        (true, true, true) => l2.max(0.74),
        (true, false, false) => l2.min(0.28),
        _ => l2,
    };
    // Misma saturación con la luminosidad nueva.
    let sat = d / (1.0 - (2.0 * l - 1.0).abs()).max(1e-3);
    let c2 = (1.0 - (2.0 * l2 - 1.0).abs()) * sat.min(1.0);
    let m2 = l2 - c2 / 2.0;
    [r, g, b].map(|v| ((m2 + c2 * (v - min) / d).clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// Colores con nombre que se reconocen en los correos.
const NAMED: &[(&str, [u8; 3])] = &[
    ("white", [255, 255, 255]),
    ("black", [0, 0, 0]),
    ("red", [255, 0, 0]),
    ("blue", [0, 0, 255]),
    ("navy", [0, 0, 128]),
    ("green", [0, 128, 0]),
    ("gray", [128, 128, 128]),
    ("grey", [128, 128, 128]),
    ("silver", [192, 192, 192]),
    ("yellow", [255, 255, 0]),
    ("orange", [255, 165, 0]),
    ("purple", [128, 0, 128]),
    ("maroon", [128, 0, 0]),
    ("teal", [0, 128, 128]),
    ("whitesmoke", [245, 245, 245]),
    ("lightgray", [211, 211, 211]),
    ("lightgrey", [211, 211, 211]),
    ("darkgray", [169, 169, 169]),
    ("gainsboro", [220, 220, 220]),
];

/// Propiedades CSS y atributos HTML que llevan color, y si es de texto.
fn color_role(name: &str) -> Option<bool> {
    let n = name.trim().to_ascii_lowercase();
    match n.as_str() {
        "color" | "text" | "link" | "vlink" | "alink" => Some(true),
        "bgcolor" | "background" | "background-color" | "outline" | "outline-color" => Some(false),
        _ if n.starts_with("border") => Some(false),
        _ => None,
    }
}

/// Lee un color al principio de `s`: `#rgb`, `#rrggbb`, `rgb(...)`,
/// `rgba(...)` o un nombre conocido. Devuelve el color y lo que ocupa.
fn parse_color(s: &str) -> Option<([u8; 3], usize)> {
    let lower = s.get(..s.len().min(40))?.to_ascii_lowercase();
    if let Some(hex) = lower.strip_prefix('#') {
        let n = hex.chars().take_while(|c| c.is_ascii_hexdigit()).count();
        let v = |i: usize, len: usize| u8::from_str_radix(&hex[i..i + len], 16).ok();
        return match n {
            3 | 4 => Some(([v(0, 1)? * 17, v(1, 1)? * 17, v(2, 1)? * 17], n + 1)),
            6 | 8 => Some(([v(0, 2)?, v(2, 2)?, v(4, 2)?], n + 1)),
            _ => None,
        };
    }
    if lower.starts_with("rgb") {
        let open = lower.find('(')?;
        let close = lower.find(')')?;
        let nums: Vec<u8> = lower[open + 1..close]
            .split([',', ' ', '/'])
            .filter(|p| !p.is_empty())
            .take(3)
            .filter_map(|p| p.trim_end_matches('%').parse::<f32>().ok().map(|v| v.clamp(0.0, 255.0) as u8))
            .collect();
        return (nums.len() == 3).then(|| ([nums[0], nums[1], nums[2]], close + 1));
    }
    NAMED.iter().find_map(|(name, rgb)| {
        let rest = lower.strip_prefix(name)?;
        (!rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-')).then_some((*rgb, name.len()))
    })
}

/// El correo con sus colores pasados a oscuro, como hace Gmail: se cambian
/// los colores del HTML y del CSS antes de maquetar, así las imágenes no se
/// tocan. Delante va un estilo con el fondo y el texto por defecto.
fn dark_html(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len() + 200);
    out.push_str("<style>html, body { background: #1f1f1f; color: #e3e3e3; } a { color: #8ab4f8; }</style>");
    let bytes = html.as_bytes();
    let mut i = 0;
    let mut last = 0;
    // Dentro de una etiqueta o de un bloque de estilo, que es donde hay colores.
    let mut in_tag = false;
    let mut in_style = false;
    while i < bytes.len() {
        let c = bytes[i];
        if !in_tag && !in_style {
            if c == b'<' {
                in_tag = true;
            }
            i += 1;
            continue;
        }
        if in_tag && c == b'>' {
            in_tag = false;
            in_style = lower[..i].rfind('<').is_some_and(|t| lower[t..].starts_with("<style"));
            i += 1;
            continue;
        }
        if in_style && c == b'<' && lower[i..].starts_with("</style") {
            in_style = false;
            in_tag = true;
            i += 1;
            continue;
        }
        // Un valor de color empieza tras `:`, `=`, un espacio o unas comillas.
        let starts = matches!(c, b'#' | b'r' | b'R') || c.is_ascii_alphabetic();
        let prev = if i > 0 { bytes[i - 1] } else { b' ' };
        if starts && matches!(prev, b':' | b'=' | b' ' | b'"' | b'\'' | b'\t' | b'\n' | b',') {
            if let Some((rgb, len)) = parse_color(&html[i..]) {
                // La propiedad o el atributo: el nombre antes del último `:` o `=`.
                let mut from = i.saturating_sub(80);
                // Sin partir una letra de varios bytes, como una tilde.
                while !html.is_char_boundary(from) {
                    from += 1;
                }
                let back = &lower[from..i];
                let role = back.rfind([':', '=']).and_then(|k| {
                    let name_end = from + k;
                    let name: String = lower[..name_end]
                        .chars()
                        .rev()
                        .skip_while(|c| c.is_whitespace())
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    // Que no haya otro valor de por medio, como en «color: red; x: blue».
                    let between = &lower[name_end + 1..i];
                    (!between.contains([';', '{', '}'])).then(|| color_role(&name)).flatten()
                });
                if let Some(text) = role {
                    let [r, g, b] = dark_rgb(rgb, text);
                    out.push_str(&html[last..i]);
                    out.push_str(&format!("#{r:02x}{g:02x}{b:02x}"));
                    i += len;
                    last = i;
                    continue;
                }
            }
        }
        i += html[i..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    out.push_str(&html[last..]);
    out
}

/// Un icono con transparencia (como mucho de 96 px) con sus colores
/// invertidos en PNG, para que un glifo negro se vea sobre el fondo oscuro.
/// Las imágenes opacas o grandes se dejan como están.
fn dark_icon(bytes: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory(bytes).ok()?;
    if img.width() > ICON_MAX || img.height() > ICON_MAX || !img.color().has_alpha() {
        return None;
    }
    let mut rgba = img.to_rgba8();
    if rgba.pixels().all(|p| p[3] == 255) {
        return None;
    }
    for p in rgba.pixels_mut() {
        if p[3] > 0 {
            let [r, g, b] = dark_rgb([p[0], p[1], p[2]], true);
            p[0] = r;
            p[1] = g;
            p[2] = b;
        }
    }
    let mut out = std::io::Cursor::new(Vec::new());
    rgba.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

fn paint(c: &mut PixbufContainer, req: &Req, p: &Prepared) -> Option<Rendered> {
    let html = if req.dark { p.dark.as_deref().unwrap_or(&p.html) } else { &p.html };
    c.resize_with_scale(req.width.ceil() as u32, 1, req.scale);
    let (width, full) = {
        let mut doc = litehtml::Document::from_html(html, c, None, req.collapse.then_some(QUOTE_CSS)).ok()?;
        let content = doc.render(req.width);
        // Correos de ancho fijo más anchos que el hueco: se maquetan a su
        // ancho y la interfaz los encoge, como hace Gmail.
        if content > req.width + 1.0 {
            let w = content.min(req.width * MAX_SHRINK).ceil();
            let _ = doc.render(w);
            (w, doc.height())
        } else {
            (req.width, doc.height())
        }
    };
    let height = full.clamp(1.0, MAX_HEIGHT);
    c.resize_with_scale(width.ceil() as u32, height.ceil() as u32, req.scale);
    let mut links = Vec::new();
    {
        let mut doc = litehtml::Document::from_html(html, c, None, req.collapse.then_some(QUOTE_CSS)).ok()?;
        let _ = doc.render(width);
        let clip = litehtml::Position { x: 0.0, y: 0.0, width, height };
        doc.draw(litehtml::DrawContext::default(), 0.0, 0.0, Some(clip));
        if let Some(root) = doc.root() {
            for (n, url) in p.urls.iter().enumerate() {
                let Some(el) = root.select_one(&format!("#alarvi-lk{n}")) else { continue };
                let mut boxes = el.inline_boxes();
                if boxes.is_empty() {
                    boxes.push(el.placement());
                }
                for b in boxes.into_iter().filter(|b| b.width > 0.0 && b.height > 0.0 && b.y < height) {
                    links.push(Link { x: b.x, y: b.y, w: b.width, h: b.height, url: url.clone() });
                }
            }
        }
    }
    let (pw, ph) = (c.width(), c.height());
    // tiny-skia guarda RGBA premultiplicado: sobre el fondo (blanco, o el
    // gris oscuro de la app) basta sumar lo que falta de opacidad.
    let bg = if req.dark { [0x1f_u16, 0x1f, 0x1f] } else { [255, 255, 255] };
    let mut rgb = Vec::with_capacity(pw as usize * ph as usize * 3);
    for px in c.pixels().as_chunks::<4>().0 {
        let rest = 255 - px[3] as u16;
        rgb.extend_from_slice(&[0, 1, 2].map(|i| (px[i] as u16 + bg[i] * rest / 255).min(255) as u8));
    }
    // El lienzo grande no se guarda: la imagen ya va en `rgb`.
    c.resize_with_scale(1, 1, req.scale);
    Some(Rendered {
        id: req.id,
        gen: req.gen,
        width,
        px_width: pw,
        px_height: ph,
        scale: req.scale,
        rgb,
        truncated: full > MAX_HEIGHT,
        links,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respeta_utf8_aunque_el_meta_diga_latin1() {
        let html = "<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=iso-8859-1\"></head><body><p>Buenos días, creéis</p></body></html>";
        let clean = clean_html(html);
        assert!(clean.contains("Buenos días, creéis"), "{clean}");
        assert!(!clean.starts_with('\u{feff}'));
    }

    #[test]
    fn oscurece_conservando_el_tono() {
        assert_eq!(dark_rgb([255, 255, 255], false), [31, 31, 31]);
        assert!(dark_rgb([0, 0, 0], true)[0] > 220);
        // Un azul de enlace se aclara y sigue siendo azul.
        let blue = dark_rgb([11, 87, 208], true);
        assert!(blue[2] > blue[0] && blue[2] > blue[1] && blue[2] > 240 && blue[0] > 120, "{blue:?}");
        // Un botón amarillo se oscurece para que su texto, ya claro, se lea.
        let yellow = dark_rgb([245, 197, 24], false);
        assert!(yellow[0] < 150 && yellow[0] > yellow[2], "{yellow:?}");
    }

    #[test]
    fn colores_del_html_a_oscuro() {
        let h = dark_html(
            "<body bgcolor=\"#FFFFFF\" style=\"color:#000; background-color: rgb(255, 255, 255)\">\
             <a href=\"#abc\" class=\"white\" style=\"color: #0b57d0;border:1px solid #ccc\">x</a>\
             <style>.b { background: white; color: black } p{margin:0}</style><p>texto #fff blanco</p></body>",
        );
        assert!(h.contains("bgcolor=\"#1f1f1f\""), "{h}");
        assert!(!h.contains("rgb(255"), "{h}");
        assert!(h.contains("href=\"#abc\"") && h.contains("class=\"white\""), "{h}");
        assert!(!h.contains("#ccc") && !h.contains("#0b57d0"), "{h}");
        assert!(h.contains(".b { background: #1f1f1f; color: #ebebeb }"), "{h}");
        // El texto del correo no se toca.
        assert!(h.contains("<p>texto #fff blanco</p>"), "{h}");
    }

    #[test]
    fn oscurece_con_tildes_cerca_del_color() {
        // Retroceder 80 bytes desde el color puede caer en mitad de una «á».
        for pad in ["", "a"] {
            let h = format!("<p>{pad}{}</p><span style=\"color:#000\">x</span>", "á".repeat(60));
            assert!(dark_html(&h).contains("á"));
            let h = format!("<p title=\"{pad}{}\" style=\"color:#000\">x</p>", "é".repeat(40));
            assert!(!dark_html(&h).contains("#000"));
        }
    }

    #[test]
    fn parte_las_palabras_largas() {
        let long = "arn:aws:acm:eu-west-1:359669433631:certificate/5e0916ef-09c1-4ffe";
        let h = format!("<p title=\"{long}\">{long} corto</p><style>.a{{x:{long}}}</style>&amp;&amp;");
        let out = break_long_words(&h);
        assert!(out.contains("<wbr>"));
        // Ni en atributos ni en estilos.
        assert!(out.starts_with(&format!("<p title=\"{long}\">")));
        assert!(out.contains(&format!("<style>.a{{x:{long}}}</style>")));
        assert_eq!(out.replace("<wbr>", ""), h);
    }

    #[test]
    fn marca_los_enlaces() {
        let (h, urls) = mark_links("<p><a href=\"https://a.es/?x=1&amp;y=2\">a</a> <abbr>z</abbr> <A HREF='mailto:b@c.es' id=\"o\">b</A><a name=\"x\">c</a></p>");
        assert_eq!(urls, vec!["https://a.es/?x=1&y=2", "mailto:b@c.es"]);
        assert!(h.contains("<a id=\"alarvi-lk0\" href="));
        assert!(h.contains("<A id=\"alarvi-lk1\" HREF="));
        assert!(h.contains("<abbr>"));
    }

    #[test]
    fn pinta_y_situa_los_enlaces() {
        let (tx, rx) = channel();
        let (stx, srx) = channel();
        let v = HtmlView::new(move |r| tx.send(r).unwrap(), move |s| stx.send(s).unwrap());
        let html = "<html><body style=\"margin:0\"><p style=\"margin:0\">texto <a href=\"https://example.com/x\">enlace</a></p>\
                    <a href=\"https://example.com/y\" style=\"display:block;height:40px\">bloque</a>\
                    <div style=\"background:#ff0000;height:20px\"></div></body></html>";
        v.render(7, 1, Arc::new(html.into()), 300.0, 1.0, vec![], false, false);
        let r = rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        assert_eq!((r.id, r.px_width), (7, 300));
        assert!(!r.truncated);
        // Un píxel del bloque rojo, debajo de los enlaces.
        let y = r.px_height as usize - 10;
        let row = y * r.px_width as usize * 3;
        assert_eq!(&r.rgb[row + 30..row + 33], &[255, 0, 0]);
        let first = r.links.iter().find(|l| l.url.ends_with("/x")).unwrap();
        assert!(first.x > 10.0, "el enlace en línea empieza tras el texto: {}", first.x);
        assert_eq!(link_at(&r.links, first.x + 2.0, first.y + 2.0), Some("https://example.com/x"));
        assert_eq!(link_at(&r.links, 250.0, first.y + first.h + 10.0), Some("https://example.com/y"));
        assert_eq!(link_at(&r.links, 2.0, r.px_height as f32 - 5.0), None);
        // Seleccionar de la primera palabra al final de la línea del enlace.
        v.select(7, 1.0, first.y + 2.0, first.x + first.w - 1.0, first.y + 2.0);
        let s = srx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        assert!(s.text.starts_with("texto") && s.text.contains("enlac"), "{:?}", s.text);
        assert!(!s.rects.is_empty());
    }
}


