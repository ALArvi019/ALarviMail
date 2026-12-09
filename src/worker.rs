//! Un hilo por cuenta con una única conexión IMAP. Recibe órdenes de la
//! interfaz, escribe en la caché SQLite y avisa con eventos. Sin runtime
//! asíncrono: un hilo dormido en un canal apenas ocupa memoria.

use crate::config::{Account, AuthKind, SmtpSecurity};
use crate::i18n::{f as tf, t};
use crate::store::{self, FolderState};
use imap::types::Flag;
use imap_proto::NameAttribute;
use native_tls::TlsStream;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

type Session = imap::Session<TlsStream<TcpStream>>;

pub enum Cmd {
    SyncAll,
    SyncFolder(String),
    LoadOlder(String),
    Open { id: i64 },
    SetSeen { id: i64, on: bool },
    SetFlagged { id: i64, on: bool },
    /// Mover a una carpeta especial: "archive", "trash", "junk" o "inbox".
    Move { id: i64, to_role: String },
    Send(Box<crate::mail::Outgoing>),
    /// Guarda un borrador en el servidor, sustituyendo al anterior si lo hay.
    SaveDraft { msg: Box<crate::mail::Outgoing>, replace: Option<i64> },
    /// Etiquetas de Gmail de un mensaje, y ponerlas o quitarlas.
    GetLabels { id: i64 },
    /// Imágenes incrustadas de un mensaje, por su Content-ID.
    InlineImages { id: i64, cids: Vec<String> },
    SetLabel { id: i64, label: String, on: bool },
    /// Envío de la bandeja de salida (programado o pendiente de conexión).
    SendQueued { outbox_id: i64, msg: Box<crate::mail::Outgoing> },
    Search { query: String, seq: u64 },
    /// Trae del servidor los mensajes de la conversación de `id` que no están
    /// en la caché: los anteriores a los que responde y las respuestas.
    FetchThread { id: i64 },
    SaveAttachment { id: i64, index: usize, path: String },
    Authorize,
    Shutdown,
}

#[derive(Debug)]
pub enum Event {
    Status { account: String, text: String },
    Error { account: String, text: String },
    /// Una carpeta ha terminado de sincronizar sin errores.
    Synced { account: String },
    /// Botón pulsado en un aviso de correo nuevo (`id` -1: varios correos).
    NotificationAction { id: i64, action: String },
    ListChanged,
    FoldersChanged,
    BodyReady { id: i64 },
    Sent { error: Option<String> },
    DraftSaved { error: Option<String> },
    Labels { id: i64, labels: Vec<String> },
    InlineImages { id: i64, parts: Vec<(String, Vec<u8>)> },
    QueuedSent { outbox_id: i64, error: Option<String> },
    SearchResults { seq: u64, ids: Vec<i64> },
    /// Han llegado mensajes de la conversación de `id`.
    ThreadFetched { id: i64 },
    Authorized { error: Option<String> },
}

pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

pub struct Settings {
    pub initial_messages: u32,
    pub poll: Duration,
    pub notifications: bool,
    pub google_client_id: String,
}

pub fn spawn(acc: Account, settings: Settings, rx: Receiver<Cmd>, tx: Sender<Cmd>, sink: EventSink) {
    let stop = Arc::new(AtomicBool::new(false));
    spawn_idle(acc.clone(), settings.google_client_id.clone(), tx, stop.clone());
    let name = format!("cuenta-{}", acc.id);
    let _ = std::thread::Builder::new()
        .name(name)
        .stack_size(512 * 1024)
        .spawn(move || {
            let db = match store::open() {
                Ok(db) => db,
                Err(e) => {
                    sink(Event::Error { account: acc.id.clone(), text: format!("Caché: {e}") });
                    return;
                }
            };
            let mut w = Worker {
                acc,
                settings,
                db,
                session: None,
                selected: None,
                token: Default::default(),
                sink,
                background: VecDeque::new(),
                first_sync_done: false,
            };
            w.run(rx);
            stop.store(true, Ordering::Relaxed);
        });
}

/// Segunda conexión, solo para escuchar la bandeja de entrada con IDLE. Cuando
/// llega algo pide al hilo de la cuenta que sincronice, así el correo nuevo
/// aparece al momento y las órdenes del usuario nunca esperan a la escucha.
/// Si el servidor no sabe IDLE se queda la comprobación periódica.
fn spawn_idle(acc: Account, client_id: String, tx: Sender<Cmd>, stop: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new()
        .name(format!("idle-{}", acc.id))
        .stack_size(256 * 1024)
        .spawn(move || {
            // Espera al primer inicio de sesión del hilo principal.
            std::thread::sleep(Duration::from_secs(5));
            let mut backoff = 30;
            while !stop.load(Ordering::Relaxed) {
                match idle_loop(&acc, &client_id, &tx, &stop) {
                    Ok(()) => break,
                    Err(_) => {
                        for _ in 0..backoff {
                            if stop.load(Ordering::Relaxed) {
                                return;
                            }
                            std::thread::sleep(Duration::from_secs(1));
                        }
                        backoff = (backoff * 2).min(600);
                    }
                }
            }
        });
}

/// Devuelve Ok cuando hay que dejar de escuchar (sin IDLE o hilo cerrado).
fn idle_loop(acc: &Account, client_id: &str, tx: &Sender<Cmd>, stop: &AtomicBool) -> Result<(), String> {
    let mut token = crate::oauth::AccessToken::default();
    let mut s = open_session(acc, client_id, &mut token)?;
    let caps = s.capabilities().map_err(imap_err)?;
    if !caps.has_str("IDLE") {
        let _ = s.logout();
        return Ok(());
    }
    s.select("INBOX").map_err(imap_err)?;
    loop {
        if stop.load(Ordering::Relaxed) {
            let _ = s.logout();
            return Ok(());
        }
        // Se renueva cada 20 minutos, por debajo de los 29 que pide el RFC.
        let outcome = s.idle().timeout(Duration::from_secs(20 * 60)).keepalive(false).wait_while(|_| false).map_err(imap_err)?;
        if let imap::extensions::idle::WaitOutcome::MailboxChanged = outcome {
            if tx.send(Cmd::SyncFolder("INBOX".into())).is_err() {
                let _ = s.logout();
                return Ok(());
            }
        }
    }
}

