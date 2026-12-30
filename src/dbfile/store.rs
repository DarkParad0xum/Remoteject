//! `FileStore`: das Trait `Store` über einer Datenbankdatei.
//!
//! Jede Zeile trägt den Inhalt als JSON des Modelltyps, versiegelt mit dem Schlüssel ihres Scopes
//! (`rings.rs`: Ring des nächsten geschützten Ordners, sonst Datenbankschlüssel); Klartext sind
//! nur Baum, Bereich, IDs, Versionen und Zeitstempel. Nutzungsdaten, Aufklappzustand,
//! Programmoptionen, Logbuch, Plugins und Programmpfade gehen an `LocalState`, nie in die
//! Datenbankdatei. Jede Änderung einer Zeile steht mit genau einem Eintrag im Protokoll; ist der
//! Inhalt gleich geblieben, wird nichts geschrieben.

use crate::fault::Fault;
use rusqlite::types::Value;
use rusqlite::{params_from_iter, Connection as Sql, OptionalExtension};
use serde::de::DeserializeOwned;
use serde_json::Map;

use crate::dbreg::{DESCRIPTION_KEY, NAME_KEY, POLICY_LOGIN_KEY, POLICY_REVEAL_KEY, REMOTE_HELP_KEY, REMOTE_HELP_SECS_KEY, UPDATES_KEY};
use crate::model::*;
use crate::store::{FileOps, Store};
use crate::dbfile::accounts::admin_only;
use crate::dbfile::crypto::{self, SecretKey};
use crate::dbfile::file::{folder_data, now_string, sql_err, Account, AccountState, AuditCtx, DbFile, Login, Required, Role};
use crate::dbfile::merge;
use crate::dbfile::personal::{self, PersonalState};
use crate::dbfile::rings::{drop_folder_access, hidden_inside, ids_in, no_access, norm, protected_delete, unknown_folder, FolderAccess, ProtectPreview, Rings};
use std::collections::{HashMap, HashSet};
use crate::i18n::t;
use crate::dbfile::local::{LocalState, Usage, LOCAL_CONFIG_KEYS};

/// Lokale Einstellung: Wurzelordner beim ersten Öffnen aufgeklappt.
const TREE_INIT_KEY: &str = "TeamTreeInit";

/// Woran der Scope einer Zeile hängt, also mit welchem Schlüssel sie versiegelt ist.
#[derive(Clone, Copy, PartialEq)]
enum Anchor {
    /// Immer der Datenbankschlüssel (Konfiguration, Programme, Tastenfolgen, Symbole)
    Db,
    /// Ordner: er selbst, wenn geschützt, sonst der Scope des Elternordners (`parent_id`)
    Folder,
    /// Scope des Ordners in dieser Spalte (`folder_id`, `scope`)
    Col(&'static str),
}

impl Anchor {
    /// Spalte für das SELECT
    fn col(self) -> &'static str {
        match self {
            Anchor::Db => "NULL",
            Anchor::Folder => "parent_id",
            Anchor::Col(c) => c,
        }
    }
}

/// Eine Tabelle der Datenbankdatei und wie ihre Zeilen versiegelt sind.
#[derive(Clone, Copy)]
pub(super) struct Kind {
    table: &'static str,
    key: &'static str,
    aad: &'static str,
    /// Spalte `version` vorhanden
    versioned: bool,
    /// Version gehört zur AAD (`conn:{id}:{version}`), alte Fassungen lassen sich nicht zurückspielen
    aad_version: bool,
    int_key: bool,
    /// Inhalt, den auch Bearbeiter ändern dürfen; der Rest nur Administratoren
    content: bool,
    anchor: Anchor,
}

pub(super) const FOLDERS: Kind =
    Kind { table: "folders", key: "id", aad: "folder", versioned: true, aad_version: false, int_key: false, content: true, anchor: Anchor::Folder };
pub(super) const CONNS: Kind = Kind {
    table: "connections",
    key: "id",
    aad: "conn",
    versioned: true,
    aad_version: true,
    int_key: false,
    content: true,
    anchor: Anchor::Col("folder_id"),
};
pub(super) const CREDS: Kind =
    Kind { table: "credentials", key: "id", aad: "cred", versioned: true, aad_version: true, int_key: false, content: true, anchor: Anchor::Col("scope") };
pub(super) const PROFILES: Kind =
    Kind { table: "profiles", key: "id", aad: "prof", versioned: true, aad_version: true, int_key: false, content: true, anchor: Anchor::Col("scope") };
pub(super) const CONFIGS: Kind =
    Kind { table: "configs", key: "protocol", aad: "config", versioned: false, aad_version: false, int_key: false, content: false, anchor: Anchor::Db };
pub(super) const APPS: Kind = Kind { table: "apps", key: "id", aad: "app", versioned: true, aad_version: false, int_key: true, content: false, anchor: Anchor::Db };
pub(super) const KEYSEQS: Kind =
    Kind { table: "keyseqs", key: "id", aad: "keyseq", versioned: true, aad_version: false, int_key: false, content: false, anchor: Anchor::Db };
pub(super) const ICONS: Kind = Kind { table: "icons", key: "id", aad: "icon", versioned: false, aad_version: false, int_key: false, content: false, anchor: Anchor::Db };

/// Leser dürfen nichts in die Datenbankdatei schreiben, außer im eigenen persönlichen Bereich.
fn reader_denied() -> Fault {
    t("Deine Rolle (Leser) darf nichts ändern.", "Your role (reader) may not change anything.").into()
}

impl Kind {
    fn aad(&self, id: &str, version: i64) -> Vec<u8> {
        let s = if self.aad_version { format!("{}:{id}:{version}", self.aad) } else { format!("{}:{id}", self.aad) };
        s.into_bytes()
    }

    fn key_value(&self, id: &str) -> Value {
        if self.int_key {
            Value::Integer(id.parse().unwrap_or(0))
        } else {
            Value::Text(id.to_string())
        }
    }

    fn version_col(&self) -> &'static str {
        if self.versioned {
            "version"
        } else {
            "1"
        }
    }
}

/// Scope einer Zeile aus ihrer ID und dem Wert der Spalte von `kind.anchor`.
fn row_scope(r: &Rings, kind: Kind, id: &str, anchor: Option<&str>) -> Option<String> {
    match kind.anchor {
        Anchor::Db => None,
        Anchor::Folder => r.folder_scope(id, anchor),
        Anchor::Col(_) => anchor.and_then(|a| r.scope_of(a)),
    }
}

/// Vorhandene Zeile: ID wie gespeichert, entschlüsselter Inhalt (`None`, wenn nicht lesbar),
/// Version, Wert der Spalte von `kind.anchor` und Scope. `access`: der Schlüssel des Scopes ist
/// da (sonst fehlt der Ring; mit `access`, aber ohne Inhalt ist die Zeile beschädigt).
struct Existing {
    key: String,
    plain: Option<Vec<u8>>,
    version: i64,
    anchor: Option<String>,
    scope: Option<String>,
    access: bool,
}

/// IDs vergleicht Remoteject ohne Groß/Klein (`same_id`), deshalb auch die Suche hier.
fn existing(conn: &Sql, file: &DbFile, kind: Kind, id: &str) -> Result<Option<Existing>, Fault> {
    let sql = format!(
        "SELECT CAST({k} AS TEXT), data, {v}, {a} FROM {t} WHERE {k} = ?1 COLLATE NOCASE",
        k = kind.key,
        v = kind.version_col(),
        a = kind.anchor.col(),
        t = kind.table
    );
    let row: Option<(String, Vec<u8>, i64, Option<String>)> =
        conn.query_row(&sql, [kind.key_value(id)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional().map_err(sql_err)?;
    let Some((k, data, version, anchor)) = row else { return Ok(None) };
    let (scope, key) = {
        let r = file.rings();
        let scope = row_scope(&r, kind, &k, anchor.as_deref());
        let key = r.key(&file.key(), &scope).ok().map(|(key, _)| key);
        (scope, key)
    };
    let plain = key.as_ref().and_then(|key| crypto::open(key, &data, &kind.aad(&k, version)).ok());
    Ok(Some(Existing { plain, key: k, version, anchor, scope, access: key.is_some() }))
}

/// Eine lesbare Zeile: ID wie gespeichert, Wert der Spalte von `kind.anchor`, Scope, Inhalt.
pub(super) struct Row<T> {
    pub(super) key: String,
    pub(super) anchor: Option<String>,
    pub(super) scope: Option<String>,
    pub(super) val: T,
}

/// Alle lesbaren Zeilen einer Tabelle, in der Reihenfolge des Anlegens. Ohne Ring oder
/// beschädigt (auch: falscher Datentyp in einer Spalte): still weggelassen, die übrigen bleiben.
pub(super) fn rows<T: DeserializeOwned>(conn: &Sql, file: &DbFile, kind: Kind) -> Result<Vec<Row<T>>, Fault> {
    let sql = format!(
        "SELECT CAST({k} AS TEXT), data, {v}, {a} FROM {t} ORDER BY rowid",
        k = kind.key,
        v = kind.version_col(),
        a = kind.anchor.col(),
        t = kind.table
    );
    let mut st = conn.prepare(&sql).map_err(sql_err)?;
    let read = |r: &rusqlite::Row| -> rusqlite::Result<(String, Vec<u8>, i64, Option<String>)> { Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)) };
    let raw: Vec<_> = st.query_map([], |r| Ok(read(r).ok())).map_err(sql_err)?.collect::<Result<_, _>>().map_err(sql_err)?;
    let r = file.rings();
    Ok(raw
        .into_iter()
        .flatten()
        .filter_map(|(k, data, version, anchor)| {
            let scope = row_scope(&r, kind, &k, anchor.as_deref());
            let (key, _) = r.key(&file.key(), &scope).ok()?;
            let plain = crypto::open(&key, &data, &kind.aad(&k, version)).ok()?;
            Some(Row { val: serde_json::from_slice(&plain).ok()?, key: k, anchor, scope })
        })
        .collect())
}

/// Versiegelt die Zeilen `ids` (ID wie gespeichert) von `from` auf `to` um, für Schützen und
/// Schlüsselerneuerung. Version und AAD bleiben; `scope` setzt, wenn angegeben, die Spalte des
/// Bereichs mit. Lässt sich eine Zeile nicht öffnen, ein Fehler: dann bleibt alles, wie es war.
pub(super) fn reseal(tx: &Sql, kind: Kind, ids: &[String], from: &SecretKey, to: &SecretKey, scope: Option<&str>) -> Result<(), Fault> {
    let read = format!("SELECT data, {v} FROM {t} WHERE {k} = ?1", v = kind.version_col(), t = kind.table, k = kind.key);
    let write = match scope {
        Some(_) => format!("UPDATE {t} SET data = ?1, scope = ?3 WHERE {k} = ?2", t = kind.table, k = kind.key),
        None => format!("UPDATE {t} SET data = ?1 WHERE {k} = ?2", t = kind.table, k = kind.key),
    };
    for id in ids {
        let (data, version): (Vec<u8>, i64) = tx.query_row(&read, [kind.key_value(id)], |r| Ok((r.get(0)?, r.get(1)?))).map_err(sql_err)?;
        let aad = kind.aad(id, version);
        let plain = crypto::open(from, &data, &aad)?;
        let sealed = Value::Blob(crypto::seal(to, &plain, &aad));
        match scope {
            Some(sc) => tx.execute(&write, rusqlite::params![sealed, kind.key_value(id), sc]),
            None => tx.execute(&write, rusqlite::params![sealed, kind.key_value(id)]),
        }
        .map_err(sql_err)?;
    }
    Ok(())
}

