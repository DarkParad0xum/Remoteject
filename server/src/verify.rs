//! Prüft hochgeladene Datenbanken, bevor der Server sie annimmt.
//!
//! Der Server kann die Inhalte nicht entschlüsseln. Er sieht aber, welche Zeilen sich geändert
//! haben, wer der Absender ist und welche Rolle er hat. Daraus folgen die Regeln: Bearbeiter
//! ändern Ordner, Verbindungen, Zugangsdaten und Profile, in geschützten Ordnern nur mit "darf
//! ändern" (`group_access.can_edit`). Alles Übrige an Inhalten, Schutz und Freigaben sowie
//! Rollen und Konten nur Administratoren, Leser nichts außer der eigenen Kontozeile, dem
//! Neuverpacken der eigenen Freigaben und dem eigenen persönlichen Bereich. Das Protokoll wächst
//! nur, jede Änderung braucht einen signierten Eintrag des Absenders und jede geänderte Zeile
//! einen zu ihr oder einem Ordner darüber.
//! Persönliche Bereiche (Ordner mit `owner`) ändert nur ihr Besitzer, mit jeder Rolle, erst nach
//! dem eigenen Kennwortwechsel (`personal_rules`). Den Notfallschlüssel (`meta.escrow`) richtet ein
//! Administrator mit eigener Unterschrift ein (`escrow_change`), mit ihm übernimmt er den Bereich
//! eines gesperrten Kontos. Den Superadmin (`meta.superadmin`, unterschrieben mit der
//! Notfalldatei) ändert nur er selbst; andere Konten nur mit der Notfalldatei (`superadmin_change`).
//! Persönliche Einstellungen (`user_prefs`, etwa Favoriten) schreibt jedes Konto nur für sich,
//! unterschrieben mit dem eigenen neuesten Schlüssel und ohne Protokolleintrag (`prefs_rules`).
//!
//! Die Formeln stehen gespiegelt im Client und
//! müssen dort gleich bleiben: Schema (`SCHEMA`, `LATE_COLUMNS`), `audit_hash`, `key_endorsement_msg`,
//! `box_sig_msg` und die Schlüsselkette (`trusted_chain`) in src/dbfile/file.rs, `own_key_in` in
//! src/dbfile/personal.rs, `change_msg`, `admin_msg` und `meta.escrow` in src/dbfile/escrow.rs,
//! `meta.superadmin` (`auth_of`, `entry_msg`) in src/dbfile/superadmin.rs, `PREFS_TABLE`
//! (`LATE_TABLES`) und `prefs_msg` in src/dbfile/prefs.rs, `sha256` in src/dbfile/crypto.rs.
//! Client und Server teilen keinen Code.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use rusqlite::limits::Limit;
use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};

use crate::i18n::{self, t, tf};

pub type Res<T> = Result<T, String>;

pub type Row = HashMap<String, Value>;
type Table = HashMap<String, Row>;

/// Format der Datenbankdatei (`FORMAT` im Client)
const FORMAT: &str = "rdpm-1";

/// Alle Tabellen des Clients mit ihren Schlüsselspalten.
const TABLES: [(&str, &[&str]); 14] = [
    ("meta", &["key"]),
    ("users", &["id"]),
    ("user_keys", &["rowid"]),
    ("folders", &["id"]),
    ("connections", &["id"]),
    ("credentials", &["id"]),
    ("profiles", &["id"]),
    ("configs", &["protocol"]),
    ("apps", &["id"]),
    ("keyseqs", &["id"]),
    ("icons", &["id"]),
    ("audit", &["seq"]),
    ("group_access", &["folder_id", "user_id"]),
    ("user_prefs", &["user_id"]),
];

/// So viele Spalten hat jede Tabelle im Schema des Clients (`SCHEMA` und `PREFS_TABLE`).
const COLUMNS: [(&str, usize); 14] = [
    ("meta", 2),
    ("users", 19),
    ("user_keys", 6),
    ("folders", 13),
    ("connections", 7),
    ("credentials", 7),
    ("profiles", 7),
    ("configs", 4),
    ("apps", 5),
    ("keyseqs", 5),
    ("icons", 4),
    ("audit", 12),
    ("group_access", 6),
    ("user_prefs", 4),
];

/// So viele weitere darf eine Tabelle insgesamt bekommen, für ein Programm, das neuer ist als der Server.
/// Ohne Grenze füllte ein Leser jede Tabelle mit Spalten, bis die Datenbank nicht mehr aufging, und
/// weg bekommt sie danach niemand.
const SPARE_COLUMNS: usize = 4;

fn columns_allowed(table: &str) -> usize {
    COLUMNS.iter().find(|(t, _)| *t == table).map_or(0, |(_, n)| *n) + SPARE_COLUMNS
}

/// Spalten, die ein Client nachrüstet (`LATE_COLUMNS` in src/dbfile/file.rs), nur mit diesem Typ.
const LATE_COLUMNS: [(&str, &str, &str); 3] = [("folders", "recovery", "BLOB"), ("folders", "recovery_code", "BLOB"), ("folders", "escrow", "BLOB")];

/// Eigene Tabellen von SQLite, die eine Datenbank haben darf (Zähler und `ANALYZE`).
const SQLITE_TABLES: [&str; 3] = ["sqlite_sequence", "sqlite_stat1", "sqlite_stat4"];

/// Neue Signierschlüssel je Konto in einem Upload: ein Wechsel braucht einen.
const NEW_KEYS: usize = 5;
/// Neue Protokolleinträge in einem Upload. Jeden prüft der Server unter der gemeinsamen Sperre, ein
/// großer Import schreibt einige tausend.
const NEW_AUDIT: usize = 50_000;

/// So lange darf das Einlesen und Prüfen einer hochgeladenen Datei in SQLite dauern. Länger wartet auch
/// das Programm nicht auf die Antwort.
const CHECK_TIME: Duration = Duration::from_secs(60);

/// Inhalte der Datenbank: Administratoren ändern alle, Bearbeiter nur `EDITOR_CONTENT`.
const CONTENT: [&str; 9] = ["folders", "connections", "credentials", "profiles", "configs", "apps", "keyseqs", "icons", "group_access"];

/// Was ein Bearbeiter anlegen, ändern und löschen darf (bei Ordnern ohne `restricted`/`owner`).
const EDITOR_CONTENT: [&str; 4] = ["folders", "connections", "credentials", "profiles"];

/// Spaltendefinition aus `PRAGMA table_xinfo`: Name, Typ, NOT NULL, Standardwert, PK-Position, verborgen/berechnet.
type Column = (String, String, i64, String, i64, i64);

/// Tabellen, die ein Client erst nachträglich anlegt, so wie er sie anlegt. `user_prefs` legt
/// er erst mit der ersten eigenen Einstellung an (`PREFS_TABLE` in src/dbfile/prefs.rs).
const LATE_TABLES: [(&str, &str); 1] =
    [("user_prefs", "CREATE TABLE user_prefs (user_id TEXT PRIMARY KEY, data BLOB NOT NULL, sig BLOB NOT NULL, modified_at TEXT NOT NULL)")];

#[derive(Debug)]
pub struct Db {
    t: HashMap<String, Table>,
    cols: HashMap<String, Vec<Column>>,
    /// Die ersten 100 Bytes der Datei (`check_head`)
    head: [u8; 100],
    /// CREATE-Anweisung je Tabelle aus `sqlite_master`
    sql: HashMap<String, String>,
    /// Zähler von `user_keys` (AUTOINCREMENT) aus `sqlite_sequence`; `None`, wenn dort etwas anderes
    /// als höchstens eine ganze Zahl je Tabelle steht
    key_counter: Option<i64>,
    /// Kette der Signierschlüssel, einmal berechnet (jede Anfrage braucht sie).
    chain_cache: std::sync::OnceLock<Chain>,
    /// Ordnerbaum, Schutz und Freigaben, einmal berechnet
    tree_cache: std::sync::OnceLock<Tree>,
}

/// Ordnerbaum für die Rechte je Ordner. Alle IDs klein geschrieben: der Client vergleicht
/// Ordner- und Konto-IDs ohne Groß/Klein (`norm`, `COLLATE NOCASE`), eine anders geschriebene
/// ID meint für ihn denselben Ordner.
#[derive(Debug, Default)]
struct Tree {
    folders: HashSet<String>,
    parent: HashMap<String, String>,
    restricted: HashSet<String>,
    /// "darf ändern" je (Ordner, Konto)
    can_edit: HashMap<(String, String), bool>,
    children: HashMap<String, Vec<String>>,
    /// Zeilen je Ordner-ID, die sich nur in Groß/Klein unterscheiden (der Client sähe nur eine),
    /// nur IDs mit mehr als einer Zeile
    twins: HashMap<String, usize>,
    /// Besitzer je persönlichem Bereich (Ordner mit `owner`), die Konto-ID wie geschrieben: der
    /// Client vergleicht sie genau (`owner == Konto-ID`)
    owner: HashMap<String, String>,
    /// Persönlicher Bereich je Ordner, der in einem liegt (der Bereich selbst eingeschlossen)
    area: HashMap<String, String>,
    /// Erster geschützter Ordner aufwärts je Ordner (er selbst eingeschlossen)
    guard: HashMap<String, String>,
}

impl Tree {
    /// Je Ordner der erste Ordner aufwärts (er selbst eingeschlossen), für den `hit` gilt; ohne
    /// Treffer kein Eintrag. Ein Kreis endet beim ersten schon gesehenen Ordner. Was feststeht, gilt
    /// für den ganzen Weg dorthin: jeder Ordner wird nur einmal besucht, auch bei tausenden
    /// ineinander liegenden.
    fn nearest(&self, hit: impl Fn(&String) -> bool) -> HashMap<String, String> {
        let mut known: HashMap<&String, Option<&String>> = HashMap::new();
        for id in &self.folders {
            let (mut path, mut cur) = (Vec::new(), id);
            let found = loop {
                if let Some(a) = known.get(cur) {
                    break *a;
                }
                if hit(cur) {
                    known.insert(cur, Some(cur));
                    break Some(cur);
                }
                // Vorläufig: ein Kreis kommt hier wieder an und hat keinen Treffer
                known.insert(cur, None);
                path.push(cur);
                match self.parent.get(cur) {
                    Some(p) => cur = p,
                    None => break None,
                }
            };
            for x in path {
                known.insert(x, found);
            }
        }
        known.into_iter().filter_map(|(id, a)| Some((id.clone(), a?.clone()))).filter(|(id, _)| self.folders.contains(id)).collect()
    }

    /// Alle Ordner, in deren Teilbaum (sie selbst eingeschlossen) ein Ordner liegt, für den `hit`
    /// gilt. Auch hier wird jeder Ordner nur einmal besucht.
    fn holding(&self, hit: impl Fn(&String) -> bool) -> HashSet<&String> {
        let mut parents: HashMap<&String, Vec<&String>> = HashMap::new();
        for (p, list) in &self.children {
            for c in list {
                parents.entry(c).or_default().push(p);
            }
        }
        let mut out: HashSet<&String> = self.folders.iter().filter(|g| hit(g)).collect();
        let mut todo: Vec<&String> = out.iter().copied().collect();
        while let Some(g) = todo.pop() {
            for p in parents.get(g).into_iter().flatten() {
                if out.insert(p) {
                    todo.push(p);
                }
            }
        }
        out
    }
}

/// Vertraute Schlüssel je Konto, der neueste je Konto und wer diesen bestätigt hat.
type Chain = (HashMap<String, Vec<Vec<u8>>>, HashMap<String, Vec<u8>>, HashMap<String, String>);

/// Wie `crypto::sha256` im Client: jeder Teil mit vorangestellter Länge.
fn sha256(parts: &[&[u8]]) -> Vec<u8> {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p);
    }
    h.finalize().to_vec()
}

pub fn verify_sig(public: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let Ok(pk) = <[u8; 32]>::try_from(public) else { return false };
    let Ok(vk) = VerifyingKey::from_bytes(&pk) else { return false };
    let Ok(s) = <[u8; 64]>::try_from(sig) else { return false };
    vk.verify(msg, &Signature::from_bytes(&s)).is_ok()
}

/// Signatur eines Kontos über seinen öffentlichen X25519-Schlüssel (`box_sig_msg` im Client).
fn box_sig_msg(user_id: &str, box_pub: &[u8]) -> Vec<u8> {
    sha256(&[b"rdpm-box", user_id.as_bytes(), box_pub])
}

/// Bestätigung eines Signierschlüssels (`key_endorsement_msg` im Client).
fn endorsement_msg(user_id: &str, pubkey: &[u8]) -> Vec<u8> {
    sha256(&[b"rdpm-key", user_id.as_bytes(), pubkey])
}

/// Hex-Text in Bytes, streng: nur Hex-Ziffern, gerade Länge.
fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// Notfallschlüssel der Firma (`meta.escrow`, `write_stored` in src/dbfile/escrow.rs).
struct Escrow {
    boxk: Vec<u8>,
    sign: Vec<u8>,
    prev_sig: Vec<u8>,
    by: String,
    admin_sig: Vec<u8>,
}

/// `meta.escrow` gelesen; `None`, wenn ein Teil fehlt oder die Schlüssel nicht 32 Byte haben.
fn escrow_meta(json: &str) -> Option<Escrow> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let hex = |k: &str| -> Option<Vec<u8>> { v.get(k)?.as_str().and_then(unhex) };
    let key = |k: &str| hex(k).filter(|b| b.len() == 32);
    Some(Escrow { boxk: key("box")?, sign: key("sign")?, prev_sig: hex("prev_sig")?, by: v.get("by")?.as_str()?.to_string(), admin_sig: hex("admin_sig")? })
}

/// Anfang jeder Ablehnung einer Änderung. Daran erkennen Clients bis 1.6.6 sie.
pub fn rejected() -> &'static str {
    t("Vom Server abgelehnt", "Rejected by the server")
}

/// Änderung an `meta.escrow` von `oe` nach `ne` durch den Administrator `uid`, `trusted` die
/// vertrauten Schlüssel im neuen Stand. Jede Änderung (Einrichten, Wechseln, Neu bestätigen)
/// unterschreibt er selbst (`admin_sig`, `by`); ein neuer Schlüssel braucht dazu die Unterschrift
/// des bisherigen (`prev_sig`), entfernt wird er nie. Sonst trüge ein Administrator, oder wer die
/// Datei auf dem Server beschreibt, einen eigenen ein und läse künftig alle persönlichen Bereiche.
fn escrow_change(oe: &str, ne: &str, uid: &str, trusted: &HashMap<String, Vec<Vec<u8>>>) -> Res<()> {
    let deny = |why: &str| Err(format!("{}: {why}", rejected()));
    if ne.is_empty() {
        return deny(t("den Notfallschlüssel entfernt niemand, er lässt sich nur wechseln.", "nobody can remove the emergency key, it can only be changed."));
    }
    let Some(new) = escrow_meta(ne) else { return deny(t("der Notfallschlüssel ist unvollständig.", "the emergency key is incomplete.")) };
    let msg = sha256(&[b"rdpm-escrow-admin", &new.boxk, &new.sign, &new.prev_sig]);
    if new.by != uid || !trusted.get(uid).is_some_and(|l| l.iter().any(|k| verify_sig(k, &msg, &new.admin_sig))) {
        return deny(t(
            "den Notfallschlüssel unterschreibt der Administrator, der ihn einrichtet, wechselt oder bestätigt, selbst.",
            "the administrator who sets up, changes or confirms the emergency key signs it personally.",
        ));
    }
    if oe.is_empty() {
        return if new.prev_sig.is_empty() { Ok(()) } else { deny(t("beim ersten Einrichten des Notfallschlüssels gibt es keinen bisherigen.", "when the emergency key is set up for the first time, there is no previous one.")) };
    }
    match escrow_meta(oe) {
        // Neu bestätigt: nur die Unterschrift des Administrators ist neu
        Some(old) if old.boxk == new.boxk && old.sign == new.sign => {
            if old.prev_sig != new.prev_sig {
                return deny(t("beim Bestätigen bleibt der Notfallschlüssel, wie er ist.", "confirming leaves the emergency key as it is."));
            }
            Ok(())
        }
        old => {
            let change = sha256(&[b"rdpm-escrow", &new.boxk, &new.sign]);
            if !old.is_some_and(|old| verify_sig(&old.sign, &change, &new.prev_sig)) {
                return deny(t("den Notfallschlüssel wechselt nur, wer die bisherige Notfalldatei hat.", "only someone who has the previous emergency key file can change the emergency key."));
            }
            Ok(())
        }
    }
}

/// Superadmin, das Notfallkonto der Firma (`meta.superadmin`, src/dbfile/superadmin.rs).
struct Superadmin {
    id: String,
    gen: u64,
    auth: Vec<u8>,
    sig: Vec<u8>,
}

/// `meta.superadmin` gelesen; `None`, wenn ein Teil fehlt.
fn superadmin_meta(json: &str) -> Option<Superadmin> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let hex = |k: &str| -> Option<Vec<u8>> { v.get(k)?.as_str().and_then(unhex) };
    Some(Superadmin { id: v.get("id")?.as_str()?.to_string(), gen: v.get("gen")?.as_u64()?, auth: hex("auth")?, sig: hex("sig")? })
}

/// Bindet den Eintrag an die Anmeldedaten des Kontos (`auth_of` im Client).
fn superadmin_auth(salt: &[u8], wrapped_key: &[u8]) -> Vec<u8> {
    sha256(&[b"rdpm-superadmin-auth", salt, wrapped_key])
}

/// Änderung an `meta.superadmin` (ändern ohnehin nur Administratoren). Gültig ist der Eintrag mit
/// der Unterschrift des Notfall-Signierschlüssels aus `meta.escrow` (`Db::superadmin`), also nur
/// mit der Notfalldatei; ein gültiger bleibt gültig, entfernt wird er nie, `gen` sinkt nie und das
/// Konto bleibt dasselbe. Gleiche Generation heißt neu unterschrieben (Wechseln des
/// Notfallschlüssels), dabei bleibt `auth`. Aktivieren (das Konto ist neu) und neu einrichten
/// (höheres `gen`) brauchen ein Konto `superadmin`, aktiver Administrator mit Schlüsseldatei,
/// dessen neue Anmeldedaten zu `auth` passen. Liefert, ob der Upload ein bestehendes Konto neu
/// einrichtet: nur dann ändert ein anderes Konto dessen Zeile.
fn superadmin_change(o: &Db, n: &Db) -> Res<bool> {
    let deny = |why: &str| Err(format!("{}: {why}", rejected()));
    let (os, ns) = (o.meta("superadmin"), n.meta("superadmin"));
    if os == ns {
        if o.superadmin().is_some() && n.superadmin().is_none() {
            return deny(t(
                "der Superadmin-Eintrag bleibt gültig. Beim Wechseln des Notfallschlüssels wird er im selben Schritt neu unterschrieben.",
                "the superadmin entry stays valid. When the emergency key is changed, the entry is signed again in the same step.",
            ));
        }
        return Ok(false);
    }
    if ns.is_empty() {
        return deny(t("den Superadmin-Eintrag entfernt niemand.", "nobody can remove the superadmin entry."));
    }
    let Some(new) = n.superadmin() else {
        return deny(t("der Superadmin-Eintrag braucht die Unterschrift der aktuellen Notfalldatei.", "the superadmin entry needs the signature of the current emergency key file."));
    };
    let old = superadmin_meta(&os);
    let (old_id, old_gen) = old.as_ref().map(|e| (e.id.as_str(), e.gen)).unwrap_or(("", 0));
    if new.gen < old_gen {
        return deny(t("die Generation des Superadmin-Eintrags sinkt nie.", "the generation of the superadmin entry never goes down."));
    }
    if !old_id.is_empty() && new.id != old_id {
        return deny(t("der Superadmin-Eintrag bleibt beim selben Konto.", "the superadmin entry stays with the same account."));
    }
    if let Some(old) = old.as_ref().filter(|e| !e.id.is_empty() && e.gen == new.gen) {
        return if old.auth == new.auth { Ok(false) } else { deny(t("beim neu Unterschreiben bleiben die Anmeldedaten im Superadmin-Eintrag, wie sie sind.", "signing again leaves the sign-in data in the superadmin entry as it is.")) };
    }
    let fresh = o.user(&new.id).is_none();
    if old_id.is_empty() && !fresh {
        return deny(t("zum Superadmin wird ein neues Konto, kein vorhandenes.", "a new account becomes the superadmin, not an existing one."));
    }
    let Some(r) = n.user(&new.id) else { return deny(t("der Superadmin-Eintrag zeigt auf kein Konto.", "the superadmin entry does not point to an account.")) };
    let account = text(r.get("username")).eq_ignore_ascii_case("superadmin")
        && text(r.get("role")) == "admin"
        && int(r.get("active")) == ACTIVE
        && int(r.get("removed")) == 0
        && int(r.get("uses_keyfile")) != 0;
    if !account {
        return deny(t(
            "der Superadmin ist das Konto \"superadmin\", aktiver Administrator mit Schlüsseldatei.",
            "the superadmin is the account \"superadmin\", an active administrator with a key file.",
        ));
    }
    if superadmin_auth(&blob(r.get("salt")), &blob(r.get("wrapped_key"))) != new.auth {
        return deny(t("der Superadmin-Eintrag passt nicht zu den Anmeldedaten des Kontos.", "the superadmin entry does not match the sign-in data of the account."));
    }
    Ok(!fresh)
}

/// Text eines Werts (für Schlüssel und Vergleiche).
fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::Text(s)) => s.clone(),
        Some(Value::Integer(i)) => i.to_string(),
        Some(Value::Blob(b)) => b.iter().map(|x| format!("{x:02x}")).collect(),
        Some(Value::Real(r)) => r.to_string(),
        _ => String::new(),
    }
}

fn blob(v: Option<&Value>) -> Vec<u8> {
    match v {
        Some(Value::Blob(b)) => b.clone(),
        Some(Value::Text(s)) => s.as_bytes().to_vec(),
        _ => vec![],
    }
}

fn int(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Integer(i)) => *i,
        _ => 0,
    }
}

/// Status eines Kontos (`users.active`), gleiche Werte wie `AccountState` im Programm.
const BLOCKED: i64 = 0;
const ACTIVE: i64 = 1;
const PAUSED: i64 = 2;

/// Warum sich ein Konto nicht anmelden darf (`Db::refusal`)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Blocked,
    Paused,
}

impl Refusal {
    /// Kennung für den Client
    pub fn id(self) -> &'static str {
        match self {
            Refusal::Blocked => "blocked",
            Refusal::Paused => "paused",
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Refusal::Blocked => t("gesperrt", "blocked"),
            Refusal::Paused => t("pausiert", "paused"),
        }
    }
}

/// Stand des Zählers für `user_keys`, 0 ohne Eintrag.
fn key_counter(conn: &Connection) -> Option<i64> {
    let exists: bool = conn.query_row("SELECT count(*) > 0 FROM sqlite_master WHERE name = 'sqlite_sequence'", [], |r| r.get(0)).ok()?;
    if !exists {
        return Some(0);
    }
    let mut st = conn.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'user_keys'").ok()?;
    let all: Vec<Value> = st.query_map([], |r| r.get(0)).ok()?.collect::<Result<_, _>>().ok()?;
    match all.as_slice() {
        [] => Some(0),
        [Value::Integer(n)] => Some(*n),
        _ => None,
    }
}

impl Db {
    /// Hochgeladene Datei öffnen: wie `open`, danach prüft SQLite die Datei selbst. Ein Index, der
    /// nicht zur Tabelle passt, ließe den Client unter einer ID eine andere Zeile finden als der
    /// Server beim Durchlesen der Tabelle. Erst danach, weil `open` fremde Tabellen und Indizes ablehnt:
    /// bei einem Index auf einem Ausdruck rechnete SQLite ihn sonst für jede Zeile aus, beliebig teuer.
    pub fn open_upload(path: &Path) -> Res<Db> {
        Self::open_within(path, CHECK_TIME)
    }

