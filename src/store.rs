//! Caché local en SQLite: cabeceras, banderas y cuerpos ya abiertos, con un
//! índice FTS5 para buscar al instante. La memoria de SQLite se limita a ~2 MB
//! por conexión.

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};

/// Clave de conversación: el primer Message-ID de References (la raíz del
/// hilo), si no In-Reply-To, y si no el propio mensaje.
pub fn thread_key(message_id: &str, in_reply_to: &str, refs: &str) -> String {
    let first = |s: &str| s.split_whitespace().find(|t| t.contains('@')).map(|t| t.trim_matches(['<', '>', ',']).to_string());
    first(refs).or_else(|| first(in_reply_to)).or_else(|| first(message_id)).unwrap_or_default()
}

/// Otra conexión puede haber añadido la columna a la vez: eso no es un error.
fn add_column(c: &Connection, sql: &str) -> rusqlite::Result<()> {
    match c.execute_batch(sql) {
        Err(e) if e.to_string().contains("duplicate column") => Ok(()),
        r => r,
    }
}

/// Añade la columna de conversación a cachés antiguas y la rellena.
fn migrate_threads(c: &Connection) -> rusqlite::Result<()> {
    let has: bool = c
        .prepare("SELECT 1 FROM pragma_table_info('messages') WHERE name='thread'")?
        .exists([])?;
    if !has {
        add_column(c, "ALTER TABLE messages ADD COLUMN thread TEXT NOT NULL DEFAULT ''")?;
    }
    c.execute_batch("CREATE INDEX IF NOT EXISTS msg_thread ON messages(account, thread)")?;
    let has_cal: bool = c.prepare("SELECT 1 FROM pragma_table_info('messages') WHERE name='calendar'")?.exists([])?;
    if !has_cal {
        add_column(c, "ALTER TABLE messages ADD COLUMN calendar TEXT")?;
    }
    let pending: Vec<(i64, String, String, String)> = c
        .prepare("SELECT id, message_id, in_reply_to, refs FROM messages WHERE thread=''")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .filter_map(|x| x.ok())
        .collect();
    if pending.is_empty() {
        return Ok(());
    }
    let tx = c.unchecked_transaction()?;
    {
        let mut up = tx.prepare("UPDATE messages SET thread=?2 WHERE id=?1")?;
        for (id, mid, irt, refs) in pending {
            let key = thread_key(&mid, &irt, &refs);
            if !key.is_empty() {
                up.execute(params![id, key])?;
            }
        }
    }
    tx.commit()
}

pub fn db_path() -> std::path::PathBuf {
    crate::config::data_dir().join("cache.sqlite3")
}

pub fn open() -> rusqlite::Result<Connection> {
    let p = db_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let c = Connection::open(&p)?;
    crate::config::set_private(&p);
    init(c)
}

/// Ajustes de memoria y esquema de la caché.
fn init(c: Connection) -> rusqlite::Result<Connection> {
    c.busy_timeout(std::time::Duration::from_secs(10))?;
    c.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA cache_size=-2000;
         PRAGMA temp_store=FILE;
         PRAGMA mmap_size=0;
         PRAGMA foreign_keys=OFF;
         CREATE TABLE IF NOT EXISTS outbox(
            id INTEGER PRIMARY KEY,
            account TEXT NOT NULL,
            due INTEGER NOT NULL,
            payload TEXT NOT NULL,
            error TEXT NOT NULL DEFAULT '',
            tries INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE IF NOT EXISTS folders(
            account TEXT NOT NULL,
            name TEXT NOT NULL,
            role TEXT NOT NULL DEFAULT '',
            uidvalidity INTEGER NOT NULL DEFAULT 0,
            last_uid INTEGER NOT NULL DEFAULT 0,
            total INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(account, name));
         CREATE TABLE IF NOT EXISTS messages(
            id INTEGER PRIMARY KEY,
            account TEXT NOT NULL,
            folder TEXT NOT NULL,
            uid INTEGER NOT NULL,
            message_id TEXT NOT NULL DEFAULT '',
            in_reply_to TEXT NOT NULL DEFAULT '',
            refs TEXT NOT NULL DEFAULT '',
            from_name TEXT NOT NULL DEFAULT '',
            from_addr TEXT NOT NULL DEFAULT '',
            reply_to TEXT NOT NULL DEFAULT '',
            to_addrs TEXT NOT NULL DEFAULT '',
            cc_addrs TEXT NOT NULL DEFAULT '',
            subject TEXT NOT NULL DEFAULT '',
            snippet TEXT NOT NULL DEFAULT '',
            date INTEGER NOT NULL DEFAULT 0,
            seen INTEGER NOT NULL DEFAULT 0,
            flagged INTEGER NOT NULL DEFAULT 0,
            has_attach INTEGER NOT NULL DEFAULT 0,
            body_text TEXT,
            body_html TEXT,
            attach_meta TEXT,
            UNIQUE(account, folder, uid));
         CREATE INDEX IF NOT EXISTS msg_list ON messages(account, folder, date DESC);
         CREATE INDEX IF NOT EXISTS msg_unseen ON messages(seen, date DESC);
         CREATE INDEX IF NOT EXISTS msg_date ON messages(account, date DESC);
         CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
            subject, from_name, from_addr, to_addrs, snippet, body_text,
            content='messages', content_rowid='id', tokenize='unicode61 remove_diacritics 2');
         CREATE TRIGGER IF NOT EXISTS msg_ai AFTER INSERT ON messages BEGIN
            INSERT INTO messages_fts(rowid, subject, from_name, from_addr, to_addrs, snippet, body_text)
            VALUES (new.id, new.subject, new.from_name, new.from_addr, new.to_addrs, new.snippet, new.body_text);
         END;
         CREATE TRIGGER IF NOT EXISTS msg_ad AFTER DELETE ON messages BEGIN
            INSERT INTO messages_fts(messages_fts, rowid, subject, from_name, from_addr, to_addrs, snippet, body_text)
            VALUES ('delete', old.id, old.subject, old.from_name, old.from_addr, old.to_addrs, old.snippet, old.body_text);
         END;
         CREATE TRIGGER IF NOT EXISTS msg_au AFTER UPDATE OF subject, snippet, body_text ON messages BEGIN
            INSERT INTO messages_fts(messages_fts, rowid, subject, from_name, from_addr, to_addrs, snippet, body_text)
            VALUES ('delete', old.id, old.subject, old.from_name, old.from_addr, old.to_addrs, old.snippet, old.body_text);
            INSERT INTO messages_fts(rowid, subject, from_name, from_addr, to_addrs, snippet, body_text)
            VALUES (new.id, new.subject, new.from_name, new.from_addr, new.to_addrs, new.snippet, new.body_text);
         END;",
    )?;
    migrate_threads(&c)?;
    Ok(c)
}

