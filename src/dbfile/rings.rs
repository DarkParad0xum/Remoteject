//! Geschützte Ordner: Schlüsselringe lesen, Scope einer Zeile und Schlüsselwahl.
//!
//! Ein Ring ist die Folge der Schlüssel eines
//! geschützten Ordners, neuester zuletzt; jedes Mitglied hat ihn in `group_access`, verpackt an
//! seinen Box-Schlüssel (AAD `ring:{folder_id}:{user_id}`). Eine Zeile liegt unter dem neuesten
//! Schlüssel ihres Scopes, des nächsten geschützten Ordners aufwärts (der Ordner selbst
//! eingeschlossen); ohne geschützten Ordner unter dem Datenbankschlüssel.

use crate::fault::Fault;
use std::cell::Ref;
use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{params, Connection as Sql, OptionalExtension};

use crate::dbfile::crypto::{self, SecretKey};
use crate::dbfile::file::{box_sig_msg, now_string, sql_err, trusted_chain, AccountState, AuditCtx, DbFile, Role};
use crate::dbfile::store::{opens, reseal, rows, Kind, CONNS, CREDS, FOLDERS, PROFILES};
use crate::i18n::{t, tf};
use crate::model::{Connection as Conn, Credential, Folder, SettingProfile};

/// Geschützt werden Ordner bis zu dieser Ebene (Wurzel 0, oberste Ebene 1).
pub const MAX_PROTECT_DEPTH: usize = 3;
/// Obergrenze beim Hochlaufen im Baum, gegen Zyklen in einer präparierten Datei
const MAX_WALK: usize = 256;

/// Schutz eines Ordners und seine Mitglieder (Konto-ID, darf ändern) laut `group_access`.
#[derive(Clone, Debug, PartialEq)]
pub struct FolderAccess {
    pub restricted: bool,
    pub members: Vec<(String, bool)>,
}

/// Was das erste Schützen eines Ordners mit Gruppenanmeldedaten und Gruppeneinstellungen macht,
/// deren Bereich außerhalb liegt: `moved` werden nur darin benutzt und wandern in seinen Bereich,
/// `shared` auch außerhalb, sie bleiben für alle lesbar. IDs in der Reihenfolge des Anlegens,
/// erst Zugangsdaten, dann Einstellungen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProtectPreview {
    pub moved: Vec<String>,
    pub shared: Vec<String>,
}

/// IDs vergleicht Remoteject ohne Groß/Klein (`same_id`), deshalb klein als Schlüssel.
pub(super) fn norm(id: &str) -> String {
    id.to_lowercase()
}

pub(super) fn ring_from(bytes: &[u8]) -> Vec<SecretKey> {
    bytes.chunks(32).filter(|c| c.len() == 32).map(|c| SecretKey(c.try_into().expect("32"))).collect()
}

pub(super) fn ring_bytes(ring: &[SecretKey]) -> Vec<u8> {
    ring.iter().flat_map(|k| k.0).collect()
}

/// Verpackt einen Ring an den Box-Schlüssel eines Kontos (AAD `ring:{folder_id}:{user_id}`).
pub(super) fn wrap_ring(user_pub: &[u8], folder_id: &str, user_id: &str, ring: &[SecretKey]) -> Result<Vec<u8>, Fault> {
    crypto::box_seal(user_pub, &ring_bytes(ring), format!("ring:{folder_id}:{user_id}").as_bytes())
}

pub(super) fn no_access() -> String {
    t("Kein Zugriff auf diesen Ordner.", "No access to this folder.").into()
}

/// Meldung, wenn das Konto im Ordner nur lesen darf; auch die Oberfläche nennt sie so.
pub fn read_only() -> String {
    t("In diesem Ordner darfst du nur lesen.", "You may only read in this folder.").into()
}

pub(super) fn read_only_inside() -> String {
    t(
        "Darin liegen Ordner, in denen du nur lesen darfst. Deshalb lässt er sich nicht löschen.",
        "It contains folders in which you may only read, so it cannot be deleted.",
    )
    .into()
}

pub(super) fn unknown_folder() -> Fault {
    t("Diesen Ordner gibt es nicht.", "This folder does not exist.").into()
}

pub(super) fn hidden_inside() -> String {
    t(
        "Darin liegen Ordner, auf die du keinen Zugriff hast. Deshalb lässt er sich nicht löschen.",
        "It contains folders you have no access to, so it cannot be deleted.",
    )
    .into()
}

/// `set_folder_access` an einem persönlichen Bereich oder einem Ordner darin.
fn not_shareable() -> Fault {
    t(
        "Ein persönlicher Bereich gehört nur seinem Besitzer, Freigaben gibt es dort nicht.",
        "A personal area belongs only to its owner, it cannot be shared.",
    )
    .into()
}

/// Geschützte Ordner entfernt endgültig nur ein Administrator (auch der Server), also legt auch
/// nur er sie in den Papierkorb.
pub(super) fn protected_delete() -> String {
    t("Geschützte Ordner löschen nur Administratoren.", "Only administrators delete protected folders.").into()
}

fn protected_delete_inside() -> Fault {
    t(
        "Darin liegen geschützte Ordner, deshalb können ihn nur Administratoren löschen.",
        "It contains protected folders, so only administrators can delete it.",
    )
    .into()
}

/// Mitglieder eines Ordners (Konto-ID, darf ändern) aus `group_access`.
fn members_of(conn: &Sql, folder_id: &str) -> Result<Vec<(String, bool)>, Fault> {
    let mut st = conn.prepare("SELECT user_id, can_edit FROM group_access WHERE folder_id = ?1 COLLATE NOCASE ORDER BY user_id").map_err(sql_err)?;
    let rows = st.query_map(params![folder_id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0))).map_err(sql_err)?;
    rows.collect::<Result<_, _>>().map_err(sql_err)
}

/// IDs (wie gespeichert) der Zeilen von `table`, deren Spalte `col` einen der Ordner `folders`
/// (klein geschrieben) nennt.
pub(super) fn ids_in(conn: &Sql, table: &str, col: &str, folders: &HashSet<String>) -> Result<Vec<String>, Fault> {
    let mut st = conn.prepare(&format!("SELECT CAST(id AS TEXT), {col} FROM {table} ORDER BY rowid")).map_err(sql_err)?;
    let rows: Vec<(String, Option<String>)> =
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(sql_err)?.collect::<Result<_, _>>().map_err(sql_err)?;
    Ok(rows.into_iter().filter(|(_, f)| f.as_deref().is_some_and(|f| folders.contains(&norm(f)))).map(|(id, _)| id).collect())
}

/// Zeilen, die unter dem Schlüssel eines geschützten Ordners liegen (er selbst und alles in seinem
/// Bereich, auch im Papierkorb): Ordner, Verbindungen, Zugangsdaten, Einstellungen.
pub(super) struct ScopeRows {
    folders: Vec<String>,
    conns: Vec<String>,
    creds: Vec<String>,
    profiles: Vec<String>,
}

impl ScopeRows {
    pub(super) fn of(tx: &Sql, r: &Rings, folder_id: &str) -> Result<ScopeRows, Fault> {
        let set: HashSet<String> = r.scope_members(folder_id).into_iter().collect();
        Ok(ScopeRows {
            folders: set.iter().map(|g| r.stored(g)).collect(),
            conns: ids_in(tx, "connections", "folder_id", &set)?,
            creds: ids_in(tx, "credentials", "scope", &set)?,
            profiles: ids_in(tx, "profiles", "scope", &set)?,
        })
    }

    /// Versiegelt jede Zeile von `from` auf `to` neu (neuer Schlüssel oder anderer Bereich).
    pub(super) fn reseal(&self, tx: &Sql, from: &SecretKey, to: &SecretKey) -> Result<(), Fault> {
        reseal(tx, FOLDERS, &self.folders, from, to, None)?;
        reseal(tx, CONNS, &self.conns, from, to, None)?;
        reseal(tx, CREDS, &self.creds, from, to, None)?;
        reseal(tx, PROFILES, &self.profiles, from, to, None)
    }

