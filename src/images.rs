//! Imágenes de un correo, solo cuando se piden: las remotas se descargan en un
//! hilo corto y las incrustadas (cid:) llegan del servidor por el hilo de la
//! cuenta. Se reducen a un tamaño de lectura y se liberan al cambiar de mensaje.

use std::io::Read;

/// Ancho máximo al que se reduce cada imagen.
pub const MAX_WIDTH: u32 = 600;
/// Alto máximo, para que una imagen larguísima no se coma la memoria.
pub const MAX_HEIGHT: u32 = 1600;
/// Cuántas imágenes como mucho por mensaje.
pub const MAX_IMAGES: usize = 12;
const MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Imagen ya decodificada y reducida, en RGBA.
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Direcciones de las etiquetas <img> del HTML, en orden y sin repetir.
pub fn sources(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut pos = 0;
    while let Some(i) = lower[pos..].find("<img") {
        let start = pos + i;
        let end = lower[start..].find('>').map(|e| start + e).unwrap_or(lower.len());
        pos = end.max(start + 4);
        let tag = &html[start..end];
        let tl = &lower[start..end];
        let Some(si) = tl.find("src=") else { continue };
        let rest = &tag[si + 4..];
        let src = match rest.chars().next() {
            Some(q @ ('"' | '\'')) => rest[1..].split(q).next().unwrap_or(""),
            _ => rest.split(|c: char| c.is_whitespace() || c == '>').next().unwrap_or(""),
        };
        let src = src.replace("&amp;", "&");
        if !src.is_empty() && !out.contains(&src) {
            out.push(src);
        }
        if out.len() >= MAX_IMAGES * 2 {
            break;
        }
    }
    out
}

/// Descarga una imagen remota con límite de tamaño y tiempo.
pub fn download(url: &str) -> Option<Vec<u8>> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return None;
    }
    use ureq::tls::{TlsConfig, TlsProvider};
    // El TLS del sistema (native-tls), el mismo que usa el resto de la app.
    // Sin esto ureq intenta Rustls, que no está compilado, y aborta.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).build())
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .build()
        .into();
    let resp = agent.get(url).call().ok()?;
    let mut buf = Vec::new();
    resp.into_body().into_reader().take(MAX_BYTES).read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// Decodifica y reduce. Las de 2 píxeles o menos (de seguimiento) se descartan.
pub fn decode(bytes: &[u8]) -> Option<Decoded> {
    let img = image::load_from_memory(bytes).ok()?;
    if img.width() <= 2 || img.height() <= 2 {
        return None;
    }
    let img = if img.width() > MAX_WIDTH || img.height() > MAX_HEIGHT {
        img.resize(MAX_WIDTH, MAX_HEIGHT, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Some(Decoded { width: rgba.width(), height: rgba.height(), rgba: rgba.into_raw() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuentes() {
        let html = r#"<p><img src="https://example.com/a.png?x=1&amp;y=2" alt="a"><IMG SRC='cid:logo@x'><img src=https://example.com/a.png?x=1&y=2></p>"#;
        assert_eq!(sources(html), vec!["https://example.com/a.png?x=1&y=2".to_string(), "cid:logo@x".to_string()]);
    }

    #[test]
    fn decodifica_y_reduce() {
        let mut png = Vec::new();
        let img = image::RgbaImage::from_pixel(1200, 300, image::Rgba([255, 0, 0, 255]));
        image::DynamicImage::ImageRgba8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let d = decode(&png).unwrap();
        assert_eq!((d.width, d.height), (600, 150));
        let pixel = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 0]));
        let mut tiny = Vec::new();
        image::DynamicImage::ImageRgba8(pixel).write_to(&mut std::io::Cursor::new(&mut tiny), image::ImageFormat::Png).unwrap();
        assert!(decode(&tiny).is_none());
    }
}