    fn open_within(path: &Path, time: Duration) -> Res<Db> {
        let end = Instant::now() + time;
        let mut conn = Self::connect(path)?;
        conn.progress_handler(10_000, Some(move || Instant::now() >= end)).map_err(|e| e.to_string())?;
        let checked = Self::read(&conn, path).and_then(|db| {
            // Schreib- und Leseversion 1 schreibt jedes Programm. Eine höhere Schreibversion macht die Datei
            // für alle nur lesbar.
            if db.head[18..20] != [1, 1] {
                return Err(t("Der Dateikopf der Datenbank passt nicht (Schreibversion).", "The file header of the database does not match (write version).").into());
            }
            let found: String = conn.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0)).map_err(|e| tf("Keine lesbare Datenbank: {}", "Not a readable database: {}", &[&e.to_string()]))?;
            if found != "ok" {
                return Err(tf("Die Datenbank ist beschädigt: {}", "The database is damaged: {}", &[&found]));
            }
            Ok(db)
        });
        if checked.is_err() && Instant::now() >= end {
            return Err(t("Die Prüfung der Datenbank dauert zu lange.", "Checking the database takes too long.").into());
        }
        checked
    }

    fn connect(path: &Path) -> Res<Connection> {
        let unreadable = |e: String| tf("Keine lesbare Datenbank: {}", "Not a readable database: {}", &[&e]);
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| unreadable(e.to_string()))?;
        // Kein Wert ist größer als die Datei, in der er steht
        let size = std::fs::metadata(path).map_err(|e| unreadable(e.to_string()))?.len();
        conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, size.clamp(1 << 20, 1 << 30) as i32).map_err(|e| e.to_string())?;
        Ok(conn)
    }

    pub fn open(path: &Path) -> Res<Db> {
        Self::read(&Self::connect(path)?, path)
    }

    fn read(conn: &Connection, path: &Path) -> Res<Db> {
        let mut head = [0u8; 100];
        std::fs::File::open(path).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head)).map_err(|e| tf("Keine lesbare Datenbank: {}", "Not a readable database: {}", &[&e.to_string()]))?;
        let mut names: HashSet<String> = HashSet::new();
        let mut sql = HashMap::new();
        {
            let mut st = conn.prepare("SELECT name, sql FROM sqlite_master WHERE type='table' AND name NOT GLOB 'sqlite_*'").map_err(|e| e.to_string())?;
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))).map_err(|e| e.to_string())?;
            for r in rows {
                let (name, text) = r.map_err(|e| e.to_string())?;
                sql.insert(name.clone(), text.unwrap_or_default());
                names.insert(name);
            }
        }
        // Was SQLite selbst anlegt, prüft der Server nicht Zeile für Zeile: nur bekannte, gewöhnliche Tabellen
        {
            let mut st = conn.prepare("SELECT name, ifnull(rootpage, 0) > 0 FROM sqlite_master WHERE type='table' AND name GLOB 'sqlite_*'").map_err(|e| e.to_string())?;
            let list: Vec<(String, bool)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())?.collect::<Result<_, _>>().map_err(|e| e.to_string())?;
            if let Some((n, _)) = list.iter().find(|(n, stored)| !stored || !SQLITE_TABLES.contains(&n.as_str())) {
                return Err(tf("Unbekannte Tabelle \"{}\" in der Datenbank.", "Unknown table \"{}\" in the database.", &[n]));
            }
        }
        for n in &names {
            if !TABLES.iter().any(|(t, _)| t == n) {
                return Err(tf("Unbekannte Tabelle \"{}\" in der Datenbank.", "Unknown table \"{}\" in the database.", &[n]));
            }
        }
        // Außer den Tabellen selbst (und den Indizes, die SQLite für PRIMARY KEY und UNIQUE anlegt,
        // nur die haben keinen Text; `_` wäre in LIKE ein Platzhalter) darf nichts im Schema stehen. Ein Trigger liefe sonst später im Client eines Admins und
        // könnte dort etwa Rollen ändern, die der Admin dann gültig signiert hochlädt.
        {
            let mut st = conn
                .prepare("SELECT type, name FROM sqlite_master WHERE type <> 'table' AND NOT (type = 'index' AND name GLOB 'sqlite_autoindex_*' AND sql IS NULL)")
                .map_err(|e| e.to_string())?;
            let mut rows = st.query([]).map_err(|e| e.to_string())?;
            if let Some(r) = rows.next().map_err(|e| e.to_string())? {
                let (kind, name): (String, String) = (r.get(0).map_err(|e| e.to_string())?, r.get(1).map_err(|e| e.to_string())?);
                let kind = match kind.as_str() {
                    "trigger" => t("Trigger", "trigger"),
                    "view" => t("View", "view"),
                    "index" => t("Index", "index"),
                    _ => t("Schema-Objekt", "schema object"),
                };
                return Err(tf("Unerlaubter {} \"{}\" in der Datenbank.", "The database contains a {} that is not allowed: \"{}\".", &[kind, &name]));
            }
        }
        let mut cols = HashMap::new();
        for name in &names {
            let mut st = conn.prepare(&format!("PRAGMA table_xinfo({name})")).map_err(|e| e.to_string())?;
            let list: Vec<Column> = st
                .query_map([], |r| {
                    let dflt: Option<String> = r.get(4)?;
                    Ok((r.get(1)?, r.get(2)?, r.get(3)?, dflt.unwrap_or_default(), r.get(5)?, r.get(6)?))
                })
                .map_err(|e| e.to_string())?
                .collect::<Result<_, _>>()
                .map_err(|e| e.to_string())?;
            // Eine mehr als erlaubt liest er noch ein: `check_columns` nennt sie dann mit dem passenden Text
            if list.len() > columns_allowed(name) + 1 {
                return Err(tf("Zu viele Spalten in Tabelle \"{}\".", "Too many columns in table \"{}\".", &[name]));
            }
            if let Some(c) = list.iter().find(|c| c.5 != 0) {
                return Err(tf("Unerlaubte berechnete Spalte \"{}\" in Tabelle \"{}\".", "Computed column \"{}\" in table \"{}\" is not allowed.", &[&c.0, name]));
            }
            cols.insert(name.clone(), list);
        }
        // Vor dem Einlesen: Im Speicher kostet jede Zelle ein Vielfaches ihres Platzes in der
        // Datei, und leere oder vorbelegte Spalten kosten dort gar nichts. Ohne Grenze bläht eine
        // kleine Datei mit vielen Spalten den Server auf (die Prüfung läuft unter der globalen Sperre).
        // `NOT INDEXED`: sonst zählt SQLite über den kleinsten Index, und ein untergeschobener leerer meldete null Zeilen.
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let mut cells: u64 = 0;
        for name in &names {
            let rows: i64 = conn.query_row(&format!("SELECT count(*) FROM {name} NOT INDEXED"), [], |r| r.get(0)).map_err(|e| e.to_string())?;
            cells += rows.max(0) as u64 * (cols[name].len() as u64 + 1);
        }
        if cells > 1_000_000 + size / 16 {
            return Err(t("Die Datenbank hat zu viele Zeilen oder Spalten für ihre Dateigröße.", "The database has too many rows or columns for its file size.").into());
        }
        let mut t = HashMap::new();
        for (name, keys) in TABLES {
            let mut table = Table::new();
            if names.contains(name) {
                let sql = format!("SELECT rowid AS rowid, * FROM {name}");
                let mut st = conn.prepare(&sql).map_err(|e| e.to_string())?;
                let cols: Vec<String> = st.column_names().map(|s| s.to_string()).collect();
                let mut rows = st.query([]).map_err(|e| e.to_string())?;
                while let Some(r) = rows.next().map_err(|e| e.to_string())? {
                    let mut row = Row::new();
                    for (i, c) in cols.iter().enumerate() {
                        row.insert(c.clone(), r.get::<_, Value>(i).map_err(|e| e.to_string())?);
                    }
                    let key = keys.iter().map(|k| text(row.get(*k))).collect::<Vec<_>>().join("|");
                    if name != "user_keys" {
                        row.remove("rowid");
                    }
                    // Zwei Zeilen mit gleichem Schlüssel: der Server sähe nur eine, der Client beide.
                    if table.insert(key.clone(), row).is_some() {
                        return Err(tf("Schlüssel \"{}\" steht doppelt in Tabelle \"{}\".", "Key \"{}\" exists twice in table \"{}\".", &[&key, name]));
                    }
                }
            }
            t.insert(name.to_string(), table);
        }
        let key_counter = key_counter(conn);
        let db = Db { t, cols, head, sql, key_counter, chain_cache: std::sync::OnceLock::new(), tree_cache: std::sync::OnceLock::new() };
        if db.meta("format") != FORMAT {
            return Err(tf(
                "Unbekanntes Format der Datenbank (erwartet {}). Das ist keine Datenbank von Remoteject.",
                "Unknown database format (expected {}). This is not a Remoteject database.",
                &[FORMAT],
            ));
        }
        Ok(db)
    }

    fn table(&self, name: &str) -> &Table {
        &self.t[name]
    }

    pub fn meta(&self, key: &str) -> String {
        text(self.table("meta").get(key).and_then(|r| r.get("value")))
    }

    pub fn user(&self, id: &str) -> Option<&Row> {
        self.table("users").get(id)
    }

    /// Konto nach Namen, ohne Groß/Klein (wie `COLLATE NOCASE` im Client).
    pub fn user_by_name(&self, name: &str) -> Option<&Row> {
        self.table("users").values().find(|r| text(r.get("username")).eq_ignore_ascii_case(name))
    }

    pub fn role(&self, id: &str) -> String {
        self.user(id).map(|r| text(r.get("role"))).unwrap_or_default()
    }

    /// Ist der öffentliche X25519-Schlüssel des Kontos von dessen neuestem Signierschlüssel signiert?
    pub fn box_sig_ok(&self, id: &str, latest: &HashMap<String, Vec<u8>>) -> bool {
        let Some(r) = self.user(id) else { return false };
        let (pk, sig) = (blob(r.get("box_pub")), blob(r.get("box_sig")));
        !pk.is_empty() && latest.get(id).map(|k| verify_sig(k, &box_sig_msg(id, &pk), &sig)).unwrap_or(false)
    }

    /// Nicht gesperrt, also aktiv (1) oder pausiert (2): das Konto behält Schlüssel und Freigaben.
    /// Anmelden darf sich nur ein aktives, siehe `refusal`.
    pub fn keeps_access(&self, id: &str) -> bool {
        self.user(id).is_some_and(|r| int(r.get("active")) != 0)
    }

    /// Warum sich das Konto nicht anmelden darf, `None` bei einem aktiven.
    pub fn refusal(&self, id: &str) -> Option<Refusal> {
        match self.user(id).map(|r| int(r.get("active"))) {
            Some(ACTIVE) => None,
            Some(PAUSED) => Some(Refusal::Paused),
            _ => Some(Refusal::Blocked),
        }
    }

    /// Gültiger Superadmin-Eintrag: `sig` prüft mit `sign` aus `meta.escrow` über `db_id`, Konto,
    /// `gen` und `auth` (`entry_msg` im Client), unabhängig von der Bestätigung des
    /// Notfallschlüssels (`admin_sig`). Sonst `None`: dann ist das Konto nicht geschützt, wie im Client.
    fn superadmin(&self) -> Option<Superadmin> {
        let e = superadmin_meta(&self.meta("superadmin"))?;
        let esc = escrow_meta(&self.meta("escrow"))?;
        let msg = sha256(&[b"rdpm-superadmin", self.meta("db_id").as_bytes(), e.id.as_bytes(), &e.gen.to_le_bytes(), &e.auth]);
        (!e.id.is_empty() && e.gen > 0 && verify_sig(&esc.sign, &msg, &e.sig)).then_some(e)
    }

    /// Vertrauenswürdige Schlüssel je Benutzer (Kette ab dem ersten Schlüssel) und der jeweils neueste.
    pub fn trusted_keys(&self) -> (HashMap<String, Vec<Vec<u8>>>, HashMap<String, Vec<u8>>) {
        let (trusted, latest, _) = self.chain();
        (trusted.clone(), latest.clone())
    }

    fn chain(&self) -> &Chain {
        self.chain_cache.get_or_init(|| self.compute_chain())
    }

    /// Hat das Konto seinen neuesten vertrauten Signierschlüssel selbst bestätigt? Nach dem
    /// Anlegen und nach einem Reset hat das der Administrator getan (und kennt das Startkennwort),
    /// bis zum eigenen Kennwortwechsel. Das Gründungskonto bestätigt seinen ersten Schlüssel
    /// selbst, es gilt von Anfang an. Dazu muss der Pflichtwechsel erledigt sein (`must_change`
    /// 0): eine neue Schlüsseldatei davor bestätigt das Konto selbst, der Schlüssel hängt aber
    /// noch am Startkennwort. Wie `own_key_in` im Client (src/dbfile/personal.rs).
    pub fn own_key(&self, uid: &str) -> bool {
        self.user(uid).is_some_and(|r| int(r.get("must_change")) == 0) && self.chain().2.get(uid).is_some_and(|by| by == uid)
    }

    /// Wie `trusted_chain` im Client: Der erste Schlüssel ist der Anker. Ein eigener neuer
    /// Schlüssel gilt nur, wenn ihn der eigene neueste bestätigt; einen fremden bestätigt ein
    /// bereits vertrauter Schlüssel des Bestätigers (Admin beim Anlegen oder Reset).
    fn compute_chain(&self) -> Chain {
        let mut keys: Vec<&Row> = self.table("user_keys").values().collect();
        keys.sort_by_key(|r| int(r.get("rowid")));
        let mut trusted: HashMap<String, Vec<Vec<u8>>> = HashMap::new();
        let mut latest: HashMap<String, Vec<u8>> = HashMap::new();
        let mut latest_by: HashMap<String, String> = HashMap::new();
        for (i, r) in keys.iter().enumerate() {
            let uid = text(r.get("user_id"));
            let pk = blob(r.get("pubkey"));
            let by = text(r.get("endorsed_by"));
            let sig = blob(r.get("endorsement"));
            let msg = endorsement_msg(&uid, &pk);
            let ok = if i == 0 {
                by == uid && verify_sig(&pk, &msg, &sig)
            } else if by == uid {
                // Wer einen älteren eigenen Schlüssel kennt (etwa ein Admin das Startkennwort nach
                // einem Reset), kann nicht abzweigen.
                latest.get(&uid).map(|k| verify_sig(k, &msg, &sig)).unwrap_or(false)
            } else {
                trusted.get(&by).map(|l| l.iter().any(|k| verify_sig(k, &msg, &sig))).unwrap_or(false)
            };
            if ok {
                trusted.entry(uid.clone()).or_default().push(pk.clone());
                latest.insert(uid.clone(), pk);
                latest_by.insert(uid, by);
            }
        }
        (trusted, latest, latest_by)
    }

    fn tree(&self) -> &Tree {
        self.tree_cache.get_or_init(|| {
            let mut tree = Tree::default();
            for r in self.table("folders").values() {
                let id = text(r.get("id")).to_lowercase();
                if let Some(Value::Text(p)) = r.get("parent_id") {
                    tree.parent.insert(id.clone(), p.to_lowercase());
                    tree.children.entry(p.to_lowercase()).or_default().push(id.clone());
                }
                if int(r.get("restricted")) != 0 {
                    tree.restricted.insert(id.clone());
                }
                let owner = text(r.get("owner"));
                if !owner.is_empty() {
                    tree.owner.insert(id.clone(), owner);
                }
                if !tree.folders.insert(id.clone()) {
                    *tree.twins.entry(id).or_insert(1) += 1;
                }
            }
            // Bereich je Ordner: der erste Ordner mit Besitzer aufwärts
            tree.area = tree.nearest(|g| tree.owner.contains_key(g));
            tree.guard = tree.nearest(|g| tree.restricted.contains(g));
            for r in self.table("group_access").values() {
                let key = (text(r.get("folder_id")).to_lowercase(), text(r.get("user_id")).to_lowercase());
                tree.can_edit.insert(key, int(r.get("can_edit")) != 0);
            }
            tree
        })
    }

    fn has_folder(&self, id: &str) -> bool {
        self.tree().folders.contains(&id.to_lowercase())
    }

    /// Ordner ohne Elternordner (die Wurzel).
    fn is_root(&self, id: &str) -> bool {
        let tree = self.tree();
        let id = id.to_lowercase();
        tree.folders.contains(&id) && !tree.parent.contains_key(&id)
    }

    fn is_restricted(&self, id: &str) -> bool {
        self.tree().restricted.contains(&id.to_lowercase())
    }

    /// Persönlicher Bereich, in dem der Ordner liegt (er selbst eingeschlossen), klein geschrieben.
    fn area_of(&self, folder: &str) -> Option<&String> {
        self.tree().area.get(&folder.to_lowercase())
    }

    /// Besitzer des persönlichen Bereichs, in dem der Ordner liegt; `None` im Team.
    fn personal_owner(&self, folder: &str) -> Option<&String> {
        self.area_of(folder).and_then(|a| self.tree().owner.get(a))
    }

    /// Der Ordner selbst und alle Ordner darunter, klein geschrieben.
    fn subtree(&self, id: &str) -> Vec<String> {
        let tree = self.tree();
        let mut out = vec![id.to_lowercase()];
        let mut seen: HashSet<String> = out.iter().cloned().collect();
        let mut i = 0;
        while i < out.len() {
            for c in tree.children.get(&out[i]).into_iter().flatten() {
                if seen.insert(c.clone()) {
                    out.push(c.clone());
                }
            }
            i += 1;
        }
        out
    }

    /// Ordner, in deren Teilbaum ein geschützter Ordner liegt, für den `uid` keine Freigabe hat (den
    /// das Konto also nicht sieht).
    fn hiding(&self, uid: &str) -> HashSet<&String> {
        let (tree, uid) = (self.tree(), uid.to_lowercase());
        tree.holding(|g| tree.restricted.contains(g) && !tree.can_edit.contains_key(&(g.clone(), uid.clone())))
    }

    /// Der Ordner selbst und alle Ordner darüber bis zur Wurzel, klein geschrieben. Ein Kreis
    /// endet beim ersten schon gesehenen Ordner.
    fn ancestors(&self, id: &str) -> Vec<String> {
        let tree = self.tree();
        let mut out = vec![id.to_lowercase()];
        let mut seen: HashSet<&String> = HashSet::new();
        while let Some(p) = tree.parent.get(out.last().expect("nicht leer")) {
            if *p == out[0] || !seen.insert(p) {
                break;
            }
            out.push(p.clone());
        }
        out
    }

    /// Darf `uid` als Bearbeiter im Ordner `folder` ändern? Maßgeblich ist der erste geschützte
    /// Ordner aufwärts (der Ordner selbst eingeschlossen): dort braucht es "darf ändern". Ohne
    /// geschützten Ordner darüber ja.
    fn editor_may(&self, folder: &str, uid: &str) -> bool {
        let tree = self.tree();
        match tree.guard.get(&folder.to_lowercase()) {
            Some(g) => tree.can_edit.get(&(g.clone(), uid.to_lowercase())).copied().unwrap_or(false),
            None => true,
        }
    }
}

/// Tabellen-SQL zum Vergleichen: Leerraum zusammengefasst, an Klammern und Kommas entfernt.
fn norm_sql(s: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() && !matches!(c, '(' | ')' | ',') && !out.ends_with(['(', ',']) {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    out
}

/// Schlichte Spalte, wie sie eine Migration anhängt: Name, Typ, optional DEFAULT mit einer Zahl,
/// dazu NOT NULL. Nichts, was das Schreiben später einschränken könnte (CHECK, COLLATE, ...).
fn plain_column(def: &str) -> bool {
    let t: Vec<String> = def.split_whitespace().map(|s| s.to_ascii_uppercase()).collect();
    let name_ok = t.first().map(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).unwrap_or(false);
    let type_ok = t.get(1).map(|ty| matches!(ty.as_str(), "TEXT" | "BLOB" | "INTEGER")).unwrap_or(false);
    let number = |s: &str| {
        let d = s.strip_prefix('-').unwrap_or(s);
        !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())
    };
    let rest: Vec<&str> = t.iter().skip(2).map(|s| s.as_str()).collect();
    let rest_ok = match rest.as_slice() {
        // NOT NULL ohne DEFAULT ließe jede neue Zeile eines Programms scheitern, das die Spalte nicht kennt
        [] => true,
        ["DEFAULT", n] | ["NOT", "NULL", "DEFAULT", n] => number(n),
        _ => false,
    };
    name_ok && type_ok && rest_ok
}

/// Eine Spalte, die der Client nachrüstet, nur so, wie er sie braucht: er legt sie kein zweites Mal an.
fn late_type_ok(table: &str, def: &str) -> bool {
    let mut words = def.split_whitespace();
    let name = words.next().unwrap_or("");
    let rest = words.collect::<Vec<_>>().join(" ");
    LATE_COLUMNS.iter().find(|(t, c, _)| *t == table && c.eq_ignore_ascii_case(name)).is_none_or(|(_, c, kind)| name == *c && rest.eq_ignore_ascii_case(kind))
}

/// Dateikopf: was kein Programm ändert, bleibt. Reservierte Bytes je Seite (20), Vorgaben für
/// Cache und Encoding (48, 56), `user_version` (60), `application_id` (68) und ob sich die Datei
/// selbst verkleinert (52, 64).
fn check_head(o: &Db, n: &Db) -> Res<()> {
    let fixed = [20..21, 48..52, 56..60, 60..64, 64..68, 68..72];
    let vacuum = |d: &Db| d.head[52..56] != [0; 4];
    if fixed.into_iter().any(|r| o.head[r.clone()] != n.head[r]) || vacuum(o) != vacuum(n) {
        return Err(tf("{}: der Dateikopf der Datenbank wurde verändert.", "{}: the file header of the database was changed.", &[rejected()]));
    }
    Ok(())
}

/// Wie `audit_hash` im Client, ohne Domänentext.
fn audit_hash(r: &Row) -> Vec<u8> {
    sha256(&[
        &int(r.get("seq")).to_le_bytes(),
        text(r.get("ts")).as_bytes(),
        text(r.get("user_id")).as_bytes(),
        text(r.get("username")).as_bytes(),
        text(r.get("action")).as_bytes(),
        text(r.get("object_type")).as_bytes(),
        text(r.get("object_id")).as_bytes(),
        &blob(r.get("details")),
        &blob(r.get("prev_hash")),
    ])
}

struct Diff {
    added: Vec<String>,
    removed: Vec<String>,
    changed: Vec<String>,
}

impl Diff {
    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

fn diff(o: &Table, n: &Table) -> Diff {
    let mut d = Diff { added: vec![], removed: vec![], changed: vec![] };
    for (k, row) in n {
        match o.get(k) {
            None => d.added.push(k.clone()),
            Some(old) if !changed_cols(old, row).is_empty() => d.changed.push(k.clone()),
            _ => {}
        }
    }
    for k in o.keys() {
        if !n.contains_key(k) {
            d.removed.push(k.clone());
        }
    }
    d
}

fn changed_cols(o: &Row, n: &Row) -> Vec<String> {
    let mut cols: HashSet<&String> = o.keys().collect();
    cols.extend(n.keys());
    // Eine Spalte, die nur auf einer Seite existiert (neuere Programmversion), zählt mit
    // ihrem Standardwert (leer oder 0) nicht als Änderung.
    let default = |v: Option<&Value>| matches!(v, None | Some(Value::Null) | Some(Value::Integer(0)));
    cols.into_iter()
        .filter(|c| {
            let (a, b) = (o.get(*c), n.get(*c));
            if (a.is_none() || b.is_none()) && default(a) && default(b) {
                return false;
            }
            a.unwrap_or(&Value::Null) != b.unwrap_or(&Value::Null)
        })
        .cloned()
        .collect()
}

/// Prüft eine komplette Datenbank (beim Anlegen oder ersten Hochladen).
pub fn verify_full(n: &Db) -> Res<()> {
    let (trusted, _) = n.trusted_keys();
    let mut audit: Vec<&Row> = n.table("audit").values().collect();
    audit.sort_by_key(|r| int(r.get("seq")));
    let mut prev = vec![0u8; 32];
    for (i, r) in audit.iter().enumerate() {
        let seq = int(r.get("seq"));
        if seq != i as i64 + 1 {
            return Err(tf("Protokoll unvollständig: Eintrag {} fehlt.", "Changelog incomplete: entry {} is missing.", &[&(i + 1).to_string()]));
        }
        if blob(r.get("prev_hash")) != prev || audit_hash(r) != blob(r.get("hash")) {
            return Err(tf("Protokolleintrag {} ist verändert.", "Changelog entry {} has been altered.", &[&seq.to_string()]));
        }
        let uid = text(r.get("user_id"));
        let hash = blob(r.get("hash"));
        if !trusted.get(&uid).map(|l| l.iter().any(|k| verify_sig(k, &hash, &blob(r.get("sig"))))).unwrap_or(false) {
            return Err(tf("Protokolleintrag {} hat keine gültige Signatur.", "Changelog entry {} has no valid signature.", &[&seq.to_string()]));
        }
        prev = hash;
    }
    if !n.table("users").values().any(|r| text(r.get("role")) == "admin" && int(r.get("active")) == ACTIVE) {
        return Err(t("Die Datenbank hat keinen aktiven Administrator.", "The database has no active administrator.").into());
    }
    Ok(())
}

/// Für `remoteject-server --check`: Was bedeuten die Regeln für eine bestehende Datenbank? Liefert
/// die Probleme, die Anmeldung oder Hochladen verhindern (leer: alles in Ordnung).
pub fn rollout_report(db: &Db) -> Vec<String> {
    let (trusted, _) = db.trusted_keys();
    let name = |id: &str| db.user(id).map(|r| text(r.get("username"))).filter(|n| !n.is_empty()).unwrap_or_else(|| id.to_string());
    let mut problems = vec![];
    let mut keys: Vec<&Row> = db.table("user_keys").values().collect();
    keys.sort_by_key(|r| int(r.get("rowid")));
    // Der zuletzt eingetragene Schlüssel eines Kontos ist der, mit dem es sich anmeldet.
    let mut last: HashMap<String, (i64, Vec<u8>)> = HashMap::new();
    for r in &keys {
        last.insert(text(r.get("user_id")), (int(r.get("rowid")), blob(r.get("pubkey"))));
    }
    let mut ids: Vec<&String> = last.keys().collect();
    ids.sort();
    for uid in ids {
        let (rowid, pk) = &last[uid];
        if !trusted.get(uid).map(|l| l.contains(pk)).unwrap_or(false) {
            problems.push(tf(
                "Konto {}: der aktuelle Schlüssel (Nr. {}) ist nicht gültig bestätigt. Anmeldung am Server geht dann nicht, Abhilfe: Kennwort zurücksetzen.",
                "Account {}: the current key (no. {}) is not validly confirmed. Signing in to the server does not work then, remedy: reset the password.",
                &[&name(uid), &rowid.to_string()],
            ));
        }
    }
    // Persönlicher Bereich eines Kontos, dessen Schlüssel noch der Administrator bestätigt hat (ohne
    // offenen Pflichtwechsel): ändern lässt er sich erst nach einem eigenen Kennwortwechsel
    let mut owners: Vec<&String> = db.tree().owner.values().collect();
    owners.sort();
    owners.dedup();
    for w in owners {
        let must_change = db.user(w).is_some_and(|r| int(r.get("must_change")) != 0);
        if db.keeps_access(w) && !must_change && !db.own_key(w) {
            problems.push(tf(
                "Konto {}: Schlüssel noch vom Administrator bestätigt, den persönlichen Bereich erst nach einem eigenen Kennwortwechsel ändern.",
                "Account {}: key still confirmed by the administrator, the personal area can only be changed after the account has changed its own password.",
                &[&name(w)],
            ));
        }
    }
    if let Err(e) = verify_full(db) {
        problems.push(tf("Gesamtprüfung: {}", "Full check: {}", &[&e]));
    }
    problems
}

/// Spalten dürfen hinzukommen (Migration älterer Clients), bestehende aber weder
/// verschwinden noch ihren Typ, Standardwert oder Schlüssel ändern. Auch sonst bleibt die
/// Tabellen-Definition, wie sie war: Ein CHECK, COLLATE oder ON CONFLICT ließe sonst jedes
/// spätere Speichern scheitern oder Zeilen verschwinden, ohne dass sich eine Zeile ändert.
pub fn check_columns(o: &Db, n: &Db) -> Res<()> {
    for (table, old) in &o.cols {
        let new = n.cols.get(table).ok_or_else(|| tf("{}: Tabelle \"{}\" fehlt.", "{}: table \"{}\" is missing.", &[rejected(), table]))?;
        for c in old {
            if !new.contains(c) {
                return Err(tf(
                    "{}: Spalte \"{}\" in Tabelle \"{}\" wurde verändert oder entfernt.",
                    "{}: column \"{}\" in table \"{}\" was changed or removed.",
                    &[rejected(), &c.0, table],
                ));
            }
        }
    }
    let changed = |table: &str| {
        Err(tf(
            "{}: Tabelle \"{}\" wurde verändert (erlaubt sind nur neue, schlichte Spalten).",
            "{}: table \"{}\" was changed (only new, plain columns are allowed).",
            &[rejected(), table],
        ))
    };
    for (table, old_sql) in &o.sql {
        let (a, b) = (norm_sql(old_sql), norm_sql(n.sql.get(table).map(|s| s.as_str()).unwrap_or("")));
        if a == b {
            continue;
        }
        // ALTER TABLE ADD COLUMN hängt ", <Spalte>" vor der schließenden Klammer an
        let added = a.strip_suffix(')').and_then(|base| b.strip_prefix(base)).and_then(|r| r.strip_prefix(',')).and_then(|r| r.strip_suffix(')'));
        if !added.map(|cols| cols.split(',').all(|c| plain_column(c) && late_type_ok(table, c))).unwrap_or(false) {
            return changed(table);
        }
        if n.cols[table].len() > columns_allowed(table) {
            return Err(tf("{}: zu viele neue Spalten in Tabelle \"{}\".", "{}: too many new columns in table \"{}\".", &[rejected(), table]));
        }
    }
    for (table, new_sql) in &n.sql {
        if !o.sql.contains_key(table) && !LATE_TABLES.iter().any(|(t, s)| t == table && norm_sql(s) == norm_sql(new_sql)) {
            return changed(table);
        }
    }
    Ok(())
}

/// Hat sich zwischen `o` und `n` gar nichts geändert, weder Zeilen noch Tabellen-Definitionen?
/// (Freie Seiten in der Datei zählen nicht, die sieht nur, wer die Bytes vergleicht.)
pub fn unchanged(o: &Db, n: &Db) -> bool {
    let same_sql = o.sql.len() == n.sql.len() && o.sql.iter().all(|(t, s)| n.sql.get(t).map(|x| norm_sql(x) == norm_sql(s)).unwrap_or(false));
    same_sql && TABLES.iter().all(|(name, _)| diff(o.table(name), n.table(name)).is_empty())
}

/// Hat sich nur `user_prefs` geändert (Zeilen oder die neu angelegte Tabelle) und sonst nichts?
/// Dann legt der Server keine Vorversion an: Favoriten-Klicks verdrängten sonst die echten.
pub fn only_prefs_changed(o: &Db, n: &Db) -> bool {
    let rest = |db: &Db| -> HashMap<String, String> { db.sql.iter().filter(|(t, _)| t.as_str() != "user_prefs").map(|(t, s)| (t.clone(), norm_sql(s))).collect() };
    !unchanged(o, n) && rest(o) == rest(n) && TABLES.iter().filter(|(name, _)| *name != "user_prefs").all(|(name, _)| diff(o.table(name), n.table(name)).is_empty())
}

/// Zeilen der Inhalte, die in einem Ordner liegen, mit der Spalte, die ihn nennt (Ordner: sie selbst).
const PLACED: [(&str, &str); 4] = [("folders", ""), ("connections", "folder_id"), ("credentials", "scope"), ("profiles", "scope")];

/// Ordner, in dem die Zeile `id` der Tabelle `t` im Stand `db` liegt; `None`, wenn es sie dort nicht gibt.
fn place(db: &Db, t: &str, col: &str, id: &str) -> Option<String> {
    db.table(t).get(id).map(|r| if t == "folders" { id.to_string() } else { text(r.get(col)) })
}

/// Regeln für persönliche Bereiche (Ordner mit `owner`): Darin ändert
/// nur ihr Besitzer etwas, mit jeder Rolle und erst mit eigenem Schlüssel (`own_key` am Stand vor
/// dem Upload); kein Administrator, außer er verwirft den Bereich eines entfernten Kontos oder
/// übernimmt den eines gesperrten (Notfallschlüssel). Der
/// Bereich liegt geschützt direkt unter der Wurzel, nur sein Besitzer hat eine Freigabe, und keine
/// Zeile wechselt zwischen Team und Bereich. Liefert die Freigaben (`group_access`-Schlüssel) in
/// persönlichen Bereichen, die hier geprüft sind.
fn personal_rules<'a>(o: &Db, n: &Db, uid: &str, admin: bool, df: &Diff, part: impl Fn(&str) -> &'a Diff) -> Res<HashSet<String>> {
    let deny = |why: &str| Err(format!("{}: {why}", rejected()));
    let (of, nf) = (o.table("folders"), n.table("folders"));
    let (go, gn) = (o.table("group_access"), n.table("group_access"));
    let owner = |r: &Row| text(r.get("owner"));
    // Entfernt (oder in diesem Upload entfernt): nur dann verwirft ein Administrator den Bereich
    let removed_acct = |w: &str| n.user(w).is_some_and(|r| int(r.get("removed")) != 0);
    let mut touches_own = false;
    let null = |r: &Row, c: &str| matches!(r.get(c), None | Some(Value::Null));

    // Übernehmen (Notfallschlüssel): ein Administrator macht aus dem Bereich eines im alten Stand
    // gesperrten Kontos einen geschützten Team-Ordner, weiter direkt unter der Wurzel, ohne
    // Besitzer, Wiederherstellung und Notfallzugriff, freigegeben nur für Administratoren, darunter
    // er selbst. Lesen kann er ihn nur, wenn er den neuen Schlüssel mit der Notfalldatei verpacken
    // konnte. `taken`: die übernommenen Bereiche, klein geschrieben.
    let mut taken: HashSet<String> = HashSet::new();
    for id in &df.changed {
        let (or, nr) = (&of[id], &nf[id]);
        let w = owner(or);
        if !admin || w.is_empty() || !owner(nr).is_empty() || o.keeps_access(&w) {
            continue;
        }
        let parent = text(nr.get("parent_id"));
        let below: HashSet<String> = n.subtree(id).into_iter().collect();
        let grants: Vec<&Row> = gn.values().filter(|g| below.contains(&text(g.get("folder_id")).to_lowercase())).collect();
        let only_admins = grants.iter().all(|g| {
            let m = text(g.get("user_id"));
            !m.eq_ignore_ascii_case(&w) && n.role(&m) == "admin"
        });
        let mine = grants.iter().any(|g| text(g.get("folder_id")).eq_ignore_ascii_case(id) && text(g.get("user_id")) == uid);
        let cleared = ["recovery", "recovery_code", "escrow"].iter().all(|c| null(nr, c));
        if int(nr.get("restricted")) == 0 || !cleared || parent.is_empty() || !n.is_root(&parent) || !only_admins || !mine {
            return deny(t(
                "ein übernommener Bereich bleibt geschützt direkt unter der Wurzel, ohne Besitzer, Wiederherstellung und Notfallzugriff, freigegeben nur für Administratoren.",
                "an area that was taken over stays protected directly below the root, without owner, recovery and emergency access, shared only with administrators.",
            ));
        }
        taken.insert(id.to_lowercase());
    }
    // Zeile, die im alten Stand in einem übernommenen Bereich liegt und im neuen weiter darin
    let in_taken = |t: &str, col: &str, id: &str| {
        let area = place(o, t, col, id).and_then(|f| o.area_of(&f).cloned()).filter(|a| taken.contains(a));
        area.is_some_and(|a| place(n, t, col, id).is_some_and(|f| n.ancestors(&f).contains(&a)))
    };

    // Besitzer unveränderlich (außer beim Übernehmen), der Bereich selbst bleibt oben unter der
    // Wurzel und im Baum
    for id in &df.changed {
        let (or, nr) = (&of[id], &nf[id]);
        if owner(or) != owner(nr) && !taken.contains(&id.to_lowercase()) {
            return deny(t("der Besitzer eines persönlichen Bereichs lässt sich nicht ändern.", "the owner of a personal area cannot be changed."));
        }
        let parent = |r: &Row| text(r.get("parent_id")).to_lowercase();
        let moved = parent(or) != parent(nr) || int(or.get("sort")) != int(nr.get("sort")) || int(or.get("deleted")) != int(nr.get("deleted"));
        if !owner(or).is_empty() && moved {
            return deny(t(
                "der persönliche Bereich bleibt, wo er ist: oben unter der Wurzel, nicht im Papierkorb.",
                "the personal area stays where it is: at the top below the root, not in the recycle bin.",
            ));
        }
    }
    // Neu nur für sich selbst, geschützt, direkt unter der Wurzel, für den Besitzer freigegeben,
    // höchstens einer je Konto
    for id in df.added.iter().chain(&df.changed) {
        let r = &nf[id];
        let w = owner(r);
        if w.is_empty() {
            continue;
        }
        let added = !of.contains_key(id);
        if added && w != uid {
            return deny(t("einen persönlichen Bereich legt jedes Konto nur für sich selbst an.", "every account can only create a personal area for itself."));
        }
        let parent = text(r.get("parent_id"));
        let granted = gn.values().any(|g| text(g.get("folder_id")).eq_ignore_ascii_case(id) && text(g.get("user_id")) == w && int(g.get("can_edit")) != 0);
        if int(r.get("restricted")) == 0 || parent.is_empty() || !n.is_root(&parent) || !granted {
            return deny(t(
                "der persönliche Bereich ist immer geschützt, liegt direkt unter der Wurzel und ist für seinen Besitzer freigegeben.",
                "the personal area is always protected, located directly below the root and shared with its owner.",
            ));
        }
        if added && nf.values().filter(|r| owner(r) == w).count() > 1 {
            return deny(t("jedes Konto hat höchstens einen persönlichen Bereich.", "every account has at most one personal area."));
        }
    }

    // Jede Zeile in einem fremden Bereich (alter oder neuer Stand): niemand, auch kein
    // Administrator. Ausnahmen: ein Administrator entfernt den Bereich eines entfernten Kontos oder
    // versiegelt beim Übernehmen die Zeilen darin neu.
    for (t, col) in PLACED {
        let d = part(t);
        let removed: HashSet<&String> = d.removed.iter().collect();
        for id in d.added.iter().chain(&d.removed).chain(&d.changed) {
            let owners: Vec<&String> = [o, n].into_iter().filter_map(|db| place(db, t, col, id).and_then(|f| db.personal_owner(&f))).collect();
            touches_own |= owners.iter().any(|w| *w == uid);
            let foreign: Vec<&&String> = owners.iter().filter(|w| **w != uid).collect();
            if !foreign.is_empty() && !in_taken(t, col, id) && !(admin && removed.contains(id) && foreign.iter().all(|w| removed_acct(w))) {
                return deny(i18n::t("den persönlichen Bereich einer anderen Person darf niemand ändern.", "nobody may change the personal area of another person."));
            }
        }
    }
    // Keine Zeile wechselt zwischen Team und Bereich (oder zwischen Bereichen), auch nicht über einen
    // Ordner darüber: maßgeblich ist der Bereich jeder Zeile, die es vorher und nachher gibt
    for (t, col) in PLACED {
        for id in n.table(t).keys().filter(|k| o.table(t).contains_key(*k)) {
            let area = |db: &Db| place(db, t, col, id).and_then(|f| db.area_of(&f).cloned());
            match (area(o), area(n)) {
                (a, b) if a == b => {}
                _ if in_taken(t, col, id) => {}
                (_, Some(_)) => return deny(i18n::t("Team-Ordner und -Verbindungen lassen sich nicht in einen persönlichen Bereich verschieben.", "team folders and connections cannot be moved to a personal area.")),
                _ => return deny(i18n::t("aus einem persönlichen Bereich wird nicht verschoben, sondern kopiert.", "items are copied out of a personal area, not moved.")),
            }
        }
    }

    // Freigaben im Bereich: nur die des Besitzers, nur er legt sie an (selbst erteilt, "darf
    // ändern") oder verpackt sie neu (nur `wrapped`). Entfernt wird sie nur mit dem Bereich.
    // Ein Programm von vor den persönlichen Bereichen nimmt beim Sperren, Herabstufen oder
    // Zurücksetzen eines Kontos auch dessen Bereichsfreigabe mit: dann mit Hinweis auf das Update.
    let account_changed = |w: &str| matches!((o.user(w), n.user(w)), (Some(a), Some(b)) if !changed_cols(a, b).is_empty());
    let no_entry = |w: &str| {
        let why = t(
            "in den persönlichen Bereich einer anderen Person kommt niemand hinein, auch kein Administrator.",
            "nobody gets into the personal area of another person, not even an administrator.",
        );
        if account_changed(w) {
            tf("{} Bitte Remoteject aktualisieren.", "{} Please update Remoteject.", &[why])
        } else {
            why.to_string()
        }
    };
    let dg = part("group_access");
    let mut area_grants = HashSet::new();
    for k in dg.added.iter().chain(&dg.removed).chain(&dg.changed) {
        let row = gn.get(k).or_else(|| go.get(k));
        let folder = text(row.and_then(|r| r.get("folder_id")));
        let Some(w) = n.personal_owner(&folder).or_else(|| o.personal_owner(&folder)).cloned() else { continue };
        // Übernommener Bereich: die Freigaben darin sind oben geprüft
        if o.area_of(&folder).is_some_and(|a| taken.contains(a)) {
            continue;
        }
        if !gn.contains_key(k) {
            let discarded = (w == uid && !n.has_folder(&folder)) || (admin && removed_acct(&w));
            if !discarded {
                return if w == uid {
                    deny(t("die Freigabe des eigenen Bereichs bleibt, solange es ihn gibt.", "the access rights to your own area stay as long as the area exists."))
                } else {
                    deny(&no_entry(&w))
                };
            }
        } else {
            let r = &gn[k];
            if text(r.get("user_id")) != w {
                return deny(t("ein persönlicher Bereich gehört nur seinem Besitzer, Freigaben gibt es dort nicht.", "a personal area belongs only to its owner, it cannot be shared."));
            }
            if w != uid {
                return deny(&no_entry(&w));
            }
            let ok = int(r.get("can_edit")) != 0
                && match go.get(k) {
                    None => text(r.get("granted_by")) == uid,
                    Some(a) => changed_cols(a, r).iter().all(|c| c == "wrapped" || c == "can_edit"),
                };
            if !ok {
                return deny(t(
                    "an der Freigabe des eigenen Bereichs ändert sich nur der Schlüssel, \"darf ändern\" bleibt.",
                    "only the key changes in the access rights to your own area, \"may edit\" stays.",
                ));
            }
        }
        touches_own |= w == uid;
        area_grants.insert(k.clone());
    }

    // Wiederherstellung (Schlüsseldatei, Code) hinterlegt nur der Besitzer, an seinem Bereich.
    // Notfallzugriff (`escrow`) ebenso, und nur für den eingerichteten Notfallschlüssel: dessen
    // Box-Schlüssel vorn, dahinter mehr. Geleert wird beides nur beim Übernehmen oder mit dem
    // Bereich (Verwerfen).
    let escrow_box = escrow_meta(&n.meta("escrow")).map(|e| e.boxk);
    for id in df.added.iter().chain(&df.changed) {
        if taken.contains(&id.to_lowercase()) {
            continue;
        }
        let nr = &nf[id];
        let changed = |cols: &[&str]| match of.get(id) {
            Some(or) => changed_cols(or, nr).iter().any(|c| cols.contains(&c.as_str())),
            None => cols.iter().any(|c| !null(nr, c)),
        };
        if changed(&["recovery", "recovery_code"]) && owner(nr) != uid {
            return deny(t("die Wiederherstellung eines persönlichen Bereichs hinterlegt nur sein Besitzer.", "only the owner of a personal area can store its recovery data."));
        }
        let for_escrow = |b: &[u8]| b.len() > 32 && escrow_box.as_deref().is_some_and(|k| b[..32] == *k);
        if changed(&["escrow"]) && !(owner(nr) == uid && matches!(nr.get("escrow"), Some(Value::Blob(b)) if for_escrow(b))) {
            return deny(t(
                "den Notfallzugriff hinterlegt nur der Besitzer an seinem Bereich, für den eingerichteten Notfallschlüssel.",
                "only the owner can store the emergency access in their area, for the emergency key that is set up.",
            ));
        }
    }

    // Den eigenen Bereich erst mit eigenem Schlüssel: nach Anlegen oder Reset kennt der
    // Administrator das Startkennwort. Maßgeblich ist der Stand vor dem Upload.
    if touches_own && !o.own_key(uid) {
        return deny(t("den persönlichen Bereich erst nach dem eigenen Kennwortwechsel ändern.", "the personal area can only be changed after you have changed your own password."));
    }
    Ok(area_grants)
}

