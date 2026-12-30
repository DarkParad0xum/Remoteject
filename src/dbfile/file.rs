//! Datenbankdatei im Format `rdpm-1`: Konten, Schlüssel und signiertes Protokoll.
//!
//! `open` schreibt nichts in die Datei: kein `last_login`, kein Protokolleintrag, keine
//! nachgerüsteten Spalten. Das Schema ist von Anfang an vollständig.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ed25519_dalek::SigningKey;
use rusqlite::{params, Connection, ErrorCode, OpenFlags, OptionalExtension};

use crate::dbfile::crypto::{self, KdfParams, SecretKey};
use crate::dbfile::dbkey::adopt_key;
use crate::fault::{Fault, Kind};
use crate::i18n::{t, tf};

pub const FORMAT: &str = "rdpm-1";
/// Dateiendung der Datenbankdatei
pub const EXT: &str = "rdpdb";

fn e<E: std::fmt::Display>(err: E) -> Fault {
    err.to_string().into()
}

fn locked() -> Fault {
    Fault::new(Kind::Unavailable, t("Die Datenbank ist gerade gesperrt. Bitte gleich nochmal versuchen.", "The database is locked at the moment. Please try again in a moment."))
}

fn missing() -> Fault {
    Fault::new(Kind::Unavailable, t("Die Datei gibt es nicht.", "The file does not exist."))
}

/// SQLite-Fehler beim Öffnen und ersten Lesen: Sperre und unzugängliche Datei sind `Unavailable`.
fn open_err(err: rusqlite::Error) -> Fault {
    match err.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => locked(),
        Some(ErrorCode::CannotOpen | ErrorCode::PermissionDenied) => {
            Fault::new(Kind::Unavailable, format!("{}: {err}", t("Die Datei lässt sich nicht öffnen", "The file cannot be opened")))
        }
        _ => e(err),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Admin,
    Editor,
    Reader,
}

impl Role {
    pub fn code(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Editor => "editor",
            Role::Reader => "reader",
        }
    }

    pub fn from_code(s: &str) -> Role {
        match s {
            "admin" => Role::Admin,
            "editor" => Role::Editor,
            _ => Role::Reader,
        }
    }

    /// Name zum Anzeigen
    pub fn label(self) -> &'static str {
        match self {
            Role::Admin => t("Administrator", "Administrator"),
            Role::Editor => t("Bearbeiter", "Editor"),
            Role::Reader => t("Leser", "Reader"),
        }
    }

    /// Darf Ordner, Verbindungen, Zugangsdaten und Einstellungen ändern
    pub fn can_edit(self) -> bool {
        matches!(self, Role::Admin | Role::Editor)
    }
}

/// Anmeldefaktoren, die ein Administrator für ein Konto verlangt (`users.required`: Bit 1 = OTP,
/// Bit 2 = Schlüsseldatei). Der Server verbietet nur das Abschalten, das Einrichten erzwingt das
/// Programm.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Required {
    pub otp: bool,
    pub keyfile: bool,
}

impl Required {
    pub fn bits(self) -> i64 {
        self.otp as i64 | (self.keyfile as i64) << 1
    }

    pub fn from_bits(b: i64) -> Required {
        Required { otp: b & 1 != 0, keyfile: b & 2 != 0 }
    }
}

/// Status eines Kontos, Spalte `users.active`. Nur `Active` meldet sich an. `Paused` behält alles
/// (Kennwort, Freigaben, auch einen neuen Datenbankschlüssel) und wird mit einem Klick wieder aktiv;
/// `Blocked` verliert seine Freigaben und beim Erneuern den Datenbankschlüssel. Programme bis 1.3.3
/// halten `Paused` (2, also nicht 0) für aktiv, abgewiesen wird das Konto trotzdem vom Server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountState {
    Blocked,
    Active,
    Paused,
}

impl AccountState {
    pub const ALL: [AccountState; 3] = [AccountState::Active, AccountState::Paused, AccountState::Blocked];

    /// Wert der Spalte. Gleiche Werte in server/src/verify.rs.
    pub fn code(self) -> i64 {
        match self {
            AccountState::Blocked => 0,
            AccountState::Active => 1,
            AccountState::Paused => 2,
        }
    }

    /// Unbekanntes gilt als gesperrt.
    pub fn from_code(c: i64) -> AccountState {
        match c {
            1 => AccountState::Active,
            2 => AccountState::Paused,
            _ => AccountState::Blocked,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AccountState::Blocked => t("gesperrt", "blocked"),
            AccountState::Active => t("aktiv", "active"),
            AccountState::Paused => t("pausiert", "paused"),
        }
    }

    /// Warum sich das Konto nicht anmelden darf; `None` bei einem aktiven.
    fn refusal(self) -> Option<Kind> {
        match self {
            AccountState::Blocked => Some(Kind::Blocked),
            AccountState::Active => None,
            AccountState::Paused => Some(Kind::Paused),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Account {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub role: Role,
    pub state: AccountState,
    pub must_change: bool,
    pub uses_keyfile: bool,
    /// OTP eingerichtet (`otp_secret` gesetzt)
    pub otp: bool,
    pub required: Required,
    /// Box-Schlüssel vom neuesten Signierschlüssel des Kontos signiert, Ringe lassen sich an das
    /// Konto verpacken (`box_pubs`). Nur `users()` füllt das, sonst `false`.
    pub box_ok: bool,
    /// Das Konto besitzt einen persönlichen Bereich (`folders.owner`, Klartext, auch für wen er
    /// gesperrt ist). Nur `users()` füllt das, sonst `false`.
    pub has_area: bool,
}

/// Was beim Anmelden eingegeben wird.
#[derive(Clone, Default)]
pub struct Login {
    pub password: String,
    /// Hash der Schlüsseldatei aus `keyfile_hash`
    pub keyfile: Option<Vec<u8>>,
    /// OTP-Code, leer = kein Code eingegeben
    pub otp: String,
}

pub(crate) fn now_string() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub(crate) fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(crate) fn from_hex(s: &str) -> Option<Vec<u8>> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// Prüfwert des Datenbankschlüssels (meta 'key_check').
pub(super) fn key_check(k: &SecretKey) -> String {
    to_hex(&crypto::sha256(&[b"rdpm-dbkey-check", &k.0]))
}

/// Liest eine Schlüsseldatei. Jeder Dateiinhalt ist erlaubt, es zählt sein Hash.
pub fn keyfile_hash(path: &Path) -> Result<Vec<u8>, Fault> {
    let data = std::fs::read(path).map_err(|err| format!("{} {err}", t("Schlüsseldatei nicht lesbar:", "Key file not readable:")))?;
    if data.is_empty() {
        return Err(t("Die Schlüsseldatei ist leer.", "The key file is empty.").into());
    }
    Ok(crypto::sha256(&[b"rdpm-keyfile", &data]))
}

/// Erzeugt eine neue Schlüsseldatei mit 256 Bit Zufall.
pub fn create_keyfile(path: &Path) -> Result<(), Fault> {
    let hex: String = crypto::random_bytes(32).iter().map(|b| format!("{b:02X}")).collect();
    let text = format!("Remoteject-Keyfile\r\n{hex}\r\n");
    std::fs::write(path, text.as_bytes()).map_err(|err| format!("{} {err}", t("Schlüsseldatei kann nicht geschrieben werden:", "Key file cannot be written:")).into())
}

/// Schlüssel zum Verpacken der Kontoschlüssel: aus Kennwort und, falls vorhanden, Schlüsseldatei.
fn kek_for(password: &str, salt: &[u8], kdf: KdfParams, keyfile: Option<&[u8]>) -> Result<SecretKey, Fault> {
    let k = crypto::derive_key(password, salt, kdf)?;
    Ok(match keyfile {
        None => k,
        Some(h) => SecretKey(crypto::sha256(&[b"rdpm-kek-keyfile", &k.0, h]).try_into().expect("32")),
    })
}

/// Kontoschlüssel aus der Eingabe beim Anmelden. Die Schlüsseldatei zählt nur, wenn das Konto
/// eine hat.
pub(super) fn login_kek(login: &Login, uses_keyfile: bool, salt: &[u8], kdf: KdfParams) -> Result<SecretKey, Fault> {
    if uses_keyfile && login.keyfile.is_none() {
        return Err(Kind::NeedKeyfile.into());
    }
    let keyfile = if uses_keyfile { login.keyfile.as_deref() } else { None };
    kek_for(&login.password, salt, kdf, keyfile)
}

/// Was der Server vor der Anmeldung über ein Konto ausliefert (`login-info`): genug, um den
/// Signierschlüssel ohne die Datei zu entpacken. Für einen unbekannten Namen erfindet der Server
/// passende Werte, die Anmeldung scheitert dann wie bei einem falschen Kennwort.
#[derive(Clone, Debug)]
pub struct LoginInfo {
    pub user_id: String,
    pub salt: Vec<u8>,
    pub wrapped_sign: Vec<u8>,
    pub uses_keyfile: bool,
    /// meta 'kdf' als JSON
    pub kdf: String,
}

/// Prüft den OTP-Code gegen das mit dem Kontoschlüssel verpackte Geheimnis (`otp_secret`, AAD
/// `otp:{user_id}`). Ohne Geheimnis gibt es nichts zu prüfen. Kein Code: `NeedOtp`, falscher:
/// `BadOtp`. Schreibt nichts, auch keinen Fehlversuch.
pub(super) fn check_otp(user_id: &str, sealed: Option<&[u8]>, kek: &SecretKey, code: &str) -> Result<(), Fault> {
    let Some(sealed) = sealed else { return Ok(()) };
    let secret = crypto::open(kek, sealed, format!("otp:{user_id}").as_bytes()).map_err(|_| Fault::from(Kind::BadLogin))?;
    let secret = String::from_utf8(secret).map_err(|_| Fault::from(Kind::BadLogin))?;
    if code.trim().is_empty() {
        return Err(Kind::NeedOtp.into());
    }
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if !crate::otp::verify(&secret, code, unix) {
        return Err(Kind::BadOtp.into());
    }
    Ok(())
}

/// Signierschlüssel und Kontoschlüssel (KEK) aus Kennwort und Schlüsseldatei, mit derselben
/// Ableitung wie `open`. Falsches Kennwort und unbekanntes Konto: `BadLogin`.
pub fn signer_for(info: &LoginInfo, login: &Login) -> Result<(SigningKey, SecretKey), Fault> {
    if info.user_id.is_empty() {
        return Err(Kind::BadLogin.into());
    }
    let kek = login_kek(login, info.uses_keyfile, &info.salt, parse_kdf(&info.kdf)?)?;
    Ok((signer_with_kek(info, &kek)?, kek))
}

/// Signierschlüssel mit einem gemerkten Kontoschlüssel; passt er nicht, `BadLogin`.
pub fn signer_with_kek(info: &LoginInfo, kek: &SecretKey) -> Result<SigningKey, Fault> {
    let bad = || Fault::from(Kind::BadLogin);
    if info.user_id.is_empty() {
        return Err(bad());
    }
    let seed = crypto::open(kek, &info.wrapped_sign, format!("sign:{}", info.user_id).as_bytes()).map_err(|_| bad())?;
    Ok(SigningKey::from_bytes(&seed.try_into().map_err(|_| bad())?))
}

/// Die Datei kann von anderen stammen (Freigabe, Server). Remoteject nutzt selbst keine
/// Trigger oder Views; eingeschleuste würden beim Schreiben im eigenen Namen mitlaufen.
fn harden(conn: &Connection) -> Result<(), Fault> {
    use rusqlite::config::DbConfig;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false).map_err(e)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false).map_err(e)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false).map_err(e)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true).map_err(e)?;
    Ok(())
}

/// Öffnet die Datei gehärtet und lehnt fremde Trigger und Views ab. Schreibt noch nichts:
/// die Journal-Einstellung setzt erst `tune`, nachdem das Format feststeht.
fn connect(path: &Path) -> Result<Connection, Fault> {
    let conn = Connection::open(path).map_err(open_err)?;
    harden(&conn)?;
    reject_foreign(&conn)?;
    // Geschrieben wird im UI-Thread: lieber bald "gesperrt" melden als lange einfrieren
    conn.busy_timeout(Duration::from_secs(3)).map_err(e)?;
    Ok(conn)
}

