//! Persönlicher Bereich: ein geschützter Ordner direkt unter der Wurzel mit `owner` = Konto-ID.
//!
//! Sein Ring liegt in `group_access` nur für
//! den Besitzer (AAD `ring:{folder_id}:{user_id}` wie jeder Ring), nie für Administratoren. Mit
//! Schlüsseldatei steht der Ring zusätzlich in `folders.recovery`, nur mit ihr zu öffnen, und für
//! jedes Konto in `folders.recovery_code`, mit dem Wiederherstellungscode, den das Konto beim
//! Anlegen (oder Erneuern) einmal angezeigt bekommt. Gespeichert wird der Code nirgends. Ist ein
//! vertrauter Notfallschlüssel eingerichtet, steht der Ring außerdem in `folders.escrow`
//! (`escrow_in` in escrow.rs), im selben Schreibvorgang wie jede Änderung des Rings.

use crate::fault::Fault;
use rusqlite::{params, Connection as Sql, OptionalExtension};

use crate::dbfile::crypto::{self, SecretKey};
use crate::dbfile::file::{add_late_columns, folder_data, now_string, sql_err, trusted_chain, AuditCtx, DbFile};
use crate::dbfile::rings::{ring_bytes, ring_from, wrap_ring, Rings, ScopeRows};
use crate::i18n::t;
use crate::model::{Folder, ROOT_FOLDER};

/// Zustand des eigenen persönlichen Bereichs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersonalState {
    /// Keiner angelegt
    None,
    /// Angelegt und lesbar (Ordner-ID)
    Open(String),
    /// Angelegt, aber der Ring lässt sich nicht öffnen (etwa nach einem Reset durch einen
    /// Administrator). `has_keyfile_recovery`: in `folders.recovery` liegt er für die
    /// Schlüsseldatei, `has_code`: in `folders.recovery_code` für den Wiederherstellungscode;
    /// `recoverable`: einer der beiden Wege
    Locked { id: String, recoverable: bool, has_keyfile_recovery: bool, has_code: bool },
}

pub(crate) fn already() -> String {
    t("Du hast schon einen persönlichen Bereich.", "You already have a personal area.").into()
}

pub(crate) fn locked(recoverable: bool) -> String {
    if recoverable {
        t(
            "Dein persönlicher Bereich ist gesperrt. Stelle ihn mit Schlüsseldatei oder Wiederherstellungscode wieder her.",
            "Your personal area is locked. Restore it with your key file or recovery code.",
        )
    } else {
        t(
            "Dein persönlicher Bereich ist gesperrt und lässt sich nicht wiederherstellen, es gibt weder Schlüsseldatei noch Wiederherstellungscode dafür.",
            "Your personal area is locked and cannot be restored, there is neither a key file nor a recovery code for it.",
        )
    }
    .into()
}

fn nothing_locked() -> Fault {
    t("Es gibt keinen gesperrten persönlichen Bereich.", "There is no locked personal area.").into()
}

fn area_open() -> Fault {
    t("Der persönliche Bereich ist offen und wird nicht verworfen.", "The personal area is open and is not discarded.").into()
}

fn not_open() -> Fault {
    t("Es gibt keinen offenen persönlichen Bereich.", "There is no open personal area.").into()
}

fn wrong_keyfile() -> Fault {
    t("Diese Schlüsseldatei passt nicht zu deinem persönlichen Bereich.", "This key file does not match your personal area.").into()
}

fn no_keyfile_recovery() -> Fault {
    t(
        "Für diesen Bereich ist keine Schlüsseldatei hinterlegt. Bitte den Wiederherstellungscode verwenden.",
        "No key file is stored for this area. Please use the recovery code.",
    )
    .into()
}

fn wrong_code() -> Fault {
    t("Der Wiederherstellungscode passt nicht.", "The recovery code does not match.").into()
}

fn no_code() -> Fault {
    t("Für diesen Bereich ist kein Wiederherstellungscode hinterlegt.", "No recovery code is stored for this area.").into()
}

/// Verschieben aus dem Team in den Bereich.
pub(crate) fn team_into_area() -> String {
    t(
        "Team-Ordner und -Verbindungen lassen sich nicht in deinen persönlichen Bereich verschieben, dort wären sie für alle anderen verloren. Bitte kopieren.",
        "Team folders and connections cannot be moved into your personal area, they would be lost for everyone else. Please copy them.",
    )
    .into()
}

/// Verschieben aus dem Bereich ins Team: kopiert wird stattdessen.
pub(crate) fn area_stays() -> String {
    t(
        "Aus dem persönlichen Bereich wird nicht verschoben, sondern kopiert. Das Original bleibt dort.",
        "Nothing is moved out of the personal area, it is copied. The original stays there.",
    )
    .into()
}

/// Der Bereichsordner selbst: nicht löschen, verschieben, umbenennen, umsortieren.
pub(crate) fn area_fixed() -> String {
    t("Der persönliche Bereich bleibt, wo er ist. Ordner darin lassen sich ändern.", "The personal area stays where it is. Folders inside it can be changed.").into()
}

/// Ein Eintrag von `from` nach `to` (Ordner, in dem er liegt bzw. liegen soll) verschieben: nie
/// zwischen Team und Bereich, in keiner Richtung, und nie den Bereichsordner `folder` selbst.
pub(super) fn check_area_move(r: &Rings, folder: Option<&str>, from: &str, to: &str) -> Result<(), Fault> {
    if folder.is_some_and(|f| r.is_area(f)) {
        return Err(area_fixed().into());
    }
    let norm = |a: Option<String>| a.map(|a| a.to_lowercase());
    let (a, b) = (norm(r.area_of(from)), norm(r.area_of(to)));
    if a == b {
        Ok(())
    } else if b.is_some() {
        Err(team_into_area().into())
    } else {
        Err(area_stays().into())
    }
}

/// Ohne `own_key`: anlegen, ändern und wiederherstellen erst nach dem eigenen Kennwortwechsel.
pub(crate) fn need_own_key() -> Fault {
    t(
        "Den persönlichen Bereich gibt es erst nach dem eigenen Kennwortwechsel.",
        "The personal area is only available after your own password change.",
    )
    .into()
}

/// Konto mit Schlüsseldatei, deren Hash in dieser Sitzung fehlt (gemerkter Kontoschlüssel): ohne
/// sie gäbe es keine Wiederherstellung, also erst `confirm_own_keyfile`.
fn keyfile_needed() -> Fault {
    t(
        "Für die Wiederherstellung brauche ich einmal deine Schlüsseldatei. Bitte Kennwort und Schlüsseldatei bestätigen.",
        "To enable recovery your key file is needed once. Please confirm your password and key file.",
    )
    .into()
}

pub(super) fn no_box_key() -> String {
    t(
        "Die Schlüssel des eigenen Kontos lassen sich nicht öffnen. Bitte neu anmelden.",
        "The keys of your own account cannot be opened. Please sign in again.",
    )
    .into()
}

/// `own_key` des Kontos `user_id`: Der neueste vertraute Signierschlüssel ist vom Konto selbst
/// bestätigt (`user_keys.endorsed_by == user_id`). Nach dem Anlegen und nach einem Reset durch
/// einen Administrator hat der ihn bestätigt (und kennt das Startkennwort): falsch, bis zum
/// eigenen Kennwortwechsel. Das Gründungskonto bestätigt seinen ersten Schlüssel selbst
/// (`DbFile::create`, Anker der Kette in `trusted_chain`), es gilt also von Anfang an. Einen
/// Anker ohne Bestätiger gibt es nicht: `endorsed_by` ist Pflicht und der erste Schlüssel zählt
/// nur selbst bestätigt. Dazu muss der Pflichtwechsel erledigt sein (`must_change == 0`): eine
/// neue Schlüsseldatei vor dem Pflichtwechsel bestätigt das Konto zwar selbst, der Schlüssel
/// hängt aber noch am Startkennwort, das der Administrator kennt. Einzige Stelle für diese Regel
/// im Programm; der Server (`server/src/verify.rs`, `Db::own_key`) muss gleich rechnen.
pub(super) fn own_key_in(conn: &Sql, user_id: &str) -> Result<bool, Fault> {
    let must_change: Option<i64> = conn.query_row("SELECT must_change FROM users WHERE id = ?1", [user_id], |r| r.get(0)).optional().map_err(sql_err)?;
    if must_change != Some(0) {
        return Ok(false);
    }
    let (_, _, endorsed_by) = trusted_chain(conn)?;
    Ok(endorsed_by.get(user_id).is_some_and(|by| by == user_id))
}

/// Schlüssel für die Wiederherstellung eines persönlichen Bereichs, nur aus der Schlüsseldatei
/// (Hash wie bei der Anmeldung, `keyfile_hash`). Kein Administrator kennt ihn.
pub(super) fn recovery_key(keyfile: &[u8]) -> SecretKey {
    SecretKey(crypto::sha256(&[b"rdpm-personal-recovery", keyfile]).try_into().expect("32"))
}

/// Inhalt von `folders.recovery`: der Ring des Bereichs, versiegelt für die Schlüsseldatei.
pub(super) fn seal_recovery(keyfile: &[u8], folder_id: &str, ring: &[SecretKey]) -> Vec<u8> {
    crypto::seal(&recovery_key(keyfile), &ring_bytes(ring), format!("recovery:{folder_id}").as_bytes())
}

/// Neuer Wiederherstellungscode: 128 Zufallsbits, Base32 ohne Auffüllung (26 Zeichen), zum
/// Abschreiben in Vierergruppen mit "-".
fn new_code() -> String {
    let plain = crate::otp::base32_encode(&crypto::random_bytes(16));
    plain.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-")
}

/// Code wie eingegeben in die Form, aus der der Schlüssel entsteht: Großbuchstaben, ohne
/// Leerzeichen und "-".
fn normalise_code(code: &str) -> String {
    code.chars().filter(|c| !c.is_whitespace() && *c != '-').map(|c| c.to_ascii_uppercase()).collect()
}

/// Schlüssel für die Wiederherstellung mit dem Code, wie `recovery_key` für die Schlüsseldatei.
pub(super) fn code_key(code: &str) -> SecretKey {
    SecretKey(crypto::sha256(&[b"rdpm-personal-code", normalise_code(code).as_bytes()]).try_into().expect("32"))
}

/// Inhalt von `folders.recovery_code`: der Ring des Bereichs, versiegelt für den Code.
fn seal_code(code: &str, folder_id: &str, ring: &[SecretKey]) -> Vec<u8> {
    crypto::seal(&code_key(code), &ring_bytes(ring), format!("recovery-code:{folder_id}").as_bytes())
}