#[derive(Debug, Clone, Default)]
pub struct Header {
    pub uid: u32,
    pub message_id: String,
    pub in_reply_to: String,
    pub refs: String,
    pub from_name: String,
    pub from_addr: String,
    pub reply_to: String,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub subject: String,
    pub snippet: String,
    pub date: i64,
    pub seen: bool,
    pub flagged: bool,
    pub has_attach: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Row {
    pub id: i64,
    pub account: String,
    pub folder: String,
    pub uid: u32,
    pub from_name: String,
    pub from_addr: String,
    pub subject: String,
    pub snippet: String,
    pub date: i64,
    pub seen: bool,
    pub flagged: bool,
    pub has_attach: bool,
    /// Mensajes de la conversación en esta vista (1 si no se agrupa).
    pub count: u32,
}

#[derive(Debug, Clone, Default)]
pub struct Full {
    pub row: Row,
    pub message_id: String,
    pub in_reply_to: String,
    pub refs: String,
    pub reply_to: String,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub body_text: Option<String>,
    pub body_html: Option<String>,
    pub attach_meta: Option<String>,
    pub calendar: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FolderState {
    pub uidvalidity: u32,
    pub last_uid: u32,
}

pub fn upsert_folder(c: &Connection, account: &str, name: &str, role: &str) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO folders(account, name, role) VALUES (?1, ?2, ?3)
         ON CONFLICT(account, name) DO UPDATE SET role=excluded.role",
        params![account, name, role],
    )?;
    Ok(())
}

pub fn remove_missing_folders(c: &Connection, account: &str, keep: &[String]) -> rusqlite::Result<()> {
    let existing = list_folders(c, account)?;
    for (name, _) in existing {
        if !keep.contains(&name) {
            c.execute("DELETE FROM messages WHERE account=?1 AND folder=?2", params![account, name])?;
            c.execute("DELETE FROM folders WHERE account=?1 AND name=?2", params![account, name])?;
        }
    }
    Ok(())
}

pub fn list_folders(c: &Connection, account: &str) -> rusqlite::Result<Vec<(String, String)>> {
    let mut st = c.prepare_cached("SELECT name, role FROM folders WHERE account=?1 ORDER BY name")?;
    let rows = st.query_map(params![account], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect()
}

pub fn folder_by_role(c: &Connection, account: &str, role: &str) -> Option<String> {
    c.query_row(
        "SELECT name FROM folders WHERE account=?1 AND role=?2 LIMIT 1",
        params![account, role],
        |r| r.get(0),
    )
    .optional()
    .ok()
    .flatten()
}

pub fn folder_state(c: &Connection, account: &str, folder: &str) -> FolderState {
    c.query_row(
        "SELECT uidvalidity, last_uid FROM folders WHERE account=?1 AND name=?2",
        params![account, folder],
        |r| Ok(FolderState { uidvalidity: r.get(0)?, last_uid: r.get(1)? }),
    )
    .unwrap_or(FolderState { uidvalidity: 0, last_uid: 0 })
}

pub fn set_folder_state(
    c: &Connection,
    account: &str,
    folder: &str,
    st: FolderState,
    total: u32,
) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE folders SET uidvalidity=?3, last_uid=?4, total=?5 WHERE account=?1 AND name=?2",
        params![account, folder, st.uidvalidity, st.last_uid, total],
    )?;
    Ok(())
}

pub fn clear_folder(c: &Connection, account: &str, folder: &str) -> rusqlite::Result<()> {
    c.execute("DELETE FROM messages WHERE account=?1 AND folder=?2", params![account, folder])?;
    Ok(())
}