/// Lehnt eine Datei mit Trigger oder View ab.
fn reject_foreign(conn: &Connection) -> Result<(), Fault> {
    let foreign: Option<(String, String)> = conn
        .query_row(
            "SELECT type, name FROM sqlite_master WHERE type IN ('trigger', 'view') LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|err| if err.sqlite_error_code() == Some(ErrorCode::NotADatabase) { Fault::from(Kind::NotDb) } else { open_err(err) })?;
    if let Some((kind, name)) = foreign {
        let kind = if kind == "trigger" { "Trigger" } else { "View" };
        return Err(Fault::new(
            Kind::Tampered,
            tf(
                "Die Datenbank enthält einen fremden {} (\"{}\"), den Remoteject nie selbst anlegt. Sie wurde vermutlich manipuliert und wird nicht geöffnet. Bitte eine Sicherung prüfen.",
                "The database contains a foreign {} (\"{}\") that Remoteject never creates itself. It has probably been tampered with and is not opened. Please check a backup.",
                &[kind, &name],
            ),
        ));
    }
    Ok(())
}

/// Ist das eine Datenbankdatei? Liest nur, schreibt nichts (auch kein Journal-Wechsel).
pub fn is_db_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Ok(conn) = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return false };
    if harden(&conn).is_err() {
        return false;
    }
    conn.query_row("SELECT value FROM meta WHERE key='format'", [], |r| r.get::<_, String>(0)).is_ok_and(|f| f == FORMAT)
}

/// Kennung `db_id` einer Datei ohne Anmeldung, etwa für den gemerkten Schlüssel. Liest nur.
/// `NotDb`, wenn die Datei keine Datenbank im Format `rdpm-1` ist; ist sie nicht lesbar
/// (fehlt, gesperrt), die Meldung dazu.
pub fn peek_db_id(path: &Path) -> Result<String, Fault> {
    if !path.is_file() {
        return Err(missing());
    }
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(open_err)?;
    harden(&conn)?;
    conn.busy_timeout(Duration::from_secs(3)).map_err(e)?;
    let format: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key='format'", [], |r| r.get(0))
        .optional()
        .map_err(|err| match err.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked | ErrorCode::CannotOpen | ErrorCode::PermissionDenied) => open_err(err),
            _ => Fault::from(Kind::NotDb),
        })?;
    if format.as_deref() != Some(FORMAT) {
        return Err(Kind::NotDb.into());
    }
    read_db_id(&conn)
}

fn tune(conn: &Connection) -> Result<(), Fault> {
    // WAL verträgt sich nicht mit Netzfreigaben, deshalb klassisches Journal.
    conn.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())).map_err(sql_err)?;
    // secure_delete: Gelöschtes und Überschriebenes mit Nullen überschreiben, sonst bleiben alte
    // Fassungen (verschlüsselt) in freien Seiten der Datei stehen.
    conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;").map_err(sql_err)?;
    Ok(())
}

// Gespiegelt in server/src/verify.rs (TABLES, CONTENT und das Test-Schema dort): Tabellen und
// Spalten nur mit dem Server zusammen ändern, sonst lehnt er jede Fassung ab. Die Tabelle
// `user_prefs` steht nicht hier, sondern in prefs.rs (`PREFS_TABLE`, angelegt mit der ersten
// eigenen Einstellung), auf dem Server gespiegelt in `LATE_TABLES`.
const SCHEMA: &str = r#"
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE users (id TEXT PRIMARY KEY, username TEXT NOT NULL UNIQUE COLLATE NOCASE, display_name TEXT NOT NULL,
  role TEXT NOT NULL, active INTEGER NOT NULL DEFAULT 1, must_change INTEGER NOT NULL DEFAULT 0, salt BLOB NOT NULL,
  wrapped_key BLOB NOT NULL, wrapped_sign BLOB NOT NULL, box_pub BLOB, box_sig BLOB, wrapped_box BLOB,
  uses_keyfile INTEGER NOT NULL DEFAULT 0, otp_secret BLOB, otp_server BLOB, key_box BLOB,
  required INTEGER NOT NULL DEFAULT 0, removed INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL);
CREATE TABLE user_keys (rowid INTEGER PRIMARY KEY AUTOINCREMENT, user_id TEXT NOT NULL, pubkey BLOB NOT NULL,
  endorsed_by TEXT NOT NULL, endorsement BLOB NOT NULL, created_at TEXT NOT NULL);
CREATE TABLE folders (id TEXT PRIMARY KEY, parent_id TEXT, sort INTEGER NOT NULL DEFAULT 0, data BLOB NOT NULL,
  restricted INTEGER NOT NULL DEFAULT 0, owner TEXT, version INTEGER NOT NULL DEFAULT 1, deleted INTEGER NOT NULL DEFAULT 0,
  modified_at TEXT NOT NULL, modified_by TEXT NOT NULL, recovery BLOB, recovery_code BLOB, escrow BLOB);
CREATE TABLE connections (id TEXT PRIMARY KEY, folder_id TEXT NOT NULL, data BLOB NOT NULL, version INTEGER NOT NULL DEFAULT 1,
  deleted INTEGER NOT NULL DEFAULT 0, modified_at TEXT NOT NULL, modified_by TEXT NOT NULL);
CREATE TABLE credentials (id TEXT PRIMARY KEY, scope TEXT NOT NULL, data BLOB NOT NULL, version INTEGER NOT NULL DEFAULT 1,
  deleted INTEGER NOT NULL DEFAULT 0, modified_at TEXT NOT NULL, modified_by TEXT NOT NULL);
CREATE TABLE profiles (id TEXT PRIMARY KEY, scope TEXT NOT NULL, data BLOB NOT NULL, version INTEGER NOT NULL DEFAULT 1,
  deleted INTEGER NOT NULL DEFAULT 0, modified_at TEXT NOT NULL, modified_by TEXT NOT NULL);
CREATE TABLE configs (protocol TEXT PRIMARY KEY, data BLOB NOT NULL, modified_at TEXT NOT NULL, modified_by TEXT NOT NULL);
CREATE TABLE apps (id INTEGER PRIMARY KEY, data BLOB NOT NULL, version INTEGER NOT NULL DEFAULT 1, modified_at TEXT NOT NULL, modified_by TEXT NOT NULL);
CREATE TABLE keyseqs (id TEXT PRIMARY KEY, data BLOB NOT NULL, version INTEGER NOT NULL DEFAULT 1, modified_at TEXT NOT NULL, modified_by TEXT NOT NULL);
CREATE TABLE icons (id TEXT PRIMARY KEY, data BLOB NOT NULL, modified_at TEXT NOT NULL, modified_by TEXT NOT NULL);
CREATE TABLE audit (seq INTEGER PRIMARY KEY, ts TEXT NOT NULL, user_id TEXT NOT NULL, username TEXT NOT NULL, action TEXT NOT NULL,
  object_type TEXT NOT NULL, object_id TEXT NOT NULL, details BLOB NOT NULL, prev_hash BLOB NOT NULL, hash BLOB NOT NULL,
  sig BLOB NOT NULL, key_group TEXT);
CREATE TABLE group_access (folder_id TEXT NOT NULL, user_id TEXT NOT NULL, wrapped BLOB NOT NULL, can_edit INTEGER NOT NULL DEFAULT 0,
  granted_by TEXT NOT NULL, granted_at TEXT NOT NULL, PRIMARY KEY (folder_id, user_id));
"#;

/// Spalten, die nach dem ersten Stand von `SCHEMA` dazukamen, so wie `ALTER TABLE ADD COLUMN`
/// sie anhängt: in `SCHEMA` stehen sie jeweils am Ende ihrer Tabelle, damit eine nachgerüstete
/// Datei dasselbe Schema hat wie eine neue (der Server vergleicht es).
const LATE_COLUMNS: [(&str, &str, &str); 3] = [("folders", "recovery", "BLOB"), ("folders", "recovery_code", "BLOB"), ("folders", "escrow", "BLOB")];

/// Rüstet fehlende `LATE_COLUMNS` nach (Formatpflege, kein Inhalt, kein Protokolleintrag). Nur
/// wenn eine fehlt, wird geschrieben.
pub(super) fn add_late_columns(conn: &Connection) -> Result<(), Fault> {
    for (table, col, ty) in LATE_COLUMNS {
        let mut st = conn.prepare(&format!("PRAGMA table_info({table})")).map_err(sql_err)?;
        let names: Vec<String> = st.query_map([], |r| r.get(1)).map_err(sql_err)?.collect::<Result<_, _>>().map_err(sql_err)?;
        if !names.iter().any(|n| n == col) {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {ty}")).map_err(sql_err)?;
        }
    }
    Ok(())
}

/// Inhalt eines Ordners in der Datenbankdatei: ohne Aufklappzustand, der liegt lokal je Person.
pub(crate) fn folder_data(f: &crate::model::Folder) -> Vec<u8> {
    let mut f = f.clone();
    f.expanded = false;
    serde_json::to_vec(&f).unwrap_or_default()
}

/// Vertrauenswürdige Signierschlüssel je Konto, der jeweils neueste und wer diesen bestätigt hat
/// (`endorsed_by`, für `own_key` in personal.rs). Der erste Schlüssel ist der Anker. Ein eigener
/// neuer Schlüssel gilt nur, wenn ihn der eigene neueste bestätigt; einen fremden bestätigt ein
/// bereits vertrauter Schlüssel (Admin beim Anlegen oder Reset).
type KeyChain = (HashMap<String, Vec<Vec<u8>>>, HashMap<String, Vec<u8>>, HashMap<String, String>);

/// Gleiche Regeln in server/src/verify.rs (`compute_chain`), dort gleich halten.
pub(super) fn trusted_chain(conn: &Connection) -> Result<KeyChain, Fault> {
    let mut trusted: HashMap<String, Vec<Vec<u8>>> = HashMap::new();
    let mut latest: HashMap<String, Vec<u8>> = HashMap::new();
    let mut latest_by: HashMap<String, String> = HashMap::new();
    for (uid, pk, by) in trusted_keys(conn)? {
        trusted.entry(uid.clone()).or_default().push(pk.clone());
        latest.insert(uid.clone(), pk);
        latest_by.insert(uid, by);
    }
    Ok((trusted, latest, latest_by))
}

/// Die vertrauten Schlüssel aus `user_keys` in ihrer Reihenfolge: Konto, Schlüssel, bestätigt von.
fn trusted_keys(conn: &Connection) -> Result<Vec<(String, Vec<u8>, String)>, Fault> {
    let mut st = conn.prepare("SELECT user_id, pubkey, endorsed_by, endorsement FROM user_keys ORDER BY rowid").map_err(e)?;
    let keys: Vec<(String, Vec<u8>, String, Vec<u8>)> =
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(e)?.collect::<Result<_, _>>().map_err(e)?;
    let mut trusted: HashMap<String, Vec<Vec<u8>>> = HashMap::new();
    let mut latest: HashMap<String, Vec<u8>> = HashMap::new();
    let mut out = Vec::new();
    for (i, (uid, pk, by, endorsement)) in keys.into_iter().enumerate() {
        let msg = key_endorsement_msg(&uid, &pk);
        let ok = if i == 0 {
            by == uid && crypto::verify(&pk, &msg, &endorsement)
        } else if by == uid {
            latest.get(&uid).map(|k| crypto::verify(k, &msg, &endorsement)).unwrap_or(false)
        } else {
            trusted.get(&by).map(|list| list.iter().any(|k| crypto::verify(k, &msg, &endorsement))).unwrap_or(false)
        };
        if ok {
            trusted.entry(uid.clone()).or_default().push(pk.clone());
            latest.insert(uid.clone(), pk.clone());
            out.push((uid, pk, by));
        }
    }
    Ok(out)
}

/// Vertraute Signierschlüssel von `uid`, die das Konto selbst bestätigt hat, und nur die nach
/// seinem letzten fremd bestätigten (Anlegen oder Reset durch einen Administrator, der dieses
/// Kennwort kannte). Der letzte ist der neueste vertraute Schlüssel des Kontos; leer, solange der
/// neueste fremd bestätigt ist.
pub(super) fn self_endorsed_keys(conn: &Connection, uid: &str) -> Result<Vec<Vec<u8>>, Fault> {
    let mut own = Vec::new();
    for (u, pk, by) in trusted_keys(conn)? {
        if u != uid {
            continue;
        }
        if by == u {
            own.push(pk);
        } else {
            own.clear();
        }
    }
    Ok(own)
}

/// Was ein Konto mit seinem neuesten Signierschlüssel unterschreibt, damit niemand ihm einen
/// fremden öffentlichen X25519-Schlüssel unterschieben kann. Gleiche Formel in
/// server/src/verify.rs (`box_sig_msg`).
pub(super) fn box_sig_msg(user_id: &str, box_pub: &[u8]) -> Vec<u8> {
    crypto::sha256(&[b"rdpm-box", user_id.as_bytes(), box_pub])
}

/// Bestätigung eines Signierschlüssels. Gleiche Formel in server/src/verify.rs (`endorsement_msg`).
pub(super) fn key_endorsement_msg(user_id: &str, pubkey: &[u8]) -> Vec<u8> {
    crypto::sha256(&[b"rdpm-key", user_id.as_bytes(), pubkey])
}

