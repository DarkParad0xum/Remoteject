//! Gemeinsame SQLite-Abfragen der lokalen Datei je Person und Datenbank (`dbfile::local`):
//! Programmoptionen (AppSettings), Logbuch und Plugins.

use crate::model::LogEntry;
use rusqlite::{params, Connection as Sql, OptionalExtension};

pub const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS AppSettings(Key VARCHAR(50) PRIMARY KEY UNIQUE NOT NULL COLLATE NOCASE,Value TEXT NULL COLLATE NOCASE)",
    "CREATE TABLE IF NOT EXISTS Log(Id INTEGER PRIMARY KEY AUTOINCREMENT UNIQUE NOT NULL COLLATE NOCASE,Class VARCHAR(50) NOT NULL COLLATE NOCASE,Message TEXT NULL COLLATE NOCASE,Target TEXT NOT NULL COLLATE NOCASE,Date DATETIME NOT NULL COLLATE NOCASE)",
    "CREATE TABLE IF NOT EXISTS Plugins(Id INTEGER PRIMARY KEY AUTOINCREMENT UNIQUE NOT NULL COLLATE NOCASE,File VARCHAR(255) NOT NULL COLLATE NOCASE)",
];

pub fn now_stamp() -> String {
    // 7 Nachkommastellen (z. B. 2026-12-10 00:03:22.4182251)
    format!("{}{}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.6f"), "0")
}

pub fn settings_get(conn: &Sql, key: &str) -> Option<String> {
    conn.query_row("SELECT Value FROM AppSettings WHERE Key=?1", [key], |r| r.get::<_, Option<String>>(0))
        .optional()
        .ok()
        .flatten()
        .flatten()
}

pub fn settings_set(conn: &Sql, key: &str, value: &str) {
    let _ = conn.execute(
        "INSERT INTO AppSettings(Key,Value) VALUES(?1,?2) ON CONFLICT(Key) DO UPDATE SET Value=excluded.Value",
        params![key, value],
    );
}

pub fn settings_all(conn: &Sql) -> Vec<(String, String)> {
    let mut st = match conn.prepare("SELECT Key, IFNULL(Value,'') FROM AppSettings ORDER BY Key") {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map(|it| it.flatten().collect()).unwrap_or_default()
}

pub fn log_add(conn: &Sql, class: &str, message: &str, target: &str) {
    let _ = conn.execute("INSERT INTO Log(Class,Message,Target,Date) VALUES(?1,?2,?3,?4)", params![class, message, target, now_stamp()]);
}

pub fn log_load(conn: &Sql, from: &str, to: &str) -> Vec<LogEntry> {
    let Ok(mut st) = conn.prepare("SELECT Id,Class,IFNULL(Message,''),Target,Date FROM Log WHERE Date>=?1 AND Date<=?2 ORDER BY Id") else {
        return Vec::new();
    };
    st.query_map(params![from, to], |r| Ok(LogEntry { id: r.get(0)?, class: r.get(1)?, message: r.get(2)?, target: r.get(3)?, date: r.get(4)? }))
        .map(|it| it.flatten().collect())
        .unwrap_or_default()
}

pub fn log_delete_range(conn: &Sql, from: &str, to: &str) -> usize {
    conn.execute("DELETE FROM Log WHERE Date>=?1 AND Date<=?2", params![from, to]).unwrap_or(0)
}

pub fn log_delete_all(conn: &Sql) -> usize {
    conn.execute("DELETE FROM Log", []).unwrap_or(0)
}

/// Einträge älter als `days` Tage entfernen (Option "Logbuch Alter in Tagen").
pub fn log_prune(conn: &Sql, days: i64) {
    if days <= 0 {
        return;
    }
    let limit = (chrono::Local::now() - chrono::Duration::days(days)).format("%Y-%m-%d %H:%M:%S").to_string();
    let _ = conn.execute("DELETE FROM Log WHERE Date<?1", [limit]);
}

/// Ab Werk aktive Plugins, einmalig je Datenbank (Merker `DEFAULT_PLUGINS_KEY`)
pub const DEFAULT_PLUGINS: [&str; 2] = ["AdImport", "RdpImport"];
pub const DEFAULT_PLUGINS_KEY: &str = "DefaultPluginsSet";

pub fn plugins_get(conn: &Sql) -> Vec<String> {
    let Ok(mut st) = conn.prepare("SELECT File FROM Plugins ORDER BY Id") else { return Vec::new() };
    st.query_map([], |r| r.get(0)).map(|it| it.flatten().map(|f: String| plugin_name(&f).to_string()).collect()).unwrap_or_default()
}

/// Bis 1.13 stand in der Tabelle `<Programm>.Plugin.<Name>.dll`, seitdem nur der Name.
fn plugin_name(file: &str) -> &str {
    file.split_once(".Plugin.").map_or(file, |(_, rest)| rest.trim_end_matches(".dll"))
}

pub fn plugins_set(conn: &Sql, files: &[String]) {
    let _ = conn.execute("DELETE FROM Plugins", []);
    for f in files {
        let _ = conn.execute("INSERT INTO Plugins(File) VALUES(?1)", [f]);
    }
}
