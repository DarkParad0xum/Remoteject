//! Persönliche Einstellungen je Konto (Tabelle `user_prefs`): Favoriten, persönliche RDP-Anzeige
//! (Standard und Ausnahmen), wandernde Optionen und Ansicht, Zugang zum RustDesk-Server.
//!
//! Eine Zeile je Konto, versiegelt für den eigenen Box-Schlüssel (AAD `prefs:{db_id}:{user_id}`)
//! und mit dem eigenen Signierschlüssel unterschrieben (`prefs_msg`). Kein Datenbankschlüssel,
//! kein Ring: so liest sie nur das Konto selbst, und ein Administrator, der den
//! Datenbankschlüssel erneuert, muss sie nicht anfassen. Kein Protokolleintrag. Gelesen wird mit
//! jedem Signierschlüssel, den das Konto selbst bestätigt hat, seit dem letzten Anlegen oder Reset
//! (`self_endorsed_keys`), damit die Zeile einen eigenen Kennwortwechsel übersteht, ein
//! Administrator mit dem Startkennwort sie aber nicht fälscht. Lässt sie sich nicht öffnen, passt
//! die Unterschrift nicht (etwa nach einem Reset) oder ist der Klartext kein JSON-Objekt, gilt sie
//! als leer; die nächste Änderung überschreibt sie.
//!
//! Gelesen wird Feld für Feld (`Prefs`): ein Feld, das diese Fassung nicht lesen kann (eine
//! neuere hat etwa eine Anzeigeart dazubekommen), bleibt roh stehen, ebenso eine einzelne
//! unlesbare Ausnahme. Es gilt nicht als fehlend (kein Umstieg darüber), wird unverändert
//! zurückgeschrieben, und eine Änderung daran lehnt `update_own_prefs` ab (`newer_version`).
//! Die anderen Felder bleiben änderbar.
//! Auch lesbare Felder der obersten Ebene und lesbare Ausnahmen gehen beim Schreiben so zurück,
//! wie sie gelesen wurden (Byte für Byte gleich), solange ihr Wert gleich geblieben ist: so
//! überleben Unterfelder, die diese Fassung nicht kennt (ein neues Feld im Fensterblock, ein neuer
//! Block einer Ausnahme), auch wenn nur ein Favorit geändert wurde. Was sich geändert hat, wird
//! aus den Typen dieser Fassung neu erzeugt und verliert dabei solche Unterfelder; das ist
//! hingenommen.
//! Die Tabelle legt erst das erste Schreiben an, eine ältere Datei bleibt beim Lesen unverändert.

use crate::fault::Fault;
use std::collections::BTreeMap;

use rusqlite::types::ValueRef;
use rusqlite::{params, Connection, OptionalExtension};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::dbfile::crypto::{self, SecretKey};
use crate::dbfile::file::{now_string, self_endorsed_keys, sql_err, DbFile};
use crate::i18n::t;
use crate::rdp_personal::{RdpDefault, RdpException};

/// Gespiegelt in server/src/verify.rs (`LATE_TABLES`), wörtlich gleich: der Server vergleicht
/// das SQL. Nicht in `SCHEMA`, angelegt wird sie erst mit der ersten eigenen Einstellung.
pub const PREFS_TABLE: &str = "CREATE TABLE user_prefs (user_id TEXT PRIMARY KEY, data BLOB NOT NULL, sig BLOB NOT NULL, modified_at TEXT NOT NULL)";

/// Klartext einer Zeile (JSON-Objekt), gelesen und geschrieben Feld für Feld (siehe oben).
/// Unbekannte Felder (neuere Fassungen) bleiben in `extra`, unlesbare bekannte in `unread`
/// (Ausnahmen je Eintrag in `unread_exceptions`); alle werden unverändert mitgeschrieben.
/// Leere Felder fallen beim Schreiben weg, die Favoriten stehen immer drin. Lesbare Felder und
/// Ausnahmen merken sich ihr gelesenes JSON (`read_raw`, `read_raw_exceptions`, zählen beim
/// Vergleich nicht mit) und gehen unverändert so zurück.
#[derive(Clone, Default)]
pub struct Prefs {
    /// Verbindungs-IDs, in der Reihenfolge des Hinzufügens
    pub favorites: Vec<String>,
    /// Persönlicher Standard der RDP-Anzeige (je Block), leer = alles wie die Verbindung
    pub rdp_default: RdpDefault,
    /// Ausnahmen je Verbindung (Schlüssel: Verbindungs-ID)
    pub rdp_exceptions: BTreeMap<String, RdpException>,
    /// Wandernde Optionen des Kontos; `None` = fehlt ganz (Umstieg steht noch aus), `Some(leer)` ist ein gültiger Stand
    pub options: Option<BTreeMap<String, String>>,
    /// Wandernde Ansicht des Kontos, wie `options`
    pub view: Option<BTreeMap<String, String>>,
    /// Adresse und Token des RustDesk-Servers (`crate::rustdesk`), `None` = nicht eingerichtet
    pub rustdesk: Option<crate::rustdesk::Account>,
    /// AD-Konto für die Remotehilfe (`crate::remotehelp`), `None` = Windows-Anmeldung
    pub remotehelp: Option<crate::remotehelp::Account>,
    /// Unbekannte Felder
    pub extra: Map<String, Value>,
    /// Bekannte Felder, die diese Fassung nicht lesen kann, roh (das Feld selbst bleibt leer)
    pub(crate) unread: Map<String, Value>,
    /// Ausnahmen, die diese Fassung nicht lesen kann, roh je Verbindungs-ID
    pub(crate) unread_exceptions: Map<String, Value>,
    /// Lesbare Felder der obersten Ebene, wie gelesen
    pub(crate) read_raw: Map<String, Value>,
    /// Lesbare Ausnahmen, wie gelesen je Verbindungs-ID
    pub(crate) read_raw_exceptions: Map<String, Value>,
}

/// Ohne das gelesene JSON: darin stehen auch der Token des RustDesk-Servers und das Kennwort des AD-Kontos.
impl std::fmt::Debug for Prefs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prefs")
            .field("favorites", &self.favorites)
            .field("rdp_default", &self.rdp_default)
            .field("rdp_exceptions", &self.rdp_exceptions)
            .field("options", &self.options)
            .field("view", &self.view)
            .field("rustdesk", &self.rustdesk)
            .field("remotehelp", &self.remotehelp)
            .finish_non_exhaustive()
    }
}

/// Gleich heißt: gleicher Inhalt; wie er gelesen wurde (`read_raw*`), zählt nicht. Zerlegt
/// statt Feld für Feld, damit ein neues Feld hier nicht still fehlt.
impl PartialEq for Prefs {
    fn eq(&self, o: &Self) -> bool {
        let Prefs { favorites, rdp_default, rdp_exceptions, options, view, rustdesk, remotehelp, extra, unread, unread_exceptions, read_raw: _, read_raw_exceptions: _ } = self;
        *favorites == o.favorites
            && *rdp_default == o.rdp_default
            && *rdp_exceptions == o.rdp_exceptions
            && *options == o.options
            && *view == o.view
            && *rustdesk == o.rustdesk
            && *remotehelp == o.remotehelp
            && *extra == o.extra
            && *unread == o.unread
            && *unread_exceptions == o.unread_exceptions
    }
}