pub(crate) fn user_state_tag(role: Role, state: AccountState) -> String {
    format!("[rolle={} aktiv={}]", role.code(), state.code())
}

/// Protokollaktionen, deren Text den Status-Tag (`user_state_tag`) des Kontos trägt. Das Aktivieren
/// des Superadmin legt sein Konto an (`superadmin.rs`).
const STATE_ACTIONS: &str = "'Benutzer angelegt', 'Benutzer geändert', 'Superadmin aktiviert'";

/// Frühere Datenbankschlüssel (meta 'old_keys', älteste zuerst), mit dem aktuellen Schlüssel
/// geöffnet. Leer, wenn die Zeile fehlt oder sich nicht öffnen lässt.
pub(super) fn read_old_keys(conn: &Connection, key: &SecretKey) -> Vec<SecretKey> {
    let hex: Option<String> = conn.query_row("SELECT value FROM meta WHERE key='old_keys'", [], |r| r.get(0)).optional().ok().flatten();
    let Some(plain) = hex.and_then(|h| from_hex(&h)).and_then(|b| crypto::open(key, &b, b"old_keys").ok()) else { return Vec::new() };
    plain.chunks_exact(32).filter_map(|c| <[u8; 32]>::try_from(c).ok()).map(SecretKey).collect()
}

/// Wie `read_old_keys`, aber streng: leer nur, wenn es die Zeile nicht gibt; jeder Lese-, Hex- oder
/// Öffnungsfehler ist ein Fehler. Für das Erneuern, das die Liste fortschreibt: eine still leere
/// Liste würde alle früheren Schlüssel für immer verlieren.
pub(super) fn read_old_keys_strict(conn: &Connection, key: &SecretKey) -> Result<Vec<SecretKey>, Fault> {
    let hex: Option<String> = conn.query_row("SELECT value FROM meta WHERE key='old_keys'", [], |r| r.get(0)).optional().map_err(sql_err)?;
    let Some(hex) = hex else { return Ok(Vec::new()) };
    let bad = || t("Die Liste der früheren Datenbankschlüssel ist beschädigt.", "The list of earlier database keys is damaged.").to_string();
    let plain = from_hex(&hex).and_then(|b| crypto::open(key, &b, b"old_keys").ok()).ok_or_else(bad)?;
    if plain.len() % 32 != 0 {
        return Err(bad().into());
    }
    Ok(plain.chunks_exact(32).filter_map(|c| <[u8; 32]>::try_from(c).ok()).map(SecretKey).collect())
}

/// Protokolltext öffnen: erst mit dem aktuellen Schlüssel, sonst mit jedem früheren (neueste
/// zuerst). Die Texte werden beim Erneuern des Datenbankschlüssels nicht umgeschrieben.
pub(super) fn open_audit_text(key: &SecretKey, olds: &[SecretKey], sealed: &[u8], seq: i64) -> Option<Vec<u8>> {
    let aad = format!("audit:{seq}");
    std::iter::once(key).chain(olds.iter().rev()).find_map(|k| crypto::open(k, sealed, aad.as_bytes()).ok())
}

/// Passen Rolle und Aktiv-Status von `me` zum signierten Protokoll? Sonst hat jemand die Datei
/// außerhalb des Programms geändert (etwa `users.role` mit einem SQLite-Browser angehoben), und
/// der Aufrufer meldet das Konto als Leser an.
///
/// Maßgeblich ist der neueste Eintrag aus `STATE_ACTIONS` für das Konto: Hash,
/// Verkettung mit dem Eintrag davor und Signatur (vertraute Schlüssel wie `verify_audit`) müssen
/// stimmen und sein Tag muss passen. Von dort bis zum Ende wird nur noch die Hash-Kette geprüft,
/// ohne Signaturen: wer einen späteren Eintrag ändert oder löscht (etwa die Herabstufung, damit
/// ein älterer Eintrag zählt), bricht sie. Kosten: ein SHA-256 je Eintrag ab dem Status-Eintrag
/// und eine Signaturprüfung, dazu die Schlüsselkette (`trusted_chain`). Nicht erkannt wird, wenn
/// die neuesten Einträge am Ende fehlen (ältere Kopie der Datei), und wer mit dem eigenen
/// Kontoschlüssel neue Einträge rechnet; der kann die Kennwörter ohnehin entschlüsseln.
fn role_is_signed(conn: &Connection, key: &SecretKey, olds: &[SecretKey], me: &Account) -> bool {
    signed_state_matches(conn, key, olds, me).unwrap_or(false)
}

pub(super) fn signed_state_matches(conn: &Connection, key: &SecretKey, olds: &[SecretKey], me: &Account) -> Result<bool, Fault> {
    let start: Option<i64> = conn
        .query_row(
            &format!("SELECT MAX(seq) FROM audit WHERE object_type='Benutzer' AND object_id=?1 AND action IN ({STATE_ACTIONS})"),
            params![me.id],
            |r| r.get(0),
        )
        .map_err(e)?;
    let Some(start) = start else { return Ok(false) };
    let mut prev: Vec<u8> = if start == 1 {
        vec![0u8; 32]
    } else {
        match conn.query_row("SELECT hash FROM audit WHERE seq=?1", params![start - 1], |r| r.get(0)).optional().map_err(e)? {
            Some(h) => h,
            None => return Ok(false),
        }
    };
    let mut st = conn
        .prepare("SELECT seq, ts, user_id, username, action, object_type, object_id, details, prev_hash, hash, sig FROM audit WHERE seq >= ?1 ORDER BY seq")
        .map_err(e)?;
    let mut rows = st.query(params![start]).map_err(e)?;
    let mut expected = start;
    while let Some(r) = rows.next().map_err(e)? {
        let seq: i64 = r.get(0).map_err(e)?;
        let (ts, uid, uname, action, otype, oid): (String, String, String, String, String, String) =
            (r.get(1).map_err(e)?, r.get(2).map_err(e)?, r.get(3).map_err(e)?, r.get(4).map_err(e)?, r.get(5).map_err(e)?, r.get(6).map_err(e)?);
        let sealed: Vec<u8> = r.get(7).map_err(e)?;
        let prev_hash: Vec<u8> = r.get(8).map_err(e)?;
        let hash: Vec<u8> = r.get(9).map_err(e)?;
        // Lücke (gelöschter Eintrag), falsche Verkettung oder veränderter Eintrag
        if seq != expected || prev_hash != prev || audit_hash(seq, &ts, &uid, &uname, &action, &otype, &oid, &sealed, &prev_hash) != hash {
            return Ok(false);
        }
        if seq == start {
            let sig: Vec<u8> = r.get(10).map_err(e)?;
            let (trusted, _, _) = trusted_chain(conn)?;
            if !trusted.get(&uid).is_some_and(|list| list.iter().any(|k| crypto::verify(k, &hash, &sig))) {
                return Ok(false);
            }
            let Some(details) = open_audit_text(key, olds, &sealed, seq) else { return Ok(false) };
            let details = String::from_utf8_lossy(&details);
            let tag = details.rfind("[rolle=").and_then(|p| details[p..].find(']').map(|q| &details[p..=p + q]));
            if tag != Some(user_state_tag(me.role, me.state).as_str()) {
                return Ok(false);
            }
        }
        expected = seq + 1;
        prev = hash;
    }
    Ok(true)
}

pub(super) struct NewUser {
    pub(super) salt: Vec<u8>,
    pub(super) wrapped_key: Vec<u8>,
    pub(super) wrapped_sign: Vec<u8>,
    pub(super) pubkey: Vec<u8>,
    pub(super) box_pub: Vec<u8>,
    pub(super) box_sig: Vec<u8>,
    pub(super) wrapped_box: Vec<u8>,
}

/// Verpackt die Schlüssel eines Kontos mit seinem Kennwort (und der Schlüsseldatei).
/// `keep_box` behält einen vorhandenen X25519-Schlüssel, sonst entsteht ein neuer. Liefert zuletzt
/// den Kontoschlüssel (KEK).
pub(super) fn wrap_for_user(
    db_key: &SecretKey,
    user_id: &str,
    password: &str,
    kdf: KdfParams,
    keep_box: Option<&SecretKey>,
    keyfile: Option<&[u8]>,
) -> Result<(NewUser, SigningKey, SecretKey, SecretKey), Fault> {
    let salt = crypto::random_bytes(16);
    let kek = kek_for(password, &salt, kdf, keyfile)?;
    let signer = crypto::new_signing_key();
    let boxkey = match keep_box {
        Some(k) => k.clone(),
        None => crypto::new_box_key().0,
    };
    let wrapped_key = crypto::seal(&kek, &db_key.0, format!("dbkey:{user_id}").as_bytes());
    let wrapped_sign = crypto::seal(&kek, &signer.to_bytes(), format!("sign:{user_id}").as_bytes());
    let wrapped_box = crypto::seal(&kek, &boxkey.0, format!("box:{user_id}").as_bytes());
    let box_pub = crypto::box_public(&boxkey);
    Ok((
        NewUser {
            salt,
            wrapped_key,
            wrapped_sign,
            pubkey: signer.verifying_key().to_bytes().to_vec(),
            box_sig: crypto::sign(&signer, &box_sig_msg(user_id, &box_pub)),
            box_pub,
            wrapped_box,
        },
        signer,
        boxkey,
        kek,
    ))
}

fn kdf_json(kdf: KdfParams) -> String {
    format!(r#"{{"alg":"argon2id","m":{},"t":{},"p":{}}}"#, kdf.mem_kib, kdf.iterations, kdf.parallelism)
}

pub(super) fn read_kdf(conn: &Connection) -> Result<KdfParams, Fault> {
    let s: String = conn.query_row("SELECT value FROM meta WHERE key='kdf'", [], |r| r.get(0)).map_err(e)?;
    parse_kdf(&s)
}

fn parse_kdf(s: &str) -> Result<KdfParams, Fault> {
    let v: serde_json::Value = serde_json::from_str(s).map_err(e)?;
    let (m, time, p) = (v["m"].as_u64().unwrap_or(65536), v["t"].as_u64().unwrap_or(3), v["p"].as_u64().unwrap_or(2));
    // Nach oben begrenzt (sonst legt eine präparierte Datei den PC lahm), nach unten auch
    // (sonst würden neue Kennwörter mit untergeschobenen schwachen Werten verpackt).
    if !(19 * 1024..=1024 * 1024).contains(&m) || !(2..=20).contains(&time) || !(1..=16).contains(&p) {
        return Err(Fault::new(
            Kind::Tampered,
            tf(
                "Ungewöhnliche Schlüssel-Parameter in der Datenbank (m={}, t={}, p={}). Aus Sicherheitsgründen nicht geöffnet.",
                "Unusual key parameters in the database (m={}, t={}, p={}). Not opened for security reasons.",
                &[&m.to_string(), &time.to_string(), &p.to_string()],
            ),
        ));
    }
    Ok(KdfParams { mem_kib: m as u32, iterations: time as u32, parallelism: p as u32 })
}

/// Hängt einen Protokolleintrag an. Muss innerhalb einer IMMEDIATE-Transaktion laufen,
/// damit zwei Programme nicht dieselbe Folgenummer vergeben. `details` wird mit `key` versiegelt,
/// `key_group` nennt dessen Ring (`{folder}#{index}`, ohne: Datenbankschlüssel); beides geht nicht
/// in den Hash ein.
#[allow(clippy::too_many_arguments)]
fn append_audit(
    conn: &Connection,
    key: &SecretKey,
    key_group: Option<&str>,
    signer: &SigningKey,
    me: &Account,
    action: &str,
    object_type: &str,
    object_id: &str,
    details: &str,
) -> Result<(), Fault> {
    let last: Option<(i64, Vec<u8>)> = conn
        .query_row("SELECT seq, hash FROM audit ORDER BY seq DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .map_err(e)?;
    let (seq, prev) = match last {
        Some((s, h)) => (s + 1, h),
        None => (1, vec![0u8; 32]),
    };
    let ts = now_string();
    let sealed = crypto::seal(key, details.as_bytes(), format!("audit:{seq}").as_bytes());
    let hash = audit_hash(seq, &ts, &me.id, &me.username, action, object_type, object_id, &sealed, &prev);
    let sig = crypto::sign(signer, &hash);
    conn.execute(
        "INSERT INTO audit (seq, ts, user_id, username, action, object_type, object_id, details, prev_hash, hash, sig, key_group)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![seq, ts, me.id, me.username, action, object_type, object_id, sealed, prev, hash, sig, key_group],
    )
    .map_err(e)?;
    Ok(())
}

/// Hash eines Protokolleintrags. Gleiche Formel in server/src/verify.rs (`audit_hash`), der
/// Server prüft damit jede hochgeladene Fassung.
#[allow(clippy::too_many_arguments)]
fn audit_hash(
    seq: i64,
    ts: &str,
    user_id: &str,
    username: &str,
    action: &str,
    object_type: &str,
    object_id: &str,
    sealed: &[u8],
    prev: &[u8],
) -> Vec<u8> {
    crypto::sha256(&[
        &seq.to_le_bytes(),
        ts.as_bytes(),
        user_id.as_bytes(),
        username.as_bytes(),
        action.as_bytes(),
        object_type.as_bytes(),
        object_id.as_bytes(),
        sealed,
        prev,
    ])
}

/// SQLite meldet eine von einem anderen Programm gehaltene Sperre.
fn is_locked(err: &rusqlite::Error) -> bool {
    matches!(err.sqlite_error_code(), Some(ErrorCode::DatabaseBusy) | Some(ErrorCode::DatabaseLocked))
}

/// SQLite-Fehler; eine Sperre durch ein anderes Programm ist `Unavailable`.
pub(crate) fn sql_err(err: rusqlite::Error) -> Fault {
    if is_locked(&err) {
        locked()
    } else {
        e(err)
    }
}

/// Was ein Schreibvorgang zum Protokollieren braucht.
pub struct AuditCtx<'a> {
    key: &'a SecretKey,
    signer: &'a SigningKey,
    me: &'a Account,
}

impl AuditCtx<'_> {
    /// Der Datenbankschlüssel, wie er unter der Schreibsperre gilt (nach dem Abgleich mit
    /// `meta.key_check`), für das Konto `user_id` mit dessen Kontoschlüssel `kek` verpackt. Wer ein
    /// Konto schreibt, verpackt damit statt des Schlüssels von vor der Sperre.
    pub(super) fn wrap_db_key(&self, kek: &SecretKey, user_id: &str) -> Vec<u8> {
        crypto::seal(kek, &self.key.0, format!("dbkey:{user_id}").as_bytes())
    }

    /// Protokolleintrag; der Text wird mit dem Datenbankschlüssel versiegelt (AAD `audit:{seq}`).
    pub fn audit(&self, tx: &Connection, action: &str, object_type: &str, object_id: &str, details: &str) -> Result<(), Fault> {
        append_audit(tx, self.key, None, self.signer, self.me, action, object_type, object_id, details)
    }

    /// Protokolleintrag zu einem Objekt in einem Scope: der Text wird mit dessen Schlüssel
    /// versiegelt, `label` (`{folder}#{index}`) landet in `audit.key_group`. Ohne `label` und mit
    /// dem Datenbankschlüssel wie `audit`.
    #[allow(clippy::too_many_arguments)]
    pub fn audit_in(
        &self,
        tx: &Connection,
        key: &SecretKey,
        label: Option<&str>,
        action: &str,
        object_type: &str,
        object_id: &str,
        details: &str,
    ) -> Result<(), Fault> {
        append_audit(tx, key, label, self.signer, self.me, action, object_type, object_id, details)
    }
}

