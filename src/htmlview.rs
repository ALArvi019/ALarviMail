//! Correos HTML pintados con su diseño, como en un navegador, pero sin
//! navegador: litehtml maqueta el HTML y el CSS y lo pinta en una imagen en
//! memoria (tiny-skia y cosmic-text), que la interfaz muestra tal cual.
//!
//! Todo ocurre en un hilo propio que guarda las fuentes del sistema entre un
//! correo y otro. La imagen se manda a la interfaz y el hilo se queda solo con
//! el HTML, para poder saber qué enlace hay bajo un clic.

use litehtml::pixbuf::PixbufContainer;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// Alto máximo que se pinta, en píxeles lógicos. Lo que pase de ahí se lee en
/// la vista de texto: una imagen más alta gastaría demasiada memoria.
const MAX_HEIGHT: f32 = 6000.0;

pub struct Rendered {
    pub id: i64,
    pub gen: u64,
    /// Tamaño lógico, el que ocupa en la interfaz.
    pub width: f32,
    pub height: f32,
    /// Píxeles reales, RGB sobre fondo blanco.
    pub px_width: u32,
    pub px_height: u32,
    pub rgb: Vec<u8>,
    /// El correo era más alto que lo pintado.
    pub truncated: bool,
}

enum Req {
    Render {
        id: i64,
        gen: u64,
        html: Arc<String>,
        width: f32,
        scale: f32,
        images: Vec<(String, Arc<Vec<u8>>)>,
    },
    Click {
        id: i64,
        x: f32,
        y: f32,
    },
}

pub struct HtmlView {
    tx: Sender<Req>,
}

impl HtmlView {
    /// `done` recibe cada imagen pintada y `link` la dirección de un enlace pulsado.
    pub fn new(
        done: impl Fn(Rendered) + Send + 'static,
        link: impl Fn(String) + Send + 'static,
    ) -> Self {
        let (tx, rx) = channel();
        let _ = std::thread::Builder::new()
            .name("html".into())
            .spawn(move || run(rx, done, link));
        HtmlView { tx }
    }

    pub fn render(
        &self,
        id: i64,
        gen: u64,
        html: Arc<String>,
        width: f32,
        scale: f32,
        images: Vec<(String, Arc<Vec<u8>>)>,
    ) {
        let _ = self.tx.send(Req::Render {
            id,
            gen,
            html,
            width,
            scale,
            images,
        });
    }

    /// Clic en `(x, y)`, en píxeles lógicos dentro del correo.
    pub fn click(&self, id: i64, x: f32, y: f32) {
        let _ = self.tx.send(Req::Click { id, x, y });
    }
}

/// Lo último pintado, para resolver los clics.
struct Current {
    id: i64,
    html: String,
    width: f32,
}

fn run(rx: Receiver<Req>, done: impl Fn(Rendered), link: impl Fn(String)) {
    let mut container: Option<PixbufContainer> = None;
    let mut had_images = false;
    let mut current: Option<Current> = None;
    while let Ok(mut req) = rx.recv() {
        // Al redimensionar llegan muchas peticiones seguidas: vale la última.
        while let Ok(next) = rx.try_recv() {
            match (&req, &next) {
                (Req::Render { .. }, Req::Render { .. }) => req = next,
                _ => {
                    handle(
                        req,
                        &mut container,
                        &mut had_images,
                        &mut current,
                        &done,
                        &link,
                    );
                    req = next;
                }
            }
        }
        handle(
            req,
            &mut container,
            &mut had_images,
            &mut current,
            &done,
            &link,
        );
    }
}

