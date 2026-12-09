//! ALarviMail: cliente de correo nativo para Linux, ligero y con estilo Gmail.

mod badge;
mod config;
mod plugins;
mod htmlview;
mod ics;
mod i18n;
mod images;
mod instance;
mod mail;
mod oauth;
mod rich;
mod secrets;
mod store;
mod util;
mod worker;

use config::{Account, AuthKind, Config, SmtpSecurity};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;
use store::View;
use i18n::{f as tf, t};
use worker::{Cmd, Event};

slint::include_modules!();

const PAGE: u32 = 150;
const MAX_BODY_CHARS: usize = 120_000;

const TONES: [&str; 10] = [
    "#1a73e8", "#d93025", "#188038", "#e37400", "#9334e6", "#007b83", "#c5221f", "#3949ab", "#b06000", "#5f6368",
];

fn parse_color(hex: &str) -> slint::Color {
    let h = hex.trim_start_matches('#');
    let v = u32::from_str_radix(h, 16).unwrap_or(0x1a73e8);
    slint::Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// Color estable para el avatar de cada remitente.
fn tone_for(s: &str) -> slint::Color {
    let mut h: u32 = 2166136261;
    for b in s.bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    parse_color(TONES[(h % TONES.len() as u32) as usize])
}

/// «Cliente: Ana, Luis y 3 más», para elegir la lista al redactar.
fn list_label(l: &config::RecipientList) -> SharedString {
    let people: Vec<String> = util::parse_addresses(&l.to)
        .into_iter()
        .chain(util::parse_addresses(&l.cc))
        .map(|(n, a)| if n.is_empty() { a } else { n.split_whitespace().next().unwrap_or(&n).to_string() })
        .collect();
    let shown = people.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    let more = people.len().saturating_sub(3);
    if more > 0 { format!("{}: {shown} y {more} más", l.name) } else { format!("{}: {shown}", l.name) }.into()
}

/// Decodifica en un hilo corto y añade las imágenes al mensaje abierto.
fn decode_images(id: i64, blobs: Vec<Vec<u8>>) {
    let _ = std::thread::Builder::new().name("decodificar".into()).spawn(move || {
        let decoded: Vec<images::Decoded> = blobs.iter().filter_map(|b| images::decode(b)).take(images::MAX_IMAGES).collect();
        drop(blobs);
        let _ = slint::invoke_from_event_loop(move || {
            with(|s| {
                if s.images_for != Some(id) {
                    return;
                }
                let ui = s.ui();
                let model = ui.get_r_images();
                if let Some(vm) = model.as_any().downcast_ref::<VecModel<slint::Image>>() {
                    for d in decoded {
                        if vm.row_count() >= images::MAX_IMAGES {
                            break;
                        }
                        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&d.rgba, d.width, d.height);
                        vm.push(slint::Image::from_rgba8(buf));
                    }
                }
                ui.set_r_images_loading(false);
            });
        });
    });
}

/// Hora de envío de las opciones de programar: en una hora, mañana a las 8
/// o el lunes a las 8, en hora local.
fn schedule_time(opt: i32) -> i64 {
    use chrono::{Datelike, Duration as D, Local, TimeZone, Weekday};
    let now = Local::now();
    let at8 = |d: chrono::NaiveDate| {
        Local.from_local_datetime(&d.and_hms_opt(8, 0, 0).unwrap()).earliest().map(|t| t.timestamp()).unwrap_or(0)
    };
    match opt {
        1 => at8(now.date_naive() + D::days(1)),
        2 => {
            let mut d = now.date_naive() + D::days(1);
            while d.weekday() != Weekday::Mon {
                d += D::days(1);
            }
            at8(d)
        }
        _ => now.timestamp() + 3600,
    }
}

/// Cambia la escala de una ventana sin tocar su tamaño en pantalla: con la
/// escala nueva cabe más o menos interfaz en los mismos píxeles.
fn zoom_window(w: &slint::Window, base: f32, zoom: i32) {
    use slint::platform::WindowEvent;
    let scale_factor = base * (100 + zoom) as f32 / 100.0;
    w.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
    let size = slint::LogicalSize::from_physical(w.size(), scale_factor);
    w.dispatch_event(WindowEvent::Resized { size });
}

/// Una dirección como se escribe en la cabecera, con el nombre entre
/// comillas si lleva comas.
fn format_address(name: &str, addr: &str) -> String {
    if name.is_empty() {
        addr.to_string()
    } else if name.contains([',', ';', '"']) {
        format!("\"{}\" <{addr}>", name.replace('"', ""))
    } else {
        format!("{name} <{addr}>")
    }
}

fn join_addresses(list: &[(String, String)]) -> String {
    if list.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = list.iter().map(|(n, a)| format_address(n, a)).collect();
    format!("{}, ", parts.join(", "))
}

/// Direcciones en minúsculas, para comparar listas sin fijarse en el orden.
fn address_set(s: &str) -> std::collections::BTreeSet<String> {
    util::parse_addresses(s).into_iter().map(|(_, a)| a.to_lowercase()).collect()
}

fn valid_address(a: &str) -> bool {
    match a.split_once('@') {
        Some((user, host)) => !user.is_empty() && host.contains('.') && !host.ends_with('.') && !a.contains(char::is_whitespace),
        None => false,
    }
}

/// Personas de un campo Para, Cc o Cco, para pintarlas como chips.
fn address_chips(s: &str) -> Vec<AddrChip> {
    util::parse_addresses(s)
        .into_iter()
        .map(|(name, addr)| AddrChip {
            initial: initial_of(if name.is_empty() { &addr } else { &name }).into(),
            tone: tone_for(&addr.to_lowercase()),
            valid: valid_address(&addr),
            name: name.into(),
            addr: addr.into(),
        })
        .collect()
}

fn compose_field(cw: &ComposeWindow, field: &str) -> String {
    match field {
        "cc" => cw.get_c_cc(),
        "bcc" => cw.get_c_bcc(),
        _ => cw.get_c_to(),
    }
    .to_string()
}

fn compose_field_set(cw: &ComposeWindow, field: &str, v: &str) {
    match field {
        "cc" => cw.set_c_cc(v.into()),
        "bcc" => cw.set_c_bcc(v.into()),
        _ => cw.set_c_to(v.into()),
    }
}

fn compose_draft(cw: &ComposeWindow, field: &str) -> String {
    match field {
        "cc" => cw.get_c_cc_draft(),
        "bcc" => cw.get_c_bcc_draft(),
        _ => cw.get_c_to_draft(),
    }
    .to_string()
}

fn compose_draft_set(cw: &ComposeWindow, field: &str, v: &str) {
    match field {
        "cc" => cw.set_c_cc_draft(v.into()),
        "bcc" => cw.set_c_bcc_draft(v.into()),
        _ => cw.set_c_to_draft(v.into()),
    }
}

/// Convierte lo escrito en el campo en chips.
fn commit_draft(cw: &ComposeWindow, field: &str) {
    let draft = compose_draft(cw, field);
    if !draft.trim().is_empty() {
        compose_field_set(cw, field, &merge_addresses(&compose_field(cw, field), &draft));
    }
    compose_draft_set(cw, field, "");
}

/// El campo entero: los chips más lo que aún se está escribiendo.
fn compose_full(cw: &ComposeWindow, field: &str) -> String {
    merge_addresses(&compose_field(cw, field), &compose_draft(cw, field))
}

/// Añade a una lista de direcciones las de `extra` que aún no estén.
fn merge_addresses(current: &str, extra: &str) -> String {
    let mut out = util::parse_addresses(current);
    for (name, addr) in util::parse_addresses(extra) {
        if !out.iter().any(|(_, a)| a.eq_ignore_ascii_case(&addr)) {
            out.push((name, addr));
        }
    }
    join_addresses(&out)
}

/// Markdown de `rich` a texto con estilos. Si Slint no lo acepta, texto plano.
fn styled(md: &str, plain: &str) -> slint::StyledText {
    slint::StyledText::from_markdown(md).unwrap_or_else(|_| {
        let t: String = plain.chars().take(MAX_BODY_CHARS).collect();
        slint::StyledText::from_plain_text(&t)
    })
}

fn initial_of(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "?".into())
}

#[derive(Default)]
struct ComposeCtx {
    in_reply_to: String,
    references: String,
    quoted_html: String,
    quoted_text: String,
    attachments: Vec<String>,
    /// Borrador del servidor que se está editando, para sustituirlo o borrarlo.
    draft_id: Option<i64>,
}

struct State {
    ui: slint::Weak<AppWindow>,
    /// Tema oscuro aplicado ahora mismo.
    dark: bool,
    /// Escala que da el sistema a la ventana, y el ajuste del usuario sobre ella en %.
    base_scale: f32,
    zoom: i32,
    /// Lista de destinatarios elegida al redactar, para avisar si se cambia.
    compose_list: Option<usize>,
    /// Lo que se iba a hacer cuando saltó el aviso de lista cambiada:
    /// -1 enviar, otro valor programar con esa opción.
    after_list: Option<i32>,
    cfg: Config,
    db: rusqlite::Connection,
    workers: HashMap<String, Sender<Cmd>>,
    sink: worker::EventSink,
    account: String,
    view: View,
    nav_key: String,
    unread_only: bool,
    search: String,
    search_seq: u64,
    server_ids: Vec<i64>,
    limit: u32,
    rows: Rc<VecModel<MsgRow>>,
    row_ids: Vec<i64>,
    selected: Option<i64>,
    compose: ComposeCtx,
    statuses: HashMap<String, String>,
    form_account: Option<String>,
    /// Traducción del mensaje abierto y si se está mostrando.
    translation: Option<(i64, String)>,
    show_translation: bool,
    /// Ventana de redacción, solo mientras está abierta.
    cw: Option<ComposeWindow>,
    /// Mensajes marcados para acciones en lote, y el último clic para Mayús.
    checked: Vec<i64>,
    anchor: Option<i64>,
    /// Icono de la bandeja del sistema, si está activado.
    tray: Option<Tray>,
    /// Mensaje cuyas imágenes se están mostrando.
    images_for: Option<i64>,
    /// Vista con diseño de los correos HTML: el hilo que los pinta, el
    /// mensaje y su HTML, si se está viendo como texto, sus imágenes y lo
    /// último pedido, para no repetir.
    html_view: Option<htmlview::HtmlView>,
    html_src: Option<(i64, Arc<String>)>,
    html_for: Option<i64>,
    html_text: bool,
    html_imgs: Vec<(String, Arc<Vec<u8>>)>,
    html_key: Option<(i64, i32, i32, usize, bool)>,
    html_gen: u64,
    body_width: f32,
    /// Enlaces del correo pintado y cuánto se ha encogido para caber.
    html_links: Vec<htmlview::Link>,
    html_ratio: f32,
    /// Citas y firmas desplegadas en el correo abierto.
    html_quotes: bool,
    /// Mensajes cuya conversación ya se ha pedido al servidor.
    thread_asked: std::collections::HashSet<i64>,
    /// Complementos instalados, sus botones para el mensaje abierto y de qué mensaje son.
    plugins: Arc<Vec<plugins::Plugin>>,
    plugin_buttons: Vec<plugins::Button>,
    plugin_for: Option<i64>,
    toast_timer: Option<slint::Timer>,
    /// Mensaje al que ya se ha bajado en el lector, y si se ha vuelto a
    /// bajar con su correo con diseño ya pintado.
    scrolled_to: Option<i64>,
    html_painted: Option<i64>,
    /// Bandeja de salida: comprobación periódica y envíos en marcha.
    outbox_timer: Option<slint::Timer>,
    in_flight: std::collections::HashSet<i64>,
    /// Mensajes pendientes de confirmar su borrado definitivo.
    pending_delete: Vec<i64>,
    /// Por cuenta: última sincronización correcta y si la última vez falló.
    synced: HashMap<String, i64>,
    /// Cuenta atrás del envío en curso.
    send_timer: Option<slint::Timer>,
    send_left: u32,
    failed: HashMap<String, bool>,
    /// Texto anterior al último cambio de la IA, para deshacerlo.
    ai_undo: Option<String>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

impl State {
    fn ui(&self) -> AppWindow {
        self.ui.upgrade().expect("ventana")
    }

    /// Alterna entre el original y la traducción del mensaje abierto. La
    /// traducción la hace el comando externo de `translate_command`, en un hilo.
    fn translate(&mut self) {
        let Some(id) = self.selected else { return };
        if self.show_translation {
            self.show_translation = false;
            self.show_message(id);
            return;
        }
        if matches!(&self.translation, Some((tid, _)) if *tid == id) {
            self.show_translation = true;
            self.show_message(id);
            return;
        }
        let Some(cmd) = self.cfg.ai_command.clone().filter(|c| !c.trim().is_empty()) else { return };
        let Some(text) = store::get_full(&self.db, id).and_then(|f| f.body_text) else { return };
        let text: String = text.chars().take(MAX_BODY_CHARS).collect();
        // En inglés, si no se ha elegido otro idioma de destino, se traduce al inglés.
        let target = if i18n::english() && self.cfg.translate_to == "español" { "English".to_string() } else { self.cfg.translate_to.clone() };
        let text = if i18n::english() {
            format!(
                "Translate the email at the end into {target}. If it is already in that language, return it unchanged. Reply only with the translation, without comments or quotes, keeping paragraphs, lists and links.\n\nEmail:\n{text}"
            )
        } else {
            format!(
                "Traduce al {target} el correo que va al final. Si ya está en ese idioma, devuélvelo tal cual. Responde solo con la traducción, sin comentarios ni comillas, conservando párrafos, listas y enlaces.\n\nCorreo:\n{text}"
            )
        };
        self.ui().set_r_translating(true);
        std::thread::spawn(move || {
            let result = util::run_filter(&cmd, &text);
            let _ = slint::invoke_from_event_loop(move || {
                with(|s| {
                    if s.selected != Some(id) {
                        return;
                    }
                    let ui = s.ui();
                    ui.set_r_translating(false);
                    match result {
                        Ok(t) if !t.trim().is_empty() => {
                            s.translation = Some((id, t));
                            s.show_translation = true;
                            s.show_message(id);
                        }
                        Ok(_) => ui.set_error(t("La traducción ha llegado vacía").into()),
                        Err(e) => ui.set_error(tf("No se pudo traducir: {}", &[&e]).into()),
                    }
                });
            });
        });
    }

    fn account_ids(&self) -> Vec<String> {
        if self.account.is_empty() {
            self.cfg.accounts.iter().map(|a| a.id.clone()).collect()
        } else {
            vec![self.account.clone()]
        }
    }

    fn send_to(&self, account: &str, cmd: Cmd) {
        if let Some(tx) = self.workers.get(account) {
            let _ = tx.send(cmd);
        }
    }

    fn start_workers(&mut self) {
        for acc in self.cfg.accounts.clone() {
            self.start_worker(acc);
        }
    }