/// Womit `open_as` anmeldet: Kennwort (und Schlüsseldatei) mit oder ohne OTP-Prüfung oder ein
/// gemerkter Kontoschlüssel.
enum Secret<'a> {
    Login(&'a Login),
    LoginWithoutOtp(&'a Login),
    Kek(&'a SecretKey),
}

/// Angemeldetes Konto, sein Signierschlüssel und womit sein Kennwort geprüft wird. Kann sich
/// ändern, wenn ein neuerer Stand übernommen wird (`replace_from`) oder das Konto seine Schlüssel
/// wechselt, deshalb hinter einer `RefCell`.
#[derive(Clone)]
struct Ident {
    me: Account,
    signer: SigningKey,
    /// Eigener X25519-Schlüssel (`wrapped_box`), öffnet die Ringe in `group_access`; `None`, wenn
    /// das Konto keinen lesbaren hat
    boxkey: Option<SecretKey>,
    kek_salt: Vec<u8>,
    kdf: KdfParams,
    /// Hash der Schlüsseldatei aus der Anmeldung oder dem letzten eigenen Wechsel, für die
    /// Wiederherstellung des persönlichen Bereichs; `None` ohne Schlüsseldatei und nach einer
    /// Anmeldung mit gemerktem Kontoschlüssel (dann ist er unbekannt)
    keyfile: Option<Vec<u8>>,
}

/// Schlüsselstand des angemeldeten Kontos (`key_snap`), um ihn nach einem gescheiterten Upload
/// zurückzuholen (`restore_keys`).
pub struct KeySnap(Ident);

pub struct DbFile {
    conn: Connection,
    path: PathBuf,
    /// Datenbankschlüssel; tauschbar, weil ihn ein Administrator erneuern kann (`rotate_db_key`)
    key: std::cell::RefCell<SecretKey>,
    /// Jeder Datenbankschlüssel, den diese Sitzung schon hatte (nur im Speicher). Damit passt auch
    /// ein zurückgespielter eigener älterer Stand (`replace_from`).
    seen_keys: std::cell::RefCell<Vec<SecretKey>>,
    ident: std::cell::RefCell<Ident>,
    /// Feste Kennung (meta 'db_id'), geprüft als UUID: dient als Dateiname der lokalen Datei
    db_id: String,
    /// Rolle oder Status des eigenen Kontos passten nicht zum signierten Protokoll
    /// (`role_is_signed`): angemeldet als Leser
    role_downgraded: std::cell::Cell<bool>,
    /// Eigene Ringe und Ordnerbaum (`rings.rs`), bei Bedarf neu gelesen
    pub(super) rings: std::cell::RefCell<crate::dbfile::rings::Rings>,
    /// Ein gemeinsamer Vorgang läuft (`begin_group`): `write` legt darin nur Sicherungspunkte an
    group: std::cell::Cell<bool>,
}

/// Ein Schreibschritt: eigene Transaktion oder, in einem gemeinsamen Vorgang, ein Sicherungspunkt.
/// Verworfen ohne `commit` nimmt er sich zurück.
struct Step<'a> {
    conn: &'a Connection,
    nested: bool,
    open: bool,
}

impl<'a> Step<'a> {
    fn begin(conn: &'a Connection, nested: bool) -> Result<Step<'a>, Fault> {
        conn.execute_batch(if nested { "SAVEPOINT rdpm_step" } else { "BEGIN IMMEDIATE" }).map_err(sql_err)?;
        Ok(Step { conn, nested, open: true })
    }

    fn commit(mut self) -> Result<(), Fault> {
        self.conn.execute_batch(if self.nested { "RELEASE rdpm_step" } else { "COMMIT" }).map_err(sql_err)?;
        self.open = false;
        Ok(())
    }
}

impl std::ops::Deref for Step<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.conn
    }
}

impl Drop for Step<'_> {
    fn drop(&mut self) {
        if self.open {
            let _ = self.conn.execute_batch(if self.nested { "ROLLBACK TO rdpm_step; RELEASE rdpm_step" } else { "ROLLBACK" });
        }
    }
}

/// Spalten eines Kontos für `account_row`; weitere Spalten einer Abfrage ab `ACCOUNT_LEN`.
pub(super) const ACCOUNT_COLS: &str = "id, username, display_name, role, active, must_change, uses_keyfile, otp_secret IS NOT NULL, required";
const ACCOUNT_LEN: usize = 9;

/// Konto aus einer Zeile, die mit `ACCOUNT_COLS` beginnt.
pub(super) fn account_row(r: &rusqlite::Row) -> rusqlite::Result<Account> {
    Ok(Account {
        id: r.get(0)?,
        username: r.get(1)?,
        display_name: r.get(2)?,
        role: Role::from_code(&r.get::<_, String>(3)?),
        state: AccountState::from_code(r.get(4)?),
        must_change: r.get::<_, i64>(5)? != 0,
        uses_keyfile: r.get::<_, i64>(6)? != 0,
        otp: r.get::<_, i64>(7)? != 0,
        required: Required::from_bits(r.get(8)?),
        box_ok: false,
        has_area: false,
    })
}

/// Kennung aus meta 'db_id'. Nur eine UUID wird angenommen, sonst könnte eine präparierte Datei
/// über den Namen der lokalen Datei (`local\<db_id>.db3`) einen fremden Pfad vorgeben.
pub(super) fn read_db_id(conn: &Connection) -> Result<String, Fault> {
    let id: Option<String> = conn.query_row("SELECT value FROM meta WHERE key='db_id'", [], |r| r.get(0)).optional().map_err(e)?;
    id.filter(|id| uuid::Uuid::parse_str(id).is_ok()).ok_or_else(|| {
        Fault::new(Kind::Tampered, t("Die Datenbank ist beschädigt oder manipuliert (Kennung ungültig).", "The database is damaged or has been tampered with (invalid identifier)."))
    })
}

impl DbFile {
    /// Legt eine neue Datenbankdatei an; das erste Konto ist Administrator.
    pub fn create(path: &Path, db_name: &str, username: &str, display: &str, login: &Login, kdf: KdfParams) -> Result<DbFile, Fault> {
        Self::create_kek(path, db_name, username, display, login, kdf).map(|(f, _)| f)
    }

    /// Wie `create`, gibt dazu den Kontoschlüssel (KEK) des ersten Kontos zurück, zum Merken auf
    /// diesem PC.
    pub fn create_kek(path: &Path, db_name: &str, username: &str, display: &str, login: &Login, kdf: KdfParams) -> Result<(DbFile, SecretKey), Fault> {
        if !path.exists() {
            return Self::create_new(path, db_name, username, display, login, kdf);
        }
        // Die vorhandene erst löschen, wenn die neue steht: scheitert das Anlegen, kommt sie zurück
        let failed = |err: std::io::Error| tf("Die Datei kann nicht ersetzt werden: {}", "The file cannot be replaced: {}", &[&err.to_string()]);
        let mut aside = path.as_os_str().to_owned();
        aside.push(format!(".vorher-{}", uuid::Uuid::new_v4()));
        let aside = PathBuf::from(aside);
        crate::winutil::replace_file(path, &aside).map_err(failed)?;
        match Self::create_new(path, db_name, username, display, login, kdf) {
            Ok(r) => {
                let _ = std::fs::remove_file(&aside);
                Ok(r)
            }
            Err(err) => {
                let _ = std::fs::remove_file(path);
                match crate::winutil::replace_file(&aside, path) {
                    Ok(()) => Err(err),
                    Err(back) => Err(format!("{err}\n\n{}", tf("Die bisherige Datei liegt jetzt unter {} ({}).", "The previous file is now at {} ({}).", &[&aside.display().to_string(), &back.to_string()])).into()),
                }
            }
        }
    }

