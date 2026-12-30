//! Konten der Datenbankdatei verwalten: anlegen, ändern, Kennwort und OTP zurücksetzen,
//! entfernen (nur Administratoren), dazu das eigene Konto: Kennwort, Schlüsseldatei, OTP (jedes
//! Konto). Jede Änderung mit genau einem Protokolleintrag.
//!
//! Folgen für geschützte Ordner (`rings.rs`): ein neuer
//! oder beförderter Administrator bekommt alle Ringe des handelnden, Herabstufen und Sperren
//! entziehen sie, ein Reset verpackt die Freigaben an den neuen Box-Schlüssel, der Pflichtwechsel
//! die eigenen. Persönliche Bereiche (`personal.rs`) fasst dabei nur ihr Besitzer an: Reset,
//! Sperren und Herabstufen lassen ihre Zeile stehen, Entfernen verlangt ausdrückliches
//! Verwerfen. Den Superadmin (`superadmin.rs`) ändert nur er selbst (`refuse_superadmin`).

use crate::fault::{Fault, Kind};
use rusqlite::{params, Connection, OptionalExtension};

use crate::dbfile::crypto::{self, SecretKey};
use crate::dbfile::file::{
    account_row, box_sig_msg, check_otp, key_endorsement_msg, login_kek, now_string, read_kdf, sql_err, user_state_tag, wrap_for_user,
    Account, AccountState, DbFile, Login, Required, Role, ACCOUNT_COLS,
};
use crate::dbfile::rings::{drop_folder_access, ids_in, wrap_ring};
use crate::dbfile::superadmin::{superadmin_keyfile, superadmin_stays};
use crate::i18n::t;

/// Mindestlänge neuer Kennwörter
pub(crate) const MIN_PASSWORD_LEN: usize = 8;
/// Zeichen des Startkennworts, ohne die leicht verwechselbaren 0, O, 1, l und I
const START_PW_CHARS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
const START_PW_LEN: usize = 14;

/// Zufälliges Startkennwort für ein neues oder zurückgesetztes Konto. Wird nirgends gespeichert,
/// der Dialog zeigt es einmal an.
pub fn generate_start_password() -> String {
    use rand::Rng;
    let mut rng = rand::rngs::OsRng;
    (0..START_PW_LEN).map(|_| START_PW_CHARS[rng.gen_range(0..START_PW_CHARS.len())] as char).collect()
}

/// Fehlertext für alles, was nur Administratoren dürfen (Konten, Konfiguration, Name der Datenbank).
pub(crate) fn admin_only() -> String {
    t("Das darf nur ein Administrator.", "Only an administrator may do that.").into()
}

pub(super) fn not_found() -> Fault {
    t("Dieses Konto gibt es nicht.", "This account does not exist.").into()
}

fn last_admin() -> Fault {
    t("Es muss mindestens ein aktiver Administrator bleiben.", "At least one active administrator must remain.").into()
}

/// Anzeigename getrimmt; leer ist nicht erlaubt.
fn check_display(display: &str) -> Result<&str, Fault> {
    let display = display.trim();
    if display.is_empty() {
        return Err(t("Der Anzeigename fehlt.", "The display name is missing.").into());
    }
    Ok(display)
}

/// Ein anderer Administrator war schneller, der Dialog zeigt einen alten Stand.
pub fn changed_meanwhile() -> Fault {
    Fault::new(
        Kind::Changed,
        t(
            "Der Eintrag wurde inzwischen an einem anderen PC geändert. Der neue Stand ist geladen, bitte die Änderung noch einmal machen.",
            "The entry was changed on another PC in the meantime. The new state is loaded, please make the change again.",
        ),
    )
}

/// Aktive Administratoren (pausierte zählen nicht), wenn das Konto `id` die Rolle `role` und den
/// Status `state` bekäme.
fn admins_after(conn: &Connection, id: &str, role: Role, state: AccountState) -> Result<i64, Fault> {
    let others: i64 = conn
        .query_row("SELECT COUNT(*) FROM users WHERE role = 'admin' AND active = 1 AND removed = 0 AND id <> ?1", params![id], |r| r.get(0))
        .map_err(sql_err)?;
    Ok(others + (role == Role::Admin && state == AccountState::Active) as i64)
}

pub(crate) fn check_password_len(pw: &str) -> Result<(), Fault> {
    if pw.chars().count() < MIN_PASSWORD_LEN {
        return Err(t("Das Kennwort braucht mindestens 8 Zeichen.", "The password needs at least 8 characters.").into());
    }
    Ok(())
}

/// Verlangte Anmeldefaktoren fürs Protokoll
fn required_text(r: Required) -> &'static str {
    match (r.otp, r.keyfile) {
        (false, false) => "keine",
        (true, false) => "OTP",
        (false, true) => "Schlüsseldatei",
        (true, true) => "OTP und Schlüsseldatei",
    }
}

/// Schreibt die Freigaben eines Administrators (immer "darf ändern"), ersetzt vorhandene.
pub(super) fn grant_admin(tx: &Connection, id: &str, grants: &[(String, Vec<u8>)], me: &str, now: &str) -> Result<(), Fault> {
    for (g, w) in grants {
        tx.execute(
            "INSERT OR REPLACE INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES (?1, ?2, ?3, 1, ?4, ?5)",
            params![g, id, w, me, now],
        )
        .map_err(sql_err)?;
    }
    Ok(())
}

/// Persönliche Bereiche des Kontos `id` (ID wie gespeichert).
fn areas_owned(conn: &Connection, id: &str) -> Result<Vec<String>, Fault> {
    let mut st = conn.prepare("SELECT id FROM folders WHERE owner = ?1").map_err(sql_err)?;
    let rows = st.query_map(params![id], |r| r.get::<_, String>(0)).map_err(sql_err)?;
    rows.collect::<Result<_, _>>().map_err(sql_err)
}

fn has_area() -> Fault {
    t(
        "Das Konto hat einen persönlichen Bereich. Erst übernehmen oder verwerfen.",
        "The account has a personal area. Take it over or discard it first.",
    )
    .into()
}

/// Ordner, in denen das Konto `id` eine Freigabe hat (ID wie in `group_access`).
fn own_folders(conn: &Connection, id: &str) -> Result<Vec<String>, Fault> {
    let mut st = conn.prepare("SELECT folder_id FROM group_access WHERE user_id=?1").map_err(sql_err)?;
    let rows = st.query_map(params![id], |r| r.get::<_, String>(0)).map_err(sql_err)?;
    rows.collect::<Result<_, _>>().map_err(sql_err)
}

impl DbFile {
    /// Alle Konten außer den entfernten, nach Benutzername, mit `box_ok`. Für die Anzeige: ist die
    /// Datei nicht lesbar, eine leere Liste.
    pub fn users(&self) -> Vec<Account> {
        let Ok(mut users) = self.users_checked() else { return Vec::new() };
        let pubs = self.box_pubs();
        for u in &mut users {
            u.box_ok = pubs.get(&u.id).is_some_and(|k| k.is_some());
            u.has_area = areas_owned(self.conn(), &u.id).is_ok_and(|a| !a.is_empty());
        }
        users
    }