/// Öffnet `key` jede der Zeilen `ids` (ID wie gespeichert)? Prüft nur, schreibt nichts (vor einem
/// `reseal`, dessen Fehler nicht sagt, ob die Zeile oder die Datei schuld ist).
pub(super) fn opens(tx: &Sql, kind: Kind, ids: &[String], key: &SecretKey) -> Result<bool, Fault> {
    let read = format!("SELECT data, {v} FROM {t} WHERE {k} = ?1", v = kind.version_col(), t = kind.table, k = kind.key);
    for id in ids {
        let (data, version): (Vec<u8>, i64) = tx.query_row(&read, [kind.key_value(id)], |r| Ok((r.get(0)?, r.get(1)?))).map_err(sql_err)?;
        if crypto::open(key, &data, &kind.aad(id, version)).is_err() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// IDs (wie gespeichert) aller Zeilen einer Tabelle, die unter dem Datenbankschlüssel liegen, also
/// ohne die unter einem Ring (geschützte Ordner, persönliche Bereiche). Gelöschte eingeschlossen.
pub(super) fn ids_under_db_key(tx: &Sql, r: &Rings, kind: Kind) -> Result<Vec<String>, Fault> {
    let sql = format!("SELECT CAST({k} AS TEXT), {a} FROM {t}", k = kind.key, a = kind.anchor.col(), t = kind.table);
    let mut st = tx.prepare(&sql).map_err(sql_err)?;
    let raw: Vec<(String, Option<String>)> =
        st.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).map_err(sql_err)?.collect::<Result<_, _>>().map_err(sql_err)?;
    Ok(raw.into_iter().filter(|(id, anchor)| row_scope(r, kind, id, anchor.as_deref()).is_none()).map(|(id, _)| id).collect())
}

/// Eine Änderung an einer Zeile samt Protokolleintrag.
#[derive(Clone)]
struct Change {
    kind: Kind,
    id: String,
    plain: Vec<u8>,
    /// Klartextspalten außer ID, Inhalt, Version und Änderungsvermerk
    cols: Vec<(&'static str, Value)>,
    action: &'static str,
    object_type: &'static str,
    details: String,
    /// Darf den Ort einer vorhandenen Ordner- oder Verbindungszeile ändern (`parent_id`,
    /// `folder_id`): nur Verschieben. Sonst bleibt der gespeicherte, siehe `pinned`.
    moves: bool,
}

impl Change {
    /// Eine vorhandene Ordner- oder Verbindungszeile behält beim normalen Speichern ihren Ort:
    /// ein veralteter Stand (Dialog offen, während anderswo verschoben wurde) holte sie sonst an
    /// den alten zurück, unter dem Schlüssel des alten Bereichs, während alles darunter im neuen
    /// liegt. Gesetzt wird der Ort in Spalte und Inhalt; `None`, wenn nichts zu ändern ist.
    fn pinned(&self, old: &Existing) -> Result<Option<Change>, Fault> {
        let is_folder = self.kind.anchor == Anchor::Folder;
        if self.moves || !(is_folder || self.kind.table == CONNS.table) || self.anchor() == old.anchor {
            return Ok(None);
        }
        let bad = |e: serde_json::Error| e.to_string();
        let place = old.anchor.clone().unwrap_or_default();
        let mut ch = Change { id: self.id.clone(), plain: Vec::new(), cols: self.cols.clone(), details: self.details.clone(), ..*self };
        if is_folder {
            let mut f: Folder = serde_json::from_slice(&self.plain).map_err(bad)?;
            f.parent = place;
            ch.plain = folder_data(&f);
        } else {
            let mut c: Connection = serde_json::from_slice(&self.plain).map_err(bad)?;
            c.parent = place;
            ch.plain = json(&c);
        }
        let col = self.kind.anchor.col();
        for c in ch.cols.iter_mut().filter(|c| c.0 == col) {
            c.1 = old.anchor.clone().map(Value::Text).unwrap_or(Value::Null);
        }
        Ok(Some(ch))
    }

    /// Wert der Spalte von `kind.anchor` in dieser Änderung (Elternordner, Ordner, Bereich).
    fn anchor(&self) -> Option<String> {
        let col = self.kind.anchor.col();
        self.cols.iter().find(|c| c.0 == col).and_then(|c| match &c.1 {
            Value::Text(s) => Some(s.clone()),
            _ => None,
        })
    }

    /// Ändert sie nichts an `old`? Der Bereich (`scope`) steht nur in seiner Spalte, nicht im Inhalt.
    fn same_as(&self, old: &Existing) -> bool {
        let same_anchor = match self.kind.anchor {
            Anchor::Col(_) => match (old.anchor.as_deref(), self.anchor()) {
                (Some(a), Some(b)) => same_id(a, &b),
                (a, b) => a.is_none() && b.is_none(),
            },
            _ => true,
        };
        same_anchor && old.plain.as_deref() == Some(self.plain.as_slice())
    }
}

/// Ändert `ch` nichts an `old`, wenn der Ort wie beim Schreiben (`Change::pinned`) bleibt?
fn same_after_pin(ch: &Change, old: &Existing) -> bool {
    match ch.pinned(old) {
        Ok(Some(p)) => p.same_as(old),
        Ok(None) => ch.same_as(old),
        Err(_) => false,
    }
}

/// Schreibt die Zeile mit `version + 1` unter dem Schlüssel ihres Scopes und hängt den
/// Protokolleintrag an. Ist sie unverändert, passiert nichts (`false`). Eine vorhandene Zeile,
/// die sich nicht lesen lässt, wird nie überschrieben. Nur innerhalb von `DbFile::write`.
fn apply(tx: &Sql, ctx: &AuditCtx, file: &DbFile, me: &Account, ch: &Change) -> Result<bool, Fault> {
    let old = existing(tx, file, ch.kind, &ch.id)?;
    let pinned;
    let mut ch = ch;
    if let Some(o) = &old {
        if o.plain.is_none() {
            return Err(no_access().into());
        }
        if let Some(p) = ch.pinned(o)? {
            pinned = p;
            ch = &pinned;
        }
        if ch.same_as(o) {
            return Ok(false);
        }
    }
    let (row_key, version) = match &old {
        Some(o) => (o.key.clone(), o.version + 1),
        None => (ch.id.clone(), 1),
    };
    let admin = me.role == Role::Admin;
    // Ordner in den Papierkorb nur, wenn darunter nichts liegt, was das Konto nicht sieht
    let to_bin = ch.kind.anchor == Anchor::Folder && ch.cols.iter().any(|c| c.0 == "deleted" && c.1 == Value::Integer(1));
    let was_binned = to_bin && old.is_some() && tx.query_row("SELECT deleted FROM folders WHERE id = ?1", [&row_key], |r| r.get::<_, i64>(0)).map_err(sql_err)? != 0;
    let (key, label, scope, personal) = {
        let r = file.rings_for_write()?;
        // Der persönliche Bereich selbst: Name, Ort, Reihenfolge und Papierkorb bleiben
        if ch.kind.anchor == Anchor::Folder && r.is_area(&row_key) && old.as_ref().is_some_and(|o| area_root_moves(o, ch)) {
            return Err(personal::area_fixed().into());
        }
        if to_bin && !was_binned && r.hidden_below(&row_key) {
            return Err(hidden_inside().into());
        }
        if to_bin && !was_binned && !admin && r.is_protected(&row_key) {
            return Err(protected_delete().into());
        }
        // In einen Ordner, den es nicht (mehr) gibt, kommt nichts Neues: er kann geschützt gewesen sein,
        // und ohne ihn läge der Eintrag für alle lesbar unter dem Datenbankschlüssel
        if let Some(a) = ch.anchor().filter(|a| !a.is_empty() && !r.knows(a)) {
            if !old.as_ref().and_then(|o| o.anchor.as_deref()).is_some_and(|b| same_id(b, &a)) {
                return Err(unknown_folder().into());
            }
        }
        let scope = row_scope(&r, ch.kind, &row_key, ch.anchor().as_deref());
        // Die Rolle am alten und am neuen Ort: Leser nur im eigenen persönlichen Bereich
        let mut scopes = vec![scope.clone()];
        scopes.extend(old.as_ref().map(|o| o.scope.clone()));
        if !file.role_may_write(&r, &scopes) {
            return Err(reader_denied());
        }
        // Schreiben im alten und im neuen Bereich: Ring und, für Nicht-Administratoren, "darf ändern"
        if let Some(o) = &old {
            r.may_edit(&o.scope, admin)?;
        }
        r.may_edit(&scope, admin)?;
        let (key, label) = r.key(&file.key(), &scope)?;
        let personal = scope.as_ref().is_some_and(|s| r.area_of(s).is_some());
        (key, label, scope, personal)
    };
    let sealed = crypto::seal(&key, &ch.plain, &ch.kind.aad(&row_key, version));
    let mut cols: Vec<(&str, Value)> = vec![(ch.kind.key, ch.kind.key_value(&row_key)), ("data", Value::Blob(sealed))];
    if ch.kind.versioned {
        cols.push(("version", Value::Integer(version)));
    }
    cols.push(("modified_at", Value::Text(now_string())));
    cols.push(("modified_by", Value::Text(me.username.clone())));
    cols.extend(ch.cols.iter().cloned());
    let names: Vec<&str> = cols.iter().map(|c| c.0).collect();
    let marks: Vec<String> = (1..=cols.len()).map(|i| format!("?{i}")).collect();
    let updates: Vec<String> = names[1..].iter().map(|n| format!("{n}=excluded.{n}")).collect();
    let sql = format!(
        "INSERT INTO {t} ({}) VALUES ({}) ON CONFLICT({k}) DO UPDATE SET {}",
        names.join(","),
        marks.join(","),
        updates.join(","),
        t = ch.kind.table,
        k = ch.kind.key
    );
    tx.execute(&sql, params_from_iter(cols.into_iter().map(|c| c.1))).map_err(sql_err)?;
    if ch.kind.anchor == Anchor::Folder {
        // Der Baum hat sich geändert: Scopes beim nächsten Zugriff neu lesen, auch in dieser Transaktion
        file.rings_dirty();
    }
    // Was geändert wurde, nur beim schlichten Speichern: alles andere sagt der Vorgang selbst. Nicht
    // im persönlichen Bereich: dort verriete schon die Länge des versiegelten Texts, was es war
    let note = match old.as_ref().and_then(|o| o.plain.as_deref().map(|p| (p, o.scope == scope))) {
        Some((p, same_scope)) if !personal && ch.kind.versioned && ch.action.ends_with(" gespeichert") => super::audit::describe_change(p, &ch.plain, same_scope),
        _ => String::new(),
    };
    let details = if ch.kind.versioned { format!("{}{note}, Version {version}", ch.details) } else { ch.details.clone() };
    ctx.audit_in(tx, &key, label.as_deref(), ch.action, ch.object_type, &row_key, &details)?;
    Ok(true)
}

/// Ändert `ch` am Bereichsordner `old` Name, Elternordner, Sortierung oder Papierkorb?
/// Unlesbares zählt als Änderung.
fn area_root_moves(old: &Existing, ch: &Change) -> bool {
    let read = |b: Option<&[u8]>| b.and_then(|b| serde_json::from_slice::<Folder>(b).ok());
    match (read(old.plain.as_deref()), read(Some(&ch.plain))) {
        (Some(a), Some(b)) => a.name != b.name || !same_id(&a.parent, &b.parent) || a.sorting != b.sorting || a.deleted != b.deleted,
        _ => true,
    }
}

/// Löscht eine Zeile (ID wie gespeichert) im Scope `scope` und protokolliert es, wenn es sie gab.
#[allow(clippy::too_many_arguments)]
fn remove(
    tx: &Sql,
    ctx: &AuditCtx,
    file: &DbFile,
    kind: Kind,
    row_key: &str,
    scope: &Option<String>,
    action: &str,
    object_type: &str,
    details: &str,
) -> Result<usize, Fault> {
    let admin = file.me().role == Role::Admin;
    let (key, label) = {
        let r = file.rings_for_write()?;
        if !file.role_may_write(&r, std::slice::from_ref(scope)) {
            return Err(reader_denied());
        }
        r.may_edit(scope, admin)?;
        r.key(&file.key(), scope)?
    };
    let n = tx.execute(&format!("DELETE FROM {} WHERE {} = ?1", kind.table, kind.key), [kind.key_value(row_key)]).map_err(sql_err)?;
    if n > 0 {
        if kind.anchor == Anchor::Folder {
            // Freigaben und vorgemerkte Schlüsselerneuerung gehen mit dem Ordner (nur Administratoren
            // entfernen geschützte Ordner, nur sie dürfen das am Server)
            if admin {
                drop_folder_access(tx, row_key)?;
            }
            file.rings_dirty();
        }
        ctx.audit_in(tx, &key, label.as_deref(), action, object_type, row_key, details)?;
    }
    Ok(n)
}

/// Welche der Ordner `cands` (klein geschrieben) sich endgültig löschen lassen: nur, wenn danach
/// nichts mehr auf sie verweist, kein Unterordner (auch kein unlesbarer), keine Verbindung und
/// keine Zugangsdaten oder Einstellungen in ihrem Bereich. Liest die Datei, wie sie in der
/// Transaktion gerade steht.
fn removable_folders(tx: &Sql, cands: HashSet<String>) -> Result<HashSet<String>, Fault> {
    let col = |sql: &str| -> Result<Vec<(String, Option<String>)>, Fault> {
        let mut st = tx.prepare(sql).map_err(sql_err)?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(sql_err)?;
        rows.collect::<Result<_, _>>().map_err(sql_err)
    };
    let tree = col("SELECT id, parent_id FROM folders")?;
    let mut used: HashSet<String> = HashSet::new();
    for sql in ["SELECT id, folder_id FROM connections", "SELECT id, scope FROM credentials", "SELECT id, scope FROM profiles"] {
        used.extend(col(sql)?.into_iter().filter_map(|(_, f)| f.map(|f| norm(&f))));
    }
    let mut gone = cands;
    loop {
        let blocked: Vec<String> = gone
            .iter()
            .filter(|g| used.contains(*g) || tree.iter().any(|(id, p)| p.as_deref().is_some_and(|p| norm(p) == **g) && !gone.contains(&norm(id))))
            .cloned()
            .collect();
        if blocked.is_empty() {
            return Ok(gone);
        }
        for b in blocked {
            gone.remove(&b);
        }
    }
}

/// Ein Eintrag, auf den Ordner und Verbindungen verweisen: Bereich laut Spalte `scope`, Name
/// (wenn lesbar, sonst die ID) und ob es eigene Zugangsdaten oder Einstellungen einer Verbindung sind.
struct Target {
    scope: String,
    name: String,
    own: bool,
}

/// Zugangsdaten und Einstellungen samt Zahl ihrer Benutzer, fürs Verschieben.
struct Refs {
    creds: HashMap<String, Target>,
    profs: HashMap<String, Target>,
    /// Persönliche Bereiche (klein geschrieben): darin passen nur Einträge des Bereichs
    areas: HashSet<String>,
    /// Verweise je Eintrag aus lesbaren Ordnern und Verbindungen ("c:" bzw. "p:" vor der ID)
    users: HashMap<String, usize>,
}

impl Refs {
    fn read(tx: &Sql, file: &DbFile) -> Result<Refs, Fault> {
        fn targets<T: DeserializeOwned>(tx: &Sql, file: &DbFile, kind: Kind, info: impl Fn(&T) -> (String, bool)) -> Result<HashMap<String, Target>, Fault> {
            let mut st = tx.prepare(&format!("SELECT CAST(id AS TEXT), scope FROM {}", kind.table)).map_err(sql_err)?;
            let all: Vec<(String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(sql_err)?.collect::<Result<_, _>>().map_err(sql_err)?;
            let readable: HashMap<String, (String, bool)> = rows::<T>(tx, file, kind)?.into_iter().map(|r| (norm(&r.key), info(&r.val))).collect();
            Ok(all
                .into_iter()
                .map(|(id, scope)| {
                    let (name, own) = readable.get(&norm(&id)).cloned().unwrap_or_else(|| (id.clone(), false));
                    (norm(&id), Target { scope, name, own })
                })
                .collect())
        }
        let creds = targets(tx, file, CREDS, |c: &Credential| (c.name.clone(), !c.is_group))?;
        let profs = targets(tx, file, PROFILES, |p: &SettingProfile| (p.name.clone(), !p.is_group))?;
        let mut users: HashMap<String, usize> = HashMap::new();
        let mut count = |prefix: &str, id: &str| *users.entry(format!("{prefix}{}", norm(id))).or_default() += 1;
        for r in rows::<Folder>(tx, file, FOLDERS)? {
            r.val.credentials.iter().for_each(|id| count("c:", id));
            r.val.settings.iter().for_each(|id| count("p:", id));
        }
        for r in rows::<Connection>(tx, file, CONNS)? {
            r.val.credential.iter().for_each(|id| count("c:", id));
            r.val.setting.iter().for_each(|id| count("p:", id));
        }
        let areas = file.rings_for_write()?.area_ids();
        Ok(Refs { creds, profs, areas, users })
    }

    /// Liegt der Bereich des Eintrags an der Stelle `chain` (Ordner und seine Vorfahren)? Die
    /// Wurzel passt überall außer in einem persönlichen Bereich (`areas`); dort passt nur, was in
    /// der Kette unterhalb der Wurzel liegt, also im selben Bereich. Einträge eines Bereichs
    /// passen außerhalb nie, die Kette eines Team-Ordners enthält keinen Bereich.
    fn in_scope(t: &Target, chain: &[String], areas: &HashSet<String>) -> bool {
        let root = t.scope.is_empty() || same_id(&t.scope, ROOT_FOLDER);
        if chain.iter().any(|g| areas.contains(g)) {
            !root && chain.contains(&norm(&t.scope))
        } else {
            root || chain.contains(&norm(&t.scope))
        }
    }

    /// Entfernt aus den Zuordnungen eines Ordners an der Stelle `chain`, was außerhalb liegt, und
    /// merkt die Namen in `dropped`. Verweise ins Leere bleiben. Geändert?
    fn fix_folder(&self, f: &mut Folder, chain: &[String], dropped: &mut Vec<String>) -> bool {
        let mut changed = false;
        for (list, map) in [(&mut f.credentials, &self.creds), (&mut f.settings, &self.profs)] {
            list.retain(|id| match map.get(&norm(id)) {
                Some(t) if !Self::in_scope(t, chain, &self.areas) => {
                    dropped.push(t.name.clone());
                    changed = true;
                    false
                }
                _ => true,
            });
        }
        changed
    }

    /// Wie `fix_folder` für eine Verbindung. Eigene Einträge, die nur sie benutzt, bleiben und
    /// kommen zurück (Zugangsdaten?, ID, bisheriger Bereich): sie wandern mit der Verbindung.
    fn fix_conn(&self, c: &mut Connection, chain: &[String], dropped: &mut Vec<String>) -> (bool, Vec<(bool, String, String)>) {
        let mut changed = false;
        let mut own = Vec::new();
        for (cred, slot, map, prefix) in [(true, &mut c.credential, &self.creds, "c:"), (false, &mut c.setting, &self.profs, "p:")] {
            let Some(id) = slot.clone() else { continue };
            let Some(t) = map.get(&norm(&id)) else { continue };
            if t.own && self.users.get(&format!("{prefix}{}", norm(&id))).copied().unwrap_or(0) <= 1 {
                own.push((cred, id, t.scope.clone()));
            } else if !Self::in_scope(t, chain, &self.areas) {
                dropped.push(t.name.clone());
                *slot = None;
                changed = true;
            }
        }
        (changed, own)
    }
}

/// Namen ohne Wiederholung, in der Reihenfolge des ersten Auftretens.
fn unique(names: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in names {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

fn json<T: serde::Serialize>(v: &T) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_default()
}

/// Inhalt einer Verbindung: ohne Nutzungsdaten, die liegen lokal je Person.
fn connection_data(c: &Connection) -> Vec<u8> {
    let mut c = c.clone();
    c.last_connection = None;
    c.last_user = String::new();
    c.last_con_time = 0;
    c.con_time = 0;
    json(&c)
}

/// Inhalt einer Anmeldung, bereinigt.
fn credential_data(c: &Credential) -> Vec<u8> {
    let mut c = c.clone();
    if !c.extra.save_password {
        c.password = String::new();
    }
    c.extra.otp_secret = c.extra.otp_secret.trim().to_string();
    json(&c)
}

fn folder_change(f: &Folder, details: String) -> Change {
    let parent = if same_id(&f.id, ROOT_FOLDER) { Value::Null } else { Value::Text(f.parent.clone()) };
    Change {
        kind: FOLDERS,
        id: f.id.clone(),
        plain: folder_data(f),
        cols: vec![("parent_id", parent), ("sort", Value::Integer(f.sorting)), ("deleted", Value::Integer(f.deleted as i64))],
        action: "Ordner gespeichert",
        object_type: "Ordner",
        details,
        moves: false,
    }
}

fn connection_change(c: &Connection, details: String) -> Change {
    Change {
        kind: CONNS,
        id: c.id.clone(),
        plain: connection_data(c),
        cols: vec![("folder_id", Value::Text(c.parent.clone())), ("deleted", Value::Integer(c.deleted as i64))],
        action: "Verbindung gespeichert",
        object_type: "Verbindung",
        details,
        moves: false,
    }
}

fn app_change(a: &ExtApp) -> Change {
    Change {
        kind: APPS,
        id: a.id.to_string(),
        plain: json(a),
        cols: Vec::new(),
        action: "Programm gespeichert",
        object_type: "Programm",
        details: a.name.clone(),
        moves: false,
    }
}

fn credential_change(c: &Credential) -> Change {
    Change {
        kind: CREDS,
        id: c.id.clone(),
        plain: credential_data(c),
        cols: vec![("scope", Value::Text(c.scope.clone())), ("deleted", Value::Integer(0))],
        action: "Zugangsdaten gespeichert",
        object_type: "Zugangsdaten",
        details: c.name.clone(),
        moves: false,
    }
}

fn profile_change(s: &SettingProfile) -> Change {
    Change {
        kind: PROFILES,
        id: s.id.clone(),
        plain: json(s),
        cols: vec![("scope", Value::Text(s.scope.clone())), ("deleted", Value::Integer(0))],
        action: "Einstellungen gespeichert",
        object_type: "Einstellungen",
        details: s.name.clone(),
        moves: false,
    }
}

fn keyseq_change(k: &KeySequence) -> Change {
    Change {
        kind: KEYSEQS,
        id: k.id.clone(),
        plain: json(k),
        cols: Vec::new(),
        action: "Tastenfolge gespeichert",
        object_type: "Tastenfolge",
        details: k.name.clone(),
        moves: false,
    }
}

fn icon_change(i: &IconRow) -> Change {
    Change {
        kind: ICONS,
        id: i.id.clone(),
        plain: json(i),
        cols: Vec::new(),
        action: "Symbol gespeichert",
        object_type: "Symbol",
        details: i.name.clone(),
        moves: false,
    }
}

/// `shared` ist der gemeinsame Teil aus `split_config`, ohne Programmpfade.
fn config_change(protocol: Protocol, shared: Vec<u8>) -> Change {
    Change {
        kind: CONFIGS,
        id: protocol.guid().to_string(),
        plain: shared,
        cols: Vec::new(),
        action: "Verbindungskonfiguration gespeichert",
        object_type: "Konfiguration",
        details: format!("{protocol:?}"),
        moves: false,
    }
}

/// Teilt eine Verbindungskonfiguration in den gemeinsamen Teil und die Programmpfade dieses PCs.
fn split_config(blob: &[u8]) -> (Vec<u8>, Map<String, serde_json::Value>) {
    match serde_json::from_slice::<serde_json::Value>(blob) {
        Ok(serde_json::Value::Object(mut shared)) => {
            let local: Map<String, serde_json::Value> =
                LOCAL_CONFIG_KEYS.iter().filter_map(|k| shared.remove(*k).map(|v| (k.to_string(), v))).collect();
            (json(&serde_json::Value::Object(shared)), local)
        }
        _ => (blob.to_vec(), Map::new()),
    }
}

/// Eine Speicheränderung, für `FileStore::unchanged`.
pub(crate) enum Edit<'a> {
    Folder(&'a Folder),
    Connection(&'a Connection),
    Config(Protocol, &'a [u8]),
    Credential(&'a Credential),
    Profile(&'a SettingProfile),
    App(&'a ExtApp),
    KeySeq(&'a KeySequence),
    Icon(&'a IconRow),
}

/// Was die Oberfläche von einer Zeile zuletzt gesehen hat (geladen oder selbst gespeichert):
/// Inhalt, wie ihn das Speichern schriebe, und Wert der Spalte von `kind.anchor`.
struct Seen {
    plain: Vec<u8>,
    anchor: Option<String>,
}

pub struct FileStore {
    file: DbFile,
    local: LocalState,
    /// Je Tabelle und ID der Stand, auf dem die nächste Änderung der Oberfläche aufbaut. Weicht die
    /// Datei davon ab, war ein anderer PC schneller: `rebase` führt beides zusammen, statt dessen
    /// Änderung zu überschreiben.
    seen: std::cell::RefCell<HashMap<(&'static str, String), Seen>>,
    /// `DbFile::data_version` beim letzten Laden, für `changed_elsewhere`
    loaded: std::cell::Cell<Option<i64>>,
    /// Beim Speichern kam eine fremde Änderung dazu: die Oberfläche soll neu laden
    merged: std::cell::Cell<bool>,
}

/// Zeile, wie `save` sie schriebe, aus gespeichertem Inhalt und Bereich (nur Typen mit `Seen`).
fn change_from(kind: Kind, plain: &[u8], anchor: Option<&str>) -> Option<Change> {
    let scope = || anchor.map(String::from).unwrap_or_else(root_scope);
    Some(match kind.table {
        "folders" => folder_change(&serde_json::from_slice(plain).ok()?, String::new()),
        "connections" => connection_change(&serde_json::from_slice(plain).ok()?, String::new()),
        "credentials" => {
            let mut c: Credential = serde_json::from_slice(plain).ok()?;
            settle_credential(&mut c, scope());
            credential_change(&c)
        }
        "profiles" => {
            let mut p: SettingProfile = serde_json::from_slice(plain).ok()?;
            settle_profile(&mut p, scope());
            profile_change(&p)
        }
        "apps" => app_change(&serde_json::from_slice(plain).ok()?),
        "keyseqs" => keyseq_change(&serde_json::from_slice(plain).ok()?),
        _ => return None,
    })
}

/// Gelesene Anmeldedaten, wie die Oberfläche sie bekommt.
fn settle_credential(c: &mut Credential, scope: String) {
    c.scope = scope;
    if c.protocol == Protocol::Web {
        c.extra.fill_web_defaults();
    }
}

/// Gelesene Einstellungen, wie die Oberfläche sie bekommt.
fn settle_profile(p: &mut SettingProfile, scope: String) {
    p.scope = scope;
    if p.data.protocol() != p.protocol {
        p.data = ProtoSettings::default_for(p.protocol);
    }
}

fn same_place(a: &Option<String>, b: &Option<String>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => same_id(a, b),
        (a, b) => a.is_none() && b.is_none(),
    }
}

impl FileStore {
    /// Die Datenbankdatei (Rückspiel-Schutz, neuen Stand übernehmen).
    pub(crate) fn db(&self) -> &DbFile {
        &self.file
    }

    /// Ändert `e` nichts an der Datenbankdatei? Dann schreibt das Speichern nur lokal
    /// (Nutzungsdaten, Aufklappzustand, Programmpfade). Eine neue App (`id == 0`) ist immer eine
    /// Änderung.
    pub(crate) fn unchanged(&self, e: Edit) -> bool {
        let config = matches!(e, Edit::Config(..));
        let ch = match e {
            Edit::Folder(f) => folder_change(f, String::new()),
            Edit::Connection(c) => connection_change(c, String::new()),
            Edit::Config(p, blob) => config_change(p, split_config(blob).0),
            Edit::Credential(c) => credential_change(c),
            Edit::Profile(s) => profile_change(s),
            Edit::App(a) if a.id == 0 => return false,
            Edit::App(a) => app_change(a),
            Edit::KeySeq(k) => keyseq_change(k),
            Edit::Icon(i) => icon_change(i),
        };
        let old = existing(self.file.conn(), &self.file, ch.kind, &ch.id);
        let ch = match &old {
            Ok(o) => match self.rebase(&ch, o.as_ref()) {
                Ok(None) => return true,
                Ok(Some(ch)) => ch,
                Err(_) => return false,
            },
            Err(_) => return false,
        };
        match old {
            Ok(Some(o)) => same_after_pin(&ch, &o),
            // Konfiguration nur aus Programmpfaden dieses PCs: nichts Gemeinsames, also keine Zeile nötig
            Ok(None) => config && ch.plain == b"{}",
            Err(_) => false,
        }
    }
}

impl FileStore {
    pub fn new(file: DbFile, local: LocalState) -> FileStore {
        if local.get_setting(TREE_INIT_KEY).is_none() {
            local.set_expanded(ROOT_FOLDER, true);
            local.set_setting(TREE_INIT_KEY, "True");
        }
        // Ab Werk aktive Plugins, einmalig je Person und Datenbank
        if local.get_setting(crate::db::DEFAULT_PLUGINS_KEY).is_none() {
            if local.enabled_plugins().is_empty() {
                local.set_enabled_plugins(&crate::db::DEFAULT_PLUGINS.map(String::from));
            }
            local.set_setting(crate::db::DEFAULT_PLUGINS_KEY, "True");
        }
        FileStore { file, local, seen: Default::default(), loaded: Default::default(), merged: Default::default() }
    }

    fn seen_key(kind: Kind, id: &str) -> (&'static str, String) {
        (kind.table, norm(id))
    }

    /// Merkt sich, was die Oberfläche gerade geladen hat; was fehlt, gilt als nie gesehen.
    fn note_loaded<'a, T: 'a>(&self, kind: Kind, list: &'a [T], change: impl Fn(&'a T) -> Change) {
        let mut seen = self.seen.borrow_mut();
        seen.retain(|k, _| k.0 != kind.table);
        for x in list {
            let ch = change(x);
            seen.insert(Self::seen_key(kind, &ch.id), Seen { anchor: ch.anchor(), plain: ch.plain });
        }
    }

    /// Hat seit dem letzten Laden jemand anderes etwas geändert (anderer PC, übernommener Stand,
    /// beim Speichern zusammengeführt)? Fragt den Merker ab und setzt ihn zurück.
    pub(crate) fn changed_elsewhere(&self) -> bool {
        let now = self.file.data_version();
        let other = match (self.loaded.get(), now) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        };
        if other {
            self.loaded.set(now);
        }
        self.merged.replace(false) || other
    }

    /// Setzt eine Änderung der Oberfläche auf den Stand in der Datei auf. Hat inzwischen niemand
    /// anderes die Zeile angefasst, bleibt `ch`, wie es ist. Sonst kommen beide Änderungen Feld für
    /// Feld zusammen; haben beide dasselbe verschieden geändert oder gibt es den Eintrag nicht mehr,
    /// ein Fehler. `None`: die Oberfläche hat nichts geändert, es gibt nichts zu schreiben (ohne das
    /// holte Verbinden oder Trennen einen alten Stand zurück).
    fn rebase(&self, ch: &Change, old: Option<&Existing>) -> Result<Option<Change>, Fault> {
        let seen = self.seen.borrow();
        let Some(base) = seen.get(&Self::seen_key(ch.kind, &ch.id)).filter(|_| !ch.moves) else { return Ok(Some(ch.clone())) };
        let stayed = same_place(&base.anchor, &ch.anchor());
        if base.plain == ch.plain && stayed {
            return Ok(None);
        }
        let Some(old) = old else { return Err(merge::gone_text().into()) };
        // Unlesbar: `apply` lehnt es ab
        let Some(now) = old.plain.as_deref().and_then(|p| change_from(ch.kind, p, old.anchor.as_deref())) else { return Ok(Some(ch.clone())) };
        let moved = !same_place(&base.anchor, &old.anchor);
        if now.plain == base.plain && !(moved && stayed) {
            return Ok(Some(ch.clone()));
        }
        let read = |b: &[u8]| serde_json::from_slice::<serde_json::Value>(b).map_err(|e| e.to_string());
        let (b, m, t) = (read(&base.plain)?, read(&ch.plain)?, read(&now.plain)?);
        let flag = |v: &serde_json::Value| v["deleted"].as_bool().unwrap_or(false);
        if flag(&t) && !flag(&b) && !flag(&m) {
            return Err(merge::gone_text().into());
        }
        let v = merge::values(&b, &m, &t, ch.kind.table == CREDS.table).map_err(|f| merge::clash_text(&f))?;
        let anchor = if stayed { old.anchor.clone() } else { ch.anchor() };
        let out = change_from(ch.kind, &json(&v), anchor.as_deref()).ok_or_else(|| merge::clash_text(&["data".to_string()]))?;
        Ok(Some(Change { action: ch.action, details: ch.details.clone(), ..out }))
    }

    /// Gründe, aus denen ein Ordnerschlüssel nach einem Entzug noch nicht erneuert ist, ins Logbuch.
    pub fn log_rekey(&self, reasons: &[String]) {
        for r in reasons {
            self.local.log("Warn", &format!("{} {r}", t("Ordnerschlüssel noch nicht erneuert:", "Folder key not renewed yet:")), "Remoteject.Rekey");
        }
    }

    /// Darf das angemeldete Konto in die Tabelle von `kind` schreiben, an den Orten `scopes` (alter
    /// und neuer Scope der Zeile)? Inhalte Administratoren und Bearbeiter, Leser nur im eigenen
    /// persönlichen Bereich; Konfiguration, Programme, Tastenfolgen und Symbole nur Administratoren.
    /// Vorab, ohne Schreibsperre; `apply` und `remove` prüfen die Rolle noch einmal je Zeile.
    fn may_write(&self, kind: Kind, scopes: &[Option<String>]) -> Result<(), Fault> {
        if kind.content && self.file.role_may_write(&self.file.rings(), scopes) {
            Ok(())
        } else {
            self.may_admin()
        }
    }

    /// Alter und neuer Scope einer Änderung (`old`: die vorhandene Zeile), für `may_write`.
    fn change_scopes(&self, ch: &Change, old: Option<&Existing>) -> Vec<Option<String>> {
        let pinned = old.and_then(|o| ch.pinned(o).ok().flatten());
        let ch = pinned.as_ref().unwrap_or(ch);
        let row_key = old.map(|o| o.key.clone()).unwrap_or_else(|| ch.id.clone());
        let r = self.file.rings();
        let mut v = vec![row_scope(&r, ch.kind, &row_key, ch.anchor().as_deref())];
        v.extend(old.map(|o| o.scope.clone()));
        v
    }

    /// Scope einer vorhandenen Zeile; `None`, wenn es sie nicht gibt (dann der Datenbankschlüssel).
    fn scope_now(&self, kind: Kind, id: &str) -> Result<Option<String>, Fault> {
        Ok(existing(self.file.conn(), &self.file, kind, id)?.and_then(|o| o.scope))
    }

    /// Nur Administratoren (auch der Name der Datenbank). Leser bekommen immer den Leser-Text.
    fn may_admin(&self) -> Result<(), Fault> {
        match self.file.me().role {
            Role::Admin => Ok(()),
            Role::Editor => Err(admin_only().into()),
            Role::Reader => Err(reader_denied()),
        }
    }

    /// Lesbare Zeilen samt Wert der Spalte von `kind.anchor` (für den Bereich).
    fn rows_with<T: DeserializeOwned>(&self, kind: Kind) -> Vec<(T, Option<String>)> {
        rows(self.file.conn(), &self.file, kind).unwrap_or_default().into_iter().map(|r| (r.val, r.anchor)).collect()
    }

    fn rows<T: DeserializeOwned>(&self, kind: Kind) -> Vec<T> {
        self.rows_with(kind).into_iter().map(|(v, _)| v).collect()
    }

    /// Speichert eine Zeile. Unverändert: weder Schreibzugriff noch Rechteprüfung, damit
    /// Speichern ohne echte Änderung (etwa nur Nutzungsdaten) nie an Sperre oder Rolle scheitert.
    fn save(&self, ch: Change) -> Result<(), Fault> {
        let f = &self.file;
        let old = existing(f.conn(), f, ch.kind, &ch.id)?;
        if let Some(now) = self.rebase(&ch, old.as_ref())? {
            if !old.as_ref().is_some_and(|o| same_after_pin(&now, o)) {
                self.may_write(ch.kind, &self.change_scopes(&now, old.as_ref()))?;
                let me = f.me();
                f.write(|tx, ctx| {
                    // Noch einmal unter der Schreibsperre: seit dem Lesen oben kann ein anderer PC
                    // geschrieben haben
                    let old = existing(tx, f, ch.kind, &ch.id)?;
                    match self.rebase(&ch, old.as_ref())? {
                        Some(now) => apply(tx, ctx, f, &me, &now),
                        None => Ok(false),
                    }
                })?;
            }
            if now.plain != ch.plain {
                self.merged.set(true);
            }
        }
        // Darauf baut die Oberfläche weiter auf, auch wenn die Datei schon mehr enthält
        let key = Self::seen_key(ch.kind, &ch.id);
        self.seen.borrow_mut().insert(key, Seen { anchor: ch.anchor(), plain: ch.plain });
        Ok(())
    }

    /// Darf das Konto Zeilen dieses Scopes ändern (Rolle, Leser nur im eigenen persönlichen
    /// Bereich; Ring und, außer Administratoren, "darf ändern")?
    fn editable(&self, scope: &Option<String>) -> bool {
        let r = self.file.rings();
        self.file.role_may_write(&r, std::slice::from_ref(scope)) && r.may_edit(scope, self.file.me().role == Role::Admin).is_ok()
    }

    /// Entfernt Verweise auf eine gelöschte Anmeldung, Einstellung oder App aus Ordnern und
    /// Verbindungen, soweit lesbar und änderbar; die übrigen bleiben, wie sie sind.
    fn unlink(
        &self,
        tx: &Sql,
        ctx: &AuditCtx,
        fix_folder: impl Fn(&mut Folder) -> bool,
        fix_conn: impl Fn(&mut Connection) -> bool,
        note: &str,
    ) -> Result<(), Fault> {
        let (file, me) = (&self.file, &self.file.me());
        for Row { val: mut f, scope, .. } in rows::<Folder>(tx, file, FOLDERS)? {
            if self.editable(&scope) && fix_folder(&mut f) {
                apply(tx, ctx, file, me, &folder_change(&f, format!("{}: {note}", f.name)))?;
            }
        }
        for Row { val: mut c, scope, .. } in rows::<Connection>(tx, file, CONNS)? {
            if self.editable(&scope) && fix_conn(&mut c) {
                apply(tx, ctx, file, me, &connection_change(&c, format!("{}: {note}", c.name)))?;
            }
        }
        Ok(())
    }

    /// Name eines Eintrags fürs Protokoll, `fallback` wenn nicht lesbar.
    fn name_of<T: DeserializeOwned>(plain: &Option<Vec<u8>>, name: impl Fn(&T) -> String, fallback: &str) -> String {
        plain.as_deref().and_then(|p| serde_json::from_slice::<T>(p).ok()).map(|v| name(&v)).unwrap_or_else(|| fallback.to_string())
    }

    /// Löscht eine Zeile ohne Verweise (Tastenfolge, Symbol).
    fn delete_plain<T: DeserializeOwned>(
        &self,
        kind: Kind,
        id: &str,
        action: &str,
        object_type: &str,
        name: impl Fn(&T) -> String,
        keep: impl Fn(&T) -> bool,
    ) -> Result<(), Fault> {
        let Some(old) = existing(self.file.conn(), &self.file, kind, id)? else { return Ok(()) };
        if old.plain.as_deref().and_then(|p| serde_json::from_slice::<T>(p).ok()).is_some_and(|v| keep(&v)) {
            return Ok(());
        }
        self.may_write(kind, std::slice::from_ref(&old.scope))?;
        let details = Self::name_of(&old.plain, name, id);
        self.file.write(|tx, ctx| remove(tx, ctx, &self.file, kind, &old.key, &old.scope, action, object_type, &details)).map(|_| ())
    }
}

fn protected_move() -> Fault {
    t("Ein geschützter Ordner lässt sich nicht verschieben.", "A protected folder cannot be moved.").into()
}

fn binned_target() -> Fault {
    t("Der Zielordner liegt im Papierkorb.", "The target folder is in the recycle bin.").into()
}

/// Liegt der Zielordner (oder einer darüber) im Papierkorb? Unlesbare Ordner prüft der Ring.
fn check_target(tx: &Sql, file: &DbFile, chain: &[String]) -> Result<(), Fault> {
    for g in chain {
        let plain = existing(tx, file, FOLDERS, g)?.and_then(|o| o.plain);
        if plain.and_then(|p| serde_json::from_slice::<Folder>(&p).ok()).is_some_and(|f| f.deleted) {
            return Err(binned_target());
        }
    }
    Ok(())
}

fn protected_inside() -> Fault {
    t("Darin liegen geschützte Ordner, deshalb lässt er sich nicht verschieben.", "It contains protected folders, so it cannot be moved.").into()
}

/// Verschieben zwischen Bereichen: alles in einer
/// Transaktion, was den Schlüssel wechselt, wird neu versiegelt (Version und AAD bleiben), eigene
/// Zugangsdaten und Einstellungen folgen ihrer Verbindung, Zuordnungen außerhalb des neuen
/// Bereichs fallen weg.
impl FileStore {
    /// Eigene Zugangsdaten (`cred`) oder Einstellungen in den Bereich `to` (Ordner ihrer
    /// Verbindung), mit eigenem Protokolleintrag.
    fn rescope_own(&self, tx: &Sql, ctx: &AuditCtx, me: &Account, cred: bool, id: &str, to: &str) -> Result<(), Fault> {
        let file = &self.file;
        let kind = if cred { CREDS } else { PROFILES };
        let Some(old) = existing(tx, file, kind, id)? else { return Ok(()) };
        let plain = old.plain.ok_or_else(no_access)?;
        let bad = |e: serde_json::Error| e.to_string();
        let mut ch = if cred {
            let mut c: Credential = serde_json::from_slice(&plain).map_err(bad)?;
            c.scope = to.to_string();
            let mut ch = credential_change(&c);
            ch.action = "Zugangsdaten verschoben";
            ch
        } else {
            let mut p: SettingProfile = serde_json::from_slice(&plain).map_err(bad)?;
            p.scope = to.to_string();
            let mut ch = profile_change(&p);
            ch.action = "Einstellungen verschoben";
            ch
        };
        ch.details = format!("{}: mit der Verbindung verschoben", ch.details);
        apply(tx, ctx, file, me, &ch).map(|_| ())
    }

    fn move_connection_in(&self, tx: &Sql, ctx: &AuditCtx, id: &str, new_folder: &str, sort: i64) -> Result<Vec<String>, Fault> {
        let (file, me) = (&self.file, &self.file.me());
        let old = existing(tx, file, CONNS, id)?.ok_or_else(|| t("Diese Verbindung gibt es nicht.", "This connection does not exist.").to_string())?;
        let plain = old.plain.ok_or_else(no_access)?;
        let mut c: Connection = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
        let (target, chain) = {
            let r = file.rings_for_write()?;
            if !r.exists(new_folder) {
                return Err(unknown_folder().into());
            }
            personal::check_area_move(&r, None, old.anchor.as_deref().unwrap_or(ROOT_FOLDER), new_folder)?;
            (r.stored(new_folder), r.chain(new_folder))
        };
        check_target(tx, file, &chain)?;
        let refs = Refs::read(tx, file)?;
        c.parent = target.clone();
        c.sorting = sort;
        let mut dropped = Vec::new();
        let (_, own) = refs.fix_conn(&mut c, &chain, &mut dropped);
        let mut details = c.name.clone();
        if !dropped.is_empty() {
            details += &format!("; {} Zuordnungen außerhalb des Bereichs entfernt", dropped.len());
        }
        let mut ch = connection_change(&c, details);
        ch.action = "Verbindung verschoben";
        ch.moves = true;
        apply(tx, ctx, file, me, &ch)?;
        for (cred, oid, _) in own {
            self.rescope_own(tx, ctx, me, cred, &oid, &target)?;
        }
        Ok(unique(dropped))
    }

    fn move_folder_in(&self, tx: &Sql, ctx: &AuditCtx, id: &str, new_parent: &str, sort: i64) -> Result<Vec<String>, Fault> {
        let (file, me) = (&self.file, &self.file.me());
        if same_id(id, ROOT_FOLDER) {
            return Err(t("Der Wurzelordner lässt sich nicht verschieben.", "The root folder cannot be moved.").into());
        }
        let old = existing(tx, file, FOLDERS, id)?.ok_or_else(unknown_folder)?;
        let plain = old.plain.ok_or_else(no_access)?;
        let mut f: Folder = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
        let top = norm(id);
        let (sub, chains, keys, target) = {
            let r = file.rings_for_write()?;
            if !r.exists(new_parent) {
                return Err(unknown_folder().into());
            }
            personal::check_area_move(&r, Some(id), id, new_parent)?;
            let sub = r.subtree(id);
            if sub.contains(&norm(new_parent)) {
                return Err(t("Ein Ordner lässt sich nicht in sich selbst verschieben.", "A folder cannot be moved into itself.").into());
            }
            if r.is_protected(id) {
                return Err(protected_move());
            }
            if sub.iter().any(|g| r.is_protected(g)) {
                return Err(protected_inside());
            }
            let admin = me.role == Role::Admin;
            let (from, to) = (r.scope_of(id), r.scope_of(new_parent));
            r.may_edit(&from, admin)?;
            r.may_edit(&to, admin)?;
            // Schlüssel nur, wenn der Bereich wechselt
            let keys = if from.as_deref().map(norm) != to.as_deref().map(norm) {
                Some((r.key(&file.key(), &from)?.0, r.key(&file.key(), &to)?.0))
            } else {
                None
            };
            // Stelle jedes Ordners im Teilbaum nach dem Verschieben: bis zum verschobenen Ordner
            // wie bisher, darüber das Ziel und dessen Vorfahren
            let above = r.chain(new_parent);
            let chains: HashMap<String, Vec<String>> = sub
                .iter()
                .map(|g| {
                    let mut ch = Vec::new();
                    for x in r.chain(g) {
                        let last = x == top;
                        ch.push(x);
                        if last {
                            break;
                        }
                    }
                    ch.extend(above.iter().cloned());
                    (g.clone(), ch)
                })
                .collect();
            (sub, chains, keys, r.stored(new_parent))
        };
        check_target(tx, file, &file.rings_for_write()?.chain(new_parent))?;
        let subset: HashSet<String> = sub.iter().cloned().collect();
        let refs = Refs::read(tx, file)?;
        let folders: Vec<Row<Folder>> = rows::<Folder>(tx, file, FOLDERS)?.into_iter().filter(|r| subset.contains(&norm(&r.key)) && norm(&r.key) != top).collect();
        let conns: Vec<Row<Connection>> =
            rows::<Connection>(tx, file, CONNS)?.into_iter().filter(|r| r.anchor.as_deref().is_some_and(|a| subset.contains(&norm(a)))).collect();
        if let Some((from_key, to_key)) = &keys {
            // Der Teilbaum hat keine geschützten Ordner, alles darin liegt im Bereich des Ordners
            let others: Vec<String> = ids_in(tx, "folders", "id", &subset)?.into_iter().filter(|g| norm(g) != top).collect();
            reseal(tx, FOLDERS, &others, from_key, to_key, None)?;
            reseal(tx, CONNS, &ids_in(tx, "connections", "folder_id", &subset)?, from_key, to_key, None)?;
            reseal(tx, CREDS, &ids_in(tx, "credentials", "scope", &subset)?, from_key, to_key, None)?;
            reseal(tx, PROFILES, &ids_in(tx, "profiles", "scope", &subset)?, from_key, to_key, None)?;
        }
        let mut dropped = Vec::new();
        f.parent = target;
        f.sorting = sort;
        refs.fix_folder(&mut f, &chains[&top], &mut dropped);
        // Ein Eintrag zum verschobenen Ordner deckt alles neu Versiegelte darunter ab
        let mut details = f.name.clone();
        if keys.is_some() {
            details += "; Bereich gewechselt";
        }
        let mut ch = folder_change(&f, details);
        ch.action = "Ordner verschoben";
        ch.moves = true;
        apply(tx, ctx, file, me, &ch)?;
        for Row { key, val: mut g, .. } in folders {
            if refs.fix_folder(&mut g, &chains[&norm(&key)], &mut dropped) {
                apply(tx, ctx, file, me, &folder_change(&g, format!("{}: Zuordnungen außerhalb des Bereichs entfernt", g.name)))?;
            }
        }
        let mut follow = Vec::new();
        for Row { anchor, val: mut c, .. } in conns {
            let place = anchor.unwrap_or_default();
            let chain = &chains[&norm(&place)];
            let (changed, own) = refs.fix_conn(&mut c, chain, &mut dropped);
            if changed {
                apply(tx, ctx, file, me, &connection_change(&c, format!("{}: Zuordnungen außerhalb des Bereichs entfernt", c.name)))?;
            }
            // Eigene Einträge außerhalb des Teilbaums: in den Ordner ihrer Verbindung, wenn der
            // Schlüssel wechselt oder ihr Bereich danach nicht mehr darüber liegt
            for (cred, oid, scope) in own {
                let s = norm(&scope);
                if !subset.contains(&s) && (keys.is_some() || !chain.contains(&s)) {
                    follow.push((cred, oid, place.clone()));
                }
            }
        }
        for (cred, oid, place) in follow {
            self.rescope_own(tx, ctx, me, cred, &oid, &place)?;
        }
        Ok(unique(dropped))
    }
}

impl Store for FileStore {
    fn location(&self) -> String {
        self.file.path().display().to_string()
    }

    fn get_config_blob(&self, protocol: Protocol) -> Option<Vec<u8>> {
        let shared = existing(self.file.conn(), &self.file, CONFIGS, protocol.guid()).ok().flatten().and_then(|o| o.plain);
        let local = self.local.config_local(protocol);
        if local.is_empty() {
            return shared;
        }
        let mut m = match shared.and_then(|b| serde_json::from_slice(&b).ok()) {
            Some(serde_json::Value::Object(m)) => m,
            _ => Map::new(),
        };
        for (k, v) in local {
            if LOCAL_CONFIG_KEYS.contains(&k.as_str()) {
                m.insert(k, v);
            }
        }
        Some(json(&serde_json::Value::Object(m)))
    }

    fn set_config_blob(&self, protocol: Protocol, blob: Vec<u8>) -> Result<(), Fault> {
        let same = self.unchanged(Edit::Config(protocol, &blob));
        let (shared, local) = split_config(&blob);
        if !local.is_empty() {
            self.local.set_config_local(protocol, &local);
        }
        if same {
            return Ok(());
        }
        self.save(config_change(protocol, shared))
    }

    fn get_setting(&self, key: &str) -> Option<String> {
        if key.eq_ignore_ascii_case(NAME_KEY) {
            self.file.settings_get().get(NAME_KEY).cloned()
        } else {
            self.local.get_setting(key)
        }
    }

    /// Nur der Name der Datenbank steht in der Datenbankdatei (über `FileOps::rename`), alles andere ist
    /// Programmoption und bleibt lokal. Das Trait meldet hier keinen Fehler, deshalb landet ein
    /// gescheitertes Umbenennen im lokalen Logbuch.
    fn set_setting(&self, key: &str, value: &str) {
        if !key.eq_ignore_ascii_case(NAME_KEY) {
            self.local.set_setting(key, value);
            return;
        }
        if let Err(err) = self.rename(value) {
            self.local.log("Error", &err, "Remoteject.Database.Rename");
        }
    }

    fn all_settings(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = self.local.all_settings().into_iter().filter(|(k, _)| !k.eq_ignore_ascii_case(NAME_KEY)).collect();
        if let Some(name) = self.file.settings_get().get(NAME_KEY) {
            v.push((NAME_KEY.to_string(), name.clone()));
        }
        v.sort_by_key(|(k, _)| k.to_lowercase());
        v
    }

    fn load_folders(&self) -> Vec<Folder> {
        // Die Oberfläche lädt Ordner als Erstes: ab hier zählt, was andere danach ändern
        self.loaded.set(self.file.data_version());
        let open = self.local.expanded();
        let mut v: Vec<Folder> = self.rows(FOLDERS);
        self.note_loaded(FOLDERS, &v, |f| folder_change(f, String::new()));
        for f in &mut v {
            f.expanded = open.contains(&f.id);
        }
        v
    }

    fn save_folder(&self, f: &Folder) -> Result<(), Fault> {
        self.save(folder_change(f, f.name.clone()))?;
        self.local.set_expanded(&f.id, f.expanded);
        Ok(())
    }

    fn set_folder_expanded(&self, id: &str, expanded: bool) {
        self.local.set_expanded(id, expanded);
    }

    fn local_flag(&self, id: &str) -> bool {
        self.local.expanded().contains(id)
    }

    fn load_connections(&self) -> Vec<Connection> {
        let usage = self.local.usage();
        let mut v: Vec<Connection> = self.rows(CONNS);
        self.note_loaded(CONNS, &v, |c| connection_change(c, String::new()));
        for c in &mut v {
            if let Some(u) = usage.get(&c.id) {
                c.last_connection = u.last_connection.clone();
                c.last_user = u.last_user.clone();
                c.last_con_time = u.last_con_time;
                c.con_time = u.con_time;
            }
        }
        v
    }

    fn save_connection(&self, c: &Connection) -> Result<(), Fault> {
        let u = Usage { last_connection: c.last_connection.clone(), last_user: c.last_user.clone(), last_con_time: c.last_con_time, con_time: c.con_time };
        self.local.set_usage(&c.id, &u);
        self.save(connection_change(c, c.name.clone()))
    }

    /// Entfernt nur, was sich lesen und ändern lässt: Zeilen in Ordnern ohne Ring bleiben samt
    /// allem, worauf sie verweisen könnten, Zeilen in Ordnern, in denen das Konto nur lesen darf,
    /// bleiben ebenso.
    fn purge_deleted(&self) -> Result<usize, Fault> {
        // Ein Leser bereinigt nur den eigenen Bereich (`editable` je Zeile), ohne ihn gar nicht
        self.may_write(CONNS, &[self.file.personal_area()])?;
        let file = &self.file;
        file.write(|tx, ctx| {
            let mut n = 0;
            let conns = rows::<Connection>(tx, file, CONNS)?;
            let total: i64 = tx.query_row("SELECT COUNT(*) FROM connections", [], |r| r.get(0)).map_err(sql_err)?;
            // Eine unlesbare Verbindung (ohne Ring oder beschädigt) kann auf Anmeldedaten oder
            // Einstellungen zeigen, die sonst als verwaist gälten: dann in diesem Lauf nur die
            // gelöschten Zeilen entfernen. Ausgenommen sind Verbindungen in persönlichen Bereichen
            // anderer: ihre eigenen Anmeldedaten liegen immer im selben Bereich, also hier unlesbar.
            let foreign = {
                let read: HashSet<String> = conns.iter().map(|r| norm(&r.key)).collect();
                let mut st = tx.prepare("SELECT CAST(id AS TEXT), folder_id FROM connections").map_err(sql_err)?;
                let all: Vec<(String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(sql_err)?.collect::<Result<_, _>>().map_err(sql_err)?;
                let r = file.rings_for_write()?;
                all.iter().filter(|(id, folder)| !read.contains(&norm(id)) && r.area_of(folder).is_some_and(|a| !r.has_ring(&a))).count()
            };
            let all_readable = total as usize == conns.len() + foreign;
            for r in conns.iter().filter(|r| r.val.deleted && self.editable(&r.scope)) {
                n += remove(tx, ctx, file, CONNS, &r.key, &r.scope, "Verbindung gelöscht", "Verbindung", &r.val.name)?;
            }
            if all_readable {
                // Eigene (nicht Gruppen-) Anmeldedaten und Einstellungen ohne Verbindung; gelöschte
                // Verbindungen, die bleiben (nur lesen), behalten ihre
                let kept: Vec<&Connection> = conns.iter().filter(|r| !r.val.deleted || !self.editable(&r.scope)).map(|r| &r.val).collect();
                let used = |id: &str, pick: fn(&Connection) -> Option<&String>| kept.iter().any(|c| pick(c).is_some_and(|x| same_id(x, id)));
                for r in rows::<Credential>(tx, file, CREDS)? {
                    if !r.val.is_group && !used(&r.val.id, |c| c.credential.as_ref()) && self.editable(&r.scope) {
                        n += remove(tx, ctx, file, CREDS, &r.key, &r.scope, "Zugangsdaten gelöscht", "Zugangsdaten", &r.val.name)?;
                    }
                }
                for r in rows::<SettingProfile>(tx, file, PROFILES)? {
                    if !r.val.is_group && !used(&r.val.id, |c| c.setting.as_ref()) && self.editable(&r.scope) {
                        n += remove(tx, ctx, file, PROFILES, &r.key, &r.scope, "Einstellungen gelöscht", "Einstellungen", &r.val.name)?;
                    }
                }
            }
            // Geschützte Ordner entfernen nur Administratoren (wie am Server); in den Papierkorb
            // legt sie ohnehin nur ein Administrator, das hier fängt ältere Stände ab
            let admin = file.me().role == Role::Admin;
            let mut folders: Vec<Row<Folder>> = rows::<Folder>(tx, file, FOLDERS)?.into_iter().filter(|r| r.val.deleted && self.editable(&r.scope)).collect();
            if !admin {
                let r = file.rings_for_write()?;
                folders.retain(|x| !r.is_protected(&x.key));
            }
            let gone = removable_folders(tx, folders.iter().map(|r| norm(&r.key)).collect())?;
            // Unterordner zuerst: ein geschützter Ordner nimmt seinen Ring mit, darunter ließe sich
            // danach nichts mehr entfernen
            folders.sort_by_cached_key(|r| std::cmp::Reverse(file.depth_of(&r.key)));
            for r in folders.iter().filter(|r| gone.contains(&norm(&r.key))) {
                n += remove(tx, ctx, file, FOLDERS, &r.key, &r.scope, "Ordner gelöscht", "Ordner", &r.val.name)?;
            }
            Ok(n)
        })
    }

    fn delete_connection_hard(&self, id: &str) -> Result<usize, Fault> {
        let Some(old) = existing(self.file.conn(), &self.file, CONNS, id)? else { return Ok(0) };
        if !old.access {
            return Err(no_access().into());
        }
        self.may_write(CONNS, std::slice::from_ref(&old.scope))?;
        let details = Self::name_of(&old.plain, |c: &Connection| c.name.clone(), id);
        self.file.write(|tx, ctx| remove(tx, ctx, &self.file, CONNS, &old.key, &old.scope, "Verbindung gelöscht", "Verbindung", &details))
    }

    /// Die Kennwörter sind mit dem Schlüssel ihres Bereichs versiegelt.
    fn load_credentials(&self) -> Vec<Credential> {
        let mut v = Vec::new();
        for (mut c, scope) in self.rows_with::<Credential>(CREDS) {
            settle_credential(&mut c, scope.unwrap_or_else(root_scope));
            v.push(c);
        }
        self.note_loaded(CREDS, &v, credential_change);
        v
    }

    fn save_credential(&self, c: &Credential) -> Result<(), Fault> {
        self.save(credential_change(c))
    }

    fn delete_credential(&self, id: &str) -> Result<(), Fault> {
        self.may_write(CREDS, &[self.scope_now(CREDS, id)?])?;
        let file = &self.file;
        file.write(|tx, ctx| {
            if let Some(old) = existing(tx, file, CREDS, id)? {
                if !old.access {
                    return Err(no_access().into());
                }
                let details = Self::name_of(&old.plain, |c: &Credential| c.name.clone(), id);
                remove(tx, ctx, file, CREDS, &old.key, &old.scope, "Zugangsdaten gelöscht", "Zugangsdaten", &details)?;
            }
            self.unlink(
                tx,
                ctx,
                |f| {
                    let n = f.credentials.len();
                    f.credentials.retain(|x| !same_id(x, id));
                    f.credentials.len() != n
                },
                |c| {
                    let hit = c.credential.as_deref().is_some_and(|x| same_id(x, id));
                    if hit {
                        c.credential = None;
                    }
                    hit
                },
                "Zugangsdaten entfernt",
            )
        })
    }

    fn load_settings(&self) -> Vec<SettingProfile> {
        let mut v = Vec::new();
        for (mut p, scope) in self.rows_with::<SettingProfile>(PROFILES) {
            settle_profile(&mut p, scope.unwrap_or_else(root_scope));
            v.push(p);
        }
        self.note_loaded(PROFILES, &v, profile_change);
        v
    }

    fn save_setting_profile(&self, s: &SettingProfile) -> Result<(), Fault> {
        self.save(profile_change(s))
    }

    fn delete_setting_profile(&self, id: &str) -> Result<(), Fault> {
        self.may_write(PROFILES, &[self.scope_now(PROFILES, id)?])?;
        let file = &self.file;
        file.write(|tx, ctx| {
            if let Some(old) = existing(tx, file, PROFILES, id)? {
                if !old.access {
                    return Err(no_access().into());
                }
                let details = Self::name_of(&old.plain, |p: &SettingProfile| p.name.clone(), id);
                remove(tx, ctx, file, PROFILES, &old.key, &old.scope, "Einstellungen gelöscht", "Einstellungen", &details)?;
            }
            self.unlink(
                tx,
                ctx,
                |f| {
                    let n = f.settings.len();
                    f.settings.retain(|x| !same_id(x, id));
                    f.settings.len() != n
                },
                |c| {
                    let hit = c.setting.as_deref().is_some_and(|x| same_id(x, id));
                    if hit {
                        c.setting = None;
                    }
                    hit
                },
                "Einstellungen entfernt",
            )
        })
    }

    fn load_apps(&self) -> Vec<ExtApp> {
        let mut v: Vec<ExtApp> = self.rows(APPS);
        self.note_loaded(APPS, &v, app_change);
        v.sort_by_key(|a| a.name.to_lowercase());
        v
    }

    /// Neue Apps (`id == 0`) bekommen `max(id) + 1`, vergeben innerhalb der Schreibsperre.
    fn save_app(&self, a: &ExtApp) -> Result<i64, Fault> {
        if a.id != 0 {
            return self.save(app_change(a)).map(|_| a.id);
        }
        self.may_write(APPS, &[])?;
        let (file, me) = (&self.file, &self.file.me());
        file.write(|tx, ctx| {
            let id: i64 = tx.query_row("SELECT IFNULL(MAX(id), 0) + 1 FROM apps", [], |r| r.get(0)).map_err(sql_err)?;
            let a = ExtApp { id, ..a.clone() };
            apply(tx, ctx, file, me, &app_change(&a))?;
            Ok(id)
        })
    }

    fn delete_app(&self, id: i64) -> Result<(), Fault> {
        self.may_write(APPS, &[])?;
        let file = &self.file;
        file.write(|tx, ctx| {
            if let Some(old) = existing(tx, file, APPS, &id.to_string())? {
                let details = Self::name_of(&old.plain, |a: &ExtApp| a.name.clone(), &old.key);
                remove(tx, ctx, file, APPS, &old.key, &None, "Programm gelöscht", "Programm", &details)?;
            }
            let strip = |v: &mut Vec<i64>| {
                let n = v.len();
                v.retain(|x| *x != id);
                v.len() != n
            };
            self.unlink(
                tx,
                ctx,
                |f| strip(&mut f.apps_before) | strip(&mut f.apps_after),
                |c| strip(&mut c.apps_before) | strip(&mut c.apps_after),
                "Programm entfernt",
            )
        })
    }

    fn load_keyseqs(&self) -> Vec<KeySequence> {
        let mut v: Vec<KeySequence> = self.rows(KEYSEQS);
        self.note_loaded(KEYSEQS, &v, keyseq_change);
        v.sort_by_key(|k| k.name.to_lowercase());
        v
    }

    fn save_keyseq(&self, k: &KeySequence) -> Result<(), Fault> {
        self.save(keyseq_change(k))
    }

    fn delete_keyseq(&self, id: &str) -> Result<(), Fault> {
        self.delete_plain(KEYSEQS, id, "Tastenfolge gelöscht", "Tastenfolge", |k: &KeySequence| k.name.clone(), |_| false)
    }

    fn load_icons(&self) -> Vec<IconRow> {
        self.rows(ICONS)
    }

    fn save_icon(&self, i: &IconRow) -> Result<(), Fault> {
        self.save(icon_change(i))
    }

    /// Systemsymbole bleiben stehen.
    fn delete_icon(&self, id: &str) -> Result<(), Fault> {
        self.delete_plain(ICONS, id, "Symbol gelöscht", "Symbol", |i: &IconRow| i.name.clone(), |i| i.system)
    }

    fn log(&self, class: &str, message: &str, target: &str) {
        self.local.log(class, message, target)
    }

    fn load_log(&self, from: &str, to: &str) -> Vec<LogEntry> {
        self.local.load_log(from, to)
    }

    fn delete_log_range(&self, from: &str, to: &str) -> usize {
        self.local.delete_log_range(from, to)
    }

    fn delete_log_all(&self) -> usize {
        self.local.delete_log_all()
    }

    fn prune_log(&self, days: i64) {
        self.local.prune_log(days)
    }

    fn enabled_plugins(&self) -> Vec<String> {
        self.local.enabled_plugins()
    }

    fn set_enabled_plugins(&self, files: &[String]) {
        self.local.set_enabled_plugins(files)
    }

    fn checkpoint(&self) {}

    fn begin_group(&self) -> Result<(), Fault> {
        self.file.begin_group()
    }

    fn end_group(&self, commit: bool) -> Result<(), Fault> {
        self.file.end_group(commit)
    }

    fn changed_elsewhere(&self) -> bool {
        FileStore::changed_elsewhere(self)
    }

    fn file(&self) -> Option<&dyn FileOps> {
        Some(self)
    }
}

impl FileOps for FileStore {
    fn me(&self) -> Account {
        self.file.me()
    }

    fn role_downgraded(&self) -> bool {
        self.file.role_downgraded()
    }

    fn check_password(&self, login: &Login) -> bool {
        self.file.check_password(login)
    }

    fn verify_audit(&self) -> Result<usize, Fault> {
        self.file.verify_audit()
    }

    fn audit_log(&self) -> Result<super::audit::AuditLog, Fault> {
        self.may_admin()?;
        self.file.audit_entries()
    }

    fn db_id(&self) -> String {
        self.file.db_id()
    }

    fn path(&self) -> &std::path::Path {
        self.file.path()
    }

    fn vacuum_into(&self, target: &std::path::Path) -> Result<(), Fault> {
        self.file.vacuum_into(target)
    }

    fn rename(&self, name: &str) -> Result<(), Fault> {
        if self.file.settings_get().get(NAME_KEY).map(String::as_str) == Some(name) {
            return Ok(());
        }
        self.may_admin()?;
        self.file.write(|tx, ctx| {
            // Innerhalb der Sperre lesen, sonst ginge eine gleichzeitige Änderung anderer Werte verloren
            let mut s = self.file.settings_get();
            let old = s.insert(NAME_KEY.to_string(), name.to_string()).unwrap_or_default();
            if old == name {
                return Ok(());
            }
            self.file.settings_set(tx, &s)?;
            ctx.audit(tx, "Name geändert", "Datenbank", "", &format!("{old} -> {name}"))
        })
    }

    fn db_settings(&self) -> HashMap<String, String> {
        self.file.settings_get()
    }

    fn set_db_settings(&self, changes: &[(&'static str, String)]) -> Result<(), Fault> {
        self.may_admin()?;
        self.file.write(|tx, ctx| {
            // Innerhalb der Sperre lesen, sonst ginge eine gleichzeitige Änderung anderer Werte verloren
            let mut s = self.file.settings_get();
            let mut said = Vec::new();
            for (key, value) in changes {
                if s.get(*key).map_or("", String::as_str) == value {
                    continue;
                }
                s.insert(key.to_string(), value.clone());
                let flag = if value == "0" { "gesperrt" } else { "erlaubt" };
                said.push(match *key {
                    POLICY_REVEAL_KEY => format!("Kennwörter ansehen {flag}"),
                    POLICY_LOGIN_KEY => format!("Eigene Anmeldung ändern {flag}"),
                    UPDATES_KEY => format!("Update-Dienst {}", if value == "0" { "aus" } else { "an" }),
                    DESCRIPTION_KEY => "Beschreibung".to_string(),
                    REMOTE_HELP_KEY => "OUs der Remotehilfe".to_string(),
                    REMOTE_HELP_SECS_KEY => format!("Remotehilfe fragt alle {value} Sekunden"),
                    _ => key.to_string(),
                });
            }
            if said.is_empty() {
                return Ok(());
            }
            self.file.settings_set(tx, &s)?;
            ctx.audit(tx, "Datenbank-Einstellungen geändert", "Datenbank", "", &said.join("; "))
        })
    }

    fn users(&self) -> Vec<Account> {
        self.file.users()
    }

    fn add_user(&self, username: &str, display: &str, role: Role, required: Required, start_pw: &str) -> Result<(), Fault> {
        self.file.add_user(username, display, role, required, start_pw)
    }

    fn update_user(&self, id: &str, display: &str, role: Role, state: AccountState, required: Required) -> Result<(), Fault> {
        let reasons = self.file.update_user(id, display, role, state, required)?;
        self.log_rekey(&reasons);
        Ok(())
    }

    fn reset_password(&self, id: &str, start_pw: &str) -> Result<(), Fault> {
        self.file.reset_password(id, start_pw)
    }

    fn reset_user_otp(&self, id: &str) -> Result<(), Fault> {
        self.file.reset_user_otp(id)
    }

    fn remove_user(&self, id: &str, discard_personal: bool) -> Result<String, Fault> {
        self.file.remove_user(id, discard_personal)
    }

    fn change_own_password(&self, old: &Login, new_password: &str) -> Result<SecretKey, Fault> {
        self.file.change_own_password(old, new_password)
    }

    fn set_own_keyfile(&self, current: &Login, keyfile: Option<Vec<u8>>) -> Result<(SecretKey, Option<String>), Fault> {
        self.file.set_own_keyfile(current, keyfile)
    }

    fn set_own_otp(&self, current: &Login, secret: Option<&str>, server_pub: Option<&[u8]>) -> Result<(), Fault> {
        self.file.set_own_otp(current, secret, server_pub)
    }

    fn can_edit_in(&self, folder_id: &str) -> bool {
        self.file.can_edit_in(folder_id)
    }

    fn scope_of(&self, folder_id: &str) -> Option<String> {
        self.file.scope_of(folder_id)
    }

    fn depth_of(&self, folder_id: &str) -> usize {
        self.file.depth_of(folder_id)
    }

    fn folder_access(&self, folder_id: &str) -> Option<FolderAccess> {
        self.file.folder_access(folder_id)
    }

    fn set_folder_access(&self, folder_id: &str, restricted: bool, members: Vec<(String, bool)>) -> Result<(), Fault> {
        self.file.set_folder_access(folder_id, restricted, members)
    }

    fn protect_preview(&self, folder_id: &str) -> ProtectPreview {
        self.file.protect_preview(folder_id)
    }

    fn revoke_users(&self, ids: &[String]) -> Result<(), Fault> {
        let reasons = self.file.revoke_users(ids)?;
        self.log_rekey(&reasons);
        Ok(())
    }

    fn retry_pending_rekey(&self) -> Result<(usize, Vec<String>), Fault> {
        let (open, reasons) = self.file.retry_pending_rekey()?;
        self.log_rekey(&reasons);
        Ok((open, reasons))
    }

    fn rotate_db_key(&self) -> Result<crate::dbfile::dbkey::DbKeyReport, Fault> {
        // Vorgemerkte Ordnerschlüssel zuerst: sie hängen am alten Stand der Konten
        let (_, reasons) = FileOps::retry_pending_rekey(self)?;
        let mut report = self.file.rotate_db_key()?;
        report.pending = reasons;
        Ok(report)
    }

    fn holds_db_key(&self, id: &str) -> bool {
        self.file.holds_db_key(id)
    }

    fn pending_rekey(&self) -> usize {
        self.file.pending_rekey()
    }

    fn pending_rekey_ready(&self) -> bool {
        self.file.pending_rekey_ready()
    }

    fn move_folder(&self, id: &str, new_parent: &str, sort: i64) -> Result<Vec<String>, Fault> {
        // Vorab, damit auch ein Leser den Grund erfährt statt des Leser-Texts
        personal::check_area_move(&self.file.rings(), Some(id), id, new_parent)?;
        let scopes = [self.file.scope_of(id), self.file.scope_of(new_parent)];
        self.may_write(FOLDERS, &scopes)?;
        self.file.write(|tx, ctx| self.move_folder_in(tx, ctx, id, new_parent, sort))
    }

    fn move_connection(&self, id: &str, new_folder: &str, sort: i64) -> Result<Vec<String>, Fault> {
        if let Some(old) = existing(self.file.conn(), &self.file, CONNS, id)? {
            personal::check_area_move(&self.file.rings(), None, old.anchor.as_deref().unwrap_or(ROOT_FOLDER), new_folder)?;
        }
        self.may_write(CONNS, &[self.scope_now(CONNS, id)?, self.file.scope_of(new_folder)])?;
        self.file.write(|tx, ctx| self.move_connection_in(tx, ctx, id, new_folder, sort))
    }

    fn check_delete_folder(&self, id: &str) -> Result<(), Fault> {
        self.file.check_delete_folder(id)
    }

    fn own_key(&self) -> bool {
        self.file.own_key()
    }

    fn personal_area(&self) -> Option<String> {
        self.file.personal_area()
    }

    fn personal_state(&self) -> PersonalState {
        self.file.personal_state()
    }

    fn in_personal(&self, folder_id: &str) -> bool {
        self.file.in_personal(folder_id)
    }

    fn owner_of(&self, folder_id: &str) -> Option<String> {
        self.file.owner_of(folder_id)
    }

    fn create_personal_area(&self) -> Result<String, Fault> {
        self.file.create_personal_area()
    }

    fn needs_keyfile_confirm(&self) -> bool {
        self.file.needs_keyfile_confirm()
    }

    fn confirm_own_keyfile(&self, login: &Login) -> Result<(), Fault> {
        self.file.confirm_own_keyfile(login)
    }

    fn restore_personal_area(&self, keyfile: &[u8]) -> Result<Option<String>, Fault> {
        self.file.restore_personal_area(keyfile)
    }

    fn restore_personal_area_with_code(&self, code: &str) -> Result<Option<String>, Fault> {
        self.file.restore_personal_area_with_code(code)
    }

    fn new_recovery_code(&self) -> Result<String, Fault> {
        self.file.new_recovery_code()
    }

    fn discard_own_personal_area(&self) -> Result<(), Fault> {
        self.file.discard_own_personal_area()
    }

    fn escrow_info(&self) -> Option<crate::dbfile::escrow::EscrowInfo> {
        self.file.escrow_info()
    }

    fn set_escrow(&self, new_file: &[u8], old_file: Option<&[u8]>) -> Result<(), Fault> {
        self.file.set_escrow(new_file, old_file)
    }

    fn confirm_escrow(&self, current_file: &[u8]) -> Result<(), Fault> {
        self.file.confirm_escrow(current_file)
    }

    fn catch_up_escrow(&self) -> Result<bool, Fault> {
        self.file.catch_up_escrow()
    }

    fn takeover_personal_area(&self, user_id: &str, escrow_file: &[u8]) -> Result<String, Fault> {
        self.file.takeover_personal_area(user_id, escrow_file)
    }

    fn escrow_waiting(&self) -> Vec<String> {
        self.file.escrow_waiting()
    }

    fn superadmin_info(&self) -> Option<crate::dbfile::superadmin::SuperadminInfo> {
        self.file.superadmin_info()
    }

    fn activate_superadmin(&self, escrow_file: &[u8], password: &str, keyfile_hash: &[u8]) -> Result<(), Fault> {
        self.file.activate_superadmin(escrow_file, password, keyfile_hash)
    }

    fn reset_superadmin(&self, escrow_file: &[u8], password: &str, keyfile_hash: &[u8]) -> Result<(), Fault> {
        self.file.reset_superadmin(escrow_file, password, keyfile_hash)
    }

    fn own_prefs(&self) -> crate::dbfile::prefs::Prefs {
        self.file.own_prefs()
    }

    fn set_favorite(&self, conn_id: &str, on: bool) -> Result<(), Fault> {
        self.update_prefs(&mut |p| p.set_favorite(conn_id, on))
    }

    fn update_prefs(&self, change: &mut dyn FnMut(&mut crate::dbfile::prefs::Prefs) -> bool) -> Result<(), Fault> {
        self.file.update_own_prefs(|p| change(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{FileOps, Store};
    use crate::dbfile::file::tests::tmp_file;
    use crate::dbfile::crypto::KdfParams;
    use crate::dbfile::file::{Login, DbFile};
    use crate::dbfile::local::LocalState;

    fn new_store() -> (FileStore, std::path::PathBuf) {
        let p = tmp_file();
        let login = Login { password: "pw".into(), keyfile: None, ..Default::default() };
        let f = DbFile::create(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        (FileStore::new(f, LocalState::open_memory()), p)
    }

    /// Die ganze eigene Zeile über das Trait schreiben: geändert wird einmal, ohne Änderung
    /// bleibt die Tabelle byteweise gleich.
    #[test]
    fn update_prefs_writes_and_skips_unchanged() {
        let (s, _) = new_store();
        let set = |p: &mut crate::dbfile::prefs::Prefs| {
            let w = crate::rdp_personal::WindowVals { smart_sizing: true, ..Default::default() };
            let changed = p.rdp_default.window.as_ref() != Some(&w);
            p.rdp_default.window = Some(w);
            changed
        };
        FileOps::update_prefs(&s, &mut |p| set(p)).unwrap();
        let w = FileOps::own_prefs(&s).rdp_default.window.expect("Fenster gesetzt");
        assert!(w.smart_sizing);
        let digest = s.file.prefs_digest().unwrap();
        FileOps::update_prefs(&s, &mut |p| set(p)).unwrap();
        assert_eq!(s.file.prefs_digest().unwrap(), digest, "keine Änderung, kein Schreiben");
    }

    /// Einträge im Bereich der Wurzel liegen überall im Bereich, auch wenn die Kette (etwa eines
    /// noch nicht gelesenen Ordners) die Wurzel nicht enthält; Groß/Klein zählt nicht.
    #[test]
    fn root_scope_is_everywhere() {
        let target = |scope: &str| Target { scope: scope.into(), name: String::new(), own: false };
        let none = HashSet::new();
        assert!(Refs::in_scope(&target(ROOT_FOLDER), &[], &none));
        assert!(Refs::in_scope(&target(&ROOT_FOLDER.to_lowercase()), &["a".into()], &none));
        assert!(Refs::in_scope(&target(""), &[], &none));
        assert!(Refs::in_scope(&target("A"), &["a".into(), ROOT_FOLDER.to_lowercase()], &none));
        assert!(!Refs::in_scope(&target("B"), &["a".into(), ROOT_FOLDER.to_lowercase()], &none));
    }

    /// In einem persönlichen Bereich passen nur Einträge des Bereichs, die Wurzel nicht; Einträge
    /// eines Bereichs passen im Team nie.
    #[test]
    fn area_scope_stays_inside() {
        let target = |scope: &str| Target { scope: scope.into(), name: String::new(), own: false };
        let areas: HashSet<String> = ["p".to_string()].into();
        let inside = ["u".to_string(), "p".into(), ROOT_FOLDER.to_lowercase()];
        let team = ["t".to_string(), ROOT_FOLDER.to_lowercase()];
        assert!(Refs::in_scope(&target("P"), &inside, &areas));
        assert!(Refs::in_scope(&target("U"), &inside, &areas));
        assert!(!Refs::in_scope(&target(ROOT_FOLDER), &inside, &areas));
        assert!(!Refs::in_scope(&target(""), &inside, &areas));
        assert!(!Refs::in_scope(&target("T"), &inside, &areas));
        assert!(!Refs::in_scope(&target("P"), &team, &areas));
        assert!(Refs::in_scope(&target(ROOT_FOLDER), &team, &areas) && Refs::in_scope(&target("T"), &team, &areas));
    }

    /// Symbole: Bild als Base64-Text im versiegelten JSON, nicht als Zahlenliste.
    #[test]
    fn icon_png_is_base64_in_file_json() {
        let (s, _) = new_store();
        let png = vec![0x89, b'P', b'N', b'G', 0, 1, 2, 255];
        let icon = IconRow { id: "I1".into(), png: png.clone(), system: false, name: "Server".into() };
        s.save_icon(&icon).unwrap();
        let back = s.load_icons().into_iter().find(|i| i.id == "I1").unwrap();
        assert_eq!(back.png, png);
        let text = String::from_utf8(json(&icon)).unwrap();
        assert!(text.contains("\"png\":\"iVBORwABAv8=\""), "{text}");
    }

    #[test]
    fn rename_is_audited_once() {
        let (s, _) = new_store();
        let n0 = s.verify_audit().unwrap();
        s.rename("Technik").unwrap();
        s.rename("Technik").unwrap(); // unverändert
        assert_eq!(s.verify_audit().unwrap(), n0 + 1);
        assert_eq!(s.get_setting(crate::dbreg::NAME_KEY).as_deref(), Some("Technik"));
    }

    #[test]
    fn rename_on_locked_file_reports_error() {
        let (s, p) = new_store();
        s.file.set_busy_timeout(100);
        let other = rusqlite::Connection::open(&p).unwrap();
        other.busy_timeout(std::time::Duration::from_millis(0)).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert!(s.rename("Technik").err().unwrap().contains("gesperrt"));
        // Über set_setting geht der Fehler ins lokale Logbuch statt verloren
        s.set_setting(crate::dbreg::NAME_KEY, "Technik");
        let log = s.load_log("2000-01-01", "2100-01-01");
        assert!(log.iter().any(|l| l.class == "Error" && l.message.contains("gesperrt") && l.target == "Remoteject.Database.Rename"));
    }

    #[test]
    fn purge_keeps_orphans_when_a_connection_is_unreadable() {
        let (s, p) = new_store();
        let own = Credential::new(Protocol::Rdp, false);
        s.save_credential(&own).unwrap();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.credential = Some(own.id.clone());
        s.save_connection(&c).unwrap();
        let mut gone = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        gone.deleted = true;
        s.save_connection(&gone).unwrap();
        rusqlite::Connection::open(&p).unwrap().execute("UPDATE connections SET data=x'00' WHERE id=?1", [&c.id]).unwrap();
        assert_eq!(s.purge_deleted().unwrap(), 1);
        assert!(s.load_credentials().iter().any(|x| x.id == own.id));
    }

    #[test]
    fn roundtrip_all_kinds() {
        let (s, _) = new_store();
        let s: &dyn Store = &s;
        let f = Folder::new(ROOT_FOLDER, "Kunden");
        s.save_folder(&f).unwrap();
        let mut c = Connection::new(&f.id, Protocol::Rdp);
        c.name = "DC01".into(); c.target = "dc01.firma.local".into();
        s.save_connection(&c).unwrap();
        let mut cr = Credential::new(Protocol::Rdp, false);
        cr.name = "Admin".into(); cr.username = "firma\\admin".into(); cr.password = "geheim".into();
        s.save_credential(&cr).unwrap();
        assert_eq!(s.load_connections().iter().find(|x| x.id == c.id).unwrap().target, "dc01.firma.local");
        assert_eq!(s.load_credentials().iter().find(|x| x.id == cr.id).unwrap().password, "geheim");
    }

    #[test]
    fn nothing_readable_in_file() {
        let (s, p) = new_store();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "GEHEIMNAME".into(); c.target = "geheimhost.firma.local".into();
        s.save_connection(&c).unwrap();
        s.set_setting("Design", "Dunkel");
        drop(s);
        let bytes = std::fs::read(&p).unwrap();
        let hay = String::from_utf8_lossy(&bytes);
        assert!(!hay.contains("GEHEIMNAME"));
        assert!(!hay.contains("geheimhost"));
        assert!(!hay.contains("Dunkel"));
    }

    #[test]
    fn usage_change_does_not_touch_db_file() {
        let (s, p) = new_store();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "A".into();
        s.save_connection(&c).unwrap();
        let before = std::fs::read(&p).unwrap();
        c.last_connection = Some(crate::db::now_stamp()); c.con_time = 99; c.last_user = "x".into();
        s.save_connection(&c).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), before);
        assert_eq!(s.load_connections().iter().find(|x| x.id == c.id).unwrap().con_time, 99);
        s.set_folder_expanded(ROOT_FOLDER, true);
        assert_eq!(std::fs::read(&p).unwrap(), before);
    }

    #[test]
    fn every_change_is_audited() {
        let (s, _) = new_store();
        let n0 = s.verify_audit().unwrap();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.name = "A".into();
        s.save_connection(&c).unwrap();
        c.name = "B".into();
        s.save_connection(&c).unwrap();
        s.save_connection(&c).unwrap(); // unverändert
        assert_eq!(s.verify_audit().unwrap(), n0 + 2);
    }

    #[test]
    fn locked_file_reports_error() {
        let (s, p) = new_store();
        s.file.set_busy_timeout(100);
        let other = rusqlite::Connection::open(&p).unwrap();
        other.busy_timeout(std::time::Duration::from_millis(0)).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        let e = s.save_connection(&c).err().unwrap();
        assert!(e.contains("gesperrt"));
    }

    #[test]
    fn program_paths_stay_local() {
        let (s, p) = new_store();
        let s2: &dyn Store = &s;
        let mut cfg: PuttyConfig = s2.get_config(Protocol::Putty);
        cfg.putty_path = "C:\\Tools\\putty-pfad.exe".into();
        s2.set_config(Protocol::Putty, &cfg).unwrap();
        assert_eq!(s2.get_config::<PuttyConfig>(Protocol::Putty).putty_path, "C:\\Tools\\putty-pfad.exe");
        assert!(!String::from_utf8_lossy(&std::fs::read(&p).unwrap()).contains("putty-pfad"));
    }

    /// Die ab Werk aktiven Plugins gibt es nur beim ersten Öffnen:
    /// wer alle abschaltet, bekommt sie nicht zurück.
    #[test]
    fn default_plugins_once() {
        let p = tmp_file();
        let login = Login { password: "pw".into(), keyfile: None, ..Default::default() };
        let f = DbFile::create(&p, "IT", "admin", "Admin", &login, KdfParams::minimum()).unwrap();
        let dir = p.with_extension("local");
        let id = f.db_id();
        let s = FileStore::new(f, LocalState::open(&dir, &id).unwrap());
        assert_eq!(s.enabled_plugins(), crate::db::DEFAULT_PLUGINS.map(String::from).to_vec());
        s.set_enabled_plugins(&[]);
        drop(s);
        let s = FileStore::new(DbFile::open(&p, "admin", &login).unwrap().0, LocalState::open(&dir, &id).unwrap());
        assert!(s.enabled_plugins().is_empty());
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn root_folder_on_create() {
        let (s, _) = new_store();
        let n0 = s.verify_audit().unwrap();
        let root = s.load_folders().into_iter().find(|f| f.id == ROOT_FOLDER).unwrap();
        assert_eq!(root.name, "Verbindungen"); // der Datenbankname steht nur in meta.settings
        assert_eq!(s.get_setting(crate::dbreg::NAME_KEY).as_deref(), Some("IT"));
        assert_eq!(root.parent, ROOT_PARENT);
        assert_eq!(root.icon, crate::icons::ICON_ROOT);
        assert!(root.expanded);
        s.save_folder(&root).unwrap(); // unverändert
        assert_eq!(s.verify_audit().unwrap(), n0);
        s.set_folder_expanded(ROOT_FOLDER, false);
        assert!(!s.load_folders().into_iter().find(|f| f.id == ROOT_FOLDER).unwrap().expanded);
    }

    #[test]
    fn delete_credential_unlinks_everywhere() {
        let (s, _) = new_store();
        let cr = Credential::new(Protocol::Rdp, true);
        s.save_credential(&cr).unwrap();
        let mut f = Folder::new(ROOT_FOLDER, "Kunden");
        f.credentials.push(cr.id.clone());
        s.save_folder(&f).unwrap();
        let mut c = Connection::new(&f.id, Protocol::Rdp);
        c.credential = Some(cr.id.clone());
        s.save_connection(&c).unwrap();
        let n0 = s.verify_audit().unwrap();
        s.delete_credential(&cr.id).unwrap();
        assert!(s.load_credentials().iter().all(|x| x.id != cr.id));
        assert!(s.load_folders().iter().find(|x| x.id == f.id).unwrap().credentials.is_empty());
        assert!(s.load_connections().iter().find(|x| x.id == c.id).unwrap().credential.is_none());
        assert_eq!(s.verify_audit().unwrap(), n0 + 3);
    }

    /// Ein Ordner, den es nicht gibt, nimmt nichts auf: der Eintrag läge sonst für alle lesbar da.
    #[test]
    fn unknown_folder_takes_nothing() {
        let (o, _) = new_store();
        let mut c = Connection::new(&new_id(), Protocol::Rdp);
        assert_eq!(o.save_connection(&c).err(), Some(unknown_folder()));
        assert!(o.load_connections().is_empty());
        c.parent = ROOT_FOLDER.into();
        o.save_connection(&c).unwrap();
        let known = c.clone();
        // Beim normalen Speichern bleibt der gespeicherte Ort
        c.parent = new_id();
        o.save_connection(&c).unwrap();
        assert!(same_id(&o.load_connections()[0].parent, &known.parent));
    }

    /// Eine Zeile mit falschem Datentyp fehlt allein, die übrigen bleiben lesbar.
    #[test]
    fn one_broken_row_hides_only_itself() {
        let (o, _) = new_store();
        let (a, b) = (Connection::new(ROOT_FOLDER, Protocol::Rdp), Connection::new(ROOT_FOLDER, Protocol::Rdp));
        o.save_connection(&a).unwrap();
        o.save_connection(&b).unwrap();
        o.file.conn().execute("UPDATE connections SET data = 'kein BLOB' WHERE id = ?1", [&a.id]).unwrap();
        let left: Vec<String> = o.load_connections().into_iter().map(|c| c.id).collect();
        assert_eq!(left, [b.id]);
    }

    #[test]
    fn purge_removes_deleted_and_orphans() {
        let (s, _) = new_store();
        let own = Credential::new(Protocol::Rdp, false);
        s.save_credential(&own).unwrap();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.credential = Some(own.id.clone());
        c.deleted = true;
        s.save_connection(&c).unwrap();
        let keep = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        s.save_connection(&keep).unwrap();
        let n0 = s.verify_audit().unwrap();
        assert_eq!(s.purge_deleted().unwrap(), 2);
        assert_eq!(s.load_connections().len(), 1);
        assert!(s.load_credentials().is_empty());
        assert_eq!(s.verify_audit().unwrap(), n0 + 2);
        assert_eq!(s.delete_connection_hard(&keep.id).unwrap(), 1);
        assert!(s.load_connections().is_empty());
    }

    #[test]
    fn apps_get_new_ids_and_names_are_audited() {
        let (s, _) = new_store();
        let a = ExtApp { name: "Ping".into(), path: "ping.exe".into(), ..Default::default() };
        let id1 = s.save_app(&a).unwrap();
        let id2 = s.save_app(&a).unwrap();
        assert_eq!((id1, id2), (1, 2));
        assert_eq!(s.save_app(&ExtApp { id: id1, ..a.clone() }).unwrap(), id1);
        assert_eq!(s.load_apps().len(), 2);
        s.delete_app(id2).unwrap();
        assert_eq!(s.load_apps().len(), 1);

        let n0 = s.verify_audit().unwrap();
        s.set_setting(crate::dbreg::NAME_KEY, "Technik");
        s.set_setting(crate::dbreg::NAME_KEY, "Technik");
        assert_eq!(s.verify_audit().unwrap(), n0 + 1);
        assert_eq!(s.get_setting(crate::dbreg::NAME_KEY).as_deref(), Some("Technik"));
        assert!(s.all_settings().contains(&(crate::dbreg::NAME_KEY.to_string(), "Technik".to_string())));
    }

    /// Vorgemerkte Ordnerschlüssel kommen vor dem Erneuern dran: was jetzt geht, ist danach
    /// erledigt, was nicht geht, steht im Bericht.
    #[test]
    fn rotate_retries_pending_first() {
        use crate::dbfile::file::{Required, Role};
        use crate::dbfile::rings::tests::{login, org, START};
        let o = org(&[("weg", Role::Editor), ("alt", Role::Editor)]);
        let a = Folder::new(ROOT_FOLDER, "A");
        o.admin.save_folder(&a).unwrap();
        o.admin.set_folder_access(&a.id, true, vec![(o.id("weg"), true), (o.id("alt"), true)]).unwrap();
        // Altkonto ohne signierten Box-Schlüssel: der neue Ordnerschlüssel bleibt vorgemerkt
        rusqlite::Connection::open(&o.path).unwrap().execute("UPDATE users SET box_sig = NULL WHERE username = 'alt'", []).unwrap();
        o.admin.update_user(&o.id("weg"), "weg", Role::Editor, AccountState::Blocked, Required::default()).unwrap();
        assert_eq!(o.admin.pending_rekey(), 1);
        // Der Rotation fehlt wegen des Altkontos der Box-Schlüssel: sie bricht ab, der Versuch für den
        // Ordner lief aber vorher und nennt den Grund im Logbuch
        assert!(o.admin.rotate_db_key().is_err());
        assert_eq!(o.admin.pending_rekey(), 1);
        // Das Altkonto signiert seinen Box-Schlüssel: jetzt geht beides
        let alt = FileStore::new(DbFile::open(&o.path, "alt", &login(START)).unwrap().0, LocalState::open_memory());
        alt.db().sign_own_box_key().unwrap();
        let r = o.admin.rotate_db_key().unwrap();
        assert_eq!(o.admin.pending_rekey(), 0);
        assert!(r.pending.is_empty(), "{:?}", r.pending);
        o.admin.verify_audit().unwrap();
    }

    /// Ein Ordnerschlüssel, der auch beim Erneuern nicht geht, steht mit Namen im Bericht.
    #[test]
    fn rotate_reports_pending_that_cannot_be_rekeyed() {
        use crate::dbfile::file::{Required, Role};
        use crate::dbfile::rings::tests::org;
        let o = org(&[("weg", Role::Editor), ("alt", Role::Editor), ("chef", Role::Admin)]);
        let a = Folder::new(ROOT_FOLDER, "A");
        o.admin.save_folder(&a).unwrap();
        o.admin.set_folder_access(&a.id, true, vec![(o.id("weg"), true), (o.id("alt"), true)]).unwrap();
        o.admin.update_user(&o.id("weg"), "weg", Role::Editor, AccountState::Blocked, Required::default()).unwrap();
        assert_eq!(o.admin.pending_rekey(), 0, "ohne Hindernis erneuert der Entzug gleich");
        // Beschädigte Zeile im Ordner: das Neuversiegeln scheitert dauerhaft
        let mut c = Connection::new(&a.id, Protocol::Rdp);
        c.name = "In A".into();
        o.admin.save_connection(&c).unwrap();
        rusqlite::Connection::open(&o.path).unwrap().execute("UPDATE connections SET data = x'00' WHERE id = ?1", [&c.id]).unwrap();
        o.admin.update_user(&o.id("alt"), "alt", Role::Editor, AccountState::Blocked, Required::default()).unwrap();
        assert_eq!(o.admin.pending_rekey(), 1);
        let r = o.admin.rotate_db_key().unwrap();
        assert_eq!(r.pending.len(), 1, "{:?}", r.pending);
        assert!(r.pending[0].starts_with("\"A\": "), "{:?}", r.pending);
        assert_eq!(o.admin.pending_rekey(), 1);
    }
}