    /// Kern von `create_kek`; unter `path` liegt noch nichts.
    fn create_new(path: &Path, db_name: &str, username: &str, display: &str, login: &Login, kdf: KdfParams) -> Result<(DbFile, SecretKey), Fault> {
        // Nie eine Datei anlegen, die sich mit diesen Werten nicht wieder öffnen ließe.
        let kdf = parse_kdf(&kdf_json(kdf))?;
        let conn = connect(path)?;
        tune(&conn)?;
        let db_key = SecretKey::random();
        let user_id = uuid::Uuid::new_v4().to_string();
        let keyfile = login.keyfile.as_deref();
        let (nu, signer, boxkey, kek) = wrap_for_user(&db_key, &user_id, &login.password, kdf, None, keyfile)?;
        let me = Account {
            id: user_id.clone(),
            username: username.to_string(),
            display_name: display.to_string(),
            role: Role::Admin,
            state: AccountState::Active,
            must_change: false,
            uses_keyfile: keyfile.is_some(),
            otp: false,
            required: Required::default(),
            box_ok: false,
            has_area: false,
        };
        let db_id = uuid::Uuid::new_v4().to_string();
        let ident =
            std::cell::RefCell::new(Ident { me, signer, boxkey: Some(boxkey), kek_salt: nu.salt.clone(), kdf, keyfile: keyfile.map(<[u8]>::to_vec) });
        let f = DbFile { conn, path: path.to_path_buf(), key: std::cell::RefCell::new(db_key.clone()), seen_keys: std::cell::RefCell::new(vec![db_key]), ident, db_id, role_downgraded: Default::default(), rings: Default::default(), group: Default::default() };
        let now = now_string();
        f.write(|tx, ctx| {
            tx.execute_batch(SCHEMA).map_err(e)?;
            for (k, v) in [
                ("format", FORMAT.to_string()),
                ("db_id", f.db_id.clone()),
                ("kdf", kdf_json(kdf)),
                ("created_at", now.clone()),
                ("key_check", key_check(&f.key())),
            ] {
                tx.execute("INSERT INTO meta (key, value) VALUES (?1, ?2)", params![k, v]).map_err(e)?;
            }
            tx.execute(
                "INSERT INTO users (id, username, display_name, role, active, must_change, salt, wrapped_key, wrapped_sign,
                                    box_pub, box_sig, wrapped_box, uses_keyfile, created_at)
                 VALUES (?1, ?2, ?3, ?4, 1, 0, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    user_id,
                    username,
                    display,
                    Role::Admin.code(),
                    nu.salt,
                    nu.wrapped_key,
                    nu.wrapped_sign,
                    nu.box_pub,
                    nu.box_sig,
                    nu.wrapped_box,
                    keyfile.is_some() as i64,
                    now
                ],
            )
            .map_err(e)?;
            // Erster Schlüssel der Datenbank: selbst bestätigt, Vertrauensanker.
            let endorsement = crypto::sign(&f.signer(), &key_endorsement_msg(&user_id, &nu.pubkey));
            tx.execute(
                "INSERT INTO user_keys (user_id, pubkey, endorsed_by, endorsement, created_at) VALUES (?1, ?2, ?1, ?3, ?4)",
                params![user_id, nu.pubkey, endorsement, now],
            )
            .map_err(e)?;
            // Wurzelordner wie bei `Db`; der Name der Datenbank steht nur in `meta.settings`.
            let root = crate::model::ROOT_FOLDER;
            let mut folder = crate::model::Folder::new(crate::model::ROOT_PARENT, crate::model::ROOT_NAME);
            folder.id = root.to_string();
            folder.icon = crate::icons::ICON_ROOT.to_string();
            let sealed = crypto::seal(&f.key(), &folder_data(&folder), format!("folder:{root}").as_bytes());
            tx.execute(
                "INSERT INTO folders (id, parent_id, sort, data, modified_at, modified_by) VALUES (?1, NULL, 0, ?2, ?3, ?4)",
                params![root, sealed, now, username],
            )
            .map_err(e)?;
            let settings = HashMap::from([("DatabaseName".to_string(), db_name.to_string())]);
            f.settings_set(tx, &settings)?;
            ctx.audit(tx, "Datenbank angelegt", "Datenbank", "", &format!("Name: {db_name}"))?;
            ctx.audit(
                tx,
                "Benutzer angelegt",
                "Benutzer",
                &user_id,
                &format!("{username} ({display}) {}", user_state_tag(Role::Admin, AccountState::Active)),
            )
        })?;
        Ok((f, kek))
    }

    /// Meldet ein Konto an. Schreibt nichts in die Datei. Gibt dazu den Kontoschlüssel (KEK) zurück,
    /// zum Merken auf diesem PC (`remember`). Hat das Konto OTP, gilt die Anmeldung nur mit
    /// richtigem Code (`login.otp`): ohne Code `NeedOtp`, falscher Code `BadOtp`.
    pub fn open(path: &Path, username: &str, login: &Login) -> Result<(DbFile, SecretKey), Fault> {
        Self::open_as(path, username, Secret::Login(login))
    }

    /// Wie `open`, aber ohne OTP: für die Cache-Kopie einer Server-Datenbank, wenn der Server
    /// nicht erreichbar ist (offline entfällt OTP).
    pub fn open_without_otp(path: &Path, username: &str, login: &Login) -> Result<(DbFile, SecretKey), Fault> {
        Self::open_as(path, username, Secret::LoginWithoutOtp(login))
    }

    /// Meldet ein Konto mit einem gemerkten Kontoschlüssel an, ohne Kennwort, Schlüsseldatei und
    /// OTP. Passt er nicht (Kennwort geändert, Datei ersetzt, Konto weg), `BadLogin`; jeder andere
    /// Fehler (Datei fehlt, gesperrt, beschädigt) sagt nichts über den Schlüssel.
    pub fn open_with_kek(path: &Path, username: &str, kek: &SecretKey) -> Result<DbFile, Fault> {
        Self::open_as(path, username, Secret::Kek(kek)).map(|(f, _)| f)
    }

    fn open_as(path: &Path, username: &str, secret: Secret) -> Result<(DbFile, SecretKey), Fault> {
        if !path.is_file() {
            return Err(missing());
        }
        let conn = connect(path)?;
        let format: Option<String> = conn
            .query_row("SELECT value FROM meta WHERE key='format'", [], |r| r.get(0))
            .optional()
            .map_err(|err| if is_locked(&err) { locked() } else { Fault::from(Kind::NotDb) })?;
        if format.as_deref() != Some(FORMAT) {
            return Err(Kind::NotDb.into());
        }
        tune(&conn)?;
        let db_id = read_db_id(&conn)?;
        let kdf = read_kdf(&conn)?;
        type Row = (Account, Vec<u8>, Vec<u8>, Vec<u8>, Option<Vec<u8>>, Option<Vec<u8>>);
        let row: Option<Row> = conn
            .query_row(
                &format!("SELECT {ACCOUNT_COLS}, salt, wrapped_key, wrapped_sign, otp_secret, wrapped_box FROM users WHERE username = ?1"),
                params![username],
                |r| {
                    Ok((
                        account_row(r)?,
                        r.get(ACCOUNT_LEN)?,
                        r.get(ACCOUNT_LEN + 1)?,
                        r.get(ACCOUNT_LEN + 2)?,
                        r.get(ACCOUNT_LEN + 3)?,
                        r.get(ACCOUNT_LEN + 4)?,
                    ))
                },
            )
            .optional()
            .map_err(e)?;
        let bad = || Fault::from(Kind::BadLogin);
        let Some((me, salt, wrapped_key, wrapped_sign, otp_secret, wrapped_box)) = row else { return Err(bad()) };
        let (kek, otp) = match secret {
            Secret::Kek(k) => (k.clone(), None),
            Secret::Login(login) => (login_kek(login, me.uses_keyfile, &salt, kdf)?, Some(login.otp.as_str())),
            Secret::LoginWithoutOtp(login) => (login_kek(login, me.uses_keyfile, &salt, kdf)?, None),
        };
        // Die Schlüsseldatei zählt nur, wenn das Konto sie benutzt; dann hat sie den KEK mit ergeben
        let keyfile = match secret {
            Secret::Login(l) | Secret::LoginWithoutOtp(l) if me.uses_keyfile => l.keyfile.clone(),
            _ => None,
        };
        // Nach dem Erneuern des Datenbankschlüssels ist `wrapped_key` eines gesperrten Kontos leer:
        // das Kennwort zeigt dann `wrapped_sign`, erst danach heißt es "gesperrt"
        let refusal = me.state.refusal();
        if let Some(why) = refusal.clone().filter(|_| wrapped_key.is_empty()) {
            crypto::open(&kek, &wrapped_sign, format!("sign:{}", me.id).as_bytes()).map_err(|_| bad())?;
            return Err(why.into());
        }
        let key_bytes = crypto::open(&kek, &wrapped_key, format!("dbkey:{}", me.id).as_bytes()).map_err(|_| bad())?;
        if let Some(why) = refusal {
            return Err(why.into());
        }
        let sign_bytes = crypto::open(&kek, &wrapped_sign, format!("sign:{}", me.id).as_bytes()).map_err(|_| bad())?;
        let wrapped = SecretKey(key_bytes.try_into().map_err(|_| bad())?);
        let signer = SigningKey::from_bytes(&sign_bytes.try_into().map_err(|_| bad())?);
        // Ohne lesbaren Box-Schlüssel bleibt die Anmeldung gültig, nur geschützte Ordner fehlen
        let boxkey = wrapped_box
            .and_then(|w| crypto::open(&kek, &w, format!("box:{}", me.id).as_bytes()).ok())
            .and_then(|b| <[u8; 32]>::try_from(b).ok())
            .map(SecretKey);
        // Der verpackte Schlüssel gilt, solange er zur Datei passt; hat ein Administrator den
        // Datenbankschlüssel erneuert, liegt der neue in `key_box` (nur im Speicher übernommen)
        let key = adopt_key(&conn, &me.id, &[wrapped], boxkey.as_ref())?;
        if let Some(code) = otp {
            check_otp(&me.id, otp_secret.as_deref(), &kek, code)?;
        }
        // Rolle nie höher als signiert: passt sie nicht zum Protokoll, als Leser
        let mut me = me;
        let downgraded = !role_is_signed(&conn, &key, &read_old_keys(&conn, &key), &me);
        if downgraded {
            me.role = Role::Reader;
        }
        // Erst nach der Anmeldung: eine Datei aus einer älteren Version bekommt neue Spalten. Ist sie
        // gerade gesperrt oder schreibgeschützt, bleibt sie, wie sie ist; wer die Spalte braucht,
        // rüstet sie unter der Schreibsperre noch einmal nach (`create_personal_area`)
        let _ = add_late_columns(&conn);
        let ident = std::cell::RefCell::new(Ident { me, signer, boxkey, kek_salt: salt, kdf, keyfile });
        let f = DbFile {
            conn,
            path: path.to_path_buf(),
            key: std::cell::RefCell::new(key.clone()),
            seen_keys: std::cell::RefCell::new(vec![key]),
            ident,
            db_id,
            role_downgraded: std::cell::Cell::new(downgraded),
            rings: Default::default(),
            group: Default::default(),
        };
        Ok((f, kek))
    }

    /// Passten Rolle oder Status des eigenen Kontos in der Datei nicht zum signierten Protokoll?
    /// Dann ist das Konto als Leser angemeldet: die Datei wurde außerhalb des Programms geändert.
    pub fn role_downgraded(&self) -> bool {
        self.role_downgraded.get()
    }

    /// Stimmen Kennwort und Schlüsseldatei für das angemeldete Konto? Fragt kein OTP (Sperrbildschirm).
    pub fn check_password(&self, login: &Login) -> bool {
        let id = self.ident.borrow();
        let Ok(kek) = login_kek(login, id.me.uses_keyfile, &id.kek_salt, id.kdf) else { return false };
        let wrapped: Option<Vec<u8>> = self
            .conn
            .query_row("SELECT wrapped_sign FROM users WHERE id=?1", params![id.me.id], |r| r.get(0))
            .optional()
            .ok()
            .flatten();
        wrapped.is_some_and(|w| crypto::open(&kek, &w, format!("sign:{}", id.me.id).as_bytes()).is_ok())
    }

    /// Feste Kennung der Datenbank (beim Öffnen als UUID geprüft).
    pub fn db_id(&self) -> String {
        self.db_id.clone()
    }

    /// Angemeldetes Konto (nach `replace_from` im neuen Stand).
    pub fn me(&self) -> Account {
        self.ident.borrow().me.clone()
    }

    /// Aktueller Datenbankschlüssel als Kopie. Nie einen Borrow über einen Schreibvorgang halten:
    /// `rotate_db_key` tauscht ihn.
    pub fn key(&self) -> SecretKey {
        self.key.borrow().clone()
    }

    /// Tauscht den Datenbankschlüssel im Speicher, erst nach dem Commit (`rotate_db_key`, `write_as`,
    /// `replace_from`).
    pub(super) fn set_key(&self, key: SecretKey) {
        {
            let mut seen = self.seen_keys.borrow_mut();
            for k in [self.key.borrow().clone(), key.clone()] {
                if !seen.iter().any(|s| s.0 == k.0) {
                    seen.push(k);
                }
            }
        }
        *self.key.borrow_mut() = key;
    }

    /// Frühere Datenbankschlüssel, älteste zuerst (meta 'old_keys'); leer, wenn es sie nicht gibt.
    pub(super) fn old_keys(&self) -> Vec<SecretKey> {
        read_old_keys(&self.conn, &self.key())
    }

    /// Eigener Box-Schlüssel, öffnet die Ringe (`reload_rings`).
    pub(super) fn boxkey(&self) -> Option<SecretKey> {
        self.ident.borrow().boxkey.clone()
    }
}

impl DbFile {
    /// Signierschlüssel des angemeldeten Kontos (Protokoll, Anmeldung am Server). Eine Kopie: er
    /// wechselt mit jedem eigenen Kennwort- oder Schlüsseldatei-Wechsel.
    pub fn signer(&self) -> SigningKey {
        self.ident.borrow().signer.clone()
    }

    /// Schlüsselstand des angemeldeten Kontos (Signier- und Box-Schlüssel, Konto, Salz), für
    /// `restore_keys`.
    pub fn key_snap(&self) -> KeySnap {
        KeySnap(self.ident.borrow().clone())
    }

    /// Holt einen Schlüsselstand aus `key_snap` zurück, wenn die Datei auf den Stand davor
    /// zurückgesetzt wurde (gescheiterter Upload nach einem Schlüsselwechsel).
    pub fn restore_keys(&self, s: KeySnap) {
        *self.ident.borrow_mut() = s.0;
        self.rings_dirty();
    }