/// Solo en los tests de integración: el servidor de prueba usa un
/// certificado propio.
fn test_insecure() -> bool {
    cfg!(test) && std::env::var_os("ALARVIMAIL_TEST_IMAP").is_some()
}

fn account_secret(acc: &Account) -> Result<String, String> {
    #[cfg(test)]
    if let Ok(p) = std::env::var("ALARVIMAIL_TEST_PASSWORD") {
        return Ok(p);
    }
    match acc.auth {
        AuthKind::Password => crate::secrets::get(&crate::secrets::password_key(&acc.id))
            .ok_or_else(|| t("Falta la contraseña de la cuenta").to_string()),
        AuthKind::OauthGoogle => crate::secrets::get(&crate::secrets::refresh_key(&acc.id))
            .ok_or_else(|| t("La cuenta no está autorizada con Google").to_string()),
    }
}

fn access_token(acc: &Account, client_id: &str, token: &mut crate::oauth::AccessToken) -> Result<String, String> {
    let refresh = account_secret(acc)?;
    let secret = crate::secrets::get(crate::secrets::GOOGLE_SECRET_KEY).unwrap_or_default();
    if client_id.is_empty() {
        return Err("Falta el ID de cliente OAuth de Google".into());
    }
    token.get(client_id, &secret, &refresh)
}

/// Abre e inicia sesión en una conexión IMAP nueva.
fn open_session(acc: &Account, client_id: &str, token: &mut crate::oauth::AccessToken) -> Result<Session, String> {
    let addr = (acc.imap_host.as_str(), acc.imap_port)
        .to_socket_addrs()
        .map_err(|e| format!("No se encuentra {}: {e}", acc.imap_host))?
        .next()
        .ok_or("Servidor IMAP sin dirección")?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(20))
        .map_err(|e| tf("Sin conexión con {}: {}", &[&acc.imap_host, &e.to_string()]))?;
    tcp.set_read_timeout(Some(Duration::from_secs(90))).ok();
    tcp.set_write_timeout(Some(Duration::from_secs(60))).ok();
    let mut tls_builder = native_tls::TlsConnector::builder();
    if test_insecure() {
        tls_builder.danger_accept_invalid_certs(true).danger_accept_invalid_hostnames(true);
    }
    let tls = tls_builder
        .build()
        .map_err(|e| e.to_string())?
        .connect(&acc.imap_host, tcp)
        .map_err(|e| format!("TLS: {e}"))?;
    let mut client = imap::Client::new(tls);
    client.debug = test_insecure() && std::env::var_os("ALARVIMAIL_TEST_DEBUG").is_some();
    client.read_greeting().map_err(imap_err)?;
    let user = acc.login().to_string();
    match acc.auth {
        AuthKind::Password => {
            let pass = account_secret(acc)?;
            client.login(&user, &pass).map_err(|(e, _)| tf("Acceso rechazado: {}", &[&imap_err(e)]))
        }
        AuthKind::OauthGoogle => {
            let t = access_token(acc, client_id, token)?;
            let auth = XOAuth2 { user, token: t };
            client.authenticate("XOAUTH2", &auth).map_err(|(e, _)| {
                token.invalidate();
                format!("Google rechazó el acceso: {}", imap_err(e))
            })
        }
    }
}

struct Worker {
    acc: Account,
    settings: Settings,
    db: rusqlite::Connection,
    session: Option<Session>,
    selected: Option<String>,
    token: crate::oauth::AccessToken,
    sink: EventSink,
    background: VecDeque<Cmd>,
    first_sync_done: bool,
}

struct XOAuth2 {
    user: String,
    token: String,
}

impl imap::Authenticator for XOAuth2 {
    type Response = String;
    fn process(&self, challenge: &[u8]) -> String {
        if challenge.is_empty() {
            format!("user={}\x01auth=Bearer {}\x01\x01", self.user, self.token)
        } else {
            // Google manda el error en el reto: respuesta vacía para terminar.
            String::new()
        }
    }
}

const HEADER_QUERY: &str = "(UID FLAGS INTERNALDATE BODY.PEEK[HEADER.FIELDS (FROM TO CC REPLY-TO SUBJECT DATE MESSAGE-ID IN-REPLY-TO REFERENCES CONTENT-TYPE CONTENT-TRANSFER-ENCODING MIME-VERSION)] BODY.PEEK[TEXT]<0.2048>)";
const CHUNK: u32 = 100;

fn role_of(name: &str, attrs: &[NameAttribute]) -> &'static str {
    if name.eq_ignore_ascii_case("INBOX") {
        return "inbox";
    }
    for a in attrs {
        match a {
            NameAttribute::All => return "all",
            NameAttribute::Archive => return "archive",
            NameAttribute::Drafts => return "drafts",
            NameAttribute::Flagged => return "flagged",
            NameAttribute::Junk => return "junk",
            NameAttribute::Sent => return "sent",
            NameAttribute::Trash => return "trash",
            _ => {}
        }
    }
    // Servidores sin SPECIAL-USE: se adivina por el nombre.
    let last = name.rsplit(['/', '.']).next().unwrap_or(name).to_lowercase();
    match last.as_str() {
        "sent" | "sent items" | "sent messages" | "enviados" | "elementos enviados" => "sent",
        "drafts" | "borradores" => "drafts",
        "trash" | "deleted items" | "deleted messages" | "papelera" | "elementos eliminados" => "trash",
        "junk" | "spam" | "junk e-mail" | "correo no deseado" => "junk",
        "archive" | "archivo" | "archivados" => "archive",
        _ => "",
    }
}

