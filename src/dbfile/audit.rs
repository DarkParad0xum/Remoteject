//! Änderungsprotokoll lesen (Sicherheit > Änderungsprotokoll) und was beim Speichern darin über die
//! Änderung steht. Geschrieben wird es in `file.rs` (`append_audit`) und `store.rs` (`apply`).

use crate::fault::Fault;
use super::file::{open_audit_text, DbFile, LogCopy};
use super::rings::norm;
use rusqlite::{Connection as Sql, OpenFlags};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

/// Anhang am Text eines Eintrags, der in den Papierkorb ging oder zurückkam
pub const BINNED: &str = " (in den Papierkorb gelegt)";
pub const UNBINNED: &str = " (aus dem Papierkorb geholt)";

/// Eintrag, wie er im Protokoll steht.
#[derive(Clone, Debug, PartialEq)]
pub struct AuditEntry {
    pub seq: i64,
    /// Ortszeit des schreibenden PCs, `%Y-%m-%d %H:%M:%S`
    pub ts: String,
    pub username: String,
    pub action: String,
    pub object_type: String,
    pub object_id: String,
    /// `None`: versiegelt mit einem Schlüssel, den das Konto nicht hat, siehe `no_access`
    pub details: Option<String>,
    /// Ohne Text: der Ordner ist heute geschützt und das Konto hat keinen Zugriff. Sonst gibt es den
    /// Schlüssel nicht mehr (Schutz aufgehoben oder Ordner gelöscht, der Ring geht dabei verloren)
    pub no_access: bool,
}

#[derive(Debug, Default)]
pub struct AuditLog {
    /// Neueste zuerst
    pub entries: Vec<AuditEntry>,
    /// Einträge aus persönlichen Bereichen anderer Konten: nur gezählt, nicht geliefert
    pub hidden: usize,
}

/// Teile der Kennung eines Ringschlüssels (`{folder}#{index}`)
fn label_parts(label: &str) -> (&str, usize) {
    let (g, i) = label.rsplit_once('#').unwrap_or((label, "0"));
    (g, i.parse().unwrap_or(0))
}

impl DbFile {
    /// Alle Einträge mit lesbarem Text. Die Rolle prüft der Aufrufer (`FileStore::audit_log`).
    /// Ohne Prüfung der Signaturen, die kostet je Eintrag (`verify_file`).
    pub(super) fn audit_entries(&self) -> Result<AuditLog, Fault> {
        let err = |e: rusqlite::Error| e.to_string();
        let (key, olds) = (self.key(), self.old_keys());
        let rings = self.rings();
        let mut st = self.conn().prepare("SELECT seq, ts, username, action, object_type, object_id, details, key_group, user_id FROM audit ORDER BY seq").map_err(err)?;
        let rows = st
            .query_map([], |r| {
                let e = AuditEntry { seq: r.get(0)?, ts: r.get(1)?, username: r.get(2)?, action: r.get(3)?, object_type: r.get(4)?, object_id: r.get(5)?, details: None, no_access: false };
                Ok((e, r.get::<_, Vec<u8>>(6)?, r.get::<_, Option<String>>(7)?, r.get::<_, String>(8)?))
            })
            .map_err(err)?;
        let me = self.me().id;
        // Persönliche Bereiche zum Zeitpunkt des Eintrags, auch später verworfene: die Anlage steht vor
        // allem, was darin geschah, und nach einer Übernahme ist es ein Ordner des Teams
        let mut areas: HashSet<String> = rings.area_ids().iter().map(|a| norm(a)).collect();
        let mut log = AuditLog::default();
        for row in rows {
            let (mut e, sealed, label, by) = row.map_err(err)?;
            if e.action == "Persönlichen Bereich übernommen" {
                areas.remove(&norm(&e.object_id));
            }
            let plain = match &label {
                None => open_audit_text(&key, &olds, &sealed, e.seq),
                Some(l) => {
                    let (folder, i) = label_parts(l);
                    if e.action == "Persönlichen Bereich angelegt" {
                        areas.insert(norm(folder));
                    }
                    let ring = rings.ring(folder).filter(|r| !r.is_empty());
                    let plain = ring.as_ref().and_then(|ring| open_audit_text(ring.get(i).unwrap_or(&ring[0]), ring, &sealed, e.seq));
                    if plain.is_none() && by != me && areas.contains(&norm(folder)) {
                        log.hidden += 1;
                        continue;
                    }
                    e.no_access = ring.is_none() && rings.is_protected(folder);
                    plain
                }
            };
            e.details = plain.map(|p| String::from_utf8_lossy(&p).into_owned());
            log.entries.push(e);
        }
        log.entries.reverse();
        Ok(log)
    }
}