fn handle(
    req: Req,
    container: &mut Option<PixbufContainer>,
    had_images: &mut bool,
    current: &mut Option<Current>,
    done: &impl Fn(Rendered),
    link: &impl Fn(String),
) {
    match req {
        Req::Render {
            id,
            gen,
            html,
            width,
            scale,
            images,
        } => {
            let same = current.as_ref().is_some_and(|c| c.id == id);
            let html = if same {
                current.take().map(|c| c.html).unwrap_or_default()
            } else {
                litehtml::email::prepare_email_html(html.as_bytes(), None, None).html
            };
            // Las imágenes se quedan en el contenedor: se empieza otro si el
            // correo anterior las tenía, para no ir acumulándolas.
            if *had_images && !same {
                *container = None;
            }
            let c = container.get_or_insert_with(|| PixbufContainer::new_with_scale(1, 1, scale));
            *had_images |= !images.is_empty();
            for (url, bytes) in &images {
                c.load_image_data(url, bytes);
            }
            if let Some(r) = paint(c, id, gen, &html, width, scale) {
                done(r);
            }
            *current = Some(Current { id, html, width });
        }
        Req::Click { id, x, y } => {
            let (Some(cur), Some(c)) = (current.as_ref(), container.as_mut()) else {
                return;
            };
            if cur.id != id {
                return;
            }
            if let Ok(mut doc) = litehtml::Document::from_html(&cur.html, c, None, None) {
                let _ = doc.render(cur.width);
                doc.on_lbutton_down(x, y, x, y);
                doc.on_lbutton_up(x, y, x, y);
            }
            if let Some(url) = c.take_anchor_click() {
                link(url);
            }
        }
    }
}

fn paint(
    c: &mut PixbufContainer,
    id: i64,
    gen: u64,
    html: &str,
    width: f32,
    scale: f32,
) -> Option<Rendered> {
    c.resize_with_scale(width.ceil() as u32, 1, scale);
    let full = {
        let mut doc = litehtml::Document::from_html(html, c, None, None).ok()?;
        let _ = doc.render(width);
        doc.height()
    };
    let height = full.clamp(1.0, MAX_HEIGHT);
    c.resize_with_scale(width.ceil() as u32, height.ceil() as u32, scale);
    {
        let mut doc = litehtml::Document::from_html(html, c, None, None).ok()?;
        let _ = doc.render(width);
        let clip = litehtml::Position {
            x: 0.0,
            y: 0.0,
            width,
            height,
        };
        doc.draw(litehtml::DrawContext::default(), 0.0, 0.0, Some(clip));
    }
    let (pw, ph) = (c.width(), c.height());
    // tiny-skia guarda RGBA premultiplicado: sobre blanco basta sumar lo que falta de opacidad.
    let mut rgb = Vec::with_capacity(pw as usize * ph as usize * 3);
    for p in c.pixels().as_chunks::<4>().0 {
        let rest = 255 - p[3];
        rgb.extend_from_slice(&[
            p[0].saturating_add(rest),
            p[1].saturating_add(rest),
            p[2].saturating_add(rest),
        ]);
    }
    // El lienzo grande no se guarda: la imagen ya va en `rgb`.
    c.resize_with_scale(1, 1, scale);
    Some(Rendered {
        id,
        gen,
        width,
        height,
        px_width: pw,
        px_height: ph,
        rgb,
        truncated: full > MAX_HEIGHT,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinta_y_resuelve_enlaces() {
        let (tx, rx) = channel();
        let (ltx, lrx) = channel();
        let v = HtmlView::new(move |r| tx.send(r).unwrap(), move |u| ltx.send(u).unwrap());
        let html = "<html><body style=\"margin:0\"><a href=\"https://example.com/x\" style=\"display:block;height:40px\">enlace</a>\
                    <div style=\"background:#ff0000;height:20px\"></div></body></html>";
        v.render(7, 1, Arc::new(html.into()), 300.0, 1.0, vec![]);
        let r = rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        assert_eq!((r.id, r.px_width), (7, 300));
        assert!(r.height >= 60.0 && !r.truncated);
        // Un píxel del bloque rojo.
        let row = 50 * r.px_width as usize * 3;
        assert_eq!(&r.rgb[row + 30..row + 33], &[255, 0, 0]);
        v.click(7, 10.0, 10.0);
        assert_eq!(
            lrx.recv_timeout(std::time::Duration::from_secs(20))
                .unwrap(),
            "https://example.com/x"
        );
    }
}
