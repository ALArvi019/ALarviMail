//! Invitaciones de calendario (iCalendar, RFC 5545) que llegan por correo:
//! se lee lo justo para mostrar el evento y se construye la respuesta
//! (iTIP REPLY) que entienden Google Calendar, Outlook y los demás.

use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone, Utc};

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Event {
    pub method: String,
    pub uid: String,
    pub sequence: String,
    pub summary: String,
    pub location: String,
    pub organizer: String,
    pub organizer_name: String,
    /// Valor tal cual de DTSTART y DTEND, con su zona si la trae.
    pub start: String,
    pub end: String,
    pub start_tz: String,
    pub recurrence_id: String,
}

/// Junta las líneas plegadas (las que siguen empiezan por espacio o tabulador).
fn unfold(ics: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in ics.split('\n') {
        let line = line.trim_end_matches('\r');
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            out.last_mut().unwrap().push_str(&line[1..]);
        } else {
            out.push(line.to_string());
        }
    }
    out
}

fn unescape(v: &str) -> String {
    v.replace("\\n", "\n").replace("\\N", "\n").replace("\\,", ",").replace("\\;", ";").replace("\\\\", "\\")
}

fn escape(v: &str) -> String {
    v.replace('\\', "\\\\").replace(';', "\\;").replace(',', "\\,").replace('\n', "\\n")
}

/// Primer evento del calendario.
pub fn parse(ics: &str) -> Option<Event> {
    let mut ev = Event::default();
    let mut in_event = false;
    let mut found = false;
    for line in unfold(ics) {
        let Some((key, value)) = line.split_once(':') else { continue };
        let (name, params) = key.split_once(';').unwrap_or((key, ""));
        let name = name.to_ascii_uppercase();
        match name.as_str() {
            "BEGIN" if value.eq_ignore_ascii_case("VEVENT") => {
                if found {
                    break;
                }
                in_event = true;
                found = true;
            }
            "END" if value.eq_ignore_ascii_case("VEVENT") => in_event = false,
            "METHOD" if !in_event => ev.method = value.trim().to_ascii_uppercase(),
            _ if !in_event => {}
            "UID" => ev.uid = value.trim().to_string(),
            "SEQUENCE" => ev.sequence = value.trim().to_string(),
            "SUMMARY" => ev.summary = unescape(value.trim()),
            "LOCATION" => ev.location = unescape(value.trim()),
            "RECURRENCE-ID" => ev.recurrence_id = line[line.find(':').unwrap_or(0)..].trim_start_matches(':').to_string(),
            "DTSTART" => {
                ev.start = value.trim().to_string();
                ev.start_tz = params
                    .split(';')
                    .find_map(|p| p.strip_prefix("TZID="))
                    .unwrap_or("")
                    .trim_matches('"')
                    .to_string();
            }
            "DTEND" => ev.end = value.trim().to_string(),
            "ORGANIZER" => {
                ev.organizer = value.trim().trim_start_matches("mailto:").trim_start_matches("MAILTO:").to_string();
                ev.organizer_name = params
                    .split(';')
                    .find_map(|p| p.strip_prefix("CN="))
                    .unwrap_or("")
                    .trim_matches('"')
                    .to_string();
            }
            _ => {}
        }
    }
    (found && !ev.uid.is_empty()).then_some(ev)
}