    /// Alle Konten außer den entfernten (ohne `box_ok`), Lesefehler als Fehler.
    pub(super) fn users_checked(&self) -> Result<Vec<Account>, Fault> {
        let sql = format!("SELECT {ACCOUNT_COLS} FROM users WHERE removed = 0 ORDER BY username COLLATE NOCASE");
        let mut st = self.conn().prepare(&sql).map_err(sql_err)?;
        let rows = st.query_map([], account_row).map_err(sql_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(sql_err)
    }

    pub(super) fn require_admin(&self) -> Result<(), Fault> {
        if self.me().role == Role::Admin {
            Ok(())
        } else {
            Err(admin_only().into())
        }
    }

    /// Ein nicht entferntes Konto; Lesefehler werden gemeldet, nicht als "gibt es nicht".
    fn user(&self, id: &str) -> Result<Account, Fault> {
        self.conn()
            .query_row(&format!("SELECT {ACCOUNT_COLS} FROM users WHERE id = ?1 AND removed = 0"), params![id], account_row)
            .optional()
            .map_err(sql_err)?
            .ok_or_else(not_found)
    }

    /// Nur für Tests: eigene Rolle setzen, ohne die Regel "ein Administrator bleibt", mit
    /// signiertem Status-Eintrag wie `update_user` (sonst gälte die Rolle beim Öffnen nicht).
    #[cfg(test)]
    pub fn force_own_role(&self, role: Role) {
        let id = self.me().id;
        let details = format!("Test: Rolle {}", user_state_tag(role, AccountState::Active));
        self.write(|tx, ctx| {
            tx.execute("UPDATE users SET role=?1 WHERE id=?2", params![role.code(), id]).map_err(sql_err)?;
            ctx.audit(tx, "Benutzer geändert", "Benutzer", &id, &details)
        })
        .unwrap();
        self.reload_ident().unwrap();
    }

    /// Nach einer Änderung am eigenen Konto gilt der neue Stand (Rolle, OTP) sofort.
    fn reload_if_me(&self, id: &str) -> Result<(), Fault> {
        if id == self.me().id {
            self.reload_ident()?;
        }
        Ok(())
    }

    /// Legt ein Konto mit Startkennwort an; es muss das Kennwort bei der ersten Anmeldung ändern.
    /// Signier- und Box-Schlüssel erzeugt der Administrator, deshalb bekommt das Konto beim
    /// Pflichtwechsel beide neu. Den Signierschlüssel bestätigt der Administrator.
    pub fn add_user(&self, username: &str, display: &str, role: Role, required: Required, start_pw: &str) -> Result<(), Fault> {
        self.require_admin()?;
        let username = username.trim();
        if username.is_empty() {
            return Err(t("Der Benutzername fehlt.", "The user name is missing.").into());
        }
        let display = check_display(display)?;
        check_password_len(start_pw)?;
        // Auch entfernte Konten zählen, ihr Name bleibt belegt; ohne Groß/Klein (COLLATE NOCASE)
        let taken: bool =
            self.conn().query_row("SELECT EXISTS(SELECT 1 FROM users WHERE username = ?1)", params![username], |r| r.get(0)).map_err(sql_err)?;
        if taken {
            return Err(t("Diesen Benutzernamen gibt es schon.", "This user name already exists.").into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let (nu, _, _, kek) = wrap_for_user(&self.key(), &id, start_pw, read_kdf(self.conn())?, None, None)?;
        let endorsement = crypto::sign(&self.signer(), &key_endorsement_msg(&id, &nu.pubkey));
        let mut details = format!("{username} ({display}) {}", user_state_tag(role, AccountState::Active));
        if required != Required::default() {
            details += &format!(" Pflicht: {}", required_text(required));
        }
        let (me, now) = (self.me().id, now_string());
        self.write(|tx, ctx| {
            let wrapped_key = ctx.wrap_db_key(&kek, &id);
            tx.execute(
                "INSERT INTO users (id, username, display_name, role, active, must_change, salt, wrapped_key, wrapped_sign,
                                    box_pub, box_sig, wrapped_box, uses_keyfile, required, created_at)
                 VALUES (?1, ?2, ?3, ?4, 1, 1, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11, ?12)",
                params![
                    id,
                    username,
                    display,
                    role.code(),
                    nu.salt,
                    wrapped_key,
                    nu.wrapped_sign,
                    nu.box_pub,
                    nu.box_sig,
                    nu.wrapped_box,
                    required.bits(),
                    now
                ],
            )
            .map_err(sql_err)?;
            tx.execute(
                "INSERT INTO user_keys (user_id, pubkey, endorsed_by, endorsement, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, nu.pubkey, me, endorsement, now],
            )
            .map_err(sql_err)?;
            // Administratoren sind in allen geschützten Ordnern: alle Ringe, die der handelnde hat,
            // gelesen unter der Schreibsperre
            if role == Role::Admin {
                grant_admin(tx, &id, &self.wrap_held_rings(&nu.box_pub, &id)?, &me, &now)?;
            }
            ctx.audit(tx, "Benutzer angelegt", "Benutzer", &id, &details)
        })
    }

    /// Alle eigenen Ringe geschützter Ordner, verpackt an den Box-Schlüssel `box_pub` des Kontos `id`.
    pub(super) fn wrap_held_rings(&self, box_pub: &[u8], id: &str) -> Result<Vec<(String, Vec<u8>)>, Fault> {
        self.held_rings()?.iter().map(|(g, ring)| Ok((g.clone(), wrap_ring(box_pub, g, id, ring)?))).collect()
    }

    /// Verpackt die Freigaben des Kontos `id` an `box_pub`, soweit das eigene Konto den Ring hat
    /// (nur Spalte `wrapped`); die übrigen mit `drop_rest` löschen, sonst stehen lassen. Unter der
    /// Schreibsperre (`tx`), damit ein inzwischen erneuerter Ring nicht durch den alten ersetzt wird.
    /// Persönliche Bereiche nie löschen: ihren Ring verpackt nur der Besitzer für sich selbst (eigener
    /// neuer Box-Schlüssel), nach einem Reset bleibt die Zeile gesperrt bis zur Wiederherstellung.
    pub(super) fn rewrap_grants(&self, tx: &Connection, id: &str, box_pub: &[u8], drop_rest: bool) -> Result<(), Fault> {
        let mut held = self.held_rings()?;
        let r = self.rings_for_write()?;
        if id == self.me().id {
            held.extend(r.area_rings(id));
        }
        for g in own_folders(tx, id)? {
            match held.iter().find(|(h, _)| h.eq_ignore_ascii_case(&g)) {
                Some((_, ring)) => {
                    let w = wrap_ring(box_pub, &g, id, ring)?;
                    tx.execute("UPDATE group_access SET wrapped=?1 WHERE folder_id=?2 AND user_id=?3", params![w, g, id]).map_err(sql_err)?;
                }
                None if r.owner(&g).is_some() => {}
                None if drop_rest => {
                    tx.execute("DELETE FROM group_access WHERE folder_id=?1 AND user_id=?2", params![g, id]).map_err(sql_err)?;
                }
                None => {}
            }
        }
        Ok(())
    }

    /// Ändert Anzeigename, Rolle, Status und verlangte Anmeldefaktoren. Schreibt nur, wenn sich
    /// etwas ändert. Mindestens ein aktiver Administrator bleibt immer. Liefert die Gründe, aus
    /// denen ein Ordnerschlüssel nach einem Entzug noch nicht erneuert ist (meist keine).
    pub fn update_user(&self, id: &str, display: &str, role: Role, state: AccountState, required: Required) -> Result<Vec<String>, Fault> {
        self.require_admin()?;
        self.refuse_superadmin(id)?;
        // Auch er selbst bleibt aktiver Administrator
        if (role != Role::Admin || state != AccountState::Active) && self.is_protected_superadmin(id) {
            return Err(superadmin_stays().into());
        }
        let old = self.user(id)?;
        if admins_after(self.conn(), id, role, state)? == 0 {
            return Err(last_admin());
        }
        let display = check_display(display)?;
        let mut changes = Vec::new();
        if old.display_name != display {
            changes.push(format!("Name: \"{}\" -> \"{display}\"", old.display_name));
        }
        if old.role != role {
            changes.push(format!("Rolle: {} -> {}", old.role.code(), role.code()));
        }
        if old.state != state {
            let word = match state {
                AccountState::Active => "aktiviert",
                AccountState::Paused => "pausiert",
                AccountState::Blocked => "gesperrt",
            };
            changes.push(word.to_string());
        }
        if old.required != required {
            changes.push(format!("Pflicht: {} -> {}", required_text(old.required), required_text(required)));
        }
        if changes.is_empty() {
            return Ok(Vec::new());
        }
        let details = format!("{}: {} {}", old.username, changes.join("; "), user_state_tag(role, state));
        let (me, now) = (self.me().id, now_string());
        let (blocks, was_blocked) = (state == AccountState::Blocked, old.state == AccountState::Blocked);
        // Ein Vorgang: scheitert der Entzug, bleibt auch die Rolle. Sonst wäre das Konto beim nächsten
        // Versuch schon gesperrt und der Entzug käme nie mehr dran.
        let reasons = self.together(|| {
            self.write(|tx, ctx| {
                // Noch einmal unter der Schreibsperre: ein anderes Programm kann inzwischen einen
                // Administrator herabgestuft haben
                if admins_after(tx, id, role, state)? == 0 {
                    return Err(last_admin());
                }
                // Seit dem Erneuern des Datenbankschlüssels hat ein gesperrtes Konto keinen mehr in der
                // Datei: erst Kennwort zurücksetzen (verpackt den aktuellen Schlüssel), dann aktivieren
                if !blocks {
                    let empty: bool = tx
                        .query_row("SELECT length(wrapped_key) = 0 FROM users WHERE id=?1", params![id], |r| r.get(0))
                        .map_err(sql_err)?;
                    if empty {
                        return Err(t(
                            "Das Konto hat seit dem Erneuern des Datenbankschlüssels keinen Zugang mehr. Bitte zuerst das Kennwort zurücksetzen, dann wieder aktivieren.",
                            "The account has no access any more since the database key was renewed. Please reset its password first, then activate it again.",
                        )
                        .into());
                    }
                }
                tx.execute(
                    "UPDATE users SET display_name=?1, role=?2, active=?3, required=?4 WHERE id=?5",
                    params![display, role.code(), state.code(), required.bits(), id],
                )
                .map_err(sql_err)?;
                // Beförderung oder wieder aktivierter Administrator: Ringe aller geschützten Ordner, die
                // der handelnde Administrator hat. Ohne signierten Box-Schlüssel bekommt das Konto sie
                // beim nächsten Schützen oder Ändern.
                if role == Role::Admin && !blocks && (old.role != Role::Admin || was_blocked) {
                    if let Some(Some(pk)) = self.box_pubs_checked()?.get(id) {
                        grant_admin(tx, id, &self.wrap_held_rings(pk, id)?, &me, &now)?;
                    }
                }
                // Leser dürfen nirgends ändern, auch nicht in geschützten Ordnern; im eigenen persönlichen
                // Bereich schon
                if role == Role::Reader && old.role != Role::Reader {
                    tx.execute(
                        "UPDATE group_access SET can_edit = 0 WHERE user_id = ?1 AND NOT EXISTS
                           (SELECT 1 FROM folders f WHERE f.id = group_access.folder_id COLLATE NOCASE AND f.owner IS NOT NULL AND f.owner <> '')",
                        params![id],
                    )
                    .map_err(sql_err)?;
                }
                ctx.audit(tx, "Benutzer geändert", "Benutzer", id, &details)
            })?;
            // Gesperrt oder herabgestuft: aus allen geschützten Ordnern, deren Schlüssel erneuern.
            // Administratoren stehen automatisch darin, das endet mit der Herabstufung. Vor dem Neulesen
            // des eigenen Kontos: wer sich selbst herabstuft, entzieht sich so noch als Administrator
            // (den neuen Schlüssel holt dann ein anderer Administrator nach).
            if blocks && !was_blocked {
                let inactive: Vec<String> = self.users_checked()?.into_iter().filter(|u| u.state == AccountState::Blocked).map(|u| u.id).collect();
                self.revoke_users(&inactive)
            } else if old.role == Role::Admin && role != Role::Admin {
                self.revoke_users(&[id.to_string()])
            } else {
                Ok(Vec::new())
            }
        })?;
        self.reload_if_me(id)?;
        Ok(reasons)
    }

    /// Neues Startkennwort für ein anderes Konto: neue Schlüssel (vom Administrator bestätigt),
    /// Pflichtwechsel bei der nächsten Anmeldung. Schlüsseldatei und OTP hingen am alten
    /// Kontoschlüssel und fallen weg; die verlangten Faktoren bleiben.
    pub fn reset_password(&self, id: &str, start_pw: &str) -> Result<(), Fault> {
        self.require_admin()?;
        self.refuse_superadmin(id)?;
        if id == self.me().id {
            return Err(t(
                "Das eigene Kennwort bitte über \"Eigenes Kennwort ändern\" setzen.",
                "Please set your own password via \"Change own password\".",
            )
            .into());
        }
        let u = self.user(id)?;
        check_password_len(start_pw)?;
        let (nu, _, _, kek) = wrap_for_user(&self.key(), id, start_pw, read_kdf(self.conn())?, None, None)?;
        let endorsement = crypto::sign(&self.signer(), &key_endorsement_msg(id, &nu.pubkey));
        let (me, now) = (self.me().id, now_string());
        self.write(|tx, ctx| {
            // Freigaben an den neuen Box-Schlüssel, wo der Administrator den Ring hat; die übrigen
            // ließen sich nicht mehr öffnen und fallen weg, außer persönlichen Bereichen (bleiben
            // gesperrt, bis der Besitzer sie mit der Schlüsseldatei wiederherstellt)
            self.rewrap_grants(tx, id, &nu.box_pub, true)?;
            let wrapped_key = ctx.wrap_db_key(&kek, id);
            tx.execute(
                "UPDATE users SET salt=?1, wrapped_key=?2, wrapped_sign=?3, must_change=1, box_pub=?4, box_sig=?5, wrapped_box=?6,
                                  uses_keyfile=0, otp_secret=NULL, otp_server=NULL, key_box=NULL WHERE id=?7",
                params![nu.salt, wrapped_key, nu.wrapped_sign, nu.box_pub, nu.box_sig, nu.wrapped_box, id],
            )
            .map_err(sql_err)?;
            tx.execute(
                "INSERT INTO user_keys (user_id, pubkey, endorsed_by, endorsement, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, nu.pubkey, me, endorsement, now],
            )
            .map_err(sql_err)?;
            ctx.audit(tx, "Kennwort zurückgesetzt", "Benutzer", id, &format!("{} (Schlüsseldatei und OTP aufgehoben)", u.username))
        })
    }

    /// Schaltet OTP eines Kontos ab (verlorenes Telefon). Ohne OTP passiert nichts.
    pub fn reset_user_otp(&self, id: &str) -> Result<(), Fault> {
        self.require_admin()?;
        self.refuse_superadmin(id)?;
        let u = self.user(id)?;
        let set: bool = self
            .conn()
            .query_row("SELECT otp_secret IS NOT NULL OR otp_server IS NOT NULL FROM users WHERE id=?1", params![id], |r| r.get(0))
            .map_err(sql_err)?;
        if !set {
            return Ok(());
        }
        self.write(|tx, ctx| {
            tx.execute("UPDATE users SET otp_secret=NULL, otp_server=NULL WHERE id=?1", params![id]).map_err(sql_err)?;
            ctx.audit(tx, "OTP zurückgesetzt", "Benutzer", id, &u.username)
        })?;
        self.reload_if_me(id)
    }

    /// Entfernt ein gesperrtes Konto endgültig: der Name wird frei (`entfernt-JJJJ-MM-TT-name`),
    /// alles, womit es sich wieder öffnen ließe, wird gelöscht. Die öffentlichen Schlüssel
    /// (`user_keys`) bleiben, ohne sie ließe sich das Protokoll nicht mehr prüfen. Hat das Konto
    /// einen persönlichen Bereich, nur mit `discard_personal`: dann wird er samt Unterordnern,
    /// Verbindungen, Einträgen mit `scope` darin und Freigabe endgültig gelöscht, in derselben
    /// Transaktion (lesen kann ihn ohnehin niemand mehr). Liefert den neuen Namen.
    pub fn remove_user(&self, id: &str, discard_personal: bool) -> Result<String, Fault> {
        self.require_admin()?;
        self.refuse_superadmin(id)?;
        if id == self.me().id {
            return Err(t("Das eigene Konto lässt sich nicht entfernen.", "You cannot remove your own account.").into());
        }
        let row: Option<(String, bool, bool)> = self
            .conn()
            .query_row("SELECT username, active, removed FROM users WHERE id=?1", params![id], |r| {
                Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, i64>(2)? != 0))
            })
            .optional()
            .map_err(sql_err)?;
        let Some((old, active, removed)) = row else { return Err(not_found().into()) };
        if removed {
            return Err(t("Dieses Konto ist schon entfernt.", "This account has already been removed.").into());
        }
        if active {
            return Err(t("Bitte das Konto zuerst sperren, dann entfernen.", "Please block the account first, then remove it.").into());
        }
        if !discard_personal && !areas_owned(self.conn(), id)?.is_empty() {
            return Err(has_area());
        }
        let date = chrono::Local::now().format("%Y-%m-%d");
        let mut new_name = format!("entfernt-{date}-{old}");
        let taken: bool =
            self.conn().query_row("SELECT EXISTS(SELECT 1 FROM users WHERE username = ?1)", params![new_name], |r| r.get(0)).map_err(sql_err)?;
        if taken {
            new_name = format!("{new_name}-{}", id.get(..8).unwrap_or(id));
        }
        self.write(|tx, ctx| {
            // Unter der Schreibsperre noch einmal: der Bereich kann inzwischen angelegt worden sein
            let areas = areas_owned(tx, id)?;
            if !discard_personal && !areas.is_empty() {
                return Err(has_area());
            }
            for area in &areas {
                self.discard_area(tx, ctx, area, &old)?;
            }
            tx.execute(
                "UPDATE users SET username=?1, salt=X'', wrapped_key=X'', wrapped_sign=X'', wrapped_box=NULL, box_pub=NULL, box_sig=NULL,
                                  otp_secret=NULL, otp_server=NULL, key_box=NULL, uses_keyfile=0, must_change=0, required=0, active=0,
                                  removed=1 WHERE id=?2",
                params![new_name, id],
            )
            .map_err(sql_err)?;
            tx.execute("DELETE FROM group_access WHERE user_id=?1", params![id]).map_err(sql_err)?;
            ctx.audit(tx, "Konto entfernt", "Benutzer", id, &format!("{old} (jetzt {new_name})"))
        })?;
        Ok(new_name)
    }

