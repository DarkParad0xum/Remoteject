//! Superadmin, das Notfallkonto der Firma, der Teil in der Datei: ein normales
//! Administrator-Konto `superadmin` mit Kennwort und Schlüsseldatei, dazu der Eintrag
//! `meta.superadmin`, unterschrieben mit dem Signierschlüssel der Notfalldatei. Anlegen
//! (`activate_superadmin`) und neu einrichten (`reset_superadmin`) gehen nur mit der aktuellen
//! Notfalldatei; andere Konten ändern das Konto nicht (`refuse_superadmin` in `accounts.rs`).
//!
//! Eintrag: JSON `{"id", "gen", "auth", "sig"}`, `auth` und `sig` hex.
//! - `auth` = `sha256("rdpm-superadmin-auth", salt, wrapped_key)` des Kontos, wie sie mit dem
//!   Eintrag geschrieben wurden (bindet das Neu-Einrichten an genau diese Anmeldedaten)
//! - `sig` = Ed25519 mit dem Notfall-Signierschlüssel über
//!   `sha256("rdpm-superadmin", db_id, id, gen als u64 little-endian, auth)`, `db_id` aus `meta`
//!   (`crypto::sha256` stellt jedem Teil seine Länge voran)
//! - `gen` beginnt bei 1 und steigt mit jedem Neu-Einrichten
//!
//! Gültig ist der Eintrag, wenn `sig` mit `sign` aus `meta.escrow` prüft, unabhängig davon, ob
//! der Notfallschlüssel gerade als bestätigt gilt (`admin_sig`). Ohne Server schützt nur das
//! Programm.

use crate::fault::Fault;
use ed25519_dalek::SigningKey;
use rusqlite::{params, Connection, OptionalExtension};

use crate::dbfile::accounts::{check_password_len, grant_admin};
use crate::dbfile::crypto;
use crate::dbfile::escrow::{file_mismatch, not_set_up, parse_escrow_file, read_stored, EscrowSecret};
use crate::dbfile::file::{
    from_hex, key_endorsement_msg, now_string, read_db_id, read_kdf, sql_err, to_hex, user_state_tag, wrap_for_user, AccountState, DbFile, Role,
};
use crate::i18n::t;

const USERNAME: &str = "superadmin";
const DISPLAY: &str = "Superadmin";

/// Anzeige für Sicherheit > Superadmin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuperadminInfo {
    /// Konto-ID laut Eintrag, leer wenn er sich nicht lesen lässt
    pub id: String,
    /// `sig` prüft mit `sign` aus `meta.escrow`; sonst gibt es keinen Schutz
    pub valid: bool,
    pub gen: u64,
}

/// `meta.superadmin`, gelesen. Was sich nicht lesen lässt, bleibt leer (und ist ungültig).
struct Entry {
    id: String,
    gen: u64,
    auth: Vec<u8>,
    sig: Vec<u8>,
}

fn read_entry(conn: &Connection) -> Result<Option<Entry>, Fault> {
    let json: Option<String> = conn.query_row("SELECT value FROM meta WHERE key='superadmin'", [], |r| r.get(0)).optional().map_err(sql_err)?;
    let Some(json) = json else { return Ok(None) };
    let v: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
    let hex = |k: &str| v[k].as_str().and_then(from_hex).unwrap_or_default();
    Ok(Some(Entry { id: v["id"].as_str().unwrap_or_default().to_string(), gen: v["gen"].as_u64().unwrap_or(0), auth: hex("auth"), sig: hex("sig") }))
}

fn write_entry(tx: &Connection, e: &Entry) -> Result<(), Fault> {
    let json = serde_json::json!({ "id": e.id, "gen": e.gen, "auth": to_hex(&e.auth), "sig": to_hex(&e.sig) });
    tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('superadmin', ?1)", params![json.to_string()]).map_err(sql_err)?;
    Ok(())
}

/// Bindet den Eintrag an die Anmeldedaten des Kontos (`users.salt`, `users.wrapped_key`).
fn auth_of(salt: &[u8], wrapped_key: &[u8]) -> Vec<u8> {
    crypto::sha256(&[b"rdpm-superadmin-auth", salt, wrapped_key])
}

/// Was der Notfall-Signierschlüssel unterschreibt.
fn entry_msg(db_id: &str, id: &str, gen: u64, auth: &[u8]) -> Vec<u8> {
    crypto::sha256(&[b"rdpm-superadmin", db_id.as_bytes(), id.as_bytes(), &gen.to_le_bytes(), auth])
}

/// Eintrag für `id` und `gen`, unterschrieben mit `sign`.
fn signed(conn: &Connection, sign: &SigningKey, id: &str, gen: u64, auth: Vec<u8>) -> Result<Entry, Fault> {
    let sig = crypto::sign(sign, &entry_msg(&read_db_id(conn)?, id, gen, &auth));
    Ok(Entry { id: id.to_string(), gen, auth, sig })
}

