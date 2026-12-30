//! Datenbankschlüssel erneuern (nur Administratoren), der Teil in der Datei: alles, was unter dem
//! Datenbankschlüssel liegt, wird neu versiegelt, jedes aktive Konto bekommt den neuen Schlüssel
//! in `users.key_box`, gesperrte Konten verlieren den Zugang. Zeilen unter einem Ring
//! (geschützte Ordner, persönliche Bereiche) bleiben unberührt. Protokolltexte werden nie
//! umgeschrieben (ihr Hash deckt den Blob), der alte Schlüssel bleibt deshalb in `meta.old_keys`.

use crate::fault::{Fault, Kind};
use rusqlite::{params, OptionalExtension};

use crate::dbfile::crypto::{self, SecretKey};
use crate::dbfile::file::{from_hex, key_check, read_old_keys_strict, sql_err, to_hex, AccountState, DbFile};
use crate::dbfile::store::{ids_under_db_key, reseal, APPS, CONFIGS, CONNS, CREDS, FOLDERS, ICONS, KEYSEQS, PROFILES};
use crate::i18n::t;

/// Was das Erneuern getan hat.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DbKeyReport {
    /// Neu versiegelte Einträge (Zeilen unter dem Datenbankschlüssel und die Einstellungen)
    pub resealed: usize,
    /// Aktive und pausierte Konten, die den neuen Schlüssel bekommen haben
    pub delivered: usize,
    /// Gesperrte Konten, die den Zugang verloren haben
    pub locked: usize,
    /// Ordner, deren Schlüssel nach einem Entzug weiter offen ist, je einer mit Grund (füllt `FileStore` aus `retry_pending_rekey`)
    pub pending: Vec<String>,
}

/// Welcher Datenbankschlüssel gilt für `conn`? Passt einer der `candidates` zu `meta.key_check`,
/// dieser; sonst der aus der eigenen `key_box` (mit dem Box-Schlüssel des Kontos geöffnet), sofern
/// er passt; sonst `KeyMismatch`. Fehlt `key_check` (ältere Datei), gilt der erste Kandidat.
/// Schreibt nichts: Übernehmen heißt, den Schlüssel im Speicher zu tauschen.
pub(super) fn adopt_key(conn: &rusqlite::Connection, me_id: &str, candidates: &[SecretKey], boxkey: Option<&SecretKey>) -> Result<SecretKey, Fault> {
    let check: Option<String> = conn.query_row("SELECT value FROM meta WHERE key='key_check'", [], |r| r.get(0)).optional().map_err(sql_err)?;
    let Some(check) = check else {
        return candidates.first().cloned().ok_or_else(|| Fault::from(Kind::KeyMismatch));
    };
    if let Some(k) = candidates.iter().find(|k| key_check(k) == check) {
        return Ok(k.clone());
    }
    let sealed: Option<Vec<u8>> =
        conn.query_row("SELECT key_box FROM users WHERE id=?1", params![me_id], |r| r.get(0)).optional().map_err(sql_err)?.flatten();
    if let (Some(boxkey), Some(sealed)) = (boxkey, sealed) {
        let delivered = crypto::box_open(boxkey, &sealed, format!("dbkey-box:{me_id}").as_bytes())
            .ok()
            .and_then(|b| <[u8; 32]>::try_from(b).ok())
            .map(SecretKey);
        // Die key_box ist anonym versiegelt und der Box-Schlüssel öffentlich: jeder mit Schreibzugriff
        // auf die Datei könnte einen eigenen Schlüssel samt passendem key_check unterschieben. Echt
        // ist er nur, wenn `old_keys` (mit dem neuen Schlüssel versiegelt) einen Schlüssel enthält,
        // den diese Sitzung schon hatte: jedes echte Erneuern trägt den Vorgänger dort ein.
        if let Some(k) = delivered.filter(|k| key_check(k) == check) {
            let olds = read_old_keys_strict(conn, &k)?;
            if olds.iter().any(|o| candidates.iter().any(|c| c.0 == o.0)) {
                return Ok(k);
            }
        }
    }
    Err(Kind::KeyMismatch.into())
}

impl DbFile {
    /// Hat das Konto den Datenbankschlüssel in der Datei (`wrapped_key` nicht leer)? Nach dem
    /// Erneuern ist er bei gesperrten Konten leer: sie brauchen erst ein neues Kennwort.
    /// Unbekannte und entfernte Konten: nein.
    pub fn holds_db_key(&self, id: &str) -> bool {
        self.conn()
            .query_row("SELECT length(wrapped_key) > 0 FROM users WHERE id=?1 AND removed=0", params![id], |r| r.get::<_, bool>(0))
            .optional()
            .ok()
            .flatten()
            .unwrap_or(false)
    }