/// Prüft Verkettung und Signaturen über eine eigene Verbindung, damit es neben der Oberfläche
/// laufen kann. Gelesen wird in einem Zug, geprüft erst nach dem Schließen: solange gelesen wird,
/// kann niemand speichern. Zahl der Einträge oder was nicht stimmt.
pub fn verify_file(path: &Path) -> Result<usize, Fault> {
    let copy = {
        let c = Sql::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
        let _ = c.busy_timeout(std::time::Duration::from_secs(5));
        let tx = c.unchecked_transaction().map_err(|e| e.to_string())?;
        LogCopy::read(&tx)?
    };
    copy.check()
}

/// Felder von Verbindung, Ordner, Anmeldedaten, Einstellungen, Programm und Tastenfolge mit ihrem
/// Namen im Protokoll. `None`: sagt niemandem etwas (Kennung, Aufklappstand).
fn field_name(key: &str) -> Option<&'static str> {
    Some(match key {
        "id" | "expanded" | "deleted" | "last_connection" | "last_con_time" | "con_time" | "last_user" => return None,
        "name" => "Name",
        "target" => "Ziel",
        "sorting" => "Reihenfolge",
        "icon" => "Icon",
        "color" => "Farbe",
        "parent" => "Ordner",
        "setting" | "settings" => "Zuordnung der Einstellungen",
        "credential" | "credentials" => "Zuordnung der Anmeldedaten",
        "protocol" => "Verbindungsart",
        "description" | "description_ex" => "Beschreibung",
        "jumplist" => "Sprungliste",
        "mac" => "MAC-Adresse",
        "apps_before" | "apps_after" => "Externe Anwendungen",
        "username" => "Benutzername",
        "password" => "Kennwort",
        "domain" => "Domäne",
        "data" => "Werte",
        "path" => "Pfad",
        "args" => "Parameter",
        _ => "Weitere Angaben",
    })
}

/// Name eines Felds in der Sprache der Oberfläche, für Meldungen über Konflikte (`merge`).
pub(super) fn field_label(key: &str) -> String {
    label_of(field_name(key).unwrap_or(if key == "deleted" { "Papierkorb" } else { "Weitere Angaben" }))
}

/// Protokolltext in der Sprache der Oberfläche: geschrieben ist er immer deutsch (`describe_change`).
pub fn shown_change(text: &str) -> String {
    let part = |s: &str| -> Option<String> {
        let (name, rest) = s.rsplit_once(" (geändert: ")?;
        let inner = rest.strip_suffix(')')?;
        let (fields, before) = inner.split_once(", vorher ").map_or((inner, None), |(f, b)| (f, Some(b)));
        let fields = fields.split(", ").map(label_of).collect::<Vec<_>>().join(", ");
        Some(match before {
            Some(b) => crate::i18n::tf("{} (geändert: {}, vorher {})", "{} (changed: {}, previously {})", &[name, &fields, b]),
            None => crate::i18n::tf("{} (geändert: {})", "{} (changed: {})", &[name, &fields]),
        })
    };
    if crate::i18n::lang() == crate::i18n::Lang::De { text.to_string() } else { part(text).unwrap_or_else(|| text.to_string()) }
}

