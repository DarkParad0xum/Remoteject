//! Lokale Datei je Person und Datenbank: Nutzungsdaten, Aufklappzustand, Programmoptionen,
//! Logbuch, Plugins und lokale Programmpfade. Nichts davon darf in die gemeinsame Datenbankdatei.
//! Einfaches SQLite ohne Verschlüsselung (WAL ist hier unkritisch, die Datei ist nur lokal).

use crate::fault::Fault;
use crate::db;
use crate::model::{LogEntry, Protocol};
use rusqlite::{params, Connection};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Schlüssel der Protokoll-Konfiguration, die je Rechner gelten (Programmpfade).
pub const LOCAL_CONFIG_KEYS: &[&str] = &["putty_path", "tightvnc_path", "ultravnc_path"];

/// Tabellen zusätzlich zu `db::SCHEMA` (Programmoptionen, Logbuch, Plugins).
const EXTRA_SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS Usage(conn_id TEXT PRIMARY KEY, last_connection TEXT, last_user TEXT, last_con_time INT, con_time INT)",
    "CREATE TABLE IF NOT EXISTS Expanded(folder_id TEXT PRIMARY KEY)",
    "CREATE TABLE IF NOT EXISTS ConfigLocal(protocol TEXT PRIMARY KEY, json TEXT NOT NULL)",
];

/// Nutzungsdaten einer Verbindung auf diesem Rechner.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub last_connection: Option<String>,
    pub last_user: String,
    pub last_con_time: i64,
    pub con_time: i64,
}

pub struct LocalState {
    conn: Connection,
}

impl LocalState {
    /// Öffnet `<dir>\local\<db_id>.db3` und legt Ordner und Tabellen bei Bedarf an.
    pub fn open(dir: &Path, db_id: &str) -> Result<LocalState, Fault> {
        let folder = dir.join("local");
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let conn = Connection::open(folder.join(format!("{db_id}.db3"))).map_err(|e| e.to_string())?;
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        Self::with_schema(conn)
    }

    /// Nur im Speicher (Tests, Bereiche weiterer Konten der Demo in `seed_demo`).
    pub fn open_memory() -> LocalState {
        Self::with_schema(Connection::open_in_memory().expect("Speicherdatenbank")).expect("Schema")
    }

    fn with_schema(conn: Connection) -> Result<LocalState, Fault> {
        for sql in db::SCHEMA.iter().chain(EXTRA_SCHEMA) {
            conn.execute(sql, []).map_err(|e| e.to_string())?;
        }
        Ok(LocalState { conn })
    }