/// Eines der bekannten Felder aus `m` nach `dst` (gelesen auch roh nach `raw`); lässt es sich
/// nicht lesen, roh nach `unread`.
fn take_field<T: DeserializeOwned>(m: &mut Map<String, Value>, raw: &mut Map<String, Value>, unread: &mut Map<String, Value>, key: &str, dst: &mut T) {
    if let Some(v) = m.remove(key) {
        match serde_json::from_value(v.clone()) {
            Ok(x) => {
                *dst = x;
                raw.insert(key.into(), v);
            }
            Err(_) => {
                unread.insert(key.into(), v);
            }
        }
    }
}

/// `v` als JSON; das gelesene `raw`, solange es noch denselben Wert ergibt (unbekannte
/// Unterfelder bleiben so erhalten).
fn raw_or_new<T: Serialize + DeserializeOwned + PartialEq>(raw: Option<&Value>, v: &T) -> serde_json::Result<Value> {
    match raw {
        Some(r) if serde_json::from_value::<T>(r.clone()).is_ok_and(|x| x == *v) => Ok(r.clone()),
        _ => serde_json::to_value(v),
    }
}

impl<'de> Deserialize<'de> for Prefs {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut m = Map::deserialize(d)?;
        let mut p = Prefs::default();
        let (r, u) = (&mut p.read_raw, &mut p.unread);
        take_field(&mut m, r, u, "favorites", &mut p.favorites);
        take_field(&mut m, r, u, "rdp_default", &mut p.rdp_default);
        take_field(&mut m, r, u, "options", &mut p.options);
        take_field(&mut m, r, u, "view", &mut p.view);
        take_field(&mut m, r, u, "rustdesk", &mut p.rustdesk);
        take_field(&mut m, r, u, "remotehelp", &mut p.remotehelp);
        match m.remove("rdp_exceptions") {
            None => {}
            Some(Value::Object(o)) => {
                for (k, v) in o {
                    match serde_json::from_value(v.clone()) {
                        Ok(e) => {
                            p.read_raw_exceptions.insert(k.clone(), v);
                            p.rdp_exceptions.insert(k, e);
                        }
                        Err(_) => {
                            p.unread_exceptions.insert(k, v);
                        }
                    }
                }
            }
            Some(v) => {
                p.unread.insert("rdp_exceptions".into(), v);
            }
        }
        p.extra = m;
        Ok(p)
    }
}

impl Serialize for Prefs {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.to_json().map_err(serde::ser::Error::custom)?.serialize(s)
    }
}

impl Prefs {
    /// Die Zeile als JSON-Objekt: `extra`, die lesbaren Felder (unverändert wie gelesen), zuletzt
    /// die rohen (sie gewinnen).
    fn to_json(&self) -> serde_json::Result<Map<String, Value>> {
        let mut m = self.extra.clone();
        let raw = |k: &str| self.read_raw.get(k);
        m.insert("favorites".into(), raw_or_new(raw("favorites"), &self.favorites)?);
        // Ein leerer Standard fällt weg, außer er steht unverändert wie gelesen da (etwa nur mit
        // einem Block, den diese Fassung nicht kennt)
        let def = raw_or_new(raw("rdp_default"), &self.rdp_default)?;
        if !self.rdp_default.is_empty() || Some(&def) == raw("rdp_default") {
            m.insert("rdp_default".into(), def);
        }
        let mut ex = Map::new();
        for (k, e) in &self.rdp_exceptions {
            ex.insert(k.clone(), raw_or_new(self.read_raw_exceptions.get(k), e)?);
        }
        ex.extend(self.unread_exceptions.clone());
        if !ex.is_empty() {
            m.insert("rdp_exceptions".into(), Value::Object(ex));
        }
        for (k, v) in [("options", &self.options), ("view", &self.view)] {
            if let Some(v) = v {
                m.insert(k.into(), raw_or_new(raw(k), v)?);
            }
        }
        if let Some(v) = &self.rustdesk {
            m.insert("rustdesk".into(), raw_or_new(raw("rustdesk"), v)?);
        }
        if let Some(v) = &self.remotehelp {
            m.insert("remotehelp".into(), raw_or_new(raw("remotehelp"), v)?);
        }
        m.extend(self.unread.clone());
        Ok(m)
    }

    /// Steht das bekannte Feld `field` roh da (neuere Fassung)? Es gilt dann nicht als fehlend.
    pub(crate) fn kept_raw(&self, field: &str) -> bool {
        self.unread.contains_key(field)
    }

    /// Ändert `self` gegenüber `before` (wie gelesen) ein rohes Feld oder eine rohe Ausnahme
    /// (auch in anderer Schreibweise der Verbindungs-ID)?
    fn touches_unread(&self, before: &Prefs) -> bool {
        let field = |k: &str| match k {
            "favorites" => self.favorites != before.favorites,
            "rdp_default" => self.rdp_default != before.rdp_default,
            "rdp_exceptions" => self.rdp_exceptions != before.rdp_exceptions,
            "options" => self.options != before.options,
            "view" => self.view != before.view,
            "rustdesk" => self.rustdesk != before.rustdesk,
            "remotehelp" => self.remotehelp != before.remotehelp,
            _ => false,
        };
        let exception = |raw: &String| {
            self.rdp_exceptions
                .keys()
                .chain(before.rdp_exceptions.keys())
                .filter(|k| k.eq_ignore_ascii_case(raw))
                .any(|k| self.rdp_exceptions.get(k) != before.rdp_exceptions.get(k))
        };
        self.unread.keys().any(|k| field(k)) || self.unread_exceptions.keys().any(exception)
    }

    /// Nimmt `conn_id` auf oder entfernt sie (ohne Groß/Klein, ohne Dopplung); `true`, wenn sich
    /// etwas geändert hat.
    pub(crate) fn set_favorite(&mut self, conn_id: &str, on: bool) -> bool {
        let has = self.favorites.iter().any(|f| f.eq_ignore_ascii_case(conn_id));
        match (on, has) {
            (true, false) => self.favorites.push(conn_id.to_string()),
            (false, true) => self.favorites.retain(|f| !f.eq_ignore_ascii_case(conn_id)),
            _ => return false,
        }
        true
    }
}

/// Was das Konto über seine Zeile unterschreibt. Gleiche Formel in server/src/verify.rs.
pub(crate) fn prefs_msg(db_id: &str, user_id: &str, data: &[u8]) -> Vec<u8> {
    crypto::sha256(&[b"rdpm-prefs", db_id.as_bytes(), user_id.as_bytes(), data])
}

fn prefs_aad(db_id: &str, user_id: &str) -> Vec<u8> {
    format!("prefs:{db_id}:{user_id}").into_bytes()
}

pub(crate) fn no_box_key() -> String {
    t(
        "Dein Konto hat keinen eigenen Schlüssel, persönliche Einstellungen lassen sich nicht speichern.",
        "Your account has no key of its own, personal settings cannot be saved.",
    )
    .into()
}

fn stale_key() -> Fault {
    t(
        "Dein Konto hat inzwischen einen neueren Schlüssel (Kennwort an anderer Stelle geändert oder zurückgesetzt). Bitte die Datenbank neu öffnen.",
        "Your account has a newer key by now (password changed elsewhere or reset). Please reopen the database.",
    )
    .into()
}