    fn start_worker(&mut self, acc: Account) {
        if let Some(old) = self.workers.remove(&acc.id) {
            let _ = old.send(Cmd::Shutdown);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let settings = worker::Settings {
            initial_messages: self.cfg.initial_messages,
            poll: Duration::from_secs(self.cfg.poll_minutes.max(1) * 60),
            notifications: self.cfg.notifications,
            google_client_id: self.cfg.google_oauth.as_ref().map(|g| g.client_id.clone()).unwrap_or_default(),
        };
        let _ = tx.send(Cmd::SyncAll);
        let tx_idle = tx.clone();
        self.workers.insert(acc.id.clone(), tx);
        worker::spawn(acc, settings, rx, tx_idle, self.sink.clone());
    }

    fn is_dark(&self) -> bool {
        match self.cfg.theme.as_str() {
            "dark" => true,
            "light" => false,
            _ => system_prefers_dark(),
        }
    }

    /// Guarda y aplica un tamaño de interfaz nuevo.
    fn set_zoom(&mut self, pct: i32) {
        self.zoom = pct.clamp(-50, 100);
        self.cfg.zoom = Some(self.zoom);
        self.cfg.scale = None;
        let _ = self.cfg.save();
        self.ui().set_zoom(self.zoom);
        self.apply_zoom();
    }

    /// Aplica el tamaño elegido a las ventanas abiertas, al momento.
    fn apply_zoom(&self) {
        zoom_window(self.ui().window(), self.base_scale, self.zoom);
        if let Some(cw) = &self.cw {
            zoom_window(cw.window(), self.base_scale, self.zoom);
        }
    }

    /// Pide pintar con su diseño el correo abierto, si hace falta.
    fn request_html(&mut self) {
        let Some((id, src)) = self.html_src.clone() else { return };
        if self.selected != Some(id) || self.html_text || self.body_width < 50.0 {
            return;
        }
        let scale = self.ui().window().scale_factor();
        let dark = self.dark && !self.cfg.light_body;
        // Ancho entero en píxeles de pantalla, para pintar uno a uno.
        let width = ((self.body_width * scale).floor() / scale).floor();
        let key = (id, width as i32, (scale * 100.0).round() as i32, self.html_imgs.len() * 2 + self.html_quotes as usize, dark);
        if self.html_key == Some(key) {
            return;
        }
        self.html_key = Some(key);
        self.html_gen += 1;
        let view = self.html_view.get_or_insert_with(|| {
            htmlview::HtmlView::new(
                |r| {
                    let _ = slint::invoke_from_event_loop(move || {
                        with(|s| s.html_done(r));
                    });
                },
                |sel| {
                    let _ = slint::invoke_from_event_loop(move || {
                        with(|s| s.html_selected(sel));
                    });
                },
            )
        });
        view.render(id, self.html_gen, src, width, scale, self.html_imgs.clone(), dark, !self.html_quotes);
    }

    /// El enlace bajo `(x, y)` del correo pintado, en coordenadas de la interfaz.
    fn html_link(&self, x: f32, y: f32) -> Option<&str> {
        htmlview::link_at(&self.html_links, x * self.html_ratio, y * self.html_ratio)
    }

    /// Texto seleccionado en el correo con diseño: se marca y queda para copiarlo.
    fn html_selected(&mut self, sel: htmlview::Selected) {
        if self.html_src.as_ref().map(|x| x.0) != Some(sel.id) {
            return;
        }
        let k = self.html_ratio.max(0.01);
        let rects: Vec<SelRect> = sel.rects.iter().map(|&(x, y, w, h)| SelRect { x: x / k, y: y / k, w: w / k, h: h / k }).collect();
        let ui = self.ui();
        ui.set_r_sel_rects(ModelRc::new(VecModel::from(rects)));
        ui.set_r_sel_text(sel.text.into());
    }

    fn clear_selection(&self) {
        let ui = self.ui();
        ui.set_r_sel_rects(ModelRc::default());
        ui.set_r_sel_text(SharedString::new());
    }

    fn open_html_link(&mut self, url: String) {
        let lower = url.to_ascii_lowercase();
        if lower.starts_with("mailto:") {
            self.remote(&url);
        } else if lower.starts_with("https://") || lower.starts_with("http://") {
            util::open_url(&url);
        }
    }

    fn html_done(&mut self, r: htmlview::Rendered) {
        if self.selected != Some(r.id) || r.gen != self.html_gen || self.html_text {
            return;
        }
        if r.is_failed() {
            // Se queda en texto: el correo no se ha podido pintar con su diseño.
            self.html_text = true;
            self.html_off();
            return;
        }
        let buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::clone_from_slice(&r.rgb, r.px_width, r.px_height);
        drop(r.rgb);
        // El tamaño en la interfaz sale de los píxeles reales, para que la
        // imagen vaya uno a uno con la pantalla: si no, se reescala y las
        // letras se ven con dientes de sierra. Un correo más ancho que el
        // hueco sí se encoge.
        let natural_w = r.px_width as f32 / r.scale.max(0.1);
        let natural_h = r.px_height as f32 / r.scale.max(0.1);
        // Se tolera un píxel de más por el redondeo: mejor recortarlo que reescalar.
        let shown = if natural_w <= self.body_width + 1.5 { natural_w } else { self.body_width.max(1.0) };
        let k = shown / natural_w;
        self.html_ratio = r.width / shown;
        self.html_links = r.links;
        let ui = self.ui();
        ui.set_r_html_img(slint::Image::from_rgb8(buf));
        ui.set_r_html_dark(self.html_key.is_some_and(|k| k.4));
        ui.set_r_html_w(shown);
        ui.set_r_html_h(natural_h * k);
        ui.set_r_html_cut(r.truncated);
        ui.set_r_html_pending(false);
        ui.set_r_html_on(true);
        self.clear_selection();
        // Con el correo pintado el contenido crece: se vuelve a bajar hasta
        // el mensaje cuando la interfaz ya lo ha colocado.
        if self.html_painted != Some(r.id) {
            self.html_painted = Some(r.id);
            slint::Timer::single_shot(Duration::from_millis(30), || {
                with(|s| {
                    let ui = s.ui();
                    ui.set_r_scroll_seq(ui.get_r_scroll_seq() + 1);
                });
            });
        }

    }

    /// Descarga y muestra las imágenes del mensaje abierto. Con `ask`, si el
    /// remitente aún no está en la lista de confianza, pregunta si mostrarlas siempre.
    fn load_images(&mut self, ask: bool) {
        let Some(id) = self.selected else { return };
        let Some(full) = store::get_full(&self.db, id) else { return };
        let Some(html) = full.body_html else { return };
        let srcs = images::sources(&html);
        let cids: Vec<String> = srcs.iter().filter_map(|u| u.strip_prefix("cid:").map(String::from)).collect();
        let remote: Vec<String> = srcs.into_iter().filter(|u| u.starts_with("http")).collect();
        self.images_for = Some(id);
        let ui = self.ui();
        ui.set_r_images(ModelRc::new(VecModel::<slint::Image>::default()));
        ui.set_r_images_loading(true);
        let addr = full.row.from_addr.to_lowercase();
        if ask && !addr.is_empty() && !self.cfg.images_from.contains(&addr) {
            ui.set_r_ask_images(full.row.from_addr.clone().into());
        }
        if !cids.is_empty() {
            self.send_to(&full.row.account, Cmd::InlineImages { id, cids });
        }
        let html_mode = self.html_src.as_ref().map(|x| x.0) == Some(id);
        if !remote.is_empty() {
            let _ = std::thread::Builder::new().name("imagenes".into()).spawn(move || {
                let got: Vec<(String, Vec<u8>)> =
                    remote.into_iter().take(images::MAX_IMAGES).filter_map(|u| images::download(&u).map(|b| (u, b))).collect();
                if html_mode {
                    let _ = slint::invoke_from_event_loop(move || {
                        with(|s| s.add_html_images(id, got));
                    });
                } else {
                    decode_images(id, got.into_iter().map(|x| x.1).collect());
                }
            });
        }
    }

    /// Aviso breve al pie de la ventana, que se quita solo.
    fn toast(&mut self, text: &str) {
        self.ui().set_toast(text.into());
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::SingleShot, Duration::from_secs(4), || {
            with(|s| {
                s.ui().set_toast(SharedString::new());
                s.toast_timer = None;
            });
        });
        self.toast_timer = Some(timer);
    }

    /// Lo que se cuenta a los complementos de un mensaje.
    fn plugin_info(&self, full: &store::Full) -> plugins::MessageInfo {
        plugins::MessageInfo {
            id: full.row.id,
            account: full.row.account.clone(),
            folder: full.row.folder.clone(),
            from: full.row.from_addr.clone(),
            from_name: full.row.from_name.clone(),
            to: full.to_addrs.clone(),
            cc: full.cc_addrs.clone(),
            subject: full.row.subject.clone(),
            date: full.row.date,
            message_id: full.message_id.clone(),
            links: full.body_html.as_deref().map(|h| util::extract_links(h, 200)).unwrap_or_default(),
            text: full.body_text.as_deref().unwrap_or("").chars().take(20_000).collect(),
        }
    }

    /// Pregunta a los complementos qué botones enseñar para el mensaje abierto.
    fn ask_plugins(&mut self, full: &store::Full) {
        let id = full.row.id;
        if self.plugins.is_empty() || self.plugin_for == Some(id) {
            return;
        }
        self.plugin_for = Some(id);
        self.plugin_buttons.clear();
        self.ui().set_r_plugin_actions(ModelRc::default());
        let info = self.plugin_info(full);
        let list = self.plugins.clone();
        let _ = std::thread::Builder::new().name("complementos".into()).spawn(move || {
            let buttons = plugins::buttons(&list, &info);
            let _ = slint::invoke_from_event_loop(move || {
                with(|s| {
                    if s.selected != Some(id) {
                        return;
                    }
                    let items: Vec<PluginAction> = buttons
                        .iter()
                        .map(|b| PluginAction { label: b.action.label.clone().into(), tone: b.action.tone.clone().unwrap_or_default().into() })
                        .collect();
                    s.ui().set_r_plugin_actions(ModelRc::new(VecModel::from(items)));
                    s.plugin_buttons = buttons;
                });
            });
        });
    }

    /// Imágenes descargadas para el correo con diseño: se vuelve a pintar con ellas.
    fn add_html_images(&mut self, id: i64, imgs: Vec<(String, Vec<u8>)>) {
        if self.html_src.as_ref().map(|x| x.0) != Some(id) {
            return;
        }
        self.html_imgs.extend(imgs.into_iter().map(|(u, b)| (u, Arc::new(b))));
        let ui = self.ui();
        ui.set_r_images_loading(false);
        if !self.html_imgs.is_empty() {
            ui.set_r_image_count(0);
        }
        self.request_html();
    }

    /// Vuelve a la vista de texto y suelta la imagen del correo.
    fn html_off(&mut self) {
        let ui = self.ui();
        let had = ui.get_r_html_on();
        ui.set_r_html_on(false);
        ui.set_r_html_pending(false);
        ui.set_r_html_img(slint::Image::default());
        self.html_src = None;
        self.html_key = None;
        self.html_links = Vec::new();
        if had {
            slint::Timer::single_shot(Duration::from_millis(200), util::trim_memory);
        }
    }

    /// El cuerpo del mensaje se pinta sobre fondo claro.
    fn light_body(&self) -> bool {
        !self.dark || self.cfg.light_body
    }

    fn apply_theme(&mut self) {
        let dark = match self.cfg.theme.as_str() {
            "dark" => true,
            "light" => false,
            _ => system_prefers_dark(),
        };
        self.dark = dark;
        self.request_html();
        let ui = self.ui();
        ui.set_light_body(self.cfg.light_body);
        ui.set_theme_mode(self.cfg.theme.clone().into());
        ui.invoke_apply_theme(dark);
        if let Some(cw) = &self.cw {
            cw.invoke_apply_theme(dark);
        }
    }

    fn refresh_accounts(&self) {
        let ui = self.ui();
        let items: Vec<AccountItem> = self
            .cfg
            .accounts
            .iter()
            .map(|a| AccountItem {
                id: a.id.clone().into(),
                label: a.email.clone().into(),
                tone: parse_color(&a.color),
            })
            .collect();
        ui.set_has_accounts(!items.is_empty());
        ui.set_can_translate(self.cfg.ai_enabled());
        ui.set_accounts(ModelRc::new(VecModel::from(items)));
        ui.set_current_account(self.account.clone().into());
        let lists: Vec<SharedString> = self.cfg.recipient_lists.iter().map(|l| l.name.clone().into()).collect();
        ui.set_recipient_lists(ModelRc::new(VecModel::from(lists)));
        ui.set_ai_available(self.cfg.ai_enabled());
        ui.set_ai_style(self.cfg.ai_style.clone().into());
        ui.set_send_delay(self.cfg.send_delay as i32);
        ui.set_pane(self.cfg.reading_pane);
        ui.set_language(self.cfg.language.clone().into());
        ui.set_conversations(self.cfg.conversations);
        ui.set_tray_on(self.cfg.tray);
        ui.set_compact(self.cfg.compact);
        ui.set_nav_width(self.cfg.nav_width.clamp(200.0, 420.0));
        ui.set_list_width(self.cfg.list_width.max(260.0));
        ui.set_nav_hidden(self.cfg.nav_hidden);
    }

    /// Lo que se cuenta en el icono: los no leídos de la carpeta de inicio
    /// («Todos» en Gmail) o, en las cuentas sin ella, de la bandeja de
    /// entrada. Como en la lista: una vez por conversación si se agrupan.
    fn badge_unread(&self, accounts: &[String]) -> u32 {
        let start = self.cfg.start_view.as_str();
        let (with, without): (Vec<String>, Vec<String>) =
            accounts.iter().cloned().partition(|a| store::folder_by_role(&self.db, a, start).is_some());
        let count = |accs: &[String], role: &str| {
            if accs.is_empty() {
                return 0;
            }
            let view = View::Role(role.into());
            let q = store::Query {
                accounts: accs,
                view: &view,
                unread_only: true,
                search: "",
                limit: 1,
                threads: self.cfg.conversations,
                keep: None,
            };
            store::count(&self.db, &q, &[])
        };
        count(&with, start) + count(&without, "inbox")
    }

    fn refresh_nav(&self) {
        let ids = self.account_ids();
        let unread: HashMap<String, u32> = store::unread_by_role(&self.db, &ids).into_iter().collect();
        let all: Vec<String> = self.cfg.accounts.iter().map(|a| a.id.clone()).collect();
        let badge_unread = self.badge_unread(&all);
        if let Some(tray) = &self.tray {
            tray.set_unread(badge_unread as i32);
        }
        badge::set(badge_unread);
        let roles = [
            ("inbox", "Recibidos", "inbox"),
            ("flagged", "Destacados", "star"),
            ("sent", "Enviados", "send"),
            ("drafts", "Borradores", "drafts"),
            ("all", "Todos", "all"),
            ("junk", "Spam", "spam"),
            ("trash", "Papelera", "delete"),
        ];
        let ui_ref = self.ui();
        let icon = |k: &str| -> SharedString {
            let ic = Icons::get(&ui_ref);
            match k {
                "inbox" => ic.get_inbox(),
                "star" => ic.get_star_border(),
                "send" => ic.get_send(),
                "drafts" => ic.get_drafts(),
                "all" => ic.get_all(),
                "spam" => ic.get_spam(),
                "delete" => ic.get_delete(),
                _ => ic.get_label(),
            }
        };
        let mut items = Vec::new();
        let mut present: Vec<String> = Vec::new();
        for id in &ids {
            if let Ok(fs) = store::list_folders(&self.db, id) {
                present.extend(fs.into_iter().map(|(_, r)| r));
            }
        }
        for (role, label, ic) in roles {
            // Destacados siempre se ofrece: sin carpeta propia se filtra por la bandera.
            if role != "inbox" && role != "flagged" && !present.iter().any(|r| r == role) {
                continue;
            }
            let count = if role == "inbox" || role == "junk" { *unread.get(role).unwrap_or(&0) } else { 0 };
            items.push(NavItem {
                key: format!("role:{role}").into(),
                label: t(label).into(),
                icon: icon(ic),
                count: count as i32,
                is_label: false,
            });
        }
        if !self.account.is_empty() {
            if let Ok(fs) = store::list_folders(&self.db, &self.account) {
                for (name, role) in fs {
                    if !role.is_empty() {
                        continue;
                    }
                    let shown = util::decode_mutf7(&name);
                    let shown = shown.strip_prefix("INBOX.").unwrap_or(&shown).to_string();
                    let count = store::unread_in_folder(&self.db, &self.account, &name);
                    items.push(NavItem {
                        key: format!("folder:{name}").into(),
                        label: shown.into(),
                        icon: icon("label"),
                        count: count as i32,
                        is_label: true,
                    });
                }
            }
        }
        let ui = self.ui();
        ui.set_nav(ModelRc::new(VecModel::from(items)));
        ui.set_current_nav(self.nav_key.clone().into());
    }

    fn list_title(&self) -> String {
        if !self.search.trim().is_empty() {
            return tf("Resultados de «{}»", &[self.search.trim()]);
        }
        let base = match &self.view {
            View::Role(r) => match r.as_str() {
                "inbox" => t("Recibidos").to_string(),
                "flagged" => t("Destacados").into(),
                "sent" => t("Enviados").into(),
                "drafts" => t("Borradores").into(),
                "all" => t("Todos").into(),
                "junk" => t("Spam").into(),
                "trash" => t("Papelera").into(),
                other => other.to_string(),
            },
            View::Folder(_, name) => util::decode_mutf7(name),
        };
        if self.unread_only {
            tf("{}, sin leer", &[&base])
        } else {
            base
        }
    }