    // ---- Nutzungsdaten und Aufklappzustand -------------------------------------
    pub fn usage(&self) -> HashMap<String, Usage> {
        let Ok(mut st) = self.conn.prepare("SELECT conn_id,last_connection,IFNULL(last_user,''),IFNULL(last_con_time,0),IFNULL(con_time,0) FROM Usage") else {
            return HashMap::new();
        };
        st.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, Usage { last_connection: r.get(1)?, last_user: r.get(2)?, last_con_time: r.get(3)?, con_time: r.get(4)? }))
        })
        .map(|it| it.flatten().collect())
        .unwrap_or_default()
    }

    pub fn set_usage(&self, conn_id: &str, u: &Usage) {
        let _ = self.conn.execute(
            "INSERT INTO Usage(conn_id,last_connection,last_user,last_con_time,con_time) VALUES(?1,?2,?3,?4,?5) \
             ON CONFLICT(conn_id) DO UPDATE SET last_connection=excluded.last_connection,last_user=excluded.last_user,\
             last_con_time=excluded.last_con_time,con_time=excluded.con_time",
            params![conn_id, u.last_connection, u.last_user, u.last_con_time, u.con_time],
        );
    }

    pub fn expanded(&self) -> HashSet<String> {
        let Ok(mut st) = self.conn.prepare("SELECT folder_id FROM Expanded") else { return HashSet::new() };
        st.query_map([], |r| r.get(0)).map(|it| it.flatten().collect()).unwrap_or_default()
    }

    pub fn set_expanded(&self, folder_id: &str, on: bool) {
        let _ = if on {
            self.conn.execute("INSERT OR IGNORE INTO Expanded(folder_id) VALUES(?1)", [folder_id])
        } else {
            self.conn.execute("DELETE FROM Expanded WHERE folder_id=?1", [folder_id])
        };
    }

    // ---- Programmoptionen, Logbuch, Plugins (gemeinsame Abfragen aus db) --------
    pub fn get_setting(&self, key: &str) -> Option<String> {
        db::settings_get(&self.conn, key)
    }

    pub fn set_setting(&self, key: &str, value: &str) {
        db::settings_set(&self.conn, key, value)
    }

    pub fn all_settings(&self) -> Vec<(String, String)> {
        db::settings_all(&self.conn)
    }

    pub fn log(&self, class: &str, message: &str, target: &str) {
        db::log_add(&self.conn, class, message, target)
    }

    pub fn load_log(&self, from: &str, to: &str) -> Vec<LogEntry> {
        db::log_load(&self.conn, from, to)
    }

    pub fn delete_log_range(&self, from: &str, to: &str) -> usize {
        db::log_delete_range(&self.conn, from, to)
    }

    pub fn delete_log_all(&self) -> usize {
        db::log_delete_all(&self.conn)
    }

    pub fn prune_log(&self, days: i64) {
        db::log_prune(&self.conn, days)
    }

    pub fn enabled_plugins(&self) -> Vec<String> {
        db::plugins_get(&self.conn)
    }

    pub fn set_enabled_plugins(&self, files: &[String]) {
        db::plugins_set(&self.conn, files)
    }

    // ---- Lokale Programmpfade je Protokoll ---------------------------------------
    // Schlüssel wie in der Tabelle Configurations: die GUID des Protokolls.
    pub fn config_local(&self, p: Protocol) -> Map<String, Value> {
        self.conn
            .query_row("SELECT json FROM ConfigLocal WHERE protocol=?1", [p.guid()], |r| r.get::<_, String>(0))
            .ok()
            .and_then(|j| serde_json::from_str::<Value>(&j).ok())
            .and_then(|v| match v {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_default()
    }

    pub fn set_config_local(&self, p: Protocol, m: &Map<String, Value>) {
        let json = Value::Object(m.clone()).to_string();
        let _ = self.conn.execute(
            "INSERT INTO ConfigLocal(protocol,json) VALUES(?1,?2) ON CONFLICT(protocol) DO UPDATE SET json=excluded.json",
            params![p.guid(), json],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_settings_log_roundtrip() {
        let l = LocalState::open_memory();
        l.set_usage("c1", &Usage { last_connection: Some("2026-12-10 10:00:00.0000000".into()), last_user: "adm".into(), last_con_time: 5, con_time: 50 });
        assert_eq!(l.usage()["c1"].con_time, 50);
        l.set_expanded("f1", true);
        assert!(l.expanded().contains("f1"));
        l.set_expanded("f1", false);
        assert!(!l.expanded().contains("f1"));
        l.set_setting("Design", "Dunkel");
        assert_eq!(l.get_setting("Design").as_deref(), Some("Dunkel"));
        l.log("Info", "x", "t");
        assert_eq!(l.load_log("2000-01-01", "2100-01-01").len(), 1);
    }

    #[test]
    fn file_lives_under_local_folder() {
        let dir = std::env::temp_dir().join("rdpm-dbfile-tests").join(uuid::Uuid::new_v4().to_string());
        let l = LocalState::open(&dir, "abc").unwrap();
        l.set_setting("K", "V");
        drop(l);
        assert!(dir.join("local").join("abc.db3").is_file());
        assert_eq!(LocalState::open(&dir, "abc").unwrap().get_setting("K").as_deref(), Some("V"));
    }

    #[test]
    fn plugins_and_local_config_roundtrip() {
        let l = LocalState::open_memory();
        l.set_enabled_plugins(&["a.dll".into(), "b.dll".into()]);
        assert_eq!(l.enabled_plugins(), vec!["a.dll", "b.dll"]);
        l.set_enabled_plugins(&["Alt.Plugin.PortScanner.dll".into(), "Msra".into()]);
        assert_eq!(l.enabled_plugins(), vec!["PortScanner", "Msra"], "Schreibweise bis 1.13");
        assert!(l.config_local(Protocol::Putty).is_empty());
        let mut m = Map::new();
        m.insert("putty_path".into(), Value::String("C:\\p.exe".into()));
        l.set_config_local(Protocol::Putty, &m);
        assert_eq!(l.config_local(Protocol::Putty), m);
        assert!(l.config_local(Protocol::Vnc).is_empty());
    }
}
