//! Früherer Stand der offenen Datenbank (vom Server aufgehobene Fassung oder Sicherung), nur zum
//! Lesen: was seitdem fehlt, im Papierkorb liegt oder geändert ist (`compare`), und einzelne
//! Einträge daraus zurückholen (`restore`). Zurückgeholt wird als gewöhnliche Änderung in einem
//! Vorgang. Die ganze Fassung einzuspielen ginge am Server nicht: alle Programme lehnten den
//! älteren Stand als Rückspiel ab.

use crate::app::App;
use crate::dbfile::audit::changed_labels;
use crate::dbfile::crypto::SecretKey;
use crate::dbfile::file::{DbFile, Login};
use crate::dbfile::local::LocalState;
use crate::dbfile::store::FileStore;
use crate::i18n::{t, tf};
use crate::model::*;
use crate::store::{FileOps, Store};
use std::collections::HashSet;
use std::path::Path;

/// Womit der Stand aufgeht: der Schlüssel der jetzigen Anmeldung, oder das Kennwort von damals.
pub enum Key {
    Kek(SecretKey),
    Login(Login),
}

#[derive(Clone, Default)]
pub struct OldState {
    pub folders: Vec<Folder>,
    pub conns: Vec<Connection>,
    pub creds: Vec<Credential>,
    pub profiles: Vec<SettingProfile>,
    /// Geschützte Ordner (Kennung klein), ohne persönliche Bereiche
    protected: HashSet<String>,
    /// Der persönliche Bereich des Kontos
    personal: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Kind {
    Folder,
    Conn,
    Cred,
    Profile,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Why {
    /// gibt es nicht mehr
    Gone,
    /// liegt im Papierkorb, selbst oder mit einem Ordner darüber
    Trash,
    /// anderer Inhalt, mit den Namen der Felder
    Changed(Vec<String>),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Item {
    pub kind: Kind,
    pub id: String,
    pub name: String,
    /// Ordner darüber im früheren Stand
    pub path: String,
    pub why: Why,
}

fn by_id<'a, T>(list: &'a [T], id: &str, key: fn(&T) -> &str) -> Option<&'a T> {
    list.iter().find(|x| same_id(key(x), id))
}

impl OldState {
    /// Liest die Datei `path` (eine eigene Kopie) mit dem Konto `user`.
    pub fn load(path: &Path, user: &str, key: &Key) -> Result<OldState, crate::fault::Fault> {
        let file = match key {
            Key::Kek(k) => DbFile::open_with_kek(path, user, k)?,
            Key::Login(l) => DbFile::open_without_otp(path, user, l)?.0,
        };
        let personal = file.personal_area();
        let store = FileStore::new(file, LocalState::open_memory());
        let folders = store.load_folders();
        let protected = folders
            .iter()
            .filter(|f| FileOps::owner_of(&store, &f.id).is_none() && FileOps::folder_access(&store, &f.id).is_some_and(|a| a.restricted))
            .map(|f| f.id.to_lowercase())
            .collect();
        Ok(OldState { protected, personal, conns: store.load_connections(), creds: store.load_credentials(), profiles: store.load_settings(), folders })
    }

    fn folder(&self, id: &str) -> Option<&Folder> {
        by_id(&self.folders, id, |f| &f.id)
    }

    fn cred(&self, id: &str) -> Option<&Credential> {
        by_id(&self.creds, id, |c| &c.id)
    }

    fn profile(&self, id: &str) -> Option<&SettingProfile> {
        by_id(&self.profiles, id, |p| &p.id)
    }

    /// Ordner `id` und alles darüber, von innen nach außen, ohne die Wurzel.
    fn chain(&self, id: &str) -> Vec<&Folder> {
        let mut out: Vec<&Folder> = Vec::new();
        let mut cur = id;
        while let Some(f) = self.folder(cur).filter(|f| !same_id(&f.id, ROOT_FOLDER) && out.len() < 64) {
            out.push(f);
            cur = &f.parent;
        }
        out
    }

    fn path(&self, id: &str) -> String {
        self.chain(id).iter().rev().map(|f| f.title()).collect::<Vec<_>>().join(" / ")
    }

    /// Der geschützte Ordner oder persönliche Bereich, in dem `folder` damals lag.
    fn closed_area(&self, folder: &str) -> Option<&Folder> {
        self.chain(folder).into_iter().find(|f| self.protected.contains(&f.id.to_lowercase()) || self.is_personal(&f.id))
    }