/// Prüft `sig` mit `sign` aus `meta.escrow` in `conn`. Ohne Notfallschlüssel ungültig.
fn is_valid(conn: &Connection, e: &Entry) -> Result<bool, Fault> {
    let Some(s) = read_stored(conn)? else { return Ok(false) };
    if e.id.is_empty() || e.gen == 0 {
        return Ok(false);
    }
    Ok(crypto::verify(&s.sign_pub, &entry_msg(&read_db_id(conn)?, &e.id, e.gen, &e.auth), &e.sig))
}

/// Passen beide Schlüssel der Notfalldatei zu `meta.escrow` in `conn`?
fn check_escrow(conn: &Connection, esc: &EscrowSecret) -> Result<(), Fault> {
    let s = read_stored(conn)?.ok_or_else(not_set_up)?;
    if esc.box_pub() != s.box_pub || esc.sign_pub() != s.sign_pub {
        return Err(file_mismatch().into());
    }
    Ok(())
}

fn check_keyfile(keyfile_hash: &[u8]) -> Result<(), Fault> {
    if keyfile_hash.is_empty() {
        return Err(t("Die Schlüsseldatei fehlt.", "The key file is missing.").into());
    }
    Ok(())
}

/// Ist `id` das Konto `superadmin`, nicht entfernt? Sonst richtet `reset_superadmin` nichts ein:
/// ein untergeschobener Eintrag soll kein anderes Konto übernehmen.
fn check_account(conn: &Connection, id: &str) -> Result<(), Fault> {
    let name: Option<String> =
        conn.query_row("SELECT username FROM users WHERE id = ?1 AND removed = 0", params![id], |r| r.get(0)).optional().map_err(sql_err)?;
    if !name.is_some_and(|n| n.eq_ignore_ascii_case(USERNAME)) {
        return Err(t(
            "Der Superadmin-Eintrag zeigt auf kein Konto \"superadmin\".",
            "The superadmin entry does not point to an account \"superadmin\".",
        )
        .into());
    }
    Ok(())
}

/// Fehlertext, wenn ein anderes Konto den Superadmin ändern will.
pub(super) fn superadmin_protected() -> String {
    t(
        "Das Notfallkonto der Firma (Superadmin) ändert nur es selbst. Neu eingerichtet wird es über Sicherheit > Superadmin neu einrichten… mit der Notfalldatei.",
        "Only the company's emergency account (superadmin) can change itself. It is set up again via Security > Set up superadmin again… with the emergency key file.",
    )
    .into()
}

/// Fehlertext, wenn der Superadmin herabgestuft oder gesperrt werden soll, auch von ihm selbst.
pub(super) fn superadmin_stays() -> String {
    t("Der Superadmin bleibt immer aktiver Administrator.", "The superadmin always remains an active administrator.").into()
}

/// Fehlertext, wenn der Superadmin seine Schlüsseldatei abschalten will.
pub(super) fn superadmin_keyfile() -> String {
    t(
        "Für den Superadmin ist die Schlüsseldatei Pflicht. Austauschen geht, abschalten nicht.",
        "A key file is mandatory for the superadmin. It can be replaced, but not turned off.",
    )
    .into()
}

/// Fehlertext und Hinweis in "Rechte am Ordner", wenn der Superadmin aus einem geschützten Ordner
/// herausgenommen werden soll.
pub fn superadmin_in_folders() -> String {
    t(
        "Der Superadmin bleibt in geschützten Ordnern, er ist das Notfallkonto der Firma.",
        "The superadmin stays in protected folders, it is the company's emergency account.",
    )
    .into()
}

/// Konto-ID des Superadmin laut gültigem Eintrag in `conn` (auch innerhalb eines Schreibvorgangs).
pub(super) fn protected_superadmin_in(conn: &Connection) -> Result<Option<String>, Fault> {
    let Some(e) = read_entry(conn)? else { return Ok(None) };
    Ok(is_valid(conn, &e)?.then_some(e.id))
}

fn exists() -> Fault {
    t(
        "Es gibt schon einen Superadmin. Neue Anmeldedaten bekommt er über Superadmin neu einrichten….",
        "There already is a superadmin. New credentials are set via Set up superadmin again….",
    )
    .into()
}

fn missing() -> Fault {
    t("Es gibt noch keinen Superadmin.", "There is no superadmin yet.").into()
}

impl DbFile {
    /// Eintrag `meta.superadmin`; `None`, wenn es keinen gibt. Lesefehler: `None`.
    pub fn superadmin_info(&self) -> Option<SuperadminInfo> {
        let e = read_entry(self.conn()).ok().flatten()?;
        let valid = is_valid(self.conn(), &e).unwrap_or(false);
        Some(SuperadminInfo { id: e.id, valid, gen: e.gen })
    }

    /// Ist `user_id` der Superadmin laut gültigem Eintrag? Nur dann ist das Konto geschützt.
    pub fn is_protected_superadmin(&self, user_id: &str) -> bool {
        self.superadmin_info().is_some_and(|i| i.valid && i.id == user_id)
    }