    fn refresh_list(&mut self) {
        let ids = self.account_ids();
        if ids.is_empty() {
            self.rows.set_vec(vec![]);
            self.row_ids.clear();
            return;
        }
        let q = store::Query {
            accounts: &ids,
            view: &self.view,
            unread_only: self.unread_only,
            search: &self.search,
            limit: self.limit,
            threads: self.cfg.conversations,
            keep: self.selected,
        };
        // Con filtro o búsqueda se dice cuántos hay en total, no solo los de la página.
        let filtered = self.unread_only || !self.search.trim().is_empty();
        let total = if filtered { store::count(&self.db, &q, &self.server_ids) as i32 } else { -1 };
        self.ui().set_list_count(total);
        let rows = store::list(&self.db, &q, &self.server_ids).unwrap_or_else(|e| {
            eprintln!("consulta: {e}");
            vec![]
        });
        let colors: HashMap<&str, slint::Color> =
            self.cfg.accounts.iter().map(|a| (a.id.as_str(), parse_color(&a.color))).collect();
        let many = self.cfg.accounts.len() > 1 && self.account.is_empty();
        let new_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let items: Vec<MsgRow> = rows
            .into_iter()
            .map(|r| {
                let who = if r.from_name.is_empty() { r.from_addr.clone() } else { r.from_name.clone() };
                let tone = if many {
                    colors.get(r.account.as_str()).copied().unwrap_or_else(|| tone_for(&r.from_addr))
                } else {
                    tone_for(&r.from_addr)
                };
                MsgRow {
                    id: r.id as i32,
                    tone,
                    initial: initial_of(&who).into(),
                    from: who.into(),
                    subject: r.subject.into(),
                    snippet: r.snippet.into(),
                    date: util::short_date(r.date).into(),
                    unread: !r.seen,
                    starred: r.flagged,
                    attach: r.has_attach,
                    checked: self.checked.contains(&r.id),
                    count: r.count as i32,
                }
            })
            .collect();
        // Misma lista: se actualizan solo las filas cambiadas y no salta el scroll.
        if new_ids == self.row_ids {
            for (i, it) in items.into_iter().enumerate() {
                if self.rows.row_data(i).as_ref() != Some(&it) {
                    self.rows.set_row_data(i, it);
                }
            }
        } else {
            self.rows.set_vec(items);
            self.row_ids = new_ids;
        }
        let ui = self.ui();
        ui.set_list_title(self.list_title().into());
        ui.set_unread_only(self.unread_only);
        let before = self.checked.len();
        self.checked.retain(|id| self.row_ids.contains(id));
        ui.set_checked_count(self.checked.len() as i32);
        if before != self.checked.len() {
            self.sync_checked();
        }
    }

    /// Chips de filtros, marcados según lo que hay escrito en el buscador.
    fn refresh_filters(&self) {
        const CHIPS: [(&str, &str); 8] = [
            ("Con adjuntos", "has:attachment"),
            ("Destacados", "is:starred"),
            ("No leídos", "is:unread"),
            ("Última semana", "newer_than:7d"),
            ("Último mes", "newer_than:1m"),
            ("Enviados", "in:sent"),
            ("De…", "from:"),
            ("Para…", "to:"),
        ];
        let words: Vec<&str> = self.search.split_whitespace().collect();
        let items: Vec<FilterChip> = CHIPS
            .iter()
            .map(|(label, token)| FilterChip {
                label: t(label).into(),
                token: (*token).into(),
                active: if token.ends_with(':') { words.iter().any(|w| w.starts_with(token)) } else { words.contains(token) },
            })
            .collect();
        self.ui().set_filters(ModelRc::new(VecModel::from(items)));
    }

    /// Pinta en la lista qué filas están marcadas, sin reconstruirla.
    fn sync_checked(&self) {
        for i in 0..self.rows.row_count() {
            if let Some(mut r) = self.rows.row_data(i) {
                let on = self.checked.contains(&(r.id as i64));
                if r.checked != on {
                    r.checked = on;
                    self.rows.set_row_data(i, r);
                }
            }
        }
        self.ui().set_checked_count(self.checked.len() as i32);
    }

    /// Clic en una fila: normal abre, Ctrl marca o desmarca, Mayús marca un tramo.
    fn row_clicked(&mut self, id: i64, shift: bool, ctrl: bool) {
        if !shift && !ctrl {
            self.anchor = Some(id);
            if !self.checked.is_empty() {
                self.checked.clear();
                self.sync_checked();
            }
            self.show_message(id);
            return;
        }
        if self.checked.is_empty() {
            if let Some(sel) = self.selected {
                self.checked.push(sel);
            }
        }
        if shift {
            let from = self.anchor.or(self.selected).and_then(|a| self.row_ids.iter().position(|x| *x == a));
            let to = self.row_ids.iter().position(|x| *x == id);
            if let (Some(a), Some(b)) = (from, to) {
                for &rid in &self.row_ids[a.min(b)..=a.max(b)] {
                    if !self.checked.contains(&rid) {
                        self.checked.push(rid);
                    }
                }
            }
        } else if let Some(p) = self.checked.iter().position(|x| *x == id) {
            self.checked.remove(p);
        } else {
            self.checked.push(id);
        }
        self.anchor = Some(id);
        self.sync_checked();
    }

    fn in_trash_or_junk(&self, id: i64) -> bool {
        let Some(full) = store::get_full(&self.db, id) else { return false };
        store::list_folders(&self.db, &full.row.account)
            .ok()
            .and_then(|l| l.into_iter().find(|(n, _)| *n == full.row.folder))
            .is_some_and(|(_, role)| role == "trash" || role == "junk")
    }

    /// Mensaje de otra instancia: traer la ventana al frente o abrir un mailto:.
    fn remote(&mut self, msg: &str) {
        let ui = self.ui();
        ui.window().set_minimized(false);
        let _ = ui.show();
        if let Some(m) = instance::parse_mailto(msg) {
            let acc = self.account.clone();
            self.open_compose(&acc, t("Mensaje nuevo"), &m.to, &m.cc, &m.subject, &m.body, ComposeCtx::default());
            if let Some(cw) = self.cwh() {
                if !m.bcc.is_empty() {
                    cw.set_c_bcc(m.bcc.into());
                    cw.set_c_show_cc(true);
                }
            }
        }
    }

    /// Crea o quita el icono de la bandeja del sistema.
    fn set_tray(&mut self, on: bool) {
        if !on {
            self.tray = None;
            return;
        }
        if self.tray.is_some() {
            return;
        }
        let Ok(tray) = Tray::new() else { return };
        tray.on_open(|| {
            with(|s| {
                let ui = s.ui();
                ui.window().set_minimized(false);
                let _ = ui.show();
            });
        });
        tray.on_compose(|| {
            with(|s| {
                let acc = s.account.clone();
                s.open_compose(&acc, t("Mensaje nuevo"), "", "", "", "", ComposeCtx::default());
            });
        });
        tray.on_refresh(|| {
            with(|s| {
                for a in s.account_ids() {
                    s.send_to(&a, Cmd::SyncFolder("INBOX".into()));
                }
            });
        });
        tray.on_quit(|| {
            let _ = slint::quit_event_loop();
        });
        self.tray = Some(tray);
        self.refresh_nav();
    }

    /// Cerrar la ventana: con icono en la bandeja se oculta y la app sigue.
    fn close_main(&mut self) {
        if self.tray.is_some() {
            let _ = self.ui().hide();
        } else {
            let _ = slint::quit_event_loop();
        }
    }

    // Bandeja de salida

    fn refresh_outbox(&self) {
        let items: Vec<OutboxItem> = store::outbox_list(&self.db)
            .into_iter()
            .map(|q| {
                let o: mail::Outgoing = serde_json::from_str(&q.payload).unwrap_or_default();
                let when = if self.in_flight.contains(&q.id) {
                    t("Enviando…").to_string()
                } else if q.error.is_empty() {
                    tf("Se enviará el {}", &[&util::long_date(q.due)])
                } else {
                    tf("Reintento el {}", &[&util::long_date(q.due)])
                };
                OutboxItem { id: q.id as i32, subject: o.subject.into(), to: o.to.into(), when: when.into(), error: q.error.into() }
            })
            .collect();
        self.ui().set_outbox(ModelRc::new(VecModel::from(items)));
    }

