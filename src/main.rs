//! ALarviMail: cliente de correo nativo para Linux, ligero y con estilo Gmail.

mod config;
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

/// Añade a una lista de direcciones las de `extra` que aún no estén.
fn merge_addresses(current: &str, extra: &str) -> String {
    let mut out: Vec<String> = current.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
    let have = |out: &Vec<String>, a: &str| out.iter().any(|o| o.to_lowercase().contains(&a.to_lowercase()));
    for (name, addr) in util::parse_addresses(extra) {
        if !have(&out, &addr) {
            out.push(if name.is_empty() { addr } else { format!("{name} <{addr}>") });
        }
    }
    if out.is_empty() { String::new() } else { format!("{}, ", out.join(", ")) }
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
}

struct State {
    ui: slint::Weak<AppWindow>,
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
        let text = format!(
            "Traduce al {} el correo que va al final. Si ya está en ese idioma, devuélvelo tal cual. Responde solo con la traducción, sin comentarios ni comillas, conservando párrafos, listas y enlaces.\n\nCorreo:\n{text}",
            self.cfg.translate_to
        );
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
                        Ok(_) => ui.set_error("La traducción ha llegado vacía".into()),
                        Err(e) => ui.set_error(format!("No se pudo traducir: {e}").into()),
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
        self.workers.insert(acc.id.clone(), tx);
        worker::spawn(acc, settings, rx, self.sink.clone());
    }

    fn is_dark(&self) -> bool {
        match self.cfg.theme.as_str() {
            "dark" => true,
            "light" => false,
            _ => system_prefers_dark(),
        }
    }

    fn apply_theme(&self) {
        let dark = match self.cfg.theme.as_str() {
            "dark" => true,
            "light" => false,
            _ => system_prefers_dark(),
        };
        let ui = self.ui();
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
    }

    fn refresh_nav(&self) {
        let ids = self.account_ids();
        let unread: HashMap<String, u32> = store::unread_by_role(&self.db, &ids).into_iter().collect();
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
                label: label.into(),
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
            return format!("Resultados de «{}»", self.search.trim());
        }
        let base = match &self.view {
            View::Role(r) => match r.as_str() {
                "inbox" => "Recibidos".to_string(),
                "flagged" => "Destacados".into(),
                "sent" => "Enviados".into(),
                "drafts" => "Borradores".into(),
                "all" => "Todos".into(),
                "junk" => "Spam".into(),
                "trash" => "Papelera".into(),
                other => other.to_string(),
            },
            View::Folder(_, name) => util::decode_mutf7(name),
        };
        if self.unread_only {
            format!("{base}, sin leer")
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
        };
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
        self.ui().set_status(text.into());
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
        match &full.body_text {
            Some(text) => {
                let translated = match &self.translation {
                    Some((tid, t)) if self.show_translation && *tid == id => Some(t.as_str()),
                    _ => None,
                };
                let md = match (translated, &full.body_html) {
                    (Some(t), _) => rich::from_plain(t, MAX_BODY_CHARS),
                    (None, Some(html)) => rich::from_html(html, MAX_BODY_CHARS),
                    (None, None) => rich::from_plain(text, MAX_BODY_CHARS),
                };
                ui.set_r_body(styled(&md, translated.unwrap_or(text)));
                ui.set_r_translated(translated.is_some());
                ui.set_r_loading(false);
                ui.set_r_has_html(full.body_html.is_some());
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
        if !full.row.seen {
            let _ = store::set_flag_by_msgid(&self.db, &full.row.account, &full.message_id, "seen", true);
            let _ = store::set_flags(&self.db, &full.row.account, &full.row.folder, full.row.uid, true, full.row.flagged);
            self.send_to(&full.row.account, Cmd::SetSeen { id, on: true });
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
        let Some(id) = self.selected else { return };
        let Some(full) = store::get_full(&self.db, id) else { return };
        // El hilo de la cuenta borra la fila de la caché cuando el servidor confirma.
        self.send_to(&full.row.account, Cmd::Move { id, to_role: to_role.to_string() });
        let pos = self.row_ids.iter().position(|x| *x == id);
        self.row_ids.retain(|x| *x != id);
        if let Some(p) = pos {
            if p < self.rows.row_count() {
                self.rows.remove(p);
            }
        }
        let next = pos.and_then(|p| self.row_ids.get(p).or_else(|| self.row_ids.last()).copied());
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

    fn mark_unread(&mut self) {
        let Some(id) = self.selected else { return };
        let Some(full) = store::get_full(&self.db, id) else { return };
        let _ = store::set_flag_by_msgid(&self.db, &full.row.account, &full.message_id, "seen", false);
        let _ = store::set_flags(&self.db, &full.row.account, &full.row.folder, full.row.uid, false, full.row.flagged);
        self.send_to(&full.row.account, Cmd::SetSeen { id, on: false });
        self.selected = None;
        let ui = self.ui();
        ui.set_reading(false);
        ui.set_selected_id(-1);
        self.refresh_all();
    }

    // Redactar

    fn compose_account_index(&self, account: &str) -> usize {
        self.cfg.accounts.iter().position(|a| a.id == account).unwrap_or(0)
    }

    fn update_signature_preview(&self) {
        let Some(ui) = self.cwh() else { return };
        let idx = ui.get_c_from().max(0) as usize;
        let preview = self
            .cfg
            .accounts
            .get(idx)
            .map(|a| if a.signature_html.trim().is_empty() { String::new() } else { util::html_to_text(&a.signature_html) })
            .unwrap_or_default();
        ui.set_c_signature_preview(preview.into());
    }

    fn open_compose(&mut self, account: &str, title: &str, to: &str, cc: &str, subject: &str, body: &str, ctx: ComposeCtx) {
        if self.cfg.accounts.is_empty() {
            self.ui().set_error("Añade una cuenta antes de escribir".into());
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
        let from: Vec<SharedString> = self.cfg.accounts.iter().map(|a| a.email.clone().into()).collect();
        cw.set_from_options(ModelRc::new(VecModel::from(from)));
        let groups: Vec<SharedString> = self.cfg.recipient_lists.iter().map(|l| l.name.clone().into()).collect();
        cw.set_groups(ModelRc::new(VecModel::from(groups)));
        cw.set_ai_available(self.cfg.ai_enabled());
        cw.on_send(|| {
            with(|s| s.send());
        });
        cw.on_discard(|| {
            with(|s| s.close_compose());
        });
        cw.window().on_close_requested(|| {
            with(|s| s.close_compose());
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
        cw.on_recipients_edited(|field, text| {
            with(|s| {
                let Some(cw) = s.cwh() else { return };
                let last = text.rsplit(',').next().unwrap_or("").trim().to_string();
                let sugg: Vec<SharedString> = if last.chars().count() >= 2 && !last.contains('>') {
                    let own: Vec<String> = s.cfg.accounts.iter().map(|a| a.email.clone()).collect();
                    store::contacts(&s.db, &last, &own, 6).into_iter().map(Into::into).collect()
                } else {
                    vec![]
                };
                cw.set_c_suggest_field(field);
                cw.set_c_suggestions(ModelRc::new(VecModel::from(sugg)));
            });
        });
        cw.on_pick_suggestion(|choice| {
            with(|s| {
                let Some(cw) = s.cwh() else { return };
                let field = cw.get_c_suggest_field().to_string();
                let current = match field.as_str() {
                    "cc" => cw.get_c_cc(),
                    "bcc" => cw.get_c_bcc(),
                    _ => cw.get_c_to(),
                }
                .to_string();
                let mut parts: Vec<String> = current.split(',').map(|p| p.trim().to_string()).collect();
                parts.pop();
                parts.retain(|p| !p.is_empty());
                parts.push(choice.to_string());
                let joined = format!("{}, ", parts.join(", "));
                match field.as_str() {
                    "cc" => cw.set_c_cc(joined.into()),
                    "bcc" => cw.set_c_bcc(joined.into()),
                    _ => cw.set_c_to(joined.into()),
                }
                cw.set_c_suggestions(ModelRc::default());
            });
        });
        cw.on_pick_group(|i| {
            with(|s| {
                let Some(cw) = s.cwh() else { return };
                let Some(list) = s.cfg.recipient_lists.get(i as usize).cloned() else { return };
                cw.set_c_to(merge_addresses(&cw.get_c_to(), &list.to).into());
                if !list.cc.trim().is_empty() {
                    cw.set_c_cc(merge_addresses(&cw.get_c_cc(), &list.cc).into());
                    cw.set_c_show_cc(true);
                }
            });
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
            let groups: Vec<SharedString> = self.cfg.recipient_lists.iter().map(|l| l.name.clone().into()).collect();
            cw.set_groups(ModelRc::new(VecModel::from(groups)));
        }
    }

    /// Cierra la ventana de redacción y libera su memoria.
    fn close_compose(&mut self) {
        self.compose = ComposeCtx::default();
        self.ai_undo = None;
        if let Some(cw) = self.cw.take() {
            let _ = cw.hide();
            // Se suelta fuera de su propio callback.
            slint::Timer::single_shot(Duration::from_millis(50), move || drop(cw));
        }
    }

    /// Pide a la IA que redacte (o revise) el cuerpo del mensaje.
    fn ai_run(&mut self, review: bool) {
        let Some(cw) = self.cwh() else { return };
        let Some(cmd) = self.cfg.ai_command.clone().filter(|c| !c.trim().is_empty()) else { return };
        let body = cw.get_c_body().to_string();
        let style = self.cfg.ai_style.trim().to_string();
        let style = if style.is_empty() { String::new() } else { format!("Indicaciones de estilo que debes respetar siempre:\n{style}\n\n") };
        let prompt = if review {
            if body.trim().is_empty() {
                return;
            }
            format!(
                "Revisa la ortografía, la gramática y la redacción del correo que va al final. Corrige los errores y mejora la claridad sin cambiar el sentido, el idioma ni el tono.\n{style}Responde solo con el texto corregido, sin comentarios, sin comillas y sin asunto ni firma.\n\nCorreo:\n{body}"
            )
        } else {
            let wish = cw.get_ai_prompt().to_string();
            if wish.trim().is_empty() {
                return;
            }
            let mut p = format!(
                "Redacta el cuerpo de un correo electrónico siguiendo estas instrucciones: {wish}\n\n{style}Responde solo con el cuerpo del correo, sin asunto, sin firma, sin comillas y sin comentarios.\n"
            );
            let subject = cw.get_c_subject().to_string();
            if !subject.trim().is_empty() {
                p.push_str(&format!("\nAsunto: {subject}\n"));
            }
            let to = cw.get_c_to().to_string();
            if !to.trim().is_empty() {
                p.push_str(&format!("Destinatarios: {to}\n"));
            }
            if !body.trim().is_empty() {
                p.push_str(&format!("\nBorrador actual, úsalo como base:\n{body}\n"));
            }
            if !self.compose.quoted_text.is_empty() {
                let q: String = self.compose.quoted_text.chars().take(20_000).collect();
                p.push_str(&format!("\nCorreo al que se responde:\n{q}\n"));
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
                        Ok(_) => cw.set_c_error("La IA no ha devuelto texto".into()),
                        Err(e) => cw.set_c_error(format!("La IA ha fallado: {e}").into()),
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
        let mine = |a: &str| a.to_lowercase().contains(&acc.email.to_lowercase());
        if mode == "forward" {
            let subj = if subject.to_lowercase().starts_with("fwd:") || subject.to_lowercase().starts_with("rv:") {
                subject.clone()
            } else {
                format!("Fwd: {subject}")
            };
            let header = format!(
                "---------- Mensaje reenviado ----------\nDe: {who}\nFecha: {when}\nAsunto: {subject}\nPara: {}\n",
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
            self.open_compose(&acc.id, &format!("Reenviar: {subject}"), "", "", &subj, "", ctx);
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
        let intro = format!("El {when}, {who} escribió:");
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
        };
        self.open_compose(&acc.id, &format!("Responder: {subject}"), &to, &cc, &subj, "", ctx);
    }

    fn send(&mut self) {
        let Some(ui) = self.cwh() else { return };
        let idx = ui.get_c_from().max(0) as usize;
        let Some(acc) = self.cfg.accounts.get(idx).cloned() else { return };
        let o = mail::Outgoing {
            from_name: acc.name.clone(),
            from_addr: acc.email.clone(),
            to: ui.get_c_to().to_string(),
            cc: ui.get_c_cc().to_string(),
            bcc: ui.get_c_bcc().to_string(),
            subject: ui.get_c_subject().to_string(),
            body: ui.get_c_body().to_string(),
            signature_html: if ui.get_c_signature() { acc.signature_html.clone() } else { String::new() },
            in_reply_to: self.compose.in_reply_to.clone(),
            references: self.compose.references.clone(),
            attachments: self.compose.attachments.clone(),
            quoted_html: self.compose.quoted_html.clone(),
            quoted_text: self.compose.quoted_text.clone(),
        };
        // Se valida aquí para avisar sin esperar al hilo.
        if let Err(e) = mail::build(&o) {
            ui.set_c_error(e.into());
            return;
        }
        ui.set_c_error("".into());
        ui.set_c_sending(true);
        self.send_to(&acc.id, Cmd::Send(Box::new(o)));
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
        ui.set_form_error("".into());
        ui.set_form_busy(false);
        ui.set_account_open(true);
    }

    fn form_to_account(&self, f: &AccountForm) -> Result<Account, String> {
        let email = f.email.trim().to_string();
        if !email.contains('@') {
            return Err("El correo no es válido".into());
        }
        if f.imap_host.trim().is_empty() || f.smtp_host.trim().is_empty() {
            return Err("Faltan los servidores IMAP y SMTP".into());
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
            imap_port: f.imap_port.trim().parse().map_err(|_| "Puerto IMAP no válido")?,
            smtp_host: f.smtp_host.trim().to_string(),
            smtp_port: f.smtp_port.trim().parse().map_err(|_| "Puerto SMTP no válido")?,
            smtp_security: if f.smtp_tls { SmtpSecurity::Tls } else { SmtpSecurity::Starttls },
            auth: if f.oauth { AuthKind::OauthGoogle } else { AuthKind::Password },
            username: if username.is_empty() { None } else { Some(username) },
            signature_html: f.signature.to_string(),
            color,
            save_sent_copy: f.save_sent,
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
                ui.set_form_error("Falta la contraseña".into());
                return None;
            }
        } else {
            if f.client_id.trim().is_empty() {
                ui.set_form_error("Falta el ID de cliente de Google".into());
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
            ui.set_form_error(format!("No se pudo guardar la configuración: {e}").into());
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
            Event::Error { account, text } => {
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
            Event::Sent { error, .. } => match error {
                None => self.close_compose(),
                Some(e) => {
                    if let Some(cw) = &self.cw {
                        cw.set_c_sending(false);
                        cw.set_c_error(e.into());
                    }
                }
            },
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
    // Solo el renderizador por software: sin contexto OpenGL ni GPU, menos memoria.
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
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
        cw: None,
        ai_undo: None,
        form_account: None,
    };
    STATE.with(|s| *s.borrow_mut() = Some(state));
    with(|s| {
        s.apply_theme();
        s.refresh_accounts();
        s.refresh_all();
        // --offline: solo la caché, sin conectar (útil para probar la interfaz).
        if !std::env::args().any(|a| a == "--offline") {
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
    ui.on_search_edited(|text| {
        with(|s| {
            s.search = text.to_string();
            s.search_seq += 1;
            s.server_ids.clear();
            s.ui().set_searching_server(false);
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
        with(|s| s.mark_unread());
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
        ui.on_win_resized(move || {
            if let Some(ui) = w.upgrade() {
                ui.set_is_maximized(ui.window().is_maximized());
            }
        });
        ui.on_win_close(|| {
            let _ = slint::quit_event_loop();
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
            s.open_compose(&acc, "Mensaje nuevo", "", "", "", "", ComposeCtx::default());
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
                ui.set_error(format!("No se pudo guardar la configuración: {e}").into());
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
    ui.on_save_ai_style(|text| {
        with(|s| {
            s.cfg.ai_style = text.trim().to_string();
            if let Err(e) = s.cfg.save() {
                s.ui().set_error(format!("No se pudo guardar la configuración: {e}").into());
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
                    ui.set_form_error("Autoriza la cuenta en el navegador que se acaba de abrir".into());
                    s.start_worker(acc);
                    s.send_to(&id, Cmd::Authorize);
                }
            }
        });
    });
    ui.on_account_remove(|| {
        with(|s| s.remove_account());
    });

    ui.show()?;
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
