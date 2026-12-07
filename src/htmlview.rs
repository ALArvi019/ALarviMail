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
const ICON_MAX: f32 = 64.0;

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
    pub height: f32,
    /// Píxeles reales, RGB sobre fondo blanco.
    pub px_width: u32,
    pub px_height: u32,
    pub rgb: Vec<u8>,
    /// El correo era más alto que lo pintado.
    pub truncated: bool,
    pub links: Vec<Link>,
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
    tx: Sender<Req>,
}

impl HtmlView {
    /// `done` recibe cada correo pintado.
    pub fn new(done: impl Fn(Rendered) + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let _ = std::thread::Builder::new().name("html".into()).spawn(move || run(rx, done));
        HtmlView { tx }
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
        let _ = self.tx.send(Req { id, gen, html, width, scale, images, dark, collapse });
    }
}

/// El correo ya preparado: HTML saneado con un `id` en cada enlace y en
/// cada imagen, las direcciones de los enlaces y cuántas imágenes hay.
struct Prepared {
    id: i64,
    html: String,
    urls: Vec<String>,
    imgs: usize,
}

fn run(rx: Receiver<Req>, done: impl Fn(Rendered)) {
    let mut container: Option<PixbufContainer> = None;
    let mut had_images = false;
    let mut prepared: Option<Prepared> = None;
    while let Ok(mut req) = rx.recv() {
        // Al redimensionar llegan muchas peticiones seguidas: vale la última.
        while let Ok(next) = rx.try_recv() {
            req = next;
        }
        let same = prepared.as_ref().is_some_and(|p| p.id == req.id);
        if !same {
            let clean = litehtml::email::prepare_email_html(req.html.as_bytes(), None, None).html;
            let (html, urls) = mark_links(&clean);
            let (html, imgs) = mark_images(&html);
            prepared = Some(Prepared { id: req.id, html, urls, imgs });
        }
        // Las imágenes se quedan en el contenedor: se empieza otro si el
        // correo anterior las tenía, para no ir acumulándolas.
        if had_images && !same {
            container = None;
            had_images = false;
        }
        let c = container.get_or_insert_with(|| PixbufContainer::new_with_scale(1, 1, req.scale));
        had_images |= !req.images.is_empty();
        for (url, bytes) in &req.images {
            c.load_image_data(url, bytes);
        }
        if let Some(p) = &prepared {
            if let Some(r) = paint(c, &req, p) {
                done(r);
            }
        }
    }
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

/// Pone `id="alarvi-imN"` en cada `<img>`, para no tocar sus colores en el
/// modo oscuro. Devuelve cuántas ha marcado.
fn mark_images(html: &str) -> (String, usize) {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len() + 128);
    let mut n = 0;
    let mut last = 0;
    let mut from = 0;
    while let Some(i) = lower[from..].find("<img").map(|i| i + from) {
        from = i + 4;
        if !lower[from..].starts_with(|c: char| c.is_whitespace() || c == '/' || c == '>') || n >= MAX_LINKS {
            continue;
        }
        out.push_str(&html[last..i + 4]);
        out.push_str(&format!(" id=\"alarvi-im{n}\""));
        last = i + 4;
        n += 1;
    }
    out.push_str(&html[last..]);
    (out, n)
}

/// Modo oscuro de un píxel: se invierte su luminosidad (HSL) y se conservan
/// el tono y la saturación. El blanco queda en el gris de fondo de la app,
/// el negro en texto claro, y los colores vivos cambian poco.
fn darken_pixel(px: &mut [u8]) {
    const LOW: f32 = 0.122; // #1f1f1f
    const HIGH: f32 = 0.92;
    let [r, g, b] = [px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0];
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let l2 = LOW + (1.0 - l) * (HIGH - LOW);
    let d = max - min;
    if d < 1e-3 {
        let v = (l2 * 255.0).round() as u8;
        px.copy_from_slice(&[v, v, v]);
        return;
    }
    // Misma saturación con la luminosidad nueva.
    let sat = d / (1.0 - (2.0 * l - 1.0).abs()).max(1e-3);
    let c2 = (1.0 - (2.0 * l2 - 1.0).abs()) * sat.min(1.0);
    let m2 = l2 - c2 / 2.0;
    for (i, v) in [r, g, b].into_iter().enumerate() {
        px[i] = ((m2 + c2 * (v - min) / d).clamp(0.0, 1.0) * 255.0).round() as u8;
    }
}