pub fn insert_header(c: &Connection, account: &str, folder: &str, h: &Header) -> rusqlite::Result<bool> {
    let n = c.execute(
        "INSERT INTO messages(account, folder, uid, message_id, in_reply_to, refs, from_name, from_addr,
            reply_to, to_addrs, cc_addrs, subject, snippet, date, seen, flagged, has_attach, thread)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)
         ON CONFLICT(account, folder, uid) DO UPDATE SET seen=excluded.seen, flagged=excluded.flagged",
        params![
            account, folder, h.uid, h.message_id, h.in_reply_to, h.refs, h.from_name, h.from_addr,
            h.reply_to, h.to_addrs, h.cc_addrs, h.subject, h.snippet, h.date, h.seen, h.flagged,
            h.has_attach, thread_key(&h.message_id, &h.in_reply_to, &h.refs)
        ],
    )?;
    Ok(n > 0)
}

pub fn has_uid(c: &Connection, account: &str, folder: &str, uid: u32) -> bool {
    c.query_row(
        "SELECT 1 FROM messages WHERE account=?1 AND folder=?2 AND uid=?3",
        params![account, folder, uid],
        |_| Ok(()),
    )
    .is_ok()
}

pub fn cached_uids(c: &Connection, account: &str, folder: &str) -> rusqlite::Result<Vec<(u32, bool, bool)>> {
    let mut st = c.prepare_cached(
        "SELECT uid, seen, flagged FROM messages WHERE account=?1 AND folder=?2 ORDER BY uid",
    )?;
    let rows = st.query_map(params![account, folder], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    rows.collect()
}

pub fn count_cached(c: &Connection, account: &str, folder: &str) -> u32 {
    c.query_row(
        "SELECT COUNT(*) FROM messages WHERE account=?1 AND folder=?2",
        params![account, folder],
        |r| r.get(0),
    )
    .unwrap_or(0)
}

pub fn set_flags(c: &Connection, account: &str, folder: &str, uid: u32, seen: bool, flagged: bool) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE messages SET seen=?4, flagged=?5 WHERE account=?1 AND folder=?2 AND uid=?3",
        params![account, folder, uid, seen, flagged],
    )?;
    Ok(())
}

/// Aplica la misma bandera a las copias del mensaje en otras carpetas (Gmail).
pub fn set_flag_by_msgid(c: &Connection, account: &str, message_id: &str, col: &str, on: bool) -> rusqlite::Result<()> {
    if message_id.is_empty() {
        return Ok(());
    }
    let col = if col == "seen" { "seen" } else { "flagged" };
    c.execute(
        &format!("UPDATE messages SET {col}=?3 WHERE account=?1 AND message_id=?2"),
        params![account, message_id, on],
    )?;
    Ok(())
}

pub fn delete_uid(c: &Connection, account: &str, folder: &str, uid: u32) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM messages WHERE account=?1 AND folder=?2 AND uid=?3",
        params![account, folder, uid],
    )?;
    Ok(())
}

pub fn delete_id(c: &Connection, id: i64) -> rusqlite::Result<()> {
    c.execute("DELETE FROM messages WHERE id=?1", params![id])?;
    Ok(())
}

/// Guarda el cuerpo ya legible. `attach_meta` lleva una línea por adjunto: nombre, tabulador, tamaño.
pub fn set_body(c: &Connection, id: i64, text: &str, html: Option<&str>, attach_meta: &str, calendar: Option<&str>) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE messages SET body_text=?2, body_html=?3, has_attach=?4, attach_meta=?5, calendar=?6 WHERE id=?1",
        params![id, text, html, !attach_meta.is_empty(), attach_meta, calendar],
    )?;
    Ok(())
}

pub fn find_id(c: &Connection, account: &str, folder: &str, uid: u32) -> Option<i64> {
    c.query_row(
        "SELECT id FROM messages WHERE account=?1 AND folder=?2 AND uid=?3",
        params![account, folder, uid],
        |r| r.get(0),
    )
    .optional()
    .ok()
    .flatten()
}

const ROW_COLS: &str =
    "m.id, m.account, m.folder, m.uid, m.from_name, m.from_addr, m.subject, m.snippet, m.date, m.seen, m.flagged, m.has_attach";

fn map_row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        account: r.get(1)?,
        folder: r.get(2)?,
        uid: r.get(3)?,
        from_name: r.get(4)?,
        from_addr: r.get(5)?,
        subject: r.get(6)?,
        snippet: r.get(7)?,
        date: r.get(8)?,
        seen: r.get(9)?,
        flagged: r.get(10)?,
        has_attach: r.get(11)?,
        count: 1,
    })
}

/// Expresión SQL de la clave de conversación: sin clave, cada mensaje va solo.
const THREAD_EXPR: &str = "CASE WHEN m.thread='' THEN 'm' || m.id ELSE m.thread END";

