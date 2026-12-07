# litehtml (copia con parche)

Copia de [litehtml-rs](https://github.com/franzos/litehtml-rs) 0.2.6, licencia MIT, con un cambio en `src/pixbuf.rs`: `draw_image` escala cada imagen a la caja que le da la maquetación y a la escala de la pantalla. La versión publicada la pinta a su tamaño en píxeles y solo se ve un trozo recortado.

Se usa con `[patch.crates-io]` en el `Cargo.toml` del proyecto. Cuando la versión publicada lo corrija, se puede quitar esta copia.