/// Fecha legible de un valor DATE o DATE-TIME. Las de UTC se pasan a hora local.
fn when(value: &str) -> Option<(NaiveDateTime, bool)> {
    let v = value.trim();
    if v.len() == 8 {
        let d = NaiveDate::parse_from_str(v, "%Y%m%d").ok()?;
        return Some((d.and_hms_opt(0, 0, 0)?, true));
    }
    if let Some(utc) = v.strip_suffix('Z') {
        let t = NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S").ok()?;
        return Some((Utc.from_utc_datetime(&t).with_timezone(&Local).naive_local(), false));
    }
    Some((NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S").ok()?, false))
}

const DAYS: [&str; 7] = ["lunes", "martes", "miércoles", "jueves", "viernes", "sábado", "domingo"];
const DAYS_EN: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const MONTHS_EN: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const MONTHS: [&str; 12] =
    ["enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre"];

/// «lunes 15 de diciembre, de 10:00 a 11:00».
pub fn describe_when(ev: &Event) -> String {
    use chrono::{Datelike, Timelike};
    let Some((start, all_day)) = when(&ev.start) else { return ev.start.clone() };
    let en = crate::i18n::english();
    let wd = start.weekday().num_days_from_monday() as usize;
    let day = if en {
        format!("{}, {} {}", DAYS_EN[wd], MONTHS_EN[start.month0() as usize], start.day())
    } else {
        format!("{} {} de {}", DAYS[wd], start.day(), MONTHS[start.month0() as usize])
    };
    if all_day {
        return format!("{day}, {}", crate::i18n::t("todo el día"));
    }
    let end = when(&ev.end).map(|(e, _)| e);
    let mut s = match (end, en) {
        (Some(e), false) if e.date() == start.date() => {
            format!("{day}, de {:02}:{:02} a {:02}:{:02}", start.hour(), start.minute(), e.hour(), e.minute())
        }
        (Some(e), true) if e.date() == start.date() => {
            format!("{day}, {:02}:{:02} to {:02}:{:02}", start.hour(), start.minute(), e.hour(), e.minute())
        }
        (_, false) => format!("{day}, a las {:02}:{:02}", start.hour(), start.minute()),
        (_, true) => format!("{day}, at {:02}:{:02}", start.hour(), start.minute()),
    };
    if !ev.start_tz.is_empty() {
        s.push_str(&format!(" ({})", ev.start_tz));
    }
    s
}

/// Respuesta a una invitación. `status`: ACCEPTED, TENTATIVE o DECLINED.
pub fn reply(ev: &Event, me_addr: &str, me_name: &str, status: &str) -> String {
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "PRODID:-//ALarviMail//ES".to_string(),
        "VERSION:2.0".to_string(),
        "CALSCALE:GREGORIAN".to_string(),
        "METHOD:REPLY".to_string(),
        "BEGIN:VEVENT".to_string(),
        format!("UID:{}", ev.uid),
        format!("DTSTAMP:{stamp}"),
    ];
    if !ev.sequence.is_empty() {
        lines.push(format!("SEQUENCE:{}", ev.sequence));
    }
    if !ev.recurrence_id.is_empty() {
        lines.push(format!("RECURRENCE-ID:{}", ev.recurrence_id));
    }
    let start_key = if ev.start_tz.is_empty() {
        if ev.start.len() == 8 { "DTSTART;VALUE=DATE".to_string() } else { "DTSTART".to_string() }
    } else {
        format!("DTSTART;TZID={}", ev.start_tz)
    };
    lines.push(format!("{start_key}:{}", ev.start));
    if !ev.summary.is_empty() {
        lines.push(format!("SUMMARY:{}", escape(&ev.summary)));
    }
    lines.push(format!("ORGANIZER:mailto:{}", ev.organizer));
    let cn = if me_name.is_empty() { String::new() } else { format!(";CN=\"{}\"", me_name.replace('"', "")) };
    lines.push(format!("ATTENDEE;PARTSTAT={status}{cn}:mailto:{me_addr}"));
    lines.push("END:VEVENT".to_string());
    lines.push("END:VCALENDAR".to_string());
    lines.join("\r\n") + "\r\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    const INVITE: &str = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:abc123@example.com\r\nSEQUENCE:2\r\nSUMMARY:Revisión del proyecto\\, fase 2\r\nLOCATION:Sala grande\r\nORGANIZER;CN=\"Ana Gómez\":mailto:ana@example.com\r\nDTSTART;TZID=Europe/Madrid:20261215T100000\r\nDTEND;TZID=Europe/Madrid:20261215T110000\r\nDESCRIPTION:Línea larga que\r\n  continúa aquí\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn lee_invitacion() {
        let ev = parse(INVITE).unwrap();
        assert_eq!(ev.method, "REQUEST");
        assert_eq!(ev.summary, "Revisión del proyecto, fase 2");
        assert_eq!(ev.organizer, "ana@example.com");
        assert_eq!(ev.organizer_name, "Ana Gómez");
        assert_eq!(ev.start_tz, "Europe/Madrid");
        assert_eq!(describe_when(&ev), "martes 15 de diciembre, de 10:00 a 11:00 (Europe/Madrid)");
    }

    #[test]
    fn construye_respuesta() {
        let ev = parse(INVITE).unwrap();
        let r = reply(&ev, "yo@example.com", "Yo", "ACCEPTED");
        assert!(r.contains("METHOD:REPLY"));
        assert!(r.contains("UID:abc123@example.com"));
        assert!(r.contains("SEQUENCE:2"));
        assert!(r.contains("ATTENDEE;PARTSTAT=ACCEPTED;CN=\"Yo\":mailto:yo@example.com"));
        assert!(r.contains("DTSTART;TZID=Europe/Madrid:20261215T100000"));
        assert!(r.ends_with("END:VCALENDAR\r\n"));
    }
}