    /// Fehler, wenn ein anderes Konto als der Superadmin selbst ihn ändern will.
    pub(super) fn refuse_superadmin(&self, user_id: &str) -> Result<(), Fault> {
        if user_id != self.me().id && self.is_protected_superadmin(user_id) {
            return Err(superadmin_protected().into());
        }
        Ok(())
    }

    /// Legt das Konto `superadmin` (Anzeigename "Superadmin", Administrator, aktiv) mit Kennwort
    /// und Schlüsseldatei (Hash aus `keyfile_hash`) an, ohne Pflicht zum Kennwortwechsel, dazu
    /// `meta.superadmin` mit `gen` 1, in einem Schreibvorgang. Nur Administratoren, nur mit der
    /// aktuellen Notfalldatei und nur, solange es keinen Eintrag gibt. Freigaben an geschützten
    /// Team-Ordnern bekommt es wie jeder neue Administrator (`add_user`): alle Ringe des
    /// handelnden. Die Schlüsseldatei schreibt die Oberfläche.
    pub fn activate_superadmin(&self, escrow_file: &[u8], password: &str, keyfile_hash: &[u8]) -> Result<(), Fault> {
        self.require_admin()?;
        let esc = parse_escrow_file(escrow_file)?;
        check_escrow(self.conn(), &esc)?;
        check_password_len(password)?;
        check_keyfile(keyfile_hash)?;
        let id = uuid::Uuid::new_v4().to_string();
        let (nu, _, _, kek) = wrap_for_user(&self.key(), &id, password, read_kdf(self.conn())?, None, Some(keyfile_hash))?;
        let endorsement = crypto::sign(&self.signer(), &key_endorsement_msg(&id, &nu.pubkey));
        let details = format!("{USERNAME} ({DISPLAY}) {}", user_state_tag(Role::Admin, AccountState::Active));
        let (me, now) = (self.me().id, now_string());
        self.write(|tx, ctx| {
            // Unter der Schreibsperre: ein anderer Administrator kann inzwischen gewechselt oder aktiviert haben
            check_escrow(tx, &esc)?;
            if read_entry(tx)?.is_some() {
                return Err(exists());
            }
            let taken: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE username = ?1)", params![USERNAME], |r| r.get(0)).map_err(sql_err)?;
            if taken {
                return Err(t("Diesen Benutzernamen gibt es schon.", "This user name already exists.").into());
            }
            let wrapped_key = ctx.wrap_db_key(&kek, &id);
            tx.execute(
                "INSERT INTO users (id, username, display_name, role, active, must_change, salt, wrapped_key, wrapped_sign,
                                    box_pub, box_sig, wrapped_box, uses_keyfile, required, created_at)
                 VALUES (?1, ?2, ?3, ?4, 1, 0, ?5, ?6, ?7, ?8, ?9, ?10, 1, 0, ?11)",
                params![id, USERNAME, DISPLAY, Role::Admin.code(), nu.salt, wrapped_key, nu.wrapped_sign, nu.box_pub, nu.box_sig, nu.wrapped_box, now],
            )
            .map_err(sql_err)?;
            tx.execute(
                "INSERT INTO user_keys (user_id, pubkey, endorsed_by, endorsement, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, nu.pubkey, me, endorsement, now],
            )
            .map_err(sql_err)?;
            grant_admin(tx, &id, &self.wrap_held_rings(&nu.box_pub, &id)?, &me, &now)?;
            write_entry(tx, &signed(tx, &esc.sign, &id, 1, auth_of(&nu.salt, &wrapped_key))?)?;
            ctx.audit(tx, "Superadmin aktiviert", "Benutzer", &id, &details)
        })
    }

    /// Neue Anmeldedaten für den Superadmin (verlorenes Kennwort oder verlorene Schlüsseldatei):
    /// neue Schlüssel wie beim Zurücksetzen, aber mit Kennwort und Schlüsseldatei statt
    /// Startkennwort und ohne Pflichtwechsel; OTP fällt weg, `gen` steigt. Nur Administratoren,
    /// nur mit der aktuellen Notfalldatei, nicht für das eigene Konto (dafür gibt es Kennwort und
    /// Schlüsseldatei ändern). Geht auch bei einem ungültigen Eintrag, solange er auf das Konto
    /// `superadmin` zeigt: danach gilt er wieder. War das Konto in der Zeit ohne gültigen Eintrag
    /// gesperrt, pausiert oder herabgestuft worden, ist es danach wieder aktiver Administrator;
    /// ändern könnte das sonst niemand mehr.
    pub fn reset_superadmin(&self, escrow_file: &[u8], password: &str, keyfile_hash: &[u8]) -> Result<(), Fault> {
        self.require_admin()?;
        let esc = parse_escrow_file(escrow_file)?;
        check_escrow(self.conn(), &esc)?;
        check_password_len(password)?;
        check_keyfile(keyfile_hash)?;
        let id = read_entry(self.conn())?.ok_or_else(missing)?.id;
        if id == self.me().id {
            return Err(t(
                "Das eigene Konto bitte über \"Eigenes Kennwort ändern\" und die Schlüsseldatei absichern.",
                "Please secure your own account via \"Change own password\" and the key file.",
            )
            .into());
        }
        check_account(self.conn(), &id)?;
        let (nu, _, _, kek) = wrap_for_user(&self.key(), &id, password, read_kdf(self.conn())?, None, Some(keyfile_hash))?;
        let endorsement = crypto::sign(&self.signer(), &key_endorsement_msg(&id, &nu.pubkey));
        let (me, now) = (self.me().id, now_string());
        self.write(|tx, ctx| {
            check_escrow(tx, &esc)?;
            let cur = read_entry(tx)?.ok_or_else(missing)?;
            if cur.id != id {
                return Err(t(
                    "Der Superadmin wurde inzwischen an anderer Stelle geändert. Bitte nochmal versuchen.",
                    "The superadmin was changed elsewhere in the meantime. Please try again.",
                )
                .into());
            }
            check_account(tx, &id)?;
            let active: bool = tx
                .query_row("SELECT role = ?2 AND active = ?3 FROM users WHERE id = ?1", params![id, Role::Admin.code(), AccountState::Active.code()], |r| r.get(0))
                .map_err(sql_err)?;
            // Freigaben an den neuen Box-Schlüssel wie beim Zurücksetzen
            self.rewrap_grants(tx, &id, &nu.box_pub, true)?;
            let wrapped_key = ctx.wrap_db_key(&kek, &id);
            tx.execute(
                "UPDATE users SET salt=?1, wrapped_key=?2, wrapped_sign=?3, must_change=0, box_pub=?4, box_sig=?5, wrapped_box=?6,
                                  uses_keyfile=1, otp_secret=NULL, otp_server=NULL, key_box=NULL WHERE id=?7",
                params![nu.salt, wrapped_key, nu.wrapped_sign, nu.box_pub, nu.box_sig, nu.wrapped_box, id],
            )
            .map_err(sql_err)?;
            tx.execute(
                "INSERT INTO user_keys (user_id, pubkey, endorsed_by, endorsement, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, nu.pubkey, me, endorsement, now],
            )
            .map_err(sql_err)?;
            if !active {
                tx.execute("UPDATE users SET role=?1, active=?2 WHERE id=?3", params![Role::Admin.code(), AccountState::Active.code(), id]).map_err(sql_err)?;
                grant_admin(tx, &id, &self.wrap_held_rings(&nu.box_pub, &id)?, &me, &now)?;
                ctx.audit(tx, "Benutzer geändert", "Benutzer", &id, &format!("{USERNAME}: aktiviert {}", user_state_tag(Role::Admin, AccountState::Active)))?;
            }
            let Some(gen) = cur.gen.checked_add(1) else {
                return Err(t(
                    "Der Superadmin wurde zu oft neu eingerichtet, die Generationszählung ist voll.",
                    "The superadmin has been set up again too often, the generation counter is full.",
                )
                .into());
            };
            write_entry(tx, &signed(tx, &esc.sign, &id, gen, auth_of(&nu.salt, &wrapped_key))?)?;
            ctx.audit(tx, "Superadmin neu eingerichtet", "Benutzer", &id, &format!("{USERNAME} (Generation {gen}, OTP aufgehoben)"))
        })
    }

    /// Unterschreibt `meta.superadmin` in `tx` mit dem neuen Notfall-Signierschlüssel `new_sign`
    /// (Wechseln des Notfallschlüssels, `set_escrow`). Vor dem Schreiben des neuen `meta.escrow`
    /// rufen: neu unterschrieben wird nur ein Eintrag, der mit dem bisherigen gilt, sonst würde ein
    /// untergeschobener Eintrag gültig. `id`, `gen` und `auth` bleiben.
    pub(super) fn resign_superadmin_in(&self, tx: &Connection, new_sign: &SigningKey) -> Result<(), Fault> {
        let Some(e) = read_entry(tx)? else { return Ok(()) };
        if !is_valid(tx, &e)? {
            return Ok(());
        }
        write_entry(tx, &signed(tx, new_sign, &e.id, e.gen, e.auth)?)
    }
}