    /// Öffnet `key` jede dieser Zeilen? Schreibt nichts.
    pub(super) fn opens_with(&self, tx: &Sql, key: &SecretKey) -> Result<bool, Fault> {
        for (kind, ids) in [(FOLDERS, &self.folders), (CONNS, &self.conns), (CREDS, &self.creds), (PROFILES, &self.profiles)] {
            if !opens(tx, kind, ids, key)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Ordner, deren Schlüssel nach einem Entzug noch erneuert werden müssen (`meta.rekey_pending`).
/// Persönliche Bereiche nie: ihren Ring hat nur der Besitzer, kein Administrator könnte ihn
/// erneuern, und der Entzug lässt sie ohnehin stehen.
fn pending_ids(conn: &Sql) -> Vec<String> {
    let ids: Vec<String> = conn
        .query_row("SELECT value FROM meta WHERE key='rekey_pending'", [], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if ids.is_empty() {
        return ids;
    }
    let areas = area_ids(conn);
    ids.into_iter().filter(|g| !areas.contains(&norm(g))).collect()
}

/// Alle persönlichen Bereiche (Ordner mit `owner`, klein geschrieben). Lesefehler: leer.
fn area_ids(conn: &Sql) -> HashSet<String> {
    area_ids_checked(conn).unwrap_or_default()
}

/// Wie `area_ids`, Lesefehler als Fehler (vor dem Löschen von Freigaben).
fn area_ids_checked(conn: &Sql) -> Result<HashSet<String>, Fault> {
    let mut st = conn.prepare("SELECT id FROM folders WHERE owner IS NOT NULL AND owner <> ''").map_err(sql_err)?;
    let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(sql_err)?;
    rows.map(|id| id.map(|id| norm(&id))).collect::<Result<_, _>>().map_err(sql_err)
}

/// Schreibt `meta.rekey_pending`; leer heißt: Zeile weg.
fn set_pending(tx: &Sql, ids: &[String]) -> Result<(), Fault> {
    if ids.is_empty() {
        tx.execute("DELETE FROM meta WHERE key='rekey_pending'", []).map_err(sql_err)?;
    } else {
        let json = serde_json::to_string(ids).map_err(|e| e.to_string())?;
        tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('rekey_pending', ?1)", params![json]).map_err(sql_err)?;
    }
    Ok(())
}

/// Ein Ordner ist endgültig weg: seine Freigaben und sein Eintrag in `meta.rekey_pending` auch.
/// Schreibt `meta` nur, wenn er dort steht.
pub(super) fn drop_folder_access(tx: &Sql, folder_id: &str) -> Result<(), Fault> {
    tx.execute("DELETE FROM group_access WHERE folder_id = ?1 COLLATE NOCASE", params![folder_id]).map_err(sql_err)?;
    let pending = pending_ids(tx);
    let left: Vec<String> = pending.iter().filter(|p| !p.eq_ignore_ascii_case(folder_id)).cloned().collect();
    if left.len() != pending.len() {
        set_pending(tx, &left)?;
    }
    Ok(())
}

/// Ein Eintrag, der beim ersten Schützen in einen neuen Bereich wandert: Tabelle, ID wie
/// gespeichert, Name fürs Protokoll, bisheriger Scope und neuer Wert der Spalte `scope`.
struct Move {
    kind: Kind,
    id: String,
    name: String,
    from: Option<String>,
    to: String,
}

/// Wo ein Eintrag benutzt wird: im Teilbaum des zu schützenden Ordners, außerhalb, und der erste
/// Ordner darin, der ihn benutzt (zugeordnet oder als Ordner einer Verbindung).
#[derive(Default)]
struct Use {
    inside: bool,
    outside: bool,
    place: Option<String>,
}

fn mark(uses: &mut HashMap<String, Use>, id: &str, inside: bool, place: &str) {
    let u = uses.entry(norm(id)).or_default();
    if inside {
        u.inside = true;
        if u.place.is_none() {
            u.place = Some(place.to_string());
        }
    } else {
        u.outside = true;
    }
}

/// Ringe des angemeldeten Kontos und der Ordnerbaum, wie zuletzt aus der Datei gelesen.
#[derive(Default)]
pub(super) struct Rings {
    /// Ring je geschütztem Ordner, den das Konto öffnen kann
    keys: HashMap<String, Vec<SecretKey>>,
    /// "darf ändern" je Ring
    edit: HashMap<String, bool>,
    /// Ordner: ID wie gespeichert und Elternordner
    folders: HashMap<String, (String, Option<String>)>,
    restricted: HashSet<String>,
    /// Besitzer (Konto-ID) je persönlichem Bereich (`folders.owner`, Klartext)
    owners: HashMap<String, String>,
    /// `PRAGMA data_version` beim Lesen; `None` heißt beim nächsten Zugriff neu lesen
    seen: Option<i64>,
}

impl Rings {
    /// Darf das Konto Zeilen dieses Scopes schreiben? Ohne Scope ja; sonst nur mit Ring und, wer
    /// kein Administrator ist, mit "darf ändern". Die Rolle prüft der Aufrufer.
    pub(super) fn may_edit(&self, scope: &Option<String>, admin: bool) -> Result<(), Fault> {
        let Some(g) = scope else { return Ok(()) };
        let g = norm(g);
        if !self.keys.get(&g).is_some_and(|r| !r.is_empty()) {
            return Err(no_access().into());
        }
        if admin || self.edit.get(&g) == Some(&true) {
            Ok(())
        } else {
            Err(read_only().into())
        }
    }

    /// Ebene eines Ordners: Wurzel 0, oberste Ebene 1. Unbekannte Ordner 0.
    fn depth(&self, folder_id: &str) -> usize {
        let mut d = 0;
        let mut cur = norm(folder_id);
        while d < MAX_WALK {
            match self.folders.get(&cur).and_then(|f| f.1.clone()) {
                Some(p) => {
                    cur = p;
                    d += 1;
                }
                None => break,
            }
        }
        d
    }

    /// ID eines Ordners wie gespeichert.
    pub(super) fn stored(&self, folder_id: &str) -> String {
        self.folders.get(&norm(folder_id)).map(|f| f.0.clone()).unwrap_or_else(|| folder_id.to_string())
    }

    /// Gibt es den Ordner (auch ohne Ring)?
    pub(super) fn exists(&self, folder_id: &str) -> bool {
        self.folders.contains_key(&norm(folder_id))
    }

    /// Ist der Ordner selbst geschützt?
    pub(super) fn is_protected(&self, folder_id: &str) -> bool {
        self.restricted.contains(&norm(folder_id))
    }

    /// Der Ordner und seine Vorfahren bis zur Wurzel (klein geschrieben, nächster zuerst).
    pub(super) fn chain(&self, folder_id: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = Some(norm(folder_id));
        while let Some(c) = cur {
            if out.len() >= MAX_WALK || out.contains(&c) {
                break;
            }
            cur = self.folders.get(&c).and_then(|f| f.1.clone());
            out.push(c);
        }
        out
    }

    /// Liegt unter dem Ordner einer, dessen Schlüssel das Konto nicht hat?
    pub(super) fn hidden_below(&self, folder_id: &str) -> bool {
        self.subtree(folder_id).iter().any(|g| self.ring_missing(&self.scope_of(g)))
    }

    fn ring_missing(&self, scope: &Option<String>) -> bool {
        scope.as_ref().is_some_and(|g| self.ring(g).is_none())
    }

    /// Der Ordner und alle darunter (klein geschrieben), auch gelöschte und geschützte.
    pub(super) fn subtree(&self, folder_id: &str) -> Vec<String> {
        self.collect_below(folder_id, false)
    }

    /// Die Ordner, die mit dem Schlüssel des Scopes `folder_id` liegen: der Ordner und alles darunter
    /// ohne geschützte Unterordner und deren Inhalt (klein geschrieben).
    fn scope_members(&self, folder_id: &str) -> Vec<String> {
        self.collect_below(folder_id, true)
    }

    fn collect_below(&self, folder_id: &str, stop_at_protected: bool) -> Vec<String> {
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        for (id, (_, parent)) in &self.folders {
            if let Some(p) = parent {
                children.entry(p.as_str()).or_default().push(id.as_str());
            }
        }
        let start = norm(folder_id);
        let mut seen: HashSet<String> = HashSet::from([start.clone()]);
        let mut out = vec![start];
        let mut i = 0;
        while i < out.len() {
            for c in children.get(out[i].as_str()).into_iter().flatten() {
                if (stop_at_protected && self.restricted.contains(*c)) || !seen.insert(c.to_string()) {
                    continue;
                }
                out.push(c.to_string());
            }
            i += 1;
        }
        out
    }

    /// Ring eines Ordners, wenn das Konto ihn hat.
    pub(super) fn ring(&self, folder_id: &str) -> Option<Vec<SecretKey>> {
        self.keys.get(&norm(folder_id)).filter(|r| !r.is_empty()).cloned()
    }

    /// Alle Ringe geschützter Ordner, die das Konto hat (Ordner-ID wie gespeichert), ohne
    /// persönliche Bereiche. Diese Ringe gehen an andere Konten (neuer Administrator,
    /// `wrap_held_rings`) oder werden für einen neuen Box-Schlüssel neu verpackt (`rewrap_grants`);
    /// den Ring eines Bereichs verpackt nur sein Besitzer, beim Anlegen und Wiederherstellen.
    fn held(&self) -> Vec<(String, Vec<SecretKey>)> {
        let mut v: Vec<(String, Vec<SecretKey>)> = self
            .keys
            .iter()
            .filter(|(g, r)| self.restricted.contains(*g) && !self.owners.contains_key(*g) && !r.is_empty())
            .map(|(g, r)| (self.stored(g), r.clone()))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// Besitzer eines Ordners, wenn er selbst ein persönlicher Bereich ist.
    pub(super) fn owner(&self, folder_id: &str) -> Option<&String> {
        self.owners.get(&norm(folder_id))
    }

    /// Persönlicher Bereich, in dem der Ordner liegt (er selbst eingeschlossen), ID wie
    /// gespeichert; `None` im Team und für unbekannte Ordner.
    pub(super) fn area_of(&self, folder_id: &str) -> Option<String> {
        self.chain(folder_id).into_iter().find(|g| self.owners.contains_key(g)).map(|g| self.stored(&g))
    }

    /// Ist der Ordner selbst ein persönlicher Bereich (gleich wessen)?
    pub(super) fn is_area(&self, folder_id: &str) -> bool {
        self.owners.contains_key(&norm(folder_id))
    }

    /// Alle persönlichen Bereiche, klein geschrieben wie in `chain`.
    pub(super) fn area_ids(&self) -> HashSet<String> {
        self.owners.keys().cloned().collect()
    }

    /// Persönliche Bereiche des Kontos `user_id` (ID wie gespeichert), auch ohne Ring.
    pub(super) fn areas_of(&self, user_id: &str) -> Vec<String> {
        let mut v: Vec<String> = self.owners.iter().filter(|(_, o)| o.as_str() == user_id).map(|(g, _)| self.stored(g)).collect();
        v.sort();
        v
    }

    /// Ist `scope` ein persönlicher Bereich des Kontos `user_id`? Darin schreibt es mit jeder Rolle.
    pub(super) fn own_area(&self, scope: &Option<String>, user_id: &str) -> bool {
        scope.as_deref().and_then(|s| self.owner(s)).is_some_and(|o| o == user_id)
    }

    /// Ringe der persönlichen Bereiche des Kontos `user_id`, soweit es sie öffnen kann (ID wie
    /// gespeichert).
    pub(super) fn area_rings(&self, user_id: &str) -> Vec<(String, Vec<SecretKey>)> {
        self.areas_of(user_id).into_iter().filter_map(|g| self.ring(&g).map(|r| (g, r))).collect()
    }

    /// Gibt es den Ordner (auch einen, den das Konto nicht sieht)?
    pub(super) fn knows(&self, folder_id: &str) -> bool {
        self.folders.contains_key(&norm(folder_id))
    }

    /// Hat das Konto den Ring dieses Ordners?
    pub(super) fn has_ring(&self, folder_id: &str) -> bool {
        self.ring(folder_id).is_some()
    }

    /// Scope eines Ordners mit dem Elternordner `parent`, auch eines noch nicht gespeicherten.
    pub(super) fn folder_scope(&self, id: &str, parent: Option<&str>) -> Option<String> {
        let k = norm(id);
        if self.restricted.contains(&k) {
            return Some(self.folders.get(&k).map(|f| f.0.clone()).unwrap_or_else(|| id.to_string()));
        }
        parent.and_then(|p| self.scope_of(p))
    }

    /// Nächster geschützter Ordner ab `folder_id` aufwärts; `None`, wenn keiner (oder der Ordner
    /// unbekannt ist).
    pub(super) fn scope_of(&self, folder_id: &str) -> Option<String> {
        let mut cur = norm(folder_id);
        for _ in 0..MAX_WALK {
            let (stored, parent) = self.folders.get(&cur)?;
            if self.restricted.contains(&cur) {
                return Some(stored.clone());
            }
            cur = parent.clone()?;
        }
        None
    }

    /// Neuester Schlüssel eines Scopes und die Kennung fürs Protokoll (`{folder}#{index}`).
    pub(super) fn key(&self, db_key: &SecretKey, scope: &Option<String>) -> Result<(SecretKey, Option<String>), Fault> {
        match scope {
            None => Ok((db_key.clone(), None)),
            Some(g) => {
                let ring = self.keys.get(&norm(g)).filter(|r| !r.is_empty()).ok_or_else(no_access)?;
                Ok((ring[ring.len() - 1].clone(), Some(format!("{g}#{}", ring.len() - 1))))
            }
        }
    }
}

impl DbFile {
    /// Liest den Ordnerbaum (`parent_id`, `restricted`) und die eigenen `group_access`-Zeilen neu
    /// und öffnet sie mit dem eigenen Box-Schlüssel. Was sich nicht öffnen lässt, fehlt still.
    pub fn reload_rings(&self) -> Result<(), Fault> {
        let conn = self.conn();
        let seen: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0)).map_err(sql_err)?;
        let me = self.me().id;
        let mut keys = HashMap::new();
        let mut edit = HashMap::new();
        if let Some(boxkey) = self.boxkey() {
            let mut st = conn.prepare("SELECT folder_id, wrapped, can_edit FROM group_access WHERE user_id=?1").map_err(sql_err)?;
            let rows: Vec<(String, Vec<u8>, i64)> = st
                .query_map(params![me], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(sql_err)?
                .collect::<Result<_, _>>()
                .map_err(sql_err)?;
            for (folder, wrapped, can_edit) in rows {
                let Ok(bytes) = crypto::box_open(&boxkey, &wrapped, format!("ring:{folder}:{me}").as_bytes()) else { continue };
                let ring = ring_from(&bytes);
                if !ring.is_empty() {
                    keys.insert(norm(&folder), ring);
                    edit.insert(norm(&folder), can_edit != 0);
                }
            }
        }
        let mut st = conn.prepare("SELECT id, parent_id, restricted, owner FROM folders").map_err(sql_err)?;
        let rows: Vec<(String, Option<String>, i64, Option<String>)> =
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(sql_err)?.collect::<Result<_, _>>().map_err(sql_err)?;
        let restricted = rows.iter().filter(|r| r.2 != 0).map(|r| norm(&r.0)).collect();
        let owners = rows.iter().filter_map(|r| r.3.as_ref().filter(|o| !o.is_empty()).map(|o| (norm(&r.0), o.clone()))).collect();
        let folders = rows.into_iter().map(|(id, parent, _, _)| (norm(&id), (id, parent.as_deref().map(norm)))).collect();
        *self.rings.borrow_mut() = Rings { keys, edit, folders, restricted, owners, seen: Some(seen) };
        Ok(())
    }

    /// Liest Ringe und Baum neu, wenn sich die Datei seitdem geändert hat (anderes Programm,
    /// übernommener Stand, eigenes Schreiben).
    fn refresh_rings(&self) -> Result<(), Fault> {
        let seen = self.rings.borrow().seen;
        let now: i64 = self.conn().query_row("PRAGMA data_version", [], |r| r.get(0)).map_err(sql_err)?;
        if seen != Some(now) {
            self.reload_rings()?;
        }
        Ok(())
    }

    /// Ringe und Baum zum Lesen. Scheitert das Neulesen, bleibt der alte Stand; der nächste
    /// Zugriff versucht es wieder. Schlimmstenfalls fehlen Zeilen in der Anzeige.
    pub(super) fn rings(&self) -> Ref<'_, Rings> {
        let _ = self.refresh_rings();
        self.rings.borrow()
    }

    /// Ringe und Baum zum Schreiben: lässt sich ein veralteter Stand nicht neu lesen, ein Fehler,
    /// damit nie eine Zeile (oder ihr Protokolltext) unter dem falschen Schlüssel landet.
    pub(super) fn rings_for_write(&self) -> Result<Ref<'_, Rings>, Fault> {
        self.refresh_rings()?;
        Ok(self.rings.borrow())
    }

    /// Eigene Änderungen ändern `data_version` der eigenen Verbindung nicht: beim nächsten
    /// Zugriff neu lesen.
    pub(super) fn rings_dirty(&self) {
        self.rings.borrow_mut().seen = None;
    }
}

/// Rechte und Scopes für Oberfläche und Ordnerschutz.
impl DbFile {
    /// Geschützter Ordner, unter dessen Schlüssel `folder_id` liegt (er selbst eingeschlossen);
    /// `None` heißt Datenbankschlüssel.
    pub fn scope_of(&self, folder_id: &str) -> Option<String> {
        self.rings().scope_of(folder_id)
    }

    /// Neuester Schlüssel eines Scopes und die Kennung fürs Protokoll (`{folder}#{index}`),
    /// ohne Scope der Datenbankschlüssel. Ohne Ring: "Kein Zugriff auf diesen Ordner." Zum
    /// Schreiben gedacht: lassen sich Ringe und Baum nicht neu lesen, ein Fehler.
    // Nur Tests: das Programm wählt den Schlüssel über `Rings::key` unter der Schreibsperre
    #[allow(dead_code)]
    pub fn scope_key(&self, scope: &Option<String>) -> Result<(SecretKey, Option<String>), Fault> {
        self.rings_for_write()?.key(&self.key(), scope)
    }

    /// Ebene eines Ordners: Wurzel 0, oberste Ebene 1. Unbekannte Ordner 0.
    pub fn depth_of(&self, folder_id: &str) -> usize {
        self.rings().depth(folder_id)
    }

    /// Darf das eigene Konto in `folder_id` ändern? Die Rolle muss es erlauben (im eigenen
    /// persönlichen Bereich jede, `role_may_write`) und, im geschützten Bereich, der Ring da sein,
    /// für Nicht-Administratoren mit "darf ändern".
    pub fn can_edit_in(&self, folder_id: &str) -> bool {
        let role = self.me().role;
        let r = self.rings();
        let scope = r.scope_of(folder_id);
        self.role_may_write(&r, std::slice::from_ref(&scope)) && r.may_edit(&scope, role == Role::Admin).is_ok()
    }

    /// Darf das eigene Konto den Ordner in den Papierkorb legen? Nicht, wenn darunter ein Ordner
    /// liegt, dessen Schlüssel es nicht hat: der bliebe sonst an
    /// einem gelöschten Ordner hängen. Ebenso nicht, wenn es in einem Ordner darin (oder im
    /// Ordner selbst) nur lesen darf: das Löschen bliebe sonst halb liegen. Geschützte Ordner,
    /// auch darunter, löschen nur Administratoren.
    pub fn check_delete_folder(&self, folder_id: &str) -> Result<(), Fault> {
        let role = self.me().role;
        let r = self.rings_for_write()?;
        let sub = r.subtree(folder_id);
        // Leser nur, wenn alles darunter im eigenen persönlichen Bereich liegt
        let scopes: Vec<Option<String>> = sub.iter().map(|g| r.scope_of(g)).collect();
        if !self.role_may_write(&r, &scopes) {
            return Err(read_only().into());
        }
        if r.hidden_below(folder_id) {
            return Err(hidden_inside().into());
        }
        let admin = role == Role::Admin;
        if r.may_edit(&r.scope_of(folder_id), admin).is_err() {
            return Err(read_only().into());
        }
        // Der persönliche Bereich selbst bleibt, Unterordner darin nicht
        if r.is_area(folder_id) {
            return Err(crate::dbfile::personal::area_fixed().into());
        }
        if sub.iter().any(|g| r.may_edit(&r.scope_of(g), admin).is_err()) {
            return Err(read_only_inside().into());
        }
        if !admin && r.is_protected(folder_id) {
            return Err(protected_delete().into());
        }
        if !admin && sub.iter().any(|g| r.is_protected(g)) {
            return Err(protected_delete_inside());
        }
        Ok(())
    }

    /// Schutz und Mitglieder eines Ordners; `None` für einen unbekannten Ordner oder bei einem
    /// Lesefehler. Prüft keine Rechte: die Mitglieder kommen auch für Ordner, deren Ring das Konto
    /// nicht hat. Wer sie anzeigt, prüft die Rolle selbst (Freigaben verwalten nur Administratoren).
    pub fn folder_access(&self, folder_id: &str) -> Option<FolderAccess> {
        let restricted = {
            let r = self.rings();
            let k = norm(folder_id);
            if !r.folders.contains_key(&k) {
                return None;
            }
            r.restricted.contains(&k)
        };
        let mut st = self.conn().prepare("SELECT user_id, can_edit FROM group_access WHERE folder_id=?1 COLLATE NOCASE ORDER BY user_id").ok()?;
        let members = st.query_map(params![folder_id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0))).ok()?.collect::<Result<_, _>>().ok()?;
        Some(FolderAccess { restricted, members })
    }
}

impl DbFile {
    /// Öffentliche Box-Schlüssel der Konten, nur wenn vom neuesten Signierschlüssel des Kontos
    /// signiert. Unsignierte oder untergeschobene gelten als fehlend (`None`): an sie geht kein
    /// Ring, bis sich die Person mit der aktuellen Version anmeldet. Lesefehler: leer.
    pub fn box_pubs(&self) -> HashMap<String, Option<Vec<u8>>> {
        self.box_pubs_checked().unwrap_or_default()
    }

    /// Wie `box_pubs`, Lesefehler als Fehler (vor dem Verpacken von Ringen).
    pub(super) fn box_pubs_checked(&self) -> Result<HashMap<String, Option<Vec<u8>>>, Fault> {
        let (_, latest, _) = trusted_chain(self.conn())?;
        let mut st = self.conn().prepare("SELECT id, box_pub, box_sig FROM users").map_err(sql_err)?;
        let rows: Vec<(String, Option<Vec<u8>>, Option<Vec<u8>>)> =
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(sql_err)?.collect::<Result<_, _>>().map_err(sql_err)?;
        Ok(rows
            .into_iter()
            .map(|(id, pk, sig)| {
                let ok = match (&pk, &sig, latest.get(&id)) {
                    (Some(pk), Some(sig), Some(vk)) => crypto::verify(vk, &box_sig_msg(&id, pk), sig),
                    _ => false,
                };
                (id, if ok { pk } else { None })
            })
            .collect())
    }

    /// Ringe aller geschützten Ordner, die das eigene Konto hat (Ordner-ID wie gespeichert), zum
    /// Weitergeben an ein anderes Konto oder zum Neuverpacken für den eigenen neuen Box-Schlüssel.
    pub(super) fn held_rings(&self) -> Result<Vec<(String, Vec<SecretKey>)>, Fault> {
        Ok(self.rings_for_write()?.held())
    }
}

/// Ordner schützen, Freigaben ändern, entziehen und Schlüssel erneuern (nur Administratoren).
impl DbFile {
    /// Was das erste Schützen von `folder_id` mit Gruppenanmeldedaten und Gruppeneinstellungen
    /// außerhalb seines Bereichs macht (für den Dialog). Lesefehler: leer.
    pub fn protect_preview(&self, folder_id: &str) -> ProtectPreview {
        self.plan_moves(self.conn(), folder_id).map(|(p, _)| p).unwrap_or_default()
    }