    /// Manda lo que ya toca enviar.
    fn process_outbox(&mut self) {
        let now = chrono::Utc::now().timestamp();
        for q in store::outbox_list(&self.db) {
            if q.due > now || self.in_flight.contains(&q.id) || !self.workers.contains_key(&q.account) {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<mail::Outgoing>(&q.payload) else {
                let _ = store::outbox_retry(&self.db, q.id, now + 86_400 * 365, t("No se pudo leer el mensaje guardado"));
                continue;
            };
            self.in_flight.insert(q.id);
            self.send_to(&q.account, Cmd::SendQueued { outbox_id: q.id, msg: Box::new(msg) });
        }
        self.refresh_outbox();
    }

    /// Guarda el mensaje de la ventana de redactar en la bandeja de salida.
    fn queue_current(&mut self, due: i64) -> Result<(), String> {
        let o = self.outgoing()?;
        mail::build(&o)?;
        let acc = self.sender().map(|s| s.0.id).ok_or("sin cuenta")?;
        let payload = serde_json::to_string(&o).map_err(|e| e.to_string())?;
        store::outbox_add(&self.db, &acc, due, &payload).map_err(|e| e.to_string())?;
        // Lo programado ya no es borrador: se descarta el del servidor si lo había.
        self.close_compose(false);
        self.refresh_outbox();
        Ok(())
    }

    /// Etiquetas propias de la cuenta del mensaje abierto, marcadas según `on`.
    fn fill_labels(&self, on: &[String]) {
        let Some(id) = self.selected else { return };
        let Some(full) = store::get_full(&self.db, id) else { return };
        let items: Vec<LabelItem> = store::list_folders(&self.db, &full.row.account)
            .unwrap_or_default()
            .into_iter()
            .filter(|(name, role)| role.is_empty() && !name.starts_with("[Gmail]") && name != "INBOX")
            .map(|(name, _)| LabelItem {
                on: on.contains(&name),
                label: util::decode_mutf7(&name).into(),
                name: name.into(),
            })
            .collect();
        let ui = self.ui();
        ui.set_labels(ModelRc::new(VecModel::from(items)));
        ui.set_labels_loading(false);
    }

    /// Mensajes a los que afecta una acción: los marcados o el abierto.
    /// Con conversaciones, cada mensaje arrastra a los de su hilo en la misma
    /// carpeta: archivar o borrar desde la lista afecta a la conversación entera.
    fn targets(&self) -> Vec<i64> {
        let base: Vec<i64> = if self.checked.is_empty() { self.selected.into_iter().collect() } else { self.checked.clone() };
        if !self.cfg.conversations {
            return base;
        }
        let mut out: Vec<i64> = Vec::new();
        for id in base {
            for t in store::thread_in_folder(&self.db, id) {
                if !out.contains(&t) {
                    out.push(t);
                }
            }
        }
        out
    }

    /// Menú del botón derecho en la lista: sobre las filas seleccionadas si la
    /// pulsada es una de ellas, y si no solo sobre esa.
    fn row_menu(&mut self, id: i64, action: &str) {
        let only_this = !self.checked.contains(&id);
        let saved = std::mem::take(&mut self.checked);
        self.checked = if only_this { vec![id] } else { saved.clone() };
        if action == "star" {
            let on = !self.checked.iter().all(|i| store::get_full(&self.db, *i).is_some_and(|f| f.row.flagged));
            for i in self.checked.clone() {
                if store::get_full(&self.db, i).is_some_and(|f| f.row.flagged != on) {
                    self.toggle_star(i);
                }
            }
        } else {
            self.bulk(action);
        }
        // Con una sola fila, la selección de antes se conserva.
        if only_this {
            self.checked = saved;
            self.sync_checked();
        }
    }

    fn bulk(&mut self, action: &str) {
        match action {
            "clear" => {
                self.checked.clear();
                self.sync_checked();
            }
            "read" | "unread" => {
                let on = action == "read";
                for id in self.targets() {
                    let Some(full) = store::get_full(&self.db, id) else { continue };
                    if full.row.seen == on {
                        continue;
                    }
                    let _ = store::set_flag_by_msgid(&self.db, &full.row.account, &full.message_id, "seen", on);
                    let _ = store::set_flags(&self.db, &full.row.account, &full.row.folder, full.row.uid, on, full.row.flagged);
                    self.send_to(&full.row.account, Cmd::SetSeen { id, on });
                }
                if !on && self.checked.is_empty() {
                    // Como en Gmail: al marcar como no leído el abierto, se cierra.
                    self.selected = None;
                    let ui = self.ui();
                    ui.set_reading(false);
                    ui.set_selected_id(-1);
                } else if let Some(sel) = self.selected {
                    self.ui().set_r_unread(!on && self.targets().contains(&sel));
                }
                self.checked.clear();
                self.refresh_all();
                self.sync_checked();
            }
            role => {
                let ids = self.targets();
                // Borrar lo que ya está en la papelera o en spam es para siempre: se pregunta antes.
                if role == "trash" {
                    let permanent = ids.iter().filter(|id| self.in_trash_or_junk(**id)).count();
                    if permanent > 0 {
                        let text = if permanent == 1 {
                            t("El mensaje se borrará del servidor y no se podrá recuperar.").to_string()
                        } else {
                            tf("{} mensajes se borrarán del servidor y no se podrán recuperar.", &[&permanent.to_string()])
                        };
                        self.pending_delete = ids;
                        let ui = self.ui();
                        ui.set_confirm_text(text.into());
                        ui.set_confirm_open(true);
                        return;
                    }
                }
                self.checked.clear();
                self.move_ids(&ids, role);
                self.sync_checked();
            }
        }
    }

    fn refresh_all(&mut self) {
        self.refresh_nav();
        self.refresh_list();
    }

    fn update_status(&self) {
        let text = self
            .statuses
            .iter()
            .filter(|(_, t)| !t.is_empty())
            .map(|(acc, t)| {
                if self.cfg.accounts.len() > 1 {
                    let email = self.cfg.account(acc).map(|a| a.email.as_str()).unwrap_or("");
                    format!("{email}: {t}")
                } else {
                    t.clone()
                }
            })
            .collect::<Vec<_>>()
            .join("  ·  ");
        let ui = self.ui();
        ui.set_status(text.into());
        // Punto de estado: 0 sin cuentas, 1 al día, 2 sincronizando, 3 con retraso, 4 con error.
        let now = chrono::Utc::now().timestamp();
        let stale_after = (self.cfg.poll_minutes.max(1) * 60 * 3) as i64;
        let busy = self.statuses.values().any(|t| !t.is_empty());
        let mut lines = Vec::new();
        let mut worst = 1;
        for a in &self.cfg.accounts {
            let last = self.synced.get(&a.id).copied();
            let failed = self.failed.get(&a.id).copied().unwrap_or(false);
            let when = last.map(util::time_of_day).unwrap_or_else(|| t("nunca").into());
            let state = if failed {
                4
            } else if last.is_none_or(|t| now - t > stale_after) {
                3
            } else {
                1
            };
            worst = worst.max(state);
            let tail = if failed { t(", con error") } else { "" };
            lines.push(format!("{}{tail}", tf("{}: última sincronización {}", &[&a.email, &when])));
        }
        let state = if self.cfg.accounts.is_empty() {
            0
        } else if busy && worst < 4 {
            2
        } else {
            worst
        };
        ui.set_sync_state(state);
        let last = self.synced.values().max().map(|t| util::time_of_day(*t)).unwrap_or_default();
        ui.set_sync_label(if last.is_empty() { "".into() } else { last.into() });
        ui.set_sync_detail(lines.join("\n").into());
    }

    fn show_message(&mut self, id: i64) {
        let Some(full) = store::get_full(&self.db, id) else {
            self.ui().set_reading(false);
            return;
        };
        let ui = self.ui();
        if self.selected != Some(id) {
            self.show_translation = false;
            ui.set_r_translating(false);
        }
        self.selected = Some(id);
        ui.set_selected_id(id as i32);
        ui.set_reading(true);
        let who = if full.row.from_name.is_empty() { full.row.from_addr.clone() } else { full.row.from_name.clone() };
        ui.set_r_subject(full.row.subject.clone().into());
        // Invitación de calendario.
        let cal = full.calendar.as_deref().and_then(ics::parse);
        let own = self.cfg.account(&full.row.account).map(|a| a.email.to_lowercase()).unwrap_or_default();
        match &cal {
            Some(ev) => {
                ui.set_r_cal_title(if ev.summary.is_empty() { t("Evento").into() } else { ev.summary.clone().into() });
                ui.set_r_cal_when(ics::describe_when(ev).into());
                ui.set_r_cal_where(ev.location.clone().into());
                let org = if ev.organizer_name.is_empty() { ev.organizer.clone() } else { ev.organizer_name.clone() };
                ui.set_r_cal_organizer(org.into());
                ui.set_r_cal_can_reply(ev.method == "REQUEST" && !ev.organizer.is_empty() && ev.organizer.to_lowercase() != own);
            }
            None => {
                ui.set_r_cal_title("".into());
                ui.set_r_cal_can_reply(false);
            }
        }
        if self.selected != Some(id) || cal.is_none() {
            ui.set_r_cal_answer("".into());
        }
        // Conversación: el resto de mensajes del hilo, del más antiguo al más nuevo.
        let thread: Vec<ThreadItem> = if self.cfg.conversations {
            let rows = store::thread_of(&self.db, id);
            if rows.len() > 1 {
                rows.into_iter()
                    .map(|(r, mid)| {
                        let who = if r.from_name.is_empty() { r.from_addr.clone() } else { r.from_name.clone() };
                        ThreadItem {
                            id: r.id as i32,
                            initial: initial_of(&who).into(),
                            tone: tone_for(&r.from_addr),
                            from: who.into(),
                            date: util::short_date(r.date).into(),
                            snippet: r.snippet.into(),
                            unread: !r.seen,
                            current: r.id == id || (!mid.is_empty() && mid == full.message_id),
                        }
                    })
                    .collect()
            } else {
                vec![]
            }
        } else {
            vec![]
        };
        ui.set_r_thread(ModelRc::new(VecModel::from(thread)));
        if let Some(full) = store::get_full(&self.db, id) {
            if full.body_text.is_some() {
                self.ask_plugins(&full);
            }
            // Si responde a mensajes que no están en la caché (más antiguos
            // que lo sincronizado), se piden al servidor una vez.
            let refs = full.refs.split_whitespace().count().max(!full.in_reply_to.trim().is_empty() as usize);
            if refs > 0 && ui.get_r_thread().row_count() <= refs && self.thread_asked.insert(id) {
                self.send_to(&full.row.account, Cmd::FetchThread { id });
            }
        }
        if self.scrolled_to != Some(id) {
            self.scrolled_to = Some(id);
            self.html_painted = None;
            ui.set_r_scroll_seq(ui.get_r_scroll_seq() + 1);
        }
        ui.set_r_from(who.clone().into());
        ui.set_r_from_addr(full.row.from_addr.clone().into());
        ui.set_r_initial(initial_of(&who).into());
        ui.set_r_tone(tone_for(&full.row.from_addr));
        ui.set_r_to(full.to_addrs.clone().into());
        ui.set_r_cc(full.cc_addrs.clone().into());
        ui.set_r_date(util::long_date(full.row.date).into());
        ui.set_r_starred(full.row.flagged);
        ui.set_r_unread(!full.row.seen);
        let role = store::list_folders(&self.db, &full.row.account)
            .ok()
            .and_then(|l| l.into_iter().find(|(n, _)| *n == full.row.folder).map(|x| x.1))
            .unwrap_or_default();
        ui.set_r_in_inbox(role == "inbox" || role == "sent" || role == "drafts");
        ui.set_r_in_trash(role == "trash" || role == "junk");
        ui.set_r_is_draft(role == "drafts");
        ui.set_r_is_gmail(self.cfg.account(&full.row.account).is_some_and(|a| a.is_gmail()));
        ui.set_labels_open(false);
        match &full.body_text {
            Some(text) => {
                let translated = match &self.translation {
                    Some((tid, t)) if self.show_translation && *tid == id => Some(t.as_str()),
                    _ => None,
                };
                let md = match (translated, &full.body_html) {
                    (Some(t), _) => rich::from_plain(t, MAX_BODY_CHARS),
                    (None, Some(html)) => rich::from_html(html, MAX_BODY_CHARS, self.light_body()),
                    (None, None) => rich::from_plain(text, MAX_BODY_CHARS),
                };
                ui.set_r_body(styled(&md, translated.unwrap_or(text)));
                ui.set_r_plain(translated.unwrap_or(text).into());
                let is_translated = translated.is_some();
                if self.html_for != Some(id) {
                    self.html_for = Some(id);
                    self.html_text = !self.cfg.html_view;
                    self.html_imgs.clear();
                    self.html_quotes = false;
                    ui.set_r_quotes_open(false);
                    ui.set_r_ask_images(SharedString::new());
                }
                ui.set_r_has_quotes(full.body_html.as_deref().is_some_and(htmlview::has_quotes));
                ui.set_r_html_available(full.body_html.is_some());
                match &full.body_html {
                    Some(html) if !is_translated && !self.html_text => {
                        if self.html_src.as_ref().map(|x| x.0) != Some(id) {
                            self.html_src = Some((id, Arc::new(html.clone())));
                            self.html_key = None;
                            ui.set_r_html_on(false);
                            ui.set_r_html_pending(true);
                        }
                        self.request_html();
                    }
                    _ => self.html_off(),
                }
                ui.set_r_translated(is_translated);
                ui.set_r_loading(false);
                let gmail = self.cfg.account(&full.row.account).is_some_and(|a| a.is_gmail());
                ui.set_r_has_html(full.body_html.is_some() || gmail);
                ui.set_r_web_label(t(if gmail { "Abrir en Gmail" } else { "Ver en el navegador" }).into());
                let links = full.body_html.as_deref().map(|h| util::extract_links(h, 60)).unwrap_or_default();
                let links: Vec<SharedString> = links.into_iter().map(Into::into).collect();
                ui.set_r_links(ModelRc::new(VecModel::from(links)));
                let atts: Vec<AttachItem> = full
                    .attach_meta
                    .as_deref()
                    .unwrap_or("")
                    .lines()
                    .filter_map(|l| {
                        let mut p = l.split('\t');
                        let name = p.next()?.to_string();
                        let size: usize = p.next()?.parse().ok()?;
                        let index: i32 = p.next()?.parse().ok()?;
                        Some(AttachItem { name: name.into(), size: util::human_size(size).into(), index })
                    })
                    .collect();
                ui.set_r_attachments(ModelRc::new(VecModel::from(atts)));
            }
            None => {
                ui.set_r_plain(SharedString::new());
                self.html_off();
                ui.set_r_html_available(false);
                ui.set_r_body(slint::StyledText::from_plain_text(&full.row.snippet));
                ui.set_r_translated(false);
                ui.set_r_loading(true);
                ui.set_r_has_html(false);
                ui.set_r_links(ModelRc::default());
                ui.set_r_attachments(ModelRc::default());
                self.send_to(&full.row.account, Cmd::Open { id });
            }
        }
        ui.set_r_show_links(false);
        // Imágenes: solo se cuentan; se cargan si se piden.
        if self.images_for != Some(id) {
            let had = self.images_for.take().is_some();
            ui.set_r_images(ModelRc::default());
            ui.set_r_images_loading(false);
            if had {
                // Al siguiente ciclo, cuando la interfaz ya ha soltado las imágenes.
                slint::Timer::single_shot(Duration::from_millis(200), util::trim_memory);
            }
        }
        let count = full.body_html.as_deref().map(|h| images::sources(h).len().min(images::MAX_IMAGES)).unwrap_or(0);
        // Con diseño, las imágenes ya cargadas van dentro del correo.
        let count = if self.html_src.is_some() && !self.html_imgs.is_empty() { 0 } else { count };
        ui.set_r_image_count(count as i32);
        // Remitentes de confianza: sus imágenes se cargan solas.
        if count > 0 && self.images_for != Some(id) && self.cfg.images_from.contains(&full.row.from_addr.to_lowercase()) {
            self.load_images(false);
        }
        // Abrir marca como leído el mensaje y, con conversaciones, el resto del hilo en esta carpeta.
        let siblings = if self.cfg.conversations { store::thread_in_folder(&self.db, id) } else { vec![id] };
        let mut changed = false;
        for sid in siblings {
            let Some(m) = (if sid == id { Some(full.clone()) } else { store::get_full(&self.db, sid) }) else { continue };
            if m.row.seen {
                continue;
            }
            let _ = store::set_flag_by_msgid(&self.db, &m.row.account, &m.message_id, "seen", true);
            let _ = store::set_flags(&self.db, &m.row.account, &m.row.folder, m.row.uid, true, m.row.flagged);
            self.send_to(&m.row.account, Cmd::SetSeen { id: sid, on: true });
            changed = true;
        }
        if changed {
            ui.set_r_unread(false);
            self.refresh_all();
        }
    }

    fn select_next(&mut self, delta: i32) {
        if self.row_ids.is_empty() {
            return;
        }
        let pos = self.selected.and_then(|s| self.row_ids.iter().position(|x| *x == s));
        let next = match pos {
            None => 0,
            Some(p) => (p as i32 + delta).clamp(0, self.row_ids.len() as i32 - 1) as usize,
        };
        let id = self.row_ids[next];
        self.show_message(id);
    }

    /// Tras archivar o borrar, se abre el siguiente como hace Gmail.
    fn move_selected(&mut self, to_role: &str) {
        self.bulk(to_role);
    }

    fn move_ids(&mut self, ids: &[i64], to_role: &str) {
        if ids.is_empty() {
            return;
        }
        let mut first_pos = None;
        for &id in ids {
            let Some(full) = store::get_full(&self.db, id) else { continue };
            // El hilo de la cuenta borra la fila de la caché cuando el servidor confirma.
            self.send_to(&full.row.account, Cmd::Move { id, to_role: to_role.to_string() });
            if let Some(p) = self.row_ids.iter().position(|x| *x == id) {
                self.row_ids.remove(p);
                if p < self.rows.row_count() {
                    self.rows.remove(p);
                }
                first_pos = Some(first_pos.map_or(p, |f: usize| f.min(p)));
            }
        }
        // Si el abierto no se ha movido, se queda como está.
        if self.selected.is_some_and(|s| !ids.contains(&s)) {
            return;
        }
        let next = first_pos.and_then(|p| self.row_ids.get(p).or_else(|| self.row_ids.last()).copied());
        match next {
            Some(n) => self.show_message(n),
            None => {
                self.selected = None;
                let ui = self.ui();
                ui.set_reading(false);
                ui.set_selected_id(-1);
            }
        }
    }

    fn toggle_star(&mut self, id: i64) {
        let Some(full) = store::get_full(&self.db, id) else { return };
        let on = !full.row.flagged;
        let _ = store::set_flag_by_msgid(&self.db, &full.row.account, &full.message_id, "flagged", on);
        let _ = store::set_flags(&self.db, &full.row.account, &full.row.folder, full.row.uid, full.row.seen, on);
        self.send_to(&full.row.account, Cmd::SetFlagged { id, on });
        if self.selected == Some(id) {
            self.ui().set_r_starred(on);
        }
        self.refresh_list();
    }

    // Redactar

    /// Remitentes posibles: cada cuenta y sus alias, como (cuenta, nombre, dirección).
    fn senders(&self) -> Vec<(usize, String, String)> {
        let mut out = Vec::new();
        for (i, a) in self.cfg.accounts.iter().enumerate() {
            out.push((i, a.name.clone(), a.email.clone()));
            for alias in &a.aliases {
                for (n, addr) in util::parse_addresses(alias) {
                    out.push((i, if n.is_empty() { a.name.clone() } else { n }, addr));
                }
            }
        }
        out
    }

    /// Cuenta y remitente elegidos en la ventana de redactar.
    fn sender(&self) -> Option<(Account, String, String)> {
        let cw = self.cwh()?;
        let (i, name, addr) = self.senders().get(cw.get_c_from().max(0) as usize)?.clone();
        Some((self.cfg.accounts.get(i)?.clone(), name, addr))
    }

    fn compose_account_index(&self, account: &str) -> usize {
        let Some(acc) = self.cfg.accounts.iter().position(|a| a.id == account) else { return 0 };
        self.senders().iter().position(|s| s.0 == acc).unwrap_or(0)
    }

    fn update_signature_preview(&self) {
        let Some(ui) = self.cwh() else { return };
        let preview = self
            .sender()
            .map(|s| s.0)
            .as_ref()
            .map(|a| if a.signature_html.trim().is_empty() { String::new() } else { util::html_to_text(&a.signature_html) })
            .unwrap_or_default();
        ui.set_c_signature_preview(preview.into());
    }

    #[allow(clippy::too_many_arguments)]
    fn open_compose(&mut self, account: &str, title: &str, to: &str, cc: &str, subject: &str, body: &str, ctx: ComposeCtx) {
        if self.cfg.accounts.is_empty() {
            self.ui().set_error(t("Añade una cuenta antes de escribir").into());
            return;
        }
        let ui = self.ensure_compose();
        let acc = if account.is_empty() {
            if self.account.is_empty() { self.cfg.accounts[0].id.clone() } else { self.account.clone() }
        } else {
            account.to_string()
        };
        ui.set_c_from(self.compose_account_index(&acc) as i32);
        ui.set_compose_title(title.into());
        ui.set_c_to(to.into());
        ui.set_c_cc(cc.into());
        ui.set_c_bcc("".into());
        ui.set_c_to_draft("".into());
        ui.set_c_cc_draft("".into());
        ui.set_c_bcc_draft("".into());
        ui.set_list_changed_name("".into());
        self.compose_list = None;
        self.after_list = None;
        ui.set_c_show_cc(!cc.is_empty());
        ui.set_c_subject(subject.into());
        ui.set_c_body(body.into());
        ui.set_c_signature(true);
        ui.set_c_error("".into());
        ui.set_c_sending(false);
        ui.set_c_suggestions(ModelRc::default());
        ui.set_c_show_signature(false);
        ui.set_show_groups(false);
        ui.set_show_ai(false);
        ui.set_ai_prompt("".into());
        ui.set_ai_busy(false);
        ui.set_ai_can_undo(false);
        self.ai_undo = None;
        self.compose = ctx;
        self.refresh_compose_attachments();
        self.update_signature_preview();
        let first = !ui.window().is_visible();
        let _ = ui.show();
        if self.zoom != 0 {
            zoom_window(ui.window(), self.base_scale, self.zoom);
            // La primera vez la ventana se crea después y pone la escala del
            // sistema: se vuelve a aplicar en cuanto exista.
            slint::Timer::single_shot(Duration::from_millis(0), || {
                with(|s| {
                    if let Some(cw) = &s.cw {
                        zoom_window(cw.window(), s.base_scale, s.zoom);
                    }
                });
            });
        }
        if first {
            ui.window().set_size(slint::LogicalSize::new(680.0, 720.0));
        }
        ui.invoke_focus_start();
    }

    fn cwh(&self) -> Option<ComposeWindow> {
        self.cw.as_ref().map(|c| c.clone_strong())
    }

    /// Crea la ventana de redacción si no existe y conecta sus acciones.
    fn ensure_compose(&mut self) -> ComposeWindow {
        if let Some(cw) = &self.cw {
            return cw.clone_strong();
        }
        let cw = ComposeWindow::new().expect("ventana de redacción");
        cw.invoke_apply_theme(self.is_dark());
        let from: Vec<SharedString> = self.senders().into_iter().map(|(_, _, addr)| addr.into()).collect();
        cw.set_from_options(ModelRc::new(VecModel::from(from)));
        let groups: Vec<SharedString> = self.cfg.recipient_lists.iter().map(list_label).collect();
        cw.set_groups(ModelRc::new(VecModel::from(groups)));
        cw.set_ai_available(self.cfg.ai_enabled());
        cw.on_zoom_step(|step| {
            with(|s| {
                let pct = if step == 0 { 0 } else { s.zoom + step };
                s.set_zoom(pct);
            });
        });
        cw.on_send(|| {
            with(|s| {
                if !s.ask_list(-1) {
                    s.send();
                }
            });
        });
        // Ficheros soltados sobre la ventana: se adjuntan (X11; winit aún no lo da en Wayland).
        {
            use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
            cw.window().on_winit_window_event(|_, ev| {
                match ev {
                    WindowEvent::HoveredFile(_) => {
                        with(|s| s.cwh().map(|c| c.set_drop_hover(true)));
                    }
                    WindowEvent::HoveredFileCancelled => {
                        with(|s| s.cwh().map(|c| c.set_drop_hover(false)));
                    }
                    WindowEvent::DroppedFile(path) => {
                        let p = path.to_string_lossy().into_owned();
                        with(|s| {
                            if path.is_file() && !s.compose.attachments.contains(&p) {
                                s.compose.attachments.push(p);
                                s.refresh_compose_attachments();
                            }
                            if let Some(c) = s.cwh() {
                                c.set_drop_hover(false);
                            }
                        });
                    }
                    _ => {}
                }
                EventResult::Propagate
            });
        }
        cw.on_discard(|| {
            with(|s| s.close_compose(false));
        });
        cw.on_schedule(|opt| {
            with(|s| {
                if s.ask_list(opt) {
                    return;
                }
                let due = schedule_time(opt);
                if let Err(e) = s.queue_current(due) {
                    if let Some(cw) = s.cwh() {
                        cw.set_c_error(e.into());
                    }
                }
            });
        });
        cw.on_cancel_send(|| {
            with(|s| s.cancel_send());
        });
        cw.window().on_close_requested(|| {
            // Cerrar con la X guarda lo escrito como borrador, como en Gmail.
            with(|s| s.close_compose(true));
            slint::CloseRequestResponse::HideWindow
        });
        cw.on_attach(|| {
            std::thread::spawn(|| {
                let files = util::pick_files();
                if files.is_empty() {
                    return;
                }
                let _ = slint::invoke_from_event_loop(move || {
                    with(|s| {
                        s.compose.attachments.extend(files);
                        s.refresh_compose_attachments();
                    });
                });
            });
        });
        cw.on_remove_attachment(|i| {
            with(|s| {
                let i = i as usize;
                if i < s.compose.attachments.len() {
                    s.compose.attachments.remove(i);
                }
                s.refresh_compose_attachments();
            });
        });
        cw.on_from_changed(|_| {
            with(|s| s.update_signature_preview());
        });
        cw.on_split_addresses(|text| ModelRc::new(VecModel::from(address_chips(&text))));
        cw.on_recipients_edited(|field, text| {
            with(|s| {
                let Some(cw) = s.cwh() else { return };
                // Coma, punto y coma o salto de línea cierran la persona escrita.
                if let Some(i) = text.rfind([',', ';', '\n']) {
                    let (head, tail) = text.split_at(i);
                    compose_field_set(&cw, &field, &merge_addresses(&compose_field(&cw, &field), head));
                    compose_draft_set(&cw, &field, tail[1..].trim_start());
                }
                let last = compose_draft(&cw, &field).trim().to_string();
                let sugg: Vec<SharedString> = if last.chars().count() >= 2 && !last.contains('>') {
                    let own: Vec<String> = s.cfg.accounts.iter().map(|a| a.email.clone()).collect();
                    store::contacts(&s.db, &last, &own, 6).into_iter().map(Into::into).collect()
                } else {
                    vec![]
                };
                cw.set_c_suggest_field(field);
                cw.set_c_sugg_index(0);
                cw.set_c_suggestions(ModelRc::new(VecModel::from(sugg)));
            });
        });
        cw.on_commit_recipient(|field| {
            with(|s| {
                let Some(cw) = s.cwh() else { return };
                commit_draft(&cw, &field);
                cw.set_c_suggestions(ModelRc::default());
            });
        });
        cw.on_remove_recipient(|field, i| {
            with(|s| {
                let Some(cw) = s.cwh() else { return };
                let mut list = util::parse_addresses(&compose_field(&cw, &field));
                if (i as usize) < list.len() {
                    list.remove(i as usize);
                }
                compose_field_set(&cw, &field, &join_addresses(&list));
            });
        });
        cw.on_edit_recipient(|field, i| {
            with(|s| {
                let Some(cw) = s.cwh() else { return };
                commit_draft(&cw, &field);
                let mut list = util::parse_addresses(&compose_field(&cw, &field));
                if (i as usize) < list.len() {
                    let (n, a) = list.remove(i as usize);
                    compose_field_set(&cw, &field, &join_addresses(&list));
                    compose_draft_set(&cw, &field, &format_address(&n, &a));
                }
            });
        });
        cw.on_pick_suggestion(|choice| {
            with(|s| {
                let Some(cw) = s.cwh() else { return };
                let field = cw.get_c_suggest_field().to_string();
                compose_field_set(&cw, &field, &merge_addresses(&compose_field(&cw, &field), &choice));
                compose_draft_set(&cw, &field, "");
                cw.set_c_suggestions(ModelRc::default());
            });
        });
        cw.on_pick_group(|i| {
            with(|s| {
                let Some(cw) = s.cwh() else { return };
                let Some(list) = s.cfg.recipient_lists.get(i as usize).cloned() else { return };
                // Con dos listas mezcladas ya no se puede comparar con ninguna.
                s.compose_list = match s.compose_list {
                    None if cw.get_c_to().trim().is_empty() && cw.get_c_cc().trim().is_empty() => Some(i as usize),
                    _ => None,
                };
                cw.set_c_to(merge_addresses(&cw.get_c_to(), &list.to).into());
                if !list.cc.trim().is_empty() {
                    cw.set_c_cc(merge_addresses(&cw.get_c_cc(), &list.cc).into());
                    cw.set_c_show_cc(true);
                }
            });
        });
        cw.on_list_decision(|d| {
            with(|s| s.list_decision(d));
        });
        cw.on_ai_write(|| {
            with(|s| s.ai_run(false));
        });
        cw.on_ai_review(|| {
            with(|s| s.ai_run(true));
        });
        cw.on_ai_undo(|| {
            with(|s| {
                let Some(cw) = s.cwh() else { return };
                if let Some(prev) = s.ai_undo.take() {
                    cw.set_c_body(prev.into());
                }
                cw.set_ai_can_undo(false);
            });
        });
        self.cw = Some(cw.clone_strong());
        cw
    }

    fn refresh_compose_groups(&self) {
        if let Some(cw) = &self.cw {
            let groups: Vec<SharedString> = self.cfg.recipient_lists.iter().map(list_label).collect();
            cw.set_groups(ModelRc::new(VecModel::from(groups)));
        }
    }

    /// Cierra la ventana de redacción y libera su memoria.
    /// `save`: guardar lo escrito como borrador. Si no, se descarta, y con él
    /// el borrador del servidor que se estuviera editando.
    fn close_compose(&mut self, save: bool) {
        // Cerrar la ventana durante la cuenta atrás cancela el envío.
        self.send_timer = None;
        self.send_left = 0;
        let draft_id = self.compose.draft_id;
        let account = self.sender().map(|s| s.0.id);
        if let Some(acc) = account {
            if save {
                if let Ok(o) = self.outgoing() {
                    let has_content = !(o.to.trim().is_empty()
                        && o.cc.trim().is_empty()
                        && o.subject.trim().is_empty()
                        && o.body.trim().is_empty()
                        && o.attachments.is_empty());
                    if has_content {
                        self.send_to(&acc, Cmd::SaveDraft { msg: Box::new(o), replace: draft_id });
                    }
                }
            } else if let Some(id) = draft_id {
                let owner = store::get_full(&self.db, id).map(|f| f.row.account).unwrap_or(acc);
                self.send_to(&owner, Cmd::Move { id, to_role: "delete".into() });
            }
        }
        self.compose = ComposeCtx::default();
        self.ai_undo = None;
        if let Some(cw) = self.cw.take() {
            let _ = cw.hide();
            // Se suelta fuera de su propio callback.
            slint::Timer::single_shot(Duration::from_millis(50), move || {
                drop(cw);
                util::trim_memory();
            });
        }
    }

    /// Pide a la IA que redacte (o revise) el cuerpo del mensaje.
    fn ai_run(&mut self, review: bool) {
        let Some(cw) = self.cwh() else { return };
        let Some(cmd) = self.cfg.ai_command.clone().filter(|c| !c.trim().is_empty()) else { return };
        let body = cw.get_c_body().to_string();
        let style = self.cfg.ai_style.trim().to_string();
        // Las peticiones van en el idioma de la interfaz.
        let en = i18n::english();
        let style = match (style.is_empty(), en) {
            (true, _) => String::new(),
            (false, false) => format!("Indicaciones de estilo que debes respetar siempre:\n{style}\n\n"),
            (false, true) => format!("Style instructions you must always follow:\n{style}\n\n"),
        };
        let prompt = if review {
            if body.trim().is_empty() {
                return;
            }
            if en {
                format!(
                    "Check the spelling, grammar and wording of the email at the end. Fix the mistakes and improve clarity without changing the meaning, the language or the tone.\n{style}Reply only with the corrected text, without comments, quotes, subject or signature.\n\nEmail:\n{body}"
                )
            } else {
                format!(
                    "Revisa la ortografía, la gramática y la redacción del correo que va al final. Corrige los errores y mejora la claridad sin cambiar el sentido, el idioma ni el tono.\n{style}Responde solo con el texto corregido, sin comentarios, sin comillas y sin asunto ni firma.\n\nCorreo:\n{body}"
                )
            }
        } else {
            let wish = cw.get_ai_prompt().to_string();
            if wish.trim().is_empty() {
                return;
            }
            let (head, subj_l, to_l, draft_l, quoted_l) = if en {
                (
                    format!("Write the body of an email following these instructions: {wish}\n\n{style}Reply only with the body of the email, without subject, signature, quotes or comments.\n"),
                    "Subject",
                    "Recipients",
                    "Current draft, use it as a base",
                    "Email being replied to",
                )
            } else {
                (
                    format!("Redacta el cuerpo de un correo electrónico siguiendo estas instrucciones: {wish}\n\n{style}Responde solo con el cuerpo del correo, sin asunto, sin firma, sin comillas y sin comentarios.\n"),
                    "Asunto",
                    "Destinatarios",
                    "Borrador actual, úsalo como base",
                    "Correo al que se responde",
                )
            };
            let mut p = head;
            let subject = cw.get_c_subject().to_string();
            if !subject.trim().is_empty() {
                p.push_str(&format!("\n{subj_l}: {subject}\n"));
            }
            let to = compose_full(&cw, "to");
            if !to.trim().is_empty() {
                p.push_str(&format!("{to_l}: {to}\n"));
            }
            if !body.trim().is_empty() {
                p.push_str(&format!("\n{draft_l}:\n{body}\n"));
            }
            if !self.compose.quoted_text.is_empty() {
                let q: String = self.compose.quoted_text.chars().take(20_000).collect();
                p.push_str(&format!("\n{quoted_l}:\n{q}\n"));
            }
            p
        };
        cw.set_ai_busy(true);
        cw.set_c_error("".into());
        std::thread::spawn(move || {
            let result = util::run_filter(&cmd, &prompt);
            let _ = slint::invoke_from_event_loop(move || {
                with(|s| {
                    let Some(cw) = s.cwh() else { return };
                    cw.set_ai_busy(false);
                    match result {
                        Ok(t) if !t.trim().is_empty() => {
                            s.ai_undo = Some(cw.get_c_body().to_string());
                            cw.set_c_body(t.into());
                            cw.set_ai_can_undo(true);
                            cw.set_show_ai(false);
                        }
                        Ok(_) => cw.set_c_error(t("La IA no ha devuelto texto").into()),
                        Err(e) => cw.set_c_error(tf("La IA ha fallado: {}", &[&e]).into()),
                    }
                });
            });
        });
    }

    fn refresh_compose_attachments(&self) {
        let names: Vec<SharedString> = self
            .compose
            .attachments
            .iter()
            .map(|p| {
                let size = std::fs::metadata(p).map(|m| m.len() as usize).unwrap_or(0);
                let name = std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                format!("{name} ({})", util::human_size(size)).into()
            })
            .collect();
        if let Some(cw) = &self.cw {
            cw.set_c_attachments(ModelRc::new(VecModel::from(names)));
        }
    }

    /// Retoma un borrador del servidor en la ventana de redactar.
    fn edit_draft(&mut self) {
        let Some(id) = self.selected else { return };
        let Some(full) = store::get_full(&self.db, id) else { return };
        let Some(acc) = self.cfg.account(&full.row.account).cloned() else { return };
        let mut body = full.body_text.clone().unwrap_or_default();
        // La firma se vuelve a poner al enviar: se quita del texto si está al final.
        if !acc.signature_html.trim().is_empty() {
            let sig = util::html_to_text(&acc.signature_html);
            let trimmed = body.trim_end();
            if !sig.trim().is_empty() && trimmed.ends_with(sig.trim()) {
                body = trimmed[..trimmed.len() - sig.trim().len()].trim_end().to_string();
            }
        }
        let ctx = ComposeCtx {
            in_reply_to: full.in_reply_to.clone(),
            references: full.refs.clone(),
            draft_id: Some(id),
            ..Default::default()
        };
        let title = if full.row.subject.is_empty() { t("Borrador").to_string() } else { tf("Borrador: {}", &[&full.row.subject]) };
        self.open_compose(&acc.id, &title, &full.to_addrs, &full.cc_addrs, &full.row.subject, &body, ctx);
    }

    fn reply(&mut self, mode: &str) {
        let Some(id) = self.selected else { return };
        let Some(full) = store::get_full(&self.db, id) else { return };
        let Some(acc) = self.cfg.account(&full.row.account).cloned() else { return };
        let who = if full.row.from_name.is_empty() {
            full.row.from_addr.clone()
        } else {
            format!("{} <{}>", full.row.from_name, full.row.from_addr)
        };
        let when = util::long_date(full.row.date);
        let body_text = full.body_text.clone().unwrap_or_else(|| full.row.snippet.clone());
        let subject = full.row.subject.clone();
        let own: Vec<String> = std::iter::once(acc.email.to_lowercase())
            .chain(acc.aliases.iter().flat_map(|x| util::parse_addresses(x)).map(|(_, a)| a.to_lowercase()))
            .collect();
        let mine = |a: &str| {
            let a = a.to_lowercase();
            own.iter().any(|o| a.contains(o.as_str()))
        };
        if mode == "forward" {
            let subj = if subject.to_lowercase().starts_with("fwd:") || subject.to_lowercase().starts_with("rv:") {
                subject.clone()
            } else {
                format!("Fwd: {subject}")
            };
            let header = format!(
                "{}\n{}: {who}\n{}: {when}\n{}: {subject}\n{}: {}\n",
                t("---------- Mensaje reenviado ----------"),
                t("De"),
                t("Fecha"),
                t("Asunto"),
                t("Para"),
                full.to_addrs
            );
            let quoted_html = format!(
                "<div class=\"forward\">{}<br>{}</div>",
                util::html_escape(&header).replace('\n', "<br>"),
                full.body_html.clone().unwrap_or_else(|| util::html_escape(&body_text).replace('\n', "<br>"))
            );
            let ctx = ComposeCtx {
                quoted_html,
                quoted_text: format!("{header}\n{body_text}"),
                ..Default::default()
            };
            self.open_compose(&acc.id, &tf("Reenviar: {}", &[&subject]), "", "", &subj, "", ctx);
            return;
        }
        let to = if mine(&full.row.from_addr) {
            full.to_addrs.clone()
        } else if !full.reply_to.is_empty() {
            full.reply_to.clone()
        } else {
            who.clone()
        };
        let mut cc = String::new();
        if mode == "all" {
            let others: Vec<String> = full
                .to_addrs
                .split(", ")
                .chain(full.cc_addrs.split(", "))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && !mine(s) && !to.contains(s.as_str()))
                .collect();
            cc = others.join(", ");
        }
        let subj = if subject.to_lowercase().starts_with("re:") { subject.clone() } else { format!("Re: {subject}") };
        let intro = tf("El {}, {} escribió:", &[&when, &who]);
        let quoted_text = format!(
            "{intro}\n{}",
            body_text.lines().map(|l| format!("> {l}")).collect::<Vec<_>>().join("\n")
        );
        let quoted_html = format!(
            "<div class=\"quote\">{}<br><blockquote style=\"margin:0 0 0 .8ex;border-left:1px solid #ccc;padding-left:1ex\">{}</blockquote></div>",
            util::html_escape(&intro),
            full.body_html.clone().unwrap_or_else(|| util::html_escape(&body_text).replace('\n', "<br>"))
        );
        let refs = format!("{} {}", full.refs, full.message_id).trim().to_string();
        let ctx = ComposeCtx {
            in_reply_to: full.message_id.clone(),
            references: refs,
            quoted_html,
            quoted_text,
            attachments: vec![],
            draft_id: None,
        };
        self.open_compose(&acc.id, &tf("Responder: {}", &[&subject]), &to, &cc, &subj, "", ctx);
        // Si te escribieron a un alias, se responde desde ese alias.
        let seen = format!("{} {}", full.to_addrs, full.cc_addrs).to_lowercase();
        if let (Some(cw), Some(pos)) = (
            self.cwh(),
            self.senders().iter().position(|(i, _, addr)| {
                self.cfg.accounts.get(*i).is_some_and(|a| a.id == acc.id) && *addr != acc.email && seen.contains(&addr.to_lowercase())
            }),
        ) {
            cw.set_c_from(pos as i32);
        }
    }