#[cfg(test)]
mod tests {
    use crate::fault::Kind;
    use super::*;
    use crate::dbfile::crypto;
    use crate::dbfile::escrow::new_escrow_file;
    use crate::dbfile::file::{from_hex, Login, Required, Role};
    use crate::dbfile::local::LocalState;
    use crate::dbfile::rings::tests::{login, one_of, org, sees, Org};
    use crate::dbfile::store::FileStore;
    use crate::model::{Folder, ROOT_FOLDER};
    use crate::store::{FileOps, Store};

    const PW: &str = "superadmin-kennwort-1";
    const PROTECTED: [&str; 2] = [
        "Das Notfallkonto der Firma (Superadmin) ändert nur es selbst. Neu eingerichtet wird es über Sicherheit > Superadmin neu einrichten… mit der Notfalldatei.",
        "Only the company's emergency account (superadmin) can change itself. It is set up again via Security > Set up superadmin again… with the emergency key file.",
    ];
    const FILE_MISMATCH: [&str; 2] = ["Diese Notfalldatei passt nicht zu dieser Datenbank.", "This emergency key file does not match this database."];

    fn db(o: &Org) -> rusqlite::Connection {
        rusqlite::Connection::open(&o.path).unwrap()
    }

    fn kf() -> Vec<u8> {
        crypto::random_bytes(32)
    }