/// Persönliche Einstellungen (`user_prefs`, eine Zeile je Konto): anlegen, ändern und löschen
/// darf jedes Konto nur seine eigene Zeile, mit jeder Rolle, auch kein Administrator eine fremde,
/// und erst nach dem eigenen Pflichtwechsel (am Stand vor dem Upload; bis dahin kennt der
/// Administrator das Startkennwort). Neue und geänderte Zeilen unterschreibt der neueste
/// vertraute Schlüssel des Kontos über `db_id`, Konto und `data` (`prefs_msg` im Client). Einen
/// Protokolleintrag braucht es dafür nicht.
fn prefs_rules(o: &Db, n: &Db, uid: &str, latest: &HashMap<String, Vec<u8>>) -> Res<()> {
    let d = diff(o.table("user_prefs"), n.table("user_prefs"));
    if d.is_empty() {
        return Ok(());
    }
    let deny = |why: &str| Err(format!("{}: {why}", rejected()));
    // Genau die eigene ID: eine zweite Zeile in anderer Schreibweise läse der Client nie
    if d.added.iter().chain(&d.removed).chain(&d.changed).any(|k| k != uid) {
        return deny(t("persönliche Einstellungen eines Kontos ändert nur das Konto selbst.", "only the account itself can change its personal settings."));
    }
    if o.user(uid).is_none_or(|r| int(r.get("must_change")) != 0) {
        return deny(t("persönliche Einstellungen erst nach dem eigenen Kennwortwechsel.", "personal settings are only possible after you have changed your own password."));
    }
    let db_id = n.meta("db_id");
    for k in d.added.iter().chain(&d.changed) {
        let r = &n.table("user_prefs")[k];
        // Der Client liest die Spalten typisiert: ein anderer Typ ließe dort jedes Lesen scheitern
        let typed = matches!(r.get("user_id"), Some(Value::Text(s)) if s == uid)
            && matches!(r.get("data"), Some(Value::Blob(_)))
            && matches!(r.get("sig"), Some(Value::Blob(_)))
            && matches!(r.get("modified_at"), Some(Value::Text(_)));
        if !typed {
            return deny(t(
                "persönliche Einstellungen mit falschem Datentyp (user_id und modified_at Text, data und sig BLOB).",
                "personal settings with a wrong data type (user_id and modified_at text, data and sig BLOB).",
            ));
        }
        let msg = sha256(&[b"rdpm-prefs", db_id.as_bytes(), text(r.get("user_id")).as_bytes(), &blob(r.get("data"))]);
        if !latest.get(uid).is_some_and(|pk| verify_sig(pk, &msg, &blob(r.get("sig")))) {
            return deny(t("persönliche Einstellungen ohne gültige Unterschrift des eigenen, neuesten Schlüssels.", "personal settings without a valid signature of the account's own latest key."));
        }
    }
    Ok(())
}

/// Neue und geänderte Zeilen: jede Zelle hat den Typ ihrer Spalte. SQLite nimmt in einer
/// BLOB-Spalte auch Text an, das Programm liest aber typisiert: eine solche Zeile ließe dort das
/// Lesen der ganzen Tabelle scheitern, bei jedem Konto.
fn check_types(o: &Db, n: &Db) -> Res<()> {
    for (name, _) in TABLES {
        let d = diff(o.table(name), n.table(name));
        let Some(cols) = n.cols.get(name) else { continue };
        for k in d.added.iter().chain(&d.changed) {
            let r = &n.table(name)[k];
            for (col, kind, notnull, _, pk, _) in cols {
                let ok = match (kind.to_ascii_uppercase().as_str(), r.get(col)) {
                    (_, None | Some(Value::Null)) => *notnull == 0 && *pk == 0,
                    ("TEXT", Some(v)) => matches!(v, Value::Text(_)),
                    ("BLOB", Some(v)) => matches!(v, Value::Blob(_)),
                    ("INTEGER", Some(v)) => matches!(v, Value::Integer(_)),
                    _ => true,
                };
                if !ok {
                    return Err(tf("{}: falscher Datentyp in \"{}.{}\".", "{}: wrong data type in \"{}.{}\".", &[rejected(), name, col]));
                }
            }
        }
    }
    Ok(())
}

/// Protokollaktionen, aus denen das Programm Rolle und Status eines Kontos liest (`STATE_ACTIONS`
/// in src/dbfile/file.rs).
const STATE_ACTIONS: [&str; 3] = ["Benutzer angelegt", "Benutzer geändert", "Superadmin aktiviert"];