/// Womit ein gesperrter Bereich wiederhergestellt wird.
enum Via<'a> {
    /// Hash der Schlüsseldatei
    Keyfile(&'a [u8]),
    /// Wiederherstellungscode wie eingegeben
    Code(&'a str),
}

impl DbFile {
    /// Ist der neueste Signierschlüssel des eigenen Kontos von ihm selbst bestätigt
    /// (`own_key_in`)? Lesefehler: nein.
    pub fn own_key(&self) -> bool {
        own_key_in(self.conn(), &self.me().id).unwrap_or(false)
    }

    /// Eigener Bereich laut Baum und Ringen `r`: offen, wenn ein eigener Bereich lesbar ist, sonst
    /// gesperrt (wiederherstellbar, wenn `recovery` oder `recovery_code` gesetzt ist).
    fn state_in(&self, r: &Rings) -> PersonalState {
        let areas = r.areas_of(&self.me().id);
        if let Some(open) = areas.iter().find(|g| r.has_ring(g)) {
            return PersonalState::Open(open.clone());
        }
        let set = |col: &str, id: &str| {
            // Fehlt die Spalte noch (Datei nicht nachrüstbar), gibt es auf diesem Weg nichts
            self.conn().query_row(&format!("SELECT {col} IS NOT NULL FROM folders WHERE id = ?1"), [id], |row| row.get::<_, bool>(0)).unwrap_or(false)
        };
        let mut locked: Vec<(String, bool, bool)> = areas
            .into_iter()
            .map(|g| {
                let (kf, code) = (set("recovery", &g), set("recovery_code", &g));
                (g, kf, code)
            })
            .collect();
        // Wiederherstellbare zuerst
        locked.sort_by_key(|(_, kf, code)| !(*kf || *code));
        match locked.into_iter().next() {
            Some((id, has_keyfile_recovery, has_code)) => {
                PersonalState::Locked { id, recoverable: has_keyfile_recovery || has_code, has_keyfile_recovery, has_code }
            }
            None => PersonalState::None,
        }
    }

    /// Eigener persönlicher Bereich: keiner, offen oder gesperrt.
    pub fn personal_state(&self) -> PersonalState {
        self.state_in(&self.rings())
    }

    /// ID des eigenen, lesbaren persönlichen Bereichs.
    pub fn personal_area(&self) -> Option<String> {
        match self.personal_state() {
            PersonalState::Open(id) => Some(id),
            _ => None,
        }
    }

    /// Liegt der Ordner im eigenen persönlichen Bereich (sein Scope ist ein Bereich des Kontos)?
    pub fn in_personal(&self, folder_id: &str) -> bool {
        let r = self.rings();
        let me = self.me().id;
        r.scope_of(folder_id).is_some_and(|s| r.owner(&s).is_some_and(|o| *o == me))
    }

    /// Besitzer des persönlichen Bereichs, in dem der Ordner liegt; `None` im Team. Klartext:
    /// auch wer den Bereich nicht öffnen kann, sieht, wem er gehört.
    pub fn owner_of(&self, folder_id: &str) -> Option<String> {
        let r = self.rings();
        r.area_of(folder_id).and_then(|a| r.owner(&a).cloned())
    }

    /// Legt den eigenen persönlichen Bereich an: geschützter Ordner direkt unter der Wurzel, ganz
    /// oben, `owner` = eigenes Konto, ein neuer Ring nur an den eigenen signierten Box-Schlüssel
    /// (`group_access` mit "darf ändern", erteilt von sich selbst). Ist die Schlüsseldatei des
    /// Kontos bekannt, steht der Ring zusätzlich in `recovery`, immer in `recovery_code`.
    /// Höchstens einer je Konto, nicht neben einem gesperrten, erst mit `own_key`. Liefert den
    /// Wiederherstellungscode, zum einmaligen Anzeigen; gespeichert wird er nirgends.
    pub fn create_personal_area(&self) -> Result<String, Fault> {
        let me = self.me();
        // Vorab ohne Sperre, damit ein abgewiesener Versuch nichts schreibt; maßgeblich ist die
        // Prüfung unter der Schreibsperre unten
        self.check_create(&*self.rings_for_write()?)?;
        // Ein Altkonto ohne signierten Box-Schlüssel signiert ihn zuerst (schreibt nur, wenn nötig)
        self.sign_own_box_key()?;
        let boxkey = self.boxkey().ok_or_else(no_box_key)?;
        let my_pub = crypto::box_public(&boxkey);
        let keyfile = self.own_keyfile();
        let code = new_code();
        let id = uuid::Uuid::new_v4().to_string();
        let ring = vec![SecretKey::random()];
        let key = ring[0].clone();
        let label = format!("{id}#0");
        let mut folder = Folder::new(ROOT_FOLDER, t("Persönlich", "Personal"));
        folder.id = id.clone();
        folder.description = t(
            "Nur für dich sichtbar. Auch Administratoren können diesen Bereich nicht öffnen. Mit einem Notfallschlüssel kann die Firma ihn nach dem Sperren deines Kontos übernehmen.",
            "Only visible to you. Administrators cannot open this area either. With an emergency key the company can take it over after your account is blocked.",
        )
        .into();
        self.write(|tx, ctx| {
            self.check_create(&*self.rings_for_write()?)?;
            if self.box_pubs_checked()?.get(&me.id).cloned().flatten().as_deref() != Some(my_pub.as_slice()) {
                return Err(no_box_key().into());
            }
            // Eine Datei, die beim Öffnen nicht nachgerüstet werden konnte, jetzt
            add_late_columns(tx)?;
            // Ganz oben unter der Wurzel
            let min: Option<i64> =
                tx.query_row("SELECT MIN(sort) FROM folders WHERE parent_id = ?1 COLLATE NOCASE", [ROOT_FOLDER], |r| r.get(0)).map_err(sql_err)?;
            folder.sorting = min.unwrap_or(1) - 1;
            let sealed = crypto::seal(&key, &folder_data(&folder), format!("folder:{id}").as_bytes());
            let wrapped = wrap_ring(&my_pub, &id, &me.id, &ring)?;
            let recovery = keyfile.as_deref().map(|kf| seal_recovery(kf, &id, &ring));
            let now = now_string();
            tx.execute(
                "INSERT INTO folders (id, parent_id, sort, data, restricted, owner, recovery, recovery_code, modified_at, modified_by)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8, ?9)",
                params![id, ROOT_FOLDER, folder.sorting, sealed, me.id, recovery, seal_code(&code, &id, &ring), now, me.username],
            )
            .map_err(sql_err)?;
            tx.execute(
                "INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES (?1, ?2, ?3, 1, ?2, ?4)",
                params![id, me.id, wrapped, now],
            )
            .map_err(sql_err)?;
            self.escrow_in(tx, &id, &ring)?;
            ctx.audit_in(tx, &key, Some(&label), "Persönlichen Bereich angelegt", "Ordner", &id, &folder.name)
        })?;
        Ok(code)
    }

    /// Neuer Wiederherstellungscode für den eigenen offenen Bereich. Dazu bekommt der Bereich eine
    /// neue Schlüsselgeneration (`rotate_area_in`): der bisherige Code öffnet danach nur noch ältere
    /// Kopien der Datei, und darin nichts, was später dazukommt. So bekommt auch ein Bereich von vor
    /// den Codes einen. Erst mit `own_key`; mit Schlüsseldatei erst, wenn ihr Hash in dieser Sitzung
    /// bekannt ist (sonst bliebe `recovery` beim alten Ring). Liefert den Code, zum einmaligen
    /// Anzeigen.
    pub fn new_recovery_code(&self) -> Result<String, Fault> {
        let check = |r: &Rings| -> Result<(String, Vec<SecretKey>), Fault> {
            let PersonalState::Open(id) = self.state_in(r) else { return Err(not_open()) };
            if !own_key_in(self.conn(), &self.me().id)? {
                return Err(need_own_key());
            }
            let ring = r.ring(&id).ok_or_else(not_open)?;
            Ok((id, ring))
        };
        // Vorab ohne Sperre, damit ein abgewiesener Versuch nichts schreibt
        check(&*self.rings_for_write()?)?;
        if self.needs_keyfile_confirm() {
            return Err(keyfile_needed());
        }
        self.sign_own_box_key()?;
        let boxkey = self.boxkey().ok_or_else(no_box_key)?;
        let my_pub = crypto::box_public(&boxkey);
        let keyfile = self.own_keyfile();
        let code = new_code();
        let me = self.me();
        self.write(|tx, ctx| {
            if self.box_pubs_checked()?.get(&me.id).cloned().flatten().as_deref() != Some(my_pub.as_slice()) {
                return Err(no_box_key().into());
            }
            add_late_columns(tx)?;
            let (id, ring) = check(&*self.rings_for_write()?)?;
            let had: bool = tx.query_row("SELECT recovery_code IS NOT NULL FROM folders WHERE id = ?1", [&id], |r| r.get(0)).map_err(sql_err)?;
            let ring = self.rotate_area_in(tx, &id, &ring, &my_pub)?;
            // Die Schlüsseldatei des Kontos (laut Datei) öffnet den neuen Ring, ohne sie keine
            let uses_keyfile: bool =
                tx.query_row("SELECT uses_keyfile FROM users WHERE id = ?1", [&me.id], |r| r.get::<_, i64>(0)).map_err(sql_err)? != 0;
            let recovery = match (&keyfile, uses_keyfile) {
                (Some(kf), true) => Some(seal_recovery(kf, &id, &ring)),
                (None, true) => return Err(keyfile_needed()),
                (_, false) => None,
            };
            tx.execute(
                "UPDATE folders SET recovery = ?1, recovery_code = ?2 WHERE id = ?3",
                params![recovery, seal_code(&code, &id, &ring), id],
            )
            .map_err(sql_err)?;
            self.escrow_in(tx, &id, &ring)?;
            let label = format!("{id}#{}", ring.len() - 1);
            let details = if had { "der bisherige öffnet nur ältere Kopien; Schlüssel erneuert" } else { "erstmals hinterlegt; Schlüssel erneuert" };
            ctx.audit_in(tx, ring.last().expect("Ring"), Some(&label), "Wiederherstellungscode erneuert", "Ordner", &id, details)
        })?;
        Ok(code)
    }

    /// Neue Schlüsselgeneration für den eigenen Bereich `id` (bisheriger Ring `ring`), in `tx`:
    /// der Ring wächst um einen Schlüssel (wie beim Entzug in geschützten Ordnern, `set_access_in`),
    /// jede Zeile des Bereichs wird damit neu versiegelt, und die eigene Freigabe trägt ihn, verpackt
    /// an `box_pub`. Wer nur den alten Ring hat (alter Code oder alte Schlüsseldatei mit einer
    /// älteren Kopie der Datei), liest in neueren Fassungen nur noch die Protokolltexte von vorher.
    /// `recovery` und `recovery_code` setzt der Aufrufer. Liefert den neuen Ring.
    fn rotate_area_in(&self, tx: &Sql, id: &str, ring: &[SecretKey], box_pub: &[u8]) -> Result<Vec<SecretKey>, Fault> {
        let me = self.me();
        let from = ring.last().cloned().ok_or_else(not_open)?;
        let mut next = ring.to_vec();
        next.push(SecretKey::random());
        let to = next.last().cloned().expect("Ring");
        let rows = ScopeRows::of(tx, &*self.rings_for_write()?, id)?;
        rows.reseal(tx, &from, &to)?;
        let wrapped = wrap_ring(box_pub, id, &me.id, &next)?;
        let n = tx
            .execute("UPDATE group_access SET wrapped = ?1 WHERE folder_id = ?2 COLLATE NOCASE AND user_id = ?3", params![wrapped, id, me.id])
            .map_err(sql_err)?;
        if n != 1 {
            return Err(not_open());
        }
        Ok(next)
    }

    /// Darf das eigene Konto mit seiner Rolle Zeilen in allen `scopes` schreiben (alter und neuer
    /// Ort)? Administratoren und Bearbeiter überall, Leser nur im eigenen persönlichen Bereich, also
    /// nie ohne Scope. Ring und "darf ändern" prüft `Rings::may_edit`.
    pub(super) fn role_may_write(&self, r: &Rings, scopes: &[Option<String>]) -> bool {
        let me = self.me();
        me.role.can_edit() || (!scopes.is_empty() && scopes.iter().all(|s| r.own_area(s, &me.id)))
    }

    /// Öffnet den gesperrten eigenen Bereich wieder (nach einem Reset durch einen Administrator):
    /// den Ring aus `recovery` mit der Schlüsseldatei `keyfile` (Hash wie bei der Anmeldung),
    /// verpackt an den eigenen Box-Schlüssel (nur Spalte `wrapped` der eigenen Zeile). Erst nach
    /// dem eigenen Kennwortwechsel (`own_key`); benutzt das Konto eine Schlüsseldatei, erst wenn ihr
    /// Hash in dieser Sitzung bekannt ist. Danach folgt `recovery` der Schlüsseldatei, die das Konto
    /// jetzt benutzt. Ersetzt das eine bisherige Bindung (andere Schlüsseldatei oder keine mehr,
    /// etwa nach einem Wechsel bei gesperrtem Bereich), bekommt der Bereich dabei einen neuen
    /// Schlüssel und einen neuen Code (`rotate_area_in`): sonst öffneten die ersetzte Datei oder der
    /// bisherige Code mit einer älteren Kopie auch alles, was später dazukommt. Liefert dann den
    /// neuen Code, zum einmaligen Anzeigen; bleibt die Bindung, `None` und der Code gilt weiter.
    pub fn restore_personal_area(&self, keyfile: &[u8]) -> Result<Option<String>, Fault> {
        self.restore_via(Via::Keyfile(keyfile))
    }

    /// Wie `restore_personal_area`, aber mit dem Wiederherstellungscode (Groß/Klein, Leerzeichen
    /// und "-" egal). Ohne neuen Schlüssel gilt der Code danach weiter.
    pub fn restore_personal_area_with_code(&self, code: &str) -> Result<Option<String>, Fault> {
        self.restore_via(Via::Code(code))
    }

    fn restore_via(&self, via: Via) -> Result<Option<String>, Fault> {
        // Vorab ohne Sperre, damit ein abgewiesener Versuch nichts schreibt
        self.check_restore(&*self.rings_for_write()?, &via)?;
        if self.needs_keyfile_confirm() {
            return Err(keyfile_needed());
        }
        self.sign_own_box_key()?;
        let boxkey = self.boxkey().ok_or_else(no_box_key)?;
        let my_pub = crypto::box_public(&boxkey);
        let me = self.me();
        let known = self.own_keyfile();
        let used = match via {
            Via::Keyfile(kf) => Some(kf),
            Via::Code(_) => None,
        };
        self.write(|tx, ctx| {
            let (id, ring) = self.check_restore(&*self.rings_for_write()?, &via)?;
            if self.box_pubs_checked()?.get(&me.id).cloned().flatten().as_deref() != Some(my_pub.as_slice()) {
                return Err(no_box_key().into());
            }
            let wrapped = wrap_ring(&my_pub, &id, &me.id, &ring)?;
            let now = now_string();
            tx.execute(
                "INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES (?1, ?2, ?3, 1, ?2, ?4)
                 ON CONFLICT (folder_id, user_id) DO UPDATE SET wrapped = excluded.wrapped, can_edit = 1",
                params![id, me.id, wrapped, now],
            )
            .map_err(sql_err)?;
            let mut details = if used.is_some() { "mit Schlüsseldatei" } else { "mit Wiederherstellungscode" }.to_string();
            // Laut Datei, unter der Schreibsperre
            let uses_keyfile: bool =
                tx.query_row("SELECT uses_keyfile FROM users WHERE id = ?1", [&me.id], |r| r.get::<_, i64>(0)).map_err(sql_err)? != 0;
            // Laut Datei mit Schlüsseldatei, deren Hash diese Sitzung nicht kennt (etwa an einem
            // anderen PC eingerichtet): nicht still auf "keine" umbinden
            if uses_keyfile && known.is_none() {
                return Err(keyfile_needed());
            }
            let current: Option<Vec<u8>> = tx.query_row("SELECT recovery FROM folders WHERE id = ?1", [&id], |r| r.get(0)).map_err(sql_err)?;
            let bound_to = |kf: &[u8]| current.as_ref().is_some_and(|b| crypto::open(&recovery_key(kf), b, format!("recovery:{id}").as_bytes()).is_ok());
            // Ziel der Bindung: keine Schlüsseldatei mehr oder die jetzige (bekannt, siehe oben)
            let target: Option<&[u8]> = if uses_keyfile { known.as_deref() } else { None };
            let (replaced, changed) = match target {
                None => (current.is_some(), current.is_some()),
                Some(kf) if bound_to(kf) => (false, false),
                Some(_) => (current.is_some(), true),
            };
            let mut ring = ring;
            let mut code = None;
            if replaced {
                ring = self.rotate_area_in(tx, &id, &ring, &my_pub)?;
                let fresh = new_code();
                tx.execute("UPDATE folders SET recovery_code = ?1 WHERE id = ?2", params![seal_code(&fresh, &id, &ring), id]).map_err(sql_err)?;
                details += "; Schlüssel erneuert, neuer Wiederherstellungscode";
                code = Some(fresh);
            }
            if changed {
                let recovery = target.map(|kf| seal_recovery(kf, &id, &ring));
                details += if recovery.is_some() {
                    "; Wiederherstellung an die aktuelle Schlüsseldatei gebunden"
                } else {
                    "; Wiederherstellung entfernt (keine Schlüsseldatei)"
                };
                tx.execute("UPDATE folders SET recovery = ?1 WHERE id = ?2", params![recovery, id]).map_err(sql_err)?;
            }
            // Auch ohne neuen Schlüssel: inzwischen kann der Notfallschlüssel gewechselt haben
            self.escrow_in(tx, &id, &ring)?;
            let label = format!("{id}#{}", ring.len() - 1);
            ctx.audit_in(tx, ring.last().expect("Ring"), Some(&label), "Persönlichen Bereich wiederhergestellt", "Ordner", &id, &details)?;
            Ok(code)
        })
    }

    /// Verwirft den eigenen gesperrten Bereich samt allem darin (wie `remove_user` mit Verwerfen),
    /// damit ein neuer angelegt werden kann; etwa wenn er sich ohne Schlüsseldatei nicht
    /// wiederherstellen lässt. Ein offener Bereich wird nie verworfen. Erst mit `own_key`: nach
    /// einem Reset kennt der Administrator das Startkennwort. Protokoll mit dem
    /// Datenbankschlüssel, den Ring hat das Konto ja nicht mehr. Nur auf ausdrücklichen Wunsch.
    pub fn discard_own_personal_area(&self) -> Result<(), Fault> {
        let me = self.me();
        let check = |r: &Rings| -> Result<String, Fault> {
            let id = match self.state_in(r) {
                PersonalState::Locked { id, .. } => id,
                PersonalState::Open(_) => return Err(area_open()),
                PersonalState::None => return Err(nothing_locked()),
            };
            if !own_key_in(self.conn(), &me.id)? {
                return Err(need_own_key());
            }
            Ok(id)
        };
        // Vorab ohne Sperre, damit ein abgewiesener Versuch nichts schreibt
        check(&*self.rings_for_write()?)?;
        self.write(|tx, ctx| {
            let id = check(&*self.rings_for_write()?)?;
            self.discard_area(tx, ctx, &id, &me.username)
        })
    }

    /// Lässt sich der eigene Bereich jetzt auf dem Weg `via` wiederherstellen? Liefert ID und Ring.
    fn check_restore(&self, r: &Rings, via: &Via) -> Result<(String, Vec<SecretKey>), Fault> {
        let PersonalState::Locked { id, recoverable, has_code, .. } = self.state_in(r) else { return Err(nothing_locked()) };
        if !own_key_in(self.conn(), &self.me().id)? {
            return Err(need_own_key());
        }
        if !recoverable {
            return Err(locked(false).into());
        }
        let (col, key, aad, wrong, missing): (&str, SecretKey, String, fn() -> Fault, Fault) = match via {
            Via::Keyfile(kf) => {
                ("recovery", recovery_key(kf), format!("recovery:{id}"), wrong_keyfile, if has_code { no_keyfile_recovery() } else { locked(false).into() })
            }
            Via::Code(code) => ("recovery_code", code_key(code), format!("recovery-code:{id}"), wrong_code, no_code()),
        };
        let row: Option<(Option<Vec<u8>>, Vec<u8>)> = self
            .conn()
            .query_row(&format!("SELECT {col}, data FROM folders WHERE id = ?1"), [&id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()
            .map_err(sql_err)?;
        let Some((Some(blob), data)) = row else { return Err(missing.into()) };
        let ring = ring_from(&crypto::open(&key, &blob, aad.as_bytes()).map_err(|_| wrong())?);
        // Probe: öffnet der Ring den Bereich?
        let last = ring.last().ok_or_else(wrong)?;
        crypto::open(last, &data, format!("folder:{id}").as_bytes()).map_err(|_| wrong())?;
        Ok((id, ring))
    }

    /// Die Schlüsseldatei wechselt (`keyfile`, `None`: entfernt) in `tx`: jeder eigene offene Bereich
    /// bekommt eine neue Schlüsselgeneration (`rotate_area_in`, Freigabe verpackt an `box_pub`, den
    /// Box-Schlüssel nach dem Wechsel), `recovery` folgt der neuen Schlüsseldatei (ohne: `NULL`) und
    /// es gibt einen neuen Wiederherstellungscode, denn den bisherigen kennt das Programm nicht und
    /// könnte ihn nicht an den neuen Ring binden. So öffnet die alte Schlüsseldatei nur noch ältere
    /// Kopien. Liefert den neuen Code, zum einmaligen Anzeigen; `None` ohne offenen Bereich.
    pub(super) fn rotate_areas_for_keyfile_in(&self, tx: &Sql, ctx: &AuditCtx, keyfile: Option<&[u8]>, box_pub: &[u8]) -> Result<Option<String>, Fault> {
        let me = self.me().id;
        // Kein Fehler: der Wechsel der Schlüsseldatei selbst soll gelingen, der Bereich bleibt dann
        // wie er ist (der Server nähme eine Änderung am Bereich ohne `own_key` nicht an)
        if !own_key_in(tx, &me)? {
            return Ok(None);
        }
        let open = self.rings_for_write()?.area_rings(&me);
        let mut code = None;
        for (id, ring) in open {
            add_late_columns(tx)?;
            let ring = self.rotate_area_in(tx, &id, &ring, box_pub)?;
            let fresh = new_code();
            let recovery = keyfile.map(|kf| seal_recovery(kf, &id, &ring));
            let what = if recovery.is_some() { "an die Schlüsseldatei gebunden" } else { "entfernt (keine Schlüsseldatei)" };
            tx.execute("UPDATE folders SET recovery = ?1, recovery_code = ?2 WHERE id = ?3", params![recovery, seal_code(&fresh, &id, &ring), id])
                .map_err(sql_err)?;
            self.escrow_in(tx, &id, &ring)?;
            let label = format!("{id}#{}", ring.len() - 1);
            let details = format!("{what}; Schlüssel erneuert, neuer Wiederherstellungscode");
            ctx.audit_in(tx, ring.last().expect("Ring"), Some(&label), "Wiederherstellung des persönlichen Bereichs", "Ordner", &id, &details)?;
            code = Some(fresh);
        }
        Ok(code)
    }

    /// Darf das eigene Konto jetzt einen Bereich anlegen? Keiner offen, keiner gesperrt, `own_key`,
    /// und eine benutzte Schlüsseldatei ist in dieser Sitzung bekannt (sonst fehlte `recovery`).
    fn check_create(&self, r: &Rings) -> Result<(), Fault> {
        match self.state_in(r) {
            PersonalState::Open(_) => return Err(already().into()),
            PersonalState::Locked { recoverable, .. } => return Err(locked(recoverable).into()),
            PersonalState::None => {}
        }
        if !own_key_in(self.conn(), &self.me().id)? {
            return Err(need_own_key());
        }
        if self.needs_keyfile_confirm() {
            return Err(keyfile_needed());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbfile::crypto::{self, SecretKey};
    use crate::dbfile::file::{Login, Role};
    use crate::dbfile::local::LocalState;
    use crate::dbfile::rings::tests::{login, one_of, org, sees, Org, START};
    use crate::dbfile::store::FileStore;
    use crate::model::*;
    use crate::store::{FileOps, Store};

    const ALREADY: [&str; 2] = ["Du hast schon einen persönlichen Bereich.", "You already have a personal area."];
    const NEED_OWN_KEY: [&str; 2] = [
        "Den persönlichen Bereich gibt es erst nach dem eigenen Kennwortwechsel.",
        "The personal area is only available after your own password change.",
    ];
    const NOT_SHAREABLE: [&str; 2] = [
        "Ein persönlicher Bereich gehört nur seinem Besitzer, Freigaben gibt es dort nicht.",
        "A personal area belongs only to its owner, it cannot be shared.",
    ];

    fn db(o: &Org) -> rusqlite::Connection {
        rusqlite::Connection::open(&o.path).unwrap()
    }

    /// Legt den eigenen Bereich an und liefert seine ID (`create_personal_area` liefert den Code).
    fn make_area(s: &FileStore) -> String {
        s.create_personal_area().unwrap();
        s.personal_area().expect("Bereich offen")
    }

    /// Ein Bereich wie von vor den Wiederherstellungscodes: ohne `recovery_code`.
    fn drop_code(o: &Org, id: &str) {
        db(o).execute("UPDATE folders SET recovery_code = NULL WHERE id = ?1", [id]).unwrap();
    }

    /// Konto `name` mit eigenem Kennwort (Pflichtwechsel erledigt), angemeldet.
    fn own(o: &Org, name: &str) -> FileStore {
        let s = o.open(name);
        s.db().change_own_password(&login(START), &format!("{name}-kennwort-1")).unwrap();
        s
    }

    /// Stand vor Schritt 6: ohne alle nachgerüsteten Spalten (`LATE_COLUMNS`)
    const DROP_LATE: &str = "ALTER TABLE folders DROP COLUMN escrow; ALTER TABLE folders DROP COLUMN recovery_code; ALTER TABLE folders DROP COLUMN recovery;";

    fn has_recovery_col(conn: &rusqlite::Connection) -> bool {
        let mut st = conn.prepare("PRAGMA table_info(folders)").unwrap();
        let names: Vec<String> = st.query_map([], |r| r.get(1)).unwrap().collect::<Result<_, _>>().unwrap();
        names.iter().any(|n| n == "recovery") && names.iter().any(|n| n == "recovery_code")
    }

    fn folders_sql(conn: &rusqlite::Connection) -> String {
        let s: String = conn.query_row("SELECT sql FROM sqlite_master WHERE name='folders'", [], |r| r.get(0)).unwrap();
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn create_needs_own_key() {
        let o = org(&[("ed", Role::Editor)]);
        let ed = o.open("ed");
        assert!(!ed.own_key(), "Startkennwort: Schlüssel vom Administrator bestätigt");
        assert!(one_of(NEED_OWN_KEY, ed.create_personal_area().err()));
        assert_eq!(ed.personal_state(), PersonalState::None);
        ed.db().change_own_password(&login(START), "ed-kennwort-1").unwrap();
        assert!(ed.own_key());
        let id = make_area(&ed);
        assert_eq!(ed.personal_state(), PersonalState::Open(id.clone()));
        assert_eq!(ed.personal_area(), Some(id.clone()));
        assert!(one_of(ALREADY, ed.create_personal_area().err()));
        // Auch frisch angemeldet: einer je Konto
        assert!(one_of(ALREADY, o.open_with("ed", "ed-kennwort-1").create_personal_area().err()));
        let n: i64 = db(&o).query_row("SELECT COUNT(*) FROM folders WHERE owner IS NOT NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        // Nach einem Reset durch den Administrator ist der Schlüssel wieder seiner
        o.admin.reset_password(&o.id("ed"), "neu-start-1").unwrap();
        assert!(!o.open_with("ed", "neu-start-1").own_key());
    }

    /// Das Konto, das die Datenbank angelegt hat, bestätigt seinen ersten Schlüssel selbst: es
    /// braucht keinen Kennwortwechsel für den Bereich.
    #[test]
    fn founder_has_own_key() {
        let o = org(&[]);
        let admin = o.id("admin");
        let by: Vec<String> = {
            let c = db(&o);
            let mut st = c.prepare("SELECT endorsed_by FROM user_keys WHERE user_id=?1 ORDER BY rowid").unwrap();
            st.query_map([&admin], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
        };
        assert_eq!(by, vec![admin.clone()], "Gründungsschlüssel selbst bestätigt");
        assert!(o.admin.own_key());
        let id = make_area(&o.admin);
        assert_eq!(o.admin.owner_of(&id), Some(admin));
        assert!(o.open_with("admin", "pw").own_key());
    }

    /// Verbindungen im persönlichen Bereich eines anderen halten verwaiste Anmeldedaten im Team nicht
    /// fest, und angefasst werden sie nicht.
    #[test]
    fn purge_ignores_foreign_areas() {
        let o = org(&[("ed", Role::Editor)]);
        let ed = own(&o, "ed");
        let id = make_area(&ed);
        let mut mine = Credential::new(Protocol::Rdp, false);
        mine.scope = id.clone();
        ed.save_credential(&mine).unwrap();
        let mut c = Connection::new(&id, Protocol::Rdp);
        c.credential = Some(mine.id.clone());
        ed.save_connection(&c).unwrap();
        let orphan = Credential::new(Protocol::Rdp, false);
        o.admin.save_credential(&orphan).unwrap();
        assert_eq!(o.admin.purge_deleted().unwrap(), 1);
        assert!(o.admin.load_credentials().iter().all(|x| x.id != orphan.id));
        assert!(ed.load_credentials().iter().any(|x| x.id == mine.id) && ed.load_connections().iter().any(|x| x.id == c.id));
    }

    #[test]
    fn area_is_owner_only() {
        let o = org(&[("ed", Role::Editor), ("ro", Role::Reader)]);
        let ed = own(&o, "ed");
        let ro = o.open("ro");
        let id = make_area(&ed);
        let mut c = Connection::new(&id, Protocol::Rdp);
        c.name = "Privat".into();
        ed.save_connection(&c).unwrap();
        let sub = Folder::new(&id, "Unter");
        ed.save_folder(&sub).unwrap();
        assert!(sees(&ed, &id) && sees(&ed, &sub.id));
        assert!(ed.load_connections().iter().any(|x| x.id == c.id));
        for s in [&o.admin, &ro] {
            assert!(!sees(s, &id) && !sees(s, &sub.id));
            assert!(!s.load_connections().iter().any(|x| x.id == c.id));
            assert!(!s.in_personal(&id));
        }
        let ed_id = o.id("ed");
        let rows: Vec<(String, String, i64, String)> = {
            let conn = db(&o);
            let mut st = conn.prepare("SELECT folder_id, user_id, can_edit, granted_by FROM group_access WHERE folder_id=?1").unwrap();
            st.query_map([&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().collect::<Result<_, _>>().unwrap()
        };
        assert_eq!(rows, vec![(id.clone(), ed_id.clone(), 1, ed_id.clone())]);
        let (restricted, owner, parent): (i64, Option<String>, Option<String>) =
            db(&o).query_row("SELECT restricted, owner, parent_id FROM folders WHERE id=?1", [&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((restricted, owner.as_deref(), parent.as_deref()), (1, Some(ed_id.as_str()), Some(ROOT_FOLDER)));
        let area = ed.load_folders().into_iter().find(|f| f.id == id).unwrap();
        assert!(["Persönlich", "Personal"].contains(&area.name.as_str()), "{}", area.name);
        assert!(area.description.contains("Administrator"), "{}", area.description);
        // Besitz ist Klartext: auch wer den Bereich nicht öffnen kann, sieht, wem er gehört
        assert!(ed.in_personal(&id) && ed.in_personal(&sub.id) && !ed.in_personal(ROOT_FOLDER));
        for s in [&ed, &o.admin, &ro] {
            assert_eq!(s.owner_of(&id), Some(ed_id.clone()));
            assert_eq!(s.owner_of(&sub.id), Some(ed_id.clone()));
            assert_eq!(s.owner_of(ROOT_FOLDER), None);
        }
        assert_eq!(ro.personal_state(), PersonalState::None);
        // Auch ohne Administratorrolle der eigentliche Grund, nicht "nur Administratoren"
        for s in [&ed, &ro] {
            assert!(one_of(NOT_SHAREABLE, s.set_folder_access(&id, true, vec![]).err()));
            assert!(one_of(NOT_SHAREABLE, s.set_folder_access(&sub.id, true, vec![]).err()));
        }
        // Ein späteres Speichern des Ordners lässt Besitz und Wiederherstellung stehen
        let mut renamed = area.clone();
        renamed.description = "anders".into();
        ed.save_folder(&renamed).unwrap();
        let owner: Option<String> = db(&o).query_row("SELECT owner FROM folders WHERE id=?1", [&id], |r| r.get(0)).unwrap();
        assert_eq!(owner, Some(ed_id));
        ed.verify_audit().unwrap();
    }

    #[test]
    fn admin_area_hidden_from_other_admin() {
        let o = org(&[("b", Role::Admin)]);
        let b = o.open("b");
        let team = Folder::new(ROOT_FOLDER, "Team");
        o.admin.save_folder(&team).unwrap();
        o.admin.set_folder_access(&team.id, true, vec![]).unwrap();
        let id = make_area(&o.admin);
        let sub = Folder::new(&id, "Unter");
        o.admin.save_folder(&sub).unwrap();
        assert!(sees(&o.admin, &id) && !sees(&b, &id) && sees(&b, &team.id));
        for s in [&o.admin, &b] {
            assert!(one_of(NOT_SHAREABLE, s.set_folder_access(&id, true, vec![]).err()));
            assert!(one_of(NOT_SHAREABLE, s.set_folder_access(&id, false, vec![]).err()));
            assert!(one_of(NOT_SHAREABLE, s.set_folder_access(&sub.id, true, vec![]).err()));
        }
        // Ein neuer Administrator bekommt die Team-Ringe des handelnden, nie dessen Bereich
        o.admin.add_user("c", "C", Role::Admin, Default::default(), START).unwrap();
        let c = o.open("c");
        assert!(sees(&c, &team.id) && !sees(&c, &id));
        let n: i64 = db(&o).query_row("SELECT COUNT(*) FROM group_access WHERE folder_id=?1", [&id], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        // Ein vorgemerkter Bereich (präparierte Datei) zählt nie als offene Schlüsselerneuerung
        db(&o).execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('rekey_pending', ?1)", [serde_json::to_string(&[&id]).unwrap()]).unwrap();
        assert_eq!(o.admin.pending_rekey(), 0);
        assert!(!o.admin.pending_rekey_ready());
        assert_eq!(o.admin.retry_pending_rekey().unwrap(), (0, Vec::new()));
        o.admin.verify_audit().unwrap();
    }

    fn keyfile_login(pw: &str, hash: &[u8]) -> Login {
        Login { password: pw.into(), keyfile: Some(hash.to_vec()), ..Default::default() }
    }

    /// Ring aus `folders.recovery`, mit der Schlüsseldatei geöffnet.
    fn recovered(o: &Org, id: &str, hash: &[u8]) -> Option<Vec<u8>> {
        let blob: Option<Vec<u8>> = db(o).query_row("SELECT recovery FROM folders WHERE id=?1", [id], |r| r.get(0)).unwrap();
        let key = SecretKey(crypto::sha256(&[b"rdpm-personal-recovery", hash]).try_into().unwrap());
        crypto::open(&key, &blob?, format!("recovery:{id}").as_bytes()).ok()
    }

    #[test]
    fn recovery_sealed_only_with_keyfile() {
        let o = org(&[("kf", Role::Editor), ("kf2", Role::Reader), ("ohne", Role::Editor)]);
        // Schlüsseldatei in dieser Sitzung eingerichtet
        let hash = vec![7u8; 32];
        let kf = own(&o, "kf");
        kf.set_own_keyfile(&login("kf-kennwort-1"), Some(hash.clone())).unwrap();
        let id = make_area(&kf);
        let ring = recovered(&o, &id, &hash).expect("Wiederherstellung mit der Schlüsseldatei");
        assert!(recovered(&o, &id, &[8u8; 32]).is_none(), "andere Schlüsseldatei");
        let (data,): (Vec<u8>,) = db(&o).query_row("SELECT data FROM folders WHERE id=?1", [&id], |r| Ok((r.get(0)?,))).unwrap();
        let first = SecretKey(ring[..32].try_into().unwrap());
        assert!(crypto::open(&first, &data, format!("folder:{id}").as_bytes()).is_ok(), "der Ring öffnet den Bereich");
        assert_eq!(kf.db().scope_key(&Some(id.clone())).unwrap().0 .0, first.0);
        // Mit Schlüsseldatei angemeldet
        let hash2 = vec![9u8; 32];
        own(&o, "kf2").set_own_keyfile(&login("kf2-kennwort-1"), Some(hash2.clone())).unwrap();
        let kf2 = FileStore::new(
            DbFile::open(&o.path, "kf2", &keyfile_login("kf2-kennwort-1", &hash2)).unwrap().0,
            LocalState::open_memory(),
        );
        let id2 = make_area(&kf2);
        assert!(recovered(&o, &id2, &hash2).is_some());
        assert!(!kf.needs_keyfile_confirm() && !kf2.needs_keyfile_confirm());
        // Ohne Schlüsseldatei
        let ohne = own(&o, "ohne");
        assert!(!ohne.needs_keyfile_confirm());
        let id3 = make_area(&ohne);
        let blob: Option<Vec<u8>> = db(&o).query_row("SELECT recovery FROM folders WHERE id=?1", [&id3], |r| r.get(0)).unwrap();
        assert!(blob.is_none());
    }

    /// Mit gemerktem Kontoschlüssel ist die Schlüsseldatei unbekannt: anlegen erst, nachdem
    /// Kennwort und Schlüsseldatei bestätigt sind, sonst fehlte die Wiederherstellung.
    #[test]
    fn remembered_key_needs_keyfile_confirm() {
        const CONFIRM: [&str; 2] = [
            "Für die Wiederherstellung brauche ich einmal deine Schlüsseldatei. Bitte Kennwort und Schlüsseldatei bestätigen.",
            "To enable recovery your key file is needed once. Please confirm your password and key file.",
        ];
        const WRONG: [&str; 2] = ["Das Kennwort stimmt nicht.", "The password is wrong."];
        let o = org(&[("kf", Role::Editor)]);
        let hash = vec![5u8; 32];
        own(&o, "kf").set_own_keyfile(&login("kf-kennwort-1"), Some(hash.clone())).unwrap();
        let (_, kek) = DbFile::open(&o.path, "kf", &keyfile_login("kf-kennwort-1", &hash)).unwrap();
        let s = FileStore::new(DbFile::open_with_kek(&o.path, "kf", &kek).unwrap(), LocalState::open_memory());
        assert!(s.needs_keyfile_confirm());
        let audits = s.verify_audit().unwrap();
        assert!(one_of(CONFIRM, s.create_personal_area().err()));
        let areas = || -> i64 { db(&o).query_row("SELECT COUNT(*) FROM folders WHERE owner IS NOT NULL", [], |r| r.get(0)).unwrap() };
        assert_eq!(areas(), 0);
        assert_eq!(s.verify_audit().unwrap(), audits, "nichts geschrieben");
        // Falsche Schlüsseldatei oder falsches Kennwort
        assert!(one_of(WRONG, s.confirm_own_keyfile(&keyfile_login("kf-kennwort-1", &[6u8; 32])).err()));
        assert!(one_of(WRONG, s.confirm_own_keyfile(&keyfile_login("falsch-kennwort", &hash)).err()));
        assert!(s.confirm_own_keyfile(&login("kf-kennwort-1")).is_err(), "ohne Schlüsseldatei");
        assert!(s.needs_keyfile_confirm());
        s.confirm_own_keyfile(&keyfile_login("kf-kennwort-1", &hash)).unwrap();
        assert!(!s.needs_keyfile_confirm());
        assert_eq!(s.verify_audit().unwrap(), audits, "bestätigen schreibt nichts");
        let id = make_area(&s);
        assert_eq!(areas(), 1);
        assert!(recovered(&o, &id, &hash).is_some(), "recovery mit der Schlüsseldatei");
    }

    /// Eine Datei aus einer Version ohne `folders.recovery` und `recovery_code` bekommt die Spalten
    /// beim Öffnen, ohne Protokolleintrag, so wie eine neue Datei sie hat (der Server vergleicht
    /// das Schema). Ebenso eine, der nur `recovery_code` fehlt.
    #[test]
    fn old_file_gets_recovery_column() {
        let o = org(&[]);
        let fresh = folders_sql(&db(&o));
        let f = Folder::new(ROOT_FOLDER, "Alt");
        o.admin.save_folder(&f).unwrap();
        let mut c = Connection::new(&f.id, Protocol::Rdp);
        c.name = "alt-1".into();
        o.admin.save_connection(&c).unwrap();
        let audits = o.admin.verify_audit().unwrap();
        db(&o).execute_batch(DROP_LATE).unwrap();
        assert!(!has_recovery_col(&db(&o)));
        assert!(!folders_sql(&db(&o)).contains("recovery"));
        let s = o.open_with("admin", "pw");
        assert!(has_recovery_col(&db(&o)));
        assert_eq!(folders_sql(&db(&o)), fresh);
        assert!(sees(&s, &f.id));
        assert!(s.load_connections().iter().any(|x| x.id == c.id && x.name == "alt-1"));
        assert_eq!(s.verify_audit().unwrap(), audits, "kein Protokolleintrag");
        // Ebenso ein übernommener Stand ohne die Spalte (Cache-Kopie eines Server-Clients)
        let old = crate::dbfile::file::tests::tmp_file();
        s.db().vacuum_into(&old).unwrap();
        rusqlite::Connection::open(&old).unwrap().execute_batch(DROP_LATE).unwrap();
        s.db().replace_from(&old).unwrap();
        assert!(has_recovery_col(&db(&o)));
        assert_eq!(folders_sql(&db(&o)), fresh);
        // Nur `recovery_code` (und das spätere `escrow`) fehlt (Stand zwischen den beiden Spalten)
        db(&o).execute_batch("ALTER TABLE folders DROP COLUMN escrow; ALTER TABLE folders DROP COLUMN recovery_code").unwrap();
        assert!(!folders_sql(&db(&o)).contains("recovery_code"));
        let s = o.open_with("admin", "pw");
        assert_eq!(folders_sql(&db(&o)), fresh);
        assert_eq!(s.verify_audit().unwrap(), audits, "kein Protokolleintrag");
        assert!(s.create_personal_area().is_ok());
        let _ = std::fs::remove_file(old);
    }

    const READER: [&str; 2] = ["Deine Rolle (Leser) darf nichts ändern.", "Your role (reader) may not change anything."];
    const WRONG_KEYFILE: [&str; 2] =
        ["Diese Schlüsseldatei passt nicht zu deinem persönlichen Bereich.", "This key file does not match your personal area."];

    fn count(o: &Org, sql: &str, id: &str) -> i64 {
        db(o).query_row(sql, [id], |r| r.get(0)).unwrap()
    }

    /// Zeilen in `group_access` zum Ordner: (Konto, darf ändern).
    fn grants(o: &Org, folder_id: &str) -> Vec<(String, i64)> {
        let c = db(o);
        let mut st = c.prepare("SELECT user_id, can_edit FROM group_access WHERE folder_id=?1 ORDER BY user_id").unwrap();
        st.query_map([folder_id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
    }

    fn conn_in(s: &FileStore, folder: &str, name: &str) -> Connection {
        let mut c = Connection::new(folder, Protocol::Rdp);
        c.name = name.into();
        s.save_connection(&c).unwrap();
        c
    }

    fn has_conn(s: &FileStore, id: &str) -> bool {
        s.load_connections().iter().any(|c| c.id == id)
    }

    #[test]
    fn reader_writes_only_in_own_area() {
        let o = org(&[("ro", Role::Reader)]);
        let ro = own(&o, "ro");
        let id = make_area(&ro);
        assert!(ro.can_edit_in(&id));
        assert!(!ro.can_edit_in(ROOT_FOLDER));
        // Im Bereich: Ordner, Verbindung, eigene Zugangsdaten und Einstellungen
        let sub = Folder::new(&id, "Unter");
        ro.save_folder(&sub).unwrap();
        assert!(ro.can_edit_in(&sub.id));
        let mut cred = Credential::new(Protocol::Rdp, false);
        cred.name = "privat".into();
        cred.password = "geheim".into();
        cred.scope = sub.id.clone();
        ro.save_credential(&cred).unwrap();
        let mut prof = SettingProfile::new(Protocol::Rdp, false);
        prof.scope = sub.id.clone();
        ro.save_setting_profile(&prof).unwrap();
        let mut c = Connection::new(&sub.id, Protocol::Rdp);
        c.name = "Privat".into();
        c.credential = Some(cred.id.clone());
        c.setting = Some(prof.id.clone());
        ro.save_connection(&c).unwrap();
        let mut renamed = c.clone();
        renamed.name = "Privat 2".into();
        ro.save_connection(&renamed).unwrap();
        assert!(ro.load_credentials().iter().any(|x| x.id == cred.id && x.password == "geheim"));
        let other = conn_in(&ro, &id, "Zweite");
        ro.move_connection(&other.id, &sub.id, 5).unwrap();
        ro.check_delete_folder(&sub.id).unwrap();
        // Außerhalb wie Schritt 4: nichts
        let team = Folder::new(ROOT_FOLDER, "Team");
        assert!(one_of(READER, ro.save_folder(&team).err()));
        let mut tc = Connection::new(ROOT_FOLDER, Protocol::Rdp);
        tc.name = "Team".into();
        assert!(one_of(READER, ro.save_connection(&tc).err()));
        let mut root_cred = Credential::new(Protocol::Rdp, false);
        root_cred.name = "team".into();
        assert!(one_of(READER, ro.save_credential(&root_cred).err()));
        // Aus dem Bereich heraus zählt der neue Ort: auch das ist außerhalb
        let mut out = cred.clone();
        out.scope = ROOT_FOLDER.into();
        assert!(one_of(READER, ro.save_credential(&out).err()));
        // Verschieben hinaus lehnt schon die Bereichsregel ab
        assert!(one_of(AREA_STAYS, ro.move_connection(&other.id, ROOT_FOLDER, 1).err()));
        assert!(ro.check_delete_folder(ROOT_FOLDER).is_err());
        // Team-Zeilen eines Administrators bleiben unberührt, auch beim Bereinigen
        o.admin.save_folder(&team).unwrap();
        let mut gone = conn_in(&o.admin, &team.id, "Team-alt");
        gone.deleted = true;
        o.admin.save_connection(&gone).unwrap();
        assert!(one_of(READER, ro.delete_connection_hard(&gone.id).err()));
        let mut team_cred = Credential::new(Protocol::Rdp, true);
        team_cred.name = "team".into();
        o.admin.save_credential(&team_cred).unwrap();
        assert!(one_of(READER, ro.delete_credential(&team_cred.id).err()));
        let mut team2 = team.clone();
        team2.name = "Team neu".into();
        assert!(one_of(READER, ro.save_folder(&team2).err()));
        // Löschen im Bereich: Papierkorb, endgültig, Zugangsdaten
        let mut binned = renamed.clone();
        binned.deleted = true;
        ro.save_connection(&binned).unwrap();
        ro.delete_connection_hard(&other.id).unwrap();
        ro.delete_credential(&cred.id).unwrap();
        ro.delete_setting_profile(&prof.id).unwrap();
        let mut sub_gone = sub.clone();
        sub_gone.deleted = true;
        ro.save_folder(&sub_gone).unwrap();
        assert!(ro.purge_deleted().unwrap() >= 2);
        assert!(!has_conn(&ro, &c.id) && !has_conn(&ro, &other.id));
        assert!(!sees(&ro, &sub.id) && sees(&ro, &id));
        assert_eq!(count(&o, "SELECT COUNT(*) FROM connections WHERE id=?1", &gone.id), 1, "Team-Verbindung bleibt");
        assert!(o.admin.load_credentials().iter().any(|x| x.id == team_cred.id));
        // Ohne Bereich bleibt ein Leser überall draußen
        let o2 = org(&[("ro2", Role::Reader)]);
        let ro2 = own(&o2, "ro2");
        assert!(one_of(READER, ro2.purge_deleted().err()));
        ro.verify_audit().unwrap();
        o.admin.verify_audit().unwrap();
    }

    #[test]
    fn reset_then_restore_with_keyfile() {
        let o = org(&[("kf", Role::Editor)]);
        let hash = vec![7u8; 32];
        let kf = own(&o, "kf");
        kf.set_own_keyfile(&login("kf-kennwort-1"), Some(hash.clone())).unwrap();
        let id = make_area(&kf);
        let c = conn_in(&kf, &id, "Privat");
        let wrapped = || -> Vec<u8> { db(&o).query_row("SELECT wrapped FROM group_access WHERE folder_id=?1", [&id], |r| r.get(0)).unwrap() };
        let before = wrapped();
        o.admin.reset_password(&o.id("kf"), "neu-start-1").unwrap();
        assert_eq!(grants(&o, &id), vec![(o.id("kf"), 1)], "der Reset lässt die Zeile des Bereichs stehen");
        assert_eq!(wrapped(), before, "auch ihren Inhalt");
        let s = o.open_with("kf", "neu-start-1");
        assert_eq!(s.personal_state(), PersonalState::Locked { id: id.clone(), recoverable: true, has_keyfile_recovery: true, has_code: true });
        assert!(!has_conn(&s, &c.id));
        assert!(one_of(NEED_OWN_KEY, s.restore_personal_area(&hash).err()));
        s.db().change_own_password(&login("neu-start-1"), "kf-kennwort-2").unwrap();
        assert_eq!(s.personal_state(), PersonalState::Locked { id: id.clone(), recoverable: true, has_keyfile_recovery: true, has_code: true }, "der Wechsel öffnet ihn nicht");
        let audits = s.verify_audit().unwrap();
        assert!(one_of(WRONG_KEYFILE, s.restore_personal_area(&[8u8; 32]).err()));
        assert_eq!(s.verify_audit().unwrap(), audits, "nichts geschrieben");
        // Nach dem Reset benutzt das Konto keine Schlüsseldatei mehr: die Bindung entfällt, also
        // neuer Schlüssel und neuer Code
        let code = s.restore_personal_area(&hash).unwrap();
        assert!(code.is_some(), "neuer Code");
        assert_eq!(s.personal_state(), PersonalState::Open(id.clone()));
        assert!(s.load_connections().iter().any(|x| x.id == c.id && x.name == "Privat"));
        assert_eq!(grants(&o, &id), vec![(o.id("kf"), 1)]);
        // Nach dem Reset ohne Schlüsseldatei: die alte öffnet den Bereich nicht mehr
        assert!(recovered(&o, &id, &hash).is_none());
        assert_eq!(count(&o, "SELECT COUNT(*) FROM folders WHERE id=?1 AND recovery IS NULL", &id), 1);
        let (group,): (Option<String>,) = db(&o)
            .query_row("SELECT key_group FROM audit WHERE action='Persönlichen Bereich wiederhergestellt' AND object_id=?1", [&id], |r| Ok((r.get(0)?,)))
            .unwrap();
        assert_eq!(group, Some(format!("{id}#1")));
        // Frisch angemeldet auch, und nur einmal wiederherzustellen
        let again = o.open_with("kf", "kf-kennwort-2");
        assert!(has_conn(&again, &c.id));
        assert!(again.restore_personal_area(&hash).is_err());
        assert!(!has_conn(&o.admin, &c.id));
        s.verify_audit().unwrap();
    }

    /// Nach dem Reset eine neue Schlüsseldatei vor dem Pflichtwechsel: das Konto bestätigt den
    /// Schlüssel zwar selbst, der hängt aber noch am Startkennwort, das der Administrator kennt.
    /// Wiederherstellen also erst nach dem Pflichtwechsel; dann bindet es an die neue Schlüsseldatei.
    #[test]
    fn restore_before_forced_change_is_refused() {
        let o = org(&[("kf", Role::Editor)]);
        let (h1, h2) = (vec![3u8; 32], vec![4u8; 32]);
        let kf = own(&o, "kf");
        kf.set_own_keyfile(&login("kf-kennwort-1"), Some(h1.clone())).unwrap();
        let id = make_area(&kf);
        let c = conn_in(&kf, &id, "Privat");
        o.admin.reset_password(&o.id("kf"), "neu-start-1").unwrap();
        let s = o.open_with("kf", "neu-start-1");
        s.set_own_keyfile(&login("neu-start-1"), Some(h2.clone())).unwrap();
        assert!(s.me().must_change, "der Pflichtwechsel bleibt offen");
        assert!(!s.own_key(), "selbst bestätigt, aber noch vor dem Pflichtwechsel");
        assert_eq!(s.restore_personal_area(&h1).err(), Some(need_own_key()));
        assert!(matches!(s.personal_state(), PersonalState::Locked { .. }));
        assert!(recovered(&o, &id, &h1).is_some(), "die Bindung bleibt, bis wiederhergestellt ist");
        s.db().change_own_password(&keyfile_login("neu-start-1", &h2), "kf-kennwort-2").unwrap();
        assert!(s.own_key());
        assert!(s.restore_personal_area(&h1).unwrap().is_some(), "an eine andere Schlüsseldatei: neuer Code");
        assert!(recovered(&o, &id, &h2).is_some() && recovered(&o, &id, &h1).is_none());
        assert_eq!(s.personal_state(), PersonalState::Open(id.clone()));
        let again = FileStore::new(DbFile::open(&o.path, "kf", &keyfile_login("kf-kennwort-2", &h2)).unwrap().0, LocalState::open_memory());
        assert_eq!(again.personal_state(), PersonalState::Open(id.clone()));
        assert!(has_conn(&again, &c.id));
        again.verify_audit().unwrap();
    }

    #[test]
    fn reset_without_keyfile_reports_lost() {
        const LOCKED: [&str; 2] = [
            "Dein persönlicher Bereich ist gesperrt und lässt sich nicht wiederherstellen, es gibt weder Schlüsseldatei noch Wiederherstellungscode dafür.",
            "Your personal area is locked and cannot be restored, there is neither a key file nor a recovery code for it.",
        ];
        let o = org(&[("ed", Role::Editor)]);
        let ed = own(&o, "ed");
        let id = make_area(&ed);
        // Ohne Schlüsseldatei und von vor den Wiederherstellungscodes
        drop_code(&o, &id);
        o.admin.reset_password(&o.id("ed"), "neu-start-1").unwrap();
        let s = o.open_with("ed", "neu-start-1");
        assert_eq!(s.personal_state(), PersonalState::Locked { id: id.clone(), recoverable: false, has_keyfile_recovery: false, has_code: false });
        s.db().change_own_password(&login("neu-start-1"), "ed-kennwort-2").unwrap();
        assert!(one_of(LOCKED, s.create_personal_area().err()));
        assert!(s.restore_personal_area(&[7u8; 32]).is_err());
        assert_eq!(count(&o, "SELECT COUNT(*) FROM folders WHERE owner=?1", &o.id("ed")), 1);
    }

    /// Ein gesperrter Bereich ohne Wiederherstellung blockiert sonst jeden neuen: sein Besitzer
    /// verwirft ihn ausdrücklich, nur ihn und nur gesperrt.
    #[test]
    fn discard_own_locked_area_allows_new_one() {
        const OPEN: [&str; 2] = ["Der persönliche Bereich ist offen und wird nicht verworfen.", "The personal area is open and is not discarded."];
        const LOCKED: [&str; 2] = [
            "Dein persönlicher Bereich ist gesperrt und lässt sich nicht wiederherstellen, es gibt weder Schlüsseldatei noch Wiederherstellungscode dafür.",
            "Your personal area is locked and cannot be restored, there is neither a key file nor a recovery code for it.",
        ];
        const NOTHING: [&str; 2] = ["Es gibt keinen gesperrten persönlichen Bereich.", "There is no locked personal area."];
        let o = org(&[("ed", Role::Editor), ("other", Role::Admin)]);
        let ed = own(&o, "ed");
        let id = make_area(&ed);
        let sub = Folder::new(&id, "Unter");
        ed.save_folder(&sub).unwrap();
        let c = conn_in(&ed, &sub.id, "Privat");
        // Ohne Schlüsseldatei und von vor den Wiederherstellungscodes
        drop_code(&o, &id);
        // Ein offener Bereich wird nicht verworfen, und es wird nichts geschrieben
        let audits = ed.verify_audit().unwrap();
        assert!(one_of(OPEN, ed.discard_own_personal_area().err()));
        assert_eq!(ed.verify_audit().unwrap(), audits);
        o.admin.reset_password(&o.id("ed"), "neu-start-1").unwrap();
        let s = o.open_with("ed", "neu-start-1");
        assert_eq!(s.personal_state(), PersonalState::Locked { id: id.clone(), recoverable: false, has_keyfile_recovery: false, has_code: false });
        // Vor dem eigenen Wechsel nicht: das Startkennwort kennt der Administrator
        assert!(one_of(NEED_OWN_KEY, s.discard_own_personal_area().err()));
        s.db().change_own_password(&login("neu-start-1"), "ed-kennwort-2").unwrap();
        assert!(one_of(LOCKED, s.create_personal_area().err()));
        // Nur der Besitzer: andere Konten haben keinen gesperrten Bereich, auch kein Administrator
        let other = own(&o, "other");
        for x in [&other, &o.admin] {
            assert!(one_of(NOTHING, x.discard_own_personal_area().err()));
        }
        assert_eq!(count(&o, "SELECT COUNT(*) FROM folders WHERE id=?1", &id), 1);
        s.discard_own_personal_area().unwrap();
        assert_eq!(s.personal_state(), PersonalState::None);
        for (sql, what) in [
            ("SELECT COUNT(*) FROM folders WHERE id=?1", &id),
            ("SELECT COUNT(*) FROM folders WHERE id=?1", &sub.id),
            ("SELECT COUNT(*) FROM connections WHERE id=?1", &c.id),
            ("SELECT COUNT(*) FROM group_access WHERE folder_id=?1", &id),
        ] {
            assert_eq!(count(&o, sql, what), 0, "{sql}");
        }
        let (group, by): (Option<String>, String) = db(&o)
            .query_row("SELECT key_group, user_id FROM audit WHERE action='Persönlichen Bereich verworfen' AND object_id=?1", [&id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((group, by), (None, o.id("ed")), "Datenbankschlüssel, vom Besitzer");
        let new_id = make_area(&s);
        assert_ne!(new_id, id);
        assert_eq!(s.personal_state(), PersonalState::Open(new_id));
        s.verify_audit().unwrap();
    }

    const WRONG_CODE: [&str; 2] = ["Der Wiederherstellungscode passt nicht.", "The recovery code does not match."];

    /// Kommt `needle` in der Datei (Hauptdatei samt WAL) im Klartext vor?
    fn file_contains(o: &Org, needle: &str) -> bool {
        let mut bytes = std::fs::read(&o.path).unwrap();
        bytes.extend(std::fs::read(o.path.with_extension("rdpdb-wal")).unwrap_or_default());
        bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
    }

    /// Klartext aller Protokolldetails, die das Konto lesen kann (Datenbank- und Ringschlüssel).
    fn audit_texts(o: &Org, s: &FileStore) -> String {
        let c = db(o);
        let mut st = c.prepare("SELECT seq, details, key_group FROM audit").unwrap();
        let rows: Vec<(i64, Vec<u8>, Option<String>)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap();
        let mut out = String::new();
        for (seq, details, group) in rows {
            let key = match group {
                None => s.db().key(),
                Some(g) => match s.db().scope_key(&Some(g.split('#').next().unwrap().to_string())) {
                    Ok((k, _)) => k,
                    Err(_) => continue,
                },
            };
            if let Ok(p) = crypto::open(&key, &details, format!("audit:{seq}").as_bytes()) {
                out += &String::from_utf8_lossy(&p);
                out.push('\n');
            }
        }
        out
    }

    #[test]
    fn create_returns_wellformed_code() {
        let o = org(&[("ed", Role::Editor)]);
        let ed = own(&o, "ed");
        let code = ed.create_personal_area().unwrap();
        let groups: Vec<&str> = code.split('-').collect();
        assert_eq!(groups.len(), 7, "{code}");
        assert!(groups[..6].iter().all(|g| g.len() == 4) && groups[6].len() == 2, "{code}");
        let plain: String = groups.concat();
        assert_eq!(plain.len(), 26);
        assert!(plain.chars().all(|c| c.is_ascii_uppercase() || ('2'..='7').contains(&c)), "{code}");
        let id = ed.personal_area().unwrap();
        assert_eq!(count(&o, "SELECT COUNT(*) FROM folders WHERE id=?1 AND recovery_code IS NOT NULL", &id), 1);
        // Jeder Bereich bekommt seinen eigenen
        let o2 = org(&[("ed", Role::Editor)]);
        assert_ne!(own(&o2, "ed").create_personal_area().unwrap(), code);
        // Nirgends im Klartext: weder in der Datei noch in einem Protokolltext
        for form in [code.clone(), plain.clone(), plain.to_lowercase()] {
            assert!(!file_contains(&o, &form), "{form}");
        }
        assert!(!audit_texts(&o, &ed).contains(&plain) && !audit_texts(&o, &ed).contains(&code));
    }

    /// Ohne Schlüsseldatei hilft nach einem Reset der Code.
    #[test]
    fn reset_then_restore_with_code() {
        const NO_CODE: [&str; 2] = ["Für diesen Bereich ist kein Wiederherstellungscode hinterlegt.", "No recovery code is stored for this area."];
        let o = org(&[("ed", Role::Editor)]);
        let ed = own(&o, "ed");
        let code = ed.create_personal_area().unwrap();
        let id = ed.personal_area().unwrap();
        let c = conn_in(&ed, &id, "Privat");
        o.admin.reset_password(&o.id("ed"), "neu-start-1").unwrap();
        let s = o.open_with("ed", "neu-start-1");
        assert_eq!(s.personal_state(), PersonalState::Locked { id: id.clone(), recoverable: true, has_keyfile_recovery: false, has_code: true });
        assert!(one_of(NEED_OWN_KEY, s.restore_personal_area_with_code(&code).err()));
        s.db().change_own_password(&login("neu-start-1"), "ed-kennwort-2").unwrap();
        let audits = s.verify_audit().unwrap();
        assert!(one_of(WRONG_CODE, s.restore_personal_area_with_code("AAAA-BBBB-CCCC-DDDD-EEEE-FFFF-GG").err()));
        assert!(one_of(WRONG_CODE, s.restore_personal_area_with_code("").err()));
        assert!(s.restore_personal_area(&[7u8; 32]).is_err(), "ohne Schlüsseldatei kein Weg über sie");
        assert_eq!(s.verify_audit().unwrap(), audits, "nichts geschrieben");
        // Kleinbuchstaben und Leerzeichen statt "-" gehen auch
        let typed = code.to_lowercase().replace('-', " ");
        s.restore_personal_area_with_code(&format!("  {typed} ")).unwrap();
        assert_eq!(s.personal_state(), PersonalState::Open(id.clone()));
        assert!(has_conn(&s, &c.id));
        assert_eq!(grants(&o, &id), vec![(o.id("ed"), 1)]);
        let details: Vec<u8> = db(&o)
            .query_row("SELECT details FROM audit WHERE action='Persönlichen Bereich wiederhergestellt' AND object_id=?1", [&id], |r| r.get(0))
            .unwrap();
        assert!(!details.is_empty());
        // Der Code gilt weiter: noch ein Reset, wieder mit ihm
        o.admin.reset_password(&o.id("ed"), "neu-start-2").unwrap();
        let s2 = o.open_with("ed", "neu-start-2");
        s2.db().change_own_password(&login("neu-start-2"), "ed-kennwort-3").unwrap();
        s2.restore_personal_area_with_code(&code).unwrap();
        assert!(has_conn(&s2, &c.id));
        // Ein Bereich von vor den Codes hat keinen
        let o3 = org(&[("x", Role::Editor)]);
        let x = own(&o3, "x");
        let id3 = make_area(&x);
        drop_code(&o3, &id3);
        db(&o3).execute("UPDATE folders SET recovery = x'00' WHERE id = ?1", [&id3]).unwrap();
        o3.admin.reset_password(&o3.id("x"), "neu-start-1").unwrap();
        let x2 = o3.open_with("x", "neu-start-1");
        x2.db().change_own_password(&login("neu-start-1"), "x-kennwort-2").unwrap();
        assert!(one_of(NO_CODE, x2.restore_personal_area_with_code(&code).err()));
        assert!(!audit_texts(&o, &s2).contains(&code.replace('-', "")));
        s2.verify_audit().unwrap();
    }

    #[test]
    fn new_recovery_code_replaces_old() {
        const NOT_OPEN: [&str; 2] = ["Es gibt keinen offenen persönlichen Bereich.", "There is no open personal area."];
        let o = org(&[("ed", Role::Editor), ("ro", Role::Reader)]);
        let ed = own(&o, "ed");
        let old = ed.create_personal_area().unwrap();
        let id = ed.personal_area().unwrap();
        // Ein Bereich von vor den Codes bekommt so seinen ersten
        drop_code(&o, &id);
        let first = ed.new_recovery_code().unwrap();
        let new = ed.new_recovery_code().unwrap();
        assert!(first != old && new != first);
        let (group, n): (Option<String>, i64) = db(&o)
            .query_row(
                "SELECT MAX(key_group), COUNT(*) FROM audit WHERE action='Wiederherstellungscode erneuert' AND object_id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        // Jeder neue Code bringt eine neue Schlüsselgeneration
        assert_eq!((group, n), (Some(format!("{id}#2")), 2));
        // Nur für den eigenen offenen Bereich
        assert!(one_of(NOT_OPEN, o.open("ro").new_recovery_code().err()));
        assert!(one_of(NOT_OPEN, o.admin.new_recovery_code().err()));
        o.admin.reset_password(&o.id("ed"), "neu-start-1").unwrap();
        let s = o.open_with("ed", "neu-start-1");
        assert!(one_of(NOT_OPEN, s.new_recovery_code().err()), "gesperrt");
        s.db().change_own_password(&login("neu-start-1"), "ed-kennwort-2").unwrap();
        for stale in [&old, &first] {
            assert!(one_of(WRONG_CODE, s.restore_personal_area_with_code(stale).err()));
        }
        s.restore_personal_area_with_code(&new).unwrap();
        assert_eq!(s.personal_state(), PersonalState::Open(id));
        for form in [&old, &first, &new] {
            assert!(!file_contains(&o, form) && !file_contains(&o, &form.replace('-', "")));
            assert!(!audit_texts(&o, &s).contains(&form.replace('-', "")));
        }
        s.verify_audit().unwrap();
    }

    #[test]
    fn new_admin_gets_no_personal_ring() {
        let o = org(&[("ed", Role::Editor)]);
        let team = Folder::new(ROOT_FOLDER, "Team");
        o.admin.save_folder(&team).unwrap();
        o.admin.set_folder_access(&team.id, true, vec![]).unwrap();
        let inner = Folder::new(&team.id, "Innen");
        o.admin.save_folder(&inner).unwrap();
        o.admin.set_folder_access(&inner.id, true, vec![]).unwrap();
        let id = make_area(&o.admin);
        o.admin.add_user("c", "C", Role::Admin, Default::default(), START).unwrap();
        o.admin.update_user(&o.id("ed"), "ed", Role::Admin, crate::dbfile::file::AccountState::Active, Default::default()).unwrap();
        for name in ["c", "ed"] {
            let s = o.open(name);
            assert!(sees(&s, &team.id) && sees(&s, &inner.id), "{name}");
            assert!(!sees(&s, &id), "{name}");
        }
        assert_eq!(grants(&o, &id), vec![(o.id("admin"), 1)]);
    }

    #[test]
    fn deactivate_and_demote_keep_personal_area() {
        let o = org(&[("ed", Role::Editor)]);
        let ed = own(&o, "ed");
        let id = make_area(&ed);
        let c = conn_in(&ed, &id, "Privat");
        let ed_id = o.id("ed");
        o.admin.update_user(&ed_id, "ed", Role::Editor, crate::dbfile::file::AccountState::Blocked, Default::default()).unwrap();
        assert_eq!(grants(&o, &id), vec![(ed_id.clone(), 1)]);
        assert_eq!(o.admin.pending_rekey(), 0);
        o.admin.update_user(&ed_id, "ed", Role::Editor, crate::dbfile::file::AccountState::Active, Default::default()).unwrap();
        o.admin.update_user(&ed_id, "ed", Role::Reader, crate::dbfile::file::AccountState::Active, Default::default()).unwrap();
        assert_eq!(grants(&o, &id), vec![(ed_id.clone(), 1)]);
        assert_eq!(o.admin.pending_rekey(), 0);
        let s = o.open_with("ed", "ed-kennwort-1");
        assert_eq!(s.me().role, Role::Reader);
        assert_eq!(s.personal_state(), PersonalState::Open(id.clone()));
        assert!(has_conn(&s, &c.id));
        assert!(s.can_edit_in(&id));
        conn_in(&s, &id, "Neu als Leser");
        o.admin.verify_audit().unwrap();
    }

    #[test]
    fn remove_user_needs_discard() {
        const HAS_AREA: [&str; 2] = [
            "Das Konto hat einen persönlichen Bereich. Erst übernehmen oder verwerfen.",
            "The account has a personal area. Take it over or discard it first.",
        ];
        let o = org(&[("ed", Role::Editor)]);
        let ed = own(&o, "ed");
        let id = make_area(&ed);
        let sub = Folder::new(&id, "Unter");
        ed.save_folder(&sub).unwrap();
        let mut cred = Credential::new(Protocol::Rdp, true);
        cred.name = "privat".into();
        cred.scope = sub.id.clone();
        ed.save_credential(&cred).unwrap();
        let mut prof = SettingProfile::new(Protocol::Rdp, false);
        prof.scope = id.clone();
        ed.save_setting_profile(&prof).unwrap();
        let c = conn_in(&ed, &sub.id, "Privat");
        let deep = Folder::new(&sub.id, "Tiefer");
        ed.save_folder(&deep).unwrap();
        let deep_c = conn_in(&ed, &deep.id, "Tief");
        let mut binned = conn_in(&ed, &id, "Papierkorb");
        binned.deleted = true;
        ed.save_connection(&binned).unwrap();
        let team = conn_in(&o.admin, ROOT_FOLDER, "Team");
        let ed_id = o.id("ed");
        o.admin.update_user(&ed_id, "ed", Role::Editor, crate::dbfile::file::AccountState::Blocked, Default::default()).unwrap();
        assert!(one_of(HAS_AREA, o.admin.remove_user(&ed_id, false).err()));
        assert_eq!(count(&o, "SELECT COUNT(*) FROM folders WHERE id=?1", &id), 1, "nichts gelöscht");
        o.admin.remove_user(&ed_id, true).unwrap();
        for (sql, what) in [
            ("SELECT COUNT(*) FROM folders WHERE id=?1", &id),
            ("SELECT COUNT(*) FROM folders WHERE id=?1", &sub.id),
            ("SELECT COUNT(*) FROM folders WHERE id=?1", &deep.id),
            ("SELECT COUNT(*) FROM connections WHERE id=?1", &c.id),
            ("SELECT COUNT(*) FROM connections WHERE id=?1", &deep_c.id),
            ("SELECT COUNT(*) FROM connections WHERE id=?1", &binned.id),
            ("SELECT COUNT(*) FROM credentials WHERE id=?1", &cred.id),
            ("SELECT COUNT(*) FROM profiles WHERE id=?1", &prof.id),
            ("SELECT COUNT(*) FROM group_access WHERE folder_id=?1", &id),
            ("SELECT COUNT(*) FROM group_access WHERE user_id=?1", &ed_id),
        ] {
            assert_eq!(count(&o, sql, what), 0, "{sql}");
        }
        assert!(has_conn(&o.admin, &team.id));
        let (otype, by): (String, String) = db(&o)
            .query_row("SELECT object_type, user_id FROM audit WHERE action='Persönlichen Bereich verworfen' AND object_id=?1", [&id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((otype.as_str(), by), ("Ordner", o.id("admin")));
        o.admin.verify_audit().unwrap();
    }

    #[test]
    fn keyfile_change_reseals_recovery() {
        let o = org(&[("kf", Role::Editor)]);
        let (h1, h2) = (vec![1u8; 32], vec![2u8; 32]);
        let kf = own(&o, "kf");
        kf.set_own_keyfile(&login("kf-kennwort-1"), Some(h1.clone())).unwrap();
        let id = make_area(&kf);
        assert!(recovered(&o, &id, &h1).is_some());
        kf.set_own_keyfile(&keyfile_login("kf-kennwort-1", &h1), Some(h2.clone())).unwrap();
        assert!(recovered(&o, &id, &h1).is_none(), "die alte Schlüsseldatei öffnet nichts mehr");
        assert!(recovered(&o, &id, &h2).is_some());
        let (group,): (Option<String>,) = db(&o)
            .query_row("SELECT key_group FROM audit WHERE action='Wiederherstellung des persönlichen Bereichs' AND object_id=?1", [&id], |r| Ok((r.get(0)?,)))
            .unwrap();
        assert_eq!(group, Some(format!("{id}#1")), "neue Schlüsselgeneration");
        kf.set_own_keyfile(&keyfile_login("kf-kennwort-1", &h2), None).unwrap();
        assert_eq!(count(&o, "SELECT COUNT(*) FROM folders WHERE id=?1 AND recovery IS NULL", &id), 1);
        assert_eq!(kf.personal_state(), PersonalState::Open(id));
        kf.verify_audit().unwrap();
    }

    // ---- Neue Schlüsselgeneration bei neuem Code und neuer Schlüsseldatei -----------------

    /// Kopie der Datei, wie sie gerade ist: eine ältere Fassung für später (Sicherung, Kopie auf
    /// einem PC, frühere Fassung am Server).
    fn snapshot(o: &Org) -> Org {
        let path = crate::dbfile::file::tests::tmp_file();
        o.admin.db().vacuum_into(&path).unwrap();
        let admin = FileStore::new(DbFile::open(&path, "admin", &login("pw")).unwrap().0, LocalState::open_memory());
        Org { admin, path }
    }

    /// Lässt sich die Verbindung `id` in der Datei von `o` mit einem der Schlüssel `ring` öffnen?
    fn conn_opens(o: &Org, id: &str, ring: &[SecretKey]) -> bool {
        let (data, version): (Vec<u8>, i64) = db(o).query_row("SELECT data, version FROM connections WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        ring.iter().any(|k| crypto::open(k, &data, format!("conn:{id}:{version}").as_bytes()).is_ok())
    }

    /// Ring aus `folders.recovery_code`, mit dem Code geöffnet.
    fn ring_by_code(o: &Org, id: &str, code: &str) -> Option<Vec<SecretKey>> {
        let blob: Option<Vec<u8>> = db(o).query_row("SELECT recovery_code FROM folders WHERE id=?1", [id], |r| r.get(0)).unwrap();
        crypto::open(&code_key(code), &blob?, format!("recovery-code:{id}").as_bytes()).ok().map(|b| ring_from(&b))
    }

    /// Ein Administrator setzt das Kennwort von `name` zurück, das Konto wechselt es selbst: danach
    /// ist sein Bereich gesperrt und wartet auf Code oder Schlüsseldatei.
    fn reset_and_change(o: &Org, name: &str, n: u32) -> FileStore {
        let start = format!("neu-start-{n}");
        o.admin.reset_password(&o.id(name), &start).unwrap();
        let s = o.open_with(name, &start);
        s.db().change_own_password(&login(&start), &format!("{name}-kennwort-neu-{n}")).unwrap();
        s
    }

    /// Ein neuer Code gibt dem Bereich eine neue Schlüsselgeneration: der alte Code öffnet in einer
    /// älteren Kopie der Datei den alten Stand, in der neuen Datei nichts mehr, auch nicht, was
    /// vorher schon da war; der neue Code öffnet alles. Andere Konten merken davon nichts.
    #[test]
    fn new_code_rotates_area_key() {
        let o = org(&[("ed", Role::Editor), ("ro", Role::Reader)]);
        let ed = own(&o, "ed");
        let code1 = ed.create_personal_area().unwrap();
        let id = ed.personal_area().unwrap();
        let c1 = conn_in(&ed, &id, "Erste");
        let team = conn_in(&o.admin, ROOT_FOLDER, "Team");
        let views = |o: &Org| (o.admin.load_connections().len(), o.open("ro").load_connections().iter().any(|c| c.id == team.id));
        let before = views(&o);
        let old = snapshot(&o);
        let code2 = ed.new_recovery_code().unwrap();
        assert_ne!(code1, code2);
        let c2 = conn_in(&ed, &id, "Zweite");
        assert!(has_conn(&ed, &c1.id) && has_conn(&ed, &c2.id), "der Besitzer liest weiter alles");
        // Ältere Kopie: der alte Code öffnet den alten Stand
        let ring_old = ring_by_code(&old, &id, &code1).expect("alter Code in der alten Kopie");
        assert!(conn_opens(&old, &c1.id, &ring_old));
        // Neue Datei: der alte Code öffnet nichts, auch mit dem Ring aus der alten Kopie nicht
        assert!(ring_by_code(&o, &id, &code1).is_none());
        assert!(!conn_opens(&o, &c1.id, &ring_old) && !conn_opens(&o, &c2.id, &ring_old));
        let ring_new = ring_by_code(&o, &id, &code2).expect("neuer Code");
        assert_eq!(ring_new.len(), ring_old.len() + 1);
        assert!(conn_opens(&o, &c1.id, &ring_new[ring_new.len() - 1..]) && conn_opens(&o, &c2.id, &ring_new[ring_new.len() - 1..]));
        // Über die Wiederherstellung: alte Kopie mit altem Code, neue Datei nur mit dem neuen
        let s_old = reset_and_change(&old, "ed", 1);
        s_old.restore_personal_area_with_code(&code1).unwrap();
        assert!(has_conn(&s_old, &c1.id) && !has_conn(&s_old, &c2.id));
        let s = reset_and_change(&o, "ed", 1);
        assert!(one_of(WRONG_CODE, s.restore_personal_area_with_code(&code1).err()));
        s.restore_personal_area_with_code(&code2).unwrap();
        assert!(has_conn(&s, &c1.id) && has_conn(&s, &c2.id));
        // Andere Konten: gleiche Sicht, nichts vorgemerkt, Protokoll gültig
        assert_eq!(views(&o), before);
        assert_eq!(o.admin.pending_rekey(), 0);
        s.verify_audit().unwrap();
        o.admin.verify_audit().unwrap();
    }

    /// Ebenso eine neue Schlüsseldatei: neuer Schlüssel des Bereichs und neuer Code, den der Wechsel
    /// zurückgibt. Die alte Schlüsseldatei und der alte Code öffnen nur noch die ältere Kopie.
    #[test]
    fn keyfile_change_rotates_area_key() {
        let o = org(&[("kf", Role::Editor), ("ro", Role::Reader)]);
        let (h1, h2) = (vec![1u8; 32], vec![2u8; 32]);
        let kf = own(&o, "kf");
        assert_eq!(kf.set_own_keyfile(&login("kf-kennwort-1"), Some(h1.clone())).unwrap().1, None, "ohne Bereich kein Code");
        let code1 = kf.create_personal_area().unwrap();
        let id = kf.personal_area().unwrap();
        let c1 = conn_in(&kf, &id, "Erste");
        let team = conn_in(&o.admin, ROOT_FOLDER, "Team");
        let views = |o: &Org| (o.admin.load_connections().len(), o.open("ro").load_connections().iter().any(|c| c.id == team.id));
        let before = views(&o);
        let old = snapshot(&o);
        let code2 = kf.set_own_keyfile(&keyfile_login("kf-kennwort-1", &h1), Some(h2.clone())).unwrap().1.expect("neuer Code");
        assert_ne!(code1, code2);
        let c2 = conn_in(&kf, &id, "Zweite");
        // Ältere Kopie: alte Schlüsseldatei und alter Code öffnen den alten Stand
        let ring_old = recovered(&old, &id, &h1).map(|b| ring_from(&b)).expect("alte Schlüsseldatei in der alten Kopie");
        assert!(conn_opens(&old, &c1.id, &ring_old));
        assert!(ring_by_code(&old, &id, &code1).is_some());
        // Neue Datei: weder die alte Datei noch der alte Code
        assert!(recovered(&o, &id, &h1).is_none() && ring_by_code(&o, &id, &code1).is_none());
        assert!(!conn_opens(&o, &c1.id, &ring_old) && !conn_opens(&o, &c2.id, &ring_old));
        let by_file = recovered(&o, &id, &h2).map(|b| ring_from(&b)).expect("neue Schlüsseldatei");
        assert_eq!(by_file.len(), ring_old.len() + 1);
        assert_eq!(ring_by_code(&o, &id, &code2).map(|r| r.len()), Some(by_file.len()));
        // Über die Wiederherstellung
        let s_old = reset_and_change(&old, "kf", 1);
        s_old.restore_personal_area(&h1).unwrap();
        assert!(has_conn(&s_old, &c1.id) && !has_conn(&s_old, &c2.id));
        let s = reset_and_change(&o, "kf", 1);
        assert!(one_of(WRONG_KEYFILE, s.restore_personal_area(&h1).err()));
        assert!(one_of(WRONG_CODE, s.restore_personal_area_with_code(&code1).err()));
        // Nach dem Reset ohne Schlüsseldatei: die Bindung an h2 entfällt, also wieder ein neuer Code
        let code3 = s.restore_personal_area(&h2).unwrap().expect("neuer Code");
        assert!(has_conn(&s, &c1.id) && has_conn(&s, &c2.id));
        // Der neue Code gilt, der vorige nicht mehr
        let s2 = reset_and_change(&o, "kf", 2);
        assert!(one_of(WRONG_CODE, s2.restore_personal_area_with_code(&code2).err()));
        s2.restore_personal_area_with_code(&code3).unwrap();
        assert!(has_conn(&s2, &c1.id) && has_conn(&s2, &c2.id));
        assert_eq!(views(&o), before);
        assert_eq!(o.admin.pending_rekey(), 0);
        s2.verify_audit().unwrap();
        o.admin.verify_audit().unwrap();
    }

    /// Reset, dann eine neue Schlüsseldatei, solange der Bereich gesperrt ist (kein neuer Schlüssel,
    /// der Bereich ist ja nicht offen), dann wiederherstellen mit der ersetzten Schlüsseldatei: die
    /// Bindung wechselt, also neuer Schlüssel und neuer Code. Die ersetzte Datei und der alte Code
    /// öffnen in der neuen Datei nichts mehr, in einer älteren Kopie nur den alten Stand; der neue
    /// Code öffnet alles. Bleibt die Bindung (Code ohne Schlüsseldatei, nichts gebunden), gibt es
    /// keinen neuen Schlüssel und der Code gilt weiter.
    #[test]
    fn locked_keyfile_change_then_restore_rotates() {
        let o = org(&[("kf", Role::Editor)]);
        let (h2, h3) = (vec![2u8; 32], vec![3u8; 32]);
        let kf = own(&o, "kf");
        kf.set_own_keyfile(&login("kf-kennwort-1"), Some(h2.clone())).unwrap();
        let code1 = kf.create_personal_area().unwrap();
        let id = kf.personal_area().unwrap();
        let c1 = conn_in(&kf, &id, "Erste");
        o.admin.reset_password(&o.id("kf"), "neu-start-1").unwrap();
        let s = o.open_with("kf", "neu-start-1");
        assert_eq!(s.set_own_keyfile(&login("neu-start-1"), Some(h3.clone())).unwrap().1, None, "gesperrt: kein neuer Schlüssel");
        // Wiederherstellen erst nach dem Pflichtwechsel
        s.db().change_own_password(&keyfile_login("neu-start-1", &h3), "kf-kennwort-2").unwrap();
        let old = snapshot(&o);
        let code2 = s.restore_personal_area(&h2).unwrap().expect("neuer Code");
        let c2 = conn_in(&s, &id, "Zweite");
        // Ältere Kopie: die ersetzte Datei öffnet den alten Stand
        let ring_old = recovered(&old, &id, &h2).map(|b| ring_from(&b)).expect("alte Kopie");
        assert!(conn_opens(&old, &c1.id, &ring_old));
        // Neue Datei: weder die ersetzte Datei noch der alte Code, auch nicht mit dem alten Ring
        assert!(recovered(&o, &id, &h2).is_none() && ring_by_code(&o, &id, &code1).is_none());
        assert!(!conn_opens(&o, &c1.id, &ring_old) && !conn_opens(&o, &c2.id, &ring_old));
        let ring_new = ring_by_code(&o, &id, &code2).expect("neuer Code");
        assert!(conn_opens(&o, &c1.id, &ring_new[ring_new.len() - 1..]) && conn_opens(&o, &c2.id, &ring_new[ring_new.len() - 1..]));
        assert_eq!(recovered(&o, &id, &h3).map(|b| ring_from(&b).len()), Some(ring_new.len()), "an die jetzige Schlüsseldatei");
        s.verify_audit().unwrap();
        // Ohne Schlüsseldatei und ohne Bindung: Wiederherstellen mit dem Code gibt keinen neuen
        let o2 = org(&[("ed", Role::Editor)]);
        let ed = own(&o2, "ed");
        let code = ed.create_personal_area().unwrap();
        let s2 = reset_and_change(&o2, "ed", 1);
        assert_eq!(s2.restore_personal_area_with_code(&code).unwrap(), None);
        let s3 = reset_and_change(&o2, "ed", 2);
        assert_eq!(s3.restore_personal_area_with_code(&code).unwrap(), None, "der Code gilt weiter");
        o.admin.verify_audit().unwrap();
    }

    /// Mit Schlüsseldatei, deren Hash die Sitzung nicht kennt (gemerkte Anmeldung): Wiederherstellen
    /// erst nach der Bestätigung, sonst bände es den Bereich still an keine Schlüsseldatei.
    #[test]
    fn restore_needs_keyfile_confirm() {
        const CONFIRM: [&str; 2] = [
            "Für die Wiederherstellung brauche ich einmal deine Schlüsseldatei. Bitte Kennwort und Schlüsseldatei bestätigen.",
            "To enable recovery your key file is needed once. Please confirm your password and key file.",
        ];
        let o = org(&[("kf", Role::Editor)]);
        let (h2, h3) = (vec![2u8; 32], vec![3u8; 32]);
        let kf = own(&o, "kf");
        kf.set_own_keyfile(&login("kf-kennwort-1"), Some(h2.clone())).unwrap();
        let code = kf.create_personal_area().unwrap();
        let id = kf.personal_area().unwrap();
        let s = reset_and_change(&o, "kf", 1);
        s.set_own_keyfile(&login("kf-kennwort-neu-1"), Some(h3.clone())).unwrap();
        let (_, kek) = DbFile::open(&o.path, "kf", &keyfile_login("kf-kennwort-neu-1", &h3)).unwrap();
        let r = FileStore::new(DbFile::open_with_kek(&o.path, "kf", &kek).unwrap(), LocalState::open_memory());
        assert!(r.needs_keyfile_confirm());
        let audits = r.verify_audit().unwrap();
        assert!(one_of(CONFIRM, r.restore_personal_area_with_code(&code).err()));
        assert!(one_of(CONFIRM, r.restore_personal_area(&h2).err()));
        assert_eq!(r.verify_audit().unwrap(), audits, "nichts geschrieben");
        r.confirm_own_keyfile(&keyfile_login("kf-kennwort-neu-1", &h3)).unwrap();
        assert!(r.restore_personal_area_with_code(&code).unwrap().is_some(), "an h3 gebunden: neuer Code");
        assert!(recovered(&o, &id, &h3).is_some() && recovered(&o, &id, &h2).is_none());
    }

    /// Schlüsseldatei entfernen: auch dann ein neuer Schlüssel und ein neuer Code, `recovery` leer.
    #[test]
    fn keyfile_removal_rotates_area_key() {
        let o = org(&[("kf", Role::Editor)]);
        let h1 = vec![1u8; 32];
        let kf = own(&o, "kf");
        kf.set_own_keyfile(&login("kf-kennwort-1"), Some(h1.clone())).unwrap();
        let code1 = kf.create_personal_area().unwrap();
        let id = kf.personal_area().unwrap();
        let c1 = conn_in(&kf, &id, "Erste");
        let code2 = kf.set_own_keyfile(&keyfile_login("kf-kennwort-1", &h1), None).unwrap().1.expect("neuer Code");
        assert!(recovered(&o, &id, &h1).is_none() && ring_by_code(&o, &id, &code1).is_none());
        let s = reset_and_change(&o, "kf", 1);
        s.restore_personal_area_with_code(&code2).unwrap();
        assert!(has_conn(&s, &c1.id));
        s.verify_audit().unwrap();
    }

    /// Mit gemerkter Anmeldung ist die Schlüsseldatei unbekannt: ein neuer Code erst nach der
    /// Bestätigung, sonst bliebe die Wiederherstellung mit ihr beim alten Schlüssel.
    #[test]
    fn new_code_needs_keyfile_confirm() {
        let o = org(&[("kf", Role::Editor)]);
        let hash = vec![5u8; 32];
        let kf = own(&o, "kf");
        kf.set_own_keyfile(&login("kf-kennwort-1"), Some(hash.clone())).unwrap();
        let id = make_area(&kf);
        let (_, kek) = DbFile::open(&o.path, "kf", &keyfile_login("kf-kennwort-1", &hash)).unwrap();
        let s = FileStore::new(DbFile::open_with_kek(&o.path, "kf", &kek).unwrap(), LocalState::open_memory());
        assert!(s.needs_keyfile_confirm());
        let audits = s.verify_audit().unwrap();
        assert!(s.new_recovery_code().is_err());
        assert_eq!(s.verify_audit().unwrap(), audits, "nichts geschrieben");
        s.confirm_own_keyfile(&keyfile_login("kf-kennwort-1", &hash)).unwrap();
        s.new_recovery_code().unwrap();
        let ring = recovered(&o, &id, &hash).map(|b| ring_from(&b)).expect("Schlüsseldatei am neuen Ring");
        assert_eq!(ring.len(), 2);
    }

    #[test]
    fn area_audit_sealed() {
        let o = org(&[("ed", Role::Editor)]);
        let ed = own(&o, "ed");
        let id = make_area(&ed);
        let (seq, details, group, otype): (i64, Vec<u8>, Option<String>, String) = db(&o)
            .query_row(
                "SELECT seq, details, key_group, object_type FROM audit WHERE action='Persönlichen Bereich angelegt' AND object_id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(group, Some(format!("{id}#0")));
        assert_eq!(otype, "Ordner");
        let aad = format!("audit:{seq}");
        let ring = ed.db().scope_key(&Some(id.clone())).unwrap().0;
        assert!(crypto::open(&ring, &details, aad.as_bytes()).is_ok());
        assert!(crypto::open(&ed.db().key(), &details, aad.as_bytes()).is_err());
        ed.verify_audit().unwrap();
        o.admin.verify_audit().unwrap();
    }

    const TEAM_INTO_AREA: [&str; 2] = [
        "Team-Ordner und -Verbindungen lassen sich nicht in deinen persönlichen Bereich verschieben, dort wären sie für alle anderen verloren. Bitte kopieren.",
        "Team folders and connections cannot be moved into your personal area, they would be lost for everyone else. Please copy them.",
    ];
    const AREA_STAYS: [&str; 2] = [
        "Aus dem persönlichen Bereich wird nicht verschoben, sondern kopiert. Das Original bleibt dort.",
        "Nothing is moved out of the personal area, it is copied. The original stays there.",
    ];
    const AREA_FIXED: [&str; 2] =
        ["Der persönliche Bereich bleibt, wo er ist. Ordner darin lassen sich ändern.", "The personal area stays where it is. Folders inside it can be changed."];

    fn parent_of(s: &FileStore, conn_id: &str) -> String {
        s.load_connections().into_iter().find(|c| c.id == conn_id).map(|c| c.parent).unwrap_or_default()
    }

    fn folder_of(s: &FileStore, id: &str) -> Folder {
        s.load_folders().into_iter().find(|f| f.id.eq_ignore_ascii_case(id)).expect("Ordner sichtbar")
    }

    /// Zwischen Team und Bereich wird in keiner Richtung verschoben, mit jeder Rolle (auch ein
    /// Administrator in seinen eigenen Bereich); innerhalb des Bereichs schon.
    #[test]
    fn moves_between_team_and_area_are_refused() {
        let o = org(&[("ed", Role::Editor), ("ro", Role::Reader)]);
        let team = Folder::new(ROOT_FOLDER, "Team");
        o.admin.save_folder(&team).unwrap();
        let team_sub = Folder::new(&team.id, "Team-Unter");
        o.admin.save_folder(&team_sub).unwrap();
        let tc = conn_in(&o.admin, &team.id, "Team-Verbindung");
        let users = [own(&o, "ed"), own(&o, "ro")];
        for u in users.iter().chain(std::iter::once(&o.admin)) {
            let area = make_area(u);
            let sub = Folder::new(&area, "Unter");
            u.save_folder(&sub).unwrap();
            let mine = conn_in(u, &area, "Privat");
            // Team -> Bereich
            assert!(one_of(TEAM_INTO_AREA, u.move_connection(&tc.id, &area, 1).err()));
            assert!(one_of(TEAM_INTO_AREA, u.move_connection(&tc.id, &sub.id, 1).err()));
            assert!(one_of(TEAM_INTO_AREA, u.move_folder(&team_sub.id, &sub.id, 1).err()));
            assert!(one_of(TEAM_INTO_AREA, u.move_folder(&team_sub.id, &area, 1).err()));
            // Bereich -> Team
            assert!(one_of(AREA_STAYS, u.move_connection(&mine.id, &team.id, 1).err()));
            assert!(one_of(AREA_STAYS, u.move_connection(&mine.id, ROOT_FOLDER, 1).err()));
            assert!(one_of(AREA_STAYS, u.move_folder(&sub.id, ROOT_FOLDER, 1).err()));
            assert!(one_of(AREA_STAYS, u.move_folder(&sub.id, &team.id, 1).err()));
            assert!(same_id(&parent_of(u, &mine.id), &area) && same_id(&folder_of(u, &sub.id).parent, &area));
            // Innerhalb des Bereichs geht es
            u.move_connection(&mine.id, &sub.id, 2).unwrap();
            assert!(same_id(&parent_of(u, &mine.id), &sub.id));
            let sub2 = Folder::new(&area, "Zweiter");
            u.save_folder(&sub2).unwrap();
            u.move_folder(&sub2.id, &sub.id, 1).unwrap();
            assert!(same_id(&folder_of(u, &sub2.id).parent, &sub.id));
            u.move_folder(&sub2.id, &area, 3).unwrap();
            u.verify_audit().unwrap();
        }
        assert!(same_id(&parent_of(&o.admin, &tc.id), &team.id) && same_id(&folder_of(&o.admin, &team_sub.id).parent, &team.id));
    }

    /// Der Bereichsordner selbst: nicht löschen (auch nicht in den Papierkorb), nicht verschieben,
    /// nicht umbenennen, nicht umsortieren, auch nicht als Administrator. Sonst am Ordner und
    /// alles mit Unterordnern geht.
    #[test]
    fn area_root_is_fixed() {
        let o = org(&[("ro", Role::Reader)]);
        let team = Folder::new(ROOT_FOLDER, "Team");
        o.admin.save_folder(&team).unwrap();
        let ro = own(&o, "ro");
        for u in [&ro, &o.admin] {
            let area = make_area(u);
            let f = folder_of(u, &area);
            assert!(one_of(AREA_FIXED, u.check_delete_folder(&area).err()));
            let mut binned = f.clone();
            binned.deleted = true;
            assert!(one_of(AREA_FIXED, u.save_folder(&binned).err()));
            assert!(one_of(AREA_FIXED, u.move_folder(&area, &team.id, 1).err()));
            assert!(one_of(AREA_FIXED, u.move_folder(&area, ROOT_FOLDER, f.sorting + 1).err()));
            let mut renamed = f.clone();
            renamed.name = "Anders".into();
            assert!(one_of(AREA_FIXED, u.save_folder(&renamed).err()));
            let mut sorted = f.clone();
            sorted.sorting += 5;
            assert!(one_of(AREA_FIXED, u.save_folder(&sorted).err()));
            let now = folder_of(u, &area);
            assert_eq!((now.name.as_str(), now.sorting, now.deleted, now.parent.as_str()), (f.name.as_str(), f.sorting, false, f.parent.as_str()));
            // Anderes am Bereich (Beschreibung) und Unterordner gehen
            let mut desc = f.clone();
            desc.description = "Meins".into();
            u.save_folder(&desc).unwrap();
            let sub = Folder::new(&area, "Unter");
            u.save_folder(&sub).unwrap();
            let mut sub2 = sub.clone();
            sub2.name = "Unter neu".into();
            sub2.sorting = 7;
            u.save_folder(&sub2).unwrap();
            u.check_delete_folder(&sub.id).unwrap();
            sub2.deleted = true;
            u.save_folder(&sub2).unwrap();
            assert!(sees(u, &area));
            u.verify_audit().unwrap();
        }
    }
}