    fn with(pw: &str, keyfile: &[u8]) -> Login {
        Login { password: pw.into(), keyfile: Some(keyfile.to_vec()), ..Default::default() }
    }

    fn open_sa(o: &Org, l: &Login) -> Result<FileStore, Fault> {
        crate::dbfile::file::DbFile::open(&o.path, "superadmin", l).map(|(f, _)| FileStore::new(f, LocalState::open_memory()))
    }

    fn audit_count(o: &Org, action: &str) -> i64 {
        db(o).query_row("SELECT COUNT(*) FROM audit WHERE action = ?1", [action], |r| r.get(0)).unwrap()
    }

    fn entry(o: &Org) -> serde_json::Value {
        let json: String = db(o).query_row("SELECT value FROM meta WHERE key='superadmin'", [], |r| r.get(0)).unwrap();
        serde_json::from_str(&json).unwrap()
    }

    /// Organisation mit Notfallschlüssel und aktiviertem Superadmin: Notfalldatei, Hash der
    /// Schlüsseldatei.
    fn with_superadmin(others: &[(&str, Role)]) -> (Org, Vec<u8>, Vec<u8>) {
        let o = org(others);
        let file = new_escrow_file();
        o.admin.db().set_escrow(&file, None).unwrap();
        let k = kf();
        o.admin.db().activate_superadmin(&file, PW, &k).unwrap();
        (o, file, k)
    }

    #[test]
    fn activate_creates_protected_account() {
        let o = org(&[]);
        let f = o.admin.db();
        // Geschützter Team-Ordner von vorher: der Superadmin bekommt ihn wie jeder neue Admin
        let a = Folder::new(ROOT_FOLDER, "A");
        o.admin.save_folder(&a).unwrap();
        o.admin.set_folder_access(&a.id, true, vec![]).unwrap();
        let file = new_escrow_file();
        f.set_escrow(&file, None).unwrap();
        assert!(f.superadmin_info().is_none());
        let k = kf();
        f.activate_superadmin(&file, PW, &k).unwrap();
        let u = o.admin.users().into_iter().find(|u| u.username == "superadmin").expect("Konto");
        assert_eq!(u.display_name, "Superadmin");
        assert_eq!(u.role, Role::Admin);
        assert!(u.state == crate::dbfile::file::AccountState::Active && u.uses_keyfile && !u.must_change);
        let info = f.superadmin_info().expect("Eintrag");
        assert_eq!(info, SuperadminInfo { id: u.id.clone(), valid: true, gen: 1 });
        assert!(f.is_protected_superadmin(&u.id));
        assert!(!f.is_protected_superadmin(&o.id("admin")));
        // Anmeldung mit Kennwort und Schlüsseldatei, ohne Schlüsseldatei nicht
        assert_eq!(open_sa(&o, &login(PW)).err().unwrap(), Kind::NeedKeyfile);
        assert!(open_sa(&o, &with(PW, &kf())).is_err());
        let sa = open_sa(&o, &with(PW, &k)).unwrap();
        let me = sa.db().me();
        assert_eq!((me.role, me.must_change, me.uses_keyfile), (Role::Admin, false, true));
        assert!(sees(&sa, &a.id), "geschützter Ordner fehlt dem Superadmin");
        assert_eq!(audit_count(&o, "Superadmin aktiviert"), 1);
        // Ein zweites Mal nicht
        let head = f.audit_head();
        assert!(f.activate_superadmin(&file, "anderes-kennwort-1", &kf()).is_err());
        assert_eq!(f.audit_head(), head);
        f.verify_audit().unwrap();
        sa.verify_audit().unwrap();
    }