/// Prüft eine hochgeladene Fassung `n` gegen den Stand `o` für den Absender `uid`.
pub fn verify_upload(o: &Db, n: &Db, uid: &str) -> Res<()> {
    check_head(o, n)?;
    check_columns(o, n)?;
    check_types(o, n)?;
    let deny = |why: &str| Err(format!("{}: {why}", rejected()));
    if let Some(why) = o.refusal(uid) {
        return deny(&tf("dein Konto ist {}.", "your account is {}.", &[why.word()]));
    }
    let admin = o.role(uid) == "admin";

    // Kopfdaten
    for key in ["format", "db_id", "kdf", "created_at"] {
        if o.meta(key) != n.meta(key) {
            return deny(t("Kopfdaten der Datenbank dürfen sich nicht ändern.", "the header data of the database must not change."));
        }
    }
    let dm = diff(o.table("meta"), n.table("meta"));
    if !dm.is_empty() && !admin {
        return deny(t("Datenbank-Einstellungen ändern nur Administratoren.", "only administrators can change the database settings."));
    }

    // Schlüssel: nur anhängen, und nur gültig bestätigte
    let dk = diff(o.table("user_keys"), n.table("user_keys"));
    if !dk.removed.is_empty() || !dk.changed.is_empty() {
        return deny(t("Schlüssel dürfen nicht entfernt oder geändert werden.", "keys must not be removed or changed."));
    }
    // Vor dem Prüfen der Kette: jeder Schlüssel kostet dort eine Signaturprüfung, bei jeder Fassung
    // wieder, und weg geht er nie
    let mut new_keys: HashMap<String, usize> = HashMap::new();
    for k in &dk.added {
        *new_keys.entry(text(n.table("user_keys")[k].get("user_id"))).or_default() += 1;
    }
    if new_keys.values().any(|c| *c > NEW_KEYS) {
        return deny(t("zu viele neue Schlüssel für ein Konto auf einmal.", "too many new keys for one account at once."));
    }
    let (trusted_n, latest_n) = n.trusted_keys();
    // Der erste Schlüssel ist der Vertrauensanker; neue dürfen nur hinten angehängt werden.
    let max_rowid = o.table("user_keys").values().map(|r| int(r.get("rowid"))).max().unwrap_or(0);
    let key_end = o.key_counter.unwrap_or(0).max(max_rowid) + dk.added.len() as i64;
    if n.key_counter != o.key_counter && n.key_counter.is_none_or(|c| !(0..=key_end).contains(&c)) {
        return deny(t("der Zähler der Schlüssel passt nicht.", "the key counter does not match."));
    }
    for k in &dk.added {
        let r = &n.table("user_keys")[k];
        let owner = text(r.get("user_id"));
        let by = text(r.get("endorsed_by"));
        // Lückenlos ab dem Zähler: eine sehr hohe Nummer ließe danach keinen weiteren Schlüssel zu
        if !(max_rowid + 1..=key_end).contains(&int(r.get("rowid"))) {
            return deny(t("Schlüssel dürfen nur hinten angehängt werden.", "keys may only be added at the end."));
        }
        if !admin && (owner != uid || by != uid) {
            return deny(t("fremde Schlüssel darf nur ein Administrator hinterlegen.", "only an administrator may store keys of other accounts."));
        }
        // Bestätigt wird ein fremder Schlüssel nur vom hochladenden Admin selbst.
        if by != owner && by != uid {
            return deny(t("ein Schlüssel kann nur im eigenen Namen bestätigt werden.", "a key can only be confirmed in your own name."));
        }
        let pk = blob(r.get("pubkey"));
        if !trusted_n.get(&owner).map(|l| l.contains(&pk)).unwrap_or(false) {
            return deny(t("neuer Schlüssel ist nicht gültig bestätigt.", "the new key is not validly confirmed."));
        }
    }

    // Notfallschlüssel (`meta.escrow`, ändern ohnehin nur Administratoren, siehe oben)
    let (oe, ne) = (o.meta("escrow"), n.meta("escrow"));
    if oe != ne {
        escrow_change(&oe, &ne, uid, &trusted_n)?;
    }
    // Superadmin: geschützt ist das Konto laut gültigem Eintrag im Stand vor dem Upload. Ein anderes
    // Konto ändert daran nur, was zur Schlüsselverteilung gehört, außer es richtet ihn neu ein.
    let reset = superadmin_change(o, n)?;
    let sa = o.superadmin().map(|e| e.id);
    // Der Superadmin, wenn ein anderes Konto hochlädt
    let foreign_sa = sa.as_deref().filter(|p| *p != uid);
    let protected = t(
        "das Notfallkonto der Firma (Superadmin) ändert nur es selbst. Neu eingerichtet wird es mit der Notfalldatei.",
        "the emergency account of the company (superadmin) can only be changed by itself. It is set up again with the emergency key file.",
    );
    if let Some(p) = foreign_sa.filter(|_| !reset) {
        if dk.added.iter().any(|k| text(n.table("user_keys")[k].get("user_id")).eq_ignore_ascii_case(p)) {
            return deny(protected);
        }
    }

    // Protokoll: nur anhängen, lückenlos, vom Absender signiert
    let da = diff(o.table("audit"), n.table("audit"));
    if !da.removed.is_empty() || !da.changed.is_empty() {
        return deny(t("das Protokoll darf nicht verändert werden.", "the changelog must not be altered."));
    }
    if da.added.len() > NEW_AUDIT {
        return deny(t("zu viele neue Protokolleinträge auf einmal.", "too many new changelog entries at once."));
    }
    // Neue Einträge unterschreibt der bisher neueste Schlüssel des Absenders (mit einem älteren gibt es
    // keine Sitzung) oder einer aus diesem Upload, der Reihe nach: nach dem ersten Eintrag mit einem
    // neuen gilt der alte nicht mehr. Alle durchzuprobieren kostete Einträge mal Schlüssel.
    let mut own_new: Vec<&Row> = dk.added.iter().map(|k| &n.table("user_keys")[k]).filter(|r| text(r.get("user_id")) == uid).collect();
    own_new.sort_by_key(|r| int(r.get("rowid")));
    let mut signers: Vec<Vec<u8>> = o.chain().1.get(uid).cloned().into_iter().collect();
    signers.extend(own_new.into_iter().map(|r| blob(r.get("pubkey"))));
    let mut signer = 0;
    let mut prev = o.table("audit").values().max_by_key(|r| int(r.get("seq"))).map(|r| blob(r.get("hash"))).unwrap_or_else(|| vec![0u8; 32]);
    let mut next_seq = o.table("audit").values().map(|r| int(r.get("seq"))).max().unwrap_or(0) + 1;
    let mut new_audit: Vec<&Row> = da.added.iter().map(|k| &n.table("audit")[k]).collect();
    new_audit.sort_by_key(|r| int(r.get("seq")));
    let my_name = o.user(uid).map(|r| text(r.get("username"))).unwrap_or_default();
    // Objekte der neuen Einträge (klein geschrieben), sie decken geänderte Zeilen ab
    let mut covered: HashSet<String> = HashSet::new();
    for r in &new_audit {
        if int(r.get("seq")) != next_seq {
            return deny(t("Protokoll hat eine Lücke.", "the changelog has a gap."));
        }
        next_seq += 1;
        if text(r.get("user_id")) != uid || !text(r.get("username")).eq_ignore_ascii_case(&my_name) {
            return deny(t("Protokolleinträge dürfen nur im eigenen Namen geschrieben werden.", "changelog entries may only be written in your own name."));
        }
        let hash = blob(r.get("hash"));
        if blob(r.get("prev_hash")) != prev || audit_hash(r) != hash {
            return deny(t("Protokollkette passt nicht.", "the changelog chain does not match."));
        }
        let sig = blob(r.get("sig"));
        while signers.get(signer).is_some_and(|k| !verify_sig(k, &hash, &sig)) {
            signer += 1;
        }
        if signer == signers.len() {
            return deny(t("Protokolleintrag ist nicht gültig signiert.", "a changelog entry is not validly signed."));
        }
        // Daraus liest das Programm Rolle und Status des Kontos `object_id`: ein Leser stufte sonst
        // mit einem eigenen, gültig signierten Eintrag jeden Administrator zum Leser herab
        if !admin && STATE_ACTIONS.contains(&text(r.get("action")).as_str()) {
            return deny(t("Kontoänderungen protokollieren nur Administratoren.", "only administrators can log account changes."));
        }
        covered.insert(text(r.get("object_id")).to_lowercase());
        prev = hash;
    }

    // Benutzerkonten
    let du = diff(o.table("users"), n.table("users"));
    if (!du.added.is_empty() || !du.removed.is_empty()) && !admin {
        return deny(t("Benutzer anlegen oder entfernen dürfen nur Administratoren.", "only administrators may create or remove users."));
    }
    // Was ein Konto an sich selbst ändern darf (Kennwort, Schlüsseldatei, OTP, Box-Schlüssel).
    const OWN: [&str; 11] = ["salt", "wrapped_key", "wrapped_sign", "wrapped_box", "box_pub", "box_sig", "must_change", "uses_keyfile", "otp_secret", "otp_server", "key_box"];
    // Zeile des Superadmin: bleibt, aktiver Administrator mit Schlüsseldatei, auch wenn er selbst
    // hochlädt. Ein anderes Konto stellt nur den Datenbankschlüssel zu (`key_box`), beim Neu-Einrichten
    // dazu die Anmeldedaten wie bei einem Kennwortwechsel.
    if let Some(p) = sa.as_deref() {
        if du.removed.iter().any(|k| k == p) {
            return deny(protected);
        }
        if let (Some(or), Some(nr)) = (o.user(p), n.user(p)) {
            let cols = changed_cols(or, nr);
            let stays = text(nr.get("role")) == "admin" && int(nr.get("active")) == ACTIVE && int(nr.get("removed")) == 0 && int(nr.get("uses_keyfile")) != 0;
            if !cols.is_empty() && !stays {
                return deny(t("der Superadmin bleibt aktiver Administrator mit Schlüsseldatei.", "the superadmin stays an active administrator with a key file."));
            }
            let allowed = |c: &String| if reset { OWN.contains(&c.as_str()) } else { c == "key_box" };
            if foreign_sa.is_some() && !cols.iter().all(allowed) {
                return deny(protected);
            }
        }
    }
    // OTP-Geheimnis für den Server: setzt nur das Konto selbst (sonst könnte etwa ein Admin den
    // zweiten Faktor einer Person gegen einen eigenen tauschen). Leeren darf auch ein Admin (Reset).
    // Wer OTP neu verpackt, muss den Server-Teil mitliefern: sonst prüfte der Server es nicht.
    for k in du.added.iter().chain(&du.changed) {
        let nr = &n.table("users")[k];
        let or = o.table("users").get(k);
        let set = |c: &str| !matches!(nr.get(c), None | Some(Value::Null));
        let changed = |c: &str| or.map(|r| r.get(c) != nr.get(c)).unwrap_or(true);
        if changed("otp_server") && set("otp_server") && k != uid {
            return deny(t("OTP-Daten eines Kontos setzt nur das Konto selbst.", "only the account itself can set its OTP data."));
        }
        if changed("otp_secret") && set("otp_secret") && !set("otp_server") {
            return deny(t("OTP ohne Prüfung am Server. Bitte Remoteject aktualisieren.", "OTP without a check on the server. Please update Remoteject."));
        }
    }
    // Öffentliche X25519-Schlüssel nur mit Signatur des Kontos selbst: sonst könnte etwa ein
    // Admin einer Person seinen eigenen unterschieben und deren Ordnerschlüssel mitlesen.
    for k in du.added.iter().chain(&du.changed) {
        let nr = &n.table("users")[k];
        let changed = |c: &str| o.table("users").get(k).map(|or| or.get(c) != nr.get(c)).unwrap_or(true);
        let has_sig = !blob(nr.get("box_sig")).is_empty();
        let pub_changed = changed("box_pub") && !blob(nr.get("box_pub")).is_empty();
        let is_new = !o.table("users").contains_key(k);
        if ((pub_changed && !is_new) || (changed("box_sig") && has_sig) || (is_new && has_sig)) && !n.box_sig_ok(k, &latest_n) {
            return deny(t("Box-Schlüssel ohne gültige Signatur des Kontos.", "box key without a valid signature of the account."));
        }
        // Neuer Datenbankschlüssel nur an aktive Konten mit signiertem Box-Schlüssel
        if changed("key_box") && !blob(nr.get("key_box")).is_empty() && !(n.keeps_access(k) && n.box_sig_ok(k, &latest_n)) {
            return deny(t("Datenbankschlüssel nur an nicht gesperrte Konten mit signiertem Box-Schlüssel.", "the database key only goes to accounts that are not blocked and have a signed box key."));
        }
    }
    for k in &du.changed {
        let cols = changed_cols(&o.table("users")[k], &n.table("users")[k]);
        if !admin && (k != uid || cols.iter().any(|c| !OWN.contains(&c.as_str()))) {
            return deny(t("Konten, Rollen und Status ändern nur Administratoren.", "only administrators can change accounts, roles and status."));
        }
        if !admin && cols.iter().any(|c| c == "must_change") && int(n.table("users")[k].get("must_change")) != 0 {
            return deny(t("nicht erlaubte Kontoänderung.", "this account change is not allowed."));
        }
        if cols.iter().any(|c| c == "active") && !(BLOCKED..=PAUSED).contains(&int(n.table("users")[k].get("active"))) {
            return deny(t("unbekannter Status eines Kontos. Bitte den Remoteject-Server aktualisieren.", "unknown account status. Please update the Remoteject server."));
        }
        // Verlangte Anmeldefaktoren darf nur ein Administrator wieder abschalten.
        let (or, nr) = (&o.table("users")[k], &n.table("users")[k]);
        let req = int(nr.get("required"));
        // Weg ist auch, was leer oder kein Blob mehr ist: die Anmeldung prüft dann keinen Code
        let gone = |c: &str| !matches!(or.get(c), None | Some(Value::Null)) && !matches!(nr.get(c), Some(Value::Blob(b)) if !b.is_empty());
        let otp_gone = gone("otp_secret") || gone("otp_server");
        let kf_gone = int(or.get("uses_keyfile")) != 0 && int(nr.get("uses_keyfile")) == 0;
        if !admin && ((req & 1 != 0 && otp_gone) || (req & 2 != 0 && kf_gone)) {
            return deny(t("verlangte Anmeldefaktoren (OTP, Schlüsseldatei) darf nur ein Administrator abschalten.", "only an administrator may turn off required sign-in factors (OTP, key file)."));
        }
    }
    if !n.table("users").values().any(|r| text(r.get("role")) == "admin" && int(r.get("active")) == ACTIVE) {
        return deny(t("es muss ein aktiver Administrator bleiben.", "at least one active administrator has to remain."));
    }
    // Endgültig entfernte Konten: nur Admins, nur zuvor gesperrte, mit gelöschten Schlüsseln,
    // und ein entferntes Konto bleibt unverändert (kein Wiederbeleben)
    for k in &du.added {
        if int(n.table("users")[k].get("removed")) != 0 {
            return deny(t("ein neues Konto kann nicht schon entfernt sein.", "a new account cannot already be removed."));
        }
    }
    for k in &du.changed {
        let (or, nr) = (&o.table("users")[k], &n.table("users")[k]);
        if int(or.get("removed")) != 0 {
            return deny(t("ein entferntes Konto bleibt entfernt und lässt sich nicht mehr ändern.", "a removed account stays removed and can no longer be changed."));
        }
        if int(nr.get("removed")) != 0 {
            if !admin || k == uid {
                return deny(t("Konten entfernen nur Administratoren, und nicht das eigene.", "only administrators can remove accounts, and not their own."));
            }
            if int(or.get("active")) != 0 || int(nr.get("active")) != 0 {
                return deny(t("nur gesperrte Konten lassen sich entfernen.", "only blocked accounts can be removed."));
            }
            if !blob(nr.get("wrapped_key")).is_empty() || !blob(nr.get("wrapped_sign")).is_empty() {
                return deny(t("beim Entfernen müssen die Schlüssel des Kontos gelöscht werden.", "the keys of the account have to be deleted when it is removed."));
            }
        }
    }
    for k in &du.removed {
        if int(o.table("users")[k].get("removed")) != 0 {
            return deny(t("ein entferntes Konto bleibt (für die Prüfung des Protokolls).", "a removed account stays (for checking the changelog)."));
        }
    }
    // Herabgestuft oder gesperrt: im selben Schritt raus aus allen geschützten Ordnern außer dem
    // eigenen persönlichen Bereich. Sonst behielte die Person die Ordnerschlüssel.
    for k in &du.changed {
        let (or, nr) = (&o.table("users")[k], &n.table("users")[k]);
        let demoted = text(or.get("role")) == "admin" && text(nr.get("role")) != "admin";
        let deactivated = int(or.get("active")) != 0 && int(nr.get("active")) == 0;
        let kept = |r: &Row| text(r.get("user_id")).eq_ignore_ascii_case(k) && n.personal_owner(&text(r.get("folder_id"))) != Some(k);
        if (demoted || deactivated) && n.table("group_access").values().any(kept) {
            return deny(t(
                "wer herabgestuft oder gesperrt wird, muss dabei aus den geschützten Ordnern genommen werden. Bitte Remoteject aktualisieren.",
                "anyone who is demoted or blocked has to be taken out of the protected folders in the same step. Please update Remoteject.",
            ));
        }
    }

    // Inhalte: Administratoren alles, Bearbeiter Ordner, Verbindungen, Zugangsdaten und Profile
    // (ohne die Spalten `restricted` und `owner` der Ordner, in geschützten Ordnern nur mit "darf
    // ändern"), Leser nichts außerhalb ihres eigenen persönlichen Bereichs (darin jede Rolle,
    // `personal_rules`). Die eigenen Freigaben neu verpacken darf jedes Konto.
    let content: Vec<Diff> = CONTENT.iter().map(|t| diff(o.table(t), n.table(t))).collect();
    let part = |t: &str| &content[CONTENT.iter().position(|c| *c == t).expect("Inhaltstabelle")];
    let (go, gn) = (o.table("group_access"), n.table("group_access"));
    let member = |k: &str| text(gn.get(k).or_else(|| go.get(k)).and_then(|r| r.get("user_id")));
    // Neuer Box-Schlüssel beim Kennwortwechsel: nur die Spalte `wrapped`, die Rechte bleiben
    let own_rewrap = |k: &String| match (go.get(k), gn.get(k)) {
        (Some(a), Some(b)) => member(k).eq_ignore_ascii_case(uid) && changed_cols(a, b) == ["wrapped"],
        _ => false,
    };
    let df = part("folders");
    let own_area_grants = personal_rules(o, n, uid, admin, df, part)?;
    // Zeile ganz im eigenen Bereich (auf jedem Stand, auf dem es sie gibt): dort schreibt jede Rolle
    let own_only = |t: &str, k: &str| {
        let col = PLACED.iter().find(|(p, _)| *p == t).map(|(_, c)| *c).unwrap_or("");
        [o, n].into_iter().filter_map(|db| place(db, t, col, k).map(|f| db.personal_owner(&f).is_some_and(|w| w == uid))).all(|own| own)
    };
    if !admin {
        for (t, d) in CONTENT.iter().zip(&content) {
            let rows = d.added.iter().chain(&d.removed).chain(&d.changed);
            let others = match *t {
                "group_access" => rows.filter(|k| !own_rewrap(k) && !own_area_grants.contains(*k)).count(),
                t if PLACED.iter().any(|(p, _)| *p == t) => rows.filter(|k| !own_only(t, k)).count(),
                _ => rows.count(),
            };
            if others == 0 {
                continue;
            }
            if o.role(uid) != "editor" {
                return deny(i18n::t("deine Rolle (Leser) darf nichts ändern.", "your role (reader) may not change anything."));
            }
            if !EDITOR_CONTENT.contains(t) {
                return deny(i18n::t(
                    "Einstellungen, Programme, Tastenfolgen, Symbole und Freigaben ändern nur Administratoren.",
                    "only administrators can change settings, programs, key sequences, icons and access rights.",
                ));
            }
            if *t == "folders" {
                // Gesetzt heißt: Schutz oder Besitzer, den nur ein Administrator vergibt oder aufhebt
                let guarded = |r: &Row| int(r.get("restricted")) != 0 || !matches!(r.get("owner"), None | Some(Value::Null));
                let (of, nf) = (o.table("folders"), n.table("folders"));
                // Der eigene Bereich (Anlegen, Verwerfen) folgt den Regeln in `personal_rules`
                let bad = d.added.iter().filter(|k| !own_only(t, k)).any(|k| guarded(&nf[k]))
                    || d.removed.iter().filter(|k| !own_only(t, k)).any(|k| guarded(&of[k]))
                    || d.changed.iter().filter(|k| !own_only(t, k)).any(|k| changed_cols(&of[k], &nf[k]).iter().any(|c| c == "restricted" || c == "owner"));
                if bad {
                    return deny(i18n::t("geschützte und persönliche Ordner richten nur Administratoren ein.", "only administrators can set up protected and personal folders."));
                }
            }
        }
    }

    // Ordnerschlüssel gehen nur an aktive Konten, neu verpackte nur an deren eigenen, signierten
    // Box-Schlüssel. Nur "darf ändern" umstellen gibt keinen Schlüssel heraus.
    let dg = part("group_access");
    for k in dg.added.iter().chain(&dg.changed) {
        let m = member(k);
        let rewrapped = match (go.get(k), gn.get(k)) {
            (Some(a), Some(b)) => changed_cols(a, b).iter().any(|c| c == "wrapped"),
            _ => true,
        };
        if !n.keeps_access(&m) {
            return deny(t("Ordnerschlüssel gehen nicht an gesperrte oder unbekannte Konten.", "folder keys do not go to blocked or unknown accounts."));
        }
        if rewrapped && !n.box_sig_ok(&m, &latest_n) {
            return deny(t(
                "Ordnerschlüssel nur an signierte Box-Schlüssel. Die Person muss sich erst einmal mit der aktuellen Version anmelden.",
                "folder keys only go to signed box keys. The person has to sign in with the current version once first.",
            ));
        }
    }
    // Freigaben des Superadmin entfernt ein anderes Konto nur mit dem Ordner selbst oder dessen
    // Schutz (danach liest er ihn ohne Freigabe), und beim Neu-Einrichten (Freigaben, deren Ring
    // der handelnde Administrator nicht hat). In persönlichen Bereichen gilt `personal_rules`.
    if let Some(p) = foreign_sa.filter(|_| !reset) {
        for k in &dg.removed {
            let f = text(go[k].get("folder_id"));
            if member(k).eq_ignore_ascii_case(p) && o.personal_owner(&f).is_none() && n.has_folder(&f) && n.is_restricted(&f) {
                return deny(t("die Freigaben des Superadmin bleiben, solange es den geschützten Ordner gibt.", "the access rights of the superadmin stay as long as the protected folder exists."));
            }
        }
    }

    // Rechte je Ordner und Abdeckung durch das Protokoll
    let in_protected = || deny(t("in einem geschützten Ordner darfst du ohne \"darf ändern\" nichts ändern.", "you may not change anything in a protected folder without \"may edit\"."));
    if n.tree().twins.iter().any(|(id, c)| *c > o.tree().twins.get(id).copied().unwrap_or(1)) {
        return deny(t("zwei Ordner-IDs unterscheiden sich nur in Groß- und Kleinschreibung.", "two folder IDs differ only in upper and lower case."));
    }
    if !admin {
        let (of, nf) = (o.table("folders"), n.table("folders"));
        let parent = |r: &Row| match r.get("parent_id") {
            Some(Value::Text(p)) => Some(p.clone()),
            _ => None,
        };
        let missing = || deny(t("Ordner und Verbindungen brauchen einen vorhandenen Ordner darüber (Spalten parent_id und folder_id).", "folders and connections need an existing parent folder (columns parent_id and folder_id)."));
        // Einmal für alle Ordner berechnet: je Ordner den Teilbaum abzugehen dauerte bei tausenden
        // ineinander liegenden Ordnern Minuten, unter der gemeinsamen Sperre des Servers
        let guarded_below = o.tree().holding(|g| o.tree().restricted.contains(g));
        let (hiding_o, hiding_n) = (o.hiding(uid), n.hiding(uid));
        // Neue Ordner hängen an einem vorhandenen Ordner; eine zweite Wurzel legt niemand an
        for id in &df.added {
            if !parent(&nf[id]).is_some_and(|p| n.has_folder(&p)) {
                return missing();
            }
        }
        for id in &df.changed {
            let (op, np) = (parent(&of[id]), parent(&nf[id]));
            // Verschieben wie im Client: nichts Geschütztes, und Rechte am alten und neuen Ort
            if op.as_deref().map(str::to_lowercase) != np.as_deref().map(str::to_lowercase) {
                if o.is_root(id) {
                    return deny(t("die Wurzel lässt sich nicht verschieben.", "the root cannot be moved."));
                }
                if !np.as_deref().is_some_and(|p| n.has_folder(p)) {
                    return missing();
                }
                if guarded_below.contains(&id.to_lowercase()) {
                    return deny(t(
                        "geschützte Ordner und Ordner, in denen geschützte liegen, verschieben nur Administratoren.",
                        "only administrators can move protected folders and folders that contain protected ones.",
                    ));
                }
                if !(op.as_deref().map(|p| o.editor_may(p, uid)).unwrap_or(true) && np.as_deref().map(|p| n.editor_may(p, uid)).unwrap_or(true)) {
                    return in_protected();
                }
            }
        }
        // In den Papierkorb nur, wenn darunter nichts liegt, was das Konto nicht sieht
        for id in df.added.iter().chain(&df.changed) {
            let binned = |db: &Db| db.table("folders").get(id).map(|r| int(r.get("deleted")) != 0).unwrap_or(false);
            if binned(n) && !binned(o) && (hiding_o.contains(&id.to_lowercase()) || hiding_n.contains(&id.to_lowercase())) {
                return deny(t(
                    "darin liegen Ordner, auf die du keinen Zugriff hast. Deshalb lässt er sich nicht löschen.",
                    "it contains folders you have no access to. That is why it cannot be deleted.",
                ));
            }
            // Geschützte Ordner endgültig entfernen dürfen nur Administratoren, also legen auch nur
            // sie einen in den Papierkorb
            if binned(n) && !binned(o) && (o.is_restricted(id) || n.is_restricted(id)) {
                return deny(t("geschützte Ordner löschen nur Administratoren.", "only administrators can delete protected folders."));
            }
        }
        // Verbindungen liegen in einem vorhandenen Ordner
        let dc = part("connections");
        let nc = n.table("connections");
        let place_changed = |k: &String| o.table("connections").get(k).is_none_or(|r| !text(r.get("folder_id")).eq_ignore_ascii_case(&text(nc[k].get("folder_id"))));
        if dc.added.iter().chain(&dc.changed).filter(|k| place_changed(k)).any(|k| !n.has_folder(&text(nc[k].get("folder_id")))) {
            return missing();
        }
    }
    // Wer einen Ordner endgültig entfernt, lässt nichts ohne Ordner zurück. Ein Bearbeiter sieht
    // geschützte Unterordner ohne Freigabe nicht, sie verschwänden sonst für alle.
    if !admin && !df.removed.is_empty() {
        let mut used: HashSet<String> = HashSet::new();
        for (t, col) in [("folders", "parent_id"), ("connections", "folder_id"), ("credentials", "scope"), ("profiles", "scope")] {
            used.extend(n.table(t).values().map(|r| text(r.get(col)).to_lowercase()));
        }
        if df.removed.iter().any(|g| used.contains(&g.to_lowercase())) {
            return deny(t(
                "beim Löschen dieses Ordners blieben Unterordner, Verbindungen, Zugangsdaten oder Einstellungen ohne Ordner zurück (etwa in geschützten Ordnern, auf die du keinen Zugriff hast). Löschen kann ihn nur ein Administrator.",
                "deleting this folder would leave subfolders, connections, credentials or settings without a folder (for example in protected folders you have no access to). Only an administrator can delete it.",
            ));
        }
    }
    let rows = [
        ("folders", "parent_id", t("einem Ordner", "a folder")),
        ("connections", "folder_id", t("einer Verbindung", "a connection")),
        ("credentials", "scope", t("Zugangsdaten", "credentials")),
        ("profiles", "scope", t("Einstellungen", "settings")),
    ];
    // Jede geänderte Zeile braucht einen neuen Eintrag zu ihr selbst oder einem Ordner darüber
    // (alter oder neuer Stand). Für Nicht-Administratoren zählt die Wurzel dabei nicht als Ordner
    // darüber (ein Eintrag zu ihr deckte sonst alles ab), nur als Zeile selbst. Administratoren
    // genügt auch ein Sammeleintrag ohne Ordnerziel: ein neuer Eintrag, dessen Objekt keine Zeile
    // der Inhalte ist (etwa das eigene Konto).
    let collective = admin && {
        let mut ids: HashSet<String> = HashSet::new();
        for (t, _, _) in rows {
            for db in [o, n] {
                ids.extend(db.table(t).keys().map(|k| k.to_lowercase()));
            }
        }
        covered.iter().any(|c| !ids.contains(c))
    };
    // Ordner, die selbst oder über einen Ordner darüber abgedeckt sind, je Stand
    let covers = |db: &Db, f: &String| covered.contains(f) && (admin || !db.is_root(f));
    let covered_in = |db: &Db| db.tree().nearest(|f| covers(db, f));
    let (covered_o, covered_n) = (covered_in(o), covered_in(n));
    for (t, col, what) in rows {
        let d = part(t);
        for id in d.added.iter().chain(&d.removed).chain(&d.changed) {
            // Ordner, in dem die Zeile liegt, je Stand: bei Ordnern sie selbst, sonst die Spalte
            let place = |db: &Db| db.table(t).get(id).map(|r| if t == "folders" { id.clone() } else { text(r.get(col)) });
            let (old, new) = (place(o), place(n));
            if col == "scope" && new.as_deref().is_some_and(|s| !n.has_folder(s)) {
                return deny(i18n::t(
                    "Zugangsdaten und Einstellungen brauchen einen vorhandenen Ordner als Bereich (Spalte scope).",
                    "credentials and settings need an existing folder as their scope (column scope).",
                ));
            }
            if !admin && !(old.as_deref().map(|f| o.editor_may(f, uid)).unwrap_or(true) && new.as_deref().map(|f| n.editor_may(f, uid)).unwrap_or(true)) {
                return in_protected();
            }
            let above = |db: &Db, near: &HashMap<String, String>, f: Option<&str>| f.map(str::to_lowercase).is_some_and(|f| near.contains_key(&f) || covers(db, &f));
            if !collective && !covered.contains(&id.to_lowercase()) && !above(o, &covered_o, old.as_deref()) && !above(n, &covered_n, new.as_deref()) {
                return deny(&tf(
                    "Änderung an {} ohne passenden Protokolleintrag (zur Zeile oder einem Ordner darüber).",
                    "change to {} without a matching changelog entry (for the row or a folder above it).",
                    &[what],
                ));
            }
        }
    }

    // Persönliche Einstellungen brauchen keinen Protokolleintrag, zählen also nicht zu `anything`
    prefs_rules(o, n, uid, &latest_n)?;

    let anything = [&dm, &dk, &du].into_iter().chain(&content).any(|d| !d.is_empty());
    if anything && new_audit.is_empty() {
        return deny(t("jede Änderung braucht einen Protokolleintrag.", "every change needs a changelog entry."));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use rusqlite::{params, Connection, OptionalExtension};
    use std::path::{Path, PathBuf};

    /// Wörtlich `SCHEMA` aus src/dbfile/file.rs: so legt der Client jede Datenbank an.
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

    /// Wörtlich `PREFS_TABLE` aus src/dbfile/prefs.rs: so legt der Client `user_prefs` an
    /// (dort mit `IF NOT EXISTS`).
    const PREFS_TABLE: &str = "CREATE TABLE user_prefs (user_id TEXT PRIMARY KEY, data BLOB NOT NULL, sig BLOB NOT NULL, modified_at TEXT NOT NULL)";

    // Formeln des Clients, hier unabhängig von verify.rs nachgebaut: `crypto::sha256`
    // (src/dbfile/crypto.rs), `key_endorsement_msg` und `audit_hash` (src/dbfile/file.rs).
    fn client_sha256(parts: &[&[u8]]) -> Vec<u8> {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        for p in parts {
            h.update((p.len() as u64).to_le_bytes());
            h.update(p);
        }
        h.finalize().to_vec()
    }

    fn client_key_msg(user_id: &str, pubkey: &[u8]) -> Vec<u8> {
        client_sha256(&[b"rdpm-key", user_id.as_bytes(), pubkey])
    }

    fn client_box_msg(user_id: &str, box_pub: &[u8]) -> Vec<u8> {
        client_sha256(&[b"rdpm-box", user_id.as_bytes(), box_pub])
    }

    #[allow(clippy::too_many_arguments)]
    fn client_audit_hash(seq: i64, ts: &str, uid: &str, uname: &str, action: &str, otype: &str, oid: &str, sealed: &[u8], prev: &[u8]) -> Vec<u8> {
        client_sha256(&[
            &seq.to_le_bytes(),
            ts.as_bytes(),
            uid.as_bytes(),
            uname.as_bytes(),
            action.as_bytes(),
            otype.as_bytes(),
            oid.as_bytes(),
            sealed,
            prev,
        ])
    }

    pub(crate) const ADMIN: &str = "a0000000-0000-4000-8000-000000000001";
    const READER: &str = "b0000000-0000-4000-8000-000000000002";

    pub(crate) fn admin_key() -> SigningKey {
        SigningKey::from_bytes(&[1; 32])
    }

    fn reader_key() -> SigningKey {
        SigningKey::from_bytes(&[2; 32])
    }

    /// Testdatei unter `temp_dir()`, beim Drop gelöscht. Ohne gemeinsamen Unterordner: den
    /// könnte ein Test wegräumen, während ein anderer gerade seine Datei darin anlegt.
    pub(crate) struct TmpDb(PathBuf);

    impl std::ops::Deref for TmpDb {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl AsRef<Path> for TmpDb {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TmpDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn path(name: &str) -> TmpDb {
        let p = std::env::temp_dir().join(format!("remoteject-server-verify-{name}-{}.rdpdb", std::process::id()));
        let _ = std::fs::remove_file(&p);
        TmpDb(p)
    }

    /// Datenbank mit dem Schema des Clients und dem Kopf in `meta`, ohne Konten, dazu `extra` SQL.
    fn make(name: &str, extra: &str) -> TmpDb {
        make_with(name, SCHEMA, extra)
    }

    /// Schema einer Datei von vor den Spalten `recovery` und `recovery_code` (Schritt 6) und `escrow` (Schritt 8)
    fn old_schema() -> String {
        let s = SCHEMA.replace(", recovery BLOB, recovery_code BLOB, escrow BLOB", "");
        assert_ne!(s, SCHEMA);
        s
    }

    fn make_with(name: &str, schema: &str, extra: &str) -> TmpDb {
        let p = path(name);
        Connection::open(&p)
            .unwrap()
            .execute_batch(&format!(
                "{schema}
                 INSERT INTO meta VALUES ('format', 'rdpm-1'), ('db_id', 'c0000000-0000-4000-8000-000000000003'),
                   ('kdf', '{{\"alg\":\"argon2id\",\"m\":19456,\"t\":2,\"p\":1}}'), ('created_at', '2026-12-11 10:00:00');
                 {extra}"
            ))
            .unwrap();
        p
    }

    fn user(c: &Connection, id: &str, name: &str, role: &str) {
        c.execute(
            "INSERT INTO users (id, username, display_name, role, salt, wrapped_key, wrapped_sign, created_at)
             VALUES (?1, ?2, ?2, ?3, x'00', x'00', x'00', '2026-12-11 10:00:00')",
            params![id, name, role],
        )
        .unwrap();
    }

    /// Schlüssel von `uid`, bestätigt von `by` mit dessen Schlüssel (wie der Client).
    fn key_row(c: &Connection, uid: &str, key: &SigningKey, by: &str, by_key: &SigningKey) {
        let pk = key.verifying_key().to_bytes().to_vec();
        let sig = by_key.sign(&client_key_msg(uid, &pk)).to_bytes().to_vec();
        c.execute(
            "INSERT INTO user_keys (user_id, pubkey, endorsed_by, endorsement, created_at) VALUES (?1, ?2, ?3, ?4, '2026-12-11 10:00:00')",
            params![uid, pk, by, sig],
        )
        .unwrap();
    }

    /// Hängt einen Protokolleintrag an, verkettet und signiert wie `append_audit` im Client.
    pub(crate) fn audit(c: &Connection, uid: &str, uname: &str, key: &SigningKey, object_id: &str) {
        let last: Option<(i64, Vec<u8>)> =
            c.query_row("SELECT seq, hash FROM audit ORDER BY seq DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).optional().unwrap();
        let (seq, prev) = last.map(|(s, h)| (s + 1, h)).unwrap_or((1, vec![0u8; 32]));
        let (ts, sealed) = ("2026-12-11 10:00:00", vec![seq as u8; 8]);
        let hash = client_audit_hash(seq, ts, uid, uname, "Test", "Test", object_id, &sealed, &prev);
        let sig = key.sign(&hash).to_bytes().to_vec();
        c.execute(
            "INSERT INTO audit (seq, ts, user_id, username, action, object_type, object_id, details, prev_hash, hash, sig)
             VALUES (?1, ?2, ?3, ?4, 'Test', 'Test', ?5, ?6, ?7, ?8, ?9)",
            params![seq, ts, uid, uname, object_id, sealed, prev, hash, sig],
        )
        .unwrap();
    }

    /// Box-Schlüssel `box_pub` des Kontos, signiert mit `key` (wie `box_sig` im Client).
    fn box_row(c: &Connection, uid: &str, box_pub: &[u8], key: &SigningKey) {
        let sig = key.sign(&client_box_msg(uid, box_pub)).to_bytes().to_vec();
        c.execute("UPDATE users SET box_pub = ?1, box_sig = ?2 WHERE id = ?3", params![box_pub, sig, uid]).unwrap();
    }

    /// Gültige Datenbank wie vom Client: Admin und Leser (beide mit signiertem Box-Schlüssel),
    /// Wurzelordner, eine Verbindung, Protokoll.
    pub(crate) fn team(name: &str) -> TmpDb {
        team_with(name, SCHEMA)
    }

    fn team_with(name: &str, schema: &str) -> TmpDb {
        let p = make_with(name, schema, "");
        let c = Connection::open(&p).unwrap();
        user(&c, ADMIN, "admin", "admin");
        user(&c, READER, "leser", "reader");
        key_row(&c, ADMIN, &admin_key(), ADMIN, &admin_key());
        key_row(&c, READER, &reader_key(), ADMIN, &admin_key());
        box_row(&c, ADMIN, &[0xa1; 32], &admin_key());
        box_row(&c, READER, &[0xb2; 32], &reader_key());
        c.execute_batch(
            "INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('root', NULL, x'00', 't', 'admin');
             INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES ('c1', 'root', x'01', 't', 'admin');",
        )
        .unwrap();
        audit(&c, ADMIN, "admin", &admin_key(), "");
        audit(&c, ADMIN, "admin", &admin_key(), READER);
        p
    }

    /// Neue Fassung: Kopie von `from`, darauf `change` angewandt.
    pub(crate) fn edit(from: &Path, name: &str, change: impl FnOnce(&Connection)) -> TmpDb {
        let p = path(name);
        std::fs::copy(from, &p).unwrap();
        change(&Connection::open(&p).unwrap());
        p
    }

    fn open(p: &Path) -> Db {
        Db::open(p).unwrap()
    }

    #[test]
    fn rejects_triggers_views_and_foreign_indexes() {
        assert!(Db::open(&make("plain", "")).is_ok());
        let trig = make("trigger", "CREATE TRIGGER t AFTER INSERT ON audit BEGIN UPDATE users SET role='admin'; END;");
        assert!(Db::open(&trig).unwrap_err().contains("Trigger"));
        assert!(Db::open(&make("view", "CREATE VIEW v AS SELECT * FROM users;")).unwrap_err().contains("View"));
        assert!(Db::open(&make("index", "CREATE INDEX i ON users(role);")).unwrap_err().contains("Index"));
    }

    #[test]
    fn rejects_duplicate_keys() {
        // Ohne PRIMARY KEY lassen sich zwei Zeilen mit gleicher ID anlegen; Server und
        // Client sähen dann verschiedene Inhalte.
        let p = make(
            "dup",
            "DROP TABLE icons; CREATE TABLE icons (id TEXT, data BLOB NOT NULL, modified_at TEXT NOT NULL, modified_by TEXT NOT NULL);
             INSERT INTO icons VALUES ('i1', x'01', 't', 'a'), ('i1', x'02', 't', 'a');",
        );
        assert!(Db::open(&p).unwrap_err().contains("doppelt"));
    }

    #[test]
    fn rejects_generated_columns() {
        let p = make("gen", "DROP TABLE icons; CREATE TABLE icons (id TEXT PRIMARY KEY, data BLOB NOT NULL, x TEXT GENERATED ALWAYS AS ('admin') VIRTUAL);");
        assert!(Db::open(&p).unwrap_err().contains("berechnete"));
    }

    #[test]
    fn rejects_unknown_table() {
        assert!(Db::open(&make("unknown", "CREATE TABLE x (a TEXT);")).unwrap_err().contains("Unbekannte Tabelle"));
    }

    #[test]
    fn format_must_be_rdpm1() {
        let p = make("fremd", "UPDATE meta SET value = 'fremd-team-1' WHERE key = 'format';");
        assert!(Db::open(&p).unwrap_err().contains("Format"));
        let p = make("noformat", "DELETE FROM meta WHERE key = 'format';");
        assert!(Db::open(&p).unwrap_err().contains("Format"));
    }

    /// Ein leerer untergeschobener Index versteckt keine Zeilen vor der Zählung, und weit mehr Spalten als erlaubt
    /// liest der Server gar nicht erst ein.
    #[test]
    fn hidden_rows_are_counted() {
        let n = edit(&team("zaehlen"), "zaehlen_n", |c| {
            c.execute_batch(
                "INSERT INTO icons SELECT 'i'||i, '', x'', '' FROM (WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<250000) SELECT i FROM n);
                 CREATE TABLE leer (id TEXT PRIMARY KEY);
                 PRAGMA writable_schema = ON;
                 UPDATE sqlite_master SET rootpage = (SELECT rootpage FROM sqlite_master WHERE name = 'sqlite_autoindex_leer_1') WHERE name = 'sqlite_autoindex_icons_1';
                 DELETE FROM sqlite_master WHERE tbl_name = 'leer';",
            )
            .unwrap();
            for i in 0..SPARE_COLUMNS {
                c.execute_batch(&format!("ALTER TABLE icons ADD COLUMN x{i} INTEGER")).unwrap();
            }
        });
        let rows: i64 = Connection::open(&n).unwrap().query_row("SELECT count(*) FROM icons", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 0, "über den Index gezählt");
        let err = Db::open(&n).unwrap_err();
        assert!(err.contains("zu viele Zeilen"), "{err}");
        let wide = make("breit", &(0..200).map(|i| format!("ALTER TABLE icons ADD COLUMN y{i} INTEGER;")).collect::<String>());
        assert!(Db::open(&wide).unwrap_err().contains("Zu viele Spalten"));
    }

    /// Grenzen je Tabelle passen zum Schema des Clients; mehr als ein paar neue Spalten nimmt der Server
    /// nicht an, und nachgerüstete nur in der Form, die der Client selbst anlegt.
    #[test]
    fn only_a_few_new_columns() {
        let o = open(&make("cols_few_o", PREFS_TABLE));
        for (table, n) in COLUMNS {
            assert_eq!(o.cols[table].len(), n, "{table}");
        }
        assert_eq!(COLUMNS.len(), o.cols.len());
        let add = |n: usize| (0..n).map(|i| format!("ALTER TABLE audit ADD COLUMN x{i} INTEGER;")).collect::<String>();
        assert!(check_columns(&o, &open(&make("cols_few_4", &format!("{PREFS_TABLE};{}", add(SPARE_COLUMNS))))).is_ok());
        let err = check_columns(&o, &open(&make("cols_few_5", &format!("{PREFS_TABLE};{}", add(SPARE_COLUMNS + 1))))).unwrap_err();
        assert!(err.contains("zu viele neue Spalten"), "{err}");
        // Auch in mehreren Schritten nicht
        let four = open(&make("cols_few_4b", &format!("{PREFS_TABLE};{}", add(SPARE_COLUMNS))));
        assert!(check_columns(&four, &open(&make("cols_few_5b", &format!("{PREFS_TABLE};{}", add(SPARE_COLUMNS + 1))))).is_err());

        let old = open(&make_with("cols_late_o", &old_schema(), ""));
        let late = |name: &str, def: &str| check_columns(&old, &open(&make_with(name, &old_schema(), &format!("ALTER TABLE folders ADD COLUMN {def};"))));
        assert!(late("cols_late_ok", "recovery BLOB").is_ok());
        for (i, def) in ["recovery TEXT", "escrow INTEGER NOT NULL DEFAULT 0", "RECOVERY_CODE BLOB"].into_iter().enumerate() {
            assert!(late(&format!("cols_late_{i}"), def).is_err(), "{def}");
        }
    }

    /// Ein Index auf einem Ausdruck kostet je Zeile, was der Absender will: abgelehnt, bevor SQLite
    /// ihn ausrechnet (hier 900 MB). Und die Prüfung hat eine Frist.
    #[test]
    fn schema_first_then_integrity_check() {
        let evil = edit(&team("exprindex"), "exprindex_n", |c| {
            c.execute_batch(
                "CREATE TABLE evil (a INTEGER); INSERT INTO evil VALUES (1);
                 CREATE INDEX x ON evil(length(hex(zeroblob(2+a*0)))); PRAGMA writable_schema=ON;
                 UPDATE sqlite_master SET sql='CREATE INDEX x ON evil(length(hex(zeroblob(450000000+a*0))))' WHERE name='x';",
            )
            .unwrap();
        });
        let err = Db::open_upload(&evil).err().expect("angenommen");
        assert!(err.contains("Unbekannte Tabelle") || err.contains("Index"), "{err}");
        // Dasselbe an einer Tabelle, die es geben darf
        let evil = edit(&team("exprindex2"), "exprindex2_n", |c| {
            c.execute_batch(
                "CREATE INDEX x ON meta(length(hex(zeroblob(2+length(key)*0)))); PRAGMA writable_schema=ON;
                 UPDATE sqlite_master SET sql='CREATE INDEX x ON meta(length(hex(zeroblob(450000000+length(key)*0))))' WHERE name='x';",
            )
            .unwrap();
        });
        let err = Db::open_upload(&evil).err().expect("angenommen");
        assert!(err.contains("Index"), "{err}");

        // Viele Zeilen und ein eigenes Icon von 6 MB: geht, aber nicht ohne Zeit
        let big = edit(&team("icons"), "icons_n", |c| {
            c.execute_batch(
                "INSERT INTO icons VALUES ('gross', randomblob(6000000), 't', 'x');
                 INSERT INTO icons WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<20000) SELECT 'i'||i, x'00', 't', 'x' FROM n;",
            )
            .unwrap();
        });
        Db::open_upload(&big).expect("große Icons abgelehnt");
        let err = Db::open_within(&big, Duration::ZERO).err().expect("ohne Frist geprüft");
        assert!(err.contains("dauert zu lange"), "{err}");
    }

    /// Den Dateikopf lässt der Server nicht verändern: eine höhere Schreibversion machte die
    /// Datenbank für alle Programme nur lesbar.
    #[test]
    fn file_header_stays() {
        let o = team("kopf");
        let with = |name: &str, at: usize, v: u8| {
            let n = edit(&o, name, |c| audit(c, READER, "leser", &reader_key(), READER));
            let mut b = std::fs::read(&*n).unwrap();
            b[at] = v;
            std::fs::write(&*n, b).unwrap();
            n
        };
        Db::open_upload(&with("kopf_gut", 18, 1)).expect("üblicher Kopf abgelehnt");
        for (at, v) in [(18, 3), (18, 2), (19, 2)] {
            let n = with(&format!("kopf_{at}_{v}"), at, v);
            assert!(Db::open_upload(&n).is_err(), "Byte {at} = {v}");
        }
        let sql = |name: &str, sql: &str| {
            edit(&o, name, |c| {
                c.execute_batch(sql).unwrap();
                audit(c, READER, "leser", &reader_key(), READER);
            })
        };
        verify_upload(&open(&o), &open(&sql("kopf_vacuum", "VACUUM")), READER).expect("VACUUM abgelehnt");
        for (name, change) in [("kopf_uv", "PRAGMA user_version = 7"), ("kopf_app", "PRAGMA application_id = 7"), ("kopf_auto", "PRAGMA auto_vacuum = 1; VACUUM")] {
            let err = verify_upload(&open(&o), &open(&sql(name, change)), READER).expect_err(change);
            assert!(err.contains("Dateikopf"), "{change}: {err}");
        }
    }

    /// Schlüssel und Einträge kosten je eine Signaturprüfung unter der gemeinsamen Sperre: ihre Zahl je
    /// Upload ist begrenzt, und ein alter Schlüssel unterschreibt nichts mehr.
    #[test]
    fn keys_and_entries_per_upload_are_limited() {
        let o = team("menge");
        let seed = |i: usize| SigningKey::from_bytes(&[0x60 + i as u8; 32]);
        let keys = |name: &str, n: usize| {
            edit(&o, name, |c| {
                let mut last = reader_key();
                for i in 0..n {
                    key_row(c, READER, &seed(i), READER, &last);
                    last = seed(i);
                }
                box_row(c, READER, &[0xb2; 32], &last);
                audit(c, READER, "leser", &reader_key(), READER);
                audit(c, READER, "leser", &last, READER);
            })
        };
        verify_upload(&open(&o), &open(&keys("menge_1", 1)), READER).expect("Kennwortwechsel abgelehnt");
        verify_upload(&open(&o), &open(&keys("menge_5", NEW_KEYS)), READER).expect("mehrere Wechsel abgelehnt");
        let err = verify_upload(&open(&o), &open(&keys("menge_6", NEW_KEYS + 1)), READER).unwrap_err();
        assert!(err.contains("zu viele neue Schlüssel"), "{err}");

        // Neue Schlüssel für viele Konten auf einmal, je einer, sind bei einem Administrator normal
        let ids: Vec<String> = (0..40).map(|i| format!("e0000000-0000-4000-8000-0000000000{i:02}")).collect();
        let crowd = |c: &Connection, key: usize| {
            for id in &ids {
                key_row(c, id, &seed(key), ADMIN, &admin_key());
                box_row(c, id, &[0xb9; 32], &seed(key));
                audit(c, ADMIN, "admin", &admin_key(), id);
            }
        };
        let many = edit(&o, "menge_viele_o", |c| {
            for (i, id) in ids.iter().enumerate() {
                user(c, id, &format!("konto{i}"), "reader");
            }
            crowd(c, 1);
        });
        verify_upload(&open(&o), &open(&many), ADMIN).expect("viele neue Konten abgelehnt");
        verify_upload(&open(&many), &open(&edit(&many, "menge_viele_n", |c| crowd(c, 2))), ADMIN).expect("Neuausstellung für alle abgelehnt");

        // Nach dem Wechsel gilt der alte Schlüssel nicht mehr, auch nicht mitten im selben Upload
        let after = keys("menge_danach", 1);
        let old_key = edit(&after, "menge_alt", |c| audit(c, READER, "leser", &reader_key(), READER));
        assert!(verify_upload(&open(&after), &open(&old_key), READER).unwrap_err().contains("signiert"));
        assert!(verify_upload(&open(&o), &open(&old_key), READER).unwrap_err().contains("signiert"));

        // Zu viele Einträge fallen auf, bevor der Server den ersten prüft
        let flood = edit(&o, "menge_protokoll", |c| {
            c.execute_batch(&format!(
                "INSERT INTO audit (seq, ts, user_id, username, action, object_type, object_id, details, prev_hash, hash, sig)
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<={NEW_AUDIT}) SELECT 1000+i, 't', '', '', '', '', '', x'', x'', x'', x'' FROM n;"
            ))
            .unwrap();
        });
        let err = verify_upload(&open(&o), &open(&flood), READER).unwrap_err();
        assert!(err.contains("zu viele neue Protokolleinträge"), "{err}");
    }

    #[test]
    fn columns_may_be_added_but_not_changed() {
        let o = open(&make("cols_old", ""));
        // Migration: neue, schlichte Spalte dazu ist erlaubt
        assert!(check_columns(&o, &open(&make("cols_added", "ALTER TABLE users ADD COLUMN x BLOB;"))).is_ok());
        for bad in [
            // geänderter Standardwert einer bestehenden Spalte
            "DROP TABLE configs; CREATE TABLE configs (protocol TEXT PRIMARY KEY, data BLOB NOT NULL DEFAULT x'00', modified_at TEXT NOT NULL, modified_by TEXT NOT NULL);",
            // Einschränkung, die später jedes Speichern scheitern ließe
            "DROP TABLE configs; CREATE TABLE configs (protocol TEXT PRIMARY KEY, data BLOB NOT NULL, modified_at TEXT NOT NULL, modified_by TEXT NOT NULL, CHECK (length(data) < 5));",
            // neue Spalte, aber nicht schlicht
            "ALTER TABLE users ADD COLUMN y TEXT REFERENCES users(id);",
            // Tabelle weggelassen
            "DROP TABLE configs;",
        ] {
            assert!(check_columns(&o, &open(&make("cols_bad", bad))).is_err(), "angenommen: {bad}");
        }
    }

    #[test]
    fn full_needs_valid_chain_and_active_admin() {
        let p = team("full");
        let db = open(&p);
        verify_full(&db).expect("gültige Datenbank abgelehnt");
        assert!(db.user_by_name("ADMIN").is_some(), "Kontoname ohne Groß/Klein");
        let broken = edit(&p, "full_chain", |c| {
            c.execute("UPDATE audit SET prev_hash = x'00' WHERE seq = 2", []).unwrap();
        });
        assert!(verify_full(&open(&broken)).unwrap_err().contains("Protokolleintrag 2"));
        let gap = edit(&p, "full_gap", |c| {
            c.execute("DELETE FROM audit WHERE seq = 1", []).unwrap();
        });
        assert!(verify_full(&open(&gap)).is_err());
        // Signatur eines Kontos, dem der Schlüssel nicht gehört
        let forged = edit(&p, "full_forged", |c| {
            let hash: Vec<u8> = c.query_row("SELECT hash FROM audit WHERE seq = 2", [], |r| r.get(0)).unwrap();
            c.execute("UPDATE audit SET sig = ?1 WHERE seq = 2", params![reader_key().sign(&hash).to_bytes().to_vec()]).unwrap();
        });
        assert!(verify_full(&open(&forged)).unwrap_err().contains("Signatur"));
        let no_admin = edit(&p, "full_noadmin", |c| {
            c.execute("UPDATE users SET active = 0 WHERE id = ?1", [ADMIN]).unwrap();
        });
        assert!(verify_full(&open(&no_admin)).unwrap_err().contains("Administrator"));
    }

    /// Eine Änderung je Inhaltstabelle, die ein Bearbeiter machen darf.
    const EDITOR_CHANGES: [&str; 6] = [
        "UPDATE connections SET data = x'02' WHERE id = 'c1'",
        "DELETE FROM connections WHERE id = 'c1'",
        "INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('f2', 'root', x'00', 't', 'x')",
        "UPDATE folders SET data = x'07' WHERE id = 'root'",
        "INSERT INTO credentials (id, scope, data, modified_at, modified_by) VALUES ('k1', 'root', x'00', 't', 'x')",
        "INSERT INTO profiles (id, scope, data, modified_at, modified_by) VALUES ('p1', 'root', x'00', 't', 'x')",
    ];

    /// Was nur Administratoren ändern: Einstellungen, Programme, Tastenfolgen, Symbole,
    /// Freigaben und die Spalte `restricted` der Ordner (`owner` setzt niemand an einem
    /// Team-Ordner, siehe `area_stays_fixed`).
    const ADMIN_CHANGES: [&str; 7] = [
        "INSERT INTO configs (protocol, data, modified_at, modified_by) VALUES ('rdp', x'00', 't', 'x')",
        "INSERT INTO apps (id, data, modified_at, modified_by) VALUES (1, x'00', 't', 'x')",
        "INSERT INTO keyseqs (id, data, modified_at, modified_by) VALUES ('s1', x'00', 't', 'x')",
        "INSERT INTO icons (id, data, modified_at, modified_by) VALUES ('i1', x'00', 't', 'x')",
        "INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES ('root', 'a0000000-0000-4000-8000-000000000001', x'00', 1, 'x', 't')",
        "UPDATE folders SET restricted = 1 WHERE id = 'root'",
        "INSERT INTO folders (id, parent_id, data, restricted, modified_at, modified_by) VALUES ('f3', 'root', x'00', 1, 't', 'x')",
    ];

    /// Fassung von `o` mit `sql`, protokolliert vom Leser-Konto (je nach Basis Leser oder
    /// Bearbeiter) mit je einem Eintrag zu jeder Zeile, die die Änderungen oben berühren.
    fn by_second(o: &Path, name: &str, sql: &str) -> TmpDb {
        edit(o, name, |c| {
            c.execute(sql, []).unwrap();
            for id in ["root", "c1", "f2", "k1", "p1"] {
                audit(c, READER, "leser", &reader_key(), id);
            }
        })
    }

    #[test]
    fn editor_may_change_content() {
        let base = team("editor_o");
        let editor_base = edit(&base, "editor_o_editor", |c| {
            c.execute("UPDATE users SET role = 'editor' WHERE id = ?1", [READER]).unwrap();
        });
        for sql in EDITOR_CHANGES {
            verify_upload(&open(&editor_base), &open(&by_second(&editor_base, "editor_n", sql)), READER).unwrap_or_else(|e| panic!("Bearbeiter abgelehnt: {sql}: {e}"));
        }
        // Zeilen mit `restricted` oder `owner` legt ein Bearbeiter weder an noch entfernt er sie
        let guarded = edit(&base, "editor_o_guarded", |c| {
            c.execute("UPDATE users SET role = 'editor' WHERE id = ?1", [READER]).unwrap();
            c.execute("INSERT INTO folders (id, parent_id, data, restricted, modified_at, modified_by) VALUES ('g1', 'root', x'00', 1, 't', 'admin')", []).unwrap();
        });
        let removes = ["DELETE FROM folders WHERE id = 'g1'"];
        for sql in ADMIN_CHANGES {
            let err = verify_upload(&open(&editor_base), &open(&by_second(&editor_base, "editor_n", sql)), READER).expect_err(&format!("Bearbeiter angenommen: {sql}"));
            assert!(err.contains("Administrator"), "{sql}: {err}");
        }
        for sql in removes {
            let err = verify_upload(&open(&guarded), &open(&by_second(&guarded, "editor_g", sql)), READER).expect_err(&format!("Bearbeiter angenommen: {sql}"));
            assert!(err.contains("Administrator"), "{sql}: {err}");
        }
        // Ohne Protokolleintrag auch beim Bearbeiter nicht
        let silent = edit(&editor_base, "editor_silent", |c| {
            c.execute("UPDATE connections SET data = x'02' WHERE id = 'c1'", []).unwrap();
        });
        assert!(verify_upload(&open(&editor_base), &open(&silent), READER).unwrap_err().contains("Protokolleintrag"));
        // Administratoren dürfen alles
        for sql in EDITOR_CHANGES.iter().chain(&ADMIN_CHANGES) {
            let n = edit(&base, "editor_admin", |c| {
                c.execute(sql, []).unwrap();
                audit(c, ADMIN, "admin", &admin_key(), "root");
            });
            verify_upload(&open(&base), &open(&n), ADMIN).unwrap_or_else(|e| panic!("Admin abgelehnt: {sql}: {e}"));
        }
    }

    #[test]
    fn reader_changes_nothing() {
        let base = team("reader_o");
        for sql in EDITOR_CHANGES.iter().chain(&ADMIN_CHANGES) {
            let err = verify_upload(&open(&base), &open(&by_second(&base, "reader_n", sql)), READER).expect_err(&format!("Leser angenommen: {sql}"));
            assert!(err.contains("Leser"), "{sql}: {err}");
        }
        // Die eigene Kontozeile nach `OWN` (Kennwortwechsel) darf auch ein Leser ändern
        let own = edit(&base, "reader_own", |c| {
            c.execute("UPDATE users SET salt = x'11', wrapped_key = x'12', wrapped_sign = x'13', wrapped_box = x'14' WHERE id = ?1", [READER]).unwrap();
            audit(c, READER, "leser", &reader_key(), READER);
        });
        verify_upload(&open(&base), &open(&own), READER).expect("eigene Kontozeile abgelehnt");
        // Fremde Kontozeilen nicht
        let other = edit(&base, "reader_other", |c| {
            c.execute("UPDATE users SET salt = x'11' WHERE id = ?1", [ADMIN]).unwrap();
            audit(c, READER, "leser", &reader_key(), ADMIN);
        });
        assert!(verify_upload(&open(&base), &open(&other), READER).is_err());
    }

    #[test]
    fn otp_server_only_by_owner() {
        let base = edit(&team("otp_o"), "otp_o_set", |c| {
            c.execute("UPDATE users SET otp_secret = x'01', otp_server = x'02' WHERE id = ?1", [READER]).unwrap();
        });
        let by_admin = |name: &str, sql: &str| {
            edit(&base, name, |c| {
                c.execute(sql, [READER]).unwrap();
                audit(c, ADMIN, "admin", &admin_key(), READER);
            })
        };
        // Ein Admin tauscht den zweiten Faktor einer anderen Person nicht gegen einen eigenen
        let swap = by_admin("otp_swap", "UPDATE users SET otp_server = x'03' WHERE id = ?1");
        assert!(verify_upload(&open(&base), &open(&swap), ADMIN).unwrap_err().contains("OTP"));
        let swap_both = by_admin("otp_swap_both", "UPDATE users SET otp_secret = x'04', otp_server = x'03' WHERE id = ?1");
        assert!(verify_upload(&open(&base), &open(&swap_both), ADMIN).is_err());
        // Leeren (OTP zurücksetzen) darf er
        let reset = by_admin("otp_reset", "UPDATE users SET otp_secret = NULL, otp_server = NULL WHERE id = ?1");
        verify_upload(&open(&base), &open(&reset), ADMIN).expect("Admin-Reset von OTP abgelehnt");
        let clear = by_admin("otp_clear", "UPDATE users SET otp_server = NULL WHERE id = ?1");
        verify_upload(&open(&base), &open(&clear), ADMIN).expect("Admin leert otp_server: abgelehnt");

        // Das Konto selbst: OTP nur mit Server-Teil, sonst prüfte der Server keinen Code
        let plain = team("otp_self_o");
        let by_self = |name: &str, sql: &str| {
            edit(&plain, name, |c| {
                c.execute(sql, [READER]).unwrap();
                audit(c, READER, "leser", &reader_key(), READER);
            })
        };
        let no_server = by_self("otp_no_server", "UPDATE users SET otp_secret = x'05' WHERE id = ?1");
        assert!(verify_upload(&open(&plain), &open(&no_server), READER).unwrap_err().contains("OTP"));
        let with_server = by_self("otp_with_server", "UPDATE users SET otp_secret = x'05', otp_server = x'06' WHERE id = ?1");
        verify_upload(&open(&plain), &open(&with_server), READER).expect("eigenes OTP mit Server-Teil abgelehnt");
        // Selbst wieder abschalten (beides leer) geht, solange OTP nicht verlangt ist
        let off = edit(&with_server, "otp_off", |c| {
            c.execute("UPDATE users SET otp_secret = NULL, otp_server = NULL WHERE id = ?1", [READER]).unwrap();
            audit(c, READER, "leser", &reader_key(), READER);
        });
        verify_upload(&open(&with_server), &open(&off), READER).expect("eigenes OTP abschalten abgelehnt");
    }

    #[test]
    fn upload_change_needs_audit() {
        let o = team("audit_o");
        let n = edit(&o, "audit_none", |c| {
            c.execute("UPDATE folders SET data = x'05' WHERE id = 'root'", []).unwrap();
        });
        let err = verify_upload(&open(&o), &open(&n), ADMIN).unwrap_err();
        assert!(err.contains("Protokolleintrag"), "{err}");
    }

    #[test]
    fn upload_audit_append_only() {
        let o = team("append_o");
        let deleted = edit(&o, "append_del", |c| {
            c.execute("DELETE FROM audit WHERE seq = 2", []).unwrap();
        });
        assert!(verify_upload(&open(&o), &open(&deleted), ADMIN).unwrap_err().contains("Protokoll"));
        let changed = edit(&o, "append_chg", |c| {
            c.execute("UPDATE audit SET action = 'anders' WHERE seq = 1", []).unwrap();
            audit(c, ADMIN, "admin", &admin_key(), "");
        });
        assert!(verify_upload(&open(&o), &open(&changed), ADMIN).unwrap_err().contains("Protokoll"));
        // Anhängen im eigenen Namen geht, im fremden nicht
        let appended = edit(&o, "append_ok", |c| audit(c, ADMIN, "admin", &admin_key(), ""));
        verify_upload(&open(&o), &open(&appended), ADMIN).expect("Anhängen abgelehnt");
        assert!(verify_upload(&open(&o), &open(&appended), READER).is_err(), "fremder Eintrag angenommen");
    }

    #[test]
    fn upload_meta_immutable() {
        let o = team("meta_o");
        for (key, value) in [
            ("db_id", "d0000000-0000-4000-8000-000000000004"),
            ("kdf", "{\"alg\":\"argon2id\",\"m\":65536,\"t\":3,\"p\":2}"),
            ("created_at", "2020-01-01 00:00:00"),
        ] {
            let n = edit(&o, "meta_n", |c| {
                c.execute("UPDATE meta SET value = ?1 WHERE key = ?2", params![value, key]).unwrap();
                audit(c, ADMIN, "admin", &admin_key(), "");
            });
            assert!(verify_upload(&open(&o), &open(&n), ADMIN).unwrap_err().contains("Kopfdaten"), "{key} geändert angenommen");
        }
        // Ein anderes Format kommt gar nicht erst durch
        let n = edit(&o, "meta_format", |c| {
            c.execute("UPDATE meta SET value = 'rdpm-2' WHERE key = 'format'", []).unwrap();
        });
        assert!(Db::open(&n).unwrap_err().contains("Format"));
        // Übrige Einstellungen: Admin ja, Leser nein
        let settings = |uid: &str, name: &str, key: &SigningKey| {
            edit(&o, &format!("meta_settings_{name}"), |c| {
                c.execute("INSERT INTO meta (key, value) VALUES ('settings', 'abc')", []).unwrap();
                audit(c, uid, name, key, "");
            })
        };
        verify_upload(&open(&o), &open(&settings(ADMIN, "admin", &admin_key())), ADMIN).expect("Einstellungen vom Admin abgelehnt");
        assert!(verify_upload(&open(&o), &open(&settings(READER, "leser", &reader_key())), READER).is_err());
    }

    #[test]
    fn unchanged_compares_rows() {
        let o = team("same_o");
        let copy = edit(&o, "same_copy", |_| {});
        assert!(unchanged(&open(&o), &open(&copy)));
        let n = edit(&o, "same_n", |c| audit(c, ADMIN, "admin", &admin_key(), ""));
        assert!(!unchanged(&open(&o), &open(&n)));
    }

    #[test]
    fn key_chain_is_linear_for_own_keys() {
        let k = |b: u8| SigningKey::from_bytes(&[b; 32]);
        let (r2, r_fork) = (k(3), k(4));
        let p = edit(&team("chain"), "chain_n", |c| {
            key_row(c, READER, &r2, READER, &reader_key()); // Kennwortwechsel des Lesers
            // Wer den alten Schlüssel kennt (etwa der Admin nach einem Reset), zweigt ab: ungültig
            key_row(c, READER, &r_fork, READER, &reader_key());
        });
        let (trusted, latest) = open(&p).trusted_keys();
        let pk = |s: &SigningKey| s.verifying_key().to_bytes().to_vec();
        assert!(trusted[READER].contains(&pk(&r2)));
        assert!(!trusted[READER].contains(&pk(&r_fork)), "Abzweigung mit altem Schlüssel angenommen");
        assert_eq!(latest[READER], pk(&r2));
        // Das meldet auch die Prüfung vor dem Betrieb (`--check`)
        let problems = rollout_report(&open(&p));
        assert!(problems.iter().any(|m| m.contains("leser") && m.contains("Anmeldung")), "{problems:?}");
        assert!(rollout_report(&open(&team("chain_ok"))).is_empty());
    }

    // Geschützte Ordner. `rights`: Leser-Konto als Bearbeiter, Ordner A (geschützt, Bearbeiter darf
    // ändern) mit Unterordner A1, B (geschützt, Bearbeiter liest nur), D mit einem geschützten
    // Unterordner H nur für den Admin, je eine Verbindung in A und B, Zugangsdaten mit Bereich A.
    const EDITOR: &str = READER;

    fn rights(name: &str) -> TmpDb {
        edit(&team(name), &format!("{name}_rights"), |c| {
            c.execute("UPDATE users SET role = 'editor' WHERE id = ?1", [EDITOR]).unwrap();
            c.execute_batch(&format!(
                "INSERT INTO folders (id, parent_id, data, restricted, modified_at, modified_by) VALUES
                   ('A', 'root', x'00', 1, 't', 'admin'), ('A1', 'A', x'00', 0, 't', 'admin'),
                   ('B', 'root', x'00', 1, 't', 'admin'), ('D', 'root', x'00', 0, 't', 'admin'),
                   ('H', 'D', x'00', 1, 't', 'admin'), ('E', 'root', x'00', 0, 't', 'admin');
                 INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES
                   ('cA', 'A', x'01', 't', 'admin'), ('cB', 'B', x'01', 't', 'admin');
                 INSERT INTO credentials (id, scope, data, modified_at, modified_by) VALUES ('kA', 'A', x'01', 't', 'admin');
                 INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES
                   ('A', '{EDITOR}', x'01', 1, '{ADMIN}', 't'), ('B', '{EDITOR}', x'02', 0, '{ADMIN}', 't'),
                   ('A', '{ADMIN}', x'03', 1, '{ADMIN}', 't'), ('B', '{ADMIN}', x'04', 1, '{ADMIN}', 't'),
                   ('H', '{ADMIN}', x'05', 1, '{ADMIN}', 't');"
            ))
            .unwrap();
        })
    }

    /// Fassung von `o` mit allen `sqls`, je ein Eintrag des Kontos `who` zu jeder der durch
    /// Komma getrennten `object_ids`.
    fn change(o: &Path, name: &str, who: &str, sqls: &[&str], object_ids: &str) -> TmpDb {
        edit(o, name, |c| {
            for sql in sqls {
                c.execute(sql, []).unwrap();
            }
            for id in object_ids.split(',') {
                if who == ADMIN {
                    audit(c, ADMIN, "admin", &admin_key(), id);
                } else {
                    audit(c, who, "leser", &newest_reader_key(c), id);
                }
            }
        })
    }

    /// Prüft eine Fassung von `o` mit `sqls` und einem Eintrag von `who` zu `object_id`. Jede
    /// Fassung mit eigenem Namen: die Tests laufen parallel.
    fn check(o: &Path, who: &str, sqls: &[&str], object_id: &str) -> Res<()> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let name = format!("rights_n{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        verify_upload(&open(o), &open(&change(o, &name, who, sqls, object_id)), who)
    }

    /// Änderungen in einem Ordner `{f}` (Ordner selbst, neuer Unterordner, Verbindung, neue
    /// Verbindung, Zugangsdaten, Einstellungen), `{c}` die Verbindung darin; dazu die geänderte Zeile.
    fn inside_rows(f: &str, c: &str) -> Vec<(String, String)> {
        vec![
            (format!("UPDATE folders SET data = x'09' WHERE id = '{f}'"), f.to_string()),
            (format!("INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('neu', '{f}', x'00', 't', 'x')"), "neu".into()),
            (format!("UPDATE connections SET data = x'09' WHERE id = '{c}'"), c.to_string()),
            (format!("DELETE FROM connections WHERE id = '{c}'"), c.to_string()),
            (format!("INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES ('neu', '{f}', x'00', 't', 'x')"), "neu".into()),
            (format!("INSERT INTO credentials (id, scope, data, modified_at, modified_by) VALUES ('neu', '{f}', x'00', 't', 'x')"), "neu".into()),
            (format!("INSERT INTO profiles (id, scope, data, modified_at, modified_by) VALUES ('neu', '{f}', x'00', 't', 'x')"), "neu".into()),
        ]
    }

    fn inside(f: &str, c: &str) -> Vec<String> {
        inside_rows(f, c).into_iter().map(|(sql, _)| sql).collect()
    }

    #[test]
    fn editor_without_can_edit_is_refused() {
        let base = rights("no_edit");
        for sql in inside("B", "cB") {
            let err = check(&base, EDITOR, &[&sql], "B").expect_err(&format!("ohne \"darf ändern\" angenommen: {sql}"));
            assert!(err.contains("geschützten Ordner"), "{sql}: {err}");
        }
        // Ohne jede Freigabe (H) ebenso, auch über eine anders geschriebene ID: der Client
        // vergleicht Ordner-IDs ohne Groß/Klein, `b` liegt für ihn in B
        let err = check(&base, EDITOR, &["UPDATE folders SET data = x'09' WHERE id = 'H'"], "H").unwrap_err();
        assert!(err.contains("geschützten Ordner"), "{err}");
        let sneaky = "INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES ('neu', 'b', x'00', 't', 'x')";
        assert!(check(&base, EDITOR, &[sneaky], "b").unwrap_err().contains("geschützten Ordner"));
        // Administratoren dürfen überall
        for sql in inside("B", "cB") {
            check(&base, ADMIN, &[&sql], "B").unwrap_or_else(|e| panic!("Admin abgelehnt: {sql}: {e}"));
        }
    }

    #[test]
    fn editor_with_can_edit_may_change() {
        let base = rights("can_edit");
        // Eintrag zur Zeile selbst oder, im geschützten Ordner, zu A darüber
        for (sql, row) in inside_rows("A", "cA").into_iter().chain(inside_rows("A1", "cA")).chain(inside_rows("root", "c1")) {
            check(&base, EDITOR, &[&sql], &row).unwrap_or_else(|e| panic!("Bearbeiter abgelehnt: {sql}: {e}"));
        }
        for sql in inside("A", "cA").iter().chain(&inside("A1", "cA")) {
            check(&base, EDITOR, &[sql], "A").unwrap_or_else(|e| panic!("Bearbeiter mit Eintrag zu A abgelehnt: {sql}: {e}"));
        }
        // Gilt auch, wenn eine Zeile die ID anders schreibt
        let lower = "INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES ('neu', 'a', x'00', 't', 'x')";
        check(&base, EDITOR, &[lower], "a").expect("Verbindung in a (= A) abgelehnt");
        // Ein zweiter Ordner, dessen ID sich nur in Groß/Klein unterscheidet, wäre für den Client
        // derselbe: nicht anlegen
        let twin = "INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('e', 'root', x'00', 't', 'x')";
        assert!(check(&base, EDITOR, &[twin], "e").unwrap_err().contains("Groß"));
        // Auch wenn es schon einen Zwilling gibt: kein weiterer, weder zu ihm noch zu einem anderen
        let twinned = edit(&base, "can_edit_twinned", |c| {
            c.execute("INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('d', 'root', x'00', 't', 'x')", []).unwrap();
        });
        assert!(check(&twinned, EDITOR, &[twin], "e").unwrap_err().contains("Groß"));
        let twins3 = edit(&twinned, "can_edit_twins3", |c| {
            c.execute("INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('Xy', 'root', x'00', 't', 'x'), ('xy', 'root', x'00', 't', 'x')", []).unwrap();
        });
        let third = "INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('XY', 'root', x'00', 't', 'x')";
        assert!(check(&twins3, EDITOR, &[third], "XY").unwrap_err().contains("Groß"), "dritte Schreibweise angenommen");
        check(&twinned, EDITOR, &["UPDATE folders SET data = x'09' WHERE id = 'E'"], "E").expect("vorhandener Zwilling blockiert anderes");
        // Leser bleiben draußen, auch mit "darf ändern" in der Freigabe
        let reader = edit(&base, "can_edit_reader", |c| {
            c.execute("UPDATE users SET role = 'reader' WHERE id = ?1", [EDITOR]).unwrap();
        });
        assert!(check(&reader, EDITOR, &["UPDATE connections SET data = x'09' WHERE id = 'cA'"], "cA").unwrap_err().contains("Leser"));
    }

    #[test]
    fn move_out_of_protected_needs_both_rights() {
        let base = rights("move");
        for (sql, oid) in [
            ("UPDATE connections SET folder_id = 'B' WHERE id = 'cA'", "cA"),
            ("UPDATE connections SET folder_id = 'A' WHERE id = 'cB'", "cB"),
            ("UPDATE connections SET folder_id = 'root' WHERE id = 'cB'", "cB"),
            ("UPDATE credentials SET scope = 'B' WHERE id = 'kA'", "kA"),
            ("UPDATE folders SET parent_id = 'B' WHERE id = 'A1'", "A1"),
            ("UPDATE folders SET parent_id = 'root' WHERE id = 'H'", "H"),
            ("UPDATE folders SET parent_id = 'H' WHERE id = 'E'", "E"),
        ] {
            let err = check(&base, EDITOR, &[sql], oid).expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("geschützte"), "{sql}: {err}");
        }
        for (sql, oid) in [
            ("UPDATE connections SET folder_id = 'root' WHERE id = 'cA'", "cA"),
            ("UPDATE connections SET folder_id = 'A' WHERE id = 'c1'", "c1"),
            ("UPDATE credentials SET scope = 'root' WHERE id = 'kA'", "kA"),
            ("UPDATE folders SET parent_id = 'root' WHERE id = 'A1'", "A1"),
            ("UPDATE folders SET parent_id = 'A' WHERE id = 'E'", "E"),
        ] {
            check(&base, EDITOR, &[sql], oid).unwrap_or_else(|e| panic!("abgelehnt: {sql}: {e}"));
        }
        // Geschützte Ordner und Ordner mit geschützten darin verschieben nur Administratoren, wie
        // im Client; auch mit "darf ändern" in A selbst
        let in_b = edit(&base, "move_in_b", |c| {
            c.execute("UPDATE folders SET parent_id = 'B' WHERE id = 'A'", []).unwrap();
        });
        for (o, sql, oid) in [
            (&base, "UPDATE folders SET parent_id = 'H' WHERE id = 'A'", "A"),
            (&base, "UPDATE folders SET parent_id = 'B' WHERE id = 'A'", "A"),
            (&in_b, "UPDATE folders SET parent_id = 'root' WHERE id = 'A'", "A"),
            (&base, "UPDATE folders SET parent_id = 'A' WHERE id = 'D'", "D"),
        ] {
            let err = check(o, EDITOR, &[sql], oid).expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("Administrator"), "{sql}: {err}");
        }
        check(&base, ADMIN, &["UPDATE folders SET parent_id = 'A' WHERE id = 'D'"], "D").expect("Admin abgelehnt");
        // Ein ungeschützter Ordner braucht Rechte am alten und am neuen Elternordner
        let under_b = edit(&base, "move_under_b", |c| {
            c.execute("UPDATE folders SET parent_id = 'B' WHERE id = 'E'", []).unwrap();
        });
        assert!(check(&under_b, EDITOR, &["UPDATE folders SET parent_id = 'root' WHERE id = 'E'"], "E").unwrap_err().contains("geschützten Ordner"));
    }

    #[test]
    fn group_access_only_admin_except_own_rewrap() {
        let base = rights("ga");
        let own = format!("UPDATE group_access SET wrapped = x'99' WHERE folder_id = 'B' AND user_id = '{EDITOR}'");
        // Pflichtwechsel: eigene Freigaben an den neuen Box-Schlüssel, nur Spalte `wrapped`
        check(&base, EDITOR, &[&own], EDITOR).expect("eigene Freigabe neu verpackt: abgelehnt");
        // Auch als Leser
        let reader = edit(&base, "ga_reader", |c| {
            c.execute("UPDATE users SET role = 'reader' WHERE id = ?1", [EDITOR]).unwrap();
        });
        check(&reader, EDITOR, &[&own], EDITOR).expect("Leser: eigene Freigabe neu verpackt: abgelehnt");
        for sql in [
            format!("UPDATE group_access SET can_edit = 1 WHERE folder_id = 'B' AND user_id = '{EDITOR}'"),
            format!("UPDATE group_access SET wrapped = x'99', can_edit = 1 WHERE folder_id = 'B' AND user_id = '{EDITOR}'"),
            format!("UPDATE group_access SET wrapped = x'99', granted_at = 'x' WHERE folder_id = 'B' AND user_id = '{EDITOR}'"),
            format!("UPDATE group_access SET wrapped = x'99' WHERE folder_id = 'A' AND user_id = '{ADMIN}'"),
            format!("DELETE FROM group_access WHERE folder_id = 'B' AND user_id = '{EDITOR}'"),
            format!("INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES ('H', '{EDITOR}', x'00', 1, '{EDITOR}', 't')"),
        ] {
            let err = check(&base, EDITOR, &[&sql], EDITOR).expect_err(&format!("Bearbeiter angenommen: {sql}"));
            assert!(err.contains("Administrator"), "{sql}: {err}");
        }
        // Der Box-Schlüssel des Mitglieds muss gültig signiert sein, das Konto aktiv
        let unsigned = edit(&base, "ga_unsigned", |c| {
            c.execute("UPDATE users SET box_sig = x'00' WHERE id = ?1", [EDITOR]).unwrap();
        });
        let err = check(&unsigned, ADMIN, &[&format!("UPDATE group_access SET wrapped = x'77' WHERE folder_id = 'A' AND user_id = '{EDITOR}'")], "A").unwrap_err();
        assert!(err.contains("Box-Schlüssel"), "{err}");
        let grant_h = format!("INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES ('H', '{EDITOR}', x'00', 1, '{ADMIN}', 't')");
        assert!(check(&unsigned, ADMIN, &[&grant_h], "H").unwrap_err().contains("Box-Schlüssel"));
        let inactive = edit(&base, "ga_inactive", |c| {
            c.execute("UPDATE users SET active = 0 WHERE id = ?1", [EDITOR]).unwrap();
            c.execute("DELETE FROM group_access WHERE user_id = ?1", [EDITOR]).unwrap();
        });
        assert!(check(&inactive, ADMIN, &[&grant_h], "H").unwrap_err().contains("gesperrt"));
        let ghost = format!("INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES ('H', 'niemand', x'00', 0, '{ADMIN}', 't')");
        assert!(check(&base, ADMIN, &[&ghost], "H").is_err(), "Freigabe an ein unbekanntes Konto angenommen");
        // Nur "darf ändern" umstellen braucht keinen neuen Schlüssel, also auch keine Signatur
        check(&unsigned, ADMIN, &[&format!("UPDATE group_access SET can_edit = 0 WHERE user_id = '{EDITOR}'")], "A").expect("can_edit umstellen abgelehnt");
        check(&base, ADMIN, &[&grant_h], "H").expect("Admin: Freigabe abgelehnt");
    }

    #[test]
    fn demoted_must_leave_rings() {
        // Zweiter Administrator mit Freigaben
        let base = edit(&rights("demote"), "demote_admin", |c| {
            c.execute("UPDATE users SET role = 'admin' WHERE id = ?1", [EDITOR]).unwrap();
            c.execute("UPDATE group_access SET can_edit = 1 WHERE user_id = ?1", [EDITOR]).unwrap();
        });
        let leave = format!("DELETE FROM group_access WHERE user_id = '{EDITOR}'");
        for sql in [format!("UPDATE users SET role = 'editor' WHERE id = '{EDITOR}'"), format!("UPDATE users SET active = 0 WHERE id = '{EDITOR}'")] {
            let err = check(&base, ADMIN, &[&sql], EDITOR).expect_err(&format!("Freigaben behalten: {sql}"));
            assert!(err.contains("herabgestuft"), "{sql}: {err}");
            check(&base, ADMIN, &[&sql, &leave], EDITOR).unwrap_or_else(|e| panic!("{sql} mit Entzug abgelehnt: {e}"));
        }
        // Bearbeiter zum Leser: Freigaben bleiben (lesen), ohne "darf ändern"
        let editor = rights("demote_editor");
        let sqls = [format!("UPDATE users SET role = 'reader' WHERE id = '{EDITOR}'"), format!("UPDATE group_access SET can_edit = 0 WHERE user_id = '{EDITOR}'")];
        check(&editor, ADMIN, &[&sqls[0], &sqls[1]], EDITOR).expect("Bearbeiter zum Leser abgelehnt");
    }

    #[test]
    fn every_row_needs_covering_audit() {
        let base = rights("cover");
        let conn = "UPDATE connections SET data = x'09' WHERE id = 'cA'";
        let cred = "UPDATE credentials SET data = x'09' WHERE id = 'kA'";
        let sub = "UPDATE folders SET data = x'09' WHERE id = 'A1'";
        // Die Zeile selbst oder ein Ordner darüber
        let root = "UPDATE folders SET data = x'09' WHERE id = 'root'";
        let in_root = "UPDATE connections SET data = x'09' WHERE id = 'c1'";
        for (sql, oid) in [(conn, "cA"), (conn, "A"), (cred, "kA"), (cred, "A"), (sub, "A1"), (sub, "A"), (conn, "ca"), (root, "root"), (in_root, "c1")] {
            check(&base, EDITOR, &[sql], oid).unwrap_or_else(|e| panic!("{sql} mit Eintrag zu {oid} abgelehnt: {e}"));
        }
        // Die Wurzel deckt für Bearbeiter nur sich selbst ab, sonst genügte ein Eintrag zu ihr für alles
        for (sql, oid) in [(conn, "cB"), (conn, "A1"), (conn, "B"), (cred, "cA"), (sub, "E"), (sub, EDITOR), (conn, "root"), (in_root, "root"), (cred, "root")] {
            let err = check(&base, EDITOR, &[sql], oid).expect_err(&format!("{sql} mit Eintrag zu {oid} angenommen"));
            assert!(err.contains("Protokolleintrag"), "{sql}: {err}");
        }
        // Verschoben: alter oder neuer Stand
        check(&base, EDITOR, &["UPDATE folders SET parent_id = 'root' WHERE id = 'A1'"], "A").expect("alter Vorfahr abgelehnt");
        check(&base, EDITOR, &["UPDATE connections SET folder_id = 'E' WHERE id = 'cA'"], "E").expect("neuer Vorfahr abgelehnt");
        check(&base, EDITOR, &["UPDATE credentials SET scope = 'E' WHERE id = 'kA'"], "E").expect("neuer Bereich abgelehnt");
        // Ein Eintrag deckt nur seine Zeilen ab
        assert!(check(&base, EDITOR, &[conn, "UPDATE connections SET data = x'09' WHERE id = 'c1'"], "A").unwrap_err().contains("Protokolleintrag"));
        // Administratoren: ebenso, außer mit einem Sammeleintrag ohne Ordnerziel
        assert!(check(&base, ADMIN, &[conn], "cB").unwrap_err().contains("Protokolleintrag"));
        check(&base, ADMIN, &[conn, in_root], "root").expect("Admin mit Eintrag zur Wurzel abgelehnt");
        check(&base, ADMIN, &[conn, cred], "").expect("Admin mit Sammeleintrag abgelehnt");
        check(&base, ADMIN, &[conn, cred], ADMIN).expect("Admin mit Sammeleintrag abgelehnt");
        assert!(check(&base, EDITOR, &[conn], EDITOR).is_err(), "Bearbeiter mit Sammeleintrag angenommen");
    }

    #[test]
    fn scope_must_be_folder() {
        let base = rights("scope");
        for who in [EDITOR, ADMIN] {
            for sql in [
                "INSERT INTO credentials (id, scope, data, modified_at, modified_by) VALUES ('neu', 'nix', x'00', 't', 'x')",
                "INSERT INTO profiles (id, scope, data, modified_at, modified_by) VALUES ('neu', '', x'00', 't', 'x')",
                "UPDATE credentials SET scope = 'cA' WHERE id = 'kA'",
            ] {
                let err = check(&base, who, &[sql], "").expect_err(&format!("angenommen: {sql}"));
                assert!(err.contains("Bereich"), "{sql}: {err}");
            }
        }
        // Groß/Klein zählt nicht
        check(&base, EDITOR, &["INSERT INTO credentials (id, scope, data, modified_at, modified_by) VALUES ('neu', 'ROOT', x'00', 't', 'x')"], "neu").expect("Bereich ROOT abgelehnt");
    }

    #[test]
    fn editor_cannot_delete_folder_with_hidden_children() {
        let base = rights("del");
        for (sqls, oid) in [
            (vec!["DELETE FROM folders WHERE id = 'D'"], "D"),
            (vec!["DELETE FROM folders WHERE id = 'A1'", "UPDATE connections SET folder_id = 'A1' WHERE id = 'cA'"], "A"),
        ] {
            let err = check(&base, EDITOR, &sqls, oid).expect_err(&format!("angenommen: {sqls:?}"));
            // Eine Verbindung, die in den entfernten Ordner zeigt, fällt schon vorher auf
            assert!(err.contains("Administrator") || err.contains("vorhandenen Ordner"), "{sqls:?}: {err}");
        }
        // Auch Zugangsdaten halten ihren Bereich fest
        let scoped = edit(&base, "del_scoped", |c| {
            c.execute("INSERT INTO credentials (id, scope, data, modified_at, modified_by) VALUES ('kE', 'E', x'01', 't', 'admin')", []).unwrap();
        });
        assert!(check(&scoped, EDITOR, &["DELETE FROM folders WHERE id = 'E'"], "E").unwrap_err().contains("Administrator"));
        check(&base, EDITOR, &["DELETE FROM folders WHERE id = 'E'"], "E").expect("leeren Ordner löschen abgelehnt");
        check(&base, EDITOR, &["DELETE FROM folders WHERE id = 'A1'"], "A1").expect("leeren Unterordner löschen abgelehnt");
        // Mit allem, was darin liegt, zusammen geht es
        let sqls = ["UPDATE connections SET folder_id = 'E' WHERE id = 'c1'", "DELETE FROM connections WHERE id = 'c1'", "DELETE FROM folders WHERE id = 'E'"];
        check(&base, EDITOR, &sqls, "c1,E").expect("Ordner samt Inhalt löschen abgelehnt");
        check(&base, ADMIN, &["DELETE FROM folders WHERE id = 'D'"], "D").expect("Admin abgelehnt");
        // In den Papierkorb ebenso nur, wenn darunter nichts liegt, was das Konto nicht sieht (H)
        let bin = |f: &str| format!("UPDATE folders SET deleted = 1 WHERE id = '{f}'");
        assert!(check(&base, EDITOR, &[&bin("D")], "D").unwrap_err().contains("keinen Zugriff"));
        for f in ["E", "A1"] {
            check(&base, EDITOR, &[&bin(f)], f).unwrap_or_else(|e| panic!("{f} in den Papierkorb abgelehnt: {e}"));
        }
        check(&base, ADMIN, &[&bin("D")], "D").expect("Admin: Papierkorb abgelehnt");
    }

    /// Einen geschützten Ordner legen nur Administratoren in den Papierkorb, auch mit "darf
    /// ändern" nicht: endgültig entfernen dürften ihn Bearbeiter danach ohnehin nicht. Wieder
    /// herausholen darf der Bearbeiter, und ein endgültig entfernter Ordner nimmt beim
    /// Administrator seine Freigaben und seinen Eintrag in `rekey_pending` mit.
    #[test]
    fn only_admin_bins_protected_folder() {
        let base = rights("bin_protected");
        let bin = "UPDATE folders SET deleted = 1 WHERE id = 'A'";
        let err = check(&base, EDITOR, &[bin], "A").expect_err("Bearbeiter legt geschützten Ordner in den Papierkorb");
        assert!(err.contains("Administrator"), "{err}");
        check(&base, ADMIN, &[bin], "A").expect("Admin: Papierkorb abgelehnt");
        let binned = edit(&base, "bin_protected_binned", |c| {
            c.execute(bin, []).unwrap();
        });
        check(&binned, EDITOR, &["UPDATE folders SET deleted = 0 WHERE id = 'A'"], "A").expect("Wiederherstellen abgelehnt");
        let purge = [
            "DELETE FROM connections WHERE id = 'cA'",
            "DELETE FROM credentials WHERE id = 'kA'",
            "DELETE FROM folders WHERE id = 'A1'",
            "DELETE FROM folders WHERE id = 'A'",
            "DELETE FROM group_access WHERE folder_id = 'A'",
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('rekey_pending', '[\"B\"]')",
        ];
        check(&binned, ADMIN, &purge, "cA,kA,A1,A").expect("Admin: endgültig entfernen samt Freigaben abgelehnt");
    }

    // Persönliche Bereiche. `personal`: das Leser-Konto (Rolle Leser) nach dem eigenen
    // Kennwortwechsel (`own_key`) mit Bereich P, darin Unterordner P1, Verbindung cP, Zugangsdaten
    // kP und Einstellungen pP; Team-Ordner T mit Verbindung cT und Zugangsdaten kT; Bereich Q des
    // Admins (Gründungskonto, erster Schlüssel selbst bestätigt).
    const OWNER: &str = READER;
    const FOREIGN: &str = "persönlichen Bereich einer anderen Person";

    fn reader_key2() -> SigningKey {
        SigningKey::from_bytes(&[3; 32])
    }

    /// Womit das Leser-Konto unterschreibt: nach dem Kennwortwechsel mit dem neuen Schlüssel.
    fn newest_reader_key(c: &Connection) -> SigningKey {
        let pk: Vec<u8> = c.query_row("SELECT pubkey FROM user_keys WHERE user_id = ?1 ORDER BY rowid DESC LIMIT 1", [READER], |r| r.get(0)).unwrap();
        [reader_key2(), reader_key()].into_iter().find(|k| k.verifying_key().to_bytes()[..] == pk[..]).unwrap_or_else(reader_key)
    }

    /// Kennwortwechsel des Leser-Kontos: neuer Signierschlüssel, von ihm selbst bestätigt, der
    /// Box-Schlüssel damit signiert.
    fn own_key_of_reader(c: &Connection) {
        key_row(c, READER, &reader_key2(), READER, &reader_key());
        box_row(c, READER, &[0xb3; 32], &reader_key2());
    }

    /// Bereich `id` von `owner`, wie ihn der Client anlegt: Ordner und Freigabe.
    fn area_sqls(id: &str, owner: &str) -> [String; 2] {
        [
            format!("INSERT INTO folders (id, parent_id, sort, data, restricted, owner, modified_at, modified_by) VALUES ('{id}', 'root', -1, x'00', 1, '{owner}', 't', 'x')"),
            format!("INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES ('{id}', '{owner}', x'01', 1, '{owner}', 't')"),
        ]
    }

    fn personal_with(name: &str, own_key: bool, area: bool) -> TmpDb {
        edit(&team(name), &format!("{name}_personal"), |c| {
            if own_key {
                own_key_of_reader(c);
            }
            for sql in area_sqls("Q", ADMIN) {
                c.execute(&sql, []).unwrap();
            }
            c.execute_batch(
                "INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('T', 'root', x'00', 't', 'x');
                 INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES ('cT', 'T', x'01', 't', 'x');
                 INSERT INTO credentials (id, scope, data, modified_at, modified_by) VALUES ('kT', 'T', x'01', 't', 'x');",
            )
            .unwrap();
            if area {
                for sql in area_sqls("P", OWNER) {
                    c.execute(&sql, []).unwrap();
                }
                c.execute_batch(
                    "INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('P1', 'P', x'00', 't', 'x');
                     INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES ('cP', 'P', x'01', 't', 'x');
                     INSERT INTO credentials (id, scope, data, modified_at, modified_by) VALUES ('kP', 'P', x'01', 't', 'x');
                     INSERT INTO profiles (id, scope, data, modified_at, modified_by) VALUES ('pP', 'P', x'01', 't', 'x');",
                )
                .unwrap();
            }
        })
    }

    fn personal(name: &str) -> TmpDb {
        personal_with(name, true, true)
    }

    fn with_role(base: &Path, name: &str, role: &str) -> TmpDb {
        edit(base, name, |c| {
            c.execute("UPDATE users SET role = ?1 WHERE id = ?2", [role, READER]).unwrap();
        })
    }

    /// Bereich P samt allem darin entfernen (Verwerfen).
    const DISCARD_P: [&str; 6] = [
        "DELETE FROM connections WHERE id = 'cP'",
        "DELETE FROM credentials WHERE id = 'kP'",
        "DELETE FROM profiles WHERE id = 'pP'",
        "DELETE FROM folders WHERE id = 'P1'",
        "DELETE FROM folders WHERE id = 'P'",
        "DELETE FROM group_access WHERE folder_id = 'P'",
    ];

    #[test]
    fn personal_fixture_is_valid() {
        for p in [personal("pa_valid"), personal_with("pa_valid_nokey", false, true)] {
            verify_full(&open(&p)).expect("Testdatei ungültig");
        }
        assert!(open(&personal("pa_valid_key")).own_key(OWNER));
        assert!(!open(&personal_with("pa_valid_key2", false, true)).own_key(OWNER));
        assert!(open(&personal("pa_valid_founder")).own_key(ADMIN), "Gründungskonto");
    }

    /// Im eigenen Bereich schreibt jede Rolle, auch ein Leser; außerhalb gilt die Rolle.
    #[test]
    fn owner_changes_own_area_with_any_role() {
        let base = personal("pa_own");
        for (sql, row) in inside_rows("P", "cP").into_iter().chain(inside_rows("P1", "cP")) {
            check(&base, OWNER, &[&sql], &row).unwrap_or_else(|e| panic!("Leser im eigenen Bereich abgelehnt: {sql}: {e}"));
            check(&base, OWNER, &[&sql], "P").unwrap_or_else(|e| panic!("Leser mit Eintrag zum Bereich abgelehnt: {sql}: {e}"));
        }
        for sql in ["DELETE FROM credentials WHERE id = 'kP'", "UPDATE profiles SET data = x'05' WHERE id = 'pP'", "UPDATE folders SET deleted = 1 WHERE id = 'P1'"] {
            check(&base, OWNER, &[sql], "P").unwrap_or_else(|e| panic!("abgelehnt: {sql}: {e}"));
        }
        // Zugleich im Team: dort gilt die Rolle
        let both = ["UPDATE connections SET data = x'09' WHERE id = 'cP'", "UPDATE connections SET data = x'09' WHERE id = 'cT'"];
        assert!(check(&base, OWNER, &both, "cP,cT").unwrap_err().contains("Leser"));
        assert!(check(&base, OWNER, &["UPDATE connections SET data = x'09' WHERE id = 'cT'"], "cT").unwrap_err().contains("Leser"));
        // Als Bearbeiter geht beides
        let editor = with_role(&base, "pa_own_editor", "editor");
        check(&editor, OWNER, &both, "cP,cT").expect("Bearbeiter abgelehnt");
    }

    #[test]
    fn nobody_changes_foreign_area() {
        let base = personal("pa_foreign");
        // Auch kein Administrator, auch mit Sammeleintrag
        for (sql, row) in inside_rows("P", "cP").into_iter().chain(inside_rows("P1", "cP")) {
            for oid in [row.as_str(), "P", ""] {
                let err = check(&base, ADMIN, &[&sql], oid).expect_err(&format!("Admin im fremden Bereich angenommen: {sql}"));
                assert!(err.contains(FOREIGN), "{sql}: {err}");
            }
        }
        for sql in ["DELETE FROM credentials WHERE id = 'kP'", "UPDATE profiles SET data = x'05' WHERE id = 'pP'"] {
            assert!(check(&base, ADMIN, &[sql], "P").unwrap_err().contains(FOREIGN), "{sql}");
        }
        // Umgekehrt: der Bereich des Admins ist für das Leser-Konto tabu, auch als Bearbeiter
        let editor = with_role(&base, "pa_foreign_editor", "editor");
        for (sql, row) in inside_rows("Q", "cX").into_iter().filter(|(s, _)| !s.contains("'cX'")) {
            for who in [&base, &editor] {
                let err = check(who, OWNER, &[&sql], &row).expect_err(&format!("im Bereich des Admins angenommen: {sql}"));
                assert!(err.contains(FOREIGN), "{sql}: {err}");
            }
        }
        // Ausnahme: ein Administrator verwirft den Bereich eines Kontos, das er im selben Upload
        // entfernt oder das schon entfernt ist
        let gone = edit(&base, "pa_foreign_gone", |c| {
            c.execute("UPDATE users SET active = 0 WHERE id = ?1", [OWNER]).unwrap();
        });
        let remove = format!("UPDATE users SET removed = 1, wrapped_key = x'', wrapped_sign = x'', box_pub = NULL, box_sig = NULL WHERE id = '{OWNER}'");
        let mut with_remove: Vec<&str> = DISCARD_P.to_vec();
        with_remove.push(&remove);
        with_remove.push("DELETE FROM group_access WHERE user_id = 'b0000000-0000-4000-8000-000000000002'");
        check(&gone, ADMIN, &with_remove, "P").expect("Admin: Konto entfernen samt Bereich abgelehnt");
        assert!(check(&gone, ADMIN, &DISCARD_P, "P").unwrap_err().contains(FOREIGN), "Konto bleibt, Bereich weg");
        let removed = edit(&gone, "pa_foreign_removed", |c| {
            c.execute(&remove, []).unwrap();
        });
        check(&removed, ADMIN, &DISCARD_P, "P").expect("Admin: Bereich eines entfernten Kontos abgelehnt");
        // Löschen ja, ändern nicht
        assert!(check(&removed, ADMIN, &["UPDATE connections SET data = x'09' WHERE id = 'cP'"], "cP").unwrap_err().contains(FOREIGN));
        assert!(check(&removed, ADMIN, &["UPDATE connections SET folder_id = 'T' WHERE id = 'cP'"], "cP").unwrap_err().contains(FOREIGN));
    }

    #[test]
    fn area_creation_rules() {
        let base = personal_with("pa_new", true, false);
        let [folder, grant] = area_sqls("N", OWNER);
        // Jede Rolle legt den eigenen an, auch ein Leser
        check(&base, OWNER, &[&folder, &grant], "N").expect("Leser legt eigenen Bereich an: abgelehnt");
        check(&with_role(&base, "pa_new_editor", "editor"), OWNER, &[&folder, &grant], "N").expect("Bearbeiter: abgelehnt");
        // Gründungskonto (Admin) ebenso, sein erster Schlüssel ist selbst bestätigt
        let [qa, qg] = area_sqls("Q2", ADMIN);
        check(&team("pa_new_founder"), ADMIN, &[&qa, &qg], "Q2").expect("Gründungskonto legt Bereich an: abgelehnt");
        let folder_with = |restricted: i64, parent: &str, owner: &str| {
            format!("INSERT INTO folders (id, parent_id, data, restricted, owner, modified_at, modified_by) VALUES ('N', '{parent}', x'00', {restricted}, '{owner}', 't', 'x')")
        };
        let grant_with = |member: &str, can_edit: i64, by: &str| {
            format!("INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES ('N', '{member}', x'01', {can_edit}, '{by}', 't')")
        };
        for (sqls, why) in [
            (vec![folder_with(1, "root", ADMIN), grant_with(ADMIN, 1, ADMIN)], "für sich selbst"),
            (vec![folder_with(0, "root", OWNER), grant_with(OWNER, 1, OWNER)], "immer geschützt"),
            (vec![folder_with(1, "T", OWNER), grant_with(OWNER, 1, OWNER)], "immer geschützt"),
            (vec![folder_with(1, "root", OWNER)], "immer geschützt"),
            (vec![folder_with(1, "root", OWNER), grant_with(OWNER, 0, OWNER)], "immer geschützt"),
            (vec![folder_with(1, "root", OWNER), grant_with(OWNER, 1, ADMIN)], "Schlüssel"),
            (vec![folder_with(1, "root", OWNER), grant_with(OWNER, 1, OWNER), grant_with(ADMIN, 1, OWNER)], "Freigaben gibt es dort nicht"),
        ] {
            let refs: Vec<&str> = sqls.iter().map(|s| s.as_str()).collect();
            let err = check(&base, OWNER, &refs, "N").expect_err(&format!("angenommen: {sqls:?}"));
            assert!(err.contains(why), "{sqls:?}: {err}");
        }
        // Für ein anderes Konto legt auch ein Administrator keinen an
        let err = check(&base, ADMIN, &[&folder, &grant], "N").unwrap_err();
        assert!(err.contains("für sich selbst"), "{err}");
        // Höchstens einer je Konto
        let err = check(&personal("pa_new_second"), OWNER, &[&folder, &grant], "N").unwrap_err();
        assert!(err.contains("höchstens einen"), "{err}");
        assert!(check(&base, ADMIN, &[&qa, &qg], "Q2").unwrap_err().contains("höchstens einen"));
        // Erst nach dem eigenen Kennwortwechsel
        let err = check(&personal_with("pa_new_nokey", false, false), OWNER, &[&folder, &grant], "N").unwrap_err();
        assert!(err.contains("Kennwortwechsel"), "{err}");
    }

    /// Der Bereichsordner bleibt, wo er ist, und gehört immer seinem Besitzer. Verwerfen darf ihn
    /// nur der Besitzer selbst (gesperrter Bereich), mit jeder Rolle.
    #[test]
    fn area_stays_fixed() {
        let base = personal("pa_fixed");
        for sql in [
            "UPDATE folders SET parent_id = 'T' WHERE id = 'P'",
            "UPDATE folders SET parent_id = NULL WHERE id = 'P'",
            "UPDATE folders SET sort = 5 WHERE id = 'P'",
            "UPDATE folders SET deleted = 1 WHERE id = 'P'",
        ] {
            let err = check(&base, OWNER, &[sql], "P").expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("bleibt, wo er ist"), "{sql}: {err}");
        }
        assert!(check(&base, OWNER, &["UPDATE folders SET restricted = 0 WHERE id = 'P'"], "P").unwrap_err().contains("immer geschützt"));
        for (who, sql) in [
            (OWNER, format!("UPDATE folders SET owner = '{ADMIN}' WHERE id = 'P'")),
            (OWNER, "UPDATE folders SET owner = NULL WHERE id = 'P'".to_string()),
            (ADMIN, format!("UPDATE folders SET owner = '{ADMIN}' WHERE id = 'P'")),
            (ADMIN, format!("UPDATE folders SET owner = '{ADMIN}' WHERE id = 'T'")),
            (ADMIN, "UPDATE folders SET owner = 'x' WHERE id = 'root'".to_string()),
            (ADMIN, format!("UPDATE folders SET owner = '{}' WHERE id = 'P'", OWNER.to_uppercase())),
        ] {
            let err = check(&base, who, &[&sql], "P").expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("Besitzer"), "{sql}: {err}");
        }
        // Ein Ordner mit Besitzer weiter unten ist kein Bereich
        let deep = format!("INSERT INTO folders (id, parent_id, data, restricted, owner, modified_at, modified_by) VALUES ('f4', 'T', x'00', 1, '{ADMIN}', 't', 'x')");
        let grant = format!("INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES ('f4', '{ADMIN}', x'01', 1, '{ADMIN}', 't')");
        assert!(check(&personal_with("pa_fixed_deep", true, true), ADMIN, &[&deep, &grant], "f4").unwrap_err().contains("immer geschützt"));
        // Verwerfen: der Besitzer mit jeder Rolle, ein Administrator nicht (das Konto ist aktiv)
        check(&base, OWNER, &DISCARD_P, "P").expect("Besitzer verwirft eigenen Bereich: abgelehnt");
        assert!(check(&base, ADMIN, &DISCARD_P, "P").unwrap_err().contains(FOREIGN));
        // Nur ganz: die Freigabe bleibt, solange es den Bereich gibt
        let err = check(&base, OWNER, &["DELETE FROM group_access WHERE folder_id = 'P'"], "P").unwrap_err();
        assert!(err.contains("Freigabe des eigenen Bereichs"), "{err}");
    }

    #[test]
    fn no_moves_between_team_and_area() {
        let base = with_role(&personal("pa_move"), "pa_move_editor", "editor");
        for (sql, oid) in [
            ("UPDATE connections SET folder_id = 'P' WHERE id = 'cT'", "cT"),
            ("UPDATE connections SET folder_id = 'P1' WHERE id = 'c1'", "c1"),
            ("UPDATE credentials SET scope = 'P' WHERE id = 'kT'", "kT"),
            ("UPDATE folders SET parent_id = 'P' WHERE id = 'T'", "T"),
        ] {
            let err = check(&base, OWNER, &[sql], oid).expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("in einen persönlichen Bereich verschieben"), "{sql}: {err}");
        }
        for (sql, oid) in [
            ("UPDATE connections SET folder_id = 'T' WHERE id = 'cP'", "cP"),
            ("UPDATE folders SET parent_id = 'root' WHERE id = 'P1'", "P1"),
            ("UPDATE credentials SET scope = 'T' WHERE id = 'kP'", "kP"),
            ("UPDATE profiles SET scope = 'root' WHERE id = 'pP'", "pP"),
        ] {
            let err = check(&base, OWNER, &[sql], oid).expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("kopiert"), "{sql}: {err}");
        }
        // Auch ein Administrator nicht, auch nicht in den eigenen Bereich
        for (sql, oid) in [("UPDATE connections SET folder_id = 'Q' WHERE id = 'cT'", "cT"), ("UPDATE folders SET parent_id = 'Q' WHERE id = 'T'", "T")] {
            let err = check(&base, ADMIN, &[sql], oid).expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("in einen persönlichen Bereich verschieben"), "{sql}: {err}");
        }
        // Auch nicht über einen Ordner, der entfernt und unter gleicher ID im Bereich neu angelegt wird
        let swap = ["DELETE FROM folders WHERE id = 'T'", "INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('T', 'Q', x'00', 't', 'x')"];
        assert!(check(&base, ADMIN, &swap, "T,cT").unwrap_err().contains("verschieben"));
        // Innerhalb des Bereichs geht es
        for (sql, oid) in [
            ("UPDATE connections SET folder_id = 'P1' WHERE id = 'cP'", "cP"),
            ("UPDATE credentials SET scope = 'P1' WHERE id = 'kP'", "kP"),
            ("UPDATE folders SET parent_id = 'P1' WHERE id = 'neu'", "neu"),
        ] {
            let o = edit(&base, "pa_move_inside", |c| {
                c.execute("INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('neu', 'P', x'00', 't', 'x')", []).unwrap();
            });
            check(&o, OWNER, &[sql], oid).unwrap_or_else(|e| panic!("im Bereich verschieben abgelehnt: {sql}: {e}"));
        }
    }

    #[test]
    fn area_ring_only_for_owner() {
        let base = personal("pa_ring");
        let own_row = format!("folder_id = 'P' AND user_id = '{OWNER}'");
        // Neu verpacken (Pflichtwechsel) und Wiederherstellen: nur `wrapped`, "darf ändern" bleibt 1
        check(&base, OWNER, &[&format!("UPDATE group_access SET wrapped = x'99' WHERE {own_row}")], OWNER).expect("eigene Freigabe neu verpackt: abgelehnt");
        check(&base, OWNER, &[&format!("UPDATE group_access SET wrapped = x'98', can_edit = 1 WHERE {own_row}")], "P").expect("Wiederherstellen abgelehnt");
        let no_row = edit(&base, "pa_ring_norow", |c| {
            c.execute(&format!("DELETE FROM group_access WHERE {own_row}"), []).unwrap();
        });
        let [_, grant] = area_sqls("P", OWNER);
        check(&no_row, OWNER, &[&grant], "P").expect("Wiederherstellen ohne Zeile abgelehnt");
        for sql in [
            format!("UPDATE group_access SET can_edit = 0 WHERE {own_row}"),
            format!("UPDATE group_access SET wrapped = x'99', granted_by = '{ADMIN}' WHERE {own_row}"),
        ] {
            let err = check(&base, OWNER, &[&sql], "P").expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("Schlüssel"), "{sql}: {err}");
        }
        // Freigaben an andere gibt es nicht, auch nicht für Ordner darin, auch nicht vom Besitzer
        for folder in ["P", "P1"] {
            let sql = format!("INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES ('{folder}', '{ADMIN}', x'00', 1, '{OWNER}', 't')");
            for who in [OWNER, ADMIN] {
                let err = check(&base, who, &[&sql], folder).expect_err(&format!("angenommen: {sql}"));
                assert!(err.contains("Freigaben gibt es dort nicht"), "{sql}: {err}");
            }
        }
        // Die Zeile des Besitzers fasst niemand sonst an
        for sql in [format!("UPDATE group_access SET wrapped = x'99' WHERE {own_row}"), format!("DELETE FROM group_access WHERE {own_row}")] {
            let err = check(&base, ADMIN, &[&sql], "P").expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("kommt niemand hinein"), "{sql}: {err}");
        }
        // Ein älteres Programm nimmt beim Sperren, Herabstufen oder Zurücksetzen die Zeile
        // des Bereichs mit: abgelehnt, mit Hinweis auf das Update (ohne Kontoänderung ohne)
        let second = with_role(&base, "pa_ring_old_admin", "admin");
        for (sql, grant) in [
            (format!("UPDATE users SET active = 0 WHERE id = '{OWNER}'"), format!("DELETE FROM group_access WHERE {own_row}")),
            (format!("UPDATE users SET role = 'editor' WHERE id = '{OWNER}'"), format!("DELETE FROM group_access WHERE {own_row}")),
            (format!("UPDATE users SET must_change = 1, salt = x'77' WHERE id = '{OWNER}'"), format!("UPDATE group_access SET wrapped = x'99' WHERE {own_row}")),
        ] {
            let err = check(&second, ADMIN, &[&sql, &grant], OWNER).expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("kommt niemand hinein") && err.contains("Bitte Remoteject aktualisieren."), "{sql}: {err}");
            let err = check(&second, ADMIN, &[&grant], OWNER).expect_err(&format!("angenommen: {grant}"));
            assert!(!err.contains("aktualisieren"), "{grant}: {err}");
        }
        // Sperren und Herabstufen lassen die Zeile des Bereichs stehen
        check(&base, ADMIN, &[&format!("UPDATE users SET active = 0 WHERE id = '{OWNER}'")], OWNER).expect("Sperren mit Bereich abgelehnt");
        let second_admin = with_role(&base, "pa_ring_admin", "admin");
        check(&second_admin, ADMIN, &[&format!("UPDATE users SET role = 'editor' WHERE id = '{OWNER}'")], OWNER).expect("Herabstufen mit Bereich abgelehnt");
        // Andere Freigaben müssen dabei weiter weg
        let with_team_grant = edit(&second_admin, "pa_ring_team", |c| {
            c.execute(
                &format!("INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES ('T', '{OWNER}', x'01', 1, '{ADMIN}', 't')"),
                [],
            )
            .unwrap();
        });
        let err = check(&with_team_grant, ADMIN, &[&format!("UPDATE users SET role = 'editor' WHERE id = '{OWNER}'")], OWNER).unwrap_err();
        assert!(err.contains("herabgestuft"), "{err}");
    }

    #[test]
    fn recovery_only_by_owner() {
        let base = with_role(&personal("pa_recovery"), "pa_recovery_editor", "editor");
        let reader = personal("pa_recovery_reader");
        for sql in ["UPDATE folders SET recovery = x'01' WHERE id = 'P'", "UPDATE folders SET recovery_code = x'02' WHERE id = 'P'"] {
            check(&reader, OWNER, &[sql], "P").unwrap_or_else(|e| panic!("Besitzer (Leser): {sql}: {e}"));
        }
        let set = edit(&reader, "pa_recovery_set", |c| {
            c.execute("UPDATE folders SET recovery = x'01', recovery_code = x'02' WHERE id = 'P'", []).unwrap();
        });
        check(&set, OWNER, &["UPDATE folders SET recovery = NULL WHERE id = 'P'"], "P").expect("Besitzer entfernt recovery: abgelehnt");
        assert!(check(&set, ADMIN, &["UPDATE folders SET recovery = NULL WHERE id = 'P'"], "P").unwrap_err().contains(FOREIGN));
        check(&base, ADMIN, &["UPDATE folders SET recovery = x'01' WHERE id = 'Q'"], "Q").expect("Admin im eigenen Bereich: abgelehnt");
        for (who, sql) in [
            (OWNER, "UPDATE folders SET recovery = x'01' WHERE id = 'T'"),
            (OWNER, "UPDATE folders SET recovery_code = x'01' WHERE id = 'P1'"),
            (ADMIN, "UPDATE folders SET recovery_code = x'01' WHERE id = 'T'"),
            (ADMIN, "INSERT INTO folders (id, parent_id, data, recovery, modified_at, modified_by) VALUES ('neu', 'root', x'00', x'01', 't', 'x')"),
        ] {
            let err = check(&base, who, &[sql], "T,P1,neu").expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("Wiederherstellung"), "{sql}: {err}");
        }
    }

    /// Vor dem eigenen Kennwortwechsel (Schlüssel vom Administrator, etwa nach einem Reset) ändert
    /// das Konto nichts an seinem Bereich, auch nicht im selben Upload wie der Wechsel.
    #[test]
    fn own_area_needs_own_key() {
        let base = with_role(&personal_with("pa_key", false, true), "pa_key_editor", "editor");
        let own_row = format!("folder_id = 'P' AND user_id = '{OWNER}'");
        for sql in [
            "UPDATE connections SET data = x'09' WHERE id = 'cP'".to_string(),
            "INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES ('neu', 'P1', x'00', 't', 'x')".to_string(),
            "UPDATE folders SET recovery = x'01' WHERE id = 'P'".to_string(),
            format!("UPDATE group_access SET wrapped = x'99' WHERE {own_row}"),
        ] {
            let err = check(&base, OWNER, &[&sql], "P").expect_err(&format!("ohne eigenen Schlüssel angenommen: {sql}"));
            assert!(err.contains("Kennwortwechsel"), "{sql}: {err}");
        }
        let err = check(&base, OWNER, &DISCARD_P, "P").unwrap_err();
        assert!(err.contains("Kennwortwechsel"), "{err}");
        // Im Team gilt das nicht
        check(&base, OWNER, &["UPDATE connections SET data = x'09' WHERE id = 'cT'"], "cT").expect("Team ohne eigenen Schlüssel abgelehnt");
        // Wechsel und Änderung im selben Upload: maßgeblich ist der Stand davor
        let both = edit(&base, "pa_key_both", |c| {
            own_key_of_reader(c);
            c.execute("UPDATE connections SET data = x'09' WHERE id = 'cP'", []).unwrap();
            audit(c, OWNER, "leser", &reader_key(), "cP");
        });
        let err = verify_upload(&open(&base), &open(&both), OWNER).unwrap_err();
        assert!(err.contains("Kennwortwechsel"), "{err}");
        // Der Wechsel allein geht, danach auch der Bereich
        let changed = edit(&base, "pa_key_changed", |c| {
            own_key_of_reader(c);
            audit(c, OWNER, "leser", &reader_key(), OWNER);
        });
        verify_upload(&open(&base), &open(&changed), OWNER).expect("Kennwortwechsel abgelehnt");
        check(&changed, OWNER, &["UPDATE connections SET data = x'09' WHERE id = 'cP'"], "cP").expect("nach dem Wechsel abgelehnt");
        // `--check` nennt das Konto
        let problems = rollout_report(&open(&base));
        assert!(problems.iter().any(|m| m.contains("leser") && m.contains("persönlichen Bereich")), "{problems:?}");
        assert!(rollout_report(&open(&changed)).is_empty(), "{:?}", rollout_report(&open(&changed)));
    }

    /// Selbst bestätigter Schlüssel, aber der Pflichtwechsel ist noch offen (etwa eine neue
    /// Schlüsseldatei gleich nach dem Reset): der Schlüssel hängt noch am Startkennwort, also kein
    /// `own_key`. Erst der erledigte Pflichtwechsel, und zwar am Stand vor dem Upload.
    #[test]
    fn own_key_needs_forced_change_done() {
        let base = edit(&personal("pa_mc"), "pa_mc_open", |c| {
            c.execute("UPDATE users SET must_change = 1 WHERE id = ?1", [READER]).unwrap();
        });
        assert!(!open(&base).own_key(OWNER), "Pflichtwechsel offen");
        let inside = "UPDATE connections SET data = x'09' WHERE id = 'cP'";
        let err = check(&base, OWNER, &[inside], "cP").expect_err("vor dem Pflichtwechsel angenommen");
        assert!(err.contains("Kennwortwechsel"), "{err}");
        // Pflichtwechsel und Bereich im selben Upload: maßgeblich ist der Stand davor
        let both = edit(&base, "pa_mc_both", |c| {
            c.execute("UPDATE users SET must_change = 0 WHERE id = ?1", [READER]).unwrap();
            c.execute(inside, []).unwrap();
            audit(c, OWNER, "leser", &reader_key2(), "cP");
        });
        let err = verify_upload(&open(&base), &open(&both), OWNER).unwrap_err();
        assert!(err.contains("Kennwortwechsel"), "{err}");
        // Erst der Wechsel, danach der Bereich
        let done = edit(&base, "pa_mc_done", |c| {
            c.execute("UPDATE users SET must_change = 0 WHERE id = ?1", [READER]).unwrap();
            audit(c, OWNER, "leser", &reader_key2(), OWNER);
        });
        verify_upload(&open(&base), &open(&done), OWNER).expect("Pflichtwechsel abgelehnt");
        assert!(open(&done).own_key(OWNER));
        check(&done, OWNER, &[inside], "cP").expect("nach dem Pflichtwechsel abgelehnt");
    }

    /// Neue Schlüsselgeneration des Bereichs (neuer Code, neue Schlüsseldatei): alle Zeilen darin
    /// neu versiegelt, die eigene Freigabe neu verpackt, `recovery` und `recovery_code` neu, in
    /// einem Upload. Nur der Besitzer, und nur mit eigenem Schlüssel; kein Administrator.
    #[test]
    fn area_key_rotation_only_by_owner_with_own_key() {
        let own_row = format!("folder_id = 'P' AND user_id = '{OWNER}'");
        let grant = format!("UPDATE group_access SET wrapped = x'99' WHERE {own_row}");
        let rotate: [&str; 7] = [
            "UPDATE folders SET data = x'11', recovery = x'21', recovery_code = x'22' WHERE id = 'P'",
            "UPDATE folders SET data = x'12' WHERE id = 'P1'",
            "UPDATE connections SET data = x'13' WHERE id = 'cP'",
            "UPDATE credentials SET data = x'14' WHERE id = 'kP'",
            "UPDATE profiles SET data = x'15' WHERE id = 'pP'",
            &grant,
            "UPDATE folders SET recovery = NULL WHERE id = 'P'",
        ];
        // Als Leser und als Bearbeiter, mit und ohne Schlüsseldatei danach
        let reader = personal("pa_rotate_reader");
        let editor = with_role(&personal("pa_rotate"), "pa_rotate_editor", "editor");
        for base in [&reader, &editor] {
            check(base, OWNER, &rotate[..6], "P").expect("Neue Schlüsselgeneration des Besitzers abgelehnt");
            check(base, OWNER, &rotate, "P").expect("Neue Schlüsselgeneration ohne Schlüsseldatei abgelehnt");
        }
        // Ohne eigenen Schlüssel (nach Anlegen oder Reset, Startkennwort): nein
        let no_key = with_role(&personal_with("pa_rotate_nokey", false, true), "pa_rotate_nokey_editor", "editor");
        let err = check(&no_key, OWNER, &rotate[..6], "P").unwrap_err();
        assert!(err.contains("Kennwortwechsel"), "{err}");
        // Ein Administrator nie
        let err = check(&editor, ADMIN, &rotate[..6], "P").unwrap_err();
        assert!(err.contains(FOREIGN) || err.contains("kommt niemand hinein"), "{err}");
    }

    /// Dateien mit und ohne die Spalten `recovery`, `recovery_code` und `escrow` gelten, und eine, die sie
    /// nachrüstet (wie `add_late_columns` im Client), geht durch, auch von einem Leser.
    #[test]
    fn files_with_and_without_recovery_columns() {
        let old = team_with("norec", &old_schema());
        verify_full(&open(&old)).expect("Datei ohne recovery abgelehnt");
        let upgraded = edit(&old, "norec_up", |c| {
            c.execute_batch("ALTER TABLE folders ADD COLUMN recovery BLOB; ALTER TABLE folders ADD COLUMN recovery_code BLOB; ALTER TABLE folders ADD COLUMN escrow BLOB;")
                .unwrap();
        });
        verify_upload(&open(&old), &open(&upgraded), READER).expect("Nachrüstung abgelehnt");
        assert!(!unchanged(&open(&old), &open(&upgraded)));
        // Eine nach der anderen ebenso
        let half = edit(&old, "norec_half", |c| {
            c.execute_batch("ALTER TABLE folders ADD COLUMN recovery BLOB;").unwrap();
        });
        verify_upload(&open(&old), &open(&half), READER).expect("erste Spalte abgelehnt");
        verify_upload(&open(&half), &open(&upgraded), READER).expect("weitere Spalten abgelehnt");
        // Nachgerüstet sieht die Tabelle aus wie neu angelegt
        let fresh = open(&team("norec_fresh"));
        assert_eq!(norm_sql(&open(&upgraded).sql["folders"]), norm_sql(&fresh.sql["folders"]));
        // Wieder entfernen nicht
        assert!(check_columns(&open(&upgraded), &open(&old)).is_err());
    }

    /// Bearbeiter lassen den Baum ganz: die Wurzel bleibt Wurzel, ein Ordner oder eine Verbindung
    /// zeigt nur auf einen vorhandenen Ordner.
    #[test]
    fn editor_keeps_tree_whole() {
        let base = edit(&rights("whole"), "whole_flat", |c| {
            c.execute("UPDATE folders SET restricted = 0", []).unwrap();
        });
        let err = check(&base, EDITOR, &["UPDATE folders SET parent_id = 'E' WHERE id = 'root'"], "root").expect_err("Wurzel verschoben");
        assert!(err.contains("Wurzel"), "{err}");
        for (sql, oid) in [
            ("UPDATE folders SET parent_id = 'nix' WHERE id = 'E'", "E"),
            ("UPDATE folders SET parent_id = NULL WHERE id = 'E'", "E"),
            ("INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('neu', 'nix', x'00', 't', 'x')", "neu"),
            ("INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('neu', NULL, x'00', 't', 'x')", "neu"),
            ("UPDATE connections SET folder_id = 'nix' WHERE id = 'c1'", "c1"),
            ("INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES ('neu', 'nix', x'00', 't', 'x')", "neu"),
        ] {
            let err = check(&base, EDITOR, &[sql], oid).expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("vorhandenen Ordner"), "{sql}: {err}");
        }
        // Vorhandene Ordner, auch anders geschrieben oder im selben Upload angelegt
        for (sqls, oid) in [
            (vec!["UPDATE folders SET parent_id = 'd' WHERE id = 'E'"], "E"),
            (vec!["UPDATE connections SET folder_id = 'E' WHERE id = 'c1'"], "c1,E"),
            (
                vec![
                    "INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('neu', 'root', x'00', 't', 'x')",
                    "INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES ('cneu', 'neu', x'00', 't', 'x')",
                ],
                "neu,cneu",
            ),
            (vec!["UPDATE folders SET data = x'09' WHERE id = 'root'"], "root"),
        ] {
            check(&base, EDITOR, &sqls, oid).unwrap_or_else(|e| panic!("abgelehnt: {sqls:?}: {e}"));
        }
    }

    // Datenbankschlüssel erneuern: Zeilen neu versiegelt, neuer `key_check`, `old_keys`, `key_box`
    // an aktive Konten, bei einem gesperrten `wrapped_key` leer und `key_box` weg.
    const GONE: &str = "d0000000-0000-4000-8000-000000000005";

    /// Admin, Bearbeiter (das Leser-Konto) und ein gesperrtes Konto mit noch gültigem Zugang.
    fn rotation_base(name: &str) -> TmpDb {
        edit(&team(name), &format!("{name}_base"), |c| {
            c.execute("UPDATE users SET role = 'editor' WHERE id = ?1", [READER]).unwrap();
            user(c, GONE, "weg", "editor");
            c.execute("UPDATE users SET active = 0, wrapped_key = x'12', key_box = x'13' WHERE id = ?1", [GONE]).unwrap();
            c.execute("INSERT INTO meta (key, value) VALUES ('key_check', 'aa')", []).unwrap();
        })
    }

    fn rotation_sqls() -> Vec<String> {
        vec![
            "UPDATE connections SET data = x'77', version = version + 1 WHERE id = 'c1'".into(),
            "UPDATE folders SET data = x'77', version = version + 1 WHERE id = 'root'".into(),
            "UPDATE meta SET value = 'bb' WHERE key = 'key_check'".into(),
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('old_keys', 'cc')".into(),
            format!("UPDATE users SET key_box = x'31' WHERE id = '{ADMIN}'"),
            format!("UPDATE users SET key_box = x'32' WHERE id = '{READER}'"),
            format!("UPDATE users SET wrapped_key = x'', key_box = NULL WHERE id = '{GONE}'"),
        ]
    }

    #[test]
    fn rotation_by_admin_accepted() {
        let base = rotation_base("rot_admin");
        let sqls = rotation_sqls();
        let refs: Vec<&str> = sqls.iter().map(String::as_str).collect();
        // Der Sammeleintrag nennt die Wurzel, wie der Client
        check(&base, ADMIN, &refs, "root").expect("Erneuern durch den Admin abgelehnt");
    }

    /// Pausiert (2): darf nichts mehr hochladen, behält aber Freigaben, bekommt neue Schlüssel und
    /// sein Bereich lässt sich nicht übernehmen. Nicht der Superadmin und nicht der letzte Admin.
    #[test]
    fn paused_account_keeps_access_without_upload() {
        let base = rights("pause");
        let pause = format!("UPDATE users SET active = 2 WHERE id = '{EDITOR}'");
        check(&base, ADMIN, &[&pause], EDITOR).expect("Pausieren mit Freigaben abgelehnt");
        assert!(check(&base, ADMIN, &[&format!("UPDATE users SET active = 3 WHERE id = '{EDITOR}'")], EDITOR).is_err(), "unbekannter Status");
        assert!(check(&base, ADMIN, &[&format!("UPDATE users SET active = 2 WHERE id = '{ADMIN}'")], ADMIN).unwrap_err().contains("aktiver Administrator"));
        assert!(check(&base, EDITOR, &[&pause], EDITOR).is_err(), "Status ändert nur ein Administrator");

        let paused = edit(&base, "pause_on", |c| {
            c.execute(&pause, []).unwrap();
        });
        let db = open(&paused);
        assert_eq!((db.refusal(EDITOR), db.refusal(ADMIN), db.refusal("niemand")), (Some(Refusal::Paused), None, Some(Refusal::Blocked)));
        let write = "UPDATE folders SET data = x'09' WHERE id = 'E'";
        check(&base, EDITOR, &[write], "E").expect("aktiv darf er");
        assert!(check(&paused, EDITOR, &[write], "E").unwrap_err().contains("pausiert"));
        let wake = format!("UPDATE users SET active = 1 WHERE id = '{EDITOR}'");
        assert!(check(&paused, EDITOR, &[&wake], EDITOR).is_err(), "sich selbst aktivieren");
        check(&paused, ADMIN, &[&wake], EDITOR).expect("Aktivieren abgelehnt");
        // Neuer Ordnerschlüssel auch an das pausierte Konto, Sperren nur ohne Freigaben
        check(&paused, ADMIN, &[&format!("UPDATE group_access SET wrapped = x'77' WHERE folder_id = 'A' AND user_id = '{EDITOR}'")], "A").expect("Ring an ein pausiertes Konto abgelehnt");
        let block = format!("UPDATE users SET active = 0 WHERE id = '{EDITOR}'");
        assert!(check(&paused, ADMIN, &[&block], EDITOR).unwrap_err().contains("geschützten Ordnern"));
        check(&paused, ADMIN, &[&block, &format!("DELETE FROM group_access WHERE user_id = '{EDITOR}'")], EDITOR).expect("Sperren abgelehnt");

        // Datenbankschlüssel: das pausierte Konto bekommt den neuen
        let rot = edit(&rotation_base("pause_rot"), "pause_rot_on", |c| {
            c.execute("UPDATE users SET active = 2 WHERE id = ?1", [READER]).unwrap();
        });
        let sqls = rotation_sqls();
        check(&rot, ADMIN, &sqls.iter().map(String::as_str).collect::<Vec<_>>(), "root").expect("Erneuern mit pausiertem Konto abgelehnt");
        // Entfernen nur gesperrt
        let gone = format!("UPDATE users SET removed = 1, wrapped_key = x'', wrapped_sign = x'' WHERE id = '{READER}'");
        assert!(check(&rot, ADMIN, &[&gone], READER).is_err(), "pausiertes Konto entfernt");
    }

    #[test]
    fn rotation_by_editor_denied() {
        let base = rotation_base("rot_editor");
        let sqls = rotation_sqls();
        let refs: Vec<&str> = sqls.iter().map(String::as_str).collect();
        assert!(check(&base, READER, &refs, "root").is_err(), "Erneuern durch einen Bearbeiter angenommen");
        // Auch der Schlüsselkasten eines fremden Kontos allein
        let foreign = format!("UPDATE users SET key_box = x'31' WHERE id = '{ADMIN}'");
        assert!(check(&base, READER, &[&foreign], ADMIN).is_err(), "fremde key_box vom Bearbeiter angenommen");
        // Und der neue Prüfwert samt früheren Schlüsseln
        let meta = "UPDATE meta SET value = 'bb' WHERE key = 'key_check'";
        assert!(check(&base, READER, &[meta], "root").is_err(), "key_check vom Bearbeiter angenommen");
    }

    // Notfallschlüssel. Notfallschlüssel `n`: Box-Schlüssel beliebig (der Server prüft nur das
    // Präfix), Signierschlüssel echt (für `prev_sig`).
    fn esc_sign(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[0x40 + n; 32])
    }

    fn esc_box(n: u8) -> Vec<u8> {
        vec![0x50 + n; 32]
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// `meta.escrow` wie `write_stored` im Client: Notfallschlüssel `n` mit `prev_sig`, für `by`
    /// unterschrieben mit `key`.
    fn escrow_json(n: u8, prev_sig: &[u8], by: &str, key: &SigningKey) -> String {
        let (bx, sg) = (esc_box(n), esc_sign(n).verifying_key().to_bytes().to_vec());
        let sig = key.sign(&client_sha256(&[b"rdpm-escrow-admin", &bx, &sg, prev_sig])).to_bytes();
        serde_json::json!({"box": hex(&bx), "sign": hex(&sg), "prev_sig": hex(prev_sig), "by": by, "admin_sig": hex(&sig)}).to_string()
    }

    /// `prev_sig`: der Notfallschlüssel `old` unterschreibt den neuen `new`.
    fn escrow_prev(old: u8, new: u8) -> Vec<u8> {
        let sg = esc_sign(new).verifying_key().to_bytes().to_vec();
        esc_sign(old).sign(&client_sha256(&[b"rdpm-escrow", &esc_box(new), &sg])).to_bytes().to_vec()
    }

    fn set_escrow_sql(json: &str) -> String {
        format!("INSERT OR REPLACE INTO meta (key, value) VALUES ('escrow', '{json}')")
    }

    /// `folders.escrow` für den Notfallschlüssel `n` (Präfix sein Box-Schlüssel), Rest `fill`.
    fn escrow_blob(n: u8, fill: u8) -> String {
        format!("x'{}{}'", hex(&esc_box(n)), hex(&[fill; 80]))
    }

    fn refs(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }

    #[test]
    fn escrow_meta_rules() {
        let base = with_role(&team("esc_meta"), "esc_meta_editor", "editor");
        let first = set_escrow_sql(&escrow_json(1, &[], ADMIN, &admin_key()));
        check(&base, ADMIN, &[&first], "").expect("erstes Einrichten durch den Admin abgelehnt");
        let err = check(&base, READER, &[&first], "").expect_err("Bearbeiter richtet ein");
        assert!(err.contains("nur Administratoren"), "{err}");
        // Fremder Schlüssel, fremder Name, `prev_sig` beim ersten Einrichten, unvollständig
        for json in [
            escrow_json(1, &[], ADMIN, &reader_key()),
            escrow_json(1, &[], READER, &reader_key()),
            escrow_json(1, &[7; 64], ADMIN, &admin_key()),
            "{\"box\":\"00\"}".to_string(),
            "kein json".to_string(),
        ] {
            let err = check(&base, ADMIN, &[&set_escrow_sql(&json)], "").expect_err(&format!("angenommen: {json}"));
            assert!(err.contains("Notfallschlüssel"), "{json}: {err}");
        }
        // Wechseln nur mit der Unterschrift des bisherigen
        let set = edit(&base, "esc_meta_set", |c| {
            c.execute(&first, []).unwrap();
        });
        let change = |prev: &[u8]| set_escrow_sql(&escrow_json(2, prev, ADMIN, &admin_key()));
        for prev in [vec![], escrow_prev(2, 2), vec![7; 64]] {
            let err = check(&set, ADMIN, &[&change(&prev)], "").expect_err("Wechsel ohne passende prev_sig angenommen");
            assert!(err.contains("bisherige Notfalldatei"), "{err}");
        }
        check(&set, ADMIN, &[&change(&escrow_prev(1, 2))], "").expect("Wechsel mit prev_sig abgelehnt");
        // Auch mit richtiger `prev_sig` nur mit eigener Unterschrift
        let foreign = set_escrow_sql(&escrow_json(2, &escrow_prev(1, 2), ADMIN, &reader_key()));
        assert!(check(&set, ADMIN, &[&foreign], "").unwrap_err().contains("Notfallschlüssel"));
        // Entfernen nie
        for sql in ["DELETE FROM meta WHERE key = 'escrow'", "UPDATE meta SET value = '' WHERE key = 'escrow'"] {
            let err = check(&set, ADMIN, &[sql], "").expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains("entfernt niemand"), "{sql}: {err}");
        }
        // Neu bestätigen: ein zweiter Administrator unterschreibt denselben Schlüssel
        let two = with_role(&set, "esc_meta_two", "admin");
        let confirm = set_escrow_sql(&escrow_json(1, &[], READER, &reader_key()));
        check(&two, READER, &[&confirm], "").expect("Neu bestätigen abgelehnt");
        // Nicht im Namen eines anderen, und `prev_sig` bleibt dabei
        assert!(check(&two, ADMIN, &[&confirm], "").unwrap_err().contains("Notfallschlüssel"));
        let odd = set_escrow_sql(&escrow_json(1, &[7; 64], READER, &reader_key()));
        assert!(check(&two, READER, &[&odd], "").unwrap_err().contains("Notfallschlüssel"));
        // Unverändert eingetragen, anderes geändert: keine Prüfung
        check(&set, ADMIN, &["INSERT INTO meta (key, value) VALUES ('settings', 'abc')"], "").expect("Einstellungen abgelehnt");
    }

    /// `personal` mit Notfallschlüssel 1, eingerichtet vom Admin.
    fn personal_escrow(name: &str) -> TmpDb {
        edit(&personal(name), &format!("{name}_esc"), |c| {
            c.execute(&set_escrow_sql(&escrow_json(1, &[], ADMIN, &admin_key())), []).unwrap();
        })
    }

    fn set_folder_escrow(value: &str, id: &str) -> String {
        format!("UPDATE folders SET escrow = {value} WHERE id = '{id}'")
    }

    #[test]
    fn escrow_column_rules() {
        const RULE: &str = "Notfallzugriff";
        let base = personal_escrow("esc_col");
        check(&base, OWNER, &[&set_folder_escrow(&escrow_blob(1, 1), "P")], "P").expect("Besitzer hinterlegt: abgelehnt");
        check(&base, ADMIN, &[&set_folder_escrow(&escrow_blob(1, 1), "Q")], "Q").expect("Admin im eigenen Bereich: abgelehnt");
        // Falsches Präfix, nur das Präfix, zu kurz
        for value in [escrow_blob(2, 1), format!("x'{}'", hex(&esc_box(1))), "x'ab'".to_string()] {
            let err = check(&base, OWNER, &[&set_folder_escrow(&value, "P")], "P").expect_err(&format!("angenommen: {value}"));
            assert!(err.contains(RULE), "{value}: {err}");
        }
        // Nur am Bereich selbst, nicht am Unterordner oder im Team
        for (who, id) in [(OWNER, "P1"), (ADMIN, "T"), (ADMIN, "root")] {
            let err = check(&base, who, &[&set_folder_escrow(&escrow_blob(1, 1), id)], id).expect_err(&format!("angenommen: {id}"));
            assert!(err.contains(RULE), "{id}: {err}");
        }
        // Anlegen samt Hinterlegen in einem Upload
        let fresh = edit(&personal_with("esc_col_new", true, false), "esc_col_new_esc", |c| {
            c.execute(&set_escrow_sql(&escrow_json(1, &[], ADMIN, &admin_key())), []).unwrap();
        });
        let [folder, grant] = area_sqls("N", OWNER);
        check(&fresh, OWNER, &[&folder, &grant, &set_folder_escrow(&escrow_blob(1, 1), "N")], "N").expect("neuer Bereich mit Notfallzugriff abgelehnt");
        // Ohne Notfallschlüssel nichts
        let none = personal("esc_col_none");
        assert!(check(&none, OWNER, &[&set_folder_escrow(&escrow_blob(1, 1), "P")], "P").unwrap_err().contains(RULE));
        // Hinterlegt: neu hinterlegen ja, leeren nein; ein Administrator fasst ihn nicht an
        let stored = edit(&base, "esc_col_stored", |c| {
            c.execute(&set_folder_escrow(&escrow_blob(1, 1), "P"), []).unwrap();
        });
        check(&stored, OWNER, &[&set_folder_escrow(&escrow_blob(1, 2), "P")], "P").expect("neu hinterlegen abgelehnt");
        assert!(check(&stored, OWNER, &[&set_folder_escrow("NULL", "P")], "P").unwrap_err().contains(RULE));
        for value in [escrow_blob(1, 2), "NULL".to_string()] {
            assert!(check(&stored, ADMIN, &[&set_folder_escrow(&value, "P")], "P").unwrap_err().contains(FOREIGN), "{value}");
        }
        // Nach einem Wechsel des Notfallschlüssels für den neuen, nicht mehr für den alten
        let changed = edit(&stored, "esc_col_changed", |c| {
            c.execute(&set_escrow_sql(&escrow_json(2, &escrow_prev(1, 2), ADMIN, &admin_key())), []).unwrap();
        });
        check(&changed, OWNER, &[&set_folder_escrow(&escrow_blob(2, 1), "P")], "P").expect("für den neuen Notfallschlüssel abgelehnt");
        assert!(check(&changed, OWNER, &[&set_folder_escrow(&escrow_blob(1, 3), "P")], "P").unwrap_err().contains(RULE));
        // Verwerfen des Bereichs eines entfernten Kontos geht weiter, samt Notfallzugriff
        let removed = edit(&stored, "esc_col_removed", |c| {
            c.execute("UPDATE users SET active = 0 WHERE id = ?1", [OWNER]).unwrap();
            c.execute(&format!("UPDATE users SET removed = 1, wrapped_key = x'', wrapped_sign = x'', box_pub = NULL, box_sig = NULL WHERE id = '{OWNER}'"), []).unwrap();
        });
        check(&removed, ADMIN, &DISCARD_P, "P").expect("Verwerfen mit Notfallzugriff abgelehnt");
    }

    // Übernehmen. `takeover_base`: `personal_escrow`, P hinterlegt und mit Wiederherstellung, dazu
    // ein Bearbeiter `ed2`; das Leser-Konto (Besitzer von P) gesperrt oder aktiv.
    const ED2: &str = "e0000000-0000-4000-8000-000000000006";

    fn ed2_key() -> SigningKey {
        SigningKey::from_bytes(&[6; 32])
    }

    fn takeover_base(name: &str, active: bool) -> TmpDb {
        edit(&personal_escrow(name), &format!("{name}_tk"), |c| {
            c.execute(&format!("UPDATE folders SET escrow = {}, recovery = x'01', recovery_code = x'02' WHERE id = 'P'", escrow_blob(1, 1)), []).unwrap();
            user(c, ED2, "ed2", "editor");
            key_row(c, ED2, &ed2_key(), ADMIN, &admin_key());
            box_row(c, ED2, &[0xc4; 32], &ed2_key());
            if !active {
                c.execute("UPDATE users SET active = 0 WHERE id = ?1", [OWNER]).unwrap();
            }
        })
    }

    /// Übernehmen wie `takeover_personal_area` im Client: alles neu versiegelt, Besitzer,
    /// Wiederherstellung und Notfallzugriff leer, alle Freigaben neu, für den Admin.
    fn takeover_sqls() -> Vec<String> {
        vec![
            "UPDATE folders SET data = x'a1', version = version + 1, owner = NULL, recovery = NULL, recovery_code = NULL, escrow = NULL, restricted = 1 WHERE id = 'P'".into(),
            "UPDATE folders SET data = x'a2' WHERE id = 'P1'".into(),
            "UPDATE connections SET data = x'a3' WHERE id = 'cP'".into(),
            "UPDATE credentials SET data = x'a4' WHERE id = 'kP'".into(),
            "UPDATE profiles SET data = x'a5' WHERE id = 'pP'".into(),
            "DELETE FROM group_access WHERE folder_id = 'P'".into(),
            format!("INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES ('P', '{ADMIN}', x'01', 1, '{ADMIN}', 't')"),
        ]
    }

    fn grant_sql(folder: &str, member: &str) -> String {
        format!("INSERT OR REPLACE INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES ('{folder}', '{member}', x'01', 1, '{ADMIN}', 't')")
    }

    #[test]
    fn takeover_rules() {
        const RULE: &str = "übernommen";
        let base = takeover_base("tk", false);
        let sqls = takeover_sqls();
        check(&base, ADMIN, &refs(&sqls), "P").expect("Übernehmen abgelehnt");
        // Danach ein Ordner des Teams: der Admin ändert darin wie in jedem geschützten Ordner
        let after = change(&base, "tk_after", ADMIN, &refs(&sqls), "P");
        check(&after, ADMIN, &["UPDATE connections SET data = x'b1' WHERE id = 'cP'"], "cP").expect("nach dem Übernehmen abgelehnt");
        // Aktives Konto: nein
        let err = check(&takeover_base("tk_active", true), ADMIN, &refs(&sqls), "P").expect_err("Bereich eines aktiven Kontos übernommen");
        let paused = edit(&takeover_base("tk_paused", true), "tk_paused_on", |c| {
            c.execute("UPDATE users SET active = 2 WHERE id = ?1", [OWNER]).unwrap();
        });
        assert!(check(&paused, ADMIN, &refs(&sqls), "P").is_err(), "Bereich eines pausierten Kontos übernommen");
        assert!(err.contains("Besitzer"), "{err}");
        // Bearbeiter: nein
        let by_editor = edit(&base, "tk_editor", |c| {
            for sql in &sqls {
                c.execute(sql, []).unwrap();
            }
            audit(c, ED2, "ed2", &ed2_key(), "P");
        });
        assert!(verify_upload(&open(&base), &open(&by_editor), ED2).is_err(), "Bearbeiter übernimmt");
        // Abweichungen vom Übernehmen
        let tk_grant = format!("DELETE FROM group_access WHERE folder_id = 'P' AND user_id = '{ADMIN}'");
        for (extra, why) in [
            ("UPDATE folders SET parent_id = 'T' WHERE id = 'P'".to_string(), RULE),
            ("UPDATE folders SET sort = 3 WHERE id = 'P'".to_string(), "bleibt, wo er ist"),
            ("UPDATE folders SET deleted = 1 WHERE id = 'P'".to_string(), "bleibt, wo er ist"),
            (set_folder_escrow(&escrow_blob(1, 1), "P"), RULE),
            ("UPDATE folders SET recovery = x'01' WHERE id = 'P'".to_string(), RULE),
            ("UPDATE folders SET recovery_code = x'01' WHERE id = 'P'".to_string(), RULE),
            ("UPDATE folders SET restricted = 0 WHERE id = 'P'".to_string(), RULE),
            (grant_sql("P", OWNER), RULE),
            (grant_sql("P", ED2), RULE),
            (grant_sql("P1", ED2), RULE),
            (tk_grant, RULE),
            ("DELETE FROM connections WHERE id = 'cP'".to_string(), FOREIGN),
            ("UPDATE connections SET folder_id = 'T' WHERE id = 'cP'".to_string(), FOREIGN),
            ("UPDATE folders SET parent_id = 'T' WHERE id = 'P1'".to_string(), FOREIGN),
        ] {
            let mut all = sqls.clone();
            all.push(extra.clone());
            let err = check(&base, ADMIN, &refs(&all), "P,T").expect_err(&format!("angenommen: {extra}"));
            assert!(err.contains(why), "{extra}: {err}");
        }
        // Ein zweiter Administrator bekommt ebenso eine Freigabe
        let two = edit(&base, "tk_two", |c| {
            c.execute("UPDATE users SET role = 'admin' WHERE id = ?1", [ED2]).unwrap();
        });
        let mut all = sqls.clone();
        all.push(grant_sql("P", ED2));
        check(&two, ADMIN, &refs(&all), "P").expect("Freigabe für einen zweiten Admin abgelehnt");
        // Bereich eines gesperrten Administrators: übernommen ja, er selbst bekommt keine Freigabe
        let admin_owner = with_role(&base, "tk_admin_owner", "admin");
        check(&admin_owner, ADMIN, &refs(&sqls), "P").expect("Bereich eines gesperrten Admins abgelehnt");
        let mut all = sqls.clone();
        all.push(grant_sql("P", OWNER));
        assert!(check(&admin_owner, ADMIN, &refs(&all), "P").unwrap_err().contains(RULE));
    }

    // Superadmin. `sa_base`: `team` mit dem Leser-Konto als zweitem Administrator, Notfallschlüssel 1,
    // dem Superadmin SA (aktiviert mit `gen` 1, OTP eingerichtet) und dem geschützten Ordner G mit
    // Verbindung cG, freigegeben für den Admin und den Superadmin.
    const SA: &str = "f0000000-0000-4000-8000-000000000007";
    pub(crate) const DB_ID: &str = "c0000000-0000-4000-8000-000000000003";
    const SA_RULE: &str = "Superadmin";

    fn sa_key() -> SigningKey {
        SigningKey::from_bytes(&[7; 32])
    }

    fn sa_key2() -> SigningKey {
        SigningKey::from_bytes(&[8; 32])
    }

    /// `auth` wie `auth_of` in src/dbfile/superadmin.rs
    fn sa_auth(salt: &[u8], wrapped_key: &[u8]) -> Vec<u8> {
        client_sha256(&[b"rdpm-superadmin-auth", salt, wrapped_key])
    }

    /// `auth` der Zeile, wie `sa_row` sie anlegt
    fn sa_auth1() -> Vec<u8> {
        sa_auth(&[0x5a], &[0x5b])
    }

    /// `meta.superadmin` wie `write_entry` im Client: Konto `id`, unterschrieben mit `sign` über `db_id`.
    fn sa_json(id: &str, db_id: &str, gen: u64, auth: &[u8], sign: &SigningKey) -> String {
        let sig = sign.sign(&client_sha256(&[b"rdpm-superadmin", db_id.as_bytes(), id.as_bytes(), &gen.to_le_bytes(), auth])).to_bytes();
        serde_json::json!({"id": id, "gen": gen, "auth": hex(auth), "sig": hex(&sig)}).to_string()
    }

    fn set_sa_sql(json: &str) -> String {
        format!("INSERT OR REPLACE INTO meta (key, value) VALUES ('superadmin', '{json}')")
    }

    /// Gültiger Eintrag für SA mit Notfallschlüssel 1.
    fn sa_entry(gen: u64, auth: &[u8]) -> String {
        set_sa_sql(&sa_json(SA, DB_ID, gen, auth, &esc_sign(1)))
    }

    /// Konto SA wie `activate_superadmin`: Administrator mit Schlüsseldatei, Schlüssel vom Admin
    /// bestätigt, Box-Schlüssel selbst signiert.
    fn sa_row(c: &Connection) {
        c.execute(
            "INSERT INTO users (id, username, display_name, role, salt, wrapped_key, wrapped_sign, uses_keyfile, created_at)
             VALUES (?1, 'superadmin', 'Superadmin', 'admin', x'5a', x'5b', x'5c', 1, 't')",
            [SA],
        )
        .unwrap();
        key_row(c, SA, &sa_key(), ADMIN, &admin_key());
        box_row(c, SA, &[0xd5; 32], &sa_key());
    }

    fn sa_activate(c: &Connection) {
        sa_row(c);
        c.execute(&sa_entry(1, &sa_auth1()), []).unwrap();
    }

    fn sa_base(name: &str) -> TmpDb {
        edit(&team(name), &format!("{name}_sa"), |c| {
            c.execute("UPDATE users SET role = 'admin' WHERE id = ?1", [READER]).unwrap();
            c.execute(&set_escrow_sql(&escrow_json(1, &[], ADMIN, &admin_key())), []).unwrap();
            sa_activate(c);
            c.execute("UPDATE users SET otp_secret = x'61', otp_server = x'62' WHERE id = ?1", [SA]).unwrap();
            c.execute_batch(&format!(
                "INSERT INTO folders (id, parent_id, data, restricted, modified_at, modified_by) VALUES ('G', 'root', x'00', 1, 't', 'admin');
                 INSERT INTO connections (id, folder_id, data, modified_at, modified_by) VALUES ('cG', 'G', x'01', 't', 'admin');
                 INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES
                   ('G', '{ADMIN}', x'01', 1, '{ADMIN}', 't'), ('G', '{SA}', x'02', 1, '{ADMIN}', 't');"
            ))
            .unwrap();
        })
    }

    /// Prüft eine Fassung von `o`, die `f` ändert, mit einem Eintrag von `who` (Admin, Leser-Konto
    /// oder Superadmin) zu SA.
    fn sa_check(o: &Path, who: &str, f: impl FnOnce(&Connection)) -> Res<()> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let name = format!("sa_n{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let n = edit(o, &name, |c| {
            f(c);
            if who == ADMIN {
                audit(c, ADMIN, "admin", &admin_key(), SA);
            } else if who == SA {
                audit(c, SA, "superadmin", &sa_key(), SA);
            } else {
                audit(c, who, "leser", &reader_key(), SA);
            }
        });
        verify_upload(&open(o), &open(&n), who)
    }

    fn sa_update(set: &str) -> String {
        format!("UPDATE users SET {set} WHERE id = '{SA}'")
    }

    /// Neu einrichten wie `reset_superadmin`, durch das Leser-Konto (zweiter Admin): neuer
    /// Schlüssel, neue Anmeldedaten, OTP weg, Eintrag `gen` mit `auth`.
    fn sa_reset(c: &Connection, gen: u64, auth: &[u8]) {
        key_row(c, SA, &sa_key2(), READER, &reader_key());
        c.execute(
            &sa_update("salt = x'71', wrapped_key = x'72', wrapped_sign = x'73', wrapped_box = x'74', must_change = 0, uses_keyfile = 1, otp_secret = NULL, otp_server = NULL, key_box = NULL"),
            [],
        )
        .unwrap();
        box_row(c, SA, &[0xd6; 32], &sa_key2());
        c.execute(&sa_entry(gen, auth), []).unwrap();
    }

    #[test]
    fn superadmin_meta_rules() {
        // Vor dem Aktivieren: Notfallschlüssel 1, das Leser-Konto Bearbeiter
        let base = edit(&with_role(&team("sa_meta"), "sa_meta_ed", "editor"), "sa_meta_esc", |c| {
            c.execute(&set_escrow_sql(&escrow_json(1, &[], ADMIN, &admin_key())), []).unwrap();
        });
        sa_check(&base, ADMIN, sa_activate).expect("Aktivieren abgelehnt");
        let err = sa_check(&base, READER, sa_activate).expect_err("Bearbeiter aktiviert");
        assert!(err.contains("nur Administratoren"), "{err}");
        // Ohne oder mit falscher Unterschrift, aus einer anderen Datenbank, `auth` passt nicht zur Zeile
        let other_db = "c0000000-0000-4000-8000-000000000009";
        let unsigned = serde_json::json!({"id": SA, "gen": 1, "auth": hex(&sa_auth1()), "sig": ""}).to_string();
        for json in [
            unsigned,
            sa_json(SA, DB_ID, 1, &sa_auth1(), &esc_sign(2)),
            sa_json(SA, DB_ID, 1, &sa_auth1(), &admin_key()),
            sa_json(SA, other_db, 1, &sa_auth1(), &esc_sign(1)),
            sa_json(SA, DB_ID, 1, &sa_auth(&[0x5a], &[0x00]), &esc_sign(1)),
            sa_json(SA, DB_ID, 0, &sa_auth1(), &esc_sign(1)),
            "kein json".to_string(),
        ] {
            let err = sa_check(&base, ADMIN, |c| {
                sa_row(c);
                c.execute(&set_sa_sql(&json), []).unwrap();
            })
            .expect_err(&format!("angenommen: {json}"));
            assert!(err.contains(SA_RULE), "{json}: {err}");
        }
        // Ein vorhandenes Konto wird kein Superadmin, auch nicht mit gültiger Unterschrift
        let err = sa_check(&base, ADMIN, |c| {
            c.execute(&set_sa_sql(&sa_json(ADMIN, DB_ID, 1, &sa_auth(&[0], &[0]), &esc_sign(1))), []).unwrap();
        })
        .expect_err("vorhandenes Konto zum Superadmin gemacht");
        assert!(err.contains(SA_RULE), "{err}");
        // Kein zweites Konto `superadmin` und keins ohne Schlüsseldatei oder als Bearbeiter
        for set in ["uses_keyfile = 0", "role = 'editor'", "active = 0", "username = 'jemand'"] {
            let err = sa_check(&base, ADMIN, |c| {
                sa_activate(c);
                c.execute(&sa_update(set), []).unwrap();
            })
            .expect_err(&format!("angenommen: {set}"));
            assert!(err.contains(SA_RULE), "{set}: {err}");
        }

        // Aktiviert: `gen` sinkt nie, Entfernen nie, das Konto bleibt
        let set = sa_base("sa_meta_set");
        let gen2 = edit(&set, "sa_meta_gen2", |c| sa_reset(c, 2, &sa_auth(&[0x71], &[0x72])));
        let err = sa_check(&gen2, ADMIN, |c| {
            c.execute(&sa_entry(1, &sa_auth(&[0x71], &[0x72])), []).unwrap();
        })
        .expect_err("gen kleiner angenommen");
        assert!(err.contains(SA_RULE), "{err}");
        for sql in ["DELETE FROM meta WHERE key = 'superadmin'", "UPDATE meta SET value = '' WHERE key = 'superadmin'"] {
            let err = sa_check(&set, ADMIN, |c| {
                c.execute(sql, []).unwrap();
            })
            .expect_err(&format!("angenommen: {sql}"));
            assert!(err.contains(SA_RULE), "{sql}: {err}");
        }
        let err = sa_check(&set, ADMIN, |c| {
            c.execute(&set_sa_sql(&sa_json(ADMIN, DB_ID, 2, &sa_auth(&[0], &[0]), &esc_sign(1))), []).unwrap();
        })
        .expect_err("anderes Konto angenommen");
        assert!(err.contains(SA_RULE), "{err}");
        // Gleiche Generation mit anderen Anmeldedaten: nein
        let err = sa_check(&set, ADMIN, |c| {
            c.execute(&sa_entry(1, &sa_auth(&[0x71], &[0x72])), []).unwrap();
        })
        .expect_err("gleiche Generation mit neuem auth angenommen");
        assert!(err.contains(SA_RULE), "{err}");

        // Notfallschlüssel wechseln: nur mit neu unterschriebenem Eintrag (Konto, `gen`, `auth` bleiben)
        let change = set_escrow_sql(&escrow_json(2, &escrow_prev(1, 2), ADMIN, &admin_key()));
        let err = check(&set, ADMIN, &[&change], "").expect_err("Wechsel ohne neue Unterschrift angenommen");
        assert!(err.contains(SA_RULE), "{err}");
        let resigned = set_sa_sql(&sa_json(SA, DB_ID, 1, &sa_auth1(), &esc_sign(2)));
        check(&set, ADMIN, &[&change, &resigned], "").expect("Wechsel mit neuer Unterschrift abgelehnt");
        // Neu bestätigen durch den zweiten Administrator: der Eintrag bleibt gültig
        let confirm = set_escrow_sql(&escrow_json(1, &[], READER, &reader_key()));
        check(&set, READER, &[&confirm], "").expect("Neu bestätigen abgelehnt");
        // Ein Bearbeiter ändert den Eintrag nicht
        let ed = with_role(&set, "sa_meta_ed2", "editor");
        let err = sa_check(&ed, READER, |c| {
            c.execute(&resigned, []).unwrap();
        })
        .expect_err("Bearbeiter ändert den Eintrag");
        assert!(err.contains("nur Administratoren"), "{err}");
    }

    #[test]
    fn server_protects_superadmin() {
        let base = sa_base("sa_prot");
        // Kein anderes Konto ändert seine Zeile
        for set in [
            "role = 'editor'",
            "active = 0",
            "active = 0, removed = 1, wrapped_key = x'', wrapped_sign = x''",
            "display_name = 'Anders'",
            "salt = x'71', wrapped_key = x'72'",
            "otp_secret = NULL, otp_server = NULL",
            "uses_keyfile = 0",
            "required = 1",
            "must_change = 1",
        ] {
            for who in [READER, ADMIN] {
                let err = sa_check(&base, who, |c| {
                    c.execute(&sa_update(set), []).unwrap();
                })
                .expect_err(&format!("angenommen: {set}"));
                assert!(err.contains(SA_RULE), "{set}: {err}");
            }
        }
        // Zeile weg, fremder neuer Schlüssel ohne Neu-Einrichten
        let err = sa_check(&base, READER, |c| {
            c.execute("DELETE FROM users WHERE id = ?1", [SA]).unwrap();
        })
        .expect_err("Zeile entfernt");
        assert!(err.contains(SA_RULE), "{err}");
        let err = sa_check(&base, READER, |c| key_row(c, SA, &sa_key2(), READER, &reader_key())).expect_err("fremder Schlüssel angenommen");
        assert!(err.contains(SA_RULE), "{err}");
        // Datenbankschlüssel zustellen darf jeder Administrator
        sa_check(&base, READER, |c| {
            c.execute(&sa_update("key_box = x'31'"), []).unwrap();
        })
        .expect("key_box abgelehnt");

        // Neu einrichten: höheres `gen`, gültige Unterschrift, `auth` passt zur neuen Zeile
        let auth2 = sa_auth(&[0x71], &[0x72]);
        sa_check(&base, READER, |c| sa_reset(c, 2, &auth2)).expect("Neu einrichten abgelehnt");
        for (gen, auth) in [(2, sa_auth1()), (1, auth2.clone())] {
            let err = sa_check(&base, READER, |c| sa_reset(c, gen, &auth)).expect_err(&format!("angenommen: gen {gen}"));
            assert!(err.contains(SA_RULE), "gen {gen}: {err}");
        }
        // Auch dabei bleiben Rolle, Status, Anzeigename und Schlüsseldatei
        for set in ["role = 'editor'", "active = 0", "display_name = 'Anders'", "required = 1"] {
            let err = sa_check(&base, READER, |c| {
                sa_reset(c, 2, &auth2);
                c.execute(&sa_update(set), []).unwrap();
            })
            .expect_err(&format!("angenommen: {set}"));
            assert!(err.contains(SA_RULE), "{set}: {err}");
        }

        // Er selbst: Kennwort samt neuem Schlüssel, Anzeigename, OTP, verlangte Faktoren
        sa_check(&base, SA, |c| {
            key_row(c, SA, &sa_key2(), SA, &sa_key());
            box_row(c, SA, &[0xd6; 32], &sa_key2());
            c.execute(&sa_update("salt = x'81', wrapped_key = x'82', wrapped_sign = x'83', wrapped_box = x'84'"), []).unwrap();
        })
        .expect("eigenes Kennwort abgelehnt");
        for set in ["display_name = 'Notfall'", "otp_secret = NULL, otp_server = NULL", "required = 3"] {
            sa_check(&base, SA, |c| {
                c.execute(&sa_update(set), []).unwrap();
            })
            .unwrap_or_else(|e| panic!("abgelehnt: {set}: {e}"));
        }
        // Schlüsseldatei abschalten, Rolle und Status ändern auch er nicht
        for set in ["uses_keyfile = 0", "role = 'editor'", "active = 0"] {
            let err = sa_check(&base, SA, |c| {
                c.execute(&sa_update(set), []).unwrap();
            })
            .expect_err(&format!("angenommen: {set}"));
            assert!(err.contains(SA_RULE), "{set}: {err}");
        }

        // Ungültiger Eintrag (aus einer anderen Datenbank): kein Schutz, wie im Client
        let copied = edit(&base, "sa_prot_copied", |c| {
            c.execute(&set_sa_sql(&sa_json(SA, "c0000000-0000-4000-8000-000000000009", 1, &sa_auth1(), &esc_sign(1))), []).unwrap();
        });
        sa_check(&copied, READER, |c| {
            c.execute(&sa_update("display_name = 'Anders'"), []).unwrap();
        })
        .expect("ungültiger Eintrag schützt");
    }

    #[test]
    fn superadmin_grants_rules() {
        let base = sa_base("sa_grants");
        let del = format!("DELETE FROM group_access WHERE folder_id = 'G' AND user_id = '{SA}'");
        // Entfernt, während der Ordner bleibt: auch im Papierkorb, auch beim Neuschreiben der Freigaben
        let all_but = ["DELETE FROM group_access WHERE folder_id = 'G'".to_string(), grant_sql("G", ADMIN)];
        for sqls in [vec![del.clone()], vec![del.clone(), "UPDATE folders SET deleted = 1 WHERE id = 'G'".into()], all_but.to_vec()] {
            for who in [ADMIN, READER] {
                let err = check(&base, who, &refs(&sqls), "G").expect_err(&format!("angenommen: {sqls:?}"));
                assert!(err.contains(SA_RULE), "{sqls:?}: {err}");
            }
        }
        // Ordner gelöscht samt Freigaben, Schutz aufgehoben (dann sieht er ihn ohne Freigabe)
        let purge = ["DELETE FROM connections WHERE id = 'cG'", "DELETE FROM folders WHERE id = 'G'", "DELETE FROM group_access WHERE folder_id = 'G'"];
        check(&base, ADMIN, &purge, "G").expect("Ordner löschen abgelehnt");
        check(&base, ADMIN, &["UPDATE folders SET restricted = 0 WHERE id = 'G'", "DELETE FROM group_access WHERE folder_id = 'G'"], "G").expect("Schutz aufheben abgelehnt");
        // Neu verpackt, neu geschrieben, neu angelegt
        let rewrap = format!("UPDATE group_access SET wrapped = x'09' WHERE folder_id = 'G' AND user_id = '{SA}'");
        check(&base, ADMIN, &[&rewrap], "G").expect("Neuverpacken abgelehnt");
        let regrant = ["DELETE FROM group_access WHERE folder_id = 'G'".to_string(), grant_sql("G", ADMIN), grant_sql("G", SA)];
        check(&base, ADMIN, &refs(&regrant), "G").expect("Freigaben neu schreiben abgelehnt");
        let fresh = [
            "INSERT INTO folders (id, parent_id, data, restricted, modified_at, modified_by) VALUES ('G2', 'root', x'00', 1, 't', 'admin')".to_string(),
            grant_sql("G2", ADMIN),
            grant_sql("G2", SA),
        ];
        check(&base, ADMIN, &refs(&fresh), "G2").expect("neue Freigabe abgelehnt");
        // Beim Neu-Einrichten fallen Freigaben weg, deren Ring der handelnde Admin nicht hat
        sa_check(&base, READER, |c| {
            sa_reset(c, 2, &sa_auth(&[0x71], &[0x72]));
            c.execute(&del, []).unwrap();
        })
        .expect("Neu einrichten ohne Freigabe abgelehnt");
        // Er selbst darf seine Freigabe abgeben
        sa_check(&base, SA, |c| {
            c.execute(&del, []).unwrap();
        })
        .expect("eigene Freigabe abgeben abgelehnt");
    }

    // Persönliche Einstellungen (`user_prefs`), wie sie der Client schreibt (`update_own_prefs`
    // in src/dbfile/prefs.rs)

    /// `prefs_msg` des Clients, unabhängig von verify.rs nachgebaut.
    fn client_prefs_msg(db_id: &str, user_id: &str, data: &[u8]) -> Vec<u8> {
        client_sha256(&[b"rdpm-prefs", db_id.as_bytes(), user_id.as_bytes(), data])
    }

    /// Legt `user_prefs` bei Bedarf an wie der Client und schreibt die Zeile `user` mit `data`,
    /// unterschrieben mit `key` über `db_id`.
    pub(crate) fn prefs_row_with(c: &Connection, user: &str, key: &SigningKey, db_id: &str, data: &[u8]) {
        c.execute_batch(&PREFS_TABLE.replacen("CREATE TABLE", "CREATE TABLE IF NOT EXISTS", 1)).unwrap();
        let sig = key.sign(&client_prefs_msg(db_id, user, data)).to_bytes().to_vec();
        c.execute(
            "INSERT INTO user_prefs (user_id, data, sig, modified_at) VALUES (?1, ?2, ?3, '2026-12-14 10:00:00')
             ON CONFLICT(user_id) DO UPDATE SET data = excluded.data, sig = excluded.sig, modified_at = excluded.modified_at",
            params![user, data, sig],
        )
        .unwrap();
    }

    /// Korrekt unterschriebene Zeile `user` in dieser Datenbank.
    fn prefs_row(c: &Connection, user: &str, key: &SigningKey) {
        prefs_row_with(c, user, key, DB_ID, &[0x51; 40]);
    }

    /// `verify_upload` lehnt ab, mit `why` in der Meldung.
    fn prefs_denied(o: &Path, n: &Path, uid: &str, why: &str, case: &str) {
        let err = verify_upload(&open(o), &open(n), uid).expect_err(case);
        assert!(err.contains(why), "{case}: {err}");
    }

    #[test]
    fn prefs_own_row_without_audit() {
        let base = team("pf_own_o");
        // Anlegen, mit jeder Rolle, ohne Protokolleintrag
        let added = edit(&base, "pf_own_add", |c| prefs_row(c, READER, &reader_key()));
        verify_upload(&open(&base), &open(&added), READER).expect("eigene Zeile anlegen abgelehnt");
        let admin_own = edit(&base, "pf_own_admin", |c| prefs_row(c, ADMIN, &admin_key()));
        verify_upload(&open(&base), &open(&admin_own), ADMIN).expect("eigene Zeile des Admins abgelehnt");
        // Ändern
        let changed = edit(&added, "pf_own_chg", |c| prefs_row_with(c, READER, &reader_key(), DB_ID, &[0x52; 48]));
        verify_upload(&open(&added), &open(&changed), READER).expect("eigene Zeile ändern abgelehnt");
        // Löschen
        let removed = edit(&changed, "pf_own_del", |c| {
            c.execute("DELETE FROM user_prefs WHERE user_id = ?1", [READER]).unwrap();
        });
        verify_upload(&open(&changed), &open(&removed), READER).expect("eigene Zeile löschen abgelehnt");
        // Die eigene ID anders geschrieben ist eine zweite Zeile, keine eigene
        let upper = edit(&base, "pf_own_upper", |c| prefs_row(c, &READER.to_uppercase(), &reader_key()));
        prefs_denied(&base, &upper, READER, "Konto selbst", "eigene ID in Großbuchstaben angenommen");
        let extra = edit(&added, "pf_own_extra", |c| prefs_row(c, &READER.to_uppercase(), &reader_key()));
        prefs_denied(&added, &extra, READER, "Konto selbst", "Zusatzzeile in Großbuchstaben angenommen");
    }

    /// Jede Spalte mit ihrem Typ: der Client liest `data`/`sig` als BLOB und `user_id`/`modified_at`
    /// als Text, eine Zeile mit anderem Typ legte sonst jedes Schreiben aller Konten lahm.
    #[test]
    fn prefs_wrong_type_denied() {
        let base = team("pf_type_o");
        let cases: [(&str, &str); 3] = [
            ("pf_type_data", "UPDATE user_prefs SET data = CAST(data AS TEXT)"),
            ("pf_type_sig", "UPDATE user_prefs SET sig = hex(sig)"),
            ("pf_type_mod", "UPDATE user_prefs SET modified_at = x'00'"),
        ];
        for (name, sql) in cases {
            let n = edit(&base, name, |c| {
                prefs_row(c, READER, &reader_key());
                c.execute(sql, []).unwrap();
            });
            prefs_denied(&base, &n, READER, "Datentyp", name);
        }
        // `data` als Text mit gültiger Unterschrift über dieselben Bytes
        let text_data = edit(&base, "pf_type_text_sig", |c| {
            prefs_row_with(c, READER, &reader_key(), DB_ID, b"klartext");
            let sig = reader_key().sign(&client_prefs_msg(DB_ID, READER, b"klartext")).to_bytes().to_vec();
            c.execute("UPDATE user_prefs SET data = 'klartext', sig = ?1", params![sig]).unwrap();
        });
        prefs_denied(&base, &text_data, READER, "Datentyp", "data als Text mit gültiger Unterschrift");
        // Auch beim Ändern einer bestehenden Zeile
        let has = edit(&base, "pf_type_has", |c| prefs_row(c, READER, &reader_key()));
        let changed = edit(&has, "pf_type_chg", |c| {
            c.execute("UPDATE user_prefs SET modified_at = x'00'", []).unwrap();
        });
        prefs_denied(&has, &changed, READER, "Datentyp", "modified_at als BLOB beim Ändern");
    }

    #[test]
    fn prefs_foreign_row_denied() {
        let base = team("pf_foreign_o");
        // Auch korrekt mit dem Schlüssel des Lesers unterschrieben: der Admin schreibt sie nicht
        let foreign = edit(&base, "pf_foreign_add", |c| prefs_row(c, READER, &reader_key()));
        prefs_denied(&base, &foreign, ADMIN, "Konto selbst", "fremde Zeile vom Admin angenommen");
        let with_audit = edit(&base, "pf_foreign_audit", |c| {
            prefs_row(c, READER, &reader_key());
            audit(c, ADMIN, "admin", &admin_key(), READER);
        });
        prefs_denied(&base, &with_audit, ADMIN, "Konto selbst", "fremde Zeile mit Eintrag angenommen");
        // Eine bestehende fremde Zeile ändert und löscht er auch nicht
        let has = edit(&base, "pf_foreign_has", |c| prefs_row(c, READER, &reader_key()));
        let changed = edit(&has, "pf_foreign_chg", |c| prefs_row_with(c, READER, &reader_key(), DB_ID, &[0x53; 40]));
        prefs_denied(&has, &changed, ADMIN, "Konto selbst", "fremde Zeile geändert");
        let removed = edit(&has, "pf_foreign_del", |c| {
            c.execute("DELETE FROM user_prefs", []).unwrap();
        });
        prefs_denied(&has, &removed, ADMIN, "Konto selbst", "fremde Zeile gelöscht");
        // Und der Leser nicht die des Admins
        let reverse = edit(&base, "pf_foreign_rev", |c| prefs_row(c, ADMIN, &admin_key()));
        prefs_denied(&base, &reverse, READER, "Konto selbst", "Zeile des Admins vom Leser angenommen");
    }

    #[test]
    fn prefs_bad_sig_denied() {
        let base = team("pf_sig_o");
        // Falsche Unterschrift: Schlüssel eines anderen Kontos, und kaputte Bytes
        let wrong = edit(&base, "pf_sig_wrong", |c| prefs_row(c, READER, &admin_key()));
        prefs_denied(&base, &wrong, READER, "Unterschrift", "fremder Schlüssel angenommen");
        let garbage = edit(&base, "pf_sig_garbage", |c| {
            prefs_row(c, READER, &reader_key());
            c.execute("UPDATE user_prefs SET sig = x'00'", []).unwrap();
        });
        prefs_denied(&base, &garbage, READER, "Unterschrift", "kaputte Unterschrift angenommen");
        // Unterschrift passt, aber `data` danach getauscht
        let swapped = edit(&base, "pf_sig_swap", |c| {
            prefs_row(c, READER, &reader_key());
            c.execute("UPDATE user_prefs SET data = x'99'", []).unwrap();
        });
        prefs_denied(&base, &swapped, READER, "Unterschrift", "getauschte Daten angenommen");
        // Älterer eigener Schlüssel: nach dem Kennwortwechsel gilt nur der neueste
        let changed_pw = edit(&base, "pf_sig_pw", own_key_of_reader);
        let old_key = edit(&changed_pw, "pf_sig_old", |c| prefs_row(c, READER, &reader_key()));
        prefs_denied(&changed_pw, &old_key, READER, "Unterschrift", "älterer Schlüssel angenommen");
        let new_key = edit(&changed_pw, "pf_sig_new", |c| prefs_row(c, READER, &reader_key2()));
        verify_upload(&open(&changed_pw), &open(&new_key), READER).expect("neuester Schlüssel abgelehnt");
        // Aus einer anderen Datenbank kopiert
        let other_db = edit(&base, "pf_sig_db", |c| prefs_row_with(c, READER, &reader_key(), "d0000000-0000-4000-8000-000000000004", &[0x51; 40]));
        prefs_denied(&base, &other_db, READER, "Unterschrift", "Zeile einer anderen Datenbank angenommen");
    }

    #[test]
    fn prefs_with_other_change_needs_audit() {
        let base = team("pf_audit_o");
        let conn = "UPDATE connections SET data = x'07' WHERE id = 'c1'";
        let without = edit(&base, "pf_audit_none", |c| {
            prefs_row(c, ADMIN, &admin_key());
            c.execute(conn, []).unwrap();
        });
        let err = verify_upload(&open(&base), &open(&without), ADMIN).unwrap_err();
        assert!(err.contains("Protokolleintrag"), "{err}");
        let with = edit(&base, "pf_audit_with", |c| {
            prefs_row(c, ADMIN, &admin_key());
            c.execute(conn, []).unwrap();
            audit(c, ADMIN, "admin", &admin_key(), "c1");
        });
        verify_upload(&open(&base), &open(&with), ADMIN).expect("mit passendem Eintrag abgelehnt");
        // Ebenso eine Kontoänderung neben der eigenen Zeile
        let account = edit(&base, "pf_audit_acc", |c| {
            prefs_row(c, READER, &reader_key());
            c.execute("UPDATE users SET salt = x'11' WHERE id = ?1", [READER]).unwrap();
        });
        assert!(verify_upload(&open(&base), &open(&account), READER).unwrap_err().contains("Protokolleintrag"));
    }

    #[test]
    fn prefs_late_table_accepted() {
        let base = team("pf_late_o");
        // Leer angelegt, wörtlich und so, wie der Client es tut (`IF NOT EXISTS`)
        for (name, sql) in [("pf_late_exact", PREFS_TABLE.to_string()), ("pf_late_client", PREFS_TABLE.replacen("CREATE TABLE", "CREATE TABLE IF NOT EXISTS", 1))] {
            let n = edit(&base, name, |c| c.execute_batch(&sql).unwrap());
            check_columns(&open(&base), &open(&n)).expect("Tabelle abgelehnt");
            verify_upload(&open(&base), &open(&n), READER).expect("leere Tabelle abgelehnt");
        }
        for bad in [
            format!("{PREFS_TABLE} WITHOUT ROWID"),
            PREFS_TABLE.replace("modified_at TEXT NOT NULL", "modified_at TEXT NOT NULL, CHECK (length(data) < 5)"),
            PREFS_TABLE.replace("user_id TEXT PRIMARY KEY", "user_id TEXT PRIMARY KEY COLLATE NOCASE"),
        ] {
            let n = edit(&base, "pf_late_bad", |c| c.execute_batch(&bad).unwrap());
            // `WITHOUT ROWID` lässt schon `Db::open` scheitern, das andere `check_columns`
            assert!(Db::open(&n).and_then(|n| check_columns(&open(&base), &n)).is_err(), "angenommen: {bad}");
        }
        // Einmal da, bleibt sie
        let has = edit(&base, "pf_late_has", |c| prefs_row(c, READER, &reader_key()));
        let dropped = edit(&has, "pf_late_drop", |c| c.execute_batch("DROP TABLE user_prefs").unwrap());
        assert!(verify_upload(&open(&has), &open(&dropped), READER).is_err(), "Tabelle entfernt");
    }

    #[test]
    fn prefs_change_is_a_change() {
        let base = edit(&team("pf_same_o"), "pf_same_has", |c| prefs_row(c, READER, &reader_key()));
        let copy = edit(&base, "pf_same_copy", |_| {});
        assert!(unchanged(&open(&base), &open(&copy)));
        let n = edit(&base, "pf_same_n", |c| prefs_row_with(c, READER, &reader_key(), DB_ID, &[0x54; 40]));
        assert!(!unchanged(&open(&base), &open(&n)), "geänderte Zeile nicht erkannt");
        let table_only = edit(&team("pf_same_t"), "pf_same_tn", |c| c.execute_batch(PREFS_TABLE).unwrap());
        assert!(!unchanged(&open(&team("pf_same_t2")), &open(&table_only)), "neue Tabelle nicht erkannt");
    }

    /// Vor dem Pflichtwechsel kennt der Administrator das Startkennwort und damit den Box-Schlüssel.
    /// Maßgeblich ist der Stand vor dem Upload, wie beim persönlichen Bereich.
    #[test]
    fn prefs_denied_before_mandatory_change() {
        let base = edit(&team("pf_mc_o"), "pf_mc_open", |c| {
            c.execute("UPDATE users SET must_change = 1 WHERE id = ?1", [READER]).unwrap();
        });
        let row = edit(&base, "pf_mc_row", |c| prefs_row(c, READER, &reader_key()));
        prefs_denied(&base, &row, READER, "Kennwortwechsel", "vor dem Pflichtwechsel angenommen");
        // Pflichtwechsel und Zeile im selben Upload
        let both = edit(&base, "pf_mc_both", |c| {
            c.execute("UPDATE users SET must_change = 0 WHERE id = ?1", [READER]).unwrap();
            audit(c, READER, "leser", &reader_key(), READER);
            prefs_row(c, READER, &reader_key());
        });
        prefs_denied(&base, &both, READER, "Kennwortwechsel", "im selben Upload angenommen");
        // Erst der Wechsel, danach die Zeile
        let done = edit(&base, "pf_mc_done", |c| {
            c.execute("UPDATE users SET must_change = 0 WHERE id = ?1", [READER]).unwrap();
            audit(c, READER, "leser", &reader_key(), READER);
        });
        verify_upload(&open(&base), &open(&done), READER).expect("Pflichtwechsel abgelehnt");
        let after = edit(&done, "pf_mc_after", |c| prefs_row(c, READER, &reader_key()));
        verify_upload(&open(&done), &open(&after), READER).expect("nach dem Pflichtwechsel abgelehnt");
        // Eine bestehende eigene Zeile (etwa vor einem Reset geschrieben): weder ändern noch löschen
        let has = edit(&team("pf_mc_has_o"), "pf_mc_has", |c| {
            prefs_row(c, READER, &reader_key());
            c.execute("UPDATE users SET must_change = 1 WHERE id = ?1", [READER]).unwrap();
        });
        let changed = edit(&has, "pf_mc_chg", |c| prefs_row_with(c, READER, &reader_key(), DB_ID, &[0x55; 40]));
        prefs_denied(&has, &changed, READER, "Kennwortwechsel", "Ändern vor dem Pflichtwechsel angenommen");
        let removed = edit(&has, "pf_mc_del", |c| {
            c.execute("DELETE FROM user_prefs WHERE user_id = ?1", [READER]).unwrap();
        });
        prefs_denied(&has, &removed, READER, "Kennwortwechsel", "Löschen vor dem Pflichtwechsel angenommen");
    }

    // ---- Audit 22.12.2026 ----

    /// Protokolleintrag mit eigener Aktion und Objektart (sonst wie `audit`).
    fn audit_as(c: &Connection, uid: &str, uname: &str, key: &SigningKey, action: &str, otype: &str, object_id: &str) {
        let (seq, prev): (i64, Vec<u8>) = c.query_row("SELECT seq + 1, hash FROM audit ORDER BY seq DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let (ts, sealed) = ("2026-12-22 10:00:00", vec![7u8; 8]);
        let hash = client_audit_hash(seq, ts, uid, uname, action, otype, object_id, &sealed, &prev);
        let sig = key.sign(&hash).to_bytes().to_vec();
        c.execute(
            "INSERT INTO audit (seq, ts, user_id, username, action, object_type, object_id, details, prev_hash, hash, sig) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![seq, ts, uid, uname, action, otype, object_id, sealed, prev, hash, sig],
        )
        .unwrap();
    }

    /// Den Status eines Kontos (Rolle, aktiv) liest das Programm aus dem neuesten Eintrag dieser
    /// Aktionen: schreiben darf sie nur ein Administrator, sonst stufte ein Leser jeden herab.
    #[test]
    fn state_audit_only_from_admin() {
        let o = team("audit-status");
        for action in ["Benutzer angelegt", "Benutzer geändert", "Superadmin aktiviert"] {
            let n = edit(&o, "audit-status-leser", |c| audit_as(c, READER, "leser", &reader_key(), action, "Benutzer", ADMIN));
            let r = verify_upload(&open(&o), &open(&n), READER);
            assert!(r.is_err(), "{action}: Leser schreibt den Status eines Administrators");
            let n = edit(&o, "audit-status-admin", |c| audit_as(c, ADMIN, "admin", &admin_key(), action, "Benutzer", READER));
            verify_upload(&open(&o), &open(&n), ADMIN).unwrap();
        }
    }

    /// `_` ist in LIKE ein Platzhalter: ein Name wie "sqliteXautoindexXa" ist kein Objekt von SQLite.
    #[test]
    fn rejects_names_that_only_look_like_sqlite() {
        assert!(Db::open(&make("idx-like", "CREATE UNIQUE INDEX \"sqliteXautoindexXa\" ON audit(ts IS NOT NULL) WHERE seq > 5;")).is_err());
        assert!(Db::open(&make("tab-like", "CREATE TABLE \"sqliteXtab\" (a TEXT);")).is_err());
    }

    /// Das Programm liest typisiert: TEXT in einer BLOB-Spalte ließe dort das Lesen der ganzen
    /// Tabelle scheitern.
    #[test]
    fn rejects_wrong_cell_types() {
        let o = team("typ");
        for (name, sql) in [
            ("typ-conn", "UPDATE connections SET data = 'abc' WHERE id = 'c1';"),
            ("typ-folder", "UPDATE folders SET data = 'abc' WHERE id = 'root';"),
            ("typ-ver", "UPDATE connections SET version = 'x' WHERE id = 'c1';"),
            ("typ-null", "UPDATE connections SET modified_by = x'00' WHERE id = 'c1';"),
        ] {
            let n = edit(&o, name, |c| {
                c.execute_batch(sql).unwrap();
                audit(c, ADMIN, "admin", &admin_key(), "c1");
                audit(c, ADMIN, "admin", &admin_key(), "root");
            });
            let e = verify_upload(&open(&o), &open(&n), ADMIN).unwrap_err();
            assert!(e.contains("Datentyp"), "{name}: {e}");
        }
    }

    /// Ein hochgesetzter Zähler ließe jeden weiteren Schlüssel scheitern.
    #[test]
    fn rejects_raised_key_counter() {
        let o = team("zaehler");
        for (name, sql) in [
            ("zaehler-hoch", "UPDATE sqlite_sequence SET seq = 9223372036854775807 WHERE name = 'user_keys'"),
            ("zaehler-text", "UPDATE sqlite_sequence SET seq = 'x' WHERE name = 'user_keys'"),
        ] {
            let n = edit(&o, name, |c| {
                assert_eq!(c.execute(sql, []).unwrap(), 1);
                audit(c, READER, "leser", &reader_key(), "p1");
            });
            let e = verify_upload(&open(&o), &open(&n), READER).unwrap_err();
            assert!(e.contains("Zähler"), "{name}: {e}");
        }
    }

    /// Tief ineinander liegende Ordner: die Prüfung läuft unter der gemeinsamen Sperre des Servers.
    #[test]
    fn deep_folders_are_fast() {
        let p = team("tief");
        let mut c = Connection::open(&p).unwrap();
        let tx = c.transaction().unwrap();
        for i in 0..20_000 {
            let parent = if i == 0 { "root".to_string() } else { format!("d{}", i - 1) };
            tx.execute("INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES (?1, ?2, x'00', 't', 'x')", params![format!("d{i}"), parent]).unwrap();
        }
        tx.execute("UPDATE folders SET owner = ?1 WHERE id = 'd10'", [READER]).unwrap();
        // Kreis ohne Besitzer
        tx.execute("INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES ('k1', 'k2', x'00', 't', 'x'), ('k2', 'k1', x'00', 't', 'x')", []).unwrap();
        tx.commit().unwrap();
        drop(c);
        let db = open(&p);
        let t0 = std::time::Instant::now();
        let tree = db.tree();
        assert!(t0.elapsed() < std::time::Duration::from_secs(5), "{:?}", t0.elapsed());
        let area = |id: &str| tree.area.get(id).map(String::as_str);
        assert_eq!((area("d9"), area("d10"), area("d19999"), area("k1"), area("k2")), (None, Some("d10"), Some("d10"), None, None));
    }

    /// Ein Bearbeiter legt tausende ineinander liegende Ordner auf einmal in den Papierkorb: die
    /// Rechte und die Abdeckung durch das Protokoll dürfen den Server nicht minutenlang aufhalten.
    #[test]
    fn deep_change_is_fast() {
        let o = edit(&rights("tiefweg"), "tiefweg_o", |c| {
            c.execute_batch("BEGIN").unwrap();
            for i in 0..10_000 {
                let parent = if i == 0 { "E".to_string() } else { format!("d{}", i - 1) };
                c.execute("INSERT INTO folders (id, parent_id, data, modified_at, modified_by) VALUES (?1, ?2, x'00', 't', 'x')", params![format!("d{i}"), parent]).unwrap();
            }
            c.execute_batch("COMMIT").unwrap();
        });
        let sql = "UPDATE folders SET deleted = 1 WHERE id LIKE 'd%' AND id <> 'D'";
        let covered = change(&o, "tiefweg_n", EDITOR, &[sql], "d0");
        let (o, n) = (open(&o), open(&covered));
        let t0 = std::time::Instant::now();
        verify_upload(&o, &n, EDITOR).unwrap();
        // Allein gut eine Sekunde, ohne den Fix Minuten; dazwischen Luft für einen ausgelasteten Rechner
        assert!(t0.elapsed() < std::time::Duration::from_secs(40), "{:?}", t0.elapsed());
    }
}