    /// Valida y arranca la cuenta atrás. El mensaje se construye al acabar,
    /// así que lo corregido durante la espera también se envía.
    fn send(&mut self) {
        let Some(ui) = self.cwh() else { return };
        if self.send_timer.is_some() {
            return;
        }
        if let Err(e) = self.outgoing().and_then(|o| mail::build(&o).map(|_| ())) {
            ui.set_c_error(e.into());
            return;
        }
        ui.set_c_error("".into());
        if self.cfg.send_delay == 0 {
            self.do_send();
            return;
        }
        self.send_left = self.cfg.send_delay;
        ui.set_c_countdown(self.send_left as i32);
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
            with(|s| {
                s.send_left = s.send_left.saturating_sub(1);
                if let Some(c) = s.cwh() {
                    c.set_c_countdown(s.send_left as i32);
                }
                if s.send_left == 0 {
                    s.send_timer = None;
                    s.do_send();
                }
            });
        });
        self.send_timer = Some(timer);
    }

    /// Si se eligió una lista y se ha cambiado, pregunta qué hacer con ella
    /// antes de `action` (-1 enviar, otro valor programar). Devuelve si ha preguntado.
    fn ask_list(&mut self, action: i32) -> bool {
        let Some(cw) = self.cwh() else { return false };
        let Some(list) = self.compose_list.and_then(|i| self.cfg.recipient_lists.get(i)) else { return false };
        let (to, cc) = (compose_full(&cw, "to"), compose_full(&cw, "cc"));
        if address_set(&to) == address_set(&list.to) && address_set(&cc) == address_set(&list.cc) {
            return false;
        }
        let name_of = |s: &str, a: &str| {
            util::parse_addresses(s).into_iter().find(|(_, x)| x.eq_ignore_ascii_case(a)).map(|(n, x)| if n.is_empty() { x } else { n })
        };
        let before: std::collections::BTreeSet<String> = address_set(&list.to).union(&address_set(&list.cc)).cloned().collect();
        let now: std::collections::BTreeSet<String> = address_set(&to).union(&address_set(&cc)).cloned().collect();
        let all_now = format!("{to}, {cc}");
        let all_before = format!("{}, {}", list.to, list.cc);
        let added: Vec<String> = now.difference(&before).filter_map(|a| name_of(&all_now, a)).collect();
        let removed: Vec<String> = before.difference(&now).filter_map(|a| name_of(&all_before, a)).collect();
        let mut diff = Vec::new();
        if !added.is_empty() {
            diff.push(tf("Añadidos: {}.", &[&added.join(", ")]));
        }
        if !removed.is_empty() {
            diff.push(tf("Quitados: {}.", &[&removed.join(", ")]));
        }
        if diff.is_empty() {
            diff.push(t("Las mismas personas, cambiadas entre Para y Cc.").to_string());
        }
        cw.set_list_changed_diff(diff.join(" ").into());
        cw.set_new_list_name(format!("{} 2", list.name).into());
        cw.set_list_changed_name(list.name.clone().into());
        self.after_list = Some(action);
        true
    }

    /// Respuesta al aviso de lista cambiada: 0 actualizarla, 1 crear otra,
    /// 2 dejarla como estaba, 3 volver a la original, 4 seguir editando.
    fn list_decision(&mut self, d: i32) {
        let Some(cw) = self.cwh() else { return };
        cw.set_list_changed_name("".into());
        let action = self.after_list.take();
        if d == 4 {
            return;
        }
        let Some(i) = self.compose_list.take() else { return };
        let (to, cc) = (compose_full(&cw, "to"), compose_full(&cw, "cc"));
        match d {
            0 => {
                if let Some(l) = self.cfg.recipient_lists.get_mut(i) {
                    l.to = to.trim_end_matches([',', ' ']).to_string();
                    l.cc = cc.trim_end_matches([',', ' ']).to_string();
                }
            }
            1 => {
                let name = cw.get_new_list_name().trim().to_string();
                let name = if name.is_empty() { format!("{} 2", self.cfg.recipient_lists[i].name) } else { name };
                self.cfg.recipient_lists.push(config::RecipientList {
                    name,
                    to: to.trim_end_matches([',', ' ']).to_string(),
                    cc: cc.trim_end_matches([',', ' ']).to_string(),
                });
            }
            3 => {
                let l = self.cfg.recipient_lists[i].clone();
                cw.set_c_to(merge_addresses("", &l.to).into());
                cw.set_c_cc(merge_addresses("", &l.cc).into());
                cw.set_c_to_draft("".into());
                cw.set_c_cc_draft("".into());
            }
            _ => {}
        }
        if d == 0 || d == 1 {
            if let Err(e) = self.cfg.save() {
                cw.set_c_error(tf("No se pudo guardar la configuración: {}", &[&e.to_string()]).into());
            }
            self.refresh_compose_groups();
        }
        match action {
            Some(-1) => self.send(),
            Some(opt) => {
                if let Err(e) = self.queue_current(schedule_time(opt)) {
                    cw.set_c_error(e.into());
                }
            }
            None => {}
        }
    }

    fn cancel_send(&mut self) {
        self.send_timer = None;
        self.send_left = 0;
        if let Some(c) = self.cwh() {
            c.set_c_countdown(0);
        }
    }

    fn outgoing(&self) -> Result<mail::Outgoing, String> {
        let ui = self.cwh().ok_or("sin ventana de redacción")?;
        let (acc, from_name, from_addr) = self.sender().ok_or("sin cuenta")?;
        Ok(mail::Outgoing {
            from_name,
            from_addr,
            to: compose_full(&ui, "to"),
            cc: compose_full(&ui, "cc"),
            bcc: compose_full(&ui, "bcc"),
            subject: ui.get_c_subject().to_string(),
            body: ui.get_c_body().to_string(),
            signature_html: if ui.get_c_signature() { acc.signature_html.clone() } else { String::new() },
            in_reply_to: self.compose.in_reply_to.clone(),
            references: self.compose.references.clone(),
            attachments: self.compose.attachments.clone(),
            quoted_html: self.compose.quoted_html.clone(),
            quoted_text: self.compose.quoted_text.clone(),
            calendar: None,
        })
    }

    fn do_send(&mut self) {
        let Some(ui) = self.cwh() else { return };
        ui.set_c_countdown(0);
        let Some(acc_id) = self.sender().map(|s| s.0.id) else { return };
        let o = match self.outgoing() {
            Ok(o) => o,
            Err(e) => {
                ui.set_c_error(e.into());
                return;
            }
        };
        // Se valida otra vez por si se editó durante la cuenta atrás.
        if let Err(e) = mail::build(&o) {
            ui.set_c_error(e.into());
            return;
        }
        ui.set_c_error("".into());
        ui.set_c_sending(true);
        self.send_to(&acc_id, Cmd::Send(Box::new(o)));
    }

    // Cuentas

    fn open_account_form(&mut self, id: Option<&str>) {
        let ui = self.ui();
        let client_id = self.cfg.google_oauth.as_ref().map(|g| g.client_id.clone()).unwrap_or_default();
        let form = match id.and_then(|i| self.cfg.account(i)).cloned() {
            Some(a) => AccountForm {
                id: a.id.clone().into(),
                name: a.name.clone().into(),
                email: a.email.clone().into(),
                password: "".into(),
                oauth: a.auth == AuthKind::OauthGoogle,
                imap_host: a.imap_host.clone().into(),
                imap_port: a.imap_port.to_string().into(),
                smtp_host: a.smtp_host.clone().into(),
                smtp_port: a.smtp_port.to_string().into(),
                smtp_tls: a.smtp_security == SmtpSecurity::Tls,
                username: a.username.clone().unwrap_or_default().into(),
                signature: a.signature_html.clone().into(),
                client_id: client_id.into(),
                client_secret: "".into(),
                authorized: secrets::get(&secrets::refresh_key(&a.id)).is_some(),
                save_sent: a.save_sent_copy,
                aliases: a.aliases.join(", ").into(),
            },
            None => AccountForm {
                imap_port: "993".into(),
                smtp_port: "587".into(),
                client_id: client_id.into(),
                ..Default::default()
            },
        };
        self.form_account = id.map(|s| s.to_string());
        ui.set_form(form);
        let html = ui.get_form().signature.to_string();
        ui.set_form_signature_preview(styled(&rich::from_html(&html, 20_000, !self.dark), &util::html_to_text(&html)));
        ui.set_form_error("".into());
        ui.set_form_busy(false);
        ui.set_account_open(true);
    }

    fn form_to_account(&self, f: &AccountForm) -> Result<Account, String> {
        let email = f.email.trim().to_string();
        if !email.contains('@') {
            return Err(t("El correo no es válido").into());
        }
        if f.imap_host.trim().is_empty() || f.smtp_host.trim().is_empty() {
            return Err(t("Faltan los servidores IMAP y SMTP").into());
        }
        let id = if f.id.is_empty() {
            let base: String = email
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
                .collect();
            let mut id = base.clone();
            let mut n = 2;
            while self.cfg.account(&id).is_some() {
                id = format!("{base}_{n}");
                n += 1;
            }
            id
        } else {
            f.id.to_string()
        };
        let color = self
            .cfg
            .account(&id)
            .map(|a| a.color.clone())
            .unwrap_or_else(|| TONES[self.cfg.accounts.len() % TONES.len()].to_string());
        let username = f.username.trim().to_string();
        Ok(Account {
            id,
            name: f.name.trim().to_string(),
            email,
            imap_host: f.imap_host.trim().to_string(),
            imap_port: f.imap_port.trim().parse().map_err(|_| t("Puerto IMAP no válido"))?,
            smtp_host: f.smtp_host.trim().to_string(),
            smtp_port: f.smtp_port.trim().parse().map_err(|_| t("Puerto SMTP no válido"))?,
            smtp_security: if f.smtp_tls { SmtpSecurity::Tls } else { SmtpSecurity::Starttls },
            auth: if f.oauth { AuthKind::OauthGoogle } else { AuthKind::Password },
            username: if username.is_empty() { None } else { Some(username) },
            signature_html: f.signature.to_string(),
            color,
            save_sent_copy: f.save_sent,
            aliases: util::parse_addresses(&f.aliases)
                .into_iter()
                .map(|(n, a)| if n.is_empty() { a } else { format!("{n} <{a}>") })
                .collect(),
        })
    }

    /// Guarda la cuenta. Devuelve su id.
    fn save_account(&mut self, restart: bool) -> Option<String> {
        let ui = self.ui();
        let f = ui.get_form();
        let acc = match self.form_to_account(&f) {
            Ok(a) => a,
            Err(e) => {
                ui.set_form_error(e.into());
                return None;
            }
        };
        if acc.auth == AuthKind::Password {
            if !f.password.is_empty() {
                secrets::set(&secrets::password_key(&acc.id), &f.password);
            } else if secrets::get(&secrets::password_key(&acc.id)).is_none() {
                ui.set_form_error(t("Falta la contraseña").into());
                return None;
            }
        } else {
            if f.client_id.trim().is_empty() {
                ui.set_form_error(t("Falta el ID de cliente de Google").into());
                return None;
            }
            self.cfg.google_oauth = Some(config::GoogleOauth { client_id: f.client_id.trim().to_string() });
            if !f.client_secret.is_empty() {
                secrets::set(secrets::GOOGLE_SECRET_KEY, f.client_secret.trim());
            }
        }
        let id = acc.id.clone();
        match self.cfg.accounts.iter_mut().find(|a| a.id == id) {
            Some(slot) => *slot = acc.clone(),
            None => self.cfg.accounts.push(acc.clone()),
        }
        if let Err(e) = self.cfg.save() {
            ui.set_form_error(tf("No se pudo guardar la configuración: {}", &[&e.to_string()]).into());
            return None;
        }
        let mut form = f.clone();
        form.id = id.clone().into();
        form.password = "".into();
        form.client_secret = "".into();
        ui.set_form(form);
        self.form_account = Some(id.clone());
        if restart {
            self.start_worker(acc);
        }
        self.refresh_accounts();
        self.refresh_all();
        Some(id)
    }

    fn remove_account(&mut self) {
        let Some(id) = self.form_account.clone() else { return };
        if let Some(tx) = self.workers.remove(&id) {
            let _ = tx.send(Cmd::Shutdown);
        }
        self.cfg.accounts.retain(|a| a.id != id);
        let _ = self.cfg.save();
        secrets::delete(&secrets::password_key(&id));
        secrets::delete(&secrets::refresh_key(&id));
        let _ = store::forget_account(&self.db, &id);
        if self.account == id {
            self.account.clear();
        }
        self.statuses.remove(&id);
        let ui = self.ui();
        ui.set_account_open(false);
        ui.set_reading(false);
        self.selected = None;
        self.refresh_accounts();
        self.refresh_all();
    }

    fn handle_event(&mut self, ev: Event) {
        let ui = self.ui();
        match ev {
            Event::Status { account, text } => {
                self.statuses.insert(account, text);
                self.update_status();
            }
            Event::NotificationAction { id, action } => {
                let ui = self.ui();
                match action.as_str() {
                    "leido" => {
                        if let Some(full) = store::get_full(&self.db, id) {
                            let _ = store::set_flag_by_msgid(&self.db, &full.row.account, &full.message_id, "seen", true);
                            let _ = store::set_flags(&self.db, &full.row.account, &full.row.folder, full.row.uid, true, full.row.flagged);
                            self.send_to(&full.row.account, Cmd::SetSeen { id, on: true });
                            self.refresh_all();
                        }
                    }
                    "archivar" => self.move_ids(&[id], "archive"),
                    _ => {
                        ui.window().set_minimized(false);
                        let _ = ui.show();
                        if id >= 0 {
                            self.show_message(id);
                        }
                    }
                }
            }
            Event::Synced { account } => {
                self.synced.insert(account.clone(), chrono::Utc::now().timestamp());
                self.failed.insert(account, false);
                self.update_status();
            }
            Event::Error { account, text } => {
                self.failed.insert(account.clone(), true);
                let email = self.cfg.account(&account).map(|a| a.email.clone()).unwrap_or_default();
                ui.set_error(format!("{email}: {text}").into());
                self.statuses.insert(account, String::new());
                self.update_status();
                ui.set_searching_server(false);
                if let Some(cw) = self.cwh().filter(|c| c.get_c_sending()) {
                    cw.set_c_sending(false);
                    cw.set_c_error(text.into());
                }
            }
            Event::ListChanged => {
                ui.set_error("".into());
                self.refresh_all();
            }
            Event::FoldersChanged => self.refresh_nav(),
            Event::BodyReady { id } => {
                if self.selected == Some(id) {
                    self.show_message(id);
                }
                self.refresh_list();
            }
            Event::QueuedSent { outbox_id, error } => {
                self.in_flight.remove(&outbox_id);
                match error {
                    None => {
                        let _ = store::outbox_remove(&self.db, outbox_id);
                    }
                    Some(e) => {
                        let tries = store::outbox_list(&self.db).into_iter().find(|q| q.id == outbox_id).map(|q| q.tries).unwrap_or(0);
                        let wait = (60_i64 << tries.min(6)).min(3600);
                        let _ = store::outbox_retry(&self.db, outbox_id, chrono::Utc::now().timestamp() + wait, &e);
                    }
                }
                self.refresh_outbox();
            }
            Event::InlineImages { id, parts } => {
                if self.html_src.as_ref().map(|x| x.0) == Some(id) {
                    self.add_html_images(id, parts.into_iter().map(|(c, b)| (format!("cid:{c}"), b)).collect());
                } else if self.images_for == Some(id) {
                    decode_images(id, parts.into_iter().map(|(_, b)| b).collect());
                }
            }
            Event::Labels { id, labels } => {
                if self.selected == Some(id) {
                    self.fill_labels(&labels);
                }
            }
            Event::DraftSaved { error } => match error {
                None => {
                    self.statuses.insert("borrador".into(), String::new());
                    ui.set_error("".into());
                }
                Some(e) => ui.set_error(tf("No se pudo guardar el borrador: {}", &[&e]).into()),
            },
            Event::Sent { error, .. } => match error {
                None => self.close_compose(false),
                Some(e) => {
                    // Sin conexión: a la bandeja de salida, que reintenta sola.
                    let offline = ["onnect", "timed out", "esolv", "etwork", "Sin conexión", "unreachable"].iter().any(|k| e.contains(k));
                    if offline && self.queue_current(chrono::Utc::now().timestamp() + 60).is_ok() {
                        ui.set_error(t("Sin conexión: el correo queda en la bandeja de salida y se enviará en cuanto se pueda.").into());
                    } else if let Some(cw) = &self.cw {
                        cw.set_c_sending(false);
                        cw.set_c_error(e.into());
                    }
                }
            },
            Event::ThreadFetched { id } => {
                if self.selected == Some(id) {
                    self.show_message(id);
                }
            }
            Event::SearchResults { seq, ids } => {
                if seq == self.search_seq {
                    self.server_ids.extend(ids);
                    ui.set_searching_server(false);
                    self.refresh_list();
                }
            }
            Event::Authorized { error, .. } => {
                ui.set_form_busy(false);
                match error {
                    None => {
                        let mut f = ui.get_form();
                        f.authorized = true;
                        ui.set_form(f);
                        ui.set_form_error("".into());
                    }
                    Some(e) => ui.set_form_error(e.into()),
                }
            }
        }
    }
}