    #[test]
    fn activate_needs_current_escrow_file() {
        let o = org(&[("ed", Role::Editor)]);
        let f = o.admin.db();
        let head = f.audit_head();
        // Kein Notfallschlüssel eingerichtet
        assert!(one_of(
            ["Es ist kein Notfallschlüssel eingerichtet.", "No emergency key is set up."],
            f.activate_superadmin(&new_escrow_file(), PW, &kf()).err()
        ));
        assert_eq!(f.audit_head(), head);
        let file = new_escrow_file();
        f.set_escrow(&file, None).unwrap();
        let head = f.audit_head();
        // Fremde Notfalldatei
        assert!(one_of(FILE_MISMATCH, f.activate_superadmin(&new_escrow_file(), PW, &kf()).err()));
        // Passender Box-Schlüssel, anderer Signierschlüssel
        let text = String::from_utf8(file.clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let other_sign = crate::dbfile::file::to_hex(&crypto::new_signing_key().to_bytes());
        let mixed = format!("{}\n{}\n{}\n{}\n", lines[0], lines[1], other_sign, lines[3]);
        assert!(one_of(FILE_MISMATCH, f.activate_superadmin(mixed.as_bytes(), PW, &kf()).err()));
        // Kennwort zu kurz
        assert!(f.activate_superadmin(&file, "kurz", &kf()).is_err());
        // Bearbeiter
        let ed = o.open("ed");
        assert!(ed.db().activate_superadmin(&file, PW, &kf()).is_err());
        assert_eq!(f.audit_head(), head);
        assert!(f.superadmin_info().is_none());
        assert!(!o.admin.users().iter().any(|u| u.username == "superadmin"));
        // Neu einrichten ohne Superadmin geht auch nicht
        assert!(f.reset_superadmin(&file, PW, &kf()).is_err());
        assert_eq!(f.audit_head(), head);
    }

    #[test]
    fn reset_gives_new_credentials() {
        let (o, file, k) = with_superadmin(&[("ed", Role::Editor)]);
        let f = o.admin.db();
        let sa = open_sa(&o, &with(PW, &k)).unwrap();
        let (secret, _) = crate::otp::new_account_secret("Remoteject", "superadmin");
        sa.db().set_own_otp(&with(PW, &k), Some(&secret), None).unwrap();
        assert!(sa.db().me().otp);
        let id = o.id("superadmin");
        // Neu einrichten nur mit der aktuellen Notfalldatei und nur als Administrator
        let head = f.audit_head();
        assert!(one_of(FILE_MISMATCH, f.reset_superadmin(&new_escrow_file(), "neues-kennwort-1", &kf()).err()));
        assert!(o.open("ed").db().reset_superadmin(&file, "neues-kennwort-1", &kf()).is_err());
        assert_eq!(f.audit_head(), head);
        let k2 = kf();
        f.reset_superadmin(&file, "neues-kennwort-1", &k2).unwrap();
        assert!(open_sa(&o, &with(PW, &k)).is_err());
        assert!(open_sa(&o, &with("neues-kennwort-1", &k)).is_err());
        let again = open_sa(&o, &with("neues-kennwort-1", &k2)).unwrap();
        let me = again.db().me();
        assert!(!me.otp && me.uses_keyfile && !me.must_change && me.state == crate::dbfile::file::AccountState::Active && me.role == Role::Admin);
        assert_eq!(f.superadmin_info(), Some(SuperadminInfo { id: id.clone(), valid: true, gen: 2 }));
        assert_eq!(entry(&o)["id"].as_str(), Some(id.as_str()));
        assert_eq!(audit_count(&o, "Superadmin neu eingerichtet"), 1);
        f.verify_audit().unwrap();
    }

    /// Mit ungültigem Eintrag schützt nichts das Konto: herabgestuft und gesperrt. Neu einrichten
    /// macht daraus wieder einen aktiven Administrator mit allen Freigaben, sonst bliebe das
    /// Notfallkonto gesperrt und danach auch noch geschützt.
    #[test]
    fn reset_revives_blocked_account() {
        let (o, file, _) = with_superadmin(&[]);
        let f = o.admin.db();
        let a = Folder::new(ROOT_FOLDER, "A");
        o.admin.save_folder(&a).unwrap();
        o.admin.set_folder_access(&a.id, true, vec![]).unwrap();
        let id = o.id("superadmin");
        let mut e = entry(&o);
        e["sig"] = serde_json::Value::String("00".repeat(64));
        db(&o).execute("UPDATE meta SET value = ?1 WHERE key='superadmin'", [e.to_string()]).unwrap();
        f.update_user(&id, "Superadmin", Role::Editor, AccountState::Blocked, Required::default()).unwrap();
        let k = kf();
        f.reset_superadmin(&file, "neues-kennwort-1", &k).unwrap();
        assert!(f.is_protected_superadmin(&id));
        let sa = open_sa(&o, &with("neues-kennwort-1", &k)).unwrap();
        let me = sa.db().me();
        assert!(me.role == Role::Admin && me.state == AccountState::Active);
        assert!(sees(&sa, &a.id), "Freigaben wieder da");
        sa.verify_audit().unwrap();
    }

    #[test]
    fn others_cannot_touch_superadmin() {
        let (o, _, k) = with_superadmin(&[("adm2", Role::Admin)]);
        let id = o.id("superadmin");
        let adm2 = o.open("adm2");
        let a = adm2.db();
        let before = std::fs::read(&o.path).unwrap();
        let req = Required { otp: true, keyfile: false };
        for got in [
            a.update_user(&id, "Superadmin", Role::Editor, crate::dbfile::file::AccountState::Active, Required::default()).map(|_| ()),
            a.update_user(&id, "Superadmin", Role::Admin, crate::dbfile::file::AccountState::Blocked, Required::default()).map(|_| ()),
            a.update_user(&id, "Anders", Role::Admin, crate::dbfile::file::AccountState::Active, Required::default()).map(|_| ()),
            a.update_user(&id, "Superadmin", Role::Admin, crate::dbfile::file::AccountState::Active, req).map(|_| ()),
            a.reset_password(&id, "start-kennwort-9"),
            a.reset_user_otp(&id),
            a.remove_user(&id, true).map(|_| ()),
            // Auch der, der ihn aktiviert hat
            o.admin.db().update_user(&id, "Superadmin", Role::Admin, crate::dbfile::file::AccountState::Blocked, Required::default()).map(|_| ()),
            o.admin.db().reset_password(&id, "start-kennwort-9"),
        ] {
            assert!(one_of(PROTECTED, got.err()));
        }
        assert_eq!(std::fs::read(&o.path).unwrap(), before, "Datei verändert");
        // Er selbst ändert Kennwort und Schlüsseldatei, abschalten lässt sie sich nicht, und Rolle
        // und Status bleiben
        let sa = open_sa(&o, &with(PW, &k)).unwrap();
        let s = sa.db();
        s.change_own_password(&with(PW, &k), "eigenes-kennwort-2").unwrap();
        let cur = with("eigenes-kennwort-2", &k);
        let head = s.audit_head();
        assert!(s.set_own_keyfile(&cur, None).is_err());
        assert!(s.update_user(&id, "Superadmin", Role::Editor, crate::dbfile::file::AccountState::Active, Required::default()).is_err());
        assert!(s.update_user(&id, "Superadmin", Role::Admin, crate::dbfile::file::AccountState::Blocked, Required::default()).is_err());
        assert_eq!(s.audit_head(), head);
        assert!(s.me().uses_keyfile);
        let k2 = kf();
        s.set_own_keyfile(&cur, Some(k2.clone())).unwrap();
        assert!(open_sa(&o, &with("eigenes-kennwort-2", &k2)).is_ok());
        // Weiter gültig und geschützt
        assert!(a.is_protected_superadmin(&id));
        // Andere Konten bleiben, wie sie sind
        a.update_user(&o.id("admin"), "Admin", Role::Admin, crate::dbfile::file::AccountState::Active, req).unwrap();
    }

    #[test]
    fn escrow_change_resigns_superadmin() {
        let (o, file, _) = with_superadmin(&[]);
        let f = o.admin.db();
        let before = entry(&o);
        let next = new_escrow_file();
        f.set_escrow(&next, Some(&file)).unwrap();
        let info = f.superadmin_info().unwrap();
        assert!(info.valid && info.gen == 1);
        let now = entry(&o);
        assert_eq!((&now["id"], &now["gen"], &now["auth"]), (&before["id"], &before["gen"], &before["auth"]));
        assert_ne!(now["sig"], before["sig"]);
        // Neu einrichten geht jetzt nur mit der neuen Datei
        assert!(f.reset_superadmin(&file, "neues-kennwort-1", &kf()).is_err());
        f.reset_superadmin(&next, "neues-kennwort-1", &kf()).unwrap();
        assert!(f.superadmin_info().unwrap().valid);
    }

    /// Ein ungültiger Eintrag (Unterschrift eines fremden Schlüssels, `id`, `gen` und `auth`
    /// stimmen) wird beim Wechsel des Notfallschlüssels nicht neu unterschrieben, sonst würde er
    /// dadurch gültig.
    #[test]
    fn escrow_change_does_not_resign_invalid_entry() {
        let (o, file, _) = with_superadmin(&[]);
        let f = o.admin.db();
        let json: String = db(&o).query_row("SELECT value FROM meta WHERE key='superadmin'", [], |r| r.get(0)).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&json).unwrap();
        // Unterschrift mit einem fremden Schlüssel über dieselbe Nachricht
        let foreign = new_escrow_file();
        let other = db(&o);
        let fake = {
            let e = read_entry(&other).unwrap().unwrap();
            let key = crate::dbfile::escrow::parse_escrow_file(&foreign).unwrap().sign;
            signed(&other, &key, &e.id, e.gen, e.auth).unwrap()
        };
        v["sig"] = serde_json::Value::String(fake.sig.iter().map(|b| format!("{b:02x}")).collect());
        other.execute("UPDATE meta SET value = ?1 WHERE key='superadmin'", [v.to_string()]).unwrap();
        drop(other);
        assert!(!f.superadmin_info().unwrap().valid);
        f.set_escrow(&new_escrow_file(), Some(&file)).unwrap();
        assert!(!f.superadmin_info().unwrap().valid, "ein ungültiger Eintrag bleibt ungültig");
    }