    /// Nach dem eigenen Schlüsselwechsel (`rotate_own_key`, erst nach dem Commit): neuer
    /// Signier- und Box-Schlüssel und neues Salz, Pflichtwechsel und Schlüsseldatei wie geschrieben.
    pub(super) fn set_own_keys(&self, signer: SigningKey, boxkey: SecretKey, kek_salt: Vec<u8>, must_change: bool, keyfile: Option<&[u8]>) {
        let mut id = self.ident.borrow_mut();
        id.signer = signer;
        id.boxkey = Some(boxkey);
        id.kek_salt = kek_salt;
        id.me.must_change = must_change;
        id.me.uses_keyfile = keyfile.is_some();
        id.keyfile = keyfile.map(<[u8]>::to_vec);
    }

    /// Hash der eigenen Schlüsseldatei, wenn das Konto eine benutzt und sie in dieser Sitzung
    /// bekannt ist (nicht nach einer Anmeldung mit gemerktem Kontoschlüssel).
    pub(super) fn own_keyfile(&self) -> Option<Vec<u8>> {
        let id = self.ident.borrow();
        if id.me.uses_keyfile {
            id.keyfile.clone()
        } else {
            None
        }
    }

    /// Server-Datenbank: die Cache-Kopie öffnet mit dem Kontoschlüssel, den die Anmeldung am Server
    /// aus Kennwort und Schlüsseldatei gerechnet hat. Hat sie die Datei geöffnet, stimmt auch die
    /// Schlüsseldatei aus `login`: für die Wiederherstellung des persönlichen Bereichs merken.
    pub fn remember_login_keyfile(&self, login: &Login) {
        let mut id = self.ident.borrow_mut();
        id.keyfile = if id.me.uses_keyfile { login.keyfile.clone() } else { None };
    }

    /// Benutzt das Konto eine Schlüsseldatei, deren Hash in dieser Sitzung unbekannt ist
    /// (Anmeldung mit gemerktem Kontoschlüssel)? Dann ließe sich `recovery` nicht versiegeln.
    pub fn needs_keyfile_confirm(&self) -> bool {
        let id = self.ident.borrow();
        id.me.uses_keyfile && id.keyfile.is_none()
    }

    /// Prüft Kennwort und Schlüsseldatei gegen die Datei (wie ein eigener Wechsel) und merkt sich
    /// danach den Hash der Schlüsseldatei für diese Sitzung. Schreibt nichts in die Datei. Passt
    /// die Kombination nicht, die Meldung wie beim Kennwortwechsel.
    pub fn confirm_own_keyfile(&self, login: &Login) -> Result<(), Fault> {
        let (_, uses_keyfile) = self.own_kek(login)?;
        self.ident.borrow_mut().keyfile = if uses_keyfile { login.keyfile.clone() } else { None };
        Ok(())
    }

    /// Nach dem eigenen OTP-Wechsel (erst nach dem Commit): OTP an oder aus.
    pub(super) fn set_own_otp_flag(&self, otp: bool) {
        self.ident.borrow_mut().me.otp = otp;
    }

    /// Neuester Protokolleintrag (Folgenummer, Hash), für den Schutz vor Rückspielen.
    pub fn audit_head(&self) -> Option<(i64, Vec<u8>)> {
        self.conn
            .query_row("SELECT seq, hash FROM audit ORDER BY seq DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()
            .flatten()
    }

    /// Steht der Eintrag `seq` mit genau diesem Hash im Protokoll?
    pub fn audit_has(&self, seq: i64, hash: &[u8]) -> bool {
        self.conn
            .query_row("SELECT hash FROM audit WHERE seq=?1", params![seq], |r| r.get::<_, Vec<u8>>(0))
            .optional()
            .ok()
            .flatten()
            .is_some_and(|h| h == hash)
    }

    /// Übernimmt einen neueren Stand derselben Datenbank aus `src` in die offene Datei, ohne sie
    /// zu schließen (unter Windows lässt sich eine offene Datei nicht ersetzen). Vor dem Kopieren
    /// wird `src` geprüft wie beim Öffnen (Format, Kennung, eigenes Konto aktiv,
    /// Schlüsselprüfwert); scheitert das, bleibt die offene Datei, wie sie war. Danach wird die
    /// Datei noch einmal so geprüft; scheitert erst das, ist sie schon ersetzt. Zuletzt gelten
    /// Konto (Rolle, Anzeigename, aktiv) und Kennwortprüfung aus dem neuen Stand. Ob `src` neuer
    /// ist (Rückspiel), prüft der Aufrufer.
    pub fn replace_from(&self, src: &Path) -> Result<(), Fault> {
        if !src.is_file() {
            return Err(missing());
        }
        let from = Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(open_err)?;
        harden(&from)?;
        reject_foreign(&from)?;
        from.busy_timeout(Duration::from_secs(3)).map_err(e)?;
        self.same_db(&from)?;
        // `Backup` will das Ziel exklusiv (`&mut Connection`), `DbFile` gibt nur `&self` her. Also
        // schreibt eine zweite Verbindung die Seiten in dieselbe Datei; die offene sieht den neuen
        // Stand bei der nächsten Abfrage (SQLite erkennt die Änderung am Zähler im Dateikopf).
        let mut to = Connection::open(&self.path).map_err(open_err)?;
        harden(&to)?;
        to.busy_timeout(Duration::from_secs(3)).map_err(e)?;
        {
            // Alles in einem Schritt; hält ein anderes Programm die Datei, wartet `busy_timeout`
            let backup = rusqlite::backup::Backup::new(&from, &mut to).map_err(sql_err)?;
            if backup.step(-1).map_err(sql_err)? != rusqlite::backup::StepResult::Done {
                return Err(locked());
            }
        }
        drop(to);
        // Hat ein Administrator den Datenbankschlüssel erneuert, gilt ab jetzt der neue (oder bei einem
        // zurückgespielten eigenen Stand wieder der frühere)
        let key = self.same_db(&self.conn)?;
        if key.0 != self.key().0 {
            self.set_key(key);
        }
        // Auch ein übernommener Stand aus einer älteren Version (Server, Sicherung) bekommt die
        // neuen Spalten; hochgeladen werden sie erst mit der nächsten Änderung
        let _ = add_late_columns(&self.conn);
        self.reload_ident()
    }

    /// Liest Konto, Salz und Schlüssel-Parameter des angemeldeten Kontos neu aus der Datei. Signier-
    /// und Box-Schlüssel kann sie nicht liefern (dafür bräuchte es den Kontoschlüssel), sie bleiben.
    /// Die Rolle gilt wie beim Öffnen nur so hoch, wie das Protokoll sie signiert.
    pub(super) fn reload_ident(&self) -> Result<(), Fault> {
        let kdf = read_kdf(&self.conn)?;
        let id = self.ident.borrow().me.id.clone();
        let (mut me, kek_salt): (Account, Vec<u8>) = self
            .conn
            .query_row(&format!("SELECT {ACCOUNT_COLS}, salt FROM users WHERE id = ?1"), params![id], |r| Ok((account_row(r)?, r.get(ACCOUNT_LEN)?)))
            .map_err(sql_err)?;
        let downgraded = !role_is_signed(&self.conn, &self.key(), &self.old_keys(), &me);
        if downgraded {
            me.role = Role::Reader;
        }
        self.role_downgraded.set(downgraded);
        {
            let mut ident = self.ident.borrow_mut();
            // Neues Salz: das Konto hat anderswo Kennwort oder Schlüsseldatei gewechselt (oder ein
            // Administrator hat es zurückgesetzt), die gemerkte Schlüsseldatei gilt nicht mehr
            if ident.kek_salt != kek_salt {
                ident.keyfile = None;
            }
            ident.me = me;
            ident.kek_salt = kek_salt;
            ident.kdf = kdf;
        }
        self.rings_dirty();
        Ok(())
    }

    /// Ist `conn` dieselbe Datenbank wie die offene, mit dem eigenen Konto (aktiv) und einem
    /// Datenbankschlüssel, den diese Sitzung hat oder aus ihrer `key_box` holt? Liefert ihn.
    fn same_db(&self, conn: &Connection) -> Result<SecretKey, Fault> {
        let format: Option<String> =
            conn.query_row("SELECT value FROM meta WHERE key='format'", [], |r| r.get(0)).optional().map_err(|_| Fault::from(Kind::NotDb))?;
        if format.as_deref() != Some(FORMAT) {
            return Err(Kind::NotDb.into());
        }
        if read_db_id(conn)? != self.db_id {
            return Err(t("Die Datei ist eine andere Datenbank.", "The file is a different database.").into());
        }
        let active: Option<i64> =
            conn.query_row("SELECT active FROM users WHERE id=?1", params![self.ident.borrow().me.id], |r| r.get(0)).optional().map_err(sql_err)?;
        match active {
            None => return Err(t("Das eigene Konto fehlt in dieser Fassung der Datenbank.", "Your account is missing in this version of the database.").into()),
            Some(c) => {
                if let Some(why) = AccountState::from_code(c).refusal() {
                    return Err(why.into());
                }
            }
        }
        let mut candidates = vec![self.key()];
        candidates.extend(self.seen_keys.borrow().iter().rev().cloned());
        adopt_key(conn, &self.ident.borrow().me.id, &candidates, self.boxkey().as_ref())
    }
}

impl DbFile {
    #[cfg(test)]
    pub fn set_busy_timeout(&self, ms: u64) {
        self.conn.busy_timeout(Duration::from_millis(ms)).expect("busy_timeout");
    }

    /// Führt eine schreibende Änderung in einer IMMEDIATE-Transaktion aus. Bei einem Fehler
    /// wird alles zurückgerollt.
    pub fn write<T>(&self, f: impl FnOnce(&Connection, &AuditCtx) -> Result<T, Fault>) -> Result<T, Fault> {
        self.write_as(&self.signer(), f)
    }

    /// Wie `write`, das Protokoll unterschreibt aber `signer` (eigener Schlüsselwechsel: der
    /// neueste Schlüssel des Kontos laut Datei, nicht der vom Öffnen).
    pub(super) fn write_as<T>(&self, signer: &SigningKey, f: impl FnOnce(&Connection, &AuditCtx) -> Result<T, Fault>) -> Result<T, Fault> {
        let me = self.me();
        // Die Transaktion rollt beim Verwerfen zurück: bei Fehler, gescheitertem COMMIT und Panic.
        // In einem gemeinsamen Vorgang ist es ein Sicherungspunkt darin: ein Fehler nimmt nur diesen
        // Schritt zurück, über alles entscheidet `end_group`.
        let nested = self.group.get();
        let tx = Step::begin(&self.conn, nested)?;
        // Unter der Schreibsperre: hat inzwischen ein anderer Administrator den Datenbankschlüssel
        // erneuert, wird er übernommen, sonst schriebe diese Sitzung mit dem alten Schlüssel. Passt
        // keiner, wird nichts geschrieben. (Beim Anlegen der Datei gibt es `meta` noch nicht.)
        let stored: Option<String> = tx.query_row("SELECT value FROM meta WHERE key='key_check'", [], |r| r.get(0)).optional().ok().flatten();
        if stored.is_some_and(|c| c != key_check(&self.key())) {
            let mut candidates = vec![self.key()];
            candidates.extend(self.seen_keys.borrow().iter().rev().cloned());
            let adopted = adopt_key(&tx, &me.id, &candidates, self.boxkey().as_ref())?;
            self.set_key(adopted);
        }
        let key = self.key();
        let ctx = AuditCtx { key: &key, signer, me: &me };
        let out = f(&tx, &ctx);
        // Eigenes Schreiben ändert `data_version` nicht: Ringe und Baum beim nächsten Zugriff neu
        // lesen, auch nach dem Zurückrollen
        self.rings_dirty();
        let out = out?;
        tx.commit()?;
        Ok(out)
    }

    /// Beginnt einen gemeinsamen Vorgang: alles, was bis `end_group` geschrieben wird, gilt ganz oder
    /// gar nicht (Import, Ordner mit Inhalt löschen, Verbindung samt eigenen Zugangsdaten).
    pub fn begin_group(&self) -> Result<(), Fault> {
        if self.group.get() {
            return Err("begin_group: läuft schon".into());
        }
        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(sql_err)?;
        self.group.set(true);
        Ok(())
    }