/// Ablehnung: die Änderung träfe ein Feld, das eine neuere Fassung geschrieben hat und diese
/// nicht lesen kann (`Prefs::unread`).
pub(crate) fn newer_version() -> String {
    t(
        "Diese Einstellung stammt von einer neueren Version von Remoteject. Bitte aktualisieren.",
        "This setting comes from a newer version of Remoteject. Please update.",
    )
    .into()
}

pub(crate) fn need_password_change() -> String {
    t(
        "Favoriten und persönliche Einstellungen gibt es erst nach dem eigenen Kennwortwechsel.",
        "Favorites and personal settings are only available after your own password change.",
    )
    .into()
}

/// Eigene Zeile aus `conn`. Leer sind: keine Tabelle, keine Zeile, `data` oder `sig` kein BLOB,
/// keine gültige Unterschrift eines selbst bestätigten Schlüssels des Kontos (`self_endorsed_keys`:
/// den Start- oder Reset-Schlüssel kennt ein Administrator), nicht zu öffnen, kein JSON-Objekt.
/// Unlesbare Felder darin bleiben roh (`Prefs::unread`). Ein Lesefehler (etwa gesperrte Datei) ist ein Fehler und nie "leer", sonst überschriebe
/// die nächste Änderung die Zeile.
fn read_prefs(conn: &Connection, boxkey: &SecretKey, db_id: &str, me: &str) -> Result<Prefs, Fault> {
    let exists: bool = conn.query_row("SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'user_prefs'", [], |r| r.get(0)).map_err(sql_err)?;
    if !exists {
        return Ok(Prefs::default());
    }
    let blob = |v: ValueRef| if let ValueRef::Blob(b) = v { Some(b.to_vec()) } else { None };
    let row: Option<(Option<Vec<u8>>, Option<Vec<u8>>)> = conn
        .query_row("SELECT data, sig FROM user_prefs WHERE user_id = ?1", params![me], |r| Ok((blob(r.get_ref(0)?), blob(r.get_ref(1)?))))
        .optional()
        .map_err(sql_err)?;
    let Some((Some(data), Some(sig))) = row else { return Ok(Prefs::default()) };
    let msg = prefs_msg(db_id, me, &data);
    if !self_endorsed_keys(conn, me)?.iter().any(|k| crypto::verify(k, &msg, &sig)) {
        return Ok(Prefs::default());
    }
    Ok(crypto::box_open(boxkey, &data, &prefs_aad(db_id, me)).ok().and_then(|plain| serde_json::from_slice(&plain).ok()).unwrap_or_default())
}

impl DbFile {
    /// Eigene persönliche Einstellungen für die Anzeige; leer ohne eigenen Box-Schlüssel, wenn
    /// `read_prefs` leer liefert und auch bei einem Lesefehler. Liest nur. Geändert wird nur über
    /// `update_own_prefs`, das unter der Schreibsperre neu liest.
    pub fn own_prefs(&self) -> Prefs {
        let Some(boxkey) = self.boxkey() else { return Prefs::default() };
        read_prefs(self.conn(), &boxkey, &self.db_id(), &self.me().id).unwrap_or_default()
    }

    /// Ersetzt die eigenen persönlichen Einstellungen durch `p`, wie `update_own_prefs`. Nur für
    /// Tests, das Programm ändert sie über `update_own_prefs` (`FileStore::set_favorite`).
    #[cfg(test)]
    pub fn set_own_prefs(&self, p: &Prefs) -> Result<(), Fault> {
        self.update_own_prefs(|cur| {
            let changed = cur != p;
            *cur = p.clone();
            changed
        })
    }

    /// Liest die eigene Zeile unter der Schreibsperre, `change` ändert sie und liefert, ob sich
    /// etwas geändert hat; nur dann wird geschrieben (Tabelle bei Bedarf angelegt), ohne
    /// Protokolleintrag. Abgelehnt ohne eigenen Box-Schlüssel, solange der Pflichtwechsel des
    /// Kennworts offen ist (der erneuert den Box-Schlüssel, und bis dahin kennt der Administrator
    /// das Startkennwort) und wenn der Signierschlüssel der Sitzung nicht der neueste, selbst
    /// bestätigte des Kontos ist (wie der Server: eine veraltete Sitzung überschriebe sonst die
    /// Zeile mit einer, die nach einem Reset der neue Box-Schlüssel nicht öffnet). Abgelehnt auch,
    /// wenn `change` ein Feld ändert, das nur roh dasteht (`newer_version`); rohe Felder schreibt
    /// es unverändert zurück.
    pub(crate) fn update_own_prefs(&self, change: impl FnOnce(&mut Prefs) -> bool) -> Result<(), Fault> {
        let boxkey = self.boxkey().ok_or_else(no_box_key)?;
        let (db_id, me) = (self.db_id(), self.me().id);
        let signer = self.signer();
        let signer_pub = signer.verifying_key().to_bytes().to_vec();
        self.write(|tx, _| {
            let must_change: Option<i64> = tx.query_row("SELECT must_change FROM users WHERE id = ?1", [&me], |r| r.get(0)).optional().map_err(sql_err)?;
            if must_change != Some(0) {
                return Err(need_password_change().into());
            }
            if self_endorsed_keys(tx, &me)?.last() != Some(&signer_pub) {
                return Err(stale_key());
            }
            let mut p = read_prefs(tx, &boxkey, &db_id, &me)?;
            let before = p.clone();
            if !change(&mut p) {
                return Ok(());
            }
            // Was diese Fassung nicht lesen kann, bleibt wie gelesen und wird nicht überschrieben
            p.unread = before.unread.clone();
            p.unread_exceptions = before.unread_exceptions.clone();
            if p.touches_unread(&before) {
                return Err(newer_version().into());
            }
            let plain = serde_json::to_vec(&p).map_err(|err| err.to_string())?;
            let data = crypto::box_seal(&crypto::box_public(&boxkey), &plain, &prefs_aad(&db_id, &me))?;
            let sig = crypto::sign(&signer, &prefs_msg(&db_id, &me, &data));
            tx.execute_batch(&PREFS_TABLE.replacen("CREATE TABLE", "CREATE TABLE IF NOT EXISTS", 1)).map_err(sql_err)?;
            tx.execute(
                "INSERT INTO user_prefs (user_id, data, sig, modified_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(user_id) DO UPDATE SET data = excluded.data, sig = excluded.sig, modified_at = excluded.modified_at",
                params![me, data, sig, now_string()],
            )
            .map_err(sql_err)?;
            Ok(())
        })
    }

    /// Fingerabdruck aller Zeilen von `user_prefs` (nach `user_id`), um ein Schreiben ohne
    /// Protokolleintrag zu erkennen; `None` ohne Tabelle, ein Lesefehler ist ein Fehler. Jede Zelle
    /// zählt mit ihrem Typ und ihren Bytes, eine fremde Zeile mit anderem Typ stört also nicht.
    pub fn prefs_digest(&self) -> Result<Option<Vec<u8>>, Fault> {
        let conn = self.conn();
        let exists: bool = conn.query_row("SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'user_prefs'", [], |r| r.get(0)).map_err(sql_err)?;
        if !exists {
            return Ok(None);
        }
        let mut st = conn.prepare("SELECT user_id, data, sig, modified_at FROM user_prefs ORDER BY user_id, rowid").map_err(sql_err)?;
        let rows: Vec<Vec<Vec<u8>>> = st
            .query_map([], |r| (0..4).map(|i| r.get_ref(i).map(tagged)).collect())
            .map_err(sql_err)?
            .collect::<Result<_, _>>()
            .map_err(sql_err)?;
        let parts: Vec<&[u8]> = rows.iter().flatten().map(Vec::as_slice).collect();
        Ok(Some(crypto::sha256(&parts)))
    }
}