    #[test]
    fn rekey_db_with_superadmin() {
        let (o, _, k) = with_superadmin(&[]);
        let mut c = crate::model::Connection::new(ROOT_FOLDER, crate::model::Protocol::Rdp);
        c.name = "Vorher".into();
        o.admin.save_connection(&c).unwrap();
        FileOps::rotate_db_key(&o.admin).unwrap();
        let sa = open_sa(&o, &with(PW, &k)).unwrap();
        assert_eq!(sa.db().key().0, o.admin.db().key().0);
        assert!(sa.load_connections().iter().any(|x| x.name == "Vorher"));
        assert!(o.admin.db().superadmin_info().unwrap().valid);
    }

    #[test]
    fn copied_entry_is_invalid() {
        let (a, file, _) = with_superadmin(&[]);
        let b = org(&[]);
        b.admin.db().set_escrow(&file, None).unwrap();
        let id = a.id("superadmin");
        let json: String = db(&a).query_row("SELECT value FROM meta WHERE key='superadmin'", [], |r| r.get(0)).unwrap();
        let c = db(&b);
        c.execute("ATTACH DATABASE ?1 AS a", [a.path.to_string_lossy().to_string()]).unwrap();
        c.execute("INSERT INTO users SELECT * FROM a.users WHERE id = ?1", [&id]).unwrap();
        c.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('superadmin', ?1)", [&json]).unwrap();
        drop(c);
        let f = b.admin.db();
        assert_eq!(f.superadmin_info(), Some(SuperadminInfo { id: id.clone(), valid: false, gen: 1 }));
        assert!(!f.is_protected_superadmin(&id));
        // In A gilt er weiter
        assert!(a.admin.db().is_protected_superadmin(&id));
        // Kaputter Eintrag: vorhanden, aber ungültig
        db(&b).execute("UPDATE meta SET value = 'kein json' WHERE key='superadmin'", []).unwrap();
        assert!(f.superadmin_info().is_some_and(|i| !i.valid));
    }