fn label_of(de: &str) -> String {
    let en = match de {
        "Name" => "name",
        "Ziel" => "target",
        "Reihenfolge" => "order",
        "Icon" => "icon",
        "Farbe" => "color",
        "Ordner" => "folder",
        "Zuordnung der Einstellungen" => "assigned settings",
        "Zuordnung der Anmeldedaten" => "assigned credentials",
        "Verbindungsart" => "connection type",
        "Beschreibung" => "description",
        "Sprungliste" => "jump list",
        "MAC-Adresse" => "MAC address",
        "Externe Anwendungen" => "external applications",
        "Benutzername" => "user name",
        "Kennwort" => "password",
        "Domäne" => "domain",
        "Werte" => "values",
        "Pfad" => "path",
        "Parameter" => "parameters",
        "Papierkorb" => "recycle bin",
        _ => "other details",
    };
    if crate::i18n::lang() == crate::i18n::Lang::De { de.to_string() } else { crate::i18n::translate(en).to_string() }
}

/// Was sich zwischen zwei Fassungen geändert hat, als Anhang an den Namen: nie Werte, nur Namen der
/// Felder. `same_scope`: alter und neuer Text gehen an dieselben Leute, erst dann steht der alte
/// Name dabei.
pub(super) fn describe_change(old: &[u8], new: &[u8], same_scope: bool) -> String {
    let (Ok(Value::Object(a)), Ok(Value::Object(b))) = (serde_json::from_slice::<Value>(old), serde_json::from_slice::<Value>(new)) else { return String::new() };
    let flag = |m: &serde_json::Map<String, Value>| m.get("deleted").and_then(Value::as_bool).unwrap_or(false);
    match (flag(&a), flag(&b)) {
        (false, true) => return BINNED.into(),
        (true, false) => return UNBINNED.into(),
        _ => {}
    }
    let mut fields = changed_fields(&a, &b);
    if fields.is_empty() {
        return String::new();
    }
    // Name, Ziel und Kennwort sind das Wichtigste und stehen vorn
    let rank = |f: &str| ["Name", "Ziel", "Benutzername", "Kennwort"].iter().position(|x| *x == f).unwrap_or(9);
    fields.sort_by_key(|f| rank(f));
    let before = match (a.get("name").and_then(Value::as_str), fields[0]) {
        (Some(n), "Name") if same_scope && !n.is_empty() => format!(", vorher {n}"),
        _ => String::new(),
    };
    format!(" (geändert: {}{before})", fields.join(", "))
}

/// Was sich an einem Eintrag geändert hat, in der Sprache der Oberfläche (`oldstate`). Platz und
/// Reihenfolge zählen nicht.
pub fn changed_labels<T: serde::Serialize>(old: &T, new: &T) -> Vec<String> {
    let map = |x: &T| match serde_json::to_value(x) {
        Ok(Value::Object(mut m)) => {
            m.retain(|k, _| !matches!(k.as_str(), "parent" | "sorting" | "scope"));
            m
        }
        _ => Default::default(),
    };
    changed_fields(&map(old), &map(new)).into_iter().map(|f| label_of(f)).collect()
}