    /// Wie `protect_preview`, dazu was wandert: die Gruppeneinträge aus `moved` in den Bereich des
    /// Ordners, eigene Zugangsdaten und Einstellungen, die noch außerhalb liegen und nur im
    /// Teilbaum benutzt werden, in den ersten Ordner darin, der sie benutzt (der Ordner ihrer
    /// Verbindung oder dem sie zugeordnet sind). Nur lesbare Zeilen.
    fn plan_moves(&self, conn: &Sql, folder_id: &str) -> Result<(ProtectPreview, Vec<Move>), Fault> {
        let folders = rows::<Folder>(conn, self, FOLDERS)?;
        let conns = rows::<Conn>(conn, self, CONNS)?;
        let creds = rows::<Credential>(conn, self, CREDS)?;
        let profiles = rows::<SettingProfile>(conn, self, PROFILES)?;
        let (fid, inside) = {
            let r = self.rings_for_write()?;
            if !r.folders.contains_key(&norm(folder_id)) {
                return Err(unknown_folder().into());
            }
            (r.stored(folder_id), r.subtree(folder_id).into_iter().collect::<HashSet<String>>())
        };
        let (mut cred_use, mut prof_use) = (HashMap::new(), HashMap::new());
        for f in &folders {
            let inn = inside.contains(&norm(&f.key));
            for id in &f.val.credentials {
                mark(&mut cred_use, id, inn, &f.key);
            }
            for id in &f.val.settings {
                mark(&mut prof_use, id, inn, &f.key);
            }
        }
        for c in &conns {
            let folder = c.anchor.as_deref().unwrap_or_default();
            let inn = inside.contains(&norm(folder));
            if let Some(id) = &c.val.credential {
                mark(&mut cred_use, id, inn, folder);
            }
            if let Some(id) = &c.val.setting {
                mark(&mut prof_use, id, inn, folder);
            }
        }
        // Tabelle, Nutzung, ID, Wert der Spalte `scope`, Scope, Gruppeneintrag, Name
        let entries = creds
            .into_iter()
            .map(|r| (CREDS, &cred_use, r.key, r.anchor, r.scope, r.val.is_group, r.val.name))
            .chain(profiles.into_iter().map(|r| (PROFILES, &prof_use, r.key, r.anchor, r.scope, r.val.is_group, r.val.name)));
        let mut preview = ProtectPreview::default();
        let mut moves = Vec::new();
        for (kind, uses, id, anchor, scope, is_group, name) in entries {
            if anchor.as_deref().is_some_and(|a| inside.contains(&norm(a))) {
                continue;
            }
            let Some(u) = uses.get(&norm(&id)).filter(|u| u.inside) else { continue };
            match (is_group, u.outside) {
                (true, true) => preview.shared.push(id),
                (true, false) => {
                    preview.moved.push(id.clone());
                    moves.push(Move { kind, id, name, from: scope, to: fid.clone() });
                }
                (false, false) => {
                    if let Some(folder) = &u.place {
                        moves.push(Move { kind, id, name, from: scope, to: folder.clone() });
                    }
                }
                // Eigene Zeilen, die auch außen benutzt werden, bleiben, wo sie sind
                (false, true) => {}
            }
        }
        Ok((preview, moves))
    }

    /// Schützt einen Ordner (bis zur 3. Ebene) für `members` (Konto-ID, darf ändern) oder gibt ihn
    /// mit `restricted = false` wieder für alle frei. Administratoren sind immer Mitglied mit
    /// "darf ändern", Leser nie mit. Beim ersten Schützen und bei jedem Entzug ein neuer Schlüssel,
    /// der Ordner und alles in seinem Bereich wird damit neu versiegelt; beim ersten Schützen
    /// wandern Einträge aus `protect_preview` mit. Alles in einer Transaktion mit einem
    /// Protokolleintrag zum Ordner. Persönliche Bereiche (auch Ordner darin) nie.
    pub fn set_folder_access(&self, folder_id: &str, restricted: bool, members: Vec<(String, bool)>) -> Result<(), Fault> {
        self.set_access(folder_id, restricted, Some(members), false)
    }

    /// `members` `None`: die Mitglieder laut Datei, gelesen unter der Schreibsperre. `force`:
    /// neuer Schlüssel auch ohne Entzug (nach einem Entzug in Stufe 1).
    fn set_access(&self, folder_id: &str, restricted: bool, members: Option<Vec<(String, bool)>>, force: bool) -> Result<(), Fault> {
        // Vor der Rolle: auch wer kein Administrator ist, erfährt den eigentlichen Grund
        if self.rings_for_write()?.area_of(folder_id).is_some() {
            return Err(not_shareable());
        }
        self.require_admin()?;
        self.write(|tx, ctx| self.set_access_in(tx, ctx, folder_id, restricted, members, force))
    }

    fn set_access_in(
        &self,
        tx: &Sql,
        ctx: &AuditCtx,
        folder_id: &str,
        restricted: bool,
        members: Option<Vec<(String, bool)>>,
        force: bool,
    ) -> Result<(), Fault> {
        // Persönliche Bereiche und Ordner darin: nur der Besitzer hat den Ring, auch kein
        // Administrator; Freigaben würden ihn an andere verpacken
        if self.rings_for_write()?.area_of(folder_id).is_some() {
            return Err(not_shareable());
        }
        let me = self.me();
        let users = self.users_checked()?;
        let pubs = self.box_pubs_checked()?;
        let folders = rows::<Folder>(tx, self, FOLDERS)?;
        let deleted: HashSet<String> = folders.iter().filter(|r| r.val.deleted).map(|r| norm(&r.key)).collect();
        let names: HashMap<String, String> = folders.into_iter().map(|r| (norm(&r.key), r.val.name)).collect();
        let was = self.rings_for_write()?.restricted.contains(&norm(folder_id));
        let plan = if restricted && !was { self.plan_moves(tx, folder_id)?.1 } else { Vec::new() };
        let members = match members {
            Some(m) => m,
            None => members_of(tx, folder_id)?,
        };
        let r = self.rings_for_write()?;
        let k = norm(folder_id);
        let Some((fid, parent)) = r.folders.get(&k).cloned() else { return Err(unknown_folder().into()) };
        let depth = r.depth(&k);
        if depth == 0 || depth > MAX_PROTECT_DEPTH {
            return Err(t("Geschützte Ordner gibt es bis zur 3. Ebene.", "Protected folders exist down to level 3.").into());
        }
        // Übergeordneter Bereich, falls der Ordner in einem geschützten liegt
        let outer = parent.as_deref().and_then(|p| r.scope_of(p));
        let uname = |id: &str| users.iter().find(|u| u.id == id).map(|u| u.username.clone()).unwrap_or_else(|| id.to_string());
        let fname = |g: &str| names.get(&norm(g)).cloned().unwrap_or_else(|| g.to_string());
        let is_admin = |id: &str| users.iter().any(|u| u.id == id && u.role == Role::Admin);
        // Nur aktive und pausierte Konten; Administratoren (laut Datei, also auch das eigene Konto) immer mit
        // "darf ändern", Leser nie
        let mut want: BTreeMap<String, bool> = BTreeMap::new();
        for (id, edit) in members {
            if let Some(u) = users.iter().find(|u| u.id.eq_ignore_ascii_case(&id) && u.state != AccountState::Blocked) {
                want.insert(u.id.clone(), edit && u.role.can_edit());
            }
        }
        for u in users.iter().filter(|u| u.role == Role::Admin && u.state != AccountState::Blocked) {
            want.insert(u.id.clone(), true);
        }
        // Wer in einen geschützten Unterordner darf, muss in den geschützten Ordner darüber dürfen
        if let (true, Some(o)) = (restricted, &outer) {
            let allowed: HashSet<String> = members_of(tx, o)?.into_iter().map(|m| m.0).collect();
            let mut outside: Vec<String> = want.keys().filter(|id| !is_admin(id) && !allowed.contains(*id)).map(|id| uname(id)).collect();
            if !outside.is_empty() {
                outside.sort();
                return Err(tf(
                    "Kein Zugriff auf den übergeordneten Ordner \"{}\": {}. Bitte dort zuerst freigeben.",
                    "No access to the parent folder \"{}\": {}. Please grant access there first.",
                    &[&fname(o), &outside.join(", ")],
                ).into());
            }
        }
        // Geschützte Unterordner: deren Mitglieder müssen hier bleiben
        let inner: Vec<String> = r.subtree(&k).into_iter().filter(|g| *g != k && r.restricted.contains(g)).map(|g| r.stored(&g)).collect();
        // Einen gelöschten zeigt der Baum nicht, dort ließe sich der Zugriff nicht ändern
        let trash_hint = |ids: &[String]| {
            if !ids.iter().any(|g| deleted.contains(&norm(g))) {
                return "";
            }
            t(
                " Gelöschte Ordner dafür unter Bearbeiten > Einträge wiederherstellen zurückholen oder mit Optionen > Datenbank-Einstellungen > Papierkorb endgültig entfernen.",
                " To do that, bring back deleted folders under Edit > Restore entries or remove them permanently with Options > Database settings > Recycle bin.",
            )
        };
        let iname = |g: &str| if deleted.contains(&norm(g)) { format!("{} ({})", fname(g), t("gelöscht", "deleted")) } else { fname(g) };
        if !restricted && !inner.is_empty() {
            let list: Vec<String> = inner.iter().map(|g| iname(g)).collect();
            return Err((tf(
                "Darin liegen geschützte Unterordner ({}). Bitte deren Zugriff zuerst auf \"Alle\" stellen.",
                "It contains protected subfolders ({}). Please set their access to \"All\" first.",
                &[&list.join(", ")],
            ) + trash_hint(&inner)).into());
        }
        for g in &inner {
            for (m, _) in members_of(tx, g)? {
                if !is_admin(&m) && !want.contains_key(&m) {
                    return Err((tf(
                        "{} hat Zugriff auf den geschützten Unterordner \"{}\". Bitte dort zuerst entfernen.",
                        "{} has access to the protected subfolder \"{}\". Please remove the access there first.",
                        &[&uname(&m), &iname(g)],
                    ) + trash_hint(std::slice::from_ref(g))).into());
                }
            }
        }
        // Der Superadmin bleibt in geschützten Ordnern. Als aktiver Administrator steht er ohnehin
        // in `want`; fehlt er, stimmt seine Zeile nicht (am Programm vorbei geändert), und seine
        // Freigabe fiele weg. Schutz aufheben nimmt sie mit, das bleibt erlaubt
        if restricted && was {
            if let Some(sa) = crate::dbfile::superadmin::protected_superadmin_in(tx)? {
                let kept = want.keys().any(|id| id.eq_ignore_ascii_case(&sa));
                if !kept && !sa.eq_ignore_ascii_case(&me.id) && members_of(tx, folder_id)?.iter().any(|m| m.0.eq_ignore_ascii_case(&sa)) {
                    return Err(crate::dbfile::superadmin::superadmin_in_folders().into());
                }
            }
        }
        if !restricted && !was {
            return Ok(());
        }
        let outer_key = r.key(&self.key(), &outer)?;
        // Alles, was mit dem Schlüssel dieses Bereichs liegt, auch im Papierkorb
        let scope_set: HashSet<String> = r.scope_members(&k).into_iter().collect();
        let in_scope = ScopeRows::of(tx, &r, &k)?;
        let name = fname(&fid);
        let reseal_all = |from: &SecretKey, to: &SecretKey| in_scope.reseal(tx, from, to);
        let drop_pending = || -> Result<(), Fault> {
            let pending = pending_ids(tx);
            if pending.iter().any(|p| p.eq_ignore_ascii_case(&fid)) {
                let left: Vec<String> = pending.into_iter().filter(|p| !p.eq_ignore_ascii_case(&fid)).collect();
                set_pending(tx, &left)?;
            }
            Ok(())
        };
        if !restricted {
            let from_key = r.ring(&k).and_then(|ring| ring.last().cloned()).ok_or_else(no_access)?;
            let (to_key, to_label) = outer_key;
            drop(r);
            reseal_all(&from_key, &to_key)?;
            tx.execute("DELETE FROM group_access WHERE folder_id = ?1 COLLATE NOCASE", params![fid]).map_err(sql_err)?;
            tx.execute("UPDATE folders SET restricted = 0 WHERE id = ?1", params![fid]).map_err(sql_err)?;
            drop_pending()?;
            return ctx.audit_in(tx, &to_key, to_label.as_deref(), "Ordner für alle freigegeben", "Ordner", &fid, &name);
        }
        let mut missing: Vec<String> = want.keys().filter(|id| pubs.get(*id).cloned().flatten().is_none()).map(|id| uname(id)).collect();
        if !missing.is_empty() {
            missing.sort();
            return Err(tf(
                "Diese Konten müssen sich erst einmal mit der aktuellen Version anmelden: {}",
                "These accounts must sign in once with the current version first: {}",
                &[&missing.join(", ")],
            ).into());
        }
        let old: HashSet<String> = if was { members_of(tx, &fid)?.into_iter().map(|m| m.0).collect() } else { HashSet::new() };
        let mut removed: Vec<String> = old.iter().filter(|m| !want.contains_key(*m)).map(|m| uname(m)).collect();
        removed.sort();
        let mut ring = if was { r.ring(&k).ok_or_else(no_access)? } else { Vec::new() };
        let from_key = ring.last().cloned().unwrap_or_else(|| outer_key.0.clone());
        // Neuer Schlüssel beim ersten Schützen, bei jedem Entzug, auf Verlangen und solange der
        // Ordner nach einem Entzug vorgemerkt ist (sonst bekäme ein neues Mitglied den Schlüssel,
        // den das entzogene Konto kennt); der Ring wächst, ältere Protokolltexte bleiben so für
        // Mitglieder lesbar
        let pending = was && pending_ids(tx).iter().any(|p| p.eq_ignore_ascii_case(&fid));
        let rekey = !was || !removed.is_empty() || force || pending;
        if rekey {
            ring.push(SecretKey::random());
        }
        let to_key = ring.last().cloned().expect("Ring");
        let label = format!("{fid}#{}", ring.len() - 1);
        // Was mitwandert: vom Schlüssel seines bisherigen Bereichs auf den des neuen
        let mut moves = Vec::new();
        for m in plan {
            let from = r.key(&self.key(), &m.from)?.0;
            let to = if scope_set.contains(&norm(&m.to)) { to_key.clone() } else { r.key(&self.key(), &r.scope_of(&m.to))?.0 };
            moves.push((m, from, to));
        }
        drop(r);
        let mut grants = Vec::new();
        for (uid, edit) in &want {
            let pk = pubs.get(uid).cloned().flatten().ok_or_else(no_access)?;
            grants.push((uid.clone(), *edit, wrap_ring(&pk, &fid, uid, &ring)?));
        }
        let shown: Vec<String> = want.iter().map(|(id, edit)| format!("{}{}", uname(id), if *edit { "" } else { " (lesen)" })).collect();
        let mut details = format!("{name}: Zugriff nur für {}", shown.join(", "));
        if !removed.is_empty() {
            details += &format!("; entzogen: {} (Schlüssel erneuert)", removed.join(", "));
        } else if was && rekey {
            details += "; Schlüssel erneuert";
        }
        if !moves.is_empty() {
            let moved: Vec<&str> = moves.iter().map(|(m, _, _)| m.name.as_str()).collect();
            details += &format!("; in den Ordner verschoben: {}", moved.join(", "));
        }
        let action = if was { "Zugriff geändert" } else { "Ordner geschützt" };
        if rekey {
            reseal_all(&from_key, &to_key)?;
        }
        for (m, from, to) in &moves {
            reseal(tx, m.kind, std::slice::from_ref(&m.id), from, to, Some(&m.to))?;
        }
        tx.execute("DELETE FROM group_access WHERE folder_id = ?1 COLLATE NOCASE", params![fid]).map_err(sql_err)?;
        let now = now_string();
        for (uid, edit, wrapped) in &grants {
            tx.execute(
                "INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![fid, uid, wrapped, *edit as i64, me.id, now],
            )
            .map_err(sql_err)?;
        }
        tx.execute("UPDATE folders SET restricted = 1 WHERE id = ?1", params![fid]).map_err(sql_err)?;
        if rekey {
            drop_pending()?;
        }
        ctx.audit_in(tx, &to_key, Some(&label), action, "Ordner", &fid, &details)
    }