    /// Aus einem geschützten Ordner nimmt kein anderes Konto den Superadmin heraus. Als aktiver
    /// Administrator steht er sonst ohnehin in jedem; fehlt er, weil seine Zeile am Programm vorbei
    /// geändert wurde, lehnt `set_folder_access` ab, statt seine Freigabe zu löschen. Freigeben für
    /// alle (Schutz aufheben) geht weiter.
    #[test]
    fn superadmin_stays_in_protected_folders() {
        let (o, _, _) = with_superadmin(&[("ed", Role::Editor)]);
        let id = o.id("superadmin");
        let ed = o.id("ed");
        let a = Folder::new(ROOT_FOLDER, "A");
        o.admin.save_folder(&a).unwrap();
        o.admin.set_folder_access(&a.id, true, vec![(ed.clone(), true)]).unwrap();
        let has = |o: &Org| o.admin.folder_access(&a.id).unwrap().members.iter().any(|m| m.0 == id);
        assert!(has(&o), "Superadmin von Anfang an dabei");
        // Mitglieder ändern ohne ihn in der Liste: er bleibt als Administrator
        o.admin.set_folder_access(&a.id, true, vec![]).unwrap();
        assert!(has(&o));
        // Seine Zeile am Programm vorbei gesperrt: Entfernen abgelehnt, nichts geschrieben
        db(&o).execute("UPDATE users SET active = 0 WHERE id = ?1", [&id]).unwrap();
        let before = std::fs::read(&o.path).unwrap();
        assert!(one_of(
            [
                "Der Superadmin bleibt in geschützten Ordnern, er ist das Notfallkonto der Firma.",
                "The superadmin stays in protected folders, it is the company's emergency account.",
            ],
            o.admin.set_folder_access(&a.id, true, vec![(ed.clone(), false)]).err()
        ));
        assert_eq!(std::fs::read(&o.path).unwrap(), before, "Datei verändert");
        assert!(has(&o));
        // Schutz aufheben nimmt alle Freigaben mit
        o.admin.set_folder_access(&a.id, false, vec![]).unwrap();
        assert!(!o.admin.folder_access(&a.id).unwrap().restricted);
    }

    #[test]
    fn validity_ignores_escrow_confirmation() {
        let o = org(&[("adm2", Role::Admin)]);
        let f = o.admin.db();
        let file = new_escrow_file();
        o.open("adm2").db().set_escrow(&file, None).unwrap();
        f.activate_superadmin(&file, PW, &kf()).unwrap();
        f.update_user(&o.id("adm2"), "adm2", Role::Editor, crate::dbfile::file::AccountState::Active, Required::default()).unwrap();
        assert!(!f.escrow_info().unwrap().confirmed);
        let id = o.id("superadmin");
        assert!(f.superadmin_info().unwrap().valid);
        assert!(f.is_protected_superadmin(&id));
        assert!(one_of(PROTECTED, f.reset_password(&id, "start-kennwort-9").err()));
        // Die Unterschrift prüft mit `sign` aus meta.escrow
        let v = entry(&o);
        assert_eq!(from_hex(v["auth"].as_str().unwrap()).unwrap().len(), 32);
        assert_eq!(v["gen"].as_u64(), Some(1));
    }
}