    fn is_personal(&self, id: &str) -> bool {
        self.personal.as_deref().is_some_and(|p| same_id(p, id))
    }
}

/// Was im früheren Stand da war und jetzt fehlt oder anders ist, nach Ordner und Name. Eigene
/// Anmeldedaten und Einstellungen einer Verbindung zählen zu ihr.
pub fn compare(app: &App, old: &OldState) -> Vec<Item> {
    let mut out = Vec::new();
    // Damals schon im Papierkorb: kein Stand, den man zurückhaben will
    let binned = |parent: &str| old.chain(parent).iter().any(|f| f.deleted);
    let gone_now = |deleted: bool, parent: &str| deleted || app.ancestors(parent).iter().any(|f| f.deleted);
    let state = |now: Option<(bool, &str)>, fields: &dyn Fn() -> Vec<String>| match now {
        None => Some(Why::Gone),
        Some((deleted, parent)) if gone_now(deleted, parent) => Some(Why::Trash),
        Some(_) => Some(fields()).filter(|f| !f.is_empty()).map(Why::Changed),
    };
    for f in old.folders.iter().filter(|f| !f.deleted && !same_id(&f.id, ROOT_FOLDER) && !old.is_personal(&f.id) && !binned(&f.parent)) {
        let now = app.folder(&f.id);
        if let Some(why) = state(now.map(|n| (n.deleted, n.parent.as_str())), &|| now.map(|n| changed_labels(f, n)).unwrap_or_default()) {
            out.push(Item { kind: Kind::Folder, id: f.id.clone(), name: f.name.clone(), path: old.path(&f.parent), why });
        }
    }
    for c in old.conns.iter().filter(|c| !c.deleted && !binned(&c.parent)) {
        let now = app.conn(&c.id);
        let fields = || {
            let Some(n) = now else { return Vec::new() };
            let mut v = changed_labels(c, n);
            // Eigene Anmeldedaten und Einstellungen: ihr Inhalt, nicht nur der Verweis
            if let (Some(a), Some(b)) = (c.credential.as_deref().and_then(|i| old.cred(i)), n.credential.as_deref().and_then(|i| app.cred(i))) {
                if !a.is_group && same_id(&a.id, &b.id) {
                    v.extend(changed_labels(a, b));
                }
            }
            if let (Some(a), Some(b)) = (c.setting.as_deref().and_then(|i| old.profile(i)), n.setting.as_deref().and_then(|i| app.profile(i))) {
                if !a.is_group && same_id(&a.id, &b.id) && !changed_labels(a, b).is_empty() {
                    v.push(t("Einstellungen", "Settings").into());
                }
            }
            let mut seen = HashSet::new();
            v.retain(|x| seen.insert(x.clone()));
            v
        };
        if let Some(why) = state(now.map(|n| (n.deleted, n.parent.as_str())), &fields) {
            out.push(Item { kind: Kind::Conn, id: c.id.clone(), name: c.name.clone(), path: old.path(&c.parent), why });
        }
    }
    for c in old.creds.iter().filter(|c| c.is_group) {
        let now = app.cred(&c.id);
        if let Some(why) = state(now.map(|_| (false, ROOT_FOLDER)), &|| now.map(|n| changed_labels(c, n)).unwrap_or_default()) {
            out.push(Item { kind: Kind::Cred, id: c.id.clone(), name: c.name.clone(), path: old.path(&c.scope), why });
        }
    }
    for p in old.profiles.iter().filter(|p| p.is_group) {
        let now = app.profile(&p.id);
        if let Some(why) = state(now.map(|_| (false, ROOT_FOLDER)), &|| now.map(|n| changed_labels(p, n)).unwrap_or_default()) {
            out.push(Item { kind: Kind::Profile, id: p.id.clone(), name: p.name.clone(), path: old.path(&p.scope), why });
        }
    }
    let rank = |k: Kind| match k {
        Kind::Folder => 0,
        Kind::Conn => 1,
        Kind::Cred => 2,
        Kind::Profile => 3,
    };
    out.sort_by_cached_key(|i| (rank(i.kind) / 2, i.path.to_lowercase(), rank(i.kind), i.name.to_lowercase()));
    out
}

/// Holt die gewählten Einträge zurück, alle oder keinen. Was sie brauchen, kommt mit: Ordner
/// darüber und zugeordnete Gruppenanmeldedaten und Gruppeneinstellungen, die es nicht mehr gibt.
/// Vorhandenes bleibt in seinem jetzigen Ordner. Ein geschützter Ordner, der ganz weg ist, entsteht
/// wieder geschützt, vorerst nur für Administratoren. Rückgabe: Namen solcher Ordner.
pub fn restore(app: &mut App, old: &OldState, picks: &[(Kind, String)]) -> Result<Vec<String>, String> {
    app.grouped(|app| {
        let mut r = Restore { app, old, locked: Vec::new() };
        for (kind, id) in picks {
            match kind {
                Kind::Folder => r.folder(id, true)?,
                Kind::Conn => r.conn(id)?,
                Kind::Cred => r.group_cred(id, None, true)?,
                Kind::Profile => r.group_profile(id, None, true)?,
            }
        }
        Ok(r.locked)
    })
    .map_err(String::from)
}

struct Restore<'a> {
    app: &'a mut App,
    old: &'a OldState,
    locked: Vec<String>,
}