/// Conjunto de UID para IMAP, con los seguidos en rangos: «3:5,9,12:13».
fn uid_set(uids: impl IntoIterator<Item = u32>) -> String {
    let mut v: Vec<u32> = uids.into_iter().collect();
    v.sort_unstable();
    v.dedup();
    let mut out = String::new();
    let mut i = 0;
    while i < v.len() {
        let mut j = i;
        while j + 1 < v.len() && v[j + 1] == v[j] + 1 {
            j += 1;
        }
        if !out.is_empty() {
            out.push(',');
        }
        if j > i {
            out.push_str(&format!("{}:{}", v[i], v[j]));
        } else {
            out.push_str(&v[i].to_string());
        }
        i = j + 1;
    }
    out
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn imap_err(e: imap::Error) -> String {
    match e {
        imap::Error::No(r) => r.information,
        imap::Error::Bad(r) => r.information,
        other => other.to_string(),
    }
}

impl Worker {
    fn emit(&self, ev: Event) {
        (self.sink)(ev)
    }

    fn status(&self, text: impl Into<String>) {
        self.emit(Event::Status { account: self.acc.id.clone(), text: text.into() });
    }

    fn run(&mut self, rx: Receiver<Cmd>) {
        loop {
            // Las órdenes del usuario van antes que la sincronización de fondo.
            let cmd = match rx.try_recv() {
                Ok(c) => c,
                Err(_) => match self.background.pop_front() {
                    Some(c) => c,
                    None => match rx.recv_timeout(self.settings.poll) {
                        Ok(c) => c,
                        Err(RecvTimeoutError::Timeout) => {
                            // En Gmail, «Todos» también, detrás de la bandeja de entrada.
                            if let Some(all) = store::folder_by_role(&self.db, &self.acc.id, "all") {
                                self.background.push_back(Cmd::SyncFolder(all));
                            }
                            Cmd::SyncFolder("INBOX".into())
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    },
                },
            };
            if let Cmd::Shutdown = cmd {
                break;
            }
            let result = self.handle(cmd);
            if let Err(e) = result {
                // Conexión rota o error de servidor: se cierra y se reabre en la siguiente orden.
                self.session = None;
                self.selected = None;
                self.emit(Event::Error { account: self.acc.id.clone(), text: e });
            }
        }
        if let Some(mut s) = self.session.take() {
            let _ = s.logout();
        }
    }

    fn connect(&mut self) -> Result<&mut Session, String> {
        if self.session.is_none() {
            self.status(t("Conectando…"));
            let id = self.settings.google_client_id.clone();
            let session = open_session(&self.acc, &id, &mut self.token)?;
            self.session = Some(session);
            self.selected = None;
        }
        Ok(self.session.as_mut().unwrap())
    }

    fn select(&mut self, folder: &str) -> Result<imap::types::Mailbox, String> {
        let s = self.connect()?;
        let mb = s.select(folder).map_err(imap_err)?;
        self.selected = Some(folder.to_string());
        Ok(mb)
    }

    /// Selecciona la carpeta solo si no lo estaba ya.
    fn ensure_selected(&mut self, folder: &str) -> Result<(), String> {
        if self.selected.as_deref() != Some(folder) || self.session.is_none() {
            self.select(folder)?;
        }
        Ok(())
    }

    fn handle(&mut self, cmd: Cmd) -> Result<(), String> {
        let acc = self.acc.id.clone();
        match cmd {
            Cmd::SyncAll => {
                self.sync_folder_list()?;
                self.sync_folder("INBOX", true)?;
                for role in ["all", "sent", "drafts", "flagged"] {
                    if let Some(name) = store::folder_by_role(&self.db, &acc, role) {
                        self.background.push_back(Cmd::SyncFolder(name));
                    }
                }
            }
            Cmd::SyncFolder(name) => {
                let first = !self.first_sync_done;
                if first && name == "INBOX" {
                    // Primera vez: lista de carpetas también.
                    self.sync_folder_list()?;
                }
                self.sync_folder(&name, false)?;
            }
            Cmd::LoadOlder(name) => self.load_older(&name)?,
            Cmd::Open { id } => self.open(id)?,
            Cmd::SetSeen { id, on } => self.set_flag(id, Flag::Seen, on)?,
            Cmd::SetFlagged { id, on } => self.set_flag(id, Flag::Flagged, on)?,
            Cmd::Move { id, to_role } => self.move_to(id, &to_role)?,
            Cmd::Send(o) => {
                let r = self.send(&o);
                let ok = r.is_ok();
                self.emit(Event::Sent { error: r.err() });
                if ok {
                    if let Some(sent) = store::folder_by_role(&self.db, &acc, "sent") {
                        self.background.push_back(Cmd::SyncFolder(sent));
                    }
                }
            }
            Cmd::SendQueued { outbox_id, msg } => {
                let r = self.send(&msg);
                let ok = r.is_ok();
                self.status("");
                self.emit(Event::QueuedSent { outbox_id, error: r.err() });
                if ok {
                    if let Some(sent) = store::folder_by_role(&self.db, &acc, "sent") {
                        self.background.push_back(Cmd::SyncFolder(sent));
                    }
                }
            }
            Cmd::InlineImages { id, cids } => {
                let parts = match store::get_full(&self.db, id) {
                    Some(full) => {
                        let raw = self.fetch_raw(&full.row.folder, full.row.uid)?;
                        crate::mail::inline_parts(&raw, &cids)
                    }
                    None => vec![],
                };
                self.emit(Event::InlineImages { id, parts });
            }
            Cmd::GetLabels { id } => {
                let labels = self.labels(id)?;
                self.emit(Event::Labels { id, labels });
            }
            Cmd::SetLabel { id, label, on } => self.set_label(id, &label, on)?,
            Cmd::SaveDraft { msg, replace } => {
                let r = self.save_draft(&msg, replace);
                self.emit(Event::DraftSaved { error: r.as_ref().err().cloned() });
                r?;
            }
            Cmd::Search { query, seq } => self.search(&query, seq)?,
            Cmd::FetchThread { id } => self.fetch_thread(id)?,
            Cmd::SaveAttachment { id, index, path } => self.save_attachment(id, index, &path)?,
            Cmd::Authorize => {
                let r = self.authorize();
                let ok = r.is_ok();
                self.emit(Event::Authorized { error: r.err() });
                if ok {
                    self.background.push_back(Cmd::SyncAll);
                }
            }
            Cmd::Shutdown => {}
        }
        Ok(())
    }

    fn authorize(&mut self) -> Result<(), String> {
        let id = self.settings.google_client_id.clone();
        let secret = crate::secrets::get(crate::secrets::GOOGLE_SECRET_KEY).unwrap_or_default();
        if id.is_empty() || secret.is_empty() {
            return Err("Faltan el ID y el secreto del cliente OAuth de Google".into());
        }
        self.status(t("Esperando la autorización en el navegador…"));
        let refresh = crate::oauth::authorize(&id, &secret, &self.acc.email)?;
        crate::secrets::set(&crate::secrets::refresh_key(&self.acc.id), &refresh);
        self.token.invalidate();
        self.session = None;
        Ok(())
    }

    fn sync_folder_list(&mut self) -> Result<(), String> {
        let acc = self.acc.id.clone();
        let s = self.connect()?;
        let names = s.list(Some(""), Some("*")).map_err(imap_err)?;
        let mut keep = Vec::new();
        for n in names.iter() {
            let attrs = n.attributes();
            if attrs.iter().any(|a| matches!(a, NameAttribute::NoSelect)) {
                continue;
            }
            let name = n.name().to_string();
            let role = role_of(&name, attrs);
            store::upsert_folder(&self.db, &acc, &name, role).map_err(|e| e.to_string())?;
            keep.push(name);
        }
        store::remove_missing_folders(&self.db, &acc, &keep).map_err(|e| e.to_string())?;
        self.first_sync_done = true;
        self.emit(Event::FoldersChanged);
        Ok(())
    }

    /// Trae cabeceras y las guarda. Devuelve los UID nuevos no leídos.
    fn fetch_headers(&mut self, folder: &str, set: &str, by_uid: bool) -> Result<Vec<(String, String, u32)>, String> {
        let acc = self.acc.id.clone();
        let s = self.connect()?;
        let fetches = if by_uid {
            s.uid_fetch(set, HEADER_QUERY)
        } else {
            s.fetch(set, HEADER_QUERY)
        }
        .map_err(imap_err)?;
        let mut fresh = Vec::new();
        let tx = self.db.unchecked_transaction().map_err(|e| e.to_string())?;
        for f in fetches.iter() {
            let Some(uid) = f.uid else { continue };
            let mut raw = f.header().map(|h| h.to_vec()).unwrap_or_default();
            if let Some(t) = f.text() {
                raw.extend_from_slice(t);
            }
            let seen = f.flags().iter().any(|x| matches!(x, Flag::Seen));
            let flagged = f.flags().iter().any(|x| matches!(x, Flag::Flagged));
            let idate = f.internal_date().map(|d| d.timestamp()).unwrap_or(0);
            let h = crate::mail::parse_header(uid, &raw, seen, flagged, idate);
            let existed = store::has_uid(&tx, &acc, folder, uid);
            store::insert_header(&tx, &acc, folder, &h).map_err(|e| e.to_string())?;
            if !existed && !seen {
                let from = if h.from_name.is_empty() { h.from_addr.clone() } else { h.from_name.clone() };
                fresh.push((from, h.subject.clone(), uid));
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(fresh)
    }

    fn sync_folder(&mut self, folder: &str, initial: bool) -> Result<(), String> {
        let acc = self.acc.id.clone();
        let display = crate::util::decode_mutf7(folder);
        self.status(tf("Sincronizando {}…", &[&display]));
        let mb = self.select(folder)?;
        let uv = mb.uid_validity.unwrap_or(0);
        let mut st = store::folder_state(&self.db, &acc, folder);
        if st.uidvalidity != uv {
            store::clear_folder(&self.db, &acc, folder).map_err(|e| e.to_string())?;
            st = FolderState { uidvalidity: uv, last_uid: 0 };
        }
        let exists = mb.exists;
        let mut fresh = Vec::new();
        if exists == 0 {
            store::clear_folder(&self.db, &acc, folder).map_err(|e| e.to_string())?;
        } else if st.last_uid == 0 {
            // Primera vez: los N más recientes, en tandas, los nuevos primero.
            let want = self.settings.initial_messages.max(50);
            let from = exists.saturating_sub(want - 1).max(1);
            let mut hi = exists;
            while hi >= from {
                let lo = hi.saturating_sub(CHUNK - 1).max(from);
                self.fetch_headers(folder, &format!("{lo}:{hi}"), false)?;
                self.emit(Event::ListChanged);
                if lo == from {
                    break;
                }
                hi = lo - 1;
            }
        } else {
            fresh = self.fetch_headers(folder, &format!("{}:*", st.last_uid + 1), true)?;
            self.refresh_flags(folder)?;
        }
        // Todos los no leídos, aunque sean antiguos, para que el filtro sea completo.
        if exists > 0 {
            let s = self.connect()?;
            let unseen = s.uid_search("UNSEEN").map_err(imap_err)?;
            let mut missing: Vec<u32> = unseen
                .into_iter()
                .filter(|u| !store::has_uid(&self.db, &acc, folder, *u))
                .collect();
            missing.sort_unstable_by(|a, b| b.cmp(a));
            missing.truncate(500);
            for chunk in missing.chunks(CHUNK as usize) {
                let set = chunk.iter().map(|u| u.to_string()).collect::<Vec<_>>().join(",");
                self.fetch_headers(folder, &set, true)?;
            }
        }
        let max_uid = store::cached_uids(&self.db, &acc, folder)
            .map_err(|e| e.to_string())?
            .last()
            .map(|x| x.0)
            .unwrap_or(0)
            .max(st.last_uid);
        store::set_folder_state(&self.db, &acc, folder, FolderState { uidvalidity: uv, last_uid: max_uid }, exists)
            .map_err(|e| e.to_string())?;
        self.emit(Event::ListChanged);
        self.status("");
        self.emit(Event::Synced { account: acc.clone() });
        if !initial && !fresh.is_empty() && folder == "INBOX" && self.settings.notifications {
            // El aviso espera en su propio hilo a que se pulse uno de sus botones.
            let sink = self.sink.clone();
            if fresh.len() == 1 {
                let id = store::find_id(&self.db, &acc, folder, fresh[0].2);
                let actions: &[(&str, &str)] = &[("abrir", t("Abrir")), ("leido", t("Marcar como leído")), ("archivar", t("Archivar"))];
                crate::util::notify_actions(&fresh[0].0, &fresh[0].1, actions, move |action| {
                    if let Some(id) = id {
                        sink(Event::NotificationAction { id, action });
                    }
                });
            } else {
                let body = fresh.iter().take(4).map(|(f, s, _)| format!("{f}: {s}")).collect::<Vec<_>>().join("\n");
                crate::util::notify_actions(
                    &tf("{} correos nuevos en {}", &[&fresh.len().to_string(), &self.acc.email]),
                    &body,
                    &[("abrir", t("Abrir ALarviMail"))],
                    move |action| sink(Event::NotificationAction { id: -1, action }),
                );
            }
        }
        Ok(())
    }

    /// Banderas al día y borrados detectados, solo en el rango que hay en caché.
    fn refresh_flags(&mut self, folder: &str) -> Result<(), String> {
        let acc = self.acc.id.clone();
        let cached = store::cached_uids(&self.db, &acc, folder).map_err(|e| e.to_string())?;
        if cached.is_empty() {
            return Ok(());
        }
        // Solo los que hay en caché: en «Todos» de Gmail, un no leído antiguo
        // haría pedir las banderas de cientos de miles de mensajes.
        let set = uid_set(cached.iter().map(|x| x.0));
        let s = self.connect()?;
        let fetches = s.uid_fetch(set, "(UID FLAGS)").map_err(imap_err)?;
        let mut server: HashMap<u32, (bool, bool)> = HashMap::with_capacity(fetches.len());
        for f in fetches.iter() {
            if let Some(uid) = f.uid {
                let seen = f.flags().iter().any(|x| matches!(x, Flag::Seen));
                let flagged = f.flags().iter().any(|x| matches!(x, Flag::Flagged));
                server.insert(uid, (seen, flagged));
            }
        }
        drop(fetches);
        let tx = self.db.unchecked_transaction().map_err(|e| e.to_string())?;
        for (uid, seen, flagged) in cached {
            match server.get(&uid) {
                None => store::delete_uid(&tx, &acc, folder, uid).map_err(|e| e.to_string())?,
                Some(&(s2, f2)) if s2 != seen || f2 != flagged => {
                    store::set_flags(&tx, &acc, folder, uid, s2, f2).map_err(|e| e.to_string())?
                }
                _ => {}
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }

    fn load_older(&mut self, folder: &str) -> Result<(), String> {
        let acc = self.acc.id.clone();
        let mb = self.select(folder)?;
        let cached = store::count_cached(&self.db, &acc, folder);
        let exists = mb.exists;
        if cached >= exists {
            self.status(t("No hay mensajes más antiguos"));
            return Ok(());
        }
        let hi = exists - cached;
        let lo = hi.saturating_sub(self.settings.initial_messages.max(50) - 1).max(1);
        self.status(t("Cargando mensajes antiguos…"));
        let mut top = hi;
        while top >= lo {
            let bottom = top.saturating_sub(CHUNK - 1).max(lo);
            self.fetch_headers(folder, &format!("{bottom}:{top}"), false)?;
            if bottom == lo {
                break;
            }
            top = bottom - 1;
        }
        self.emit(Event::ListChanged);
        self.status("");
        Ok(())
    }

    fn fetch_raw(&mut self, folder: &str, uid: u32) -> Result<Vec<u8>, String> {
        self.ensure_selected(folder)?;
        let s = self.session.as_mut().unwrap();
        let fetches = s.uid_fetch(uid.to_string(), "(UID BODY.PEEK[])").map_err(imap_err)?;
        let raw = fetches
            .iter()
            .find(|f| f.uid == Some(uid))
            .and_then(|f| f.body())
            .map(|b| b.to_vec())
            .ok_or_else(|| "El mensaje ya no está en el servidor".to_string())?;
        Ok(raw)
    }

    fn open(&mut self, id: i64) -> Result<(), String> {
        let Some(full) = store::get_full(&self.db, id) else { return Ok(()) };
        if full.body_text.is_none() {
            let raw = self.fetch_raw(&full.row.folder, full.row.uid)?;
            let body = crate::mail::parse_body(&raw);
            drop(raw);
            let meta = body
                .attachments
                .iter()
                .map(|a| format!("{}\t{}\t{}", a.name.replace(['\t', '\n'], " "), a.size, a.index))
                .collect::<Vec<_>>()
                .join("\n");
            store::set_body(&self.db, id, &body.text, body.html.as_deref(), &meta, body.calendar.as_deref()).map_err(|e| e.to_string())?;
        }
        self.emit(Event::BodyReady { id });
        Ok(())
    }

    fn labels(&mut self, id: i64) -> Result<Vec<String>, String> {
        let Some(full) = store::get_full(&self.db, id) else { return Ok(vec![]) };
        self.ensure_selected(&full.row.folder)?;
        let s = self.session.as_mut().unwrap();
        let fetches = s.uid_fetch(full.row.uid.to_string(), "X-GM-LABELS").map_err(imap_err)?;
        Ok(fetches
            .iter()
            .flat_map(|f| f.gmail_labels().map(|l| l.map(String::from).collect::<Vec<_>>()).unwrap_or_default())
            .collect())
    }

    fn set_label(&mut self, id: i64, label: &str, on: bool) -> Result<(), String> {
        let Some(full) = store::get_full(&self.db, id) else { return Ok(()) };
        self.ensure_selected(&full.row.folder)?;
        let op = if on { "+X-GM-LABELS" } else { "-X-GM-LABELS" };
        let s = self.session.as_mut().unwrap();
        s.uid_store(full.row.uid.to_string(), format!("{op} ({})", quote(label))).map_err(imap_err)?;
        if !on && full.row.folder == label {
            // Quitada la etiqueta de la carpeta que se está viendo: deja de estar en ella.
            store::delete_id(&self.db, id).map_err(|e| e.to_string())?;
            self.emit(Event::ListChanged);
        } else if on {
            self.background.push_back(Cmd::SyncFolder(label.to_string()));
        }
        Ok(())
    }

    fn set_flag(&mut self, id: i64, flag: Flag<'static>, on: bool) -> Result<(), String> {
        let Some(full) = store::get_full(&self.db, id) else { return Ok(()) };
        self.ensure_selected(&full.row.folder)?;
        let name = match flag {
            Flag::Seen => "\\Seen",
            _ => "\\Flagged",
        };
        let op = if on { "+FLAGS.SILENT" } else { "-FLAGS.SILENT" };
        let s = self.session.as_mut().unwrap();
        s.uid_store(full.row.uid.to_string(), format!("{op} ({name})")).map_err(imap_err)?;
        let col = if matches!(flag, Flag::Seen) { "seen" } else { "flagged" };
        store::set_flag_by_msgid(&self.db, &self.acc.id, &full.message_id, col, on).map_err(|e| e.to_string())?;
        if self.acc.is_gmail() && matches!(flag, Flag::Flagged) {
            if let Some(starred) = store::folder_by_role(&self.db, &self.acc.id, "flagged") {
                self.background.push_back(Cmd::SyncFolder(starred));
            }
        }
        Ok(())
    }

    fn move_to(&mut self, id: i64, to_role: &str) -> Result<(), String> {
        let acc = self.acc.id.clone();
        let Some(full) = store::get_full(&self.db, id) else { return Ok(()) };
        let from = full.row.folder.clone();
        let uid = full.row.uid.to_string();
        let target = if to_role == "inbox" {
            Some("INBOX".to_string())
        } else if to_role == "archive" {
            store::folder_by_role(&self.db, &acc, "archive").or_else(|| store::folder_by_role(&self.db, &acc, "all"))
        } else {
            store::folder_by_role(&self.db, &acc, to_role)
        };
        self.ensure_selected(&from)?;
        let from_role = store::list_folders(&self.db, &acc)
            .ok()
            .and_then(|l| l.into_iter().find(|(n, _)| *n == from).map(|x| x.1))
            .unwrap_or_default();
        let s = self.session.as_mut().unwrap();
        match target {
            // Borrar desde la papelera o el spam, o un borrador ya enviado: definitivo.
            _ if to_role == "delete" || (to_role == "trash" && (from_role == "trash" || from_role == "junk")) => {
                s.uid_store(&uid, "+FLAGS.SILENT (\\Deleted)").map_err(imap_err)?;
                s.uid_expunge(&uid).map_err(imap_err)?;
            }
            Some(t) if t == from => {}
            Some(t) => {
                if s.uid_mv(&uid, &t).is_err() {
                    s.uid_copy(&uid, &t).map_err(imap_err)?;
                    s.uid_store(&uid, "+FLAGS.SILENT (\\Deleted)").map_err(imap_err)?;
                    s.uid_expunge(&uid).map_err(imap_err)?;
                }
                self.background.push_back(Cmd::SyncFolder(t));
            }
            None => return Err(t("Esta cuenta no tiene esa carpeta").into()),
        }
        store::delete_id(&self.db, id).map_err(|e| e.to_string())?;
        self.emit(Event::ListChanged);
        Ok(())
    }

    fn save_draft(&mut self, o: &crate::mail::Outgoing, replace: Option<i64>) -> Result<(), String> {
        let acc = self.acc.id.clone();
        let drafts = store::folder_by_role(&self.db, &acc, "drafts").ok_or(t("Esta cuenta no tiene carpeta de borradores"))?;
        let bytes = crate::mail::build_draft(o)?;
        self.status(t("Guardando borrador…"));
        let s = self.connect()?;
        s.append(&drafts, &bytes).flag(Flag::Draft).flag(Flag::Seen).finish().map_err(imap_err)?;
        if let Some(old) = replace {
            self.move_to(old, "delete")?;
        }
        self.status("");
        self.background.push_back(Cmd::SyncFolder(drafts));
        Ok(())
    }

    fn send(&mut self, o: &crate::mail::Outgoing) -> Result<(), String> {
        use lettre::transport::smtp::authentication::{Credentials, Mechanism};
        use lettre::{SmtpTransport, Transport};
        self.status(t("Enviando…"));
        let msg = crate::mail::build(o)?;
        let (secret, mechs) = match self.acc.auth {
            AuthKind::Password => (account_secret(&self.acc)?, vec![Mechanism::Plain, Mechanism::Login]),
            AuthKind::OauthGoogle => {
                let id = self.settings.google_client_id.clone();
                (access_token(&self.acc, &id, &mut self.token)?, vec![Mechanism::Xoauth2])
            }
        };
        let builder = if test_insecure() {
            use lettre::transport::smtp::client::{Tls, TlsParameters};
            let params = TlsParameters::builder(self.acc.smtp_host.clone())
                .dangerous_accept_invalid_certs(true)
                .dangerous_accept_invalid_hostnames(true)
                .build()
                .map_err(|e| e.to_string())?;
            SmtpTransport::builder_dangerous(&self.acc.smtp_host).tls(Tls::Wrapper(params))
        } else {
            match self.acc.smtp_security {
                SmtpSecurity::Starttls => SmtpTransport::starttls_relay(&self.acc.smtp_host),
                SmtpSecurity::Tls => SmtpTransport::relay(&self.acc.smtp_host),
            }
            .map_err(|e| e.to_string())?
        };
        let mailer = builder
            .port(self.acc.smtp_port)
            .credentials(Credentials::new(self.acc.login().to_string(), secret))
            .authentication(mechs)
            .timeout(Some(Duration::from_secs(60)))
            .build();
        mailer.send(&msg).map_err(|e| tf("No se pudo enviar: {}", &[&e.to_string()]))?;
        if self.acc.save_sent_copy {
            if let Some(sent) = store::folder_by_role(&self.db, &self.acc.id, "sent") {
                let bytes = msg.formatted();
                let s = self.connect()?;
                s.append(&sent, &bytes).flag(Flag::Seen).finish().map_err(imap_err)?;
            }
        }
        self.status(t("Mensaje enviado"));
        Ok(())
    }

    fn search(&mut self, query: &str, seq: u64) -> Result<(), String> {
        let acc = self.acc.id.clone();
        let (folder, criteria) = if self.acc.is_gmail() {
            let all = store::folder_by_role(&self.db, &acc, "all").unwrap_or_else(|| "INBOX".into());
            (all, format!("X-GM-RAW {}", quote(query)))
        } else {
            ("INBOX".to_string(), format!("TEXT {}", quote(query)))
        };
        let criteria = if query.is_ascii() { criteria } else { format!("CHARSET UTF-8 {criteria}") };
        self.status(t("Buscando en el servidor…"));
        self.select(&folder)?;
        let s = self.session.as_mut().unwrap();
        let found: HashSet<u32> = s.uid_search(&criteria).map_err(imap_err)?;
        let mut uids: Vec<u32> = found.into_iter().collect();
        uids.sort_unstable_by(|a, b| b.cmp(a));
        uids.truncate(150);
        let missing: Vec<u32> = uids.iter().copied().filter(|u| !store::has_uid(&self.db, &acc, &folder, *u)).collect();
        for chunk in missing.chunks(CHUNK as usize) {
            let set = chunk.iter().map(|u| u.to_string()).collect::<Vec<_>>().join(",");
            self.fetch_headers(&folder, &set, true)?;
        }
        let ids = uids.iter().filter_map(|u| store::find_id(&self.db, &acc, &folder, *u)).collect();
        self.emit(Event::SearchResults { seq, ids });
        self.status("");
        Ok(())
    }

    fn fetch_thread(&mut self, id: i64) -> Result<(), String> {
        let Some(full) = store::get_full(&self.db, id) else { return Ok(()) };
        let acc = self.acc.id.clone();
        // Identificadores de la cadena: a los que responde y el propio.
        let mut ids: Vec<String> = Vec::new();
        for raw in full.refs.split_whitespace().chain(full.in_reply_to.split_whitespace()).chain([full.message_id.as_str()]) {
            let mid = raw.trim().trim_start_matches('<').trim_end_matches('>').to_string();
            if !mid.is_empty() && !mid.contains('"') && !ids.contains(&mid) {
                ids.push(mid);
            }
        }
        if ids.is_empty() {
            return Ok(());
        }
        // La raíz de la conversación: sus respuestas la llevan en References.
        let root = ids[0].clone();
        ids.truncate(12);
        let mut terms: Vec<String> = ids.iter().map(|m| format!("HEADER Message-ID {}", quote(m))).collect();
        terms.push(format!("HEADER References {}", quote(&root)));
        let criteria = terms.iter().skip(1).fold(terms[0].clone(), |acc, t| format!("OR {acc} {t}"));
        // En Gmail, «Todos» tiene los recibidos y los enviados. En otros
        // servidores se mira en la bandeja de entrada y en enviados.
        let folders: Vec<String> = if self.acc.is_gmail() {
            store::folder_by_role(&self.db, &acc, "all").into_iter().collect()
        } else {
            ["inbox", "sent"].iter().filter_map(|r| store::folder_by_role(&self.db, &acc, r)).collect()
        };
        let mut added = false;
        for folder in folders {
            self.select(&folder)?;
            let s = self.session.as_mut().unwrap();
            let found: HashSet<u32> = s.uid_search(&criteria).map_err(imap_err)?;
            let mut missing: Vec<u32> = found.into_iter().filter(|u| !store::has_uid(&self.db, &acc, &folder, *u)).collect();
            missing.sort_unstable_by(|a, b| b.cmp(a));
            missing.truncate(60);
            for chunk in missing.chunks(CHUNK as usize) {
                let set = chunk.iter().map(|u| u.to_string()).collect::<Vec<_>>().join(",");
                self.fetch_headers(&folder, &set, true)?;
                added = true;
            }
        }
        if added {
            self.emit(Event::ThreadFetched { id });
        }
        Ok(())
    }

    fn save_attachment(&mut self, id: i64, index: usize, path: &str) -> Result<(), String> {
        let Some(full) = store::get_full(&self.db, id) else { return Ok(()) };
        self.status(t("Descargando adjunto…"));
        let raw = self.fetch_raw(&full.row.folder, full.row.uid)?;
        let bytes = crate::mail::attachment_bytes(&raw, index).ok_or("Adjunto no encontrado")?;
        drop(raw);
        std::fs::write(path, bytes).map_err(|e| format!("No se pudo guardar: {e}"))?;
        self.status(tf("Guardado en {}", &[path]));
        Ok(())
    }
}

/// Tests contra servidores de correo de prueba: Dovecot para IMAP y GreenMail
/// para SMTP. Se ejecutan con
/// `ALARVIMAIL_TEST_IMAP=127.0.0.1:31993 ALARVIMAIL_TEST_SMTP=127.0.0.1:3465 ALARVIMAIL_TEST_PASSWORD=clave cargo test -- --ignored`.
/// En `scripts/servidores-prueba.sh` están los contenedores.
#[cfg(test)]
mod integracion {
    use super::*;
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::Mutex;
    use std::time::Instant;

    fn wait<T>(rx: &Receiver<Event>, secs: u64, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if let Ok(ev) = rx.recv_timeout(Duration::from_millis(200)) {
                if let Event::Error { text, .. } = &ev {
                    panic!("error del hilo de la cuenta: {text}");
                }
                if let Some(v) = pick(&ev) {
                    return v;
                }
            }
        }
        panic!("tiempo agotado esperando un evento");
    }

    fn split(hostport: &str) -> (String, u16) {
        let (h, p) = hostport.rsplit_once(':').expect("host:puerto");
        (h.to_string(), p.parse().unwrap())
    }

    fn synced(tx: &Sender<Cmd>, rx: &Receiver<Event>, folder: &str) {
        tx.send(Cmd::SyncFolder(folder.into())).unwrap();
        wait(rx, 30, |e| matches!(e, Event::Synced { .. }).then_some(()));
    }

    fn find(db: &rusqlite::Connection, role: &str, subject: &str) -> Option<store::Row> {
        let accounts = vec!["it".to_string()];
        let view = store::View::Role(role.into());
        let q = store::Query { accounts: &accounts, view: &view, unread_only: false, search: "", limit: 200, threads: false, keep: None };
        store::list(db, &q, &[]).unwrap().into_iter().find(|r| r.subject == subject)
    }

    #[test]
    #[ignore]
    fn ciclo_completo() {
        let (imap_host, imap_port) = split(&std::env::var("ALARVIMAIL_TEST_IMAP").expect("falta ALARVIMAIL_TEST_IMAP"));
        let smtp = std::env::var("ALARVIMAIL_TEST_SMTP").ok().map(|s| split(&s));
        let tmp = std::env::temp_dir().join(format!("alarvimail-it-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::env::set_var("XDG_DATA_HOME", tmp.join("data"));
        std::env::set_var("XDG_CONFIG_HOME", tmp.join("cfg"));
        let (smtp_host, smtp_port) = smtp.clone().unwrap_or((imap_host.clone(), 465));
        let acc: Account = toml::from_str(&format!(
            r#"id = "it"
            name = "Prueba"
            email = "prueba@localhost"
            username = "prueba"
            imap_host = "{imap_host}"
            imap_port = {imap_port}
            smtp_host = "{smtp_host}"
            smtp_port = {smtp_port}
            smtp_security = "tls"
            auth = "password""#
        ))
        .unwrap();
        let run = std::process::id();
        let subject = format!("Prueba de integración {run}");

        // Mensaje de entrada, dejado en INBOX con APPEND.
        let mut token = crate::oauth::AccessToken::default();
        let mut s = open_session(&acc, "", &mut token).expect("no se puede entrar en el servidor IMAP");
        let raw = format!(
            "From: Ana <ana@example.com>\r\nTo: prueba@localhost\r\nSubject: =?utf-8?q?{}?=\r\nMessage-ID: <it-{run}@example.com>\r\nDate: Mon, 07 Dec 2026 10:00:00 +0000\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\nCuerpo con tildes: canción, año.\r\n",
            subject.replace(' ', "_").replace("ó", "=C3=B3")
        );
        s.append("INBOX", raw.as_bytes()).finish().unwrap();
        let _ = s.logout();

        let (ev_tx, ev_rx) = channel::<Event>();
        let ev_tx = Mutex::new(ev_tx);
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.lock().unwrap().send(ev);
        });
        // La caché se crea antes de arrancar el hilo, como hace la app.
        let db = store::open().unwrap();
        let (tx, rx) = channel();
        let settings = Settings { initial_messages: 50, poll: Duration::from_secs(3600), notifications: false, google_client_id: String::new() };
        spawn(acc, settings, rx, tx.clone(), sink);

        // Carpetas con su papel (SPECIAL-USE) y el mensaje en la caché.
        tx.send(Cmd::SyncAll).unwrap();
        wait(&ev_rx, 30, |e| matches!(e, Event::Synced { .. }).then_some(()));
        for role in ["inbox", "sent", "drafts", "trash", "junk"] {
            assert!(store::folder_by_role(&db, "it", role).is_some(), "falta la carpeta {role}");
        }
        let row = find(&db, "inbox", &subject).expect("el mensaje no ha llegado a la caché");
        assert!(!row.seen);
        assert_eq!(row.from_name, "Ana");

        // Abrir: baja el cuerpo.
        tx.send(Cmd::Open { id: row.id }).unwrap();
        wait(&ev_rx, 30, |e| matches!(e, Event::BodyReady { id } if *id == row.id).then_some(()));
        assert!(store::get_full(&db, row.id).unwrap().body_text.unwrap_or_default().contains("canción, año"));

        // Banderas en el servidor: se borran en local y vuelven al sincronizar.
        tx.send(Cmd::SetSeen { id: row.id, on: true }).unwrap();
        tx.send(Cmd::SetFlagged { id: row.id, on: true }).unwrap();
        synced(&tx, &ev_rx, "INBOX");
        store::set_flags(&db, "it", "INBOX", row.uid, false, false).unwrap();
        synced(&tx, &ev_rx, "INBOX");
        let full = store::get_full(&db, row.id).unwrap();
        assert!(full.row.seen && full.row.flagged, "las banderas no vienen del servidor");

        // Búsqueda en el servidor.
        tx.send(Cmd::Search { query: "canción".into(), seq: 7 }).unwrap();
        let ids = wait(&ev_rx, 30, |e| if let Event::SearchResults { seq: 7, ids } = e { Some(ids.clone()) } else { None });
        assert!(ids.contains(&row.id), "la búsqueda en el servidor no lo encuentra");

        // Borrador sin destinatarios, guardado en la carpeta de borradores.
        let draft_subject = format!("Borrador {run}");
        let draft = crate::mail::Outgoing {
            from_name: "Prueba".into(),
            from_addr: "prueba@localhost".into(),
            subject: draft_subject.clone(),
            body: "Pendiente".into(),
            ..Default::default()
        };
        tx.send(Cmd::SaveDraft { msg: Box::new(draft), replace: None }).unwrap();
        let err = wait(&ev_rx, 30, |e| if let Event::DraftSaved { error } = e { Some(error.clone()) } else { None });
        assert!(err.is_none(), "no se pudo guardar el borrador: {err:?}");
        let drafts = store::folder_by_role(&db, "it", "drafts").unwrap();
        synced(&tx, &ev_rx, &drafts);
        assert!(find(&db, "drafts", &draft_subject).is_some(), "el borrador no está en el servidor");

        // A la papelera: sale de INBOX y aparece en la papelera.
        // Se vacía lo pendiente para no confundir avisos anteriores con los del movimiento.
        while ev_rx.try_recv().is_ok() {}
        tx.send(Cmd::Move { id: row.id, to_role: "trash".into() }).unwrap();
        let mut gone = false;
        for _ in 0..20 {
            synced(&tx, &ev_rx, "INBOX");
            if find(&db, "inbox", &subject).is_none() {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(gone, "sigue en INBOX");
        let trash = store::folder_by_role(&db, "it", "trash").unwrap();
        synced(&tx, &ev_rx, &trash);
        assert!(find(&db, "trash", &subject).is_some(), "no está en la papelera");

        // Envío por SMTP, si hay servidor de prueba para ello.
        if smtp.is_some() {
            let o = crate::mail::Outgoing {
                from_name: "Prueba".into(),
                from_addr: "prueba@localhost".into(),
                to: "prueba@localhost".into(),
                subject: format!("Envío {run}"),
                body: "Hola".into(),
                ..Default::default()
            };
            tx.send(Cmd::Send(Box::new(o))).unwrap();
            let sent = wait(&ev_rx, 30, |e| if let Event::Sent { error } = e { Some(error.clone()) } else { None });
            assert!(sent.is_none(), "no se pudo enviar: {sent:?}");
        }

        tx.send(Cmd::Shutdown).unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agrupa_los_uid_en_rangos() {
        assert_eq!(uid_set([9, 3, 4, 5, 12, 13, 4]), "3:5,9,12:13");
        assert_eq!(uid_set([7]), "7");
        assert_eq!(uid_set([]), "");
    }
}