/// Mensajes de la conversación de `id`, en cualquier carpeta salvo papelera y
/// spam, uno por Message-ID y del más antiguo al más nuevo.
pub fn thread_of(c: &Connection, id: i64) -> Vec<(Row, String)> {
    let sql = format!(
        "SELECT {ROW_COLS}, m.message_id FROM messages m
         WHERE m.account = (SELECT account FROM messages WHERE id=?1)
           AND m.thread != '' AND m.thread = (SELECT thread FROM messages WHERE id=?1)
           AND m.folder NOT IN (SELECT name FROM folders f WHERE f.account=m.account AND f.role IN ('trash','junk'))
         ORDER BY m.date"
    );
    let Ok(mut st) = c.prepare_cached(&sql) else { return vec![] };
    let mut seen = std::collections::HashSet::new();
    st.query_map(params![id], |r| Ok((map_row(r)?, r.get::<_, String>(12)?)))
        .map(|it| {
            it.filter_map(|x| x.ok())
                .filter(|(_, mid)| mid.is_empty() || seen.insert(mid.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// Mensajes de la misma conversación en la misma carpeta (para archivar o
/// borrar la conversación entera desde la lista).
pub fn thread_in_folder(c: &Connection, id: i64) -> Vec<i64> {
    let sql = format!(
        "SELECT m.id FROM messages m, messages o WHERE o.id=?1 AND m.account=o.account AND m.folder=o.folder
           AND ({THREAD_EXPR}) = (CASE WHEN o.thread='' THEN 'm' || o.id ELSE o.thread END)"
    );
    let Ok(mut st) = c.prepare_cached(&sql) else { return vec![id] };
    let ids: Vec<i64> = st.query_map(params![id], |r| r.get(0)).map(|it| it.filter_map(|x| x.ok()).collect()).unwrap_or_default();
    if ids.is_empty() { vec![id] } else { ids }
}

/// Qué carpeta se está mirando.
#[derive(Debug, Clone, PartialEq)]
pub enum View {
    /// Una carpeta especial (inbox, sent...) en todas las cuentas elegidas.
    Role(String),
    /// Una carpeta concreta de una cuenta.
    Folder(String, String),
}

pub struct Query<'a> {
    pub accounts: &'a [String],
    pub view: &'a View,
    pub unread_only: bool,
    pub search: &'a str,
    pub limit: u32,
    /// Una fila por conversación (no se aplica al buscar).
    pub threads: bool,
    /// Mensaje que sigue en la lista de no leídos aunque ya se haya leído:
    /// el abierto, hasta que se elija otro.
    pub keep: Option<i64>,
}

/// Convierte lo escrito en el buscador en una consulta FTS5 por prefijos.
#[cfg(test)]
fn fts_query(input: &str) -> String {
    terms_query(&input.split_whitespace().map(String::from).collect::<Vec<_>>())
}

fn terms_query(terms: &[String]) -> String {
    terms
        .iter()
        .map(|t| t.replace('"', ""))
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{t}\"*"))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Búsqueda con operadores al estilo de Gmail, traducida a SQL sobre la caché.
/// Lo que no es operador va al índice de texto completo.
#[derive(Debug, Default)]
pub struct Search {
    words: Vec<String>,
    negated: Vec<String>,
    conds: Vec<String>,
    args: Vec<rusqlite::types::Value>,
    /// `in:` explícito: no se excluyen papelera ni spam por defecto.
    any_folder: bool,
}

/// Separa la búsqueda en palabras respetando las comillas: `from:"Ana Gómez"`.
fn tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for ch in input.chars() {
        match ch {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn day_start(s: &str) -> Option<i64> {
    let d = chrono::NaiveDate::parse_from_str(s, "%Y/%m/%d")
        .or_else(|_| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d"))
        .ok()?;
    d.and_hms_opt(0, 0, 0)?.and_local_timezone(chrono::Local).earliest().map(|t| t.timestamp())
}

/// `7d`, `2m`, `1y` en segundos.
fn span(s: &str) -> Option<i64> {
    let (n, unit) = s.split_at(s.len().checked_sub(1)?);
    let n: i64 = n.parse().ok()?;
    let day = 86_400;
    Some(n * match unit {
        "d" => day,
        "w" => 7 * day,
        "m" => 30 * day,
        "y" => 365 * day,
        _ => return None,
    })
}

pub fn parse_search(input: &str) -> Search {
    let mut q = Search::default();
    let now = chrono::Utc::now().timestamp();
    for tok in tokens(input) {
        let like = |v: &str| rusqlite::types::Value::from(format!("%{}%", v.replace('%', "")));
        let Some((op, val)) = tok.split_once(':').filter(|(o, v)| !v.is_empty() && o.chars().all(|c| c.is_ascii_alphabetic() || c == '_')) else {
            match tok.strip_prefix('-') {
                Some(n) if !n.is_empty() => q.negated.push(n.to_string()),
                _ => q.words.push(tok),
            }
            continue;
        };
        let val_l = val.to_lowercase();
        match op.to_lowercase().as_str() {
            "from" => {
                q.conds.push("(m.from_addr LIKE ? OR m.from_name LIKE ?)".into());
                q.args.extend([like(val), like(val)]);
            }
            "to" => {
                q.conds.push("(m.to_addrs LIKE ? OR m.cc_addrs LIKE ?)".into());
                q.args.extend([like(val), like(val)]);
            }
            "cc" => {
                q.conds.push("m.cc_addrs LIKE ?".into());
                q.args.push(like(val));
            }
            "subject" => {
                q.conds.push("m.subject LIKE ?".into());
                q.args.push(like(val));
            }
            "filename" => {
                q.conds.push("(m.attach_meta LIKE ? OR (m.attach_meta IS NULL AND m.has_attach=1))".into());
                q.args.push(like(val));
            }
            "label" => {
                q.conds.push("m.folder LIKE ?".into());
                q.args.push(like(val));
                q.any_folder = true;
            }
            "has" if val_l == "attachment" || val_l == "adjunto" => q.conds.push("m.has_attach=1".into()),
            "is" => match val_l.as_str() {
                "unread" | "noleido" => q.conds.push("m.seen=0".into()),
                "read" | "leido" => q.conds.push("m.seen=1".into()),
                "starred" | "destacado" => q.conds.push("m.flagged=1".into()),
                _ => q.words.push(tok.clone()),
            },
            "in" => {
                let role = match val_l.as_str() {
                    "inbox" => "inbox",
                    "sent" => "sent",
                    "drafts" => "drafts",
                    "trash" => "trash",
                    "spam" => "junk",
                    "starred" => "flagged",
                    "anywhere" => {
                        q.any_folder = true;
                        continue;
                    }
                    _ => {
                        q.words.push(tok.clone());
                        continue;
                    }
                };
                q.conds.push("m.folder IN (SELECT name FROM folders f WHERE f.account=m.account AND f.role=?)".into());
                q.args.push(role.to_string().into());
                q.any_folder = true;
            }
            "after" | "newer" => match day_start(val) {
                Some(t) => {
                    q.conds.push("m.date >= ?".into());
                    q.args.push(t.into());
                }
                None => q.words.push(tok.clone()),
            },
            "before" | "older" => match day_start(val) {
                Some(t) => {
                    q.conds.push("m.date < ?".into());
                    q.args.push(t.into());
                }
                None => q.words.push(tok.clone()),
            },
            "newer_than" => match span(&val_l) {
                Some(d) => {
                    q.conds.push("m.date >= ?".into());
                    q.args.push((now - d).into());
                }
                None => q.words.push(tok.clone()),
            },
            "older_than" => match span(&val_l) {
                Some(d) => {
                    q.conds.push("m.date < ?".into());
                    q.args.push((now - d).into());
                }
                None => q.words.push(tok.clone()),
            },
            // Cualquier otra cosa con dos puntos (una URL, una hora) es texto.
            _ => q.words.push(tok.clone()),
        }
    }
    q
}

/// Condiciones SQL de una vista o búsqueda, compartidas por la lista y el contador.
fn where_clause(q: &Query, extra_ids: &[i64]) -> (Vec<String>, Vec<rusqlite::types::Value>) {
    let searching = !q.search.trim().is_empty();
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    let mut conds: Vec<String> = Vec::new();

    let acc_marks = vec!["?"; q.accounts.len()].join(",");
    conds.push(format!("m.account IN ({acc_marks})"));
    for a in q.accounts {
        args.push(a.clone().into());
    }

    if searching {
        let sq = parse_search(q.search);
        if !sq.any_folder {
            // Búsqueda: en todas las carpetas salvo papelera y spam.
            conds.push("m.folder NOT IN (SELECT name FROM folders f WHERE f.account=m.account AND f.role IN ('trash','junk'))".into());
        }
        // Lo encontrado en el servidor entra aunque la caché no lo sepa todo.
        let mut local: Vec<String> = Vec::new();
        let mut local_args: Vec<rusqlite::types::Value> = Vec::new();
        if !sq.words.is_empty() {
            local.push("m.id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?)".into());
            local_args.push(terms_query(&sq.words).into());
        }
        if !sq.negated.is_empty() {
            local.push("m.id NOT IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?)".into());
            local_args.push(sq.negated.iter().map(|t| format!("\"{}\"*", t.replace('"', ""))).collect::<Vec<_>>().join(" OR ").into());
        }
        local.extend(sq.conds);
        local_args.extend(sq.args);
        let local = if local.is_empty() { "1".to_string() } else { local.join(" AND ") };
        if extra_ids.is_empty() {
            conds.push(format!("({local})"));
        } else {
            let ids = extra_ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
            conds.push(format!("(({local}) OR m.id IN ({ids}))"));
        }
        args.extend(local_args);
    } else {
        match q.view {
            View::Role(role) => {
                conds.push("m.folder IN (SELECT name FROM folders f WHERE f.account=m.account AND f.role=?)".into());
                args.push(role.clone().into());
            }
            View::Folder(acc, name) => {
                conds.push("m.account=? AND m.folder=?".into());
                args.push(acc.clone().into());
                args.push(name.clone().into());
            }
        }
    }
    if q.unread_only {
        match q.keep {
            Some(id) => {
                conds.push("(m.seen=0 OR m.id=?)".into());
                args.push(id.into());
            }
            None => conds.push("m.seen=0".into()),
        }
    }
    (conds, args)
}

/// Cuántos correos (o conversaciones, si se agrupan) cumplen la vista o la
/// búsqueda, sin el límite de la página. Los repetidos de Gmail cuentan una vez.
pub fn count(c: &Connection, q: &Query, extra_ids: &[i64]) -> u32 {
    let searching = !q.search.trim().is_empty();
    let (conds, args) = where_clause(q, extra_ids);
    let key = if q.threads && !searching {
        format!("m.account || ' ' || {THREAD_EXPR}")
    } else {
        "m.account || ' ' || CASE WHEN m.message_id='' THEN 'm' || m.id ELSE m.message_id END".to_string()
    };
    let sql = format!("SELECT COUNT(DISTINCT {key}) FROM messages m WHERE {}", conds.join(" AND "));
    c.prepare_cached(&sql)
        .and_then(|mut st| st.query_row(params_from_iter(args), |r| r.get(0)))
        .unwrap_or(0)
}

pub fn list(c: &Connection, q: &Query, extra_ids: &[i64]) -> rusqlite::Result<Vec<Row>> {
    let searching = !q.search.trim().is_empty();
    // Al buscar se recorre por fecha y se para al llenar la página: con 50 000
    // mensajes son unos 5 ms y sin ordenar en memoria.
    let mut sql = if searching {
        format!("SELECT {ROW_COLS}, m.message_id FROM messages m INDEXED BY msg_date ")
    } else {
        format!("SELECT {ROW_COLS}, m.message_id FROM messages m ")
    };
    let (conds, mut args) = where_clause(q, extra_ids);
    let threaded = q.threads && !searching;
    if threaded {
        // Una fila por conversación: la más reciente, con el total, si queda
        // alguno sin leer y si alguno está destacado.
        let w = format!("PARTITION BY m.account, {THREAD_EXPR}");
        sql = format!(
            "SELECT * FROM (SELECT {ROW_COLS}, m.message_id,
                ROW_NUMBER() OVER ({w} ORDER BY m.date DESC) AS rn,
                COUNT(*) OVER ({w}) AS n, MIN(m.seen) OVER ({w}) AS all_seen, MAX(m.flagged) OVER ({w}) AS any_flag
             FROM messages m WHERE {}) WHERE rn = 1 ORDER BY date DESC LIMIT ?",
            conds.join(" AND ")
        );
    } else {
        sql.push_str("WHERE ");
        sql.push_str(&conds.join(" AND "));
        sql.push_str(" ORDER BY m.date DESC LIMIT ?");
    }
    // Gmail repite el mensaje en varias carpetas: al buscar se pide de más y
    // se deja uno por Message-ID.
    let fetch = if searching { q.limit as i64 * 3 } else { q.limit as i64 };
    args.push(fetch.into());
    let mut st = c.prepare_cached(&sql)?;
    let rows = st.query_map(params_from_iter(args), |r| {
        let mut row = map_row(r)?;
        if threaded {
            row.count = r.get(14)?;
            row.seen = r.get(15)?;
            row.flagged = r.get(16)?;
        }
        Ok((row, r.get::<_, String>(12)?))
    })?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for item in rows {
        let (row, mid) = item?;
        if searching && !mid.is_empty() && !seen.insert((row.account.clone(), mid)) {
            continue;
        }
        out.push(row);
        if out.len() >= q.limit as usize {
            break;
        }
    }
    Ok(out)
}

pub fn get_full(c: &Connection, id: i64) -> Option<Full> {
    c.query_row(
        &format!(
            "SELECT {ROW_COLS}, m.message_id, m.in_reply_to, m.refs, m.reply_to, m.to_addrs, m.cc_addrs, m.body_text, m.body_html, m.attach_meta, m.calendar
             FROM messages m WHERE m.id=?1"
        ),
        params![id],
        |r| {
            Ok(Full {
                row: map_row(r)?,
                message_id: r.get(12)?,
                in_reply_to: r.get(13)?,
                refs: r.get(14)?,
                reply_to: r.get(15)?,
                to_addrs: r.get(16)?,
                cc_addrs: r.get(17)?,
                body_text: r.get(18)?,
                body_html: r.get(19)?,
                attach_meta: r.get(20)?,
                calendar: r.get(21)?,
            })
        },
    )
    .optional()
    .ok()
    .flatten()
}

/// No leídos por carpeta especial en las cuentas dadas.
pub fn unread_by_role(c: &Connection, accounts: &[String]) -> Vec<(String, u32)> {
    let marks = vec!["?"; accounts.len()].join(",");
    let sql = format!(
        "SELECT f.role, COUNT(*) FROM messages m JOIN folders f ON f.account=m.account AND f.name=m.folder
         WHERE m.seen=0 AND m.account IN ({marks}) AND f.role!='' GROUP BY f.role"
    );
    let Ok(mut st) = c.prepare(&sql) else { return vec![] };
    st.query_map(params_from_iter(accounts.iter()), |r| Ok((r.get(0)?, r.get(1)?)))
        .map(|it| it.filter_map(|x| x.ok()).collect())
        .unwrap_or_default()
}

pub fn unread_in_folder(c: &Connection, account: &str, folder: &str) -> u32 {
    c.query_row(
        "SELECT COUNT(*) FROM messages WHERE account=?1 AND folder=?2 AND seen=0",
        params![account, folder],
        |r| r.get(0),
    )
    .unwrap_or(0)
}

/// Direcciones conocidas para autocompletar, las más frecuentes primero.
/// Direcciones que encajan con `prefix`: remitentes y también destinatarios
/// (lo que has enviado tú pesa más). `own` son tus propias direcciones.
pub fn contacts(c: &Connection, prefix: &str, own: &[String], limit: usize) -> Vec<String> {
    let like = format!("%{}%", prefix.replace('%', ""));
    let needle = prefix.to_lowercase();
    // dirección en minúsculas -> (texto para mostrar, peso)
    let mut seen: std::collections::HashMap<String, (String, u32)> = std::collections::HashMap::new();
    let mut add = |name: &str, addr: &str, w: u32| {
        let key = addr.trim().to_lowercase();
        if key.is_empty() || !key.contains('@') || own.iter().any(|o| o.eq_ignore_ascii_case(&key)) {
            return;
        }
        if !key.contains(&needle) && !name.to_lowercase().contains(&needle) {
            return;
        }
        let shown = if name.trim().is_empty() { addr.trim().to_string() } else { format!("{} <{}>", name.trim(), addr.trim()) };
        let e = seen.entry(key).or_insert((shown.clone(), 0));
        if e.0.len() < shown.len() {
            e.0 = shown;
        }
        e.1 += w;
    };
    if let Ok(mut st) = c.prepare_cached(
        "SELECT from_name, from_addr, COUNT(*) n FROM messages
         WHERE from_addr LIKE ?1 OR from_name LIKE ?1
         GROUP BY from_addr ORDER BY n DESC LIMIT 50",
    ) {
        if let Ok(rows) = st.query_map(params![like], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, u32>(2)?))) {
            for (n, a, k) in rows.flatten() {
                add(&n, &a, k);
            }
        }
    }
    if let Ok(mut st) = c.prepare_cached(
        "SELECT from_addr, to_addrs, cc_addrs FROM messages
         WHERE to_addrs LIKE ?1 OR cc_addrs LIKE ?1 ORDER BY date DESC LIMIT 400",
    ) {
        if let Ok(rows) = st.query_map(params![like], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
            for (from, to, cc) in rows.flatten() {
                let mine = own.iter().any(|o| o.eq_ignore_ascii_case(from.trim()));
                for (n, a) in crate::util::parse_addresses(&to).into_iter().chain(crate::util::parse_addresses(&cc)) {
                    add(&n, &a, if mine { 3 } else { 1 });
                }
            }
        }
    }
    let mut v: Vec<(String, u32)> = seen.into_values().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.into_iter().take(limit).map(|x| x.0).collect()
}

/// Deja los cuerpos guardados por debajo de `max_bytes`: se conservan los de
/// los mensajes más recientes y se olvidan los demás, que se vuelven a
/// descargar si se abren. Devuelve cuántos se han olvidado.
pub fn prune_bodies(c: &Connection, max_bytes: u64) -> rusqlite::Result<usize> {
    let mut st = c.prepare(
        "SELECT id, COALESCE(length(body_text),0) + COALESCE(length(body_html),0) FROM messages
         WHERE body_text IS NOT NULL OR body_html IS NOT NULL ORDER BY date DESC",
    )?;
    let mut used: u64 = 0;
    let mut drop: Vec<i64> = Vec::new();
    let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
    for row in rows {
        let (id, size) = row?;
        used += size.max(0) as u64;
        if used > max_bytes {
            drop.push(id);
        }
    }
    if drop.is_empty() {
        return Ok(0);
    }
    let tx = c.unchecked_transaction()?;
    {
        let mut up = tx.prepare("UPDATE messages SET body_text=NULL, body_html=NULL, attach_meta=NULL, calendar=NULL WHERE id=?1")?;
        for id in &drop {
            up.execute(params![id])?;
        }
    }
    tx.commit()?;
    Ok(drop.len())
}

/// Bandeja de salida: envíos programados y los que esperan a tener conexión.
#[derive(Debug, Clone)]
pub struct Queued {
    pub id: i64,
    pub account: String,
    pub due: i64,
    pub payload: String,
    pub error: String,
    pub tries: i64,
}

pub fn outbox_add(c: &Connection, account: &str, due: i64, payload: &str) -> rusqlite::Result<i64> {
    c.execute("INSERT INTO outbox(account, due, payload) VALUES (?1, ?2, ?3)", params![account, due, payload])?;
    Ok(c.last_insert_rowid())
}

pub fn outbox_list(c: &Connection) -> Vec<Queued> {
    let Ok(mut st) = c.prepare_cached("SELECT id, account, due, payload, error, tries FROM outbox ORDER BY due") else {
        return vec![];
    };
    st.query_map([], |r| {
        Ok(Queued { id: r.get(0)?, account: r.get(1)?, due: r.get(2)?, payload: r.get(3)?, error: r.get(4)?, tries: r.get(5)? })
    })
    .map(|it| it.filter_map(|x| x.ok()).collect())
    .unwrap_or_default()
}

pub fn outbox_remove(c: &Connection, id: i64) -> rusqlite::Result<()> {
    c.execute("DELETE FROM outbox WHERE id=?1", params![id])?;
    Ok(())
}

/// Reintento más tarde, guardando el motivo del fallo.
pub fn outbox_retry(c: &Connection, id: i64, due: i64, error: &str) -> rusqlite::Result<()> {
    c.execute("UPDATE outbox SET due=?2, error=?3, tries=tries+1 WHERE id=?1", params![id, due, error])?;
    Ok(())
}

pub fn outbox_set_due(c: &Connection, id: i64, due: i64) -> rusqlite::Result<()> {
    c.execute("UPDATE outbox SET due=?2 WHERE id=?1", params![id, due])?;
    Ok(())
}

pub fn forget_account(c: &Connection, account: &str) -> rusqlite::Result<()> {
    c.execute("DELETE FROM messages WHERE account=?1", params![account])?;
    c.execute("DELETE FROM folders WHERE account=?1", params![account])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operadores() {
        let q = parse_search("informe from:\"Ana Gómez\" has:attachment is:unread -borrador newer_than:7d http://x.com/a in:sent");
        assert_eq!(q.words, vec!["informe".to_string(), "http://x.com/a".to_string()]);
        assert_eq!(q.negated, vec!["borrador".to_string()]);
        assert_eq!(q.conds.len(), 5);
        assert!(q.any_folder);
        assert!(day_start("2026/12/01").is_some());
        assert_eq!(span("2w"), Some(14 * 86_400));
    }

    #[test]
    fn busqueda_en_cache() {
        let c = init(Connection::open_in_memory().unwrap()).unwrap();
        upsert_folder(&c, "a", "INBOX", "inbox").unwrap();
        upsert_folder(&c, "a", "Papelera", "trash").unwrap();
        let mut h = Header { uid: 1, from_name: "Ana Gómez".into(), from_addr: "ana@example.com".into(), subject: "Informe mensual".into(), date: 100, has_attach: true, ..Default::default() };
        insert_header(&c, "a", "INBOX", &h).unwrap();
        h.uid = 2;
        h.from_name = "Luis".into();
        h.from_addr = "luis@example.com".into();
        h.subject = "Comida".into();
        h.has_attach = false;
        h.seen = true;
        insert_header(&c, "a", "INBOX", &h).unwrap();
        h.uid = 3;
        h.subject = "Informe viejo".into();
        insert_header(&c, "a", "Papelera", &h).unwrap();
        let accounts = vec!["a".to_string()];
        let view = View::Role("inbox".into());
        let run = |s: &str| {
            let q = Query { accounts: &accounts, view: &view, unread_only: false, search: s, limit: 50, threads: false, keep: None };
            list(&c, &q, &[]).unwrap().into_iter().map(|r| r.subject).collect::<Vec<_>>()
        };
        assert_eq!(run("informe"), vec!["Informe mensual"]);
        assert_eq!(run("has:attachment"), vec!["Informe mensual"]);
        assert_eq!(run("from:luis"), vec!["Comida"]);
        assert_eq!(run("is:unread"), vec!["Informe mensual"]);
        assert_eq!(run("in:trash informe"), vec!["Informe viejo"]);
        assert!(run("-informe from:luis").contains(&"Comida".to_string()));
        assert_eq!(run("informe -mensual").len(), 0);
        let q = Query { accounts: &accounts, view: &view, unread_only: false, search: "from:luis", limit: 1, threads: false, keep: None };
        assert_eq!(count(&c, &q, &[]), 1);
        let q = Query { accounts: &accounts, view: &view, unread_only: false, search: "", limit: 1, threads: false, keep: None };
        assert_eq!(count(&c, &q, &[]), 2);
    }

    #[test]
    fn conversaciones() {
        let c = init(Connection::open_in_memory().unwrap()).unwrap();
        upsert_folder(&c, "a", "INBOX", "inbox").unwrap();
        upsert_folder(&c, "a", "Enviados", "sent").unwrap();
        let mk = |uid: u32, mid: &str, irt: &str, refs: &str, date: i64, seen: bool| Header {
            uid,
            message_id: mid.into(),
            in_reply_to: irt.into(),
            refs: refs.into(),
            subject: format!("m{uid}"),
            date,
            seen,
            ..Default::default()
        };
        insert_header(&c, "a", "INBOX", &mk(1, "<a@x>", "", "", 10, true)).unwrap();
        insert_header(&c, "a", "Enviados", &mk(1, "<b@x>", "<a@x>", "<a@x>", 20, true)).unwrap();
        insert_header(&c, "a", "INBOX", &mk(2, "<c@x>", "<b@x>", "<a@x> <b@x>", 30, false)).unwrap();
        insert_header(&c, "a", "INBOX", &mk(3, "<d@x>", "", "", 25, true)).unwrap();
        let accounts = vec!["a".to_string()];
        let view = View::Role("inbox".into());
        let q = Query { accounts: &accounts, view: &view, unread_only: false, search: "", limit: 50, threads: true, keep: None };
        let rows = list(&c, &q, &[]).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].subject.as_str(), rows[0].count, rows[0].seen), ("m2", 2, false));
        assert_eq!(rows[1].count, 1);
        // La conversación completa incluye lo enviado.
        let all: Vec<String> = thread_of(&c, rows[0].id).into_iter().map(|(r, _)| r.subject).collect();
        assert_eq!(all, vec!["m1", "m1", "m2"]);
        assert_eq!(thread_in_folder(&c, rows[0].id).len(), 2);
    }

    #[test]
    fn recorta_cuerpos() {
        let c = init(Connection::open_in_memory().unwrap()).unwrap();
        for i in 0..10u32 {
            let h = Header { uid: i + 1, subject: format!("m{i}"), date: i as i64, ..Default::default() };
            insert_header(&c, "a", "INBOX", &h).unwrap();
        }
        c.execute("UPDATE messages SET body_text = printf('%.100c', 'x')", []).unwrap();
        // Caben 3 cuerpos de 100 bytes: se quedan los 3 más recientes.
        assert_eq!(prune_bodies(&c, 350).unwrap(), 7);
        let kept: Vec<i64> = c
            .prepare("SELECT date FROM messages WHERE body_text IS NOT NULL ORDER BY date")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|x| x.unwrap())
            .collect();
        assert_eq!(kept, vec![7, 8, 9]);
    }

    #[test]
    fn consulta_fts() {
        assert_eq!(fts_query("hola  mundo"), "\"hola\"* AND \"mundo\"*");
        assert_eq!(fts_query("di\"go"), "\"digo\"*");
    }
}