/// Lee el esquema de color de KDE o GNOME para el modo "sistema".
fn system_prefers_dark() -> bool {
    if let Ok(t) = std::env::var("GTK_THEME") {
        if t.to_lowercase().contains("dark") {
            return true;
        }
    }
    if let Some(cfg) = dirs::config_dir() {
        if let Ok(s) = std::fs::read_to_string(cfg.join("kdeglobals")) {
            let mut in_window = false;
            for line in s.lines() {
                let line = line.trim();
                if line.starts_with('[') {
                    in_window = line == "[Colors:Window]";
                    continue;
                }
                if in_window {
                    if let Some(v) = line.strip_prefix("BackgroundNormal=") {
                        let parts: Vec<f32> = v.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                        if parts.len() >= 3 {
                            let lum = 0.2126 * parts[0] + 0.7152 * parts[1] + 0.0722 * parts[2];
                            return lum < 128.0;
                        }
                    }
                }
            }
        }
    }
    if let Ok(o) = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
    {
        return String::from_utf8_lossy(&o.stdout).contains("dark");
    }
    false
}

fn main() -> Result<(), slint::PlatformError> {
    util::tune_memory();
    // Solo el renderizador por software: sin contexto OpenGL ni GPU, menos memoria.
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }
    // Lo que trae la línea de órdenes: un enlace mailto: del navegador o nada.
    let mailto = std::env::args().find(|a| a.to_ascii_lowercase().starts_with("mailto:"));
    let offline = std::env::args().any(|a| a == "--offline");
    if !offline && instance::forward(mailto.as_deref().unwrap_or("mostrar")) {
        return Ok(());
    }
    let cfg = Config::load();
    let db = match store::open() {
        Ok(db) => db,
        Err(e) => {
            eprintln!("No se pudo abrir la caché: {e}");
            std::process::exit(1);
        }
    };
    let ui = AppWindow::new()?;
    // Mismo identificador que el lanzador, para que el escritorio (Wayland y
    // X11) asocie la ventana a su icono y entrada del menú.
    let _ = slint::set_xdg_app_id("io.github.alarvi019.ALarviMail");
    i18n::init(&cfg.language);
    let weak = ui.as_weak();
    let sink: worker::EventSink = Arc::new(move |ev: Event| {
        let _ = slint::invoke_from_event_loop(move || {
            with(|s| s.handle_event(ev));
        });
    });
    let rows = Rc::new(VecModel::<MsgRow>::default());
    ui.set_messages(ModelRc::from(rows.clone()));
    ui.set_notifications(cfg.notifications);

    let state = State {
        ui: weak.clone(),
        cfg,
        db,
        workers: HashMap::new(),
        sink,
        account: String::new(),
        view: View::Role("inbox".into()),
        nav_key: "role:inbox".into(),
        unread_only: false,
        search: String::new(),
        search_seq: 0,
        server_ids: vec![],
        limit: PAGE,
        rows,
        row_ids: vec![],
        selected: None,
        compose: ComposeCtx::default(),
        statuses: HashMap::new(),
        translation: None,
        show_translation: false,
        dark: false,
        base_scale: 1.0,
        zoom: 0,
        compose_list: None,
        after_list: None,
        cw: None,
        checked: Vec::new(),
        anchor: None,
        pending_delete: Vec::new(),
        outbox_timer: None,
        tray: None,
        images_for: None,
        html_view: None,
        html_src: None,
        html_for: None,
        html_text: false,
        html_imgs: Vec::new(),
        html_key: None,
        html_gen: 0,
        body_width: 0.0,
        html_links: Vec::new(),
        html_ratio: 1.0,
        html_quotes: false,
        scrolled_to: None,
        thread_asked: Default::default(),
        plugins: Arc::new(plugins::load()),
        plugin_buttons: Vec::new(),
        plugin_for: None,
        toast_timer: None,
        html_painted: None,
        in_flight: std::collections::HashSet::new(),
        synced: HashMap::new(),
        send_timer: None,
        send_left: 0,
        failed: HashMap::new(),
        ai_undo: None,
        form_account: None,
    };
    STATE.with(|s| *s.borrow_mut() = Some(state));
    with(|s| {
        // La carpeta de inicio, si alguna cuenta la tiene ya en la caché.
        let start = s.cfg.start_view.clone();
        if start != "inbox" && s.account_ids().iter().any(|a| store::folder_by_role(&s.db, a, &start).is_some()) {
            s.nav_key = format!("role:{start}");
            s.view = View::Role(start);
        }
        s.apply_theme();
        s.refresh_filters();
        s.refresh_accounts();
        s.refresh_all();
        // --offline: solo la caché, sin conectar (útil para probar la interfaz).
        if !offline {
            s.start_workers();
        }
    });

    ui.on_select_account(|id| {
        with(|s| {
            s.account = id.to_string();
            if let View::Folder(acc, _) = &s.view {
                if *acc != s.account {
                    s.view = View::Role("inbox".into());
                    s.nav_key = "role:inbox".into();
                }
            }
            s.limit = PAGE;
            s.ui().set_current_account(id);
            s.refresh_all();
        });
    });
    ui.on_select_nav(|key| {
        with(|s| {
            let k = key.to_string();
            s.view = if let Some(r) = k.strip_prefix("role:") {
                View::Role(r.to_string())
            } else if let Some(f) = k.strip_prefix("folder:") {
                View::Folder(s.account.clone(), f.to_string())
            } else {
                return;
            };
            s.nav_key = k;
            s.limit = PAGE;
            s.search.clear();
            s.server_ids.clear();
            let ui = s.ui();
            ui.set_search_text("".into());
            // Las carpetas que no se sincronizan al arrancar se traen al abrirlas.
            let targets: Vec<(String, String)> = match &s.view {
                View::Role(r) => s
                    .account_ids()
                    .into_iter()
                    .filter_map(|a| store::folder_by_role(&s.db, &a, r).map(|f| (a, f)))
                    .collect(),
                View::Folder(a, f) => vec![(a.clone(), f.clone())],
            };
            for (a, f) in targets {
                s.send_to(&a, Cmd::SyncFolder(f));
            }
            s.refresh_all();
        });
    });
    ui.on_select_message(|id| {
        with(|s| s.show_message(id as i64));
    });
    ui.on_navigate(|d| {
        with(|s| s.select_next(d));
    });
    ui.on_toggle_filter(|token| {
        with(|s| {
            let token = token.to_string();
            let mut parts: Vec<String> = s.search.split_whitespace().map(String::from).collect();
            let open_ended = token.ends_with(':');
            if !open_ended && parts.contains(&token) {
                parts.retain(|p| *p != token);
            } else {
                // Los periodos se excluyen entre sí.
                if token.starts_with("newer_than:") {
                    parts.retain(|p| !p.starts_with("newer_than:"));
                }
                parts.push(token.clone());
            }
            let mut text = parts.join(" ");
            // Tras «from:» se sigue escribiendo el valor; si no, se deja un espacio.
            if !open_ended && !text.is_empty() {
                text.push(' ');
            }
            s.search = text.trim().to_string();
            s.search_seq += 1;
            s.server_ids.clear();
            let ui = s.ui();
            ui.set_search_text(text.into());
            ui.set_searching_server(false);
            s.refresh_filters();
            s.refresh_list();
        });
    });
    ui.on_search_edited(|text| {
        with(|s| {
            s.search = text.to_string();
            s.search_seq += 1;
            s.server_ids.clear();
            s.ui().set_searching_server(false);
            s.refresh_filters();
            s.refresh_list();
        });
    });
    ui.on_search_submit(|text| {
        with(|s| {
            let q = text.trim().to_string();
            if q.is_empty() {
                return;
            }
            s.search = q.clone();
            s.search_seq += 1;
            s.server_ids.clear();
            s.ui().set_searching_server(true);
            for a in s.account_ids() {
                s.send_to(&a, Cmd::Search { query: q.clone(), seq: s.search_seq });
            }
            s.refresh_list();
        });
    });
    ui.on_toggle_unread(|| {
        with(|s| {
            s.unread_only = !s.unread_only;
            s.refresh_list();
        });
    });
    ui.on_refresh(|| {
        with(|s| {
            s.ui().set_error("".into());
            for a in s.account_ids() {
                s.send_to(&a, Cmd::SyncFolder("INBOX".into()));
                if let View::Role(r) = &s.view {
                    if r != "inbox" {
                        if let Some(f) = store::folder_by_role(&s.db, &a, r) {
                            s.send_to(&a, Cmd::SyncFolder(f));
                        }
                    }
                }
            }
            if let View::Folder(a, f) = &s.view {
                s.send_to(a, Cmd::SyncFolder(f.clone()));
            }
        });
    });
    ui.on_load_more(|| {
        with(|s| {
            s.limit += PAGE;
            if (s.row_ids.len() as u32) < s.limit && s.search.is_empty() {
                let targets: Vec<(String, String)> = match &s.view {
                    View::Role(r) => s
                        .account_ids()
                        .into_iter()
                        .filter_map(|a| store::folder_by_role(&s.db, &a, r).map(|f| (a, f)))
                        .collect(),
                    View::Folder(a, f) => vec![(a.clone(), f.clone())],
                };
                for (a, f) in targets {
                    s.send_to(&a, Cmd::LoadOlder(f));
                }
            }
            s.refresh_list();
        });
    });
    ui.on_toggle_star(|id| {
        with(|s| s.toggle_star(id as i64));
    });
    ui.on_star_current(|| {
        with(|s| {
            if let Some(id) = s.selected {
                s.toggle_star(id);
            }
        });
    });
    ui.on_archive(|| {
        with(|s| s.move_selected("archive"));
    });
    ui.on_delete(|| {
        with(|s| s.move_selected("trash"));
    });
    ui.on_spam(|| {
        with(|s| s.move_selected("junk"));
    });
    ui.on_move_inbox(|| {
        with(|s| s.move_selected("inbox"));
    });
    ui.on_mark_unread(|| {
        with(|s| s.bulk("unread"));
    });
    ui.on_row_clicked(|id, shift, ctrl| {
        with(|s| s.row_clicked(id as i64, shift, ctrl));
    });
    ui.on_outbox_send_now(|id| {
        with(|s| {
            let _ = store::outbox_set_due(&s.db, id as i64, 0);
            s.process_outbox();
        });
    });
    ui.on_outbox_cancel(|id| {
        with(|s| {
            let id = id as i64;
            if s.in_flight.contains(&id) {
                return;
            }
            let Some(q) = store::outbox_list(&s.db).into_iter().find(|q| q.id == id) else { return };
            let _ = store::outbox_remove(&s.db, id);
            s.refresh_outbox();
            s.ui().set_outbox_open(false);
            if let Ok(o) = serde_json::from_str::<mail::Outgoing>(&q.payload) {
                let ctx = ComposeCtx {
                    in_reply_to: o.in_reply_to.clone(),
                    references: o.references.clone(),
                    quoted_html: o.quoted_html.clone(),
                    quoted_text: o.quoted_text.clone(),
                    attachments: o.attachments.clone(),
                    draft_id: None,
                };
                s.open_compose(&q.account, t("Mensaje nuevo"), &o.to, &o.cc, &o.subject, &o.body, ctx);
                if let Some(cw) = s.cwh() {
                    if !o.bcc.is_empty() {
                        cw.set_c_bcc(o.bcc.into());
                        cw.set_c_show_cc(true);
                    }
                    cw.set_c_signature(!o.signature_html.is_empty());
                }
            }
        });
    });
    ui.on_load_images(|| {
        with(|s| s.load_images(true));
    });
    ui.on_images_always(|yes| {
        with(|s| {
            s.ui().set_r_ask_images(SharedString::new());
            let Some(id) = s.selected else { return };
            let Some(full) = store::get_full(&s.db, id) else { return };
            let addr = full.row.from_addr.to_lowercase();
            if yes && !addr.is_empty() && !s.cfg.images_from.contains(&addr) {
                s.cfg.images_from.push(addr);
                let _ = s.cfg.save();
            }
        });
    });
    ui.on_toggle_quotes(|| {
        with(|s| {
            s.html_quotes = !s.html_quotes;
            s.ui().set_r_quotes_open(s.html_quotes);
            s.html_key = None;
            s.request_html();
        });
    });
    ui.on_cal_reply(|status| {
        with(|s| {
            let Some(id) = s.selected else { return };
            let Some(full) = store::get_full(&s.db, id) else { return };
            let Some(ev) = full.calendar.as_deref().and_then(ics::parse) else { return };
            let Some(acc) = s.cfg.account(&full.row.account).cloned() else { return };
            let (sentence, prefix, answer) = match status.as_str() {
                "ACCEPTED" => ("{} ha aceptado la invitación «{}».", t("Aceptado"), t("Has respondido que sí")),
                "TENTATIVE" => ("{} ha respondido quizás a la invitación «{}».", t("Provisional"), t("Has respondido quizás")),
                _ => ("{} ha rechazado la invitación «{}».", t("Rechazado"), t("Has respondido que no")),
            };
            let who = if acc.name.is_empty() { acc.email.clone() } else { acc.name.clone() };
            let o = mail::Outgoing {
                from_name: acc.name.clone(),
                from_addr: acc.email.clone(),
                to: ev.organizer.clone(),
                subject: format!("{prefix}: {}", ev.summary),
                body: tf(sentence, &[&who, &ev.summary]),
                calendar: Some(ics::reply(&ev, &acc.email, &acc.name, &status)),
                ..Default::default()
            };
            if let Err(e) = mail::build(&o) {
                s.ui().set_error(e.into());
                return;
            }
            // Por la bandeja de salida: si no hay conexión, se reintenta sola.
            if let Ok(payload) = serde_json::to_string(&o) {
                let _ = store::outbox_add(&s.db, &acc.id, 0, &payload);
                s.process_outbox();
                s.ui().set_r_cal_answer(answer.into());
            }
        });
    });
    ui.on_open_labels(|| {
        with(|s| {
            let Some(id) = s.selected else { return };
            let Some(full) = store::get_full(&s.db, id) else { return };
            let ui = s.ui();
            ui.set_labels(ModelRc::default());
            ui.set_labels_loading(true);
            ui.set_labels_open(true);
            s.send_to(&full.row.account, Cmd::GetLabels { id });
        });
    });
    ui.on_toggle_label(|name, on| {
        with(|s| {
            let Some(id) = s.selected else { return };
            let Some(full) = store::get_full(&s.db, id) else { return };
            s.send_to(&full.row.account, Cmd::SetLabel { id, label: name.to_string(), on });
            // Se marca ya en pantalla; el servidor lo confirma por detrás.
            let ui = s.ui();
            let model = ui.get_labels();
            for i in 0..model.row_count() {
                if let Some(mut l) = model.row_data(i) {
                    if l.name == name {
                        l.on = on;
                        model.set_row_data(i, l);
                    }
                }
            }
        });
    });
    ui.on_confirm_accept(|| {
        with(|s| {
            let ids = std::mem::take(&mut s.pending_delete);
            s.checked.clear();
            s.move_ids(&ids, "trash");
            s.sync_checked();
        });
    });
    ui.on_bulk(|action| {
        with(|s| s.bulk(&action));
    });
    ui.on_edit_draft(|| {
        with(|s| s.edit_draft());
    });
    ui.on_reply(|| {
        with(|s| s.reply("one"));
    });
    ui.on_reply_all(|| {
        with(|s| s.reply("all"));
    });
    ui.on_forward(|| {
        with(|s| s.reply("forward"));
    });
    ui.on_open_html(|| {
        with(|s| {
            let Some(id) = s.selected else { return };
            let Some(full) = store::get_full(&s.db, id) else { return };
            // En Gmail se abre el mensaje en su web, buscándolo por su Message-ID.
            if let Some(acc) = s.cfg.account(&full.row.account).filter(|a| a.is_gmail()) {
                let mid = full.message_id.trim().trim_start_matches('<').trim_end_matches('>');
                if !mid.is_empty() {
                    let url = format!(
                        "https://mail.google.com/mail/?authuser={}#search/rfc822msgid%3A{}",
                        util::url_encode(&acc.email),
                        util::url_encode(mid)
                    );
                    util::open_url(&url);
                    return;
                }
            }
            let Some(html) = full.body_html else { return };
            let dir = config::runtime_dir();
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(format!("mensaje-{id}.html"));
            if std::fs::write(&path, html).is_ok() {
                config::set_private(&path);
                util::open_url(&format!("file://{}", path.display()));
            }
        });
    });
    ui.on_open_link(|url| util::open_url(&url));
    ui.on_translate(|| {
        with(|s| s.translate());
    });
    {
        let w = ui.as_weak();
        ui.on_win_minimize(move || {
            if let Some(ui) = w.upgrade() {
                ui.window().set_minimized(true);
            }
        });
        let w = ui.as_weak();
        ui.on_win_toggle_maximize(move || {
            if let Some(ui) = w.upgrade() {
                let max = !ui.window().is_maximized();
                ui.window().set_maximized(max);
                ui.set_is_maximized(max);
            }
        });
        let w = ui.as_weak();
        // Doble clic en la barra de arriba: maximizar o volver. Si no, arrastrar.
        let last_press: std::rc::Rc<std::cell::Cell<Option<std::time::Instant>>> = Default::default();
        ui.on_title_press(move || {
            let Some(ui) = w.upgrade() else { return };
            let now = std::time::Instant::now();
            if last_press.get().is_some_and(|t| now.duration_since(t) < Duration::from_millis(400)) {
                last_press.set(None);
                let max = !ui.window().is_maximized();
                ui.window().set_maximized(max);
                ui.set_is_maximized(max);
                return;
            }
            last_press.set(Some(now));
            use slint::winit_030::WinitWindowAccessor;
            ui.window().with_winit_window(|w| {
                let _ = w.drag_window();
            });
        });
        ui.on_row_menu(|id, action| {
            with(|s| s.row_menu(id as i64, &action));
        });
        ui.on_copied(|| {
            with(|s| s.toast(t("Texto copiado")));
        });
        let w = ui.as_weak();
        ui.on_win_resized(move || {
            if let Some(ui) = w.upgrade() {
                ui.set_is_maximized(ui.window().is_maximized());
            }
        });
        ui.on_win_close(|| {
            with(|s| s.close_main());
        });
        ui.window().on_close_requested(|| {
            with(|s| s.close_main());
            slint::CloseRequestResponse::KeepWindowShown
        });
    }
    ui.on_save_attachment(|index| {
        let Some((account, id, name)) = with(|s| {
            let id = s.selected?;
            let full = store::get_full(&s.db, id)?;
            let name = full
                .attach_meta
                .unwrap_or_default()
                .lines()
                .find(|l| l.split('\t').nth(2) == Some(&index.to_string()))
                .and_then(|l| l.split('\t').next().map(|x| x.to_string()))
                .unwrap_or_else(|| "adjunto".into());
            Some((full.row.account, id, name))
        })
        .flatten() else {
            return;
        };
        // El diálogo de guardar bloquea: va en un hilo corto.
        std::thread::spawn(move || {
            if let Some(path) = util::pick_save(&name) {
                let _ = slint::invoke_from_event_loop(move || {
                    with(|s| s.send_to(&account, Cmd::SaveAttachment { id, index: index as usize, path }));
                });
            }
        });
    });
    ui.on_compose(|| {
        with(|s| {
            let acc = s.account.clone();
            s.open_compose(&acc, t("Mensaje nuevo"), "", "", "", "", ComposeCtx::default());
        });
    });
    ui.on_edit_list(|i| {
        with(|s| {
            let ui = s.ui();
            let form = match s.cfg.recipient_lists.get(i.max(0) as usize).filter(|_| i >= 0) {
                Some(l) => ListForm { index: i, name: l.name.clone().into(), to: l.to.clone().into(), cc: l.cc.clone().into() },
                None => ListForm { index: -1, ..Default::default() },
            };
            ui.set_list_form(form);
            ui.set_list_open(true);
        });
    });
    ui.on_list_save(|| {
        with(|s| {
            let ui = s.ui();
            let f = ui.get_list_form();
            let list = config::RecipientList {
                name: f.name.trim().to_string(),
                to: f.to.trim().trim_end_matches(',').to_string(),
                cc: f.cc.trim().trim_end_matches(',').to_string(),
            };
            match s.cfg.recipient_lists.get_mut(f.index.max(0) as usize).filter(|_| f.index >= 0) {
                Some(slot) => *slot = list,
                None => s.cfg.recipient_lists.push(list),
            }
            if let Err(e) = s.cfg.save() {
                ui.set_error(tf("No se pudo guardar la configuración: {}", &[&e.to_string()]).into());
            }
            ui.set_list_open(false);
            s.refresh_accounts();
            s.refresh_compose_groups();
        });
    });
    ui.on_list_remove(|| {
        with(|s| {
            let ui = s.ui();
            let i = ui.get_list_form().index;
            if i >= 0 && (i as usize) < s.cfg.recipient_lists.len() {
                s.cfg.recipient_lists.remove(i as usize);
                let _ = s.cfg.save();
            }
            ui.set_list_open(false);
            s.refresh_accounts();
            s.refresh_compose_groups();
        });
    });
    ui.on_set_tray(|on| {
        with(|s| {
            s.cfg.tray = on;
            let _ = s.cfg.save();
            s.set_tray(on);
            s.ui().set_tray_on(on);
        });
    });
    ui.on_set_language(|lang| {
        with(|s| {
            s.cfg.language = lang.to_string();
            let _ = s.cfg.save();
            s.ui().set_language(lang);
        });
    });
    ui.on_zoom_preview(|pct| {
        with(|s| {
            if s.zoom != pct {
                s.zoom = pct;
                s.apply_zoom();
            }
        });
    });
    ui.on_set_zoom(|pct| {
        with(|s| s.set_zoom(pct));
    });
    ui.on_columns_changed(|| {
        with(|s| {
            let ui = s.ui();
            s.cfg.nav_width = ui.get_nav_width().round();
            s.cfg.list_width = ui.get_list_width().round();
            s.cfg.nav_hidden = ui.get_nav_hidden();
            let _ = s.cfg.save();
        });
    });
    ui.on_set_light_body(|on| {
        with(|s| {
            s.cfg.light_body = on;
            let _ = s.cfg.save();
            s.ui().set_light_body(on);
            if let Some(id) = s.selected {
                s.show_message(id);
            }
        });
    });
    ui.on_set_conversations(|on| {
        with(|s| {
            s.cfg.conversations = on;
            let _ = s.cfg.save();
            s.ui().set_conversations(on);
            s.refresh_list();
            if let Some(id) = s.selected {
                s.show_message(id);
            }
        });
    });
    ui.on_open_in_thread(|id| {
        with(|s| s.show_message(id as i64));
    });
    ui.on_set_layout(|pane, compact| {
        with(|s| {
            s.cfg.reading_pane = pane;
            s.cfg.compact = compact;
            let _ = s.cfg.save();
            let ui = s.ui();
            ui.set_pane(pane);
            ui.set_compact(compact);
        });
    });
    ui.on_body_resized(|w| {
        with(|s| {
            s.body_width = w;
            s.request_html();
        });
    });
    ui.on_plugin_action(|i| {
        with(|s| {
            let (Some(id), Some(b)) = (s.selected, s.plugin_buttons.get(i as usize).cloned()) else { return };
            let Some(full) = store::get_full(&s.db, id) else { return };
            let info = s.plugin_info(&full);
            let Some(p) = s.plugins.get(b.plugin).cloned() else { return };
            s.toast(&format!("{}…", b.action.label));
            let _ = std::thread::Builder::new().name("complemento".into()).spawn(move || {
                let out = plugins::action(&p, &b.action.id, &info);
                if let Some(url) = out.open_url.as_deref().filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
                    util::open_url(url);
                }
                let _ = slint::invoke_from_event_loop(move || {
                    with(|s| match out.message {
                        Some(m) if !out.ok => s.ui().set_error(m.into()),
                        Some(m) => s.toast(&m),
                        None => s.ui().set_toast(SharedString::new()),
                    });
                });
            });
        });
    });
    ui.on_html_click(|x, y| {
        with(|s| {
            if let Some(url) = s.html_link(x, y).map(String::from) {
                s.open_html_link(url);
            }
        });
    });
    ui.on_html_select(|x0, y0, x1, y1| {
        with(|s| {
            if let (Some(v), Some((id, _))) = (&s.html_view, &s.html_src) {
                let k = s.html_ratio;
                v.select(*id, x0 * k, y0 * k, x1 * k, y1 * k);
            }
        });
    });
    ui.on_html_sel_clear(|| {
        with(|s| s.clear_selection());
    });
    ui.on_dismiss_error(|| {
        with(|s| s.ui().set_error(SharedString::new()));
    });
    ui.on_html_link_at(|x, y| with(|s| s.html_link(x, y).is_some()).unwrap_or(false));
    ui.on_toggle_html(|| {
        with(|s| {
            let Some(id) = s.selected else { return };
            s.html_text = !s.html_text;
            s.html_off();
            s.show_message(id);
        });
    });
    ui.on_close_reading(|| {
        with(|s| {
            s.html_off();
            s.scrolled_to = None;
            s.html_painted = None;
            s.selected = None;
            let ui = s.ui();
            ui.set_reading(false);
            ui.set_selected_id(-1);
        });
    });
    ui.on_set_send_delay(|secs| {
        with(|s| {
            s.cfg.send_delay = secs.max(0) as u32;
            let _ = s.cfg.save();
            s.ui().set_send_delay(secs);
        });
    });
    ui.on_save_ai_style(|text| {
        with(|s| {
            s.cfg.ai_style = text.trim().to_string();
            if let Err(e) = s.cfg.save() {
                s.ui().set_error(tf("No se pudo guardar la configuración: {}", &[&e.to_string()]).into());
            }
        });
    });
    ui.on_set_theme(|mode| {
        with(|s| {
            s.cfg.theme = mode.to_string();
            let _ = s.cfg.save();
            s.apply_theme();
        });
    });
    ui.on_set_notifications(|on| {
        with(|s| {
            s.cfg.notifications = on;
            let _ = s.cfg.save();
        });
    });
    ui.on_new_account(|| {
        with(|s| s.open_account_form(None));
    });
    ui.on_edit_account(|id| {
        with(|s| s.open_account_form(Some(&id)));
    });
    ui.on_account_email_edited(|email| {
        with(|s| {
            let ui = s.ui();
            let mut f = ui.get_form();
            if let Some((ih, ip, sh, sp, sec)) = config::preset(&email) {
                f.imap_host = ih.into();
                f.imap_port = ip.to_string().into();
                f.smtp_host = sh.into();
                f.smtp_port = sp.to_string().into();
                f.smtp_tls = sec == SmtpSecurity::Tls;
                ui.set_form(f);
            }
        });
    });
    ui.on_account_save(|| {
        with(|s| {
            if s.save_account(true).is_some() {
                s.ui().set_account_open(false);
            }
        });
    });
    ui.on_account_authorize(|| {
        with(|s| {
            let ui = s.ui();
            let mut f = ui.get_form();
            f.oauth = true;
            ui.set_form(f);
            if let Some(id) = s.save_account(false) {
                let acc = s.cfg.account(&id).cloned();
                if let Some(acc) = acc {
                    ui.set_form_busy(true);
                    ui.set_form_error(t("Autoriza la cuenta en el navegador que se acaba de abrir").into());
                    s.start_worker(acc);
                    s.send_to(&id, Cmd::Authorize);
                }
            }
        });
    });
    ui.on_signature_edited(|html| {
        with(|s| s.ui().set_form_signature_preview(styled(&rich::from_html(&html, 20_000, !s.dark), &util::html_to_text(&html))));
    });
    ui.on_account_remove(|| {
        with(|s| s.remove_account());
    });

    // Recorte de la caché en un hilo corto con su propia conexión, al arrancar.
    {
        let max = with(|s| s.cfg.cache_body_mb).unwrap_or(300) * 1024 * 1024;
        let _ = std::thread::Builder::new().name("recorte".into()).stack_size(256 * 1024).spawn(move || {
            if let Ok(c) = store::open() {
                let _ = store::prune_bodies(&c, max);
            }
        });
    }
    with(|s| {
        s.refresh_outbox();
        let on = s.cfg.tray;
        s.set_tray(on);
    });
    if !offline {
        // La bandeja de salida se mira al arrancar y cada 30 segundos.
        let t = slint::Timer::default();
        t.start(slint::TimerMode::Repeated, Duration::from_secs(30), || {
            with(|s| s.process_outbox());
        });
        with(|s| s.outbox_timer = Some(t));
        slint::Timer::single_shot(Duration::from_secs(8), || {
            with(|s| s.process_outbox());
        });
        instance::listen(|msg| {
            let _ = slint::invoke_from_event_loop(move || {
                with(|s| s.remote(&msg));
            });
        });
    }
    ui.show()?;
    // Tamaño de la interfaz sobre la escala del sistema. La antigua escala
    // fija se pasa a este ajuste relativo. Se aplica con el primer evento de
    // la ventana, más abajo.
    with(|s| {
        let ui = s.ui();
        s.zoom = s
            .cfg
            .zoom
            .unwrap_or_else(|| s.cfg.scale.map(|sc| ((sc - 1.0) * 100.0 / 5.0).round() as i32 * 5).unwrap_or(0))
            .clamp(-50, 100);
        ui.set_zoom(s.zoom);
    });
    // Si el sistema cambia de escala (otra pantalla, otros ajustes), se vuelve
    // a aplicar el tamaño del usuario encima.
    {
        use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
        ui.window().on_winit_window_event(|_, ev| {
            // Con el primer evento la ventana ya existe y tiene la escala del
            // sistema: es el momento de poner encima la del usuario. Antes, la
            // creación de la ventana la pisaba.
            static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
            if FIRST.swap(false, std::sync::atomic::Ordering::Relaxed) {
                slint::Timer::single_shot(Duration::from_millis(0), || {
                    with(|s| {
                        s.base_scale = s.ui().window().scale_factor();
                        if s.zoom != 0 {
                            s.apply_zoom();
                        }
                    });
                });
            }
            if let WindowEvent::ScaleFactorChanged { scale_factor, .. } = ev {
                let sf = *scale_factor as f32;
                slint::Timer::single_shot(Duration::from_millis(0), move || {
                    with(|s| {
                        s.base_scale = sf;
                        if s.zoom != 0 {
                            s.apply_zoom();
                        }
                    });
                });
            }
            EventResult::Propagate
        });
    }
    if let Some(uri) = mailto {
        with(|s| s.remote(&uri));
    }
    slint::run_event_loop()?;
    with(|s| {
        for tx in s.workers.values() {
            let _ = tx.send(Cmd::Shutdown);
        }
    });
    // Margen corto para que los hilos cierren sesión IMAP limpiamente.
    std::thread::sleep(Duration::from_millis(150));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direcciones_como_chips() {
        let m = merge_addresses("\"Pérez, Luis\" <luis@a.es>, ", "LUIS@a.es, Ana <ana@b.es>; x@c.es");
        assert_eq!(m, "\"Pérez, Luis\" <luis@a.es>, Ana <ana@b.es>, x@c.es, ");
        let chips = address_chips(&m);
        assert_eq!(chips.len(), 3);
        assert_eq!(chips[0].name, "Pérez, Luis");
        assert_eq!(chips[1].initial, "A");
        assert!(valid_address("x@c.es"));
        assert!(!valid_address("ana.mal@"));
        assert!(!valid_address("sin arroba"));
        assert_eq!(address_set("A <A@x.es>, b@y.es"), address_set("b@Y.es, a@x.es"));
    }
}