    /// Löscht den persönlichen Bereich `area` des Kontos mit dem Benutzernamen `owner` samt allem
    /// darin, auch im Papierkorb, mit einem Protokolleintrag (Datenbankschlüssel: den Ring hat der
    /// Administrator nicht, der Besitzer eines gesperrten Bereichs auch nicht). Nur innerhalb von
    /// `remove_user` und `discard_own_personal_area`, in deren Transaktion.
    pub(super) fn discard_area(&self, tx: &Connection, ctx: &crate::dbfile::file::AuditCtx, area: &str, owner: &str) -> Result<(), Fault> {
        let sub: std::collections::HashSet<String> = self.rings_for_write()?.subtree(area).into_iter().collect();
        let mut counts = Vec::new();
        for (table, col) in [("connections", "folder_id"), ("credentials", "scope"), ("profiles", "scope")] {
            let ids = ids_in(tx, table, col, &sub)?;
            for row in &ids {
                tx.execute(&format!("DELETE FROM {table} WHERE id = ?1"), params![row]).map_err(sql_err)?;
            }
            counts.push(ids.len());
        }
        let folders = ids_in(tx, "folders", "id", &sub)?;
        for g in &folders {
            tx.execute("DELETE FROM folders WHERE id = ?1", params![g]).map_err(sql_err)?;
            drop_folder_access(tx, g)?;
        }
        self.rings_dirty();
        let details = format!(
            "von {owner}, ohne Übernahme gelöscht: {} Ordner, {} Verbindungen, {} Zugangsdaten, {} Einstellungen",
            folders.len(),
            counts[0],
            counts[1],
            counts[2]
        );
        ctx.audit(tx, "Persönlichen Bereich verworfen", "Ordner", area, &details)
    }
}