/// Eine Zelle als Typkennung und Bytes, für `prefs_digest`.
fn tagged(v: ValueRef) -> Vec<u8> {
    let (tag, bytes): (u8, Vec<u8>) = match v {
        ValueRef::Null => (0, vec![]),
        ValueRef::Integer(i) => (1, i.to_le_bytes().to_vec()),
        ValueRef::Real(f) => (2, f.to_bits().to_le_bytes().to_vec()),
        ValueRef::Text(t) => (3, t.to_vec()),
        ValueRef::Blob(b) => (4, b.to_vec()),
    };
    [vec![tag], bytes].concat()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbfile::file::Role;
    use crate::dbfile::local::LocalState;
    use crate::dbfile::rings::tests::{login, one_of, org, Org, START};
    use crate::dbfile::store::FileStore;
    use crate::store::FileOps;

    const NEED_PW_CHANGE: [&str; 2] = [
        "Favoriten und persönliche Einstellungen gibt es erst nach dem eigenen Kennwortwechsel.",
        "Favorites and personal settings are only available after your own password change.",
    ];
    const STALE_KEY: [&str; 2] = [
        "Dein Konto hat inzwischen einen neueren Schlüssel (Kennwort an anderer Stelle geändert oder zurückgesetzt). Bitte die Datenbank neu öffnen.",
        "Your account has a newer key by now (password changed elsewhere or reset). Please reopen the database.",
    ];
    const NO_BOX_KEY: [&str; 2] = [
        "Dein Konto hat keinen eigenen Schlüssel, persönliche Einstellungen lassen sich nicht speichern.",
        "Your account has no key of its own, personal settings cannot be saved.",
    ];

    fn db(o: &Org) -> rusqlite::Connection {
        rusqlite::Connection::open(&o.path).unwrap()
    }

    fn has_table(o: &Org) -> bool {
        db(o).query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='user_prefs'", [], |r| r.get::<_, i64>(0)).unwrap() > 0
    }

    fn favs(s: &FileStore) -> Vec<String> {
        FileOps::own_prefs(s).favorites
    }

    /// Konto `name` mit eigenem Kennwort (Pflichtwechsel erledigt), angemeldet.
    fn own(o: &Org, name: &str) -> FileStore {
        let s = o.open(name);
        s.db().change_own_password(&login(START), &format!("{name}-kennwort-1")).unwrap();
        s
    }

    #[test]
    fn favorites_roundtrip() {
        let o = org(&[]);
        let s = &o.admin;
        assert_eq!(FileOps::own_prefs(s), Prefs::default());
        s.set_favorite("c1", true).unwrap();
        s.set_favorite("c2", true).unwrap();
        s.set_favorite("C1", true).unwrap();
        assert_eq!(favs(s), ["c1", "c2"]);
        s.set_favorite("c1", false).unwrap();
        assert_eq!(favs(s), ["c2"]);
        // Entfernen, was nicht drin ist, und doppeltes Hinzufügen schreiben nichts
        let before = s.db().prefs_digest().unwrap();
        s.set_favorite("c1", false).unwrap();
        s.set_favorite("c2", true).unwrap();
        assert_eq!(s.db().prefs_digest().unwrap(), before);
    }

    #[test]
    fn extra_fields_survive() {
        let o = org(&[]);
        let s = &o.admin;
        let f = s.db();
        let (db_id, me) = (f.db_id(), f.me().id);
        let plain = br#"{"favorites":["a"],"zukunft":1}"#;
        let data = crypto::box_seal(&crypto::box_public(&f.boxkey().unwrap()), plain, format!("prefs:{db_id}:{me}").as_bytes()).unwrap();
        let sig = crypto::sign(&f.signer(), &prefs_msg(&db_id, &me, &data));
        f.write(|tx, _| {
            tx.execute_batch(&PREFS_TABLE.replacen("CREATE TABLE", "CREATE TABLE IF NOT EXISTS", 1)).unwrap();
            tx.execute("INSERT INTO user_prefs (user_id, data, sig, modified_at) VALUES (?1, ?2, ?3, 'x')", rusqlite::params![me, data, sig]).unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(favs(s), ["a"]);
        s.set_favorite("b", true).unwrap();
        let p = FileOps::own_prefs(s);
        assert_eq!(p.favorites, ["a", "b"]);
        assert_eq!(p.extra["zukunft"], 1);
        s.set_favorite("a", false).unwrap();
        let p = FileOps::own_prefs(s);
        assert_eq!(p.favorites, ["b"]);
        assert_eq!(p.extra["zukunft"], 1);
    }

    #[test]
    fn no_box_key() {
        let o = org(&[]);
        o.admin.set_favorite("c1", true).unwrap();
        db(&o).execute("UPDATE users SET wrapped_box = NULL WHERE username = 'admin'", []).unwrap();
        let f = DbFile::open(&o.path, "admin", &login("pw")).unwrap().0;
        assert!(f.boxkey().is_none());
        assert_eq!(f.own_prefs(), Prefs::default());
        let before = f.prefs_digest().unwrap();
        assert!(one_of(NO_BOX_KEY, f.set_own_prefs(&Prefs::default()).err()));
        let s = FileStore::new(f, LocalState::open_memory());
        assert!(one_of(NO_BOX_KEY, s.set_favorite("c2", true).err()));
        assert_eq!(s.db().prefs_digest().unwrap(), before);
    }

    #[test]
    fn locked_file_keeps_row() {
        let o = org(&[]);
        let s = &o.admin;
        s.set_favorite("c1", true).unwrap();
        let before = s.db().prefs_digest().unwrap();
        s.db().set_busy_timeout(100);
        let other = db(&o);
        other.busy_timeout(std::time::Duration::from_millis(0)).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert!(s.set_favorite("c2", true).is_err());
        other.execute_batch("ROLLBACK").unwrap();
        assert_eq!(s.db().prefs_digest().unwrap(), before);
        assert_eq!(favs(s), ["c1"]);
    }

    #[test]
    fn read_error_is_not_empty() {
        let o = org(&[]);
        let s = &o.admin;
        s.set_favorite("c1", true).unwrap();
        let before = s.db().prefs_digest().unwrap();
        // Ein Schlüssel als Text statt BLOB: `trusted_chain` scheitert beim Lesen
        db(&o)
            .execute("INSERT INTO user_keys (user_id, pubkey, endorsed_by, endorsement, created_at) VALUES ('x', 'kein-blob', 'x', x'00', 'x')", [])
            .unwrap();
        assert_eq!(FileOps::own_prefs(s), Prefs::default(), "Anzeige: leer");
        assert!(s.set_favorite("c2", true).is_err(), "Ändern: Fehler statt Überschreiben");
        assert_eq!(s.db().prefs_digest().unwrap(), before);
        db(&o).execute("DELETE FROM user_keys WHERE user_id = 'x'", []).unwrap();
        assert_eq!(favs(s), ["c1"]);
    }

    #[test]
    fn no_audit_entry() {
        let o = org(&[]);
        let s = &o.admin;
        let head = s.db().audit_head();
        s.set_favorite("c1", true).unwrap();
        s.set_favorite("c1", false).unwrap();
        assert_eq!(s.db().audit_head(), head);
        assert!(s.db().prefs_digest().unwrap().is_some());
    }

    #[test]
    fn other_account_cannot_read() {
        let o = org(&[("b", Role::Reader)]);
        let a = &o.admin;
        a.set_favorite("c1", true).unwrap();
        let b = own(&o, "b");
        assert_eq!(FileOps::own_prefs(&b), Prefs::default());
        let a_id = a.db().me().id;
        let data: Vec<u8> = db(&o).query_row("SELECT data FROM user_prefs WHERE user_id=?1", [&a_id], |r| r.get(0)).unwrap();
        let aad = format!("prefs:{}:{a_id}", a.db().db_id());
        assert!(crypto::box_open(&a.db().boxkey().unwrap(), &data, aad.as_bytes()).is_ok());
        assert!(crypto::box_open(&b.db().boxkey().unwrap(), &data, aad.as_bytes()).is_err());
        // B hat eigene Favoriten, A's bleiben unberührt
        b.set_favorite("c2", true).unwrap();
        assert_eq!(favs(&b), ["c2"]);
        assert_eq!(favs(a), ["c1"]);
    }

    #[test]
    fn survives_own_password_change() {
        let o = org(&[("b", Role::Editor)]);
        let b = own(&o, "b");
        b.set_favorite("c1", true).unwrap();
        b.db().change_own_password(&login("b-kennwort-1"), "b-kennwort-2").unwrap();
        assert_eq!(favs(&b), ["c1"]);
        drop(b);
        let again = o.open_with("b", "b-kennwort-2");
        assert_eq!(favs(&again), ["c1"]);
        // Auch das Gründungskonto (ohne Pflichtwechsel)
        o.admin.set_favorite("c9", true).unwrap();
        o.admin.db().change_own_password(&login("pw"), "admin-kennwort-2").unwrap();
        let admin = FileStore::new(DbFile::open(&o.path, "admin", &login("admin-kennwort-2")).unwrap().0, LocalState::open_memory());
        assert_eq!(favs(&admin), ["c9"]);
    }

    #[test]
    fn empty_after_admin_reset() {
        let o = org(&[("b", Role::Editor)]);
        let b = own(&o, "b");
        b.set_favorite("c1", true).unwrap();
        drop(b);
        o.admin.db().reset_password(&o.id("b"), "start-neu-123").unwrap();
        let b = o.open_with("b", "start-neu-123");
        assert_eq!(FileOps::own_prefs(&b), Prefs::default());
        // Vor dem Pflichtwechsel abgelehnt (der erneuert den Box-Schlüssel), die Zeile bleibt
        let before = b.db().prefs_digest().unwrap();
        assert!(one_of(NEED_PW_CHANGE, b.set_favorite("y", true).err()));
        assert!(one_of(NEED_PW_CHANGE, b.db().set_own_prefs(&Prefs::default()).err()));
        assert_eq!(b.db().prefs_digest().unwrap(), before);
        b.db().change_own_password(&login("start-neu-123"), "b-kennwort-2").unwrap();
        assert_eq!(FileOps::own_prefs(&b), Prefs::default());
        b.set_favorite("x", true).unwrap();
        assert_eq!(favs(&b), ["x"]);
        drop(b);
        assert_eq!(favs(&o.open_with("b", "b-kennwort-2")), ["x"]);
    }

    #[test]
    fn bad_signature_reads_empty() {
        let o = org(&[]);
        let s = &o.admin;
        s.set_favorite("c1", true).unwrap();
        assert_eq!(favs(s), ["c1"]);
        let me = s.db().me().id;
        let mut sig: Vec<u8> = db(&o).query_row("SELECT sig FROM user_prefs WHERE user_id=?1", [&me], |r| r.get(0)).unwrap();
        sig[0] ^= 1;
        db(&o).execute("UPDATE user_prefs SET sig=?1 WHERE user_id=?2", rusqlite::params![sig, me]).unwrap();
        assert_eq!(FileOps::own_prefs(s), Prefs::default());
        // Die nächste Änderung überschreibt die Zeile
        s.set_favorite("c2", true).unwrap();
        assert_eq!(favs(s), ["c2"]);
    }

    /// Fremde Zeilen mit anderen Typen (eine Datei ohne Server, ein älterer Server): der
    /// Fingerabdruck geht weiter und unterscheidet die Typen, das Schreiben auch.
    #[test]
    fn odd_typed_rows_do_not_block() {
        let o = org(&[]);
        let s = &o.admin;
        s.set_favorite("c1", true).unwrap();
        db(&o)
            .execute("INSERT INTO user_prefs (user_id, data, sig, modified_at) VALUES ('fremd', CAST(x'ff00fe' AS TEXT), 7, x'00')", [])
            .unwrap();
        let before = s.db().prefs_digest().expect("Fingerabdruck scheitert an fremden Typen");
        db(&o).execute("UPDATE user_prefs SET sig = '7' WHERE user_id = 'fremd'", []).unwrap();
        assert_ne!(s.db().prefs_digest().unwrap(), before, "Typ zählt nicht mit");
        db(&o).execute("UPDATE user_prefs SET sig = 7.0 WHERE user_id = 'fremd'", []).unwrap();
        db(&o).execute("INSERT INTO user_prefs (user_id, data, sig, modified_at) VALUES (x'41', x'00', x'00', 'x')", []).unwrap();
        let before = s.db().prefs_digest().unwrap();
        s.set_favorite("c2", true).unwrap();
        assert_eq!(favs(s), ["c1", "c2"]);
        assert_ne!(s.db().prefs_digest().unwrap(), before);
    }

    /// Die eigene Zeile mit falschem Typ gilt als leer, die nächste Änderung überschreibt sie.
    #[test]
    fn own_row_with_wrong_type_reads_empty() {
        for bad in ["UPDATE user_prefs SET data = CAST(data AS TEXT)", "UPDATE user_prefs SET sig = hex(sig)", "UPDATE user_prefs SET modified_at = x'00'"] {
            let o = org(&[]);
            let s = &o.admin;
            s.set_favorite("c1", true).unwrap();
            db(&o).execute(bad, []).unwrap();
            if bad.contains("modified_at") {
                assert_eq!(favs(s), ["c1"], "{bad}");
            } else {
                assert_eq!(FileOps::own_prefs(s), Prefs::default(), "{bad}");
            }
            s.set_favorite("c2", true).unwrap();
            assert!(favs(s).contains(&"c2".to_string()), "{bad}");
            let typ: String = db(&o).query_row("SELECT typeof(data) || typeof(sig) || typeof(modified_at) FROM user_prefs", [], |r| r.get(0)).unwrap();
            assert_eq!(typ, "blobblobtext", "{bad}");
        }
    }

    /// Ein Administrator kennt das Startkennwort und damit den Startschlüssel (und nach einem
    /// Reset den neuen). Eine damit unterschriebene Zeile, versiegelt an den öffentlichen
    /// Box-Schlüssel des Kontos, liest das Konto nicht als seine.
    #[test]
    fn admin_known_key_is_not_trusted() {
        let o = org(&[("b", Role::Editor)]);
        let start = o.open("b").db().signer();
        let b = own(&o, "b");
        b.set_favorite("c1", true).unwrap();
        let forge = |b: &FileStore, signer: &ed25519_dalek::SigningKey| {
            let (db_id, me) = (b.db().db_id(), b.db().me().id);
            let box_pub = crypto::box_public(&b.db().boxkey().unwrap());
            let data = crypto::box_seal(&box_pub, br#"{"favorites":["untergeschoben"]}"#, format!("prefs:{db_id}:{me}").as_bytes()).unwrap();
            let sig = crypto::sign(signer, &prefs_msg(&db_id, &me, &data));
            db(&o).execute("UPDATE user_prefs SET data = ?1, sig = ?2 WHERE user_id = ?3", rusqlite::params![data, sig, me]).unwrap();
        };
        forge(&b, &start);
        assert_eq!(FileOps::own_prefs(&b), Prefs::default(), "Startschlüssel gilt");
        // Gegenprobe: mit dem eigenen Schlüssel gelesen
        forge(&b, &b.db().signer());
        assert_eq!(favs(&b), ["untergeschoben"]);
        // Nach einem Reset: der Schlüssel des Resets zählt nicht, der alte eigene auch nicht mehr
        drop(b);
        o.admin.db().reset_password(&o.id("b"), "start-neu-123").unwrap();
        let b = o.open_with("b", "start-neu-123");
        let reset = b.db().signer();
        b.db().change_own_password(&login("start-neu-123"), "b-kennwort-2").unwrap();
        b.set_favorite("c2", true).unwrap();
        forge(&b, &reset);
        assert_eq!(FileOps::own_prefs(&b), Prefs::default(), "Reset-Schlüssel gilt");
    }

    /// Eine Sitzung mit veraltetem Schlüssel (Kennwort an einem anderen PC geändert) schreibt
    /// nicht: der neue Box-Schlüssel öffnete ihre Zeile nicht mehr.
    #[test]
    fn stale_session_refused() {
        let o = org(&[("b", Role::Reader)]);
        let pc1 = own(&o, "b");
        pc1.set_favorite("c1", true).unwrap();
        let pc2 = o.open_with("b", "b-kennwort-1");
        pc2.db().change_own_password(&login("b-kennwort-1"), "b-kennwort-2").unwrap();
        pc2.set_favorite("c2", true).unwrap();
        let before = pc2.db().prefs_digest().unwrap();
        assert!(one_of(STALE_KEY, pc1.set_favorite("c3", true).err()));
        assert_eq!(pc2.db().prefs_digest().unwrap(), before);
        assert_eq!(favs(&pc2), ["c1", "c2"]);
    }

    #[test]
    fn old_file_without_table() {
        let o = org(&[]);
        let s = &o.admin;
        assert!(!has_table(&o));
        let bytes = std::fs::read(&o.path).unwrap();
        assert_eq!(s.db().prefs_digest().unwrap(), None);
        assert_eq!(FileOps::own_prefs(s), Prefs::default());
        assert!(!has_table(&o));
        assert_eq!(std::fs::read(&o.path).unwrap(), bytes, "Lesen ändert die Datei nicht");
        s.set_favorite("c1", true).unwrap();
        assert!(has_table(&o));
        assert!(s.db().prefs_digest().unwrap().is_some());
        // Gespeichert wie wörtlich angelegt (der Server vergleicht das SQL)
        let sql: String = db(&o).query_row("SELECT sql FROM sqlite_master WHERE name='user_prefs'", [], |r| r.get(0)).unwrap();
        assert_eq!(sql, PREFS_TABLE);
    }

    fn sample_new() -> Prefs {
        use crate::model::{RdpDisplay, Where3};
        use crate::rdp_personal::{ExBlock, LookVals, RdpDefault, RdpException, SoundVals, WindowVals};
        let mut ex = std::collections::BTreeMap::new();
        ex.insert(
            "c1".to_string(),
            RdpException {
                window: Some(ExBlock::Own(WindowVals { display: RdpDisplay::Window, resolution: "800x600".into(), smart_sizing: true, dynamic_resolution: false, high_dpi: Some(true) })),
                look: Some(ExBlock::Connection),
                sound: None,
            },
        );
        Prefs {
            favorites: vec!["c1".into()],
            rdp_default: RdpDefault {
                window: None,
                look: Some(LookVals { color_depth: 16, background: false, themes: true, font_smoothing: false, menu_animations: true, show_drag_contents: false }),
                sound: Some(SoundVals { sound: Where3::Remote, audio_capture: true, keyboard_hook: Where3::Third }),
            },
            rdp_exceptions: ex,
            options: Some([("PingIpv4".to_string(), "1".to_string())].into_iter().collect()),
            view: Some(std::collections::BTreeMap::new()),
            ..Prefs::default()
        }
    }

    #[test]
    fn prefs_roundtrip_new_fields() {
        let o = org(&[]);
        let f = o.admin.db();
        let p = sample_new();
        f.set_own_prefs(&p).unwrap();
        assert_eq!(f.own_prefs(), p);
    }

    #[test]
    fn empty_new_fields_not_serialized() {
        let v = serde_json::to_value(Prefs::default()).unwrap();
        for k in ["rdp_default", "rdp_exceptions", "options", "view"] {
            assert!(v.get(k).is_none(), "{k}");
        }
        // Ein leerer, aber vorhandener Stand bleibt unterscheidbar von "fehlt"
        let v = serde_json::to_value(Prefs { view: Some(Default::default()), ..Prefs::default() }).unwrap();
        assert!(v.get("view").is_some());
    }

    #[test]
    fn older_client_keeps_new_fields() {
        #[derive(Serialize, Deserialize)]
        struct Old {
            favorites: Vec<String>,
            #[serde(flatten)]
            extra: serde_json::Map<String, serde_json::Value>,
        }
        let p = sample_new();
        let mut old: Old = serde_json::from_value(serde_json::to_value(&p).unwrap()).unwrap();
        old.favorites.push("c2".into());
        let back: Prefs = serde_json::from_value(serde_json::to_value(&old).unwrap()).unwrap();
        assert_eq!(back.favorites, ["c1", "c2"]);
        assert_eq!(back.rdp_default, p.rdp_default);
        assert_eq!(back.rdp_exceptions, p.rdp_exceptions);
        assert_eq!(back.options, p.options);
        assert_eq!(back.view, p.view);
    }

    /// Ein bekanntes Feld mit falschem Typ liest sich als leer, ohne Panik; es bleibt roh stehen.
    #[test]
    fn unreadable_new_fields_give_default() {
        let o = org(&[]);
        let f = o.admin.db();
        let mut p = Prefs::default();
        p.extra.insert("rdp_default".into(), serde_json::json!(5));
        f.set_own_prefs(&p).unwrap();
        let back = f.own_prefs();
        assert_eq!(Prefs { unread: Default::default(), ..back.clone() }, Prefs::default());
        assert_eq!(back.unread.get("rdp_default"), Some(&serde_json::json!(5)));
    }

    const NEWER: [&str; 2] = [
        "Diese Einstellung stammt von einer neueren Version von Remoteject. Bitte aktualisieren.",
        "This setting comes from a newer version of Remoteject. Please update.",
    ];

    /// Klartext `plain` als eigene Zeile, versiegelt und unterschrieben (wie eine andere Fassung)
    fn put_plain(s: &FileStore, plain: &str) {
        let f = s.db();
        let (db_id, me) = (f.db_id(), f.me().id);
        let data = crypto::box_seal(&crypto::box_public(&f.boxkey().unwrap()), plain.as_bytes(), &prefs_aad(&db_id, &me)).unwrap();
        let sig = crypto::sign(&f.signer(), &prefs_msg(&db_id, &me, &data));
        f.write(|tx, _| {
            tx.execute_batch(&PREFS_TABLE.replacen("CREATE TABLE", "CREATE TABLE IF NOT EXISTS", 1)).unwrap();
            tx.execute(
                "INSERT INTO user_prefs (user_id, data, sig, modified_at) VALUES (?1, ?2, ?3, 'x')
                 ON CONFLICT(user_id) DO UPDATE SET data = excluded.data, sig = excluded.sig",
                rusqlite::params![me, data, sig],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
    }

    /// Klartext der eigenen Zeile als JSON
    fn plain_of(s: &FileStore) -> serde_json::Value {
        let f = s.db();
        let (db_id, me) = (f.db_id(), f.me().id);
        let data: Vec<u8> = f.conn().query_row("SELECT data FROM user_prefs WHERE user_id = ?1", [&me], |r| r.get(0)).unwrap();
        serde_json::from_slice(&crypto::box_open(&f.boxkey().unwrap(), &data, &prefs_aad(&db_id, &me)).unwrap()).unwrap()
    }

    /// Eine neuere Fassung mit einem Sound-Ort, den diese nicht kennt (eine unbekannte Art dagegen
    /// liest sich als Tab, siehe `RdpDisplay`)
    const NEWER_ROW: &str = r#"{"favorites":["c1"],"options":{"PingIpv4":"1"},"rdp_default":{"sound":{"sound":"Zukunft","audio_capture":false,"keyboard_hook":"Local"}}}"#;

    #[test]
    fn newer_field_kept_raw() {
        let o = org(&[]);
        let s = &o.admin;
        put_plain(s, NEWER_ROW);
        let raw = plain_of(s)["rdp_default"].clone();
        let p = FileOps::own_prefs(s);
        assert_eq!(p.favorites, ["c1"], "Favoriten sichtbar");
        assert_eq!(p.options.as_ref().and_then(|o| o.get("PingIpv4")).map(String::as_str), Some("1"), "Optionen sichtbar");
        assert!(p.rdp_default.is_empty());
        assert_eq!(p.unread.get("rdp_default"), Some(&raw));
        s.set_favorite("c2", true).unwrap();
        let v = plain_of(s);
        assert_eq!(v["favorites"], serde_json::json!(["c1", "c2"]));
        assert_eq!(v["rdp_default"], raw, "roh zurückgeschrieben");
        assert_eq!(v["options"], serde_json::json!({"PingIpv4": "1"}));
    }

    #[test]
    fn newer_field_refuses_write() {
        let o = org(&[]);
        let s = &o.admin;
        put_plain(s, NEWER_ROW);
        let before = s.db().prefs_digest().unwrap();
        let err = FileOps::update_prefs(s, &mut |p| {
            p.rdp_default.look = Some(crate::rdp_personal::LookVals::default());
            true
        })
        .err();
        assert!(one_of(NEWER, err.clone()), "{err:?}");
        assert_eq!(s.db().prefs_digest().unwrap(), before, "nichts geschrieben");
        // Die ganze Zeile ersetzen behält das rohe Feld ebenso
        s.db().set_own_prefs(&Prefs { favorites: vec!["x".into()], ..Prefs::default() }).unwrap();
        let v = plain_of(s);
        assert_eq!(v["favorites"], serde_json::json!(["x"]));
        assert_eq!(v["rdp_default"]["sound"]["sound"], "Zukunft");
    }

    #[test]
    fn unreadable_exception_kept() {
        use crate::rdp_personal::{ExBlock, RdpException};
        let o = org(&[]);
        let s = &o.admin;
        put_plain(s, r#"{"rdp_exceptions":{"c1":{"window":{"Zukunft":{}}},"c2":{"look":"Connection"}}}"#);
        let raw = plain_of(s)["rdp_exceptions"]["c1"].clone();
        let p = FileOps::own_prefs(s);
        assert_eq!(p.rdp_exceptions.keys().collect::<Vec<_>>(), ["c2"]);
        assert_eq!(p.rdp_exceptions["c2"].look, Some(ExBlock::Connection));
        // Die lesbare ändern
        FileOps::update_prefs(s, &mut |p| {
            p.rdp_exceptions.insert("c2".into(), RdpException { sound: Some(ExBlock::Connection), ..Default::default() });
            true
        })
        .unwrap();
        let v = plain_of(s);
        assert_eq!(v["rdp_exceptions"]["c1"], raw);
        assert_eq!(v["rdp_exceptions"]["c2"], serde_json::json!({"sound": "Connection"}));
        // Die lesbare entfernen
        FileOps::update_prefs(s, &mut |p| p.rdp_exceptions.remove("c2").is_some()).unwrap();
        assert_eq!(plain_of(s)["rdp_exceptions"], serde_json::json!({"c1": raw}));
        // Die unlesbare ersetzen (auch in anderer Schreibweise) wird abgelehnt
        let before = s.db().prefs_digest().unwrap();
        for key in ["c1", "C1"] {
            let err = FileOps::update_prefs(s, &mut |p| {
                p.rdp_exceptions.insert(key.into(), RdpException { look: Some(ExBlock::Connection), ..Default::default() });
                true
            })
            .err();
            assert!(one_of(NEWER, err.clone()), "{key}: {err:?}");
        }
        assert_eq!(s.db().prefs_digest().unwrap(), before);
    }

    /// Zugang zum RustDesk-Server: steht nie lesbar in der Datei, kommt so zurück, behält
    /// unbekannte Unterfelder und verschwindet beim Entfernen ganz.
    #[test]
    fn rustdesk_account_roundtrip() {
        let o = org(&[]);
        let s = &o.admin;
        put_plain(s, r#"{"favorites":["c1"],"rustdesk":{"url":"https://rd.test","token":"GEHEIMTOKEN","zukunft":1}}"#);
        let a = FileOps::own_prefs(s).rustdesk.expect("gelesen");
        assert_eq!((a.url.as_str(), a.token.as_str(), a.pass_password), ("https://rd.test", "GEHEIMTOKEN", true));
        s.set_favorite("c2", true).unwrap();
        assert_eq!(plain_of(s)["rustdesk"], serde_json::json!({"url": "https://rd.test", "token": "GEHEIMTOKEN", "zukunft": 1}));
        let file = std::fs::read(s.db().path()).unwrap();
        assert!(!file.windows(11).any(|w| w == b"GEHEIMTOKEN"), "nicht im Klartext in der Datei");
        FileOps::update_prefs(s, &mut |p| {
            p.rustdesk = None;
            true
        })
        .unwrap();
        assert!(plain_of(s).get("rustdesk").is_none());
    }

    /// AD-Konto der Remotehilfe: wie der Zugang zum RustDesk-Server, und in keiner Ausgabe.
    #[test]
    fn remotehelp_account_roundtrip() {
        let o = org(&[]);
        let s = &o.admin;
        put_plain(s, r#"{"favorites":["c1"],"remotehelp":{"user":"FIRMA\\anna","password":"GEHEIMWORT","zukunft":1}}"#);
        let p = FileOps::own_prefs(s);
        let a = p.remotehelp.clone().expect("gelesen");
        assert_eq!((a.user.as_str(), a.password.as_str()), ("FIRMA\\anna", "GEHEIMWORT"));
        assert!(!format!("{p:?} {a:?}").contains("GEHEIMWORT"));
        s.set_favorite("c2", true).unwrap();
        assert_eq!(plain_of(s)["remotehelp"]["zukunft"], 1);
        let file = std::fs::read(s.db().path()).unwrap();
        assert!(!file.windows(10).any(|w| w == b"GEHEIMWORT"), "nicht im Klartext in der Datei");
        // Nur ein Domänencontroller ohne Konto bleibt, geleert kommt er nicht zurück
        for server in ["10.0.0.1", ""] {
            let a = crate::remotehelp::Account { user: "anna".into(), server: server.into(), ..Default::default() };
            FileOps::update_prefs(s, &mut |p| {
                p.remotehelp = Some(a.clone());
                true
            })
            .unwrap();
            assert_eq!(FileOps::own_prefs(s).remotehelp, Some(a));
        }
        FileOps::update_prefs(s, &mut |p| {
            p.remotehelp = None;
            true
        })
        .unwrap();
        assert!(plain_of(s).get("remotehelp").is_none());
    }

    /// Eine neuere Fassung mit unbekannten Unterfeldern im Standard und in zwei Ausnahmen
    const SUBFIELD_ROW: &str = r#"{"favorites":["c1"],"options":{"PingIpv4":"1"},"rdp_default":{"window":{"display":"Window","resolution":"800x600","smart_sizing":true,"dynamic_resolution":false,"zukunft":{"a":1}}},"rdp_exceptions":{"c1":{"window":{"Own":{"display":"Tab","resolution":"1024x768","smart_sizing":false,"dynamic_resolution":true,"zukunft":2}},"look":"Connection","neuer_block":"Connection"},"c2":{"sound":{"Own":{"sound":"Local","audio_capture":false,"keyboard_hook":"Local","zukunft":3}}}}}"#;

    /// Unveränderte Felder und Ausnahmen gehen roh zurück, samt Unterfeldern, die diese Fassung
    /// nicht kennt; nur was sich geändert hat, wird neu erzeugt (und verliert sie dabei).
    #[test]
    fn unchanged_parts_written_back_raw() {
        let o = org(&[]);
        let s = &o.admin;
        put_plain(s, SUBFIELD_ROW);
        let raw = plain_of(s);
        let p = FileOps::own_prefs(s);
        assert!(p.unread.is_empty() && p.unread_exceptions.is_empty(), "lesbar: {:?} {:?}", p.unread, p.unread_exceptions);
        assert_eq!(p.rdp_exceptions.len(), 2);
        // Nur ein Favorit: Standard und beide Ausnahmen Byte für Byte wie gelesen
        s.set_favorite("c9", true).unwrap();
        let v = plain_of(s);
        assert_eq!(v["favorites"], serde_json::json!(["c1", "c9"]));
        for k in ["rdp_default", "options"] {
            assert_eq!(serde_json::to_string(&v[k]).unwrap(), serde_json::to_string(&raw[k]).unwrap(), "{k}");
        }
        assert_eq!(v["rdp_default"]["window"]["zukunft"], serde_json::json!({"a": 1}));
        for c in ["c1", "c2"] {
            assert_eq!(serde_json::to_string(&v["rdp_exceptions"][c]).unwrap(), serde_json::to_string(&raw["rdp_exceptions"][c]).unwrap(), "{c}");
        }
        // Genau diese Ausnahme ändern: sie wird neu geschrieben, die andere und der Standard bleiben roh
        FileOps::update_prefs(s, &mut |p| {
            p.rdp_exceptions.get_mut("c1").unwrap().look = None;
            true
        })
        .unwrap();
        let v = plain_of(s);
        assert_eq!(v["rdp_exceptions"]["c1"]["look"], serde_json::Value::Null, "Änderung geschrieben");
        assert!(v["rdp_exceptions"]["c1"].get("neuer_block").is_none(), "neu erzeugt, Unbekanntes darf wegfallen");
        assert_eq!(v["rdp_exceptions"]["c2"], raw["rdp_exceptions"]["c2"]);
        assert_eq!(v["rdp_default"], raw["rdp_default"]);
        // Den Standard ändern: neu erzeugt, die Ausnahme c2 bleibt roh
        FileOps::update_prefs(s, &mut |p| {
            p.rdp_default.window.as_mut().unwrap().resolution = "1280x800".into();
            true
        })
        .unwrap();
        let v = plain_of(s);
        assert_eq!(v["rdp_default"]["window"]["resolution"], "1280x800");
        assert!(v["rdp_default"]["window"].get("zukunft").is_none());
        assert_eq!(v["rdp_exceptions"]["c2"], raw["rdp_exceptions"]["c2"]);
        assert_eq!(v["options"], raw["options"]);
    }

    /// Ein Standard nur mit einem Block, den diese Fassung nicht kennt, liest sich leer und bleibt
    /// beim Schreiben eines Favoriten trotzdem stehen; ein bewusst geleerter fällt weg.
    #[test]
    fn unknown_default_block_survives() {
        let o = org(&[]);
        let s = &o.admin;
        put_plain(s, r#"{"favorites":[],"rdp_default":{"neuer_block":{"x":1}}}"#);
        assert!(FileOps::own_prefs(s).rdp_default.is_empty());
        s.set_favorite("c1", true).unwrap();
        assert_eq!(plain_of(s)["rdp_default"], serde_json::json!({"neuer_block": {"x": 1}}));
        // Gesetzt und wieder geleert: nicht mehr wie gelesen, fällt weg
        put_plain(s, r#"{"favorites":[],"rdp_default":{"look":{"color_depth":16}}}"#);
        FileOps::update_prefs(s, &mut |p| {
            p.rdp_default.look = None;
            true
        })
        .unwrap();
        assert!(plain_of(s).get("rdp_default").is_none());
    }

    /// Fehlt einem Block ein Feld (eine neuere Fassung hat es entfernt), gilt sein Standardwert.
    #[test]
    fn value_struct_missing_field_defaults() {
        use crate::model::{RdpDisplay, Where3};
        use crate::rdp_personal::{LookVals, SoundVals, WindowVals};
        let p: Prefs = serde_json::from_str(r#"{"rdp_default":{"window":{"display":"Window","resolution":"800x600"},"look":{"color_depth":16},"sound":{}}}"#).unwrap();
        assert!(p.unread.is_empty(), "{:?}", p.unread);
        assert_eq!(p.rdp_default.window, Some(WindowVals { display: RdpDisplay::Window, resolution: "800x600".into(), ..WindowVals::default() }));
        assert_eq!(p.rdp_default.look, Some(LookVals { color_depth: 16, ..LookVals::default() }));
        assert_eq!(p.rdp_default.sound, Some(SoundVals { sound: Where3::Local, ..SoundVals::default() }));
    }

    /// Eine Zeile, die kein JSON-Objekt ist, gilt weiter als leer (R2).
    #[test]
    fn non_object_row_reads_empty() {
        let o = org(&[]);
        let s = &o.admin;
        for plain in ["5", "[1,2]", "kein json"] {
            put_plain(s, plain);
            assert_eq!(FileOps::own_prefs(s), Prefs::default(), "{plain}");
        }
        s.set_favorite("c1", true).unwrap();
        assert_eq!(favs(s), ["c1"]);
    }
}