    /// Nimmt die Konten `ids` aus allen geschützten Ordnern (gesperrt, herabgestuft) und erneuert
    /// deren Schlüssel; ihre persönlichen Bereiche bleiben samt Zeile in `group_access`. Zwei
    /// Stufen: erst die Freigaben löschen und die Ordner in `meta.rekey_pending`
    /// vormerken (eine Transaktion, damit ist das Konto am Server sofort draußen), dann die
    /// Schlüssel erneuern, soweit es geht (`retry_pending_rekey`). Was nicht geht (ein Mitglied hat
    /// noch keinen signierten Box-Schlüssel), bleibt vorgemerkt; die Gründe dafür kommen zurück (je
    /// Ordner einer, fürs Logbuch).
    pub fn revoke_users(&self, ids: &[String]) -> Result<Vec<String>, Fault> {
        self.require_admin()?;
        let gone: HashSet<String> = ids.iter().map(|i| norm(i)).collect();
        if gone.is_empty() {
            return Ok(Vec::new());
        }
        let me = self.me();
        self.write(|tx, ctx| {
            let all: Vec<(String, String)> = {
                let mut st = tx.prepare("SELECT folder_id, user_id FROM group_access").map_err(sql_err)?;
                let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(sql_err)?;
                rows.collect::<Result<_, _>>().map_err(sql_err)?
            };
            // Persönliche Bereiche bleiben ihrem Besitzer, auch gesperrt oder herabgestuft
            let areas = area_ids_checked(tx)?;
            let hits: Vec<(String, String)> = all.into_iter().filter(|(g, u)| gone.contains(&norm(u)) && !areas.contains(&norm(g))).collect();
            if hits.is_empty() {
                return Ok(());
            }
            let mut pending = pending_ids(tx);
            for (g, _) in &hits {
                if !pending.iter().any(|p| p.eq_ignore_ascii_case(g)) {
                    pending.push(g.clone());
                }
            }
            pending.sort();
            for (g, u) in &hits {
                tx.execute("DELETE FROM group_access WHERE folder_id = ?1 AND user_id = ?2", params![g, u]).map_err(sql_err)?;
            }
            set_pending(tx, &pending)?;
            let mut who: Vec<String> = {
                let mut st = tx.prepare("SELECT id, username FROM users").map_err(sql_err)?;
                let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(sql_err)?;
                rows.filter_map(Result::ok).filter(|(id, _)| hits.iter().any(|h| h.1 == *id)).map(|(_, name)| name).collect()
            };
            who.sort();
            let details = format!("{} Freigaben in geschützten Ordnern (gesperrt oder herabgestuft): {}", hits.len(), who.join(", "));
            ctx.audit(tx, "Freigaben entzogen", "Datenbank", &me.id, &details)
        })?;
        if self.pending_rekey() == 0 {
            return Ok(Vec::new());
        }
        // Stufe 2; was scheitert, bleibt vorgemerkt
        Ok(match self.retry_pending_rekey() {
            Ok((_, reasons)) => reasons,
            Err(err) => vec![err.text],
        })
    }

    /// Erneuert die vorgemerkten Ordnerschlüssel, soweit es jetzt geht, innerste Ordner zuerst
    /// (ein Ordner gibt Mitglieder nur ab, wenn sie in keinem geschützten Unterordner mehr stehen).
    /// Jeder gelungene Ordner verlässt die Liste in seiner eigenen Transaktion; was nicht geht,
    /// bleibt. Geht nichts, wird nichts geschrieben. Liefert die Zahl der noch offenen und je
    /// gescheitertem Ordner den Grund (`"Name": Meldung`), für Logbuch und Benutzerdialog.
    pub fn retry_pending_rekey(&self) -> Result<(usize, Vec<String>), Fault> {
        self.require_admin()?;
        let mut pending = pending_ids(self.conn());
        if pending.is_empty() {
            return Ok((0, Vec::new()));
        }
        {
            let r = self.rings_for_write()?;
            pending.sort_by_key(|g| std::cmp::Reverse(r.depth(g)));
        }
        let mut stale = Vec::new();
        let mut reasons = Vec::new();
        for g in &pending {
            let (exists, protected) = {
                let r = self.rings_for_write()?;
                (r.folders.contains_key(&norm(g)), r.restricted.contains(&norm(g)))
            };
            // Gelöschte oder inzwischen freigegebene Ordner brauchen keinen neuen Schlüssel mehr
            if !exists || !protected {
                stale.push(g.clone());
                continue;
            }
            if let Err(err) = self.set_access(g, true, None, true) {
                reasons.push(format!("\"{}\": {err}", self.folder_name(g)));
            }
        }
        if !stale.is_empty() {
            let me = self.me();
            self.write(|tx, ctx| {
                let left: Vec<String> = pending_ids(tx).into_iter().filter(|p| !stale.iter().any(|s| s.eq_ignore_ascii_case(p))).collect();
                set_pending(tx, &left)?;
                ctx.audit(tx, "Schlüsselerneuerung entfällt", "Datenbank", &me.id, &format!("{} Ordner gelöscht oder nicht mehr geschützt", stale.len()))
            })?;
        }
        Ok((self.pending_rekey(), reasons))
    }

    /// Name eines Ordners, soweit lesbar, sonst seine ID.
    fn folder_name(&self, folder_id: &str) -> String {
        rows::<Folder>(self.conn(), self, FOLDERS)
            .ok()
            .and_then(|v| v.into_iter().find(|r| norm(&r.key) == norm(folder_id)).map(|r| r.val.name))
            .unwrap_or_else(|| folder_id.to_string())
    }

    /// Fingerabdruck dessen, wovon das Erneuern vorgemerkter Ordnerschlüssel abhängt: Liste der
    /// Ordner, Konten (Rolle, Status, Box-Schlüssel), Freigaben und Baum. Bleibt er gleich, scheitert
    /// ein neuer Versuch wieder (`RemoteStore::catch_up_rekey`). Lesefehler: leer.
    pub fn rekey_state(&self) -> Vec<u8> {
        let conn = self.conn();
        let dump = |sql: &str| -> Option<Vec<u8>> {
            let mut st = conn.prepare(sql).ok()?;
            let n = st.column_count();
            let mut rows = st.query([]).ok()?;
            let mut out = Vec::new();
            while let Some(r) = rows.next().ok()? {
                for i in 0..n {
                    let v: rusqlite::types::Value = r.get(i).ok()?;
                    out.extend(format!("{v:?}|").into_bytes());
                }
                out.push(b'\n');
            }
            Some(out)
        };
        let parts = [
            dump("SELECT value FROM meta WHERE key = 'rekey_pending'"),
            dump("SELECT id, role, active, box_pub, box_sig FROM users ORDER BY id"),
            dump("SELECT folder_id, user_id, can_edit, wrapped FROM group_access ORDER BY folder_id, user_id"),
            dump("SELECT id, parent_id, restricted FROM folders ORDER BY id"),
        ];
        let Some(parts) = parts.into_iter().collect::<Option<Vec<_>>>() else { return Vec::new() };
        crypto::sha256(&parts.iter().map(Vec::as_slice).collect::<Vec<_>>())
    }

    /// Zahl der Ordner, deren Schlüssel nach einem Entzug noch erneuert werden muss.
    pub fn pending_rekey(&self) -> usize {
        pending_ids(self.conn()).len()
    }