fn paint(c: &mut PixbufContainer, req: &Req, p: &Prepared) -> Option<Rendered> {
    c.resize_with_scale(req.width.ceil() as u32, 1, req.scale);
    let (width, full) = {
        let mut doc = litehtml::Document::from_html(&p.html, c, None, req.collapse.then_some(QUOTE_CSS)).ok()?;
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
    // Zonas de las imágenes, que en modo oscuro se dejan como están.
    let mut photos: Vec<litehtml::Position> = Vec::new();
    {
        let mut doc = litehtml::Document::from_html(&p.html, c, None, req.collapse.then_some(QUOTE_CSS)).ok()?;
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
            if req.dark {
                for n in 0..p.imgs {
                    if let Some(el) = root.select_one(&format!("#alarvi-im{n}")) {
                        let b = el.placement();
                        // Los iconos pequeños (flechas, bombillas, avatares) se pasan a
                        // oscuro con el resto: suelen ser glifos sobre transparente.
                        if (b.width > ICON_MAX || b.height > ICON_MAX) && b.y < height {
                            photos.push(b);
                        }
                    }
                }
            }
        }
    }
    let (pw, ph) = (c.width(), c.height());
    // tiny-skia guarda RGBA premultiplicado: sobre blanco basta sumar lo que falta de opacidad.
    let mut rgb = Vec::with_capacity(pw as usize * ph as usize * 3);
    for px in c.pixels().as_chunks::<4>().0 {
        let rest = 255 - px[3];
        rgb.extend_from_slice(&[px[0].saturating_add(rest), px[1].saturating_add(rest), px[2].saturating_add(rest)]);
    }
    if req.dark {
        // Las zonas de las imágenes en píxeles reales, fila a fila.
        let k = req.scale;
        let rects: Vec<(usize, usize, usize, usize)> = photos
            .iter()
            .map(|b| ((b.x * k).max(0.0) as usize, (b.y * k).max(0.0) as usize, ((b.x + b.width) * k) as usize, ((b.y + b.height) * k) as usize))
            .collect();
        let pw = pw as usize;
        for (y, row) in rgb.chunks_exact_mut(pw * 3).enumerate() {
            let skip: Vec<(usize, usize)> = rects.iter().filter(|r| y >= r.1 && y < r.3).map(|r| (r.0, r.2)).collect();
            for (x, px) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                if !skip.iter().any(|&(a, b)| x >= a && x < b) {
                    darken_pixel(px);
                }
            }
        }
    }
    // El lienzo grande no se guarda: la imagen ya va en `rgb`.
    c.resize_with_scale(1, 1, req.scale);
    Some(Rendered {
        id: req.id,
        gen: req.gen,
        width,
        height,
        px_width: pw,
        px_height: ph,
        rgb,
        truncated: full > MAX_HEIGHT,
        links,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oscurece_conservando_el_tono() {
        let mut white = [255, 255, 255];
        darken_pixel(&mut white);
        assert_eq!(white, [31, 31, 31]);
        let mut black = [0, 0, 0];
        darken_pixel(&mut black);
        assert!(black[0] > 220);
        // Un azul de enlace se aclara y sigue siendo azul.
        let mut blue = [11, 87, 208];
        darken_pixel(&mut blue);
        assert!(blue[2] > blue[0] && blue[2] > blue[1] && blue[2] > 208, "{blue:?}");
        let (h, n) = mark_images("<IMG src=a><imgx><img/><p>");
        assert_eq!(n, 2);
        assert!(h.starts_with("<IMG id=\"alarvi-im0\" src=a>"));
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
        let v = HtmlView::new(move |r| tx.send(r).unwrap());
        let html = "<html><body style=\"margin:0\"><p style=\"margin:0\">texto <a href=\"https://example.com/x\">enlace</a></p>\
                    <a href=\"https://example.com/y\" style=\"display:block;height:40px\">bloque</a>\
                    <div style=\"background:#ff0000;height:20px\"></div></body></html>";
        v.render(7, 1, Arc::new(html.into()), 300.0, 1.0, vec![], false, false);
        let r = rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        assert_eq!((r.id, r.px_width), (7, 300));
        assert!(!r.truncated);
        // Un píxel del bloque rojo, debajo de los enlaces.
        let y = r.height as usize - 10;
        let row = y * r.px_width as usize * 3;
        assert_eq!(&r.rgb[row + 30..row + 33], &[255, 0, 0]);
        let first = r.links.iter().find(|l| l.url.ends_with("/x")).unwrap();
        assert!(first.x > 10.0, "el enlace en línea empieza tras el texto: {}", first.x);
        assert_eq!(link_at(&r.links, first.x + 2.0, first.y + 2.0), Some("https://example.com/x"));
        assert_eq!(link_at(&r.links, 250.0, first.y + first.h + 10.0), Some("https://example.com/y"));
        assert_eq!(link_at(&r.links, 2.0, r.height - 5.0), None);
    }
}

#[cfg(test)]
mod volcado {
    use super::*;
    #[test]
    #[ignore]
    fn volcar_con_imagenes() {
        let html = std::fs::read_to_string(std::env::var("HTML").unwrap()).unwrap();
        let imgs: Vec<(String, Arc<Vec<u8>>)> = crate::images::sources(&html)
            .into_iter()
            .filter_map(|u| crate::images::download(&u).map(|b| (u, Arc::new(b))))
            .collect();
        eprintln!("imagenes {}", imgs.len());
        let (tx, rx) = channel();
        let v = HtmlView::new(move |r| tx.send(r).unwrap());
        v.render(1, 1, Arc::new(html), 700.0, 1.0, imgs, std::env::var("OSCURO").is_ok(), true);
        let r = rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
        image::save_buffer(std::env::var("OUT").unwrap(), &r.rgb, r.px_width, r.px_height, image::ColorType::Rgb8).unwrap();
    }
}