/// Geänderte Felder nach `field_name`, jedes einmal.
fn changed_fields(a: &serde_json::Map<String, Value>, b: &serde_json::Map<String, Value>) -> Vec<&'static str> {
    // Ein Feld, das eine ältere Version nicht kannte, ist erst geändert, wenn etwas darin steht
    let empty = |v: Option<&Value>| match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => true,
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Array(v)) => v.is_empty(),
        _ => false,
    };
    let mut fields: Vec<&'static str> = Vec::new();
    let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    for k in keys {
        let (x, y) = (a.get(k), b.get(k));
        if x == y || (empty(x) && empty(y)) {
            continue;
        }
        if let Some(n) = field_name(k).filter(|n| !fields.contains(n)) {
            fields.push(n);
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbfile::file::Role;
    use crate::dbfile::rings::tests::{org, Org};
    use crate::model::{Connection, Credential, Folder, Protocol, ROOT_FOLDER};
    use crate::store::{FileOps, Store};

    fn texts(o: &Org) -> Vec<(String, Option<String>)> {
        o.admin.audit_log().unwrap().entries.into_iter().map(|e| (e.action, e.details)).collect()
    }

    /// Auf Englisch steht auch der Anhang englisch da, der Name bleibt, wie er ist.
    #[test]
    fn change_is_shown_in_the_language() {
        let _g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let text = "DC (neu) (geändert: Name, Ziel, vorher A, B)";
        assert_eq!(shown_change(text), text);
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let got = [shown_change(text), shown_change("X (geändert: MAC-Adresse)"), shown_change("X (alt)")];
        crate::i18n::set_lang(crate::i18n::Lang::De);
        assert_eq!(got, ["DC (neu) (changed: name, target, previously A, B)", "X (changed: MAC address)", "X (alt)"]);
    }

    /// Was geändert wurde, steht mit Feldnamen da, nie mit Werten; Papierkorb ist erkennbar.
    #[test]
    fn entries_say_what_changed() {
        let o = org(&[]);
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "DC-01".into();
        c.target = "srv-geheim-1".into();
        o.admin.save_connection(&c).unwrap();
        c.target = "srv-geheim-2".into();
        c.mac = "AA".into();
        o.admin.save_connection(&c).unwrap();
        c.name = "DC-02".into();
        o.admin.save_connection(&c).unwrap();
        c.deleted = true;
        o.admin.save_connection(&c).unwrap();
        c.deleted = false;
        o.admin.save_connection(&c).unwrap();
        let mut k = Credential::new(Protocol::Rdp, true);
        k.name = "Dienst".into();
        k.password = "Kennwort-alt".into();
        o.admin.save_credential(&k).unwrap();
        k.password = "Kennwort-neu".into();
        o.admin.save_credential(&k).unwrap();
        let t = texts(&o);
        let d: Vec<&str> = t.iter().rev().filter(|(a, _)| a.ends_with("gespeichert")).filter_map(|(_, d)| d.as_deref()).collect();
        assert_eq!(
            d,
            [
                "DC-01, Version 1",
                "DC-01 (geändert: Ziel, MAC-Adresse), Version 2",
                "DC-02 (geändert: Name, vorher DC-01), Version 3",
                "DC-02 (in den Papierkorb gelegt), Version 4",
                "DC-02 (aus dem Papierkorb geholt), Version 5",
                "Dienst, Version 1",
                "Dienst (geändert: Kennwort), Version 2",
            ]
        );
        assert!(!format!("{t:?}").contains("geheim") && !format!("{t:?}").contains("Kennwort-"));
        assert_eq!(verify_file(&o.path).unwrap(), t.len());
    }

    /// Nur Administratoren; geschützte Ordner ohne Zugriff bleiben ohne Text, persönliche Bereiche
    /// anderer fehlen ganz und sind nur gezählt, auch nach dem Verwerfen.
    #[test]
    fn who_sees_what() {
        let o = org(&[("ed", Role::Editor), ("rd", Role::Reader), ("chef", Role::Admin)]);
        for n in ["ed", "rd"] {
            assert!(o.open(n).audit_log().is_err(), "{n}");
        }
        let f = Folder::new(ROOT_FOLDER, "Tresor");
        o.admin.save_folder(&f).unwrap();
        o.admin.set_folder_access(&f.id, true, vec![(o.id("admin"), true)]).unwrap();
        let mut c = Connection::new(&f.id, Protocol::Rdp);
        c.name = "Geheim-01".into();
        o.admin.save_connection(&c).unwrap();
        assert!(texts(&o).iter().any(|(_, d)| d.as_deref() == Some("Geheim-01, Version 1")));
        let seen = o.open("chef").audit_log().unwrap();
        let it = seen.entries.iter().find(|e| e.object_id == c.id).expect("Eintrag ist da");
        if !o.open("chef").load_folders().iter().any(|x| x.id == f.id) {
            assert!(it.details.is_none() && it.no_access);
        }
        // Schutz aufgehoben: der Ring ist weg, alte Texte bleiben zu, aber nicht wegen des Zugriffs
        o.admin.set_folder_access(&f.id, false, vec![]).unwrap();
        let log = o.admin.audit_log().unwrap();
        let it = log.entries.iter().find(|e| e.object_id == c.id).unwrap();
        assert!(it.details.is_none() && !it.no_access);

        let before = o.admin.audit_log().unwrap().hidden;
        let ed = o.open("ed");
        ed.change_own_password(&crate::dbfile::rings::tests::login(crate::dbfile::rings::tests::START), "Eigenes-Kennwort-1").unwrap();
        ed.create_personal_area().unwrap();
        let area = ed.personal_area().unwrap();
        let mut p = Connection::new(&area, Protocol::Rdp);
        p.name = "Privat-01".into();
        ed.save_connection(&p).unwrap();
        let log = o.open_with("admin", "pw").audit_log().unwrap();
        assert!(log.hidden >= before + 2, "{}", log.hidden);
        assert!(!log.entries.iter().any(|e| e.object_id == p.id));
        // Im persönlichen Bereich steht nicht einmal versiegelt, was geändert wurde: die Länge des
        // Texts verriete es
        p.target = "x".into();
        ed.save_connection(&p).unwrap();
        let (key, label) = ed.db().scope_key(&Some(area.clone())).unwrap();
        assert!(label.is_some());
        let (seq, sealed): (i64, Vec<u8>) = Sql::open(&o.path).unwrap().query_row("SELECT seq, details FROM audit ORDER BY seq DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(open_audit_text(&key, &[], &sealed, seq).unwrap(), b"Privat-01, Version 2");
        let admin = o.open_with("admin", "pw");
        admin.update_user(&o.id("ed"), "ed", Role::Editor, crate::dbfile::file::AccountState::Blocked, Default::default()).unwrap();
        admin.remove_user(&o.id("ed"), true).unwrap();
        let log = admin.audit_log().unwrap();
        assert!(log.entries.iter().any(|e| e.action == "Persönlichen Bereich verworfen"));
        assert!(!log.entries.iter().any(|e| e.object_id == p.id), "auch verworfen nicht");
        assert!(log.entries.windows(2).all(|w| w[0].seq > w[1].seq), "neueste zuerst");
    }

    /// Texte bleiben nach einem neuen Datenbankschlüssel lesbar; ein verändertes Protokoll fällt auf.
    #[test]
    fn readable_after_rekey_and_tamper_is_found() {
        let o = org(&[]);
        o.admin.rename("Neu").unwrap();
        o.admin.rotate_db_key().unwrap();
        let log = o.admin.audit_log().unwrap();
        assert!(log.entries.iter().all(|e| e.details.is_some()), "{log:?}");
        let n = log.entries.len();
        assert_eq!(verify_file(&o.path).unwrap(), n);
        Sql::open(&o.path).unwrap().execute("UPDATE audit SET action='x' WHERE seq=2", []).unwrap();
        assert!(verify_file(&o.path).is_err());
    }

    #[test]
    fn unknown_fields_of_old_versions_are_no_change() {
        assert_eq!(describe_change(br#"{"name":"A"}"#, br#"{"name":"A","mac":"","neu":false}"#, true), "");
        assert_eq!(describe_change(br#"{"name":"A"}"#, br#"{"name":"B"}"#, false), " (geändert: Name)");
        assert_eq!(describe_change(b"kaputt", b"{}", true), "");
    }
}
