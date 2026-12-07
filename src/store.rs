//! Caché local en SQLite: cabeceras, banderas y cuerpos ya abiertos, con un
//! índice FTS5 para buscar al instante. La memoria de SQLite se limita a ~2 MB
//! por conexión.

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};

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
    c.busy_timeout(std::time::Duration::from_secs(10))?;
    c.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA cache_size=-2000;
         PRAGMA temp_store=FILE;
         PRAGMA mmap_size=0;
         PRAGMA foreign_keys=OFF;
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
}

#[derive(Debug, Clone, Default)]
pub struct Full {
    pub row: Row,
    pub message_id: String,
    /// Reservado para agrupar conversaciones.
    #[allow(dead_code)]
    pub in_reply_to: String,
    pub refs: String,
    pub reply_to: String,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub body_text: Option<String>,
    pub body_html: Option<String>,
    pub attach_meta: Option<String>,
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
            reply_to, to_addrs, cc_addrs, subject, snippet, date, seen, flagged, has_attach)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)
         ON CONFLICT(account, folder, uid) DO UPDATE SET seen=excluded.seen, flagged=excluded.flagged",
        params![
            account, folder, h.uid, h.message_id, h.in_reply_to, h.refs, h.from_name, h.from_addr,
            h.reply_to, h.to_addrs, h.cc_addrs, h.subject, h.snippet, h.date, h.seen, h.flagged,
            h.has_attach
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
pub fn set_body(c: &Connection, id: i64, text: &str, html: Option<&str>, attach_meta: &str) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE messages SET body_text=?2, body_html=?3, has_attach=?4, attach_meta=?5 WHERE id=?1",
        params![id, text, html, !attach_meta.is_empty(), attach_meta],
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
    })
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
}

/// Convierte lo escrito en el buscador en una consulta FTS5 por prefijos.
pub fn fts_query(input: &str) -> String {
    input
        .split_whitespace()
        .map(|t| t.replace('"', ""))
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{t}\"*"))
        .collect::<Vec<_>>()
        .join(" AND ")
}

pub fn list(c: &Connection, q: &Query, extra_ids: &[i64]) -> rusqlite::Result<Vec<Row>> {
    let mut sql = format!("SELECT {ROW_COLS} FROM messages m ");
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    let mut conds: Vec<String> = Vec::new();
    let searching = !q.search.trim().is_empty();

    let acc_marks = vec!["?"; q.accounts.len()].join(",");
    conds.push(format!("m.account IN ({acc_marks})"));
    for a in q.accounts {
        args.push(a.clone().into());
    }

    if searching {
        // Búsqueda: en todas las carpetas salvo papelera y spam.
        conds.push("m.folder NOT IN (SELECT name FROM folders f WHERE f.account=m.account AND f.role IN ('trash','junk'))".into());
        let fts = fts_query(q.search);
        let mut ids_cond = String::new();
        if !extra_ids.is_empty() {
            ids_cond = format!(" OR m.id IN ({})", extra_ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(","));
        }
        conds.push(format!("(m.id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?){ids_cond})"));
        args.push(fts.into());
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
        conds.push("m.seen=0".into());
    }
    sql.push_str("WHERE ");
    sql.push_str(&conds.join(" AND "));
    if searching {
        // Gmail repite el mensaje en varias carpetas: uno por Message-ID.
        sql.push_str(" GROUP BY m.account, CASE WHEN m.message_id='' THEN m.id ELSE m.message_id END");
    }
    sql.push_str(" ORDER BY m.date DESC LIMIT ?");
    args.push((q.limit as i64).into());
    let mut st = c.prepare(&sql)?;
    let rows = st.query_map(params_from_iter(args), map_row)?;
    rows.collect()
}

pub fn get_full(c: &Connection, id: i64) -> Option<Full> {
    c.query_row(
        &format!(
            "SELECT {ROW_COLS}, m.message_id, m.in_reply_to, m.refs, m.reply_to, m.to_addrs, m.cc_addrs, m.body_text, m.body_html, m.attach_meta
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

pub fn forget_account(c: &Connection, account: &str) -> rusqlite::Result<()> {
    c.execute("DELETE FROM messages WHERE account=?1", params![account])?;
    c.execute("DELETE FROM folders WHERE account=?1", params![account])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consulta_fts() {
        assert_eq!(fts_query("hola  mundo"), "\"hola\"* AND \"mundo\"*");
        assert_eq!(fts_query("di\"go"), "\"digo\"*");
    }
}