    /// Schließt den gemeinsamen Vorgang ab, mit `commit = false` ist danach alles wie vorher.
    pub fn end_group(&self, commit: bool) -> Result<(), Fault> {
        if !self.group.replace(false) {
            return Ok(());
        }
        let res = if commit { self.conn.execute_batch("COMMIT").map_err(sql_err) } else { Ok(()) };
        if !commit || res.is_err() {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
        self.rings_dirty();
        res
    }

    /// Mehrere `write` als ein Vorgang, ganz oder gar nicht. Läuft schon ein gemeinsamer Vorgang,
    /// entscheidet dessen Ende.
    pub(super) fn together<T>(&self, f: impl FnOnce() -> Result<T, Fault>) -> Result<T, Fault> {
        if self.group.get() {
            return f();
        }
        self.begin_group()?;
        let out = f();
        let end = self.end_group(out.is_ok());
        let out = out?;
        end.map(|()| out)
    }

    /// Zähler, der sich ändert, wenn eine andere Verbindung in die Datei geschrieben hat (anderer PC,
    /// übernommener Server-Stand); eigene Änderungen zählen nicht.
    pub fn data_version(&self) -> Option<i64> {
        self.conn.query_row("PRAGMA data_version", [], |r| r.get(0)).ok()
    }

    /// Lesezugriff für `FileStore`. Geschrieben wird nur über `write`.
    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Konsistente Kopie der ganzen Datei nach `target` (`VACUUM INTO`), verschlüsselt wie das
    /// Quelle. Liest nur; `target` darf noch nicht bestehen.
    pub fn vacuum_into(&self, target: &Path) -> Result<(), Fault> {
        self.conn.execute("VACUUM INTO ?1", params![target.to_string_lossy()]).map(|_| ()).map_err(sql_err)
    }

    /// Datenbank-Einstellungen (meta 'settings', versiegelt mit AAD `settings`).
    pub fn settings_get(&self) -> HashMap<String, String> {
        let sealed: Option<String> =
            self.conn.query_row("SELECT value FROM meta WHERE key='settings'", [], |r| r.get(0)).optional().ok().flatten();
        sealed
            .and_then(|h| from_hex(&h))
            .and_then(|b| crypto::open(&self.key(), &b, b"settings").ok())
            .and_then(|p| serde_json::from_slice(&p).ok())
            .unwrap_or_default()
    }

    /// Schreibt die Datenbank-Einstellungen; nur innerhalb von `write`.
    pub fn settings_set(&self, tx: &Connection, s: &HashMap<String, String>) -> Result<(), Fault> {
        let sealed = to_hex(&crypto::seal(&self.key(), &serde_json::to_vec(s).map_err(e)?, b"settings"));
        tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('settings', ?1)", params![sealed]).map_err(e)?;
        Ok(())
    }

    /// Prüft das Protokoll: Verkettung (`prev_hash`), Hash jedes Eintrags und Signatur gegen die
    /// vertrauten Schlüssel des Kontos. Liefert die Zahl der Einträge.
    pub fn verify_audit(&self) -> Result<usize, Fault> {
        LogCopy::read(&self.conn)?.check()
    }
}

/// Eine Zeile des Protokolls, wie sie für die Prüfung gebraucht wird.
struct RawEntry {
    seq: i64,
    /// Zeit, Konto, Benutzername, Vorgang, Art, Objekt
    text: [String; 6],
    sealed: Vec<u8>,
    prev_hash: Vec<u8>,
    hash: Vec<u8>,
    sig: Vec<u8>,
}

/// Protokoll und vertraute Schlüssel aus einem Stand der Datei. Die Signaturen prüft erst
/// `check`: während des Lesens ist die Datei für alle anderen gesperrt.
pub(super) struct LogCopy {
    trusted: HashMap<String, Vec<Vec<u8>>>,
    rows: Vec<RawEntry>,
}

impl LogCopy {
    pub(super) fn read(conn: &Connection) -> Result<LogCopy, Fault> {
        let (trusted, _, _) = trusted_chain(conn)?;
        let mut st = conn
            .prepare("SELECT seq, ts, user_id, username, action, object_type, object_id, details, prev_hash, hash, sig FROM audit ORDER BY seq")
            .map_err(e)?;
        let rows = st
            .query_map([], |r| {
                Ok(RawEntry {
                    seq: r.get(0)?,
                    text: [r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?],
                    sealed: r.get(7)?,
                    prev_hash: r.get(8)?,
                    hash: r.get(9)?,
                    sig: r.get(10)?,
                })
            })
            .map_err(e)?
            .collect::<Result<_, _>>()
            .map_err(e)?;
        Ok(LogCopy { trusted, rows })
    }

    pub(super) fn check(&self) -> Result<usize, Fault> {
        let mut prev: &[u8] = &[0u8; 32];
        for r in &self.rows {
            let [ts, uid, uname, action, otype, oid] = &r.text;
            let computed = audit_hash(r.seq, ts, uid, uname, action, otype, oid, &r.sealed, &r.prev_hash);
            let sig_ok = self.trusted.get(uid).is_some_and(|list| list.iter().any(|k| crypto::verify(k, &r.hash, &r.sig)));
            if r.prev_hash != prev || computed != r.hash || !sig_ok {
                return Err(format!("Protokoll beschädigt ab Eintrag {}", r.seq).into());
            }
            prev = &r.hash;
        }
        Ok(self.rows.len())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::dbfile::crypto::{self, KdfParams};

    pub(crate) fn tmp_file() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("rdpm-dbfile-tests");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!("{}.rdpdb", uuid::Uuid::new_v4()))
    }

    /// Ersetzen: scheitert das Anlegen, liegt die bisherige Datei wieder da; klappt es, bleibt
    /// nichts von ihr übrig.
    #[test]
    fn failed_replace_keeps_old_file() {
        let p = tmp_file();
        std::fs::write(&p, b"bisher").unwrap();
        let login = Login { password: "pw".into(), keyfile: None, ..Default::default() };
        assert!(DbFile::create(&p, "X", "admin", "Admin", &login, KdfParams { iterations: 0, ..KdfParams::minimum() }).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"bisher");
        assert!(!left_aside(&p));
        drop(DbFile::create(&p, "X", "admin", "Admin", &login, KdfParams::minimum()).unwrap());
        assert!(is_db_file(&p) && !left_aside(&p));
        std::fs::remove_file(&p).unwrap();
    }

    fn left_aside(p: &Path) -> bool {
        let name = format!("{}.vorher-", p.file_name().unwrap().to_string_lossy());
        std::fs::read_dir(p.parent().unwrap()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(&name))
    }

    /// Dieselbe Art in beiden Sprachen, auf Englisch ohne deutschen Rest.
    #[test]
    fn faults_are_shown_in_english() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let odd = || parse_kdf(&kdf_json(KdfParams { iterations: 0, ..KdfParams::minimum() })).unwrap_err();
        let de = (Fault::from(Kind::BadLogin), missing(), odd());
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let en = (Fault::from(Kind::BadLogin), missing(), odd());
        crate::i18n::set_lang(crate::i18n::Lang::De);
        assert_eq!((&de.0.kind, &de.1.kind, &de.2.kind), (&en.0.kind, &en.1.kind, &en.2.kind));
        assert_eq!(en.0.text, "User name, password or key file is wrong.");
        assert_eq!(en.1.text, "The file does not exist.");
        assert_eq!(en.2.text, "Unusual key parameters in the database (m=19456, t=0, p=1). Not opened for security reasons.");
    }

    #[test]
    fn format_and_extension() {
        let p = tmp_file().with_extension(EXT);
        let f = DbFile::create(&p, "X", "admin", "Admin", &Login { password: "pw".into(), keyfile: None, ..Default::default() }, KdfParams::minimum()).unwrap();
        let format: String = f.conn.query_row("SELECT value FROM meta WHERE key='format'", [], |r| r.get(0)).unwrap();
        assert_eq!((format.as_str(), EXT), ("rdpm-1", "rdpdb"));
        drop(f);
        assert!(is_db_file(&p));
        // Eine Datei mit alter Kennung wird nicht geöffnet
        rusqlite::Connection::open(&p).unwrap().execute("UPDATE meta SET value='rdpm-team-1' WHERE key='format'", []).unwrap();
        assert!(DbFile::open(&p, "admin", &Login { password: "pw".into(), keyfile: None, ..Default::default() }).is_err());
    }