    /// Erneuert den Datenbankschlüssel. Lesen und Schreiben laufen in einer Transaktion; scheitert
    /// etwas, bleibt die Datei, wie sie war. Danach gilt der neue Schlüssel auch im Speicher.
    pub fn rotate_db_key(&self) -> Result<DbKeyReport, Fault> {
        self.require_admin()?;
        let old = self.key();
        let new = SecretKey::random();
        let check = key_check(&new);
        // Alles Lesen und Schreiben unter der Schreibsperre (dieselbe Verbindung): Konten, Box-Schlüssel
        // und frühere Schlüssel wie sie jetzt in der Datei stehen. Ein anderer Administrator kann so
        // kein Konto zwischen Lesen und Schreiben sperren oder anlegen.
        let (resealed, delivered, n_locked) = self.write(|tx, ctx| {
            let stored: Option<String> = tx.query_row("SELECT value FROM meta WHERE key='key_check'", [], |r| r.get(0)).optional().map_err(sql_err)?;
            if stored.is_some_and(|c| c != key_check(&old)) {
                return Err(t(
                    "Die Datei hat inzwischen einen anderen Datenbankschlüssel. Bitte neu anmelden.",
                    "The file now has a different database key. Please sign in again.",
                )
                .into());
            }
            let users = self.users_checked()?;
            let pubs = self.box_pubs_checked()?;
            // Ohne signierten Box-Schlüssel ließe sich der neue Schlüssel nicht zustellen
            let mut missing: Vec<&str> =
                users.iter().filter(|u| u.state != AccountState::Blocked && pubs.get(&u.id).cloned().flatten().is_none()).map(|u| u.username.as_str()).collect();
            if !missing.is_empty() {
                missing.sort();
                return Err(format!(
                    "{} {} {}",
                    t(
                        "Diese Benutzer haben keinen gültigen Box-Schlüssel und könnten den neuen Datenbankschlüssel nicht bekommen:",
                        "These users have no valid box key and could not receive the new database key:"
                    ),
                    missing.join(", "),
                    t(
                        "Bitte für diese Konten das Kennwort zurücksetzen oder sie einmal anmelden lassen (pausierte dafür kurz aktivieren), dann erneut versuchen.",
                        "Please reset the password of these accounts or let them sign in once (activate paused ones briefly for that), then try again."
                    )
                ).into());
            }
            // Frühere Schlüssel bleiben lesbar (Protokolltexte werden nicht umgeschrieben), älteste zuerst
            let mut olds: Vec<u8> = read_old_keys_strict(tx, &old)?.iter().flat_map(|k| k.0).collect();
            olds.extend(old.0);
            let olds_hex = to_hex(&crypto::seal(&new, &olds, b"old_keys"));
            zeroize::Zeroize::zeroize(&mut olds);
            let mut deliveries = Vec::new();
            for u in users.iter().filter(|u| u.state != AccountState::Blocked) {
                let pk = pubs.get(&u.id).cloned().flatten().expect("oben geprüft");
                deliveries.push((u.id.clone(), crypto::box_seal(&pk, &new.0, format!("dbkey-box:{}", u.id).as_bytes())?));
            }
            let locked: Vec<String> = users.iter().filter(|u| u.state == AccountState::Blocked).map(|u| u.id.clone()).collect();
            // Gezählt werden nur Konten, die der Schlüssel noch nicht ausgesperrt hat
            let mut n_locked = 0;
            for id in &locked {
                let len: i64 = tx.query_row("SELECT length(wrapped_key) FROM users WHERE id=?1", params![id], |r| r.get(0)).map_err(sql_err)?;
                if len > 0 {
                    n_locked += 1;
                }
            }
            let delivered = deliveries.len();
            // Welche Zeilen unter dem Datenbankschlüssel liegen, sagt der Baum (Scope `None`)
            let mut n = 0;
            {
                let rings = self.rings_for_write()?;
                for kind in [FOLDERS, CONNS, CREDS, PROFILES, CONFIGS, APPS, KEYSEQS, ICONS] {
                    let ids = ids_under_db_key(tx, &rings, kind)?;
                    reseal(tx, kind, &ids, &old, &new, None)?;
                    n += ids.len();
                }
            }
            let settings: Option<String> = tx.query_row("SELECT value FROM meta WHERE key='settings'", [], |r| r.get(0)).optional().map_err(sql_err)?;
            if let Some(hex) = settings {
                let plain = from_hex(&hex)
                    .and_then(|b| crypto::open(&old, &b, b"settings").ok())
                    .ok_or_else(|| t("Die Datenbank-Einstellungen lassen sich nicht öffnen.", "The database settings cannot be opened.").to_string())?;
                let sealed = to_hex(&crypto::seal(&new, &plain, b"settings"));
                tx.execute("UPDATE meta SET value=?1 WHERE key='settings'", params![sealed]).map_err(sql_err)?;
                n += 1;
            }
            tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('key_check', ?1)", params![check]).map_err(sql_err)?;
            tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('old_keys', ?1)", params![olds_hex]).map_err(sql_err)?;
            for (id, kb) in &deliveries {
                tx.execute("UPDATE users SET key_box=?1 WHERE id=?2", params![kb, id]).map_err(sql_err)?;
            }
            for id in &locked {
                tx.execute("UPDATE users SET wrapped_key=X'', key_box=NULL WHERE id=?1", params![id]).map_err(sql_err)?;
            }
            // Der Eintrag selbst ist schon mit dem neuen Schlüssel versiegelt
            let details = format!(
                "{n} Einträge neu verschlüsselt; zugestellt an {delivered} {}, {n_locked} {} ohne Zugang",
                if delivered == 1 { "Konto" } else { "Konten" },
                if n_locked == 1 { "gesperrtes Konto" } else { "gesperrte Konten" }
            );
            ctx.audit_in(tx, &new, None, "Datenbankschlüssel erneuert", "Datenbank", crate::model::ROOT_FOLDER, &details)?;
            Ok((n, delivered, n_locked))
        })?;
        // Erst nach dem Commit: der neue Schlüssel gilt im Speicher, Ringe und Konto werden neu gelesen
        self.set_key(new);
        self.rings_dirty();
        self.reload_ident()?;
        Ok(DbKeyReport { resealed, delivered, locked: n_locked, pending: Vec::new() })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::dbfile::file::Role;
    use crate::dbfile::rings::tests::{login, org, Org, START};
    use crate::model::*;
    use crate::store::{FileOps, Store};

    type Blob = (String, Vec<u8>, String);

    /// Alle Zeilen der Tabellen, die ohne Ring unter dem Datenbankschlüssel liegen: Tabelle,
    /// Inhalt, AAD.
    fn blobs(o: &Org) -> Vec<Blob> {
        let c = rusqlite::Connection::open(&o.path).unwrap();
        let mut out = Vec::new();
        let mut grab = |sql: &str, table: &str, aad: &dyn Fn(&rusqlite::Row) -> String| {
            let mut st = c.prepare(sql).unwrap();
            let rows: Vec<(Vec<u8>, String)> = st.query_map([], |r| Ok((r.get(0)?, aad(r)))).unwrap().collect::<Result<_, _>>().unwrap();
            assert!(!rows.is_empty(), "keine Zeilen in {table}");
            out.extend(rows.into_iter().map(|(d, a)| (table.to_string(), d, a)));
        };
        grab("SELECT data, id FROM folders", "folders", &|r| format!("folder:{}", r.get::<_, String>(1).unwrap()));
        grab("SELECT data, id, version FROM connections", "connections", &|r| format!("conn:{}:{}", r.get::<_, String>(1).unwrap(), r.get::<_, i64>(2).unwrap()));
        grab("SELECT data, id, version FROM credentials", "credentials", &|r| format!("cred:{}:{}", r.get::<_, String>(1).unwrap(), r.get::<_, i64>(2).unwrap()));
        grab("SELECT data, id, version FROM profiles", "profiles", &|r| format!("prof:{}:{}", r.get::<_, String>(1).unwrap(), r.get::<_, i64>(2).unwrap()));
        grab("SELECT data, protocol FROM configs", "configs", &|r| format!("config:{}", r.get::<_, String>(1).unwrap()));
        grab("SELECT data, id FROM apps", "apps", &|r| format!("app:{}", r.get::<_, i64>(1).unwrap()));
        grab("SELECT data, id FROM keyseqs", "keyseqs", &|r| format!("keyseq:{}", r.get::<_, String>(1).unwrap()));
        grab("SELECT data, id FROM icons", "icons", &|r| format!("icon:{}", r.get::<_, String>(1).unwrap()));
        out
    }

    fn settings_blob(o: &Org) -> Vec<u8> {
        let c = rusqlite::Connection::open(&o.path).unwrap();
        let hex: String = c.query_row("SELECT value FROM meta WHERE key='settings'", [], |r| r.get(0)).unwrap();
        from_hex(&hex).unwrap()
    }

    /// Eine Verbindung mit allem, was unter dem Datenbankschlüssel liegt.
    fn fill(s: &crate::dbfile::store::FileStore) -> Connection {
        let mut cred = Credential::new(Protocol::Rdp, false);
        cred.name = "Vorher-Zugang".into();
        cred.password = "geheim-1".into();
        s.save_credential(&cred).unwrap();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "Vorher".into();
        s.save_connection(&c).unwrap();
        let mut grp = SettingProfile::new(Protocol::Rdp, true);
        grp.scope = ROOT_FOLDER.to_string();
        s.save_setting_profile(&grp).unwrap();
        s.save_icon(&IconRow { id: "ic-1".into(), png: vec![1, 2, 3], system: false, name: "Symbol".into() }).unwrap();
        s.save_app(&ExtApp { name: "Programm".into(), path: "x.exe".into(), ..ExtApp::default() }).unwrap();
        s.save_keyseq(&KeySequence { id: "ks-1".into(), name: "Folge".into(), sequence: "abc".into(), ..Default::default() }).unwrap();
        s.set_config_blob(Protocol::Rdp, br#"{"Beispiel":"1"}"#.to_vec()).unwrap();
        s.rename("Neuer Name").unwrap();
        c
    }

    #[test]
    fn old_key_opens_nothing() {
        let o = org(&[("ed", Role::Editor)]);
        fill(&o.admin);
        let f = o.admin.db();
        let alt = f.key();
        let r = f.rotate_db_key().unwrap();
        assert_eq!((r.delivered, r.locked), (2, 0));
        let mut after = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        after.name = "Nachher".into();
        o.admin.save_connection(&after).unwrap();
        let tables: std::collections::HashSet<String> = blobs(&o).iter().map(|b| b.0.clone()).collect();
        assert_eq!(tables.len(), 8);
        for (table, data, aad) in blobs(&o) {
            assert!(crypto::open(&alt, &data, aad.as_bytes()).is_err(), "{table} {aad} öffnet noch mit dem alten Schlüssel");
            assert!(crypto::open(&f.key(), &data, aad.as_bytes()).is_ok(), "{table} {aad} öffnet nicht mit dem neuen");
        }
        assert!(crypto::open(&alt, &settings_blob(&o), b"settings").is_err());
        assert!(crypto::open(&f.key(), &settings_blob(&o), b"settings").is_ok());
        // Gelesen wird alles weiter, auch nach dem Neuöffnen des Speichers
        assert!(o.admin.load_connections().iter().any(|c| c.name == "Vorher"));
        assert!(o.admin.load_connections().iter().any(|c| c.name == "Nachher"));
        assert_eq!(o.admin.db().settings_get().get("DatabaseName").map(String::as_str), Some("Neuer Name"));
        assert!(o.admin.load_credentials().iter().any(|c| c.password == "geheim-1"));
    }

    #[test]
    fn audit_texts_stay_readable() {
        let o = org(&[("ed", Role::Editor)]);
        let f = o.admin.db();
        let before = f.verify_audit().unwrap();
        let sealed_first = |o: &Org| -> Vec<u8> {
            rusqlite::Connection::open(&o.path).unwrap().query_row("SELECT details FROM audit WHERE seq=1", [], |r| r.get(0)).unwrap()
        };
        let first = sealed_first(&o);
        let alt = f.key();
        f.rotate_db_key().unwrap();
        assert_eq!(f.verify_audit().unwrap(), before + 1);
        f.reload_ident().unwrap();
        assert!(!f.role_downgraded());
        assert_eq!(f.me().role, Role::Admin);
        // Der Text von vorher ist unverändert und öffnet mit einem früheren Schlüssel
        assert_eq!(sealed_first(&o), first);
        assert!(crypto::open(&f.key(), &first, b"audit:1").is_err());
        let olds = f.old_keys();
        assert_eq!(olds.len(), 1);
        assert_eq!(olds[0].0, alt.0);
        assert!(crypto::open(&olds[0], &first, b"audit:1").is_ok());
        // Genau ein neuer Eintrag, sein Text mit dem neuen Schlüssel versiegelt
        let c = rusqlite::Connection::open(&o.path).unwrap();
        let rows: Vec<(i64, Vec<u8>, String)> = c
            .prepare("SELECT seq, details, object_id FROM audit WHERE action='Datenbankschlüssel erneuert'")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows.len(), 1);
        let text = String::from_utf8(crypto::open(&f.key(), &rows[0].1, format!("audit:{}", rows[0].0).as_bytes()).unwrap()).unwrap();
        assert!(text.contains("zugestellt an 2 Konten"), "{text}");
        assert_eq!(rows[0].2, ROOT_FOLDER);
        // Neu angemeldet: der Administrator übernimmt den neuen Schlüssel aus seiner key_box und
        // liest die Protokolltexte beider Zeiträume
        let (again, _) = crate::dbfile::file::DbFile::open(&o.path, "admin", &login("pw")).unwrap();
        assert_eq!(again.key().0, f.key().0);
        assert!(!again.role_downgraded());
        assert_eq!(again.verify_audit().unwrap(), before + 1);
    }

    #[test]
    fn rotation_delivers_and_locks() {
        let o = org(&[("ed", Role::Editor), ("ro", Role::Reader)]);
        let (ed_id, ro_id) = (o.id("ed"), o.id("ro"));
        let ed = o.open("ed");
        let ed_box = ed.db().boxkey().expect("Box-Schlüssel");
        o.admin.update_user(&ro_id, "ro", Role::Reader, AccountState::Blocked, Default::default()).unwrap();
        let r = o.admin.db().rotate_db_key().unwrap();
        assert_eq!((r.delivered, r.locked), (2, 1));
        // Ein Konto, das schon ausgesperrt ist, zählt beim nächsten Erneuern nicht noch einmal
        let r2 = o.admin.db().rotate_db_key().unwrap();
        assert_eq!((r2.delivered, r2.locked), (2, 0));
        let c = rusqlite::Connection::open(&o.path).unwrap();
        let (wrapped, kb): (Vec<u8>, Option<Vec<u8>>) =
            c.query_row("SELECT wrapped_key, key_box FROM users WHERE id=?1", [&ro_id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert!(wrapped.is_empty() && kb.is_none());
        let kb: Vec<u8> = c.query_row("SELECT key_box FROM users WHERE id=?1", [&ed_id], |r| r.get::<_, Option<Vec<u8>>>(0)).unwrap().expect("key_box");
        let got = crypto::box_open(&ed_box, &kb, format!("dbkey-box:{ed_id}").as_bytes()).unwrap();
        assert_eq!(got, o.admin.db().key().0.to_vec());
        let own: Vec<u8> = c.query_row("SELECT key_box FROM users WHERE id=?1", [o.id("admin")], |r| r.get(0)).unwrap();
        assert!(!own.is_empty());
    }

    /// Alles, was unter einem Ring liegt, samt den Freigaben.
    fn ring_rows(o: &Org, ids: &[&str]) -> HashMap<String, Vec<Vec<u8>>> {
        let c = rusqlite::Connection::open(&o.path).unwrap();
        let mut out = HashMap::new();
        for (table, col) in [("folders", "id"), ("connections", "folder_id"), ("credentials", "scope"), ("profiles", "scope")] {
            let mut v = Vec::new();
            for id in ids {
                let mut st = c.prepare(&format!("SELECT data FROM {table} WHERE {col}=?1 ORDER BY id")).unwrap();
                v.extend(st.query_map([id], |r| r.get::<_, Vec<u8>>(0)).unwrap().collect::<Result<Vec<_>, _>>().unwrap());
            }
            out.insert(table.to_string(), v);
        }
        let mut st = c.prepare("SELECT wrapped FROM group_access ORDER BY folder_id, user_id").unwrap();
        out.insert("group_access".into(), st.query_map([], |r| r.get::<_, Vec<u8>>(0)).unwrap().collect::<Result<_, _>>().unwrap());
        out
    }

    #[test]
    fn rings_untouched_by_rotation() {
        let o = org(&[("ed", Role::Editor)]);
        let ed = o.open("ed");
        ed.db().change_own_password(&login(START), "ed-kennwort-1").unwrap();
        let mut a = Folder::new(ROOT_FOLDER, "Geschützt");
        a.id = "aaaaaaaa-0000-0000-0000-000000000001".into();
        o.admin.save_folder(&a).unwrap();
        o.admin.set_folder_access(&a.id, true, vec![(o.id("ed"), true)]).unwrap();
        let mut cred = Credential::new(Protocol::Rdp, false);
        cred.scope = a.id.clone();
        o.admin.save_credential(&cred).unwrap();
        o.admin.save_connection(&Connection::new(&a.id, Protocol::Rdp)).unwrap();
        o.admin.save_setting_profile(&{
            let mut p = SettingProfile::new(Protocol::Rdp, true);
            p.scope = a.id.clone();
            p
        })
        .unwrap();
        ed.create_personal_area().unwrap();
        let area = ed.personal_area().expect("Bereich");
        ed.save_connection(&Connection::new(&area, Protocol::Rdp)).unwrap();
        let mut c2 = Credential::new(Protocol::Rdp, false);
        c2.scope = area.clone();
        ed.save_credential(&c2).unwrap();
        let ids = [a.id.as_str(), area.as_str()];
        let vorher = ring_rows(&o, &ids);
        assert!(vorher.values().all(|v| !v.is_empty()), "Vorbedingung: jede Tabelle hat Ringzeilen");
        o.admin.db().rotate_db_key().unwrap();
        assert_eq!(ring_rows(&o, &ids), vorher);
        // Der Bereich bleibt für `ed` lesbar (Ring, nicht Datenbankschlüssel)
        assert!(ed.load_connections().iter().any(|c| c.parent == area));
    }

    #[test]
    fn rotate_twice_keeps_history() {
        let o = org(&[("ed", Role::Editor)]);
        let f = o.admin.db();
        let k0 = f.key();
        f.rotate_db_key().unwrap();
        let k1 = f.key();
        f.rotate_db_key().unwrap();
        let olds = f.old_keys();
        assert_eq!(olds.len(), 2);
        assert_eq!((olds[0].0, olds[1].0), (k0.0, k1.0));
        let c = rusqlite::Connection::open(&o.path).unwrap();
        let rows: Vec<(i64, Vec<u8>)> =
            c.prepare("SELECT seq, details FROM audit ORDER BY seq").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
        assert!(rows.len() >= 4);
        for (seq, sealed) in &rows {
            assert!(crate::dbfile::file::open_audit_text(&f.key(), &olds, sealed, *seq).is_some(), "Eintrag {seq} nicht lesbar");
        }
        assert!(f.verify_audit().is_ok());
        assert!(!f.role_downgraded());
    }

    /// Ist die Liste der früheren Schlüssel beschädigt, scheitert das Erneuern und die Datei bleibt
    /// unberührt (sonst gingen alle früheren Schlüssel verloren).
    #[test]
    fn damaged_old_keys_block_rotation() {
        let o = org(&[("ed", Role::Editor)]);
        fill(&o.admin);
        let f = o.admin.db();
        f.rotate_db_key().unwrap();
        let key = f.key();
        let head = f.audit_head();
        let before = blobs(&o);
        let kb = |o: &Org| -> Vec<Option<Vec<u8>>> {
            let c = rusqlite::Connection::open(&o.path).unwrap();
            let mut st = c.prepare("SELECT key_box FROM users ORDER BY id").unwrap();
            let v: Vec<Option<Vec<u8>>> = st.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
            v
        };
        let boxes = kb(&o);
        rusqlite::Connection::open(&o.path).unwrap().execute("UPDATE meta SET value='zz' WHERE key='old_keys'", []).unwrap();
        assert!(f.rotate_db_key().is_err());
        assert_eq!(f.audit_head(), head);
        assert_eq!(f.key().0, key.0);
        assert_eq!(blobs(&o), before);
        assert_eq!(kb(&o), boxes);
    }

    /// Hat ein anderes Programm den Schlüssel inzwischen erneuert, schreibt dieses Erneuern nichts.
    #[test]
    fn stale_key_blocks_rotation() {
        let o = org(&[("ed", Role::Editor)]);
        let f = o.admin.db();
        rusqlite::Connection::open(&o.path).unwrap().execute("UPDATE meta SET value='00' WHERE key='key_check'", []).unwrap();
        let head = f.audit_head();
        assert!(f.rotate_db_key().is_err());
        assert_eq!(f.audit_head(), head);
    }

    #[test]
    fn reader_cannot_rotate() {
        let o = org(&[("ro", Role::Reader)]);
        let ro = o.open("ro");
        let head = ro.db().audit_head();
        let before = ro.db().key().0;
        assert!(ro.db().rotate_db_key().is_err());
        assert_eq!(ro.db().audit_head(), head);
        assert_eq!(ro.db().key().0, before);
        assert_eq!(o.admin.db().audit_head(), head);
    }

    /// Eine Datei mit Vorher-Daten, vom Administrator erneuert, danach ein "Nachher".
    fn rotated(others: &[(&str, Role)]) -> Org {
        let o = org(others);
        fill(&o.admin);
        o.admin.db().rotate_db_key().unwrap();
        let mut after = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        after.name = "Nachher".into();
        o.admin.save_connection(&after).unwrap();
        o
    }

    fn reads_all(s: &crate::dbfile::store::FileStore) -> bool {
        let names: Vec<String> = s.load_connections().into_iter().map(|c| c.name).collect();
        names.iter().any(|n| n == "Vorher") && names.iter().any(|n| n == "Nachher") && s.load_credentials().iter().any(|c| c.password == "geheim-1")
    }

    fn key_box_of(o: &Org, id: &str) -> Option<Vec<u8>> {
        rusqlite::Connection::open(&o.path).unwrap().query_row("SELECT key_box FROM users WHERE id=?1", [id], |r| r.get(0)).unwrap()
    }

    #[test]
    fn login_adopts_via_key_box() {
        let o = rotated(&[("ed", Role::Editor)]);
        let before = std::fs::read(&o.path).unwrap();
        let ed = o.open("ed");
        assert!(reads_all(&ed));
        assert_eq!(ed.db().key().0, o.admin.db().key().0);
        assert_eq!(std::fs::read(&o.path).unwrap(), before, "die Anmeldung hat die Datei verändert");
        let ed2 = o.open("ed");
        assert!(reads_all(&ed2));
        assert_eq!(std::fs::read(&o.path).unwrap(), before);
    }

    #[test]
    fn own_password_change_clears_key_box() {
        let o = rotated(&[("ed", Role::Editor)]);
        let ed = o.open("ed");
        let id = o.id("ed");
        assert!(key_box_of(&o, &id).is_some());
        ed.db().change_own_password(&login(START), "ed-kennwort-1").unwrap();
        assert!(key_box_of(&o, &id).is_none());
        let again = o.open_with("ed", "ed-kennwort-1");
        assert!(reads_all(&again));
        assert!(o.admin.db().holds_db_key(&id));
    }

    #[test]
    fn reader_survives_two_rotations() {
        let o = org(&[("ro", Role::Reader)]);
        fill(&o.admin);
        o.admin.db().rotate_db_key().unwrap();
        o.admin.db().rotate_db_key().unwrap();
        let mut after = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        after.name = "Nachher".into();
        o.admin.save_connection(&after).unwrap();
        let ro = o.open("ro");
        assert!(reads_all(&ro));
        assert!(!ro.db().role_downgraded());
        let f = ro.db();
        let olds = f.old_keys();
        assert_eq!(olds.len(), 2);
        let c = rusqlite::Connection::open(&o.path).unwrap();
        let rows: Vec<(i64, Vec<u8>)> =
            c.prepare("SELECT seq, details FROM audit ORDER BY seq").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
        for (seq, sealed) in &rows {
            assert!(crate::dbfile::file::open_audit_text(&f.key(), &olds, sealed, *seq).is_some(), "Eintrag {seq} nicht lesbar");
        }
    }

    /// Pausiert: keine Anmeldung, Freigaben und Kennwort bleiben, auch über ein Erneuern hinweg.
    /// Danach genügt "aktiv". Für den letzten Administrator geht es nicht.
    #[test]
    fn paused_account_keeps_everything() {
        let o = org(&[("ed", Role::Editor), ("adm2", Role::Admin)]);
        fill(&o.admin);
        let a = crate::dbfile::rings::tests::folder(&o.admin, ROOT_FOLDER, "Geheim");
        let (ed, adm2) = (o.id("ed"), o.id("adm2"));
        // Einmal angemeldet: Box-Schlüssel signiert
        drop((o.open("ed"), o.open("adm2")));
        o.admin.set_folder_access(&a.id, true, vec![(ed.clone(), true)]).unwrap();
        let grants = || o.admin.folder_access(&a.id).unwrap().members;
        let before = grants();
        for (id, name, role) in [(&ed, "ed", Role::Editor), (&adm2, "adm2", Role::Admin)] {
            o.admin.update_user(id, name, role, AccountState::Paused, Default::default()).unwrap();
            let err = DbFile::open(&o.path, name, &login(START)).err().unwrap();
            assert!(err.contains("pausiert"), "{err}");
        }
        assert_eq!(grants(), before, "Freigaben bleiben");
        assert_eq!(o.admin.pending_rekey(), 0, "kein Ordnerschlüssel zu erneuern");
        // Pausierte Administratoren zählen nicht als aktiv, der letzte bleibt
        let me = o.admin.me();
        assert!(o.admin.update_user(&me.id, "Admin", Role::Admin, AccountState::Paused, Default::default()).is_err());
        // Beide Schlüssel neu: das pausierte Konto bekommt sie wie ein aktives
        let r = o.admin.db().rotate_db_key().unwrap();
        assert_eq!((r.delivered, r.locked), (3, 0));
        let mut after = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        after.name = "Nachher".into();
        o.admin.save_connection(&after).unwrap();
        assert!(o.admin.db().holds_db_key(&ed));
        o.admin.set_folder_access(&a.id, true, vec![(ed.clone(), false)]).unwrap();
        for (id, name, role) in [(&ed, "ed", Role::Editor), (&adm2, "adm2", Role::Admin)] {
            o.admin.update_user(id, name, role, AccountState::Active, Default::default()).unwrap();
            let s = o.open(name);
            assert_eq!((reads_all(&s), s.load_folders().iter().any(|f| f.id == a.id && f.name == "Geheim")), (true, true), "{name} liest wieder alles");
            assert!(!s.db().role_downgraded());
        }
        // Pausiert, dann gesperrt: jetzt sind die Freigaben weg
        o.admin.update_user(&ed, "ed", Role::Editor, AccountState::Paused, Default::default()).unwrap();
        o.admin.update_user(&ed, "ed", Role::Editor, AccountState::Blocked, Default::default()).unwrap();
        assert!(!grants().iter().any(|m| m.0 == ed));
        o.admin.db().rotate_db_key().unwrap();
        assert!(o.admin.update_user(&ed, "ed", Role::Editor, AccountState::Paused, Default::default()).is_err(), "ohne Schlüssel erst Kennwort zurücksetzen");
        o.admin.verify_audit().unwrap();
    }

    #[test]
    fn locked_out_account_needs_reset() {
        let o = org(&[("ro", Role::Reader)]);
        fill(&o.admin);
        let ro_id = o.id("ro");
        o.admin.update_user(&ro_id, "ro", Role::Reader, AccountState::Blocked, Default::default()).unwrap();
        o.admin.db().rotate_db_key().unwrap();
        let mut after = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        after.name = "Nachher".into();
        o.admin.save_connection(&after).unwrap();
        assert!(!o.admin.db().holds_db_key(&ro_id));
        assert!(o.admin.db().holds_db_key(&o.id("admin")));
        assert!(!o.admin.db().holds_db_key("gibt-es-nicht"));
        let err = DbFile::open(&o.path, "ro", &login(START)).err().unwrap();
        assert!(err.contains("gesperrt") || err.contains("blocked"), "{err}");
        let err = o.admin.update_user(&ro_id, "ro", Role::Reader, AccountState::Active, Default::default()).err().unwrap();
        assert!(err.contains("Kennwort zurücksetzen") || err.contains("reset its password"), "{err}");
        o.admin.reset_password(&ro_id, "neues-start-pw-1").unwrap();
        assert!(o.admin.db().holds_db_key(&ro_id));
        o.admin.update_user(&ro_id, "ro", Role::Reader, AccountState::Active, Default::default()).unwrap();
        let ro = o.open_with("ro", "neues-start-pw-1");
        assert!(reads_all(&ro));
    }

    #[test]
    fn replace_from_adopts_new_key() {
        let o = org(&[("ed", Role::Editor)]);
        fill(&o.admin);
        let kopie = o.path.with_extension("kopie");
        o.admin.db().vacuum_into(&kopie).unwrap();
        let (ed, _) = DbFile::open(&kopie, "ed", &login(START)).unwrap();
        o.admin.db().rotate_db_key().unwrap();
        let mut after = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        after.name = "Nachher".into();
        o.admin.save_connection(&after).unwrap();
        ed.replace_from(&o.path).unwrap();
        assert_eq!(ed.key().0, o.admin.db().key().0);
        let s = crate::dbfile::store::FileStore::new(ed, crate::dbfile::local::LocalState::open_memory());
        assert!(reads_all(&s));
    }

    #[test]
    fn replace_from_back_to_own_old_state() {
        let o = org(&[("ed", Role::Editor)]);
        fill(&o.admin);
        let kopie = o.path.with_extension("kopie");
        o.admin.db().vacuum_into(&kopie).unwrap();
        let k0 = o.admin.db().key();
        o.admin.db().rotate_db_key().unwrap();
        assert_ne!(o.admin.db().key().0, k0.0);
        o.admin.db().replace_from(&kopie).unwrap();
        assert_eq!(o.admin.db().key().0, k0.0);
        assert!(o.admin.load_connections().iter().any(|c| c.name == "Vorher"));
        assert!(o.admin.load_credentials().iter().any(|c| c.password == "geheim-1"));
    }

    /// Ein Konto mit veralteter Sitzung (der Schlüssel wurde inzwischen erneuert) ändert sein Kennwort:
    /// verpackt wird der aktuelle Schlüssel, nicht der alte, und danach geht die Anmeldung.
    #[test]
    fn stale_session_password_change_wraps_current_key() {
        let o = org(&[("ed", Role::Editor)]);
        fill(&o.admin);
        let ed = o.open("ed");
        let k0 = ed.db().key();
        o.admin.db().rotate_db_key().unwrap();
        let mut after = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        after.name = "Nachher".into();
        o.admin.save_connection(&after).unwrap();
        ed.db().change_own_password(&login(START), "ed-kennwort-1").unwrap();
        assert_ne!(ed.db().key().0, k0.0);
        assert_eq!(ed.db().key().0, o.admin.db().key().0);
        assert!(key_box_of(&o, &o.id("ed")).is_none());
        let again = o.open_with("ed", "ed-kennwort-1");
        assert!(reads_all(&again));
    }

    /// Eine untergeschobene key_box samt passendem key_check, ohne den früheren Schlüssel in
    /// `old_keys`, wird nicht übernommen.
    #[test]
    fn planted_key_box_is_rejected() {
        let o = org(&[("ed", Role::Editor)]);
        fill(&o.admin);
        let ed = o.open("ed");
        let before = ed.db().key();
        let att = SecretKey::random();
        let pk = crypto::box_public(&ed.db().boxkey().expect("Box-Schlüssel"));
        let id = o.id("ed");
        let planted = crypto::box_seal(&pk, &att.0, format!("dbkey-box:{id}").as_bytes()).unwrap();
        let c = rusqlite::Connection::open(&o.path).unwrap();
        c.execute("UPDATE meta SET value=?1 WHERE key='key_check'", [key_check(&att)]).unwrap();
        c.execute("UPDATE users SET key_box=?1 WHERE id=?2", params![planted, id]).unwrap();
        drop(c);
        let err = ed.db().replace_from(&o.path).err().unwrap();
        assert!(err.contains("Datenbankschlüssel"), "{err}");
        assert_eq!(ed.db().key().0, before.0);
        assert!(DbFile::open(&o.path, "ed", &login(START)).is_err());
        let before_file = std::fs::read(&o.path).unwrap();
        let mut c2 = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c2.name = "X".into();
        assert!(ed.save_connection(&c2).is_err());
        assert_eq!(std::fs::read(&o.path).unwrap(), before_file);
    }
}