    /// Ließe sich mindestens ein vorgemerkter Ordner jetzt neu verschlüsseln (eigenes Konto
    /// Administrator mit dem Ring des Ordners, alle aktiven Administratoren und alle Mitglieder des
    /// Ordners mit signiertem Box-Schlüssel) oder aus der Liste nehmen (gelöscht, nicht mehr
    /// geschützt)?
    pub fn pending_rekey_ready(&self) -> bool {
        if self.me().role != Role::Admin {
            return false;
        }
        let pending = pending_ids(self.conn());
        if pending.is_empty() {
            return false;
        }
        let (Ok(pubs), Ok(users)) = (self.box_pubs_checked(), self.users_checked()) else { return false };
        let signed = |id: &str| pubs.get(id).is_some_and(|k| k.is_some());
        let r = self.rings();
        let stale = |g: &str| !r.restricted.contains(&norm(g));
        let can = |g: &str| r.ring(g).is_some() && members_of(self.conn(), g).is_ok_and(|m| m.iter().all(|(u, _)| signed(u)));
        pending.iter().any(|g| stale(g))
            || (users.iter().filter(|u| u.state != AccountState::Blocked && u.role == Role::Admin).all(|u| signed(&u.id)) && pending.iter().any(|g| can(g)))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::dbfile::crypto::KdfParams;
    use crate::dbfile::file::tests::tmp_file;
    use crate::dbfile::file::{Login, Required};
    use crate::dbfile::local::LocalState;
    use crate::dbfile::store::FileStore;
    use crate::model::*;
    use crate::store::{FileOps, Store};

    pub(crate) const START: &str = "start-pw-123";

    pub(crate) fn login(pw: &str) -> Login {
        Login { password: pw.into(), ..Default::default() }
    }

    /// Datei mit Administrator `admin` und den Bearbeitern `mit` und `ohne`, jedes Konto angemeldet.
    struct Team {
        admin: FileStore,
        mit: FileStore,
        ohne: FileStore,
        path: PathBuf,
    }

    impl Team {
        fn id(&self, s: &FileStore) -> String {
            s.db().me().id
        }
    }

    fn team() -> Team {
        let p = tmp_file();
        let f = DbFile::create(&p, "IT", "admin", "Admin", &login("pw"), KdfParams::minimum()).unwrap();
        for name in ["mit", "ohne"] {
            f.add_user(name, name, Role::Editor, Required::default(), START).unwrap();
        }
        let open = |name: &str| FileStore::new(DbFile::open(&p, name, &login(START)).unwrap().0, LocalState::open_memory());
        let (mit, ohne) = (open("mit"), open("ohne"));
        Team { admin: FileStore::new(f, LocalState::open_memory()), mit, ohne, path: p }
    }

    /// Wurzel > A (geschützt für `members`) > B; liefert A, B und den Ringschlüssel.
    fn tree(t: &Team, members: &[(String, bool)]) -> (Folder, Folder, SecretKey) {
        let a = Folder::new(ROOT_FOLDER, "A");
        t.admin.save_folder(&a).unwrap();
        t.admin.set_folder_access(&a.id, true, members.to_vec()).unwrap();
        let ring = t.admin.db().scope_key(&Some(a.id.clone())).unwrap().0;
        let b = Folder::new(&a.id, "B");
        t.admin.save_folder(&b).unwrap();
        (a, b, ring)
    }

    fn raw(p: &PathBuf, sql: &str, id: &str) -> (Vec<u8>, i64) {
        rusqlite::Connection::open(p).unwrap().query_row(sql, [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    }

    /// Ein geschützter Unterordner, der gelöscht ist, hält den Schutz des oberen weiter fest. Die
    /// Meldung sagt, dass er im Baum fehlt und wo er zurückkommt.
    #[test]
    fn deleted_protected_subfolder_is_named() {
        let t = team();
        let (admin, mit) = (t.id(&t.admin), t.id(&t.mit));
        let (a, mut b, _) = tree(&t, &[(admin.clone(), true), (mit.clone(), true)]);
        t.admin.set_folder_access(&b.id, true, vec![(admin, true), (mit, true)]).unwrap();
        let hint = |e: String| e.contains("Einträge wiederherstellen") || e.contains("Restore entries");
        assert!(!hint(t.admin.set_folder_access(&a.id, false, vec![]).unwrap_err().text), "nicht gelöscht: kein Hinweis");
        b.deleted = true;
        t.admin.save_folder(&b).unwrap();
        for (restricted, what) in [(false, "Schutz aufheben"), (true, "Mitglied entfernen")] {
            let e = t.admin.set_folder_access(&a.id, restricted, vec![]).unwrap_err();
            assert!(hint(e.text.clone()) && e.contains("B"), "{what}: {e}");
        }
    }

    #[test]
    fn scope_of_walks_up_to_protected() {
        let t = team();
        let admin = t.id(&t.admin);
        let (a, b, _) = tree(&t, &[(admin.clone(), true)]);
        let c = Connection::new(&b.id, Protocol::Rdp);
        t.admin.save_connection(&c).unwrap();
        let f = t.admin.db();
        assert_eq!(f.scope_of(&b.id), Some(a.id.clone()));
        assert_eq!(f.scope_of(&b.id.to_lowercase()), Some(a.id.clone()), "IDs ohne Groß/Klein");
        assert_eq!(f.scope_of(&a.id), Some(a.id.clone()));
        assert_eq!(f.scope_of(ROOT_FOLDER), None);
        assert_eq!(f.scope_key(&Some(a.id.clone())).unwrap().1, Some(format!("{}#0", a.id)));
        let (key, label) = f.scope_key(&None).unwrap();
        assert_eq!((key.0, label), (f.key().0, None));
        assert_eq!((f.depth_of(ROOT_FOLDER), f.depth_of(&a.id), f.depth_of(&b.id)), (0, 1, 2));
        // Der Baum ist Klartext: auch ohne Ring ist der Scope bekannt, nur der Schlüssel fehlt
        let g = t.ohne.db();
        assert_eq!(g.scope_of(&b.id), Some(a.id.clone()));
        assert_eq!(g.scope_key(&Some(a.id.clone())).err().as_deref(), Some(no_access().as_str()));
        assert!(f.can_edit_in(&b.id) && g.can_edit_in(ROOT_FOLDER) && !g.can_edit_in(&b.id));
        assert_eq!(t.ohne.folder_access(&a.id), Some(FolderAccess { restricted: true, members: vec![(admin, true)] }));
        assert_eq!(t.ohne.folder_access(&b.id), Some(FolderAccess { restricted: false, members: vec![] }));
        assert_eq!(t.ohne.folder_access("gibt-es-nicht"), None);
        assert!(f.box_pubs().values().all(|k| k.is_some()));
        assert!(t.admin.users().iter().all(|u| u.box_ok));
    }

    #[test]
    fn rows_without_ring_are_invisible() {
        let t = team();
        let (admin, mit) = (t.id(&t.admin), t.id(&t.mit));
        let (a, b, _) = tree(&t, &[(admin, true), (mit, false)]);
        let c = Connection::new(&b.id, Protocol::Rdp);
        t.admin.save_connection(&c).unwrap();
        let mut cr = Credential::new(Protocol::Rdp, true);
        cr.scope = a.id.clone();
        t.admin.save_credential(&cr).unwrap();
        let mut pr = SettingProfile::new(Protocol::Rdp, true);
        pr.scope = b.id.clone();
        t.admin.save_setting_profile(&pr).unwrap();
        let open = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        t.admin.save_connection(&open).unwrap();
        let root_cr = Credential::new(Protocol::Rdp, true);
        t.admin.save_credential(&root_cr).unwrap();

        let ids = |v: Vec<String>| {
            let mut v = v;
            v.sort();
            v
        };
        let seen = |s: &FileStore| {
            (
                ids(s.load_folders().into_iter().map(|f| f.id).collect()),
                ids(s.load_connections().into_iter().map(|c| c.id).collect()),
                ids(s.load_credentials().into_iter().map(|c| c.id).collect()),
                ids(s.load_settings().into_iter().map(|p| p.id).collect()),
            )
        };
        let all = (
            ids(vec![ROOT_FOLDER.into(), a.id.clone(), b.id.clone()]),
            ids(vec![c.id.clone(), open.id.clone()]),
            ids(vec![cr.id.clone(), root_cr.id.clone()]),
            vec![pr.id.clone()],
        );
        assert_eq!(seen(&t.admin), all);
        assert_eq!(seen(&t.mit), all);
        assert_eq!(seen(&t.ohne), (vec![ROOT_FOLDER.to_string()], vec![open.id.clone()], vec![root_cr.id.clone()], vec![]));
        // Schreiben über eine unlesbare Zeile ist kein Überschreiben
        let mut forged = c.clone();
        forged.name = "anders".into();
        assert_eq!(t.ohne.save_connection(&forged).err().as_deref(), Some(no_access().as_str()));
        assert_eq!(t.ohne.delete_credential(&cr.id).err().as_deref(), Some(no_access().as_str()));
        assert_eq!(seen(&t.mit), all);
    }

    #[test]
    fn write_uses_scope_key() {
        let t = team();
        let (a, _, ring) = tree(&t, &[(t.id(&t.admin), true)]);
        let mut c = Connection::new(&a.id, Protocol::Rdp);
        c.name = "A1".into();
        t.admin.save_connection(&c).unwrap();
        let db_key = t.admin.db().key();
        let sql = "SELECT data, version FROM connections WHERE id=?1";
        let (data, version) = raw(&t.path, sql, &c.id);
        let aad = format!("conn:{}:1", c.id);
        assert_eq!(version, 1);
        assert!(crypto::open(&db_key, &data, aad.as_bytes()).is_err());
        assert!(crypto::open(&ring, &data, aad.as_bytes()).is_ok());
        c.name = "A2".into();
        t.admin.save_connection(&c).unwrap();
        let (data, version) = raw(&t.path, sql, &c.id);
        assert_eq!(version, 2);
        assert!(crypto::open(&ring, &data, format!("conn:{}:2", c.id).as_bytes()).is_ok());
        // Außerhalb wie bisher: Datenbankschlüssel, Protokoll ohne key_group
        let r = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        t.admin.save_connection(&r).unwrap();
        let (data, _) = raw(&t.path, sql, &r.id);
        assert!(crypto::open(&db_key, &data, format!("conn:{}:1", r.id).as_bytes()).is_ok());
        let group: Option<String> = rusqlite::Connection::open(&t.path)
            .unwrap()
            .query_row("SELECT key_group FROM audit WHERE object_id=?1", [&r.id], |r| r.get(0))
            .unwrap();
        assert_eq!(group, None);
    }

    #[test]
    fn audit_detail_sealed_in_scope() {
        let t = team();
        let (a, _, ring) = tree(&t, &[(t.id(&t.admin), true)]);
        let mut c = Connection::new(&a.id, Protocol::Rdp);
        c.name = "GEHEIMNAME".into();
        t.admin.save_connection(&c).unwrap();
        let (seq, details, group): (i64, Vec<u8>, Option<String>) = rusqlite::Connection::open(&t.path)
            .unwrap()
            .query_row("SELECT seq, details, key_group FROM audit WHERE object_id=?1 ORDER BY seq DESC LIMIT 1", [&c.id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(group, Some(format!("{}#0", a.id)));
        let aad = format!("audit:{seq}");
        let text = crypto::open(&ring, &details, aad.as_bytes()).unwrap();
        assert!(String::from_utf8_lossy(&text).contains("GEHEIMNAME"));
        assert!(crypto::open(&t.admin.db().key(), &details, aad.as_bytes()).is_err());
        assert!(t.admin.verify_audit().is_ok());
        assert!(t.ohne.verify_audit().is_ok());
    }

    #[test]
    fn purge_never_touches_unreadable() {
        let t = team();
        let (a, mut b, _) = tree(&t, &[(t.id(&t.admin), true)]);
        b.deleted = true;
        t.admin.save_folder(&b).unwrap();
        let own = Credential::new(Protocol::Rdp, false);
        t.admin.save_credential(&own).unwrap();
        let mut inside = Connection::new(&a.id, Protocol::Rdp);
        inside.credential = Some(own.id.clone());
        inside.deleted = true;
        t.admin.save_connection(&inside).unwrap();
        let mut outside = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        outside.deleted = true;
        t.admin.save_connection(&outside).unwrap();

        assert_eq!(t.ohne.purge_deleted().unwrap(), 1);
        let count = |sql: &str, id: &str| -> i64 {
            rusqlite::Connection::open(&t.path).unwrap().query_row(sql, [id], |r| r.get(0)).unwrap()
        };
        assert_eq!(count("SELECT COUNT(*) FROM connections WHERE id=?1", &outside.id), 0);
        assert_eq!(count("SELECT COUNT(*) FROM connections WHERE id=?1", &inside.id), 1);
        assert_eq!(count("SELECT COUNT(*) FROM folders WHERE id=?1", &b.id), 1);
        // Die Verbindung unter A verweist noch auf die Zugangsdaten: sie bleiben
        assert_eq!(count("SELECT COUNT(*) FROM credentials WHERE id=?1", &own.id), 1);
        assert_eq!(t.admin.purge_deleted().unwrap(), 3);
        assert_eq!(count("SELECT COUNT(*) FROM credentials WHERE id=?1", &own.id), 0);
        assert!(t.admin.verify_audit().is_ok());
    }

    #[test]
    fn scope_column_roundtrip() {
        let t = team();
        let s = &t.admin;
        let a = Folder::new(ROOT_FOLDER, "A");
        s.save_folder(&a).unwrap();
        let scope_col = |table: &str, id: &str| -> String {
            rusqlite::Connection::open(&t.path).unwrap().query_row(&format!("SELECT scope FROM {table} WHERE id=?1"), [id], |r| r.get(0)).unwrap()
        };
        let mut cr = Credential::new(Protocol::Rdp, true);
        assert_eq!(cr.scope, ROOT_FOLDER);
        cr.scope = a.id.clone();
        s.save_credential(&cr).unwrap();
        assert_eq!(scope_col("credentials", &cr.id), a.id);
        assert_eq!(s.load_credentials().iter().find(|x| x.id == cr.id).unwrap().scope, a.id);
        let mut pr = SettingProfile::new(Protocol::Rdp, true);
        assert_eq!(pr.scope, ROOT_FOLDER);
        pr.scope = a.id.clone();
        s.save_setting_profile(&pr).unwrap();
        assert_eq!(scope_col("profiles", &pr.id), a.id);
        assert_eq!(s.load_settings().iter().find(|x| x.id == pr.id).unwrap().scope, a.id);
        // Nur der Bereich geändert ist auch eine Änderung
        let n0 = s.verify_audit().unwrap();
        cr.scope = ROOT_FOLDER.into();
        s.save_credential(&cr).unwrap();
        assert_eq!(scope_col("credentials", &cr.id), ROOT_FOLDER);
        assert_eq!(s.verify_audit().unwrap(), n0 + 1);
        // Der Bereich steht nicht im versiegelten Inhalt; alte Zeilen ohne Feld lesen die Wurzel
        let (data, version) = raw(&t.path, "SELECT data, version FROM credentials WHERE id=?1", &cr.id);
        let plain = crypto::open(&s.db().key(), &data, format!("cred:{}:{version}", cr.id).as_bytes()).unwrap();
        let json = String::from_utf8(plain).unwrap();
        assert!(!json.contains("scope"), "{json}");
        let old: Credential = serde_json::from_str(&json).unwrap();
        assert_eq!(old.scope, ROOT_FOLDER);
        let old: SettingProfile = serde_json::from_str(&serde_json::to_string(&pr).unwrap()).unwrap();
        assert_eq!(old.scope, ROOT_FOLDER);
    }

    /// Ein Administrator legt Gruppenanmeldedaten aus der Wurzel in den geschützten Ordner A (sie
    /// sind außerhalb nirgends zugeordnet): danach lesen sie nur noch Mitglieder von A.
    #[test]
    fn admin_moves_group_credential_into_protected() {
        let o = org(&[("m", Role::Editor), ("leser", Role::Reader)]);
        let (m, leser) = (o.open("m"), o.open("leser"));
        let s = &o.admin;
        let a = folder(s, ROOT_FOLDER, "A");
        s.set_folder_access(&a.id, true, vec![(o.id("m"), false)]).unwrap();
        let mut g = Credential::new(Protocol::Rdp, true);
        g.name = "Gruppe".into();
        s.save_credential(&g).unwrap();
        let mut b = folder(s, &a.id, "B");
        b.credentials = vec![g.id.clone()];
        s.save_folder(&b).unwrap();
        assert_eq!((cred_scope(&m, &g.id), cred_scope(&leser, &g.id)), (Some(ROOT_FOLDER.to_string()), Some(ROOT_FOLDER.to_string())));
        g.scope = a.id.clone();
        s.save_credential(&g).unwrap();
        assert_eq!(cred_scope(&m, &g.id), Some(a.id.clone()));
        assert_eq!(cred_scope(&leser, &g.id), None);
        let (data, version) = raw(&o.path, "SELECT data, version FROM credentials WHERE id=?1", &g.id);
        assert!(crypto::open(&s.db().key(), &data, format!("cred:{}:{version}", g.id).as_bytes()).is_err());
        assert_eq!(m.load_folders().into_iter().find(|f| f.id == b.id).unwrap().credentials, vec![g.id.clone()]);
        s.verify_audit().unwrap();
        leser.verify_audit().unwrap();
    }

    #[test]
    fn boxkey_survives_password_change_and_restore() {
        let t = team();
        let (a, _, _) = tree(&t, &[(t.id(&t.admin), true)]);
        let c = Connection::new(&a.id, Protocol::Rdp);
        t.admin.save_connection(&c).unwrap();
        let f = t.admin.db();
        let sees = |f: &DbFile| f.reload_rings().is_ok() && f.scope_key(&Some(a.id.clone())).is_ok();
        let before = tmp_file();
        f.vacuum_into(&before).unwrap();
        let snap = f.key_snap();
        f.change_own_password(&login("pw"), "neu-kennwort-1").unwrap();
        assert!(sees(f));
        assert!(t.admin.load_connections().iter().any(|x| x.id == c.id));
        // Neu angemeldet: der Box-Schlüssel kommt aus der Datei, mit dem neuen Kennwort verpackt
        let (g, _) = DbFile::open(&t.path, "admin", &login("neu-kennwort-1")).unwrap();
        assert!(sees(&g));
        // Gescheiterter Upload: Stand davor und Schlüssel davor
        f.replace_from(&before).unwrap();
        f.restore_keys(snap);
        assert!(sees(f));
        assert!(t.admin.load_connections().iter().any(|x| x.id == c.id));
        let _ = std::fs::remove_file(before);

        // Pflichtwechsel bringt einen frischen Box-Schlüssel: der im Speicher muss mitwechseln und
        // mit `restore_keys` zurückkommen, jeweils passend zu `users.box_pub` der Datei
        let m = t.mit.db();
        let in_file = |f: &DbFile| -> Vec<u8> {
            f.conn().query_row("SELECT box_pub FROM users WHERE id=?1", [f.me().id], |r| r.get(0)).unwrap()
        };
        let mem = |f: &DbFile| crypto::box_public(&f.boxkey().expect("Box-Schlüssel"));
        let old = mem(m);
        assert_eq!(old, in_file(m));
        let before = tmp_file();
        m.vacuum_into(&before).unwrap();
        let snap = m.key_snap();
        m.change_own_password(&login(START), "neu-kennwort-2").unwrap();
        assert_ne!(mem(m), old, "Pflichtwechsel ohne neuen Box-Schlüssel im Speicher");
        assert_eq!(mem(m), in_file(m));
        m.replace_from(&before).unwrap();
        m.restore_keys(snap);
        assert_eq!(mem(m), old);
        assert_eq!(mem(m), in_file(m));
        let _ = std::fs::remove_file(before);
    }

    /// Lassen sich Ringe und Baum nicht neu lesen, wird nichts geschrieben: sonst landete eine Zeile
    /// unter einem geschützten Ordner mit dem Datenbankschlüssel in der Datei.
    #[test]
    fn failed_reload_blocks_writes() {
        let t = team();
        let (a, b, _) = tree(&t, &[(t.id(&t.admin), true)]);
        // Frisch angemeldet: noch nichts gelesen, der leere Stand kennt keinen geschützten Ordner
        let s = FileStore::new(DbFile::open(&t.path, "admin", &login("pw")).unwrap().0, LocalState::open_memory());
        rusqlite::Connection::open(&t.path).unwrap().execute_batch("ALTER TABLE group_access RENAME TO group_access_weg").unwrap();
        let c = Connection::new(&b.id, Protocol::Rdp);
        assert!(s.save_connection(&c).is_err());
        assert!(s.db().scope_key(&Some(a.id.clone())).is_err());
        let n: i64 = rusqlite::Connection::open(&t.path).unwrap().query_row("SELECT COUNT(*) FROM connections", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    /// Datei mit Administrator `admin` (Kennwort "pw") und den Konten `others`, alle noch mit
    /// Startkennwort.
    pub(crate) struct Org {
        pub(crate) admin: FileStore,
        pub(crate) path: PathBuf,
    }

    impl Org {
        pub(crate) fn id(&self, name: &str) -> String {
            self.admin.users().into_iter().find(|u| u.username == name).expect("Konto").id
        }

        pub(crate) fn open(&self, name: &str) -> FileStore {
            self.open_with(name, START)
        }

        pub(crate) fn open_with(&self, name: &str, pw: &str) -> FileStore {
            FileStore::new(DbFile::open(&self.path, name, &login(pw)).unwrap().0, LocalState::open_memory())
        }
    }

    pub(crate) fn org(others: &[(&str, Role)]) -> Org {
        let p = tmp_file();
        let f = DbFile::create(&p, "IT", "admin", "Admin", &login("pw"), KdfParams::minimum()).unwrap();
        for (name, role) in others {
            f.add_user(name, name, *role, Required::default(), START).unwrap();
        }
        Org { admin: FileStore::new(f, LocalState::open_memory()), path: p }
    }

    pub(crate) fn folder(s: &FileStore, parent: &str, name: &str) -> Folder {
        let f = Folder::new(parent, name);
        s.save_folder(&f).unwrap();
        f
    }

    pub(crate) fn sees(s: &FileStore, folder_id: &str) -> bool {
        s.load_folders().iter().any(|f| f.id == folder_id)
    }

    fn label(s: &FileStore, folder_id: &str) -> Option<String> {
        s.db().scope_key(&Some(folder_id.to_string())).ok().and_then(|k| k.1)
    }

    fn members(s: &FileStore, folder_id: &str) -> Vec<(String, bool)> {
        let mut m = s.folder_access(folder_id).expect("Ordner").members;
        m.sort();
        m
    }

    pub(crate) fn one_of(texts: [&str; 2], got: Option<Fault>) -> bool {
        got.is_some_and(|g| texts.contains(&g.text.as_str()))
    }

    const READ_ONLY: [&str; 2] = ["In diesem Ordner darfst du nur lesen.", "You may only read in this folder."];
    const NO_ACCESS: [&str; 2] = ["Kein Zugriff auf diesen Ordner.", "No access to this folder."];
    const READ_ONLY_INSIDE: [&str; 2] = [
        "Darin liegen Ordner, in denen du nur lesen darfst. Deshalb lässt er sich nicht löschen.",
        "It contains folders in which you may only read, so it cannot be deleted.",
    ];
    const DEPTH: [&str; 2] = ["Geschützte Ordner gibt es bis zur 3. Ebene.", "Protected folders exist down to level 3."];

    #[test]
    fn protect_and_share() {
        let o = org(&[("l", Role::Editor), ("e", Role::Editor), ("d", Role::Editor), ("r", Role::Reader)]);
        let (l, e, d) = (o.open("l"), o.open("e"), o.open("d"));
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        let mut c = Connection::new(&a.id, Protocol::Rdp);
        c.name = "vorher".into();
        o.admin.save_connection(&c).unwrap();
        // Nur Administratoren
        assert!(one_of(
            ["Das darf nur ein Administrator.", "Only an administrator may do that."],
            e.set_folder_access(&a.id, true, vec![]).err()
        ));
        o.admin.set_folder_access(&a.id, true, vec![(o.id("l"), false), (o.id("e"), true), (o.id("r"), true)]).unwrap();
        assert!(sees(&l, &a.id) && sees(&e, &a.id) && !sees(&d, &a.id));
        let conns = |s: &FileStore| s.load_connections().into_iter().map(|x| x.id).collect::<Vec<_>>();
        assert!(conns(&l).contains(&c.id) && conns(&e).contains(&c.id) && !conns(&d).contains(&c.id));
        // Die vorher gespeicherte Verbindung liegt jetzt unter dem Ring, nicht mehr unter dem Datenbankschlüssel
        let (data, version) = raw(&o.path, "SELECT data, version FROM connections WHERE id=?1", &c.id);
        assert!(crypto::open(&o.admin.db().key(), &data, format!("conn:{}:{version}", c.id).as_bytes()).is_err());
        // Leser bekommen nie "darf ändern"
        let mut want = vec![(o.id("admin"), true), (o.id("l"), false), (o.id("e"), true), (o.id("r"), false)];
        want.sort();
        assert_eq!(members(&o.admin, &a.id), want);
        // Mitglied ohne "darf ändern" liest nur, Mitglied mit darf, Nicht-Mitglied hat keinen Zugriff
        let mut changed = c.clone();
        changed.name = "von l".into();
        assert!(one_of(READ_ONLY, l.save_connection(&changed).err()));
        assert!(one_of(READ_ONLY, l.save_connection(&Connection::new(&a.id, Protocol::Rdp)).err()));
        assert!(one_of(READ_ONLY, l.save_folder(&Folder::new(&a.id, "von l")).err()));
        assert!(one_of(READ_ONLY, l.delete_connection_hard(&c.id).err()));
        assert!(!l.can_edit_in(&a.id) && e.can_edit_in(&a.id) && !d.can_edit_in(&a.id));
        changed.name = "von e".into();
        e.save_connection(&changed).unwrap();
        assert!(l.load_connections().iter().any(|x| x.name == "von e"));
        assert!(one_of(NO_ACCESS, d.save_connection(&Connection::new(&a.id, Protocol::Rdp)).err()));
        // Außerhalb bleibt alles wie bisher
        l.save_connection(&Connection::new(ROOT_FOLDER, Protocol::Rdp)).unwrap();
        for s in [&o.admin, &l, &e, &d] {
            s.verify_audit().unwrap();
        }
    }

    #[test]
    fn depth_limit_three() {
        let o = org(&[]);
        let l1 = folder(&o.admin, ROOT_FOLDER, "1");
        let l2 = folder(&o.admin, &l1.id, "2");
        let l3 = folder(&o.admin, &l2.id, "3");
        let l4 = folder(&o.admin, &l3.id, "4");
        assert!(one_of(DEPTH, o.admin.set_folder_access(&l4.id, true, vec![]).err()));
        assert!(one_of(DEPTH, o.admin.set_folder_access(ROOT_FOLDER, true, vec![]).err()));
        o.admin.set_folder_access(&l3.id, true, vec![]).unwrap();
        // Die vierte Ebene erbt den Schutz der dritten
        assert_eq!(o.admin.scope_of(&l4.id), Some(l3.id.clone()));
        assert_eq!(o.admin.depth_of(&l4.id), 4);
    }

    #[test]
    fn inner_members_must_be_outer_members() {
        let o = org(&[("l", Role::Editor), ("e", Role::Editor)]);
        let (l, e) = (o.id("l"), o.id("e"));
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        let b = folder(&o.admin, &a.id, "B");
        o.admin.set_folder_access(&a.id, true, vec![(l.clone(), true)]).unwrap();
        // Schützen außen vor innen: e ist nicht in A
        assert!(o.admin.set_folder_access(&b.id, true, vec![(e.clone(), true)]).is_err());
        assert!(!o.admin.folder_access(&b.id).unwrap().restricted);
        o.admin.set_folder_access(&b.id, true, vec![(l.clone(), true)]).unwrap();
        // Entziehen innen vor außen
        assert!(o.admin.set_folder_access(&a.id, false, vec![]).is_err());
        assert!(o.admin.set_folder_access(&a.id, true, vec![]).is_err());
        assert!(members(&o.admin, &a.id).iter().any(|m| m.0 == l));
        o.admin.set_folder_access(&b.id, false, vec![]).unwrap();
        o.admin.set_folder_access(&a.id, true, vec![]).unwrap();
        assert!(!members(&o.admin, &a.id).iter().any(|m| m.0 == l));
        o.admin.set_folder_access(&a.id, false, vec![]).unwrap();
        // Wieder für alle: Ordnerzeilen unter dem Datenbankschlüssel, keine Freigaben mehr
        assert!(sees(&o.open("e"), &b.id));
        assert_eq!(o.admin.folder_access(&a.id), Some(FolderAccess { restricted: false, members: vec![] }));
        o.admin.verify_audit().unwrap();
    }

    #[test]
    fn revoked_member_cannot_read_new_rows() {
        let o = org(&[("l", Role::Editor), ("e", Role::Editor)]);
        let (l, e) = (o.open("l"), o.open("e"));
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        o.admin.set_folder_access(&a.id, true, vec![(o.id("l"), true), (o.id("e"), true)]).unwrap();
        assert!(sees(&l, &a.id));
        let old = l.db().scope_key(&Some(a.id.clone())).unwrap().0;
        assert_eq!(label(&o.admin, &a.id), Some(format!("{}#0", a.id)));
        // Ein bloßes Ändern von "darf ändern" erneuert den Schlüssel nicht
        o.admin.set_folder_access(&a.id, true, vec![(o.id("l"), false), (o.id("e"), true)]).unwrap();
        assert_eq!(label(&o.admin, &a.id), Some(format!("{}#0", a.id)));
        o.admin.set_folder_access(&a.id, true, vec![(o.id("e"), true)]).unwrap();
        assert_eq!(label(&o.admin, &a.id), Some(format!("{}#1", a.id)));
        let mut c = Connection::new(&a.id, Protocol::Rdp);
        c.name = "danach".into();
        o.admin.save_connection(&c).unwrap();
        let (data, version) = raw(&o.path, "SELECT data, version FROM connections WHERE id=?1", &c.id);
        assert!(crypto::open(&old, &data, format!("conn:{}:{version}", c.id).as_bytes()).is_err());
        let (data, _) = raw(&o.path, "SELECT data, version FROM folders WHERE id=?1", &a.id);
        assert!(crypto::open(&old, &data, format!("folder:{}", a.id).as_bytes()).is_err());
        assert!(!sees(&l, &a.id));
        assert!(!l.load_connections().iter().any(|x| x.id == c.id));
        assert!(e.load_connections().iter().any(|x| x.name == "danach"));
        // Der Ring wächst: alte Protokolltexte bleiben für Mitglieder lesbar
        assert_eq!(e.db().rings().keys[&norm(&a.id)].len(), 2);
        e.verify_audit().unwrap();
    }

    #[test]
    fn deactivate_and_demote_revoke() {
        let o = org(&[("l", Role::Editor), ("chef", Role::Admin)]);
        let (l, chef) = (o.open("l"), o.open("chef"));
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        o.admin.set_folder_access(&a.id, true, vec![(o.id("l"), true)]).unwrap();
        assert!(sees(&l, &a.id) && sees(&chef, &a.id));
        o.admin.update_user(&o.id("l"), "l", Role::Editor, AccountState::Blocked, Required::default()).unwrap();
        assert!(!members(&o.admin, &a.id).iter().any(|m| m.0 == o.id("l")));
        assert_eq!(label(&o.admin, &a.id), Some(format!("{}#1", a.id)));
        assert!(!sees(&l, &a.id));
        assert_eq!(o.admin.pending_rekey(), 0);
        o.admin.update_user(&o.id("chef"), "chef", Role::Editor, AccountState::Active, Required::default()).unwrap();
        assert!(!members(&o.admin, &a.id).iter().any(|m| m.0 == o.id("chef")));
        assert_eq!(label(&o.admin, &a.id), Some(format!("{}#2", a.id)));
        assert!(!sees(&chef, &a.id));
        assert_eq!(o.admin.pending_rekey(), 0);
        // Entfernen räumt auf, was noch an Freigaben da wäre
        o.admin.remove_user(&o.id("l"), false).unwrap();
        let rows: i64 = rusqlite::Connection::open(&o.path).unwrap().query_row("SELECT COUNT(*) FROM group_access", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 1);
        o.admin.verify_audit().unwrap();
    }

    /// Erste Zugangsdaten eines Ordners aufwärts ab `folder` mit diesem Protokoll, wie die Vererbung.
    fn inherited(s: &FileStore, folder: &str, protocol: Protocol) -> Option<String> {
        let (folders, creds) = (s.load_folders(), s.load_credentials());
        let mut cur = folder.to_string();
        loop {
            let f = folders.iter().find(|f| same_id(&f.id, &cur))?;
            if let Some(id) = f.credentials.iter().find(|id| creds.iter().any(|c| &c.id == *id && c.protocol == protocol)) {
                return Some(id.clone());
            }
            if same_id(&f.id, ROOT_FOLDER) {
                return None;
            }
            cur = f.parent.clone();
        }
    }

    #[test]
    fn protect_moves_only_inside_credentials() {
        let o = org(&[("l", Role::Editor), ("d", Role::Editor)]);
        let (l, d) = (o.open("l"), o.open("d"));
        let s = &o.admin;
        let x = Credential::new(Protocol::Rdp, true);
        let y = Credential::new(Protocol::Putty, true);
        s.save_credential(&x).unwrap();
        s.save_credential(&y).unwrap();
        let mut a = Folder::new(ROOT_FOLDER, "A");
        a.credentials = vec![x.id.clone(), y.id.clone()];
        s.save_folder(&a).unwrap();
        let mut outside = Connection::new(ROOT_FOLDER, Protocol::Putty);
        outside.credential = Some(y.id.clone());
        s.save_connection(&outside).unwrap();
        let c1 = Connection::new(&a.id, Protocol::Rdp);
        let c2 = Connection::new(&a.id, Protocol::Putty);
        s.save_connection(&c1).unwrap();
        s.save_connection(&c2).unwrap();
        // Eigene Zugangsdaten einer Verbindung in A, noch im Bereich Wurzel
        let own = Credential::new(Protocol::Rdp, false);
        s.save_credential(&own).unwrap();
        let mut c3 = Connection::new(&a.id, Protocol::Rdp);
        c3.credential = Some(own.id.clone());
        s.save_connection(&c3).unwrap();

        assert_eq!(s.protect_preview(&a.id), ProtectPreview { moved: vec![x.id.clone()], shared: vec![y.id.clone()] });
        s.set_folder_access(&a.id, true, vec![(o.id("l"), false)]).unwrap();
        let scope = |st: &FileStore, id: &str| st.load_credentials().into_iter().find(|c| c.id == id).map(|c| c.scope);
        assert_eq!(scope(s, &x.id), Some(a.id.clone()));
        assert_eq!(scope(s, &y.id), Some(ROOT_FOLDER.to_string()));
        assert_eq!(scope(s, &own.id), Some(a.id.clone()));
        assert_eq!((scope(&d, &x.id), scope(&d, &y.id), scope(&d, &own.id)), (None, Some(ROOT_FOLDER.to_string()), None));
        for st in [s, &l] {
            assert_eq!(inherited(st, &c1.parent, Protocol::Rdp), Some(x.id.clone()));
            assert_eq!(inherited(st, &c2.parent, Protocol::Putty), Some(y.id.clone()));
        }
        // Nach dem Schützen nichts mehr zu verschieben
        assert_eq!(s.protect_preview(&a.id), ProtectPreview { moved: vec![], shared: vec![y.id.clone()] });

        // Gruppeneinstellungen genauso; eigene, die nur über eine Ordner-Zuordnung benutzt werden,
        // wandern ohne Nennung in den Ordner
        let p = SettingProfile::new(Protocol::Rdp, true);
        s.save_setting_profile(&p).unwrap();
        let q = SettingProfile::new(Protocol::Putty, false);
        s.save_setting_profile(&q).unwrap();
        let mut b = Folder::new(ROOT_FOLDER, "B");
        b.settings = vec![p.id.clone(), q.id.clone()];
        s.save_folder(&b).unwrap();
        assert_eq!(s.protect_preview(&b.id), ProtectPreview { moved: vec![p.id.clone()], shared: vec![] });
        s.set_folder_access(&b.id, true, vec![]).unwrap();
        let pscope = |id: &str| s.load_settings().into_iter().find(|x| x.id == id).map(|x| x.scope);
        assert_eq!((pscope(&p.id), pscope(&q.id)), (Some(b.id.clone()), Some(b.id.clone())));
        assert!(!d.load_settings().iter().any(|x| x.id == p.id || x.id == q.id));
        for st in [s, &l, &d] {
            st.verify_audit().unwrap();
        }
    }

    #[test]
    fn forced_change_keeps_folder_access() {
        let o = org(&[]);
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        o.admin.set_folder_access(&a.id, true, vec![]).unwrap();
        o.admin.add_user("neu", "Neu", Role::Editor, Required::default(), START).unwrap();
        o.admin.set_folder_access(&a.id, true, vec![(o.id("neu"), true)]).unwrap();
        let n = o.open("neu");
        assert!(sees(&n, &a.id));
        let before = crypto::box_public(&n.db().boxkey().unwrap());
        n.db().change_own_password(&login(START), "neu-kennwort-1").unwrap();
        assert_ne!(crypto::box_public(&n.db().boxkey().unwrap()), before, "Pflichtwechsel ohne neuen Box-Schlüssel");
        assert!(sees(&n, &a.id));
        assert!(n.can_edit_in(&a.id));
        assert!(sees(&o.open_with("neu", "neu-kennwort-1"), &a.id));
        n.verify_audit().unwrap();
    }

    #[test]
    fn reset_member_gets_rings_again() {
        let o = org(&[("l", Role::Editor)]);
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        o.admin.set_folder_access(&a.id, true, vec![(o.id("l"), false)]).unwrap();
        let l = o.open("l");
        l.db().change_own_password(&login(START), "l-kennwort-1").unwrap();
        assert!(sees(&l, &a.id));
        o.admin.reset_password(&o.id("l"), "neu-start-1").unwrap();
        let l = o.open_with("l", "neu-start-1");
        assert!(sees(&l, &a.id));
        l.db().change_own_password(&login("neu-start-1"), "l-kennwort-2").unwrap();
        assert!(sees(&l, &a.id));
        assert!(sees(&o.open_with("l", "l-kennwort-2"), &a.id));
        // "darf ändern" bleibt, wie es war
        assert!(!l.can_edit_in(&a.id));
        l.verify_audit().unwrap();
    }

    #[test]
    fn admins_are_always_members() {
        let o = org(&[("e", Role::Editor)]);
        let e = o.open("e");
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        o.admin.set_folder_access(&a.id, true, vec![]).unwrap();
        assert!(!sees(&e, &a.id));
        o.admin.add_user("chef", "Chef", Role::Admin, Required::default(), START).unwrap();
        let chef = o.open("chef");
        assert!(sees(&chef, &a.id) && chef.can_edit_in(&a.id));
        o.admin.update_user(&o.id("e"), "e", Role::Admin, AccountState::Active, Required::default()).unwrap();
        assert!(sees(&e, &a.id) && e.can_edit_in(&a.id));
        // Administratoren lassen sich nicht herausnehmen, auch nicht auf "nur lesen"
        o.admin.set_folder_access(&a.id, true, vec![(o.id("e"), false)]).unwrap();
        let mut all = vec![(o.id("admin"), true), (o.id("chef"), true), (o.id("e"), true)];
        all.sort();
        assert_eq!(members(&o.admin, &a.id), all);
        // Ein neuer Administrator nach dem Pflichtwechsel sieht A weiter
        chef.db().change_own_password(&login(START), "chef-kennwort-1").unwrap();
        assert!(sees(&chef, &a.id));
        // Wer sich selbst herabstuft, ist sofort draußen; den neuen Schlüssel holt ein anderer
        // Administrator nach
        let e = o.open("e");
        assert_eq!(e.me().role, Role::Admin);
        e.update_user(&o.id("e"), "e", Role::Editor, AccountState::Active, Required::default()).unwrap();
        assert_eq!(e.me().role, Role::Editor);
        assert!(!sees(&e, &a.id));
        assert!(!members(&o.admin, &a.id).iter().any(|m| m.0 == o.id("e")));
        assert_eq!(o.admin.pending_rekey(), 1);
        assert_eq!(o.admin.retry_pending_rekey().unwrap(), (0, Vec::new()));
        assert_eq!(label(&o.admin, &a.id), Some(format!("{}#1", a.id)));
        assert!(sees(&chef, &a.id));
        o.admin.verify_audit().unwrap();
    }

    /// Nimmt dem Konto die Signatur seines Box-Schlüssels (Altkonto), direkt in der Datei.
    fn unsign(o: &Org, name: &str) {
        rusqlite::Connection::open(&o.path).unwrap().execute("UPDATE users SET box_sig = NULL WHERE username = ?1", [name]).unwrap();
    }

    #[test]
    fn pending_folder_is_rekeyed_on_any_change() {
        let o = org(&[("l", Role::Editor), ("alt", Role::Editor), ("chef", Role::Admin)]);
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        o.admin.set_folder_access(&a.id, true, vec![(o.id("l"), true), (o.id("alt"), true)]).unwrap();
        unsign(&o, "alt");
        // Ein Administrator ohne den Ring von A (etwa mit fehlender Freigabe)
        rusqlite::Connection::open(&o.path).unwrap().execute("DELETE FROM group_access WHERE user_id = ?1", [o.id("chef")]).unwrap();
        let chef = o.open("chef");
        // Nur Stufe 1: das Altkonto hat keinen signierten Box-Schlüssel
        o.admin.update_user(&o.id("l"), "l", Role::Editor, AccountState::Blocked, Required::default()).unwrap();
        assert_eq!(o.admin.pending_rekey(), 1);
        assert!(!o.admin.pending_rekey_ready());
        // Der Grund kommt zurück und steht im Logbuch, nicht nur auf stderr
        let (open, reasons) = o.admin.retry_pending_rekey().unwrap();
        assert_eq!(open, 1);
        assert!(reasons.len() == 1 && reasons[0].starts_with("\"A\": ") && reasons[0].contains("alt"), "{reasons:?}");
        let log = o.admin.load_log("2000-01-01", "2100-01-01");
        assert_eq!(log.iter().filter(|e| e.message.contains("\"A\": ") && e.message.contains("alt")).count(), 2, "beim Entzug und beim Versuch");
        assert_eq!(label(&o.admin, &a.id), Some(format!("{}#0", a.id)));
        let alt = o.open("alt");
        assert!(!alt.db().own_box_signed());
        alt.db().sign_own_box_key().unwrap();
        assert!(alt.db().own_box_signed());
        // Jetzt ginge es, aber nur mit dem Ring: ohne ihn kein Versuch (kein Sperren und Hochladen)
        assert!(o.admin.pending_rekey_ready());
        assert!(!chef.pending_rekey_ready());
        // Auch eine bloße Änderung von "darf ändern" erneuert den vorgemerkten Schlüssel
        o.admin.set_folder_access(&a.id, true, vec![(o.id("alt"), false)]).unwrap();
        assert_eq!(label(&o.admin, &a.id), Some(format!("{}#1", a.id)));
        assert_eq!(o.admin.pending_rekey(), 0);
        assert!(sees(&alt, &a.id));
        o.admin.verify_audit().unwrap();
    }

    #[test]
    fn failed_revoke_keeps_the_account_as_it_was() {
        let o = org(&[("l", Role::Editor)]);
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        o.admin.set_folder_access(&a.id, true, vec![(o.id("l"), true)]).unwrap();
        let raw = rusqlite::Connection::open(&o.path).unwrap();
        // Ohne die Tabelle scheitert der Entzug, die Rolle ließe sich trotzdem schreiben
        raw.execute_batch("ALTER TABLE group_access RENAME TO weg").unwrap();
        let block = || o.admin.update_user(&o.id("l"), "l", Role::Editor, AccountState::Blocked, Required::default());
        assert!(block().is_err());
        let state = || o.admin.users().into_iter().find(|u| u.username == "l").unwrap().state;
        assert_eq!(state(), AccountState::Active, "ohne Entzug auch nicht gesperrt");
        // Der zweite Versuch holt den Entzug nach
        raw.execute_batch("ALTER TABLE weg RENAME TO group_access").unwrap();
        block().unwrap();
        assert_eq!(state(), AccountState::Blocked);
        assert!(!members(&o.admin, &a.id).iter().any(|m| m.0 == o.id("l")));
        o.admin.verify_audit().unwrap();
    }

    #[test]
    fn stale_session_does_not_restore_its_box_key() {
        let o = org(&[("l", Role::Editor)]);
        let old = o.open("l");
        o.admin.db().reset_password(&o.id("l"), "neues-start-1").unwrap();
        let stored = || o.admin.db().box_pubs().get(&o.id("l")).cloned().flatten();
        let fresh = stored();
        assert!(fresh.is_some());
        assert!(old.db().sign_own_box_key().is_err());
        assert_eq!(stored(), fresh);
        // Nach der neuen Anmeldung passt der Schlüssel
        assert!(o.open_with("l", "neues-start-1").db().own_box_signed());
    }

    #[test]
    fn reactivated_admin_gets_rings() {
        let o = org(&[("chef", Role::Admin)]);
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        o.admin.set_folder_access(&a.id, true, vec![]).unwrap();
        o.admin.update_user(&o.id("chef"), "chef", Role::Admin, AccountState::Blocked, Required::default()).unwrap();
        assert!(!members(&o.admin, &a.id).iter().any(|m| m.0 == o.id("chef")));
        o.admin.update_user(&o.id("chef"), "chef", Role::Admin, AccountState::Active, Required::default()).unwrap();
        assert!(members(&o.admin, &a.id).contains(&(o.id("chef"), true)));
        let chef = o.open("chef");
        assert!(sees(&chef, &a.id) && chef.can_edit_in(&a.id));
    }

    #[test]
    fn outer_rekey_keeps_inner_key() {
        let o = org(&[("l", Role::Editor), ("e", Role::Editor)]);
        let l = o.open("l");
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        let b = folder(&o.admin, &a.id, "B");
        o.admin.set_folder_access(&a.id, true, vec![(o.id("l"), true), (o.id("e"), true)]).unwrap();
        o.admin.set_folder_access(&b.id, true, vec![(o.id("l"), true)]).unwrap();
        let c = Connection::new(&b.id, Protocol::Rdp);
        o.admin.save_connection(&c).unwrap();
        let inner = o.admin.db().scope_key(&Some(b.id.clone())).unwrap().0;
        o.admin.set_folder_access(&a.id, true, vec![(o.id("l"), true)]).unwrap();
        assert_eq!(label(&o.admin, &a.id), Some(format!("{}#1", a.id)));
        assert_eq!(label(&o.admin, &b.id), Some(format!("{}#0", b.id)));
        let (data, version) = raw(&o.path, "SELECT data, version FROM connections WHERE id=?1", &c.id);
        assert!(crypto::open(&inner, &data, format!("conn:{}:{version}", c.id).as_bytes()).is_ok());
        let (data, _) = raw(&o.path, "SELECT data, version FROM folders WHERE id=?1", &b.id);
        assert!(crypto::open(&inner, &data, format!("folder:{}", b.id).as_bytes()).is_ok());
        assert!(l.load_connections().iter().any(|x| x.id == c.id));
        o.admin.verify_audit().unwrap();
    }

    #[test]
    fn bin_rows_are_resealed() {
        let o = org(&[("l", Role::Editor)]);
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        let mut gone = Folder::new(&a.id, "weg");
        gone.deleted = true;
        o.admin.save_folder(&gone).unwrap();
        let mut c = Connection::new(&a.id, Protocol::Rdp);
        c.deleted = true;
        o.admin.save_connection(&c).unwrap();
        let opens = |key: &SecretKey| {
            let (data, version) = raw(&o.path, "SELECT data, version FROM connections WHERE id=?1", &c.id);
            let (fdata, _) = raw(&o.path, "SELECT data, version FROM folders WHERE id=?1", &gone.id);
            (
                crypto::open(key, &data, format!("conn:{}:{version}", c.id).as_bytes()).is_ok(),
                crypto::open(key, &fdata, format!("folder:{}", gone.id).as_bytes()).is_ok(),
            )
        };
        o.admin.set_folder_access(&a.id, true, vec![(o.id("l"), true)]).unwrap();
        let first = o.admin.db().scope_key(&Some(a.id.clone())).unwrap().0;
        assert_eq!(opens(&o.admin.db().key()), (false, false));
        assert_eq!(opens(&first), (true, true));
        o.admin.set_folder_access(&a.id, true, vec![]).unwrap();
        let second = o.admin.db().scope_key(&Some(a.id.clone())).unwrap().0;
        assert_eq!(opens(&first), (false, false));
        assert_eq!(opens(&second), (true, true));
    }

    #[test]
    fn read_only_rows_are_skipped() {
        let o = org(&[("l", Role::Editor)]);
        let l = o.open("l");
        let a = folder(&o.admin, ROOT_FOLDER, "A");
        let x = Credential::new(Protocol::Rdp, true);
        o.admin.save_credential(&x).unwrap();
        let mut used = Connection::new(&a.id, Protocol::Rdp);
        used.credential = Some(x.id.clone());
        o.admin.save_connection(&used).unwrap();
        // Auch außen benutzt: X bleibt beim Schützen in der Wurzel
        let mut root_used = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        root_used.credential = Some(x.id.clone());
        o.admin.save_connection(&root_used).unwrap();
        let mut binned = Connection::new(&a.id, Protocol::Rdp);
        binned.deleted = true;
        o.admin.save_connection(&binned).unwrap();
        let mut outside = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        outside.deleted = true;
        o.admin.save_connection(&outside).unwrap();
        o.admin.set_folder_access(&a.id, true, vec![(o.id("l"), false)]).unwrap();
        // Nur lesen in A: aus dem Papierkorb verschwindet nur, was außerhalb liegt
        assert_eq!(l.purge_deleted().unwrap(), 1);
        let ids: Vec<String> = o.admin.load_connections().into_iter().map(|c| c.id).collect();
        assert!(ids.contains(&binned.id) && !ids.contains(&outside.id));
        // Gruppenanmeldedaten in der Wurzel löschen: der Verweis in A bleibt stehen, der außen geht
        assert_eq!(o.admin.protect_preview(&a.id).shared, vec![x.id.clone()]);
        l.delete_credential(&x.id).unwrap();
        assert!(!o.admin.load_credentials().iter().any(|c| c.id == x.id));
        let cred_of = |id: &str| o.admin.load_connections().into_iter().find(|c| c.id == id).unwrap().credential;
        assert_eq!(cred_of(&used.id), Some(x.id.clone()));
        assert_eq!(cred_of(&root_used.id), None);
        l.verify_audit().unwrap();
    }

    fn cred_scope(s: &FileStore, id: &str) -> Option<String> {
        s.load_credentials().into_iter().find(|c| c.id == id).map(|c| c.scope)
    }

    fn prof_scope(s: &FileStore, id: &str) -> Option<String> {
        s.load_settings().into_iter().find(|p| p.id == id).map(|p| p.scope)
    }

    fn has_conn(s: &FileStore, id: &str) -> bool {
        s.load_connections().iter().any(|c| c.id == id)
    }

    /// Protokolleinträge zu einem Objekt.
    fn audits(p: &PathBuf, id: &str) -> i64 {
        rusqlite::Connection::open(p).unwrap().query_row("SELECT COUNT(*) FROM audit WHERE object_id=?1", [id], |r| r.get(0)).unwrap()
    }

    #[test]
    fn move_connection_takes_own_rows_along() {
        let o = org(&[("d", Role::Editor)]);
        let d = o.open("d");
        let s = &o.admin;
        let a = folder(s, ROOT_FOLDER, "A");
        s.set_folder_access(&a.id, true, vec![]).unwrap();
        let mut cr = Credential::new(Protocol::Rdp, false);
        cr.scope = a.id.clone();
        s.save_credential(&cr).unwrap();
        let mut pr = SettingProfile::new(Protocol::Rdp, false);
        pr.scope = a.id.clone();
        s.save_setting_profile(&pr).unwrap();
        let mut c = Connection::new(&a.id, Protocol::Rdp);
        c.credential = Some(cr.id.clone());
        c.setting = Some(pr.id.clone());
        s.save_connection(&c).unwrap();
        let sees_all = |st: &FileStore| (has_conn(st, &c.id), cred_scope(st, &cr.id).is_some(), prof_scope(st, &pr.id).is_some());
        assert_eq!(sees_all(&d), (false, false, false));
        let (n_cr, n_pr) = (audits(&o.path, &cr.id), audits(&o.path, &pr.id));

        assert_eq!(s.move_connection(&c.id, ROOT_FOLDER, 0).unwrap(), Vec::<String>::new());
        assert_eq!(cred_scope(s, &cr.id), Some(ROOT_FOLDER.to_string()));
        assert_eq!(prof_scope(s, &pr.id), Some(ROOT_FOLDER.to_string()));
        assert_eq!(sees_all(&d), (true, true, true));
        // Jede neu versiegelte Zeile hat ihren eigenen Protokolleintrag (Server-Abdeckung)
        assert!(audits(&o.path, &cr.id) > n_cr && audits(&o.path, &pr.id) > n_pr);
        let moved = d.load_connections().into_iter().find(|x| x.id == c.id).unwrap();
        assert_eq!((moved.parent, moved.credential, moved.setting), (ROOT_FOLDER.to_string(), Some(cr.id.clone()), Some(pr.id.clone())));

        assert_eq!(s.move_connection(&c.id, &a.id, 3).unwrap(), Vec::<String>::new());
        assert_eq!(cred_scope(s, &cr.id), Some(a.id.clone()));
        assert_eq!(prof_scope(s, &pr.id), Some(a.id.clone()));
        assert_eq!(sees_all(&d), (false, false, false));
        assert_eq!(s.load_connections().into_iter().find(|x| x.id == c.id).unwrap().sorting, 3);
        // Ohne Ring im Ziel: kein Verschieben
        let mut other = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        other.name = "von d".into();
        d.save_connection(&other).unwrap();
        assert!(one_of(NO_ACCESS, d.move_connection(&other.id, &a.id, 0).err()));
        s.verify_audit().unwrap();
        d.verify_audit().unwrap();
    }

    #[test]
    fn move_drops_out_of_scope_refs() {
        let o = org(&[]);
        let s = &o.admin;
        let a = folder(s, ROOT_FOLDER, "A");
        s.set_folder_access(&a.id, true, vec![]).unwrap();
        let mut g = Credential::new(Protocol::Rdp, true);
        g.name = "Gruppe A".into();
        g.scope = a.id.clone();
        s.save_credential(&g).unwrap();
        let mut gp = SettingProfile::new(Protocol::Rdp, true);
        gp.name = "Profil A".into();
        gp.scope = a.id.clone();
        s.save_setting_profile(&gp).unwrap();
        let mut root_g = Credential::new(Protocol::Putty, true);
        root_g.name = "Gruppe Wurzel".into();
        s.save_credential(&root_g).unwrap();
        let mut c = Connection::new(&a.id, Protocol::Rdp);
        c.credential = Some(g.id.clone());
        c.setting = Some(gp.id.clone());
        s.save_connection(&c).unwrap();
        let mut keep = Connection::new(&a.id, Protocol::Putty);
        keep.credential = Some(root_g.id.clone());
        s.save_connection(&keep).unwrap();

        assert_eq!(s.move_connection(&c.id, ROOT_FOLDER, 0).unwrap(), vec!["Gruppe A".to_string(), "Profil A".to_string()]);
        let c2 = s.load_connections().into_iter().find(|x| x.id == c.id).unwrap();
        assert_eq!((c2.credential, c2.setting), (None, None));
        // Gruppeneinträge der Wurzel liegen überall im Bereich
        assert_eq!(s.move_connection(&keep.id, ROOT_FOLDER, 0).unwrap(), Vec::<String>::new());
        assert_eq!(s.load_connections().into_iter().find(|x| x.id == keep.id).unwrap().credential, Some(root_g.id.clone()));

        // Ordner mit Zuordnung aus A in die Wurzel: Zuordnung weg, die der Wurzel bleibt
        let mut b = Folder::new(&a.id, "B");
        b.credentials = vec![g.id.clone(), root_g.id.clone()];
        b.settings = vec![gp.id.clone()];
        s.save_folder(&b).unwrap();
        let mut inner = Connection::new(&b.id, Protocol::Rdp);
        inner.credential = Some(g.id.clone());
        s.save_connection(&inner).unwrap();
        let mut got = s.move_folder(&b.id, ROOT_FOLDER, 0).unwrap();
        got.sort();
        got.dedup();
        assert_eq!(got, vec!["Gruppe A".to_string(), "Profil A".to_string()]);
        let b2 = s.load_folders().into_iter().find(|f| f.id == b.id).unwrap();
        assert_eq!((b2.parent, b2.credentials, b2.settings), (ROOT_FOLDER.to_string(), vec![root_g.id.clone()], vec![]));
        assert_eq!(s.load_connections().into_iter().find(|x| x.id == inner.id).unwrap().credential, None);
        s.verify_audit().unwrap();
    }

    #[test]
    fn move_folder_reseals_subtree() {
        let o = org(&[("d", Role::Editor)]);
        let d = o.open("d");
        let s = &o.admin;
        let a = folder(s, ROOT_FOLDER, "A");
        s.set_folder_access(&a.id, true, vec![]).unwrap();
        let b = folder(s, &a.id, "B");
        let c = folder(s, &b.id, "C");
        // Gruppeneintrag im Bereich B, eigene Zugangsdaten im Ordner ihrer Verbindung
        let mut g = Credential::new(Protocol::Rdp, true);
        g.scope = b.id.clone();
        s.save_credential(&g).unwrap();
        let mut own = Credential::new(Protocol::Rdp, false);
        own.scope = c.id.clone();
        s.save_credential(&own).unwrap();
        let mut conn = Connection::new(&c.id, Protocol::Rdp);
        conn.credential = Some(own.id.clone());
        s.save_connection(&conn).unwrap();
        let mut gone = Connection::new(&c.id, Protocol::Rdp);
        gone.deleted = true;
        s.save_connection(&gone).unwrap();
        let mut gc = Connection::new(&b.id, Protocol::Rdp);
        gc.credential = Some(g.id.clone());
        s.save_connection(&gc).unwrap();
        let view = |st: &FileStore| {
            (
                sees(st, &b.id) && sees(st, &c.id),
                has_conn(st, &conn.id) && has_conn(st, &gone.id) && has_conn(st, &gc.id),
                cred_scope(st, &g.id).is_some() && cred_scope(st, &own.id).is_some(),
            )
        };
        assert_eq!(view(&d), (false, false, false));
        let n = audits(&o.path, &b.id);
        assert_eq!(s.move_folder(&b.id, ROOT_FOLDER, 0).unwrap(), Vec::<String>::new());
        assert_eq!(view(&d), (true, true, true));
        assert!(audits(&o.path, &b.id) > n, "Eintrag zum verschobenen Ordner");
        // Scope-Spalten bleiben: beide liegen im verschobenen Teilbaum
        assert_eq!((cred_scope(&d, &g.id), cred_scope(&d, &own.id)), (Some(b.id.clone()), Some(c.id.clone())));
        // Eigene Zugangsdaten noch im Bereich Wurzel (Altbestand) wandern beim Wechsel in den Ordner ihrer Verbindung
        let legacy = Credential::new(Protocol::Rdp, false);
        s.save_credential(&legacy).unwrap();
        let mut lc = Connection::new(&c.id, Protocol::Rdp);
        lc.credential = Some(legacy.id.clone());
        s.save_connection(&lc).unwrap();
        assert_eq!(s.move_folder(&b.id, &a.id, 0).unwrap(), Vec::<String>::new());
        assert_eq!(view(&d), (false, false, false));
        assert_eq!(cred_scope(s, &legacy.id), Some(c.id.clone()));
        assert_eq!(cred_scope(&d, &legacy.id), None);
        assert_eq!(s.load_connections().into_iter().find(|x| x.id == gc.id).unwrap().credential, Some(g.id.clone()));
        s.verify_audit().unwrap();
        d.verify_audit().unwrap();
    }

    /// Ein veralteter Ordner oder eine veraltete Verbindung (Dialog offen, während anderswo
    /// verschoben wurde) holt die Zeile beim Speichern nicht an den alten Ort zurück: der
    /// gespeicherte Elternordner bleibt, in Spalte und Inhalt, der Teilbaum bleibt lesbar.
    #[test]
    fn stale_save_keeps_moved_anchor() {
        let o = org(&[("m", Role::Editor), ("x", Role::Editor)]);
        let (m, x) = (o.open("m"), o.open("x"));
        let s = &o.admin;
        let a = folder(s, ROOT_FOLDER, "A");
        s.set_folder_access(&a.id, true, vec![(o.id("m"), true)]).unwrap();
        let b = folder(s, ROOT_FOLDER, "B");
        let sub = folder(s, &b.id, "Sub");
        let mut own = Credential::new(Protocol::Rdp, false);
        own.scope = sub.id.clone();
        s.save_credential(&own).unwrap();
        let mut inner = Connection::new(&sub.id, Protocol::Rdp);
        inner.credential = Some(own.id.clone());
        s.save_connection(&inner).unwrap();
        // Veraltet: B noch in der Wurzel
        let mut stale = m.load_folders().into_iter().find(|f| f.id == b.id).unwrap();
        s.move_folder(&b.id, &a.id, 0).unwrap();
        let n = s.verify_audit().unwrap();
        // Nur der alte Ort geändert: nichts zu schreiben
        s.save_folder(&stale).unwrap();
        m.save_folder(&stale).unwrap();
        assert_eq!(s.verify_audit().unwrap(), n);
        stale.name = "B neu".into();
        m.save_folder(&stale).unwrap();
        let parent = |st: &FileStore, id: &str| st.load_folders().into_iter().find(|f| f.id == id).map(|f| f.parent);
        assert_eq!(parent(s, &b.id), Some(a.id.clone()));
        assert_eq!(m.load_folders().into_iter().find(|f| f.id == b.id).unwrap().name, "B neu");
        let col: Option<String> = rusqlite::Connection::open(&o.path).unwrap().query_row("SELECT parent_id FROM folders WHERE id=?1", [&b.id], |r| r.get(0)).unwrap();
        assert_eq!(col, Some(a.id.clone()));
        assert_eq!(s.scope_of(&sub.id), Some(a.id.clone()));
        // Mitglieder lesen alles darunter, andere nichts
        assert!(sees(&m, &b.id) && sees(&m, &sub.id) && has_conn(&m, &inner.id) && cred_scope(&m, &own.id).is_some());
        assert!(!sees(&x, &b.id) && !sees(&x, &sub.id) && !has_conn(&x, &inner.id) && cred_scope(&x, &own.id).is_none());

        // Verbindung mit eigenen Zugangsdaten ebenso
        let own2 = Credential::new(Protocol::Rdp, false);
        s.save_credential(&own2).unwrap();
        let mut c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        c.credential = Some(own2.id.clone());
        s.save_connection(&c).unwrap();
        let mut stale_c = c.clone();
        s.move_connection(&c.id, &a.id, 0).unwrap();
        assert_eq!(cred_scope(s, &own2.id), Some(a.id.clone()));
        stale_c.name = "C neu".into();
        s.save_connection(&stale_c).unwrap();
        let got = m.load_connections().into_iter().find(|k| k.id == c.id).expect("Mitglied liest die Verbindung");
        assert_eq!((got.parent, got.name), (a.id.clone(), "C neu".to_string()));
        assert_eq!(cred_scope(&m, &own2.id), Some(a.id.clone()));
        assert!(!has_conn(&x, &c.id) && cred_scope(&x, &own2.id).is_none());
        // Ohne Ring: kein Überschreiben
        assert!(x.save_connection(&stale_c).is_err());
        s.verify_audit().unwrap();
        m.verify_audit().unwrap();
        x.verify_audit().unwrap();
    }

    const PROTECTED_MOVE: [&str; 2] =["Ein geschützter Ordner lässt sich nicht verschieben.", "A protected folder cannot be moved."];
    const PROTECTED_INSIDE: [&str; 2] = [
        "Darin liegen geschützte Ordner, deshalb lässt er sich nicht verschieben.",
        "It contains protected folders, so it cannot be moved.",
    ];

    #[test]
    fn protected_folder_cannot_move() {
        let o = org(&[]);
        let s = &o.admin;
        let a = folder(s, ROOT_FOLDER, "A");
        s.set_folder_access(&a.id, true, vec![]).unwrap();
        let b = folder(s, ROOT_FOLDER, "B");
        let p = folder(s, &b.id, "P");
        s.set_folder_access(&p.id, true, vec![]).unwrap();
        let x = folder(s, ROOT_FOLDER, "X");
        assert!(one_of(PROTECTED_MOVE, s.move_folder(&a.id, &x.id, 0).err()));
        assert!(one_of(PROTECTED_MOVE, s.move_folder(&p.id, &x.id, 0).err()));
        assert!(one_of(PROTECTED_INSIDE, s.move_folder(&b.id, &x.id, 0).err()));
        // In sich selbst, Wurzel, unbekannt
        let y = folder(s, &x.id, "Y");
        assert!(s.move_folder(&x.id, &y.id, 0).is_err());
        assert!(s.move_folder(ROOT_FOLDER, &x.id, 0).is_err());
        assert!(s.move_folder(&x.id, "gibt-es-nicht", 0).is_err());
        let parent = |id: &str| s.load_folders().into_iter().find(|f| f.id == id).unwrap().parent;
        assert_eq!((parent(&a.id), parent(&b.id), parent(&p.id), parent(&x.id)), (ROOT_FOLDER.into(), ROOT_FOLDER.into(), b.id.clone(), ROOT_FOLDER.into()));
        // Ungeschützt geht es, auch in einen geschützten Ordner
        s.move_folder(&x.id, &a.id, 0).unwrap();
        assert_eq!(parent(&x.id), a.id);
        assert_eq!(s.scope_of(&y.id), Some(a.id.clone()));
        s.verify_audit().unwrap();
    }

    #[test]
    fn read_only_subfolder_blocks_delete() {
        let o = org(&[("d", Role::Editor)]);
        let d = o.open("d");
        let s = &o.admin;
        let a = folder(s, ROOT_FOLDER, "A");
        let p = folder(s, &a.id, "P");
        s.set_folder_access(&p.id, true, vec![(o.id("d"), false)]).unwrap();
        // d sieht P, darf darin aber nur lesen: weder P noch A löschen
        assert!(sees(&d, &p.id));
        assert!(one_of(READ_ONLY_INSIDE, d.check_delete_folder(&a.id).err()));
        assert!(one_of(READ_ONLY, d.check_delete_folder(&p.id).err()));
        assert!(s.check_delete_folder(&a.id).is_ok());
        // Mit "darf ändern" auch nicht: geschützte Ordner löschen nur Administratoren
        s.set_folder_access(&p.id, true, vec![(o.id("d"), true)]).unwrap();
        assert!(one_of(PROTECTED_DELETE_INSIDE, d.check_delete_folder(&a.id).err()));
        assert!(one_of(PROTECTED_DELETE, d.check_delete_folder(&p.id).err()));
        // Leser löschen nie
        let o2 = org(&[("l", Role::Reader)]);
        let x = folder(&o2.admin, ROOT_FOLDER, "X");
        assert!(one_of(READ_ONLY, o2.open("l").check_delete_folder(&x.id).err()));
    }

    #[test]
    fn editor_moves_only_where_he_may_edit() {
        let o = org(&[("d", Role::Editor)]);
        let d = o.open("d");
        let s = &o.admin;
        let a = folder(s, ROOT_FOLDER, "A");
        let b = folder(s, &a.id, "B");
        let x = folder(s, ROOT_FOLDER, "X");
        let c = Connection::new(&a.id, Protocol::Rdp);
        s.save_connection(&c).unwrap();
        s.set_folder_access(&a.id, true, vec![(o.id("d"), false)]).unwrap();
        // Nur lesend in A: nichts hinein, nichts heraus
        assert!(one_of(READ_ONLY, d.move_folder(&b.id, ROOT_FOLDER, 0).err()));
        assert!(one_of(READ_ONLY, d.move_folder(&x.id, &a.id, 0).err()));
        assert!(one_of(READ_ONLY, d.move_connection(&c.id, ROOT_FOLDER, 0).err()));
        let parent = |id: &str| s.load_folders().into_iter().find(|f| f.id == id).unwrap().parent;
        assert_eq!((parent(&b.id), parent(&x.id)), (a.id.clone(), ROOT_FOLDER.to_string()));
        // In der Wurzel verschiebt er wie bisher
        let y = folder(s, ROOT_FOLDER, "Y");
        d.move_folder(&x.id, &y.id, 0).unwrap();
        assert_eq!(parent(&x.id), y.id);
        // Mit "darf ändern" auch über die Grenze
        s.set_folder_access(&a.id, true, vec![(o.id("d"), true)]).unwrap();
        d.move_folder(&x.id, &a.id, 0).unwrap();
        assert_eq!(parent(&x.id), a.id);
        d.verify_audit().unwrap();
    }

    const BINNED: [&str; 2] = ["Der Zielordner liegt im Papierkorb.", "The target folder is in the recycle bin."];

    #[test]
    fn move_into_binned_folder_is_refused() {
        let o = org(&[]);
        let s = &o.admin;
        let mut bin = folder(s, ROOT_FOLDER, "Weg");
        let inner = folder(s, &bin.id, "Darin");
        let x = folder(s, ROOT_FOLDER, "X");
        let c = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        s.save_connection(&c).unwrap();
        bin.deleted = true;
        s.save_folder(&bin).unwrap();
        // Ziel im Papierkorb oder darunter
        for target in [&bin.id, &inner.id] {
            assert!(one_of(BINNED, s.move_folder(&x.id, target, 0).err()));
            assert!(one_of(BINNED, s.move_connection(&c.id, target, 0).err()));
        }
        assert!(s.load_connections().into_iter().any(|k| k.id == c.id && k.parent == ROOT_FOLDER));
        s.move_folder(&x.id, ROOT_FOLDER, 1).unwrap();
    }

    const PROTECTED_DELETE: [&str; 2] = ["Geschützte Ordner löschen nur Administratoren.", "Only administrators delete protected folders."];
    const PROTECTED_DELETE_INSIDE: [&str; 2] = [
        "Darin liegen geschützte Ordner, deshalb können ihn nur Administratoren löschen.",
        "It contains protected folders, so only administrators can delete it.",
    ];

    /// Geschützte Ordner (und Ordner mit geschützten darin) legen nur Administratoren in den
    /// Papierkorb, auch Bearbeiter mit "darf ändern" nicht; das Bereinigen eines Bearbeiters lässt
    /// sie liegen. Endgültig entfernt nimmt der Ordner seine Freigaben und seinen Eintrag in
    /// `rekey_pending` mit.
    #[test]
    fn only_admins_bin_protected_folders() {
        let o = org(&[("d", Role::Editor)]);
        let d = o.open("d");
        let s = &o.admin;
        let x = folder(s, ROOT_FOLDER, "X");
        let a = folder(s, &x.id, "A");
        let mut inner = folder(s, &a.id, "Innen");
        s.set_folder_access(&a.id, true, vec![(o.id("d"), true)]).unwrap();
        assert!(d.can_edit_in(&a.id));
        assert!(one_of(PROTECTED_DELETE, d.check_delete_folder(&a.id).err()));
        assert!(one_of(PROTECTED_DELETE_INSIDE, d.check_delete_folder(&x.id).err()));
        let mut binned = d.load_folders().into_iter().find(|f| f.id == a.id).unwrap();
        binned.deleted = true;
        assert!(one_of(PROTECTED_DELETE, d.save_folder(&binned).err()));
        assert!(!s.load_folders().into_iter().find(|f| f.id == a.id).unwrap().deleted);
        assert!(s.check_delete_folder(&a.id).is_ok() && s.check_delete_folder(&x.id).is_ok());
        // Der Administrator legt A in den Papierkorb; Bearbeiter bereinigen daran vorbei
        s.save_folder(&binned).unwrap();
        let mut plain = folder(s, ROOT_FOLDER, "Frei");
        plain.deleted = true;
        d.save_folder(&plain).unwrap();
        assert_eq!(d.purge_deleted().unwrap(), 1);
        assert!(sees(s, &a.id) && !sees(s, &plain.id));
        // Endgültig weg: samt Freigaben und Eintrag in `rekey_pending`
        let db = || rusqlite::Connection::open(&o.path).unwrap();
        let pending = serde_json::to_string(&[a.id.clone(), "anderer".to_string()]).unwrap();
        db().execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('rekey_pending', ?1)", [&pending]).unwrap();
        let grants = || -> i64 { db().query_row("SELECT COUNT(*) FROM group_access WHERE folder_id = ?1", [&a.id], |r| r.get(0)).unwrap() };
        assert!(grants() > 0);
        // Samt Unterordner (der liegt im Bereich von A, also vor A entfernen)
        inner.deleted = true;
        s.save_folder(&inner).unwrap();
        assert_eq!(s.purge_deleted().unwrap(), 2);
        assert!(!sees(s, &a.id));
        assert_eq!(grants(), 0);
        let left: String = db().query_row("SELECT value FROM meta WHERE key = 'rekey_pending'", [], |r| r.get(0)).unwrap();
        assert_eq!(left, serde_json::to_string(&["anderer"]).unwrap());
        s.verify_audit().unwrap();
        d.verify_audit().unwrap();
    }

    #[test]
    fn hidden_subfolders_block_delete_and_purge() {
        let o = org(&[("d", Role::Editor)]);
        let d = o.open("d");
        let s = &o.admin;
        let a = folder(s, ROOT_FOLDER, "A");
        let p = folder(s, &a.id, "P");
        s.set_folder_access(&p.id, true, vec![]).unwrap();
        // d sieht P nicht: A löschen geht für d nicht, für den Administrator schon
        assert!(d.check_delete_folder(&a.id).is_err());
        assert!(s.check_delete_folder(&a.id).is_ok());
        let mut gone = d.load_folders().into_iter().find(|f| f.id == a.id).unwrap();
        gone.deleted = true;
        assert!(d.save_folder(&gone).is_err());
        assert!(!s.load_folders().into_iter().find(|f| f.id == a.id).unwrap().deleted);
        // A im Papierkorb, P noch nicht: P zeigt weiter auf A, also bleibt A beim Bereinigen
        s.save_folder(&gone).unwrap();
        assert_eq!(d.purge_deleted().unwrap(), 0);
        assert_eq!(s.purge_deleted().unwrap(), 0);
        assert!(sees(s, &a.id));
        let mut pg = s.load_folders().into_iter().find(|f| f.id == p.id).unwrap();
        pg.deleted = true;
        s.save_folder(&pg).unwrap();
        assert_eq!(s.purge_deleted().unwrap(), 2);
        assert!(!sees(s, &a.id) && !sees(s, &p.id));
        // Ein Ordner, der Bereich von Zugangsdaten ist, bleibt ebenso
        let mut q = folder(s, ROOT_FOLDER, "Q");
        let mut g = Credential::new(Protocol::Rdp, true);
        g.scope = q.id.clone();
        s.save_credential(&g).unwrap();
        q.deleted = true;
        s.save_folder(&q).unwrap();
        assert_eq!(s.purge_deleted().unwrap(), 0);
        s.delete_credential(&g.id).unwrap();
        assert_eq!(s.purge_deleted().unwrap(), 1);
        s.verify_audit().unwrap();
    }
}