/// Das eigene Konto: jede Rolle darf das, der Server erlaubt dafür nur die eigene Zeile (`OWN`).
impl DbFile {
    /// Prüft Kennwort und Schlüsseldatei gegen die Datei (nicht gegen den Stand beim Öffnen) und
    /// liefert den Kontoschlüssel (KEK) und ob das Konto eine Schlüsseldatei hat.
    pub(super) fn own_kek(&self, current: &Login) -> Result<(SecretKey, bool), Fault> {
        let id = self.me().id;
        let (salt, wrapped, uses_keyfile): (Vec<u8>, Vec<u8>, bool) = self
            .conn()
            .query_row("SELECT salt, wrapped_key, uses_keyfile FROM users WHERE id=?1", params![id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0))
            })
            .map_err(sql_err)?;
        let kek = login_kek(current, uses_keyfile, &salt, read_kdf(self.conn())?)?;
        crypto::open(&kek, &wrapped, format!("dbkey:{id}").as_bytes()).map_err(|_| Kind::WrongPassword)?;
        Ok((kek, uses_keyfile))
    }

    /// Neue Schlüssel für das eigene Konto: neues Salz und neuer Signierschlüssel
    /// (bestätigt vom bisherigen, damit die Kette prüfbar bleibt). Beim Pflichtwechsel auch ein
    /// neuer Box-Schlüssel, den alten kennt der Administrator; sonst bleibt er. Das OTP-Geheimnis
    /// hängt am Kontoschlüssel und wird neu verpackt. Bestätigung und Protokoll unterschreibt der
    /// bisherige Signierschlüssel laut Datei (mit dem alten KEK ausgepackt), nicht der vom Öffnen:
    /// hat ein anderes Programm das Konto inzwischen gewechselt, gilt nur dessen Schlüssel als
    /// neuester. Im Speicher wechselt er erst nach dem Commit. Liefert den neuen KEK.
    /// `reseal`: die Schlüsseldatei wechselt, die eigenen offenen persönlichen Bereiche bekommen in
    /// derselben Transaktion eine neue Schlüsselgeneration und einen neuen Wiederherstellungscode
    /// (`rotate_areas_for_keyfile_in`); der kommt mit dem KEK zurück, zum einmaligen Anzeigen.
    fn rotate_own_key(
        &self,
        old_kek: &SecretKey,
        password: &str,
        keyfile: Option<&[u8]>,
        must_change: bool,
        reseal: bool,
        reason: &str,
    ) -> Result<(SecretKey, Option<String>), Fault> {
        let id = self.me().id;
        type Row = (bool, Vec<u8>, Option<Vec<u8>>, Option<Vec<u8>>);
        let (fresh_box, wrapped_sign, wrapped_box, otp_sealed): Row = self
            .conn()
            .query_row("SELECT must_change, wrapped_sign, wrapped_box, otp_secret FROM users WHERE id=?1", params![id], |r| {
                Ok((r.get::<_, i64>(0)? != 0, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .map_err(sql_err)?;
        let unreadable = || t("Die Schlüssel des eigenen Kontos lassen sich nicht öffnen.", "The keys of your own account cannot be opened.").to_string();
        let seed = crypto::open(old_kek, &wrapped_sign, format!("sign:{id}").as_bytes()).map_err(|_| unreadable())?;
        let old_signer = ed25519_dalek::SigningKey::from_bytes(&seed.try_into().map_err(|_| unreadable())?);
        let keep = match (fresh_box, wrapped_box) {
            (false, Some(w)) => {
                let b = crypto::open(old_kek, &w, format!("box:{id}").as_bytes()).map_err(|_| unreadable())?;
                Some(SecretKey(b.try_into().map_err(|_| unreadable())?))
            }
            _ => None,
        };
        let otp_plain = match &otp_sealed {
            Some(s) => Some(crypto::open(old_kek, s, format!("otp:{id}").as_bytes()).map_err(|_| unreadable())?),
            None => None,
        };
        let (nu, new_signer, boxkey, kek) = wrap_for_user(&self.key(), &id, password, read_kdf(self.conn())?, keep.as_ref(), keyfile)?;
        let otp_blob = otp_plain.map(|p| crypto::seal(&kek, &p, format!("otp:{id}").as_bytes()));
        let endorsement = crypto::sign(&old_signer, &key_endorsement_msg(&id, &nu.pubkey));
        let now = now_string();
        let code = self.write_as(&old_signer, |tx, ctx| {
            // Unter der Schreibsperre: hat ein anderes Programm das Konto seit dem Lesen gewechselt,
            // wäre die Bestätigung nicht mehr vom neuesten Schlüssel
            let current: Vec<u8> = tx.query_row("SELECT wrapped_sign FROM users WHERE id=?1", params![id], |r| r.get(0)).map_err(sql_err)?;
            if current != wrapped_sign {
                return Err(t(
                    "Das Konto wurde inzwischen an anderer Stelle geändert. Bitte nochmal versuchen.",
                    "The account was changed elsewhere in the meantime. Please try again.",
                )
                .into());
            }
            // Frischer Box-Schlüssel: die eigenen Freigaben dafür neu verpacken (nur Spalte
            // `wrapped`, mehr darf das Konto an `group_access` nicht ändern)
            if keep.is_none() {
                self.rewrap_grants(tx, &id, &nu.box_pub, false)?;
            }
            // Vor dem neuen Schlüssel: `own_key` zählt am Stand vor dem Wechsel
            let code = if reseal { self.rotate_areas_for_keyfile_in(tx, ctx, keyfile, &nu.box_pub)? } else { None };
            let wrapped_key = ctx.wrap_db_key(&kek, &id);
            tx.execute(
                "UPDATE users SET salt=?1, wrapped_key=?2, wrapped_sign=?3, must_change=?4, box_pub=?5, box_sig=?6, wrapped_box=?7,
                                  uses_keyfile=?8, otp_secret=?9, key_box=NULL WHERE id=?10",
                params![
                    nu.salt,
                    wrapped_key,
                    nu.wrapped_sign,
                    must_change as i64,
                    nu.box_pub,
                    nu.box_sig,
                    nu.wrapped_box,
                    keyfile.is_some() as i64,
                    otp_blob,
                    id
                ],
            )
            .map_err(sql_err)?;
            tx.execute(
                "INSERT INTO user_keys (user_id, pubkey, endorsed_by, endorsement, created_at) VALUES (?1, ?2, ?1, ?3, ?4)",
                params![id, nu.pubkey, endorsement, now],
            )
            .map_err(sql_err)?;
            ctx.audit(tx, reason, "Benutzer", &id, "")?;
            Ok(code)
        })?;
        self.set_own_keys(new_signer, boxkey, nu.salt, must_change, keyfile);
        Ok((kek, code))
    }

    /// Eigenes Kennwort ändern, auch der Pflichtwechsel nach Anlegen oder Zurücksetzen (danach
    /// ist er erledigt). Die Schlüsseldatei aus `old` bleibt. Liefert den neuen KEK.
    pub fn change_own_password(&self, old: &Login, new_password: &str) -> Result<SecretKey, Fault> {
        check_password_len(new_password)?;
        let (old_kek, uses_keyfile) = self.own_kek(old)?;
        let keyfile = if uses_keyfile { old.keyfile.as_deref() } else { None };
        self.rotate_own_key(&old_kek, new_password, keyfile, false, false, "Eigenes Kennwort geändert").map(|(kek, _)| kek)
    }

    /// Schlüsseldatei einrichten (Hash aus `keyfile_hash`) oder mit `None` entfernen; das
    /// Kennwort bleibt. Verlangt der Administrator sie, lässt sie sich nicht entfernen. Die
    /// Wiederherstellung des eigenen persönlichen Bereichs hängt danach an der neuen (ohne: keine).
    /// Liefert den neuen KEK und, wenn ein offener Bereich dabei einen neuen Schlüssel bekam, dessen
    /// neuen Wiederherstellungscode (einmal anzeigen, gespeichert wird er nirgends).
    pub fn set_own_keyfile(&self, current: &Login, keyfile: Option<Vec<u8>>) -> Result<(SecretKey, Option<String>), Fault> {
        let (old_kek, _) = self.own_kek(current)?;
        let u = self.user(&self.me().id)?;
        // Der Superadmin tauscht sie nur aus
        if keyfile.is_none() && self.is_protected_superadmin(&u.id) {
            return Err(superadmin_keyfile().into());
        }
        if keyfile.is_none() && u.required.keyfile {
            return Err(t(
                "Für dein Konto ist die Schlüsseldatei Pflicht. Entfernen kann sie nur ein Administrator (Kennwort zurücksetzen).",
                "A key file is mandatory for your account. Only an administrator can remove it (reset password).",
            )
            .into());
        }
        let reason = if keyfile.is_some() { "Schlüsseldatei eingerichtet" } else { "Schlüsseldatei entfernt" };
        // Ein offener Pflichtwechsel bleibt offen: das Kennwort kennt weiter der Administrator
        self.rotate_own_key(&old_kek, &current.password, keyfile.as_deref(), u.must_change, true, reason)
    }

    /// OTP einrichten (Base32 oder `otpauth://`-Link) oder mit `None` abschalten. Das Geheimnis
    /// wird mit dem Kontoschlüssel verpackt (`otp_secret`) und, mit `server_pub`, auch für den
    /// Server (`otp_server`); sonst bleibt `otp_server` leer. Verlangt der Administrator OTP,
    /// lässt es sich nicht abschalten.
    pub fn set_own_otp(&self, current: &Login, secret: Option<&str>, server_pub: Option<&[u8]>) -> Result<(), Fault> {
        let (kek, _) = self.own_kek(current)?;
        let id = self.me().id;
        match secret {
            Some(s) => {
                crate::otp::Totp::parse(s).map_err(|err| format!("{}: {err}", t("Das OTP-Geheimnis ist ungültig", "The OTP secret is invalid")))?;
            }
            None if self.user(&id)?.required.otp => {
                return Err(t(
                    "Für dein Konto ist OTP Pflicht. Abschalten kann es nur ein Administrator.",
                    "OTP is mandatory for your account. Only an administrator can turn it off.",
                )
                .into());
            }
            None => {}
        }
        let sealed = secret.map(|s| crypto::seal(&kek, s.as_bytes(), format!("otp:{id}").as_bytes()));
        let server = match (secret, server_pub) {
            (Some(s), Some(k)) => Some(crate::otp::server_blob(k, &id, s)?),
            _ => None,
        };
        let reason = if secret.is_some() { "OTP eingerichtet" } else { "OTP entfernt" };
        self.write(|tx, ctx| {
            tx.execute("UPDATE users SET otp_secret=?1, otp_server=?2 WHERE id=?3", params![sealed, server, id]).map_err(sql_err)?;
            ctx.audit(tx, reason, "Benutzer", &id, "")
        })?;
        // Kein Lesen nach dem Commit: ein Fehler dort hieße "gescheitert", obwohl geschrieben
        self.set_own_otp_flag(secret.is_some());
        Ok(())
    }

    /// Hat das eigene Konto OTP, aber kein `otp_server` für diesen Server-Schlüssel (nie verpackt,
    /// Datei erst später auf den Server gezogen, Server-Schlüssel neu)? Dann prüft der Server den
    /// Code nicht und das Geheimnis sollte neu verpackt werden. Ein leerer `server_pub` passt zu
    /// keinem Blob, gilt also als fehlend.
    pub fn otp_server_missing(&self, server_pub: &[u8]) -> bool {
        // Lesefehler: `false`, also nichts nachholen. Die Anmeldung schreibt nur, wenn wirklich
        // etwas fehlt; beim nächsten Anmelden wird erneut gefragt.
        let row: Option<(bool, Option<Vec<u8>>)> = self
            .conn()
            .query_row("SELECT otp_secret IS NOT NULL, otp_server FROM users WHERE id=?1", params![self.me().id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()
            .flatten();
        let fits = |b: &[u8]| !server_pub.is_empty() && b.starts_with(server_pub);
        matches!(row, Some((true, server)) if !server.as_deref().is_some_and(fits))
    }

    /// Verpackt das eigene OTP-Geheimnis neu für den Server-Schlüssel `server_pub` (`otp_server`),
    /// etwa nach `remoteject-server --otp-reset`. `otp_secret` bleibt. Ohne OTP am Konto nichts zu tun.
    pub fn repack_own_otp(&self, kek: &SecretKey, server_pub: &[u8]) -> Result<(), Fault> {
        let id = self.me().id;
        let sealed: Option<Vec<u8>> =
            self.conn().query_row("SELECT otp_secret FROM users WHERE id=?1", params![id], |r| r.get(0)).map_err(sql_err)?;
        let Some(sealed) = sealed else { return Ok(()) };
        let plain = crypto::open(kek, &sealed, format!("otp:{id}").as_bytes()).map_err(|_| Fault::from(Kind::BadLogin))?;
        let secret = String::from_utf8(plain).map_err(|_| Fault::from(Kind::BadLogin))?;
        let server = crate::otp::server_blob(server_pub, &id, &secret)?;
        self.write(|tx, ctx| {
            tx.execute("UPDATE users SET otp_server=?1 WHERE id=?2", params![server, id]).map_err(sql_err)?;
            ctx.audit(tx, "OTP für den Server verpackt", "Benutzer", &id, "")
        })
    }

    /// Steht der eigene Box-Schlüssel in der Datei, signiert vom neuesten eigenen Signierschlüssel?
    /// Ohne lesbaren Box-Schlüssel oder bei einem Lesefehler gibt es nichts zu tun: `true`.
    pub fn own_box_signed(&self) -> bool {
        let Some(boxkey) = self.boxkey() else { return true };
        let mine = crypto::box_public(&boxkey);
        self.box_pubs_checked().map(|p| p.get(&self.me().id).cloned().flatten().as_deref() == Some(mine.as_slice())).unwrap_or(true)
    }

    /// Trägt den eigenen Box-Schlüssel ein und signiert ihn (Konto aus einer Fassung ohne
    /// Signatur, oder ein fremder Schlüssel wurde untergeschoben). Signiert wird nie der
    /// vorhandene, nur der eigene. Erst danach lassen sich Ringe an das Konto verpacken. Schreibt
    /// nur, wenn es nötig ist. Steht dort ein anderer, gültig signierter, hat das Konto an einem
    /// anderen PC neue Schlüssel bekommen: diese Sitzung hat die alten und dreht nichts zurück.
    pub fn sign_own_box_key(&self) -> Result<(), Fault> {
        if self.own_box_signed() {
            return Ok(());
        }
        if self.box_pubs_checked()?.get(&self.me().id).is_some_and(Option::is_some) {
            return Err(t(
                "Das Kennwort dieses Kontos wurde an einem anderen PC neu gesetzt. Bitte die Datenbank schließen und neu anmelden.",
                "The password of this account was set again on another PC. Please close the database and log in again.",
            )
            .into());
        }
        let Some(boxkey) = self.boxkey() else { return Ok(()) };
        let (id, pk) = (self.me().id, crypto::box_public(&boxkey));
        let sig = crypto::sign(&self.signer(), &box_sig_msg(&id, &pk));
        self.write(|tx, ctx| {
            tx.execute("UPDATE users SET box_pub=?1, box_sig=?2 WHERE id=?3", params![pk, sig, id]).map_err(sql_err)?;
            ctx.audit(tx, "Box-Schlüssel signiert", "Benutzer", &id, "")
        })
    }

    /// Prüft einen OTP-Code lokal mit dem Kontoschlüssel, ohne zu schreiben: ohne OTP am Konto
    /// immer `Ok`, kein Code `NeedOtp`, falscher Code `BadOtp`.
    pub fn verify_own_otp(&self, kek: &SecretKey, code: &str) -> Result<(), Fault> {
        let id = self.me().id;
        let sealed: Option<Vec<u8>> =
            self.conn().query_row("SELECT otp_secret FROM users WHERE id=?1", params![id], |r| r.get(0)).map_err(sql_err)?;
        check_otp(&id, sealed.as_deref(), kek, code)
    }
}

#[cfg(test)]
mod tests {
    use crate::fault::Kind;
    use std::path::PathBuf;

    use crate::dbfile::crypto::{self, KdfParams, SecretKey};
    use crate::dbfile::file::tests::tmp_file;
    use crate::dbfile::file::{AccountState, 
        create_keyfile, keyfile_hash, Account, DbFile, Login, Required, Role,
    };
    use crate::dbfile::local::LocalState;
    use crate::dbfile::store::FileStore;
    use crate::model::*;
    use crate::store::{FileOps, Store};

    const ADMIN_ONLY: [&str; 2] = ["Das darf nur ein Administrator.", "Only an administrator may do that."];
    const READER: [&str; 2] = ["Deine Rolle (Leser) darf nichts ändern.", "Your role (reader) may not change anything."];
    const LAST_ADMIN: [&str; 2] =
        ["Es muss mindestens ein aktiver Administrator bleiben.", "At least one active administrator must remain."];

    fn login(pw: &str) -> Login {
        Login { password: pw.into(), ..Default::default() }
    }

    /// Neue Datei mit dem Administrator `admin`/`pw`.
    fn new_db() -> (DbFile, PathBuf) {
        let p = tmp_file();
        let f = DbFile::create(&p, "IT", "admin", "Admin", &login("pw"), KdfParams::minimum()).unwrap();
        (f, p)
    }

    fn user(f: &DbFile, name: &str) -> Account {
        f.users().into_iter().find(|u| u.username == name).unwrap()
    }

    /// Legt ein Konto an und meldet es mit dem Startkennwort an.
    fn open_as(f: &DbFile, p: &PathBuf, name: &str, role: Role) -> DbFile {
        f.add_user(name, name, role, Required::default(), "start-pw-123").unwrap();
        DbFile::open(p, name, &login("start-pw-123")).unwrap().0
    }

    #[test]
    fn add_user_then_login_must_change() {
        let (f, p) = new_db();
        f.add_user("leser", "Leser", Role::Reader, Required::default(), "start-pw-123").unwrap();
        let (g, _) = DbFile::open(&p, "leser", &login("start-pw-123")).unwrap();
        let me = g.me();
        assert!(me.must_change);
        assert_eq!(me.role, Role::Reader);
        assert_eq!((me.display_name.as_str(), me.state, me.otp, me.uses_keyfile), ("Leser", AccountState::Active, false, false));
        let endorsed: Vec<String> = g
            .conn()
            .prepare("SELECT endorsed_by FROM user_keys WHERE user_id=?1")
            .unwrap()
            .query_map([&me.id], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(endorsed, vec![f.me().id]);
        assert!(g.verify_audit().is_ok());
        // Name ohne Groß/Klein schon vergeben, leerer Name oder Anzeigename
        assert!(f.add_user("LESER", "x", Role::Reader, Required::default(), "start-pw-123").is_err());
        assert!(f.add_user("  ", "x", Role::Reader, Required::default(), "start-pw-123").is_err());
        let err = f.add_user("neu", "  ", Role::Reader, Required::default(), "start-pw-123").err().unwrap();
        assert!(["Der Anzeigename fehlt.", "The display name is missing."].contains(&err.text.as_str()), "{err}");
        assert!(f.update_user(&me.id, " ", Role::Reader, AccountState::Active, Required::default()).is_err());
        let names: Vec<String> = f.users().into_iter().map(|u| u.username).collect();
        assert_eq!(names, ["admin", "leser"]);
    }

    #[test]
    fn only_admin_manages_accounts() {
        let (f, p) = new_db();
        f.add_user("leser", "Leser", Role::Reader, Required::default(), "start-pw-123").unwrap();
        let id = user(&f, "leser").id;
        let g = open_as(&f, &p, "bearbeiter", Role::Editor);
        let n0 = f.verify_audit().unwrap();
        let errs = [
            g.add_user("neu", "Neu", Role::Reader, Required::default(), "start-pw-123").err(),
            g.update_user(&id, "Leser", Role::Editor, AccountState::Active, Required::default()).err(),
            g.reset_password(&id, "start-pw-456").err(),
            g.reset_user_otp(&id).err(),
            g.remove_user(&id, false).err(),
        ];
        for err in errs {
            assert!(ADMIN_ONLY.contains(&err.as_deref().unwrap()), "{err:?}");
        }
        assert_eq!(f.verify_audit().unwrap(), n0);
    }

    #[test]
    fn last_admin_cannot_be_demoted() {
        let (f, p) = new_db();
        let me = f.me();
        let n0 = f.verify_audit().unwrap();
        let before = std::fs::read(&p).unwrap();
        for (role, state) in [(Role::Editor, AccountState::Active), (Role::Admin, AccountState::Blocked), (Role::Admin, AccountState::Paused)] {
            let err = f.update_user(&me.id, "Admin", role, state, Required::default()).err().unwrap();
            assert!(LAST_ADMIN.contains(&err.text.as_str()), "{err}");
        }
        // Ohne echte Änderung wird nichts geschrieben
        f.update_user(&me.id, "Admin", Role::Admin, AccountState::Active, Required::default()).unwrap();
        assert_eq!(f.verify_audit().unwrap(), n0);
        assert_eq!(std::fs::read(&p).unwrap(), before);
        // Mit einem zweiten Administrator geht es, die eigene Rolle gilt sofort
        f.add_user("chef", "Chef", Role::Admin, Required::default(), "start-pw-123").unwrap();
        f.update_user(&me.id, "Admin", Role::Editor, AccountState::Active, Required { otp: true, keyfile: false }).unwrap();
        assert_eq!(f.me().role, Role::Editor);
        assert_eq!(f.verify_audit().unwrap(), n0 + 2);
        assert_eq!(user(&f, "admin").required, Required { otp: true, keyfile: false });
    }

    #[test]
    fn reset_password_clears_factors() {
        let (f, p) = new_db();
        let req = Required { otp: true, keyfile: true };
        f.add_user("leser", "Leser", Role::Reader, req, "start-pw-123").unwrap();
        let id = user(&f, "leser").id;
        // Faktoren wie nach dem Einrichten (das Einrichten selbst kommt mit dem eigenen Konto)
        rusqlite::Connection::open(&p)
            .unwrap()
            .execute("UPDATE users SET must_change=0, uses_keyfile=1, otp_secret=x'01', otp_server=x'02' WHERE id=?1", [&id])
            .unwrap();
        let u = user(&f, "leser");
        assert!(!u.must_change && u.uses_keyfile && u.otp);
        f.reset_password(&id, "start-pw-456").unwrap();
        let u = user(&f, "leser");
        assert!(u.must_change && !u.uses_keyfile && !u.otp);
        assert_eq!(u.required, req);
        let server: Option<Vec<u8>> = f.conn().query_row("SELECT otp_server FROM users WHERE id=?1", [&id], |r| r.get(0)).unwrap();
        assert!(server.is_none());
        let (g, _) = DbFile::open(&p, "leser", &login("start-pw-456")).unwrap();
        assert!(g.me().must_change);
        assert!(DbFile::open(&p, "leser", &login("start-pw-123")).is_err());
        assert!(f.verify_audit().is_ok());
        // Das eigene Kennwort nicht über das Zurücksetzen
        assert!(f.reset_password(&f.me().id, "start-pw-789").is_err());
    }

    #[test]
    fn reset_user_otp_only_when_set() {
        let (f, p) = new_db();
        f.add_user("leser", "Leser", Role::Reader, Required::default(), "start-pw-123").unwrap();
        let id = user(&f, "leser").id;
        let n0 = f.verify_audit().unwrap();
        f.reset_user_otp(&id).unwrap();
        assert_eq!(f.verify_audit().unwrap(), n0, "ohne OTP nichts zu tun");
        rusqlite::Connection::open(&p).unwrap().execute("UPDATE users SET otp_secret=x'01' WHERE id=?1", [&id]).unwrap();
        assert!(user(&f, "leser").otp);
        f.reset_user_otp(&id).unwrap();
        assert!(!user(&f, "leser").otp);
        assert_eq!(f.verify_audit().unwrap(), n0 + 1);
    }

    /// Ein Lesefehler heißt nicht "Konto gibt es nicht"
    #[test]
    fn lookup_errors_are_reported() {
        let (f, p) = new_db();
        f.add_user("leser", "Leser", Role::Reader, Required::default(), "start-pw-123").unwrap();
        let id = user(&f, "leser").id;
        rusqlite::Connection::open(&p).unwrap().execute_batch("ALTER TABLE users RENAME TO users_weg").unwrap();
        for err in [f.reset_user_otp(&id).err().unwrap(), f.update_user(&id, "L", Role::Reader, AccountState::Active, Required::default()).err().unwrap()] {
            assert!(err.contains("users"), "{err}");
        }
    }

    #[test]
    fn remove_needs_deactivated() {
        let (f, p) = new_db();
        f.add_user("leser", "Leser", Role::Reader, Required::default(), "start-pw-123").unwrap();
        let id = user(&f, "leser").id;
        assert!(f.remove_user(&id, false).is_err(), "aktives Konto");
        assert!(f.remove_user(&f.me().id, false).is_err(), "eigenes Konto");
        f.update_user(&id, "Leser", Role::Reader, AccountState::Blocked, Required::default()).unwrap();
        let name = f.remove_user(&id, false).unwrap();
        assert_eq!(name, format!("entfernt-{}-leser", chrono::Local::now().format("%Y-%m-%d")));
        assert!(f.users().iter().all(|u| u.id != id));
        assert!(f.verify_audit().is_ok());
        assert!(f.remove_user(&id, false).is_err(), "schon entfernt");
        assert!(DbFile::open(&p, "leser", &login("start-pw-123")).is_err());
        assert!(DbFile::open(&p, &name, &login("start-pw-123")).is_err());
        // Der Name ist wieder frei
        f.add_user("leser", "Leser", Role::Reader, Required::default(), "start-pw-123").unwrap();
        assert!(f.verify_audit().is_ok());
    }

    #[test]
    fn editor_writes_content_not_config() {
        let (f, p) = new_db();
        let s = FileStore::new(open_as(&f, &p, "bearbeiter", Role::Editor), LocalState::open_memory());
        let folder = Folder::new(ROOT_FOLDER, "Kunden");
        s.save_folder(&folder).unwrap();
        let mut c = Connection::new(&folder.id, Protocol::Rdp);
        c.name = "DC01".into();
        s.save_connection(&c).unwrap();
        let cr = Credential::new(Protocol::Rdp, false);
        s.save_credential(&cr).unwrap();
        s.save_setting_profile(&SettingProfile::new(Protocol::Rdp, false)).unwrap();
        s.delete_credential(&cr.id).unwrap();
        let denied = [
            s.set_config_blob(Protocol::Rdp, br#"{"x":1}"#.to_vec()).err(),
            s.save_app(&ExtApp { name: "Ping".into(), ..Default::default() }).err(),
            s.save_keyseq(&KeySequence { id: "K1".into(), name: "K".into(), ..Default::default() }).err(),
            s.save_icon(&IconRow { id: "I1".into(), png: vec![1], system: false, name: "I".into() }).err(),
            FileOps::rename(&s, "Technik").err(),
        ];
        for err in denied {
            assert!(ADMIN_ONLY.contains(&err.as_deref().unwrap()), "{err:?}");
        }
        assert!(s.verify_audit().is_ok());

        let r = FileStore::new(open_as(&f, &p, "leser", Role::Reader), LocalState::open_memory());
        let mut c2 = c.clone();
        c2.name = "DC02".into();
        let err = r.save_connection(&c2).err().unwrap();
        assert!(READER.contains(&err.text.as_str()), "{err}");
        let err = r.set_config_blob(Protocol::Rdp, br#"{"x":2}"#.to_vec()).err().unwrap();
        assert!(READER.contains(&err.text.as_str()), "{err}");
        // Unverändert speichern scheitert auch beim Leser nicht (nur Nutzungsdaten)
        r.save_connection(&c).unwrap();
    }

    const WRONG_PW: [&str; 2] = ["Das Kennwort stimmt nicht.", "The password is wrong."];

    fn box_pub(f: &DbFile, id: &str) -> Vec<u8> {
        f.conn().query_row("SELECT box_pub FROM users WHERE id=?1", [id], |r| r.get(0)).unwrap()
    }

    /// Wer die Signierschlüssel des Kontos bestätigt hat, in der Reihenfolge der Einträge
    fn endorsers(f: &DbFile, id: &str) -> Vec<String> {
        let mut st = f.conn().prepare("SELECT endorsed_by FROM user_keys WHERE user_id=?1 ORDER BY rowid").unwrap();
        st.query_map([id], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    }

    fn with_code(pw: &str, code: &str) -> Login {
        Login { password: pw.into(), otp: code.into(), ..Default::default() }
    }

    fn unix_now() -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
    }

    /// Richtiger Code jetzt und einer, der auch eine Periode davor und danach nicht gilt
    fn codes(secret: &str) -> (String, String) {
        let t = crate::otp::Totp::parse(secret).unwrap();
        let now = unix_now();
        let near = [t.code_at(now - 30), t.code_at(now), t.code_at(now + 30), t.code_at(now + 60)];
        let wrong = (0..4).map(|i| format!("{i:06}")).find(|c| !near.contains(c)).unwrap();
        (t.code_at(now), wrong)
    }

    #[test]
    fn first_change_gives_fresh_box_key() {
        let (f, p) = new_db();
        let g = open_as(&f, &p, "leser", Role::Reader);
        let id = g.me().id;
        let before = box_pub(&g, &id);
        let kek = g.change_own_password(&login("start-pw-123"), "neu-kennwort-1").unwrap();
        assert_ne!(box_pub(&g, &id), before, "den alten Box-Schlüssel kennt der Administrator");
        assert!(!g.me().must_change);
        assert!(!user(&f, "leser").must_change);
        assert_eq!(DbFile::open(&p, "leser", &login("start-pw-123")).err().unwrap(), Kind::BadLogin);
        let (h, kek2) = DbFile::open(&p, "leser", &login("neu-kennwort-1")).unwrap();
        assert_eq!(kek.0, kek2.0, "der zurückgegebene KEK passt");
        assert!(!h.me().must_change);
        assert_eq!(endorsers(&g, &id), [f.me().id, id.clone()]);
        assert!(g.verify_audit().is_ok());
        assert!(f.verify_audit().is_ok());
    }

    #[test]
    fn normal_change_keeps_box_key() {
        let (f, p) = new_db();
        let g = open_as(&f, &p, "leser", Role::Reader);
        let id = g.me().id;
        g.change_own_password(&login("start-pw-123"), "neu-kennwort-1").unwrap();
        let bp = box_pub(&g, &id);
        let n = endorsers(&g, &id).len();
        let kek = g.change_own_password(&login("neu-kennwort-1"), "neu-kennwort-2").unwrap();
        assert_eq!(box_pub(&g, &id), bp);
        let e = endorsers(&g, &id);
        assert_eq!((e.len(), e.last().unwrap()), (n + 1, &id));
        // Der behaltene Box-Schlüssel ist mit dem neuen KEK verpackt
        let wrapped: Vec<u8> = g.conn().query_row("SELECT wrapped_box FROM users WHERE id=?1", [&id], |r| r.get(0)).unwrap();
        let boxkey = crypto::open(&kek, &wrapped, format!("box:{id}").as_bytes()).unwrap();
        assert_eq!(crypto::box_public(&SecretKey(boxkey.try_into().unwrap())), bp);
        assert!(DbFile::open_with_kek(&p, "leser", &kek).is_ok());
        assert!(g.check_password(&login("neu-kennwort-2")));
        assert!(g.verify_audit().is_ok());
        // Zu kurz geht nicht
        assert!(g.change_own_password(&login("neu-kennwort-2"), "kurz").is_err());
    }

    #[test]
    fn wrong_old_password_changes_nothing() {
        let (f, p) = new_db();
        let head = f.audit_head();
        let before = std::fs::read(&p).unwrap();
        let signer = f.signer().verifying_key();
        let errs = [
            f.change_own_password(&login("falsch"), "neu-kennwort-1").err(),
            f.set_own_keyfile(&login("falsch"), Some(vec![7; 32])).err(),
            f.set_own_otp(&login("falsch"), Some("JBSWY3DPEHPK3PXP"), None).err(),
        ];
        for err in errs {
            assert!(WRONG_PW.contains(&err.as_deref().unwrap()), "{err:?}");
        }
        assert_eq!(f.audit_head(), head);
        assert_eq!(std::fs::read(&p).unwrap(), before);
        assert_eq!(f.signer().verifying_key(), signer);
        assert!(DbFile::open(&p, "admin", &login("pw")).is_ok());
    }

    #[test]
    fn keyfile_set_and_remove() {
        let (f, p) = new_db();
        let kp = tmp_file().with_extension("key");
        create_keyfile(&kp).unwrap();
        let kf = keyfile_hash(&kp).unwrap();
        let with = Login { password: "pw".into(), keyfile: Some(kf.clone()), ..Default::default() };
        let (kek, _) = f.set_own_keyfile(&login("pw"), Some(kf.clone())).unwrap();
        assert!(f.me().uses_keyfile);
        assert_eq!(DbFile::open(&p, "admin", &login("pw")).err().unwrap(), Kind::NeedKeyfile);
        let (_, kek2) = DbFile::open(&p, "admin", &with).unwrap();
        assert_eq!(kek.0, kek2.0);
        assert!(DbFile::open_with_kek(&p, "admin", &kek).is_ok());
        assert!(f.check_password(&with) && !f.check_password(&login("pw")));
        // Kennwortwechsel behält die Schlüsseldatei
        f.change_own_password(&with, "neu-kennwort-1").unwrap();
        let with = Login { password: "neu-kennwort-1".into(), keyfile: Some(kf.clone()), ..Default::default() };
        assert_eq!(DbFile::open(&p, "admin", &login("neu-kennwort-1")).err().unwrap(), Kind::NeedKeyfile);
        assert!(DbFile::open(&p, "admin", &with).is_ok());
        // Verlangt: nicht entfernbar
        let me = f.me().id;
        f.update_user(&me, "Admin", Role::Admin, AccountState::Active, Required { otp: false, keyfile: true }).unwrap();
        let head = f.audit_head();
        assert!(f.set_own_keyfile(&with, None).is_err());
        assert_eq!(f.audit_head(), head);
        assert!(f.me().uses_keyfile);
        // Nicht mehr verlangt: entfernen klappt, nur mit der Schlüsseldatei
        f.update_user(&me, "Admin", Role::Admin, AccountState::Active, Required::default()).unwrap();
        assert_eq!(f.set_own_keyfile(&login("neu-kennwort-1"), None).err().unwrap(), Kind::NeedKeyfile);
        f.set_own_keyfile(&with, None).unwrap();
        assert!(!f.me().uses_keyfile);
        assert!(DbFile::open(&p, "admin", &login("neu-kennwort-1")).is_ok());
        assert!(f.verify_audit().is_ok());
    }

    #[test]
    fn otp_on_file_open() {
        let (f, p) = new_db();
        let (secret, _) = crate::otp::new_account_secret("Remoteject", "admin");
        f.set_own_otp(&login("pw"), Some(&secret), None).unwrap();
        assert!(f.me().otp);
        let server: Option<Vec<u8>> = f.conn().query_row("SELECT otp_server FROM users WHERE id=?1", [&f.me().id], |r| r.get(0)).unwrap();
        assert!(server.is_none(), "ohne Server-Schlüssel kein otp_server");
        let before = std::fs::read(&p).unwrap();
        let (code, wrong) = codes(&secret);
        assert_eq!(DbFile::open(&p, "admin", &login("pw")).err().unwrap(), Kind::NeedOtp);
        assert_eq!(DbFile::open(&p, "admin", &with_code("pw", &wrong)).err().unwrap(), Kind::BadOtp);
        assert_eq!(DbFile::open(&p, "admin", &with_code("falsch", &code)).err().unwrap(), Kind::BadLogin);
        let (_, kek) = DbFile::open(&p, "admin", &with_code("pw", &code)).unwrap();
        assert!(DbFile::open_with_kek(&p, "admin", &kek).is_ok());
        assert!(DbFile::open_without_otp(&p, "admin", &login("pw")).is_ok());
        assert_eq!(std::fs::read(&p).unwrap(), before, "Öffnen schreibt nichts, auch kein Fehlversuch");
        // Lokale Prüfung mit dem Kontoschlüssel
        assert_eq!(f.verify_own_otp(&kek, "").err().unwrap(), Kind::NeedOtp);
        assert_eq!(f.verify_own_otp(&kek, &wrong).err().unwrap(), Kind::BadOtp);
        assert!(f.verify_own_otp(&kek, &code).is_ok());
        // Abschalten: wieder ohne Code
        f.set_own_otp(&login("pw"), None, None).unwrap();
        assert!(!f.me().otp);
        assert!(DbFile::open(&p, "admin", &login("pw")).is_ok());
        assert!(f.verify_own_otp(&kek, "").is_ok(), "ohne OTP nichts zu prüfen");
        assert!(f.set_own_otp(&login("pw"), Some("kein base32!"), None).is_err());
        assert!(f.verify_audit().is_ok());
    }

    /// `otp_server` folgt dem Server-Schlüssel; fehlt es oder passt es nicht, meldet das
    /// `otp_server_missing`
    #[test]
    fn otp_server_blob_follows_server_key() {
        let (f, _p) = new_db();
        let (_, pk) = crypto::new_box_key();
        let (_, other) = crypto::new_box_key();
        assert!(!f.otp_server_missing(&pk), "ohne OTP fehlt nichts");
        let (secret, _) = crate::otp::new_account_secret("Remoteject", "admin");
        f.set_own_otp(&login("pw"), Some(&secret), None).unwrap();
        assert!(f.otp_server_missing(&pk));
        f.set_own_otp(&login("pw"), Some(&secret), Some(&pk)).unwrap();
        let server: Vec<u8> = f.conn().query_row("SELECT otp_server FROM users WHERE id=?1", [&f.me().id], |r| r.get(0)).unwrap();
        assert_eq!(&server[..32], pk.as_slice());
        assert!(!f.otp_server_missing(&pk));
        assert!(f.otp_server_missing(&other), "für einen anderen Server verpackt");
        assert!(f.otp_server_missing(&[]), "leerer Server-Schlüssel passt zu nichts");
        f.set_own_otp(&login("pw"), None, Some(&pk)).unwrap();
        let server: Option<Vec<u8>> = f.conn().query_row("SELECT otp_server FROM users WHERE id=?1", [&f.me().id], |r| r.get(0)).unwrap();
        assert!(server.is_none());
        assert!(!f.otp_server_missing(&pk));
    }

    /// Neu verpacken für einen anderen Server-Schlüssel: `otp_server` passt danach, `otp_secret`
    /// bleibt, ein Protokolleintrag; ohne OTP schreibt es nichts.
    #[test]
    fn repack_own_otp_for_new_server_key() {
        let (f, _p) = new_db();
        let kek = f.change_own_password(&login("pw"), "neu-kennwort-1").unwrap();
        let (_, pk) = crypto::new_box_key();
        let (_, other) = crypto::new_box_key();
        let head = f.audit_head();
        f.repack_own_otp(&kek, &pk).unwrap();
        assert_eq!(f.audit_head(), head, "ohne OTP nichts geschrieben");
        let (secret, _) = crate::otp::new_account_secret("Remoteject", "admin");
        f.set_own_otp(&login("neu-kennwort-1"), Some(&secret), Some(&pk)).unwrap();
        let sealed = |f: &DbFile| -> Vec<u8> { f.conn().query_row("SELECT otp_secret FROM users WHERE id=?1", [&f.me().id], |r| r.get(0)).unwrap() };
        let before = sealed(&f);
        assert!(f.otp_server_missing(&other));
        f.repack_own_otp(&kek, &other).unwrap();
        assert!(!f.otp_server_missing(&other));
        assert!(f.otp_server_missing(&pk));
        assert_eq!(sealed(&f), before);
        assert_eq!(f.repack_own_otp(&SecretKey::random(), &pk).err().unwrap(), Kind::BadLogin);
        assert!(f.verify_audit().is_ok());
    }

    #[test]
    fn otp_survives_password_change() {
        let (f, p) = new_db();
        let (secret, _) = crate::otp::new_account_secret("Remoteject", "admin");
        f.set_own_otp(&login("pw"), Some(&secret), None).unwrap();
        let kek = f.change_own_password(&login("pw"), "neu-kennwort-1").unwrap();
        let (code, wrong) = codes(&secret);
        assert_eq!(DbFile::open(&p, "admin", &login("neu-kennwort-1")).err().unwrap(), Kind::NeedOtp);
        assert_eq!(DbFile::open(&p, "admin", &with_code("neu-kennwort-1", &wrong)).err().unwrap(), Kind::BadOtp);
        assert!(DbFile::open(&p, "admin", &with_code("neu-kennwort-1", &code)).is_ok());
        assert!(f.verify_own_otp(&kek, &code).is_ok());
        // Auch der Wechsel der Schlüsseldatei verpackt das Geheimnis neu
        let kf = vec![9u8; 32];
        f.set_own_keyfile(&login("neu-kennwort-1"), Some(kf.clone())).unwrap();
        let l = Login { password: "neu-kennwort-1".into(), keyfile: Some(kf), otp: code };
        assert!(DbFile::open(&p, "admin", &l).is_ok());
        assert!(f.me().otp);
        assert!(f.verify_audit().is_ok());
    }

    #[test]
    fn otp_required_cannot_be_removed() {
        let (f, _p) = new_db();
        let me = f.me().id;
        f.update_user(&me, "Admin", Role::Admin, AccountState::Active, Required { otp: true, keyfile: false }).unwrap();
        let (secret, _) = crate::otp::new_account_secret("Remoteject", "admin");
        f.set_own_otp(&login("pw"), Some(&secret), None).unwrap();
        let head = f.audit_head();
        assert!(f.set_own_otp(&login("pw"), None, None).is_err());
        assert_eq!(f.audit_head(), head);
        assert!(f.me().otp);
        // Neu einrichten geht
        let (secret2, _) = crate::otp::new_account_secret("Remoteject", "admin");
        f.set_own_otp(&login("pw"), Some(&secret2), None).unwrap();
    }

    #[test]
    fn key_snap_restores_signer() {
        // Ablauf wie beim gescheiterten Upload: Stand davor sichern, wechseln, Datei zurück
        let (f, _p) = new_db();
        let before = tmp_file();
        f.vacuum_into(&before).unwrap();
        let old = f.signer().verifying_key();
        let snap = f.key_snap();
        f.change_own_password(&login("pw"), "neu-kennwort-1").unwrap();
        assert_ne!(f.signer().verifying_key(), old, "jeder Wechsel bringt einen neuen Signierschlüssel");
        assert!(!f.check_password(&login("pw")));
        f.replace_from(&before).unwrap();
        assert_ne!(f.signer().verifying_key(), old, "die Datei allein bringt den alten Signierschlüssel nicht zurück");
        f.restore_keys(snap);
        assert_eq!(f.signer().verifying_key(), old);
        // Salz und Konto vom Stand davor: das alte Kennwort gilt wieder, das Protokoll bleibt gültig
        assert!(f.check_password(&login("pw")));
        assert!(!f.check_password(&login("neu-kennwort-1")));
        f.write(|tx, ctx| ctx.audit(tx, "Test", "Test", "", "")).unwrap();
        assert!(f.verify_audit().is_ok());
        let _ = std::fs::remove_file(before);
    }

    /// Zwei Programme auf derselben Datei wechseln nacheinander das Kennwort. Das zweite kennt den
    /// Signierschlüssel des ersten Wechsels nicht im Speicher; die Kette bleibt trotzdem linear,
    /// weil Bestätigung und Protokoll der neueste Schlüssel laut Datei unterschreibt.
    #[test]
    fn second_handle_endorses_with_newest_key() {
        let (f, p) = new_db();
        let (g, _) = DbFile::open(&p, "admin", &login("pw")).unwrap();
        let id = f.me().id;
        f.change_own_password(&login("pw"), "neu-kennwort-1").unwrap();
        g.change_own_password(&login("neu-kennwort-1"), "neu-kennwort-2").unwrap();
        g.write(|tx, ctx| ctx.audit(tx, "Test", "Test", "", "")).unwrap();
        assert!(g.verify_audit().is_ok());
        let (trusted, latest, _) = crate::dbfile::file::trusted_chain(g.conn()).unwrap();
        let newest = g.signer().verifying_key().to_bytes().to_vec();
        assert_eq!(latest[&id], newest, "der zweite neue Schlüssel ist der neueste vertraute");
        assert_eq!(trusted[&id].len(), 3);
        assert!(DbFile::open(&p, "admin", &login("neu-kennwort-2")).is_ok());
    }

    // ---- Rolle gegen das signierte Protokoll ------------------------------------------------

    /// Öffnet `name` mit dem Startkennwort aus `p`: Rolle und ob herabgestuft.
    fn opened_role(p: &std::path::Path, name: &str, pw: &str) -> (Role, bool) {
        let (g, _) = DbFile::open(p, name, &login(pw)).unwrap();
        (g.me().role, g.role_downgraded())
    }

    /// Kopie der Datei (mit allem aus dem WAL), um sie gezielt zu verändern.
    fn copy_of(f: &DbFile) -> PathBuf {
        let q = tmp_file();
        f.vacuum_into(&q).unwrap();
        q
    }

    /// Unverändert öffnet jedes Konto mit seiner Rolle, ohne Hinweis. Rolle direkt in der Datei
    /// angehoben (SQLite-Browser, Cache-Kopie): angemeldet wird als Leser, mit Hinweis.
    #[test]
    fn raised_role_in_file_opens_as_reader() {
        let (f, p) = new_db();
        f.add_user("leser", "Leser", Role::Reader, Required::default(), "start-pw-123").unwrap();
        f.add_user("bearbeiter", "Bearbeiter", Role::Editor, Required { otp: true, keyfile: false }, "start-pw-123").unwrap();
        f.add_user("chef", "Chef", Role::Admin, Required::default(), "start-pw-123").unwrap();
        assert_eq!(opened_role(&p, "admin", "pw"), (Role::Admin, false));
        assert_eq!(opened_role(&p, "leser", "start-pw-123"), (Role::Reader, false));
        assert_eq!(opened_role(&p, "bearbeiter", "start-pw-123"), (Role::Editor, false), "Tag vor \" Pflicht: …\"");
        assert_eq!(opened_role(&p, "chef", "start-pw-123"), (Role::Admin, false));
        let q = copy_of(&f);
        rusqlite::Connection::open(&q).unwrap().execute("UPDATE users SET role='admin' WHERE username IN ('leser', 'bearbeiter')", []).unwrap();
        assert_eq!(opened_role(&q, "leser", "start-pw-123"), (Role::Reader, true));
        assert_eq!(opened_role(&q, "bearbeiter", "start-pw-123"), (Role::Reader, true), "nie höher als signiert, im Zweifel Leser");
        assert_eq!(opened_role(&q, "admin", "pw"), (Role::Admin, false), "andere Konten unberührt");
        // Auch mit gemerktem Schlüssel
        let (_, kek) = DbFile::open(&q, "leser", &login("start-pw-123")).unwrap();
        let g = DbFile::open_with_kek(&q, "leser", &kek).unwrap();
        assert!(g.me().role == Role::Reader && g.role_downgraded());
        // Gesperrt, dann in der Datei wieder aktiviert: ebenso nur Leser
        let id = user(&f, "bearbeiter").id;
        f.update_user(&id, "Bearbeiter", Role::Editor, AccountState::Blocked, Required::default()).unwrap();
        let q = copy_of(&f);
        rusqlite::Connection::open(&q).unwrap().execute("UPDATE users SET active=1 WHERE id=?1", [&id]).unwrap();
        assert_eq!(opened_role(&q, "bearbeiter", "start-pw-123"), (Role::Reader, true));
    }

    /// Vom Administrator herabgestuft, dann in der Datei die Rolle zurückgesetzt und die
    /// Herabstufung im Protokoll verändert oder gelöscht: der ältere Eintrag "Administrator" zählt
    /// nicht, weil die Kette danach bricht. Ohne jeden Status-Eintrag ebenso Leser.
    #[test]
    fn tampered_demotion_opens_as_reader() {
        let (f, p) = new_db();
        f.add_user("chef", "Chef", Role::Admin, Required::default(), "start-pw-123").unwrap();
        let id = user(&f, "chef").id;
        f.update_user(&id, "Chef", Role::Reader, AccountState::Active, Required::default()).unwrap();
        f.write(|tx, ctx| ctx.audit(tx, "Test", "Test", "", "")).unwrap();
        assert_eq!(opened_role(&p, "chef", "start-pw-123"), (Role::Reader, false));
        let seq: i64 = f.conn().query_row("SELECT MAX(seq) FROM audit WHERE object_id=?1", [&id], |r| r.get(0)).unwrap();
        for tamper in ["UPDATE audit SET action='x' WHERE seq=?1", "UPDATE audit SET object_id='x' WHERE seq=?1", "DELETE FROM audit WHERE seq=?1"] {
            let q = copy_of(&f);
            let c = rusqlite::Connection::open(&q).unwrap();
            c.execute("UPDATE users SET role='admin' WHERE id=?1", [&id]).unwrap();
            c.execute(tamper, [seq]).unwrap();
            drop(c);
            assert_eq!(opened_role(&q, "chef", "start-pw-123"), (Role::Reader, true), "{tamper}");
        }
        // Signatur des Status-Eintrags kaputt: ebenso
        let q = copy_of(&f);
        rusqlite::Connection::open(&q).unwrap().execute("UPDATE audit SET sig=zeroblob(64) WHERE seq=?1", [seq]).unwrap();
        assert_eq!(opened_role(&q, "chef", "start-pw-123"), (Role::Reader, true));
        // Kein Status-Eintrag für das Konto
        let q = copy_of(&f);
        rusqlite::Connection::open(&q).unwrap().execute("UPDATE audit SET object_id='weg' WHERE object_id=?1", [&id]).unwrap();
        assert_eq!(opened_role(&q, "chef", "start-pw-123"), (Role::Reader, true));
        // Wieder befördert, wie es sich gehört: Administrator
        f.update_user(&id, "Chef", Role::Admin, AccountState::Active, Required::default()).unwrap();
        assert_eq!(opened_role(&p, "chef", "start-pw-123"), (Role::Admin, false));
    }

    /// Eine Datei mit einem einzigen Administrator und langer Geschichte (Kennwortwechsel,
    /// Schlüsseldatei, eigene Umbenennung, viele Einträge) öffnet weiter als Administrator, auch
    /// nach einer Kennwort-Rücksetzung eines anderen Kontos.
    #[test]
    fn long_history_keeps_signed_role() {
        let (f, p) = new_db();
        f.write(|tx, ctx| (0..300).try_for_each(|i| ctx.audit(tx, "Test", "Test", &i.to_string(), "x"))).unwrap();
        f.change_own_password(&login("pw"), "neu-kennwort-1").unwrap();
        f.set_own_keyfile(&login("neu-kennwort-1"), Some(vec![7u8; 32])).unwrap();
        let me = f.me();
        f.update_user(&me.id, "Admin neu", Role::Admin, AccountState::Active, Required::default()).unwrap();
        f.add_user("bearbeiter", "Bearbeiter", Role::Editor, Required::default(), "start-pw-123").unwrap();
        let id = user(&f, "bearbeiter").id;
        f.update_user(&id, "Bearbeiter", Role::Admin, AccountState::Active, Required::default()).unwrap();
        f.reset_password(&id, "start-pw-456").unwrap();
        let with_key = Login { password: "neu-kennwort-1".into(), keyfile: Some(vec![7u8; 32]), ..Default::default() };
        let (g, _) = DbFile::open(&p, "admin", &with_key).unwrap();
        assert_eq!((g.me().role, g.role_downgraded()), (Role::Admin, false));
        assert!(!f.role_downgraded(), "nach eigenen Änderungen neu gelesen");
        assert_eq!(opened_role(&p, "bearbeiter", "start-pw-456"), (Role::Admin, false));
        assert!(g.verify_audit().is_ok());
    }

    #[test]
    fn start_password_is_unambiguous() {
        for _ in 0..50 {
            let pw = super::generate_start_password();
            assert_eq!(pw.chars().count(), 14);
            assert!(pw.chars().all(|c| c.is_ascii_alphanumeric() && !"0O1lI".contains(c)), "{pw}");
        }
        assert_ne!(super::generate_start_password(), super::generate_start_password());
    }
}