    #[test]
    fn create_then_open_with_password() {
        let p = tmp_file();
        let login = Login { password: "Kennwort-123".into(), keyfile: None, ..Default::default() };
        let f = DbFile::create(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        let id = f.db_id();
        drop(f);
        let (f, _) = DbFile::open(&p, "ADMIN", &login).unwrap(); // Kontoname ohne Groß/Klein
        assert_eq!(f.db_id(), id);
        assert_eq!(f.me().role, Role::Admin);
        assert_eq!(f.settings_get().get("DatabaseName").map(String::as_str), Some("IT"));
        assert_eq!(f.verify_audit().unwrap(), 2);
    }

    #[test]
    fn recognizes_db_file_without_writing() {
        let p = tmp_file();
        assert!(!is_db_file(&p), "fehlende Datei");
        DbFile::create(&p, "IT", "admin", "Admin", &Login { password: "pw".into(), keyfile: None, ..Default::default() }, KdfParams::minimum()).unwrap();
        let before = std::fs::read(&p).unwrap();
        assert!(is_db_file(&p));
        assert_eq!(std::fs::read(&p).unwrap(), before);
        let local = tmp_file().with_extension("db3");
        rusqlite::Connection::open(&local).unwrap().execute_batch("CREATE TABLE Folders(Id TEXT)").unwrap();
        assert!(!is_db_file(&local), "andere SQLite-Datei (altes Format)");
    }

    #[test]
    fn wrong_password_or_keyfile_same_message_and_no_write() {
        let p = tmp_file();
        let kf = crypto::sha256(&[b"rdpm-keyfile", b"inhalt"]);
        let good = Login { password: "pw-richtig".into(), keyfile: Some(kf.clone()), ..Default::default() };
        DbFile::create(&p, "IT", "admin", "Admin", &good, KdfParams::minimum()).unwrap();
        let before = std::fs::read(&p).unwrap();
        let msg = "Benutzername, Kennwort oder Schlüsseldatei ist falsch.";
        let wrong_pw = Login { password: "falsch".into(), keyfile: Some(kf.clone()), ..Default::default() };
        let wrong_kf = Login { password: "pw-richtig".into(), keyfile: Some(crypto::sha256(&[b"rdpm-keyfile", b"anders"])), ..Default::default() };
        assert_eq!(DbFile::open(&p, "admin", &wrong_pw).err().unwrap(), msg);
        assert_eq!(DbFile::open(&p, "admin", &wrong_kf).err().unwrap(), msg);
        assert_eq!(DbFile::open(&p, "niemand", &good).err().unwrap(), msg);
        assert_eq!(DbFile::open(&p, "admin", &Login { password: "pw-richtig".into(), keyfile: None, ..Default::default() }).err().unwrap(),
                   "Für dieses Konto ist zusätzlich die Schlüsseldatei nötig.");
        assert_eq!(std::fs::read(&p).unwrap(), before);
        assert!(DbFile::open(&p, "admin", &good).is_ok());
    }

    #[test]
    fn open_writes_nothing() {
        let p = tmp_file();
        let login = Login { password: "pw".into(), keyfile: None, ..Default::default() };
        DbFile::create(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        let before = std::fs::read(&p).unwrap();
        drop(DbFile::open(&p, "admin", &login).unwrap());
        assert_eq!(std::fs::read(&p).unwrap(), before);
    }

    #[test]
    fn rejects_tampered_files() {
        let login = Login { password: "pw".into(), keyfile: None, ..Default::default() };
        let p = tmp_file();
        DbFile::create(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        rusqlite::Connection::open(&p).unwrap().execute_batch("CREATE VIEW v AS SELECT 1").unwrap();
        assert!(DbFile::open(&p, "admin", &login).err().unwrap().contains("View"));
        let q = tmp_file();
        DbFile::create(&q, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        rusqlite::Connection::open(&q).unwrap()
            .execute("UPDATE meta SET value='{\"alg\":\"argon2id\",\"m\":99999999,\"t\":3,\"p\":2}' WHERE key='kdf'", []).unwrap();
        assert!(DbFile::open(&q, "admin", &login).err().unwrap().contains("Schlüssel-Parameter"));
        let r = tmp_file();
        rusqlite::Connection::open(&r).unwrap().execute_batch("CREATE TABLE Folders(Id TEXT)").unwrap(); // altes Format
        assert_eq!(DbFile::open(&r, "admin", &login).err().unwrap(), "Das ist keine Datenbank von Remoteject.");
    }

    #[test]
    fn rejects_invalid_db_id() {
        let login = Login { password: "pw".into(), keyfile: None, ..Default::default() };
        let p = tmp_file();
        let id = DbFile::create(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap().db_id();
        assert!(uuid::Uuid::parse_str(&id).is_ok());
        assert_eq!(DbFile::open(&p, "admin", &login).unwrap().0.db_id(), id, "gültige Datei öffnet weiter");
        rusqlite::Connection::open(&p).unwrap().execute("UPDATE meta SET value='..\\x' WHERE key='db_id'", []).unwrap();
        assert_eq!(
            DbFile::open(&p, "admin", &login).err().unwrap(),
            "Die Datenbank ist beschädigt oder manipuliert (Kennung ungültig)."
        );
        rusqlite::Connection::open(&p).unwrap().execute("DELETE FROM meta WHERE key='db_id'", []).unwrap();
        assert!(DbFile::open(&p, "admin", &login).err().unwrap().contains("Kennung ungültig"));
    }

    #[test]
    fn audit_detects_rewrite() {
        let p = tmp_file();
        let login = Login { password: "pw".into(), keyfile: None, ..Default::default() };
        DbFile::create(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        rusqlite::Connection::open(&p).unwrap().execute("UPDATE audit SET action='x' WHERE seq=2", []).unwrap();
        let (f, _) = DbFile::open(&p, "admin", &login).unwrap();
        assert!(f.verify_audit().err().unwrap().contains("2"));
    }

    #[test]
    fn panic_in_write_rolls_back() {
        let p = tmp_file();
        let login = Login { password: "pw".into(), keyfile: None, ..Default::default() };
        let f = DbFile::create(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = f.write(|tx, _| -> Result<(), Fault> {
                tx.execute("INSERT INTO meta (key, value) VALUES ('x', 'y')", []).map_err(e)?;
                panic!("Absturz im Schreibvorgang");
            });
        }));
        assert!(r.is_err());
        assert!(f.conn.is_autocommit());
        let x: Option<String> = f.conn.query_row("SELECT value FROM meta WHERE key='x'", [], |r| r.get(0)).optional().unwrap();
        assert!(x.is_none());
        f.write(|tx, ctx| ctx.audit(tx, "Test", "Test", "", "")).unwrap();
        assert_eq!(f.verify_audit().unwrap(), 3);
    }

    #[test]
    fn non_sqlite_file_is_not_db() {
        let p = tmp_file();
        std::fs::write(&p, "Das ist nur ein Text und keine SQLite-Datenbank. ".repeat(20)).unwrap();
        let login = Login { password: "pw".into(), keyfile: None, ..Default::default() };
        assert_eq!(DbFile::open(&p, "admin", &login).err().unwrap(), "Das ist keine Datenbank von Remoteject.");
    }

    /// Mit dem Kontoschlüssel aus `create_kek` oder `open` öffnet die Datei ohne Kennwort und ohne
    /// Schlüsseldatei; ein fremder Schlüssel ergibt `BadLogin`, ohne zu schreiben.
    #[test]
    fn open_with_kek_and_peek() {
        let p = tmp_file();
        let kf = crypto::sha256(&[b"rdpm-keyfile", b"inhalt"]);
        let login = Login { password: "pw".into(), keyfile: Some(kf), ..Default::default() };
        let (f, kek) = DbFile::create_kek(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        let id = f.db_id();
        drop(f);
        assert_eq!(peek_db_id(&p).unwrap(), id);
        let (_, kek2) = DbFile::open(&p, "admin", &login).unwrap();
        assert_eq!(kek.0, kek2.0, "derselbe Kontoschlüssel");
        let before = std::fs::read(&p).unwrap();
        let f = DbFile::open_with_kek(&p, "ADMIN", &kek).unwrap();
        assert_eq!((f.db_id(), f.me().username.as_str()), (id.clone(), "admin"));
        drop(f);
        assert_eq!(DbFile::open_with_kek(&p, "admin", &SecretKey::random()).err().unwrap(), Kind::BadLogin);
        assert_eq!(DbFile::open_with_kek(&p, "niemand", &kek).err().unwrap(), Kind::BadLogin);
        assert_eq!(std::fs::read(&p).unwrap(), before);
        let missing = tmp_file();
        assert_eq!(DbFile::open_with_kek(&missing, "admin", &kek).err().unwrap(), Kind::Unavailable);
        assert_eq!(peek_db_id(&missing).err().unwrap(), Kind::Unavailable);
        let other = tmp_file();
        std::fs::write(&other, "kein SQLite ".repeat(50)).unwrap();
        assert_eq!(peek_db_id(&other).err().unwrap(), Kind::NotDb);
    }

    #[test]
    fn refusals_are_recognized() {
        let login = Login { password: "pw".into(), keyfile: None, ..Default::default() };
        let p = tmp_file();
        DbFile::create(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        rusqlite::Connection::open(&p).unwrap().execute_batch("CREATE VIEW v AS SELECT 1").unwrap();
        assert_eq!(DbFile::open(&p, "admin", &login).err().unwrap(), Kind::Tampered);
        let q = tmp_file();
        DbFile::create(&q, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        rusqlite::Connection::open(&q).unwrap()
            .execute("UPDATE meta SET value='{\"alg\":\"argon2id\",\"m\":99999999,\"t\":3,\"p\":2}' WHERE key='kdf'", []).unwrap();
        assert_eq!(DbFile::open(&q, "admin", &login).err().unwrap(), Kind::Tampered);
        for k in [Kind::BadLogin, Kind::Blocked, Kind::Paused, Kind::KeyMismatch, Kind::Tampered] {
            assert!(k.is_refusal() && Fault::from(k).fatal);
        }
        for f in [Kind::NotDb.into(), locked(), missing(), Fault::from("disk I/O error")] {
            assert!(!f.kind.is_refusal() && !f.fatal, "{f}");
        }
        for x in [p, q] {
            let _ = std::fs::remove_file(x);
        }
    }

    #[test]
    fn keyfile_roundtrip() {
        let kp = tmp_file().with_extension("key");
        create_keyfile(&kp).unwrap();
        let h1 = keyfile_hash(&kp).unwrap();
        assert_eq!(h1, keyfile_hash(&kp).unwrap());
        std::fs::write(&kp, b"").unwrap();
        assert!(keyfile_hash(&kp).is_err());
    }

    /// Anmeldedaten eines Kontos, wie sie der Server unter `login-info` ausliefert.
    pub(crate) fn login_info(p: &Path, username: &str) -> LoginInfo {
        let conn = rusqlite::Connection::open(p).unwrap();
        let (user_id, salt, wrapped_sign, uses_keyfile) = conn
            .query_row("SELECT id, salt, wrapped_sign, uses_keyfile FROM users WHERE username=?1", [username], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0))
            })
            .unwrap();
        let kdf = conn.query_row("SELECT value FROM meta WHERE key='kdf'", [], |r| r.get(0)).unwrap();
        LoginInfo { user_id, salt, wrapped_sign, uses_keyfile, kdf }
    }

    /// Ohne Datei, nur aus den Anmeldedaten: derselbe Signierschlüssel und derselbe
    /// Kontoschlüssel wie beim Öffnen; Fehler mit denselben Texten.
    #[test]
    fn signer_for_matches_open() {
        let p = tmp_file();
        let kf = crypto::sha256(&[b"rdpm-keyfile", b"inhalt"]);
        let login = Login { password: "pw".into(), keyfile: Some(kf.clone()), ..Default::default() };
        let (f, kek) = DbFile::create_kek(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        let info = login_info(&p, "admin");
        let (signer, kek2) = signer_for(&info, &login).unwrap();
        assert_eq!(signer.verifying_key(), f.signer().verifying_key());
        assert_eq!(kek.0, kek2.0);
        assert_eq!(signer_with_kek(&info, &kek).unwrap().verifying_key(), signer.verifying_key());
        let wrong = Login { password: "falsch".into(), keyfile: Some(kf.clone()), ..Default::default() };
        assert_eq!(signer_for(&info, &wrong).err().unwrap(), Kind::BadLogin);
        assert_eq!(signer_for(&info, &Login { password: "pw".into(), keyfile: None, ..Default::default() }).err().unwrap(), Kind::NeedKeyfile);
        assert_eq!(signer_with_kek(&info, &SecretKey::random()).err().unwrap(), Kind::BadLogin);
        let nobody = LoginInfo { user_id: String::new(), ..info.clone() };
        assert_eq!(signer_for(&nobody, &login).err().unwrap(), Kind::BadLogin);
        drop(f);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn audit_head_and_has() {
        let p = tmp_file();
        let f = DbFile::create(&p, "IT", "admin", "Admin", &Login { password: "pw".into(), keyfile: None, ..Default::default() }, KdfParams::minimum()).unwrap();
        let (seq, hash) = f.audit_head().unwrap();
        assert_eq!(seq, 2);
        assert!(f.audit_has(seq, &hash));
        assert!(!f.audit_has(seq, &[0u8; 32]));
        assert!(!f.audit_has(seq + 1, &hash));
        f.write(|tx, ctx| ctx.audit(tx, "Test", "Test", "", "")).unwrap();
        assert_eq!(f.audit_head().unwrap().0, 3);
        assert!(f.audit_has(seq, &hash), "der alte Eintrag bleibt");
        drop(f);
        let _ = std::fs::remove_file(&p);
    }

    /// Neuer Stand derselben Datenbank in die offene Verbindung; eine fremde oder präparierte
    /// Datei wird abgelehnt und die offene bleibt, wie sie war.
    #[test]
    fn replace_from_takes_newer_copy_of_same_db() {
        let login = Login { password: "pw".into(), keyfile: None, ..Default::default() };
        let p = tmp_file();
        let (f, kek) = DbFile::create_kek(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        let q = tmp_file();
        f.vacuum_into(&q).unwrap();
        let g = DbFile::open_with_kek(&q, "admin", &kek).unwrap();
        g.write(|tx, ctx| ctx.audit(tx, "Anderswo", "Test", "", "")).unwrap();
        let head = g.audit_head();
        drop(g);
        f.replace_from(&q).unwrap();
        assert_eq!(f.audit_head(), head);
        assert_eq!(f.verify_audit().unwrap(), 3);
        // Die offene Verbindung schreibt danach normal weiter
        f.write(|tx, ctx| ctx.audit(tx, "Danach", "Test", "", "")).unwrap();
        assert_eq!(f.verify_audit().unwrap(), 4);
        let head = f.audit_head();

        let other = tmp_file();
        DbFile::create(&other, "Andere", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        let bad = |name: &str, sql: &str| {
            let x = tmp_file();
            f.vacuum_into(&x).unwrap();
            rusqlite::Connection::open(&x).unwrap().execute_batch(sql).unwrap();
            assert!(f.replace_from(&x).is_err(), "{name}");
            let _ = std::fs::remove_file(&x);
        };
        assert!(f.replace_from(&other).is_err(), "andere Datenbank");
        bad("Trigger", "CREATE TRIGGER t AFTER INSERT ON meta BEGIN SELECT 1; END;");
        bad("Prüfwert", "UPDATE meta SET value='00' WHERE key='key_check'");
        bad("Konto gesperrt", "UPDATE users SET active=0");
        bad("Konto pausiert", "UPDATE users SET active=2");
        bad("Konto weg", "DELETE FROM users");
        assert!(f.replace_from(&tmp_file()).is_err(), "fehlende Datei");
        assert_eq!(f.audit_head(), head, "die offene Datei ist unverändert");
        assert_eq!(f.verify_audit().unwrap(), 4);
        drop(f);
        assert_eq!(DbFile::open_with_kek(&p, "admin", &kek).unwrap().audit_head(), head);
        for x in [p, q, other] {
            let _ = std::fs::remove_file(x);
        }
    }

    /// Nach der Übernahme gelten Rolle, Anzeigename und Kennwort des neuen Stands (etwa auf einem
    /// anderen PC geändert), nicht die vom Öffnen.
    #[test]
    fn replace_from_rereads_account() {
        let login = Login { password: "pw".into(), keyfile: None, ..Default::default() };
        let p = tmp_file();
        let f = DbFile::create(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        let q = tmp_file();
        f.vacuum_into(&q).unwrap();
        // Rolle wie im Programm mit signiertem Protokolleintrag, der Rest direkt
        DbFile::open(&q, "admin", &login).unwrap().0.force_own_role(Role::Editor);
        let (nu, _, _, _) = wrap_for_user(&f.key(), &f.me().id, "neu", KdfParams::minimum(), None, None).unwrap();
        rusqlite::Connection::open(&q)
            .unwrap()
            .execute(
                "UPDATE users SET display_name='Neu', must_change=1, salt=?1, wrapped_key=?2, wrapped_sign=?3",
                params![nu.salt, nu.wrapped_key, nu.wrapped_sign],
            )
            .unwrap();
        f.replace_from(&q).unwrap();
        let me = f.me();
        assert_eq!((me.role, me.display_name.as_str(), me.must_change), (Role::Editor, "Neu", true));
        assert!(f.check_password(&Login { password: "neu".into(), keyfile: None, ..Default::default() }));
        assert!(!f.check_password(&login));
        assert!(!f.role_downgraded());
        // Ein Stand mit selbst angehobener Rolle: danach nur Leser
        let r = tmp_file();
        f.vacuum_into(&r).unwrap();
        rusqlite::Connection::open(&r).unwrap().execute("UPDATE users SET role='admin'", []).unwrap();
        f.replace_from(&r).unwrap();
        assert!(f.me().role == Role::Reader && f.role_downgraded());
        drop(f);
        for x in [p, q, r] {
            let _ = std::fs::remove_file(x);
        }
    }
}