impl Restore<'_> {
    fn ok(saved: bool, name: &str) -> Result<(), String> {
        // Den Grund merkt sich der Vorgang selbst (`App::grouped`), dieser Text steht nur, wenn er fehlt
        saved.then_some(()).ok_or_else(|| tf("\"{}\" ließ sich nicht zurückholen.", "\"{}\" could not be brought back.", &[name]))
    }

    /// Ordner `id` samt allen darüber da und nicht im Papierkorb. `content`: auch seinen Inhalt
    /// von damals.
    fn folder(&mut self, id: &str, content: bool) -> Result<(), String> {
        if same_id(id, ROOT_FOLDER) {
            return Ok(());
        }
        let was = self.old.folder(id);
        if let Some(now) = self.app.folder(id).cloned() {
            self.folder(&now.parent, false)?;
            let mut f = match was.filter(|_| content) {
                Some(o) => Folder { parent: now.parent.clone(), sorting: now.sorting, expanded: now.expanded, taken_over: now.taken_over, ..o.clone() },
                None if now.deleted => now,
                None => return Ok(()),
            };
            f.deleted = false;
            if content {
                self.refs(&mut f)?;
            }
            let name = f.name.clone();
            return Self::ok(self.app.save_folder(f), &name);
        }
        let Some(mut f) = was.cloned() else {
            return Err(t("Der Ordner dazu fehlt auch im früheren Stand.", "The folder for it is missing in the earlier state too.").into());
        };
        if self.old.is_personal(id) {
            return Err(t("Den persönlichen Bereich dazu gibt es nicht mehr.", "The personal area for it no longer exists.").into());
        }
        self.folder(&f.parent, false)?;
        f.deleted = false;
        let name = f.name.clone();
        let refs = (std::mem::take(&mut f.credentials), std::mem::take(&mut f.settings));
        Self::ok(self.app.save_folder(f.clone()), &name)?;
        // Erst schützen, dann füllen: sein Inhalt war nie für alle bestimmt
        if self.old.protected.contains(&id.to_lowercase()) {
            let ops = self.app.db.file().ok_or_else(|| t("Keine Datenbank geöffnet.", "No database open.").to_string())?;
            let me = ops.me().id;
            ops.set_folder_access(id, true, vec![(me, true)])?;
            self.locked.push(name.clone());
        }
        if !refs.0.is_empty() || !refs.1.is_empty() {
            (f.credentials, f.settings) = refs;
            self.refs(&mut f)?;
            Self::ok(self.app.save_folder(f), &name)?;
        }
        Ok(())
    }

    /// Der Inhalt von damals aus einem geschützten Ordner kommt nur dorthin zurück: läge der Eintrag
    /// heute anderswo, bekämen ihn andere zu sehen.
    fn same_audience(&self, name: &str, then: &str, now: &str) -> Result<(), String> {
        match self.old.closed_area(then) {
            Some(a) if !self.app.ancestors(now).iter().any(|f| same_id(&f.id, &a.id)) => Err(tf(
                "\"{}\" lag damals im geschützten Ordner \"{}\" und liegt jetzt außerhalb. Bitte erst dorthin zurückverschieben, sonst sähen andere den damaligen Inhalt.",
                "\"{}\" was in the protected folder \"{}\" then and is outside it now. Please move it back there first, otherwise others would see the content of that time.",
                &[name, &a.name],
            )),
            _ => Ok(()),
        }
    }

    /// Zuordnungen eines Ordners: fehlende Gruppeneinträge mitholen, was nicht (mehr) hierher passt,
    /// weglassen.
    fn refs(&mut self, f: &mut Folder) -> Result<(), String> {
        for id in f.credentials.clone() {
            self.group_cred(&id, Some(&f.id), false)?;
        }
        for id in f.settings.clone() {
            self.group_profile(&id, Some(&f.id), false)?;
        }
        f.credentials.retain(|i| self.app.cred(i).is_some_and(|x| self.app.in_scope(&x.scope, &f.id)));
        f.settings.retain(|i| self.app.profile(i).is_some_and(|x| self.app.in_scope(&x.scope, &f.id)));
        Ok(())
    }

    fn conn(&mut self, id: &str) -> Result<(), String> {
        let Some(mut c) = self.old.conns.iter().find(|c| same_id(&c.id, id)).cloned() else { return Ok(()) };
        match self.app.conn(id).cloned() {
            Some(now) => {
                self.same_audience(&c.name, &c.parent, &now.parent)?;
                c = Connection {
                    parent: now.parent,
                    sorting: now.sorting,
                    last_connection: now.last_connection,
                    last_con_time: now.last_con_time,
                    con_time: now.con_time,
                    last_user: now.last_user,
                    ..c
                };
            }
            None => (c.last_connection, c.last_user, c.last_con_time, c.con_time) = (None, String::new(), 0, 0),
        }
        self.folder(&c.parent, false)?;
        if let Some(i) = c.credential.clone() {
            match self.old.cred(&i).filter(|x| !x.is_group).cloned() {
                Some(own) => Self::ok(self.app.save_cred(Credential { scope: c.parent.clone(), ..own }), &c.name)?,
                None => self.group_cred(&i, Some(&c.parent), false)?,
            }
            c.credential = c.credential.filter(|i| self.app.cred(i).is_some_and(|x| !x.is_group || self.app.in_scope(&x.scope, &c.parent)));
        }
        if let Some(i) = c.setting.clone() {
            match self.old.profile(&i).filter(|x| !x.is_group).cloned() {
                Some(own) => Self::ok(self.app.save_profile(SettingProfile { scope: c.parent.clone(), ..own }), &c.name)?,
                None => self.group_profile(&i, Some(&c.parent), false)?,
            }
            c.setting = c.setting.filter(|i| self.app.profile(i).is_some_and(|x| !x.is_group || self.app.in_scope(&x.scope, &c.parent)));
        }
        c.deleted = false;
        let name = c.name.clone();
        Self::ok(self.app.save_conn(c), &name)
    }

    /// Bereich, in dem ein Gruppeneintrag steht: der jetzige, sonst immer der von damals. `None`: er
    /// wird nur für den Ordner `user` gebraucht und gälte dort nicht mehr.
    fn scope(&mut self, name: &str, now: Option<String>, was: &str, user: Option<&str>) -> Result<Option<String>, String> {
        if let Some(now) = now {
            self.same_audience(name, was, &now)?;
            return Ok(Some(now));
        }
        match user {
            Some(u) if !self.app.in_scope(was, u) => return Ok(None),
            Some(_) => {}
            None => self.folder(was, false)?,
        }
        Ok(Some(was.to_string()))
    }

    /// `content`: auch Vorhandenes auf den Inhalt von damals setzen, sonst nur holen, was fehlt.
    fn group_cred(&mut self, id: &str, user: Option<&str>, content: bool) -> Result<(), String> {
        let now = self.app.cred(id).map(|c| c.scope.clone());
        let Some(was) = self.old.cred(id).filter(|_| content || now.is_none()).cloned() else { return Ok(()) };
        let Some(scope) = self.scope(&was.name, now, &was.scope, user)? else { return Ok(()) };
        let name = was.name.clone();
        Self::ok(self.app.save_cred(Credential { scope, ..was }), &name)
    }

    fn group_profile(&mut self, id: &str, user: Option<&str>, content: bool) -> Result<(), String> {
        let now = self.app.profile(id).map(|p| p.scope.clone());
        let Some(was) = self.old.profile(id).filter(|_| content || now.is_none()).cloned() else { return Ok(()) };
        let Some(scope) = self.scope(&was.name, now, &was.scope, user)? else { return Ok(()) };
        let name = was.name.clone();
        Self::ok(self.app.save_profile(SettingProfile { scope, ..was }), &name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Node;
    use crate::testutil::{demo_app, demo_protected};

    fn conn(app: &mut App, parent: &str, name: &str, password: &str) -> Connection {
        let mut own = Credential::new(Protocol::Rdp, false);
        own.password = password.into();
        own.scope = parent.into();
        let mut c = Connection::new(parent, Protocol::Rdp);
        (c.name, c.target, c.credential) = (name.into(), format!("{name}.example.invalid"), Some(own.id.clone()));
        assert!(app.save_cred(own) && app.save_conn(c.clone()));
        c
    }

    /// Kopie des jetzigen Stands, gelesen wie ein früherer.
    fn snapshot(app: &App, key: &Key) -> OldState {
        let copy = crate::backup::temp_file("oldstate-test");
        app.db.file().unwrap().vacuum_into(&copy.0).unwrap();
        OldState::load(&copy.0, &app.db.file().unwrap().me().username, key).unwrap()
    }

    /// Anmeldung der Demo (sie merkt sich keinen Kontoschlüssel)
    fn demo_key() -> Key {
        Key::Login(Login { password: crate::app::DEMO_PASSWORD.into(), ..Default::default() })
    }

    fn whys(app: &App, old: &OldState) -> Vec<(String, Why)> {
        compare(app, old).into_iter().map(|i| (i.name, i.why)).collect()
    }

    /// Gelöscht und bereinigt, im Papierkorb, geändert: alles kommt mit Inhalt zurück, danach gibt es
    /// keinen Unterschied mehr. Neueres bleibt unberührt.
    #[test]
    fn brings_back_gone_binned_and_changed() {
        let (_g, mut app) = demo_app("oldstate", None);
        let f = Folder::new(ROOT_FOLDER, "Kunden");
        assert!(app.save_folder(f.clone()));
        let mut group = Credential::new(Protocol::Rdp, true);
        (group.name, group.password) = ("Kundendienst".into(), "gruppe-alt".into());
        assert!(app.save_cred(group.clone()));
        let gone = conn(&mut app, &f.id, "weg", "eigenes-alt");
        let mut shared = conn(&mut app, &f.id, "gruppe", "x");
        shared.credential = Some(group.id.clone());
        assert!(app.save_conn(shared.clone()));
        let binned = conn(&mut app, ROOT_FOLDER, "korb", "y");
        let mut changed = conn(&mut app, ROOT_FOLDER, "anders", "vorher");
        let old = snapshot(&app, &demo_key());
        assert_eq!(whys(&app, &old), [], "gleich");

        app.delete_node(&Node::Folder(f.id.clone()));
        app.db.purge_deleted().unwrap();
        app.delete_cred(&group.id);
        app.reload_all();
        app.delete_node(&Node::Conn(binned.id.clone()));
        changed.target = "neu.example.invalid".into();
        assert!(app.save_conn(changed.clone()));
        let mut own = app.cred(changed.credential.as_deref().unwrap()).unwrap().clone();
        own.password = "nachher".into();
        assert!(app.save_cred(own));
        let newer = conn(&mut app, ROOT_FOLDER, "neuer", "bleibt");

        let v = whys(&app, &old);
        let why = |n: &str| v.iter().find(|x| x.0 == n).map(|x| x.1.clone());
        assert_eq!((why("Kunden"), why("weg"), why("Kundendienst")), (Some(Why::Gone), Some(Why::Gone), Some(Why::Gone)));
        assert_eq!(why("korb"), Some(Why::Trash));
        assert_eq!(why("anders"), Some(Why::Changed(vec!["Ziel".into(), "Kennwort".into()])));
        assert_eq!(why("neuer"), None);

        // Nur die Verbindungen: Ordner und Gruppenanmeldedaten kommen von selbst mit
        let picks: Vec<_> = [&gone, &shared, &binned, &changed].iter().map(|c| (Kind::Conn, c.id.clone())).collect();
        assert_eq!(restore(&mut app, &old, &picks), Ok(vec![]));
        app.reload_all();
        assert_eq!(whys(&app, &old), []);
        let pw = |app: &App, c: &Connection| app.cred(app.conn(&c.id).unwrap().credential.as_deref().unwrap()).unwrap().password.clone();
        assert_eq!((pw(&app, &gone), pw(&app, &shared), pw(&app, &changed)), ("eigenes-alt".into(), "gruppe-alt".into(), "vorher".into()));
        assert!(app.conn(&newer.id).is_some());
    }

    /// Ein geschützter Ordner, der ganz weg ist, kommt geschützt wieder, nur für Administratoren, nie
    /// offen für alle.
    #[test]
    fn protected_folder_comes_back_protected() {
        let (_g, mut app) = demo_app("oldstate-schutz", None);
        let f = demo_protected(&app).expect("geschützter Ordner");
        let c = app.conns.iter().find(|c| same_id(&c.parent, &f.id)).expect("Verbindung darin").clone();
        let before = app.db.file().unwrap().folder_access(&f.id).unwrap().members.len();
        let old = snapshot(&app, &demo_key());
        app.delete_node(&Node::Folder(f.id.clone()));
        // Sonst hielten seine Gruppenanmeldedaten den Ordner fest
        for id in app.creds.iter().filter(|c| c.is_group && same_id(&c.scope, &f.id)).map(|c| c.id.clone()).collect::<Vec<_>>() {
            app.delete_cred(&id);
        }
        app.db.purge_deleted().unwrap();
        app.reload_all();
        assert!(app.folder(&f.id).is_none() && app.conn(&c.id).is_none());
        assert_eq!(restore(&mut app, &old, &[(Kind::Conn, c.id.clone())]), Ok(vec![f.name.clone()]));
        app.reload_all();
        assert!(app.conn(&c.id).is_some() && app.is_protected(&f.id));
        let now = app.db.file().unwrap().folder_access(&f.id).unwrap();
        assert!(now.restricted && now.members.len() < before, "nur Administratoren: {now:?}");
        // Seine Gruppenanmeldedaten sind mit ihm wieder da, in seinem Bereich
        let rz = app.creds.iter().find(|c| c.name == "RZ-Admin").expect("mitgeholt");
        assert!(same_id(&rz.scope, &f.id));
    }

    /// Aus dem geschützten Ordner in einen offenen verschoben: der Inhalt von damals kommt dort nicht
    /// an, sonst läse ihn jeder. Der Vorgang ändert dann gar nichts.
    #[test]
    fn protected_content_never_lands_outside() {
        let (_g, mut app) = demo_app("oldstate-ausserhalb", None);
        let f = demo_protected(&app).expect("geschützter Ordner");
        let c = conn(&mut app, &f.id, "geheim", "damals");
        let binned = conn(&mut app, ROOT_FOLDER, "korb", "y");
        let old = snapshot(&app, &demo_key());
        app.db.file().unwrap().move_connection(&c.id, ROOT_FOLDER, 0).unwrap();
        app.reload_all();
        let mut own = app.cred(c.credential.as_deref().unwrap()).unwrap().clone();
        own.password = "heute".into();
        assert!(app.save_cred(own));
        app.delete_node(&Node::Conn(binned.id.clone()));
        let err = restore(&mut app, &old, &[(Kind::Conn, binned.id.clone()), (Kind::Conn, c.id.clone())]).unwrap_err();
        assert!(err.contains("geheim") && err.contains(&f.name), "{err}");
        assert_eq!(app.cred(c.credential.as_deref().unwrap()).unwrap().password, "heute");
        assert!(app.conn(&binned.id).unwrap().deleted, "alle oder keinen");
    }

    /// Nach einem Kennwortwechsel geht der frühere Stand nur mit dem Kennwort von damals auf.
    #[test]
    fn old_password_opens_old_state() {
        let (_g, app) = demo_app("oldstate-kennwort", None);
        let copy = crate::backup::temp_file("oldstate-kennwort");
        app.db.file().unwrap().vacuum_into(&copy.0).unwrap();
        let user = app.db.file().unwrap().me().username;
        let with = |pw: &str| OldState::load(&copy.0, &user, &Key::Login(Login { password: pw.into(), keyfile: None, ..Default::default() })).map(|o| o.conns.len());
        let wrong = Key::Kek(SecretKey([7; 32]));
        assert_eq!(OldState::load(&copy.0, &user, &wrong).err().map(|f| f.kind), Some(crate::fault::Kind::BadLogin));
        assert!(with("falsch").is_err());
        assert!(with(crate::app::DEMO_PASSWORD).unwrap() > 0);
    }
}
