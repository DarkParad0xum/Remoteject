//! Notfallschlüssel der Firma, der Teil in der Datei: Notfalldatei erzeugen und lesen, in
//! `meta.escrow` einrichten, wechseln und neu bestätigen. Die Notfalldatei (im Tresor der Firma)
//! enthält einen X25519-Schlüssel, für den die persönlichen Bereiche zusätzlich verpackt werden,
//! und einen Ed25519-Schlüssel, der einen späteren Wechsel unterschreibt. In der Datei stehen nur
//! die öffentlichen Teile, dazu die Unterschrift des Administrators, der eingerichtet oder
//! bestätigt hat (`admin_sig`). Nur wenn diese gilt (`trusted_escrow_box`), wird hinterlegt.
//! Mit der Notfalldatei übernimmt ein Administrator den Bereich eines gesperrten Kontos
//! (`takeover_personal_area`).

use crate::fault::Fault;
use ed25519_dalek::SigningKey;
use rusqlite::{params, Connection, OptionalExtension};

use crate::dbfile::accounts::not_found;
use crate::dbfile::crypto::{self, SecretKey};
use crate::dbfile::file::{
    AccountState,
    account_row, add_late_columns, folder_data, from_hex, now_string, signed_state_matches, sql_err, to_hex, trusted_chain, Account, DbFile, Role,
    ACCOUNT_COLS,
};
use crate::dbfile::personal::{no_box_key, own_key_in};
use crate::dbfile::rings::{ring_bytes, ring_from, wrap_ring, Rings, ScopeRows};
use crate::i18n::{t, tf};
use crate::model::Folder;

const HEADER: &str = "RDPM-NOTFALLSCHLUESSEL 1";

/// Geheime Schlüssel aus einer Notfalldatei.
pub struct EscrowSecret {
    boxkey: SecretKey,
    pub(super) sign: SigningKey,
}

impl EscrowSecret {
    pub fn box_pub(&self) -> Vec<u8> {
        crypto::box_public(&self.boxkey)
    }

    pub fn sign_pub(&self) -> Vec<u8> {
        self.sign.verifying_key().to_bytes().to_vec()
    }
}

/// Inhalt einer neuen Notfalldatei. Schreibt nichts: die Oberfläche legt sie ab.
pub fn new_escrow_file() -> Vec<u8> {
    let (bk, _) = crypto::new_box_key();
    let sk = crypto::new_signing_key();
    format!(
        "{HEADER}\n{}\n{}\n{}\n",
        to_hex(&bk.0),
        to_hex(&sk.to_bytes()),
        t(
            "Notfallschlüssel von Remoteject für persönliche Bereiche, sicher verwahren (Tresor) und nie im Datenordner ablegen.",
            "Emergency key of Remoteject for personal areas, keep it safe (vault) and never store it in the data folder."
        )
    )
    .into_bytes()
}

fn not_escrow_file() -> Fault {
    t("Das ist keine Notfalldatei für Remoteject.", "This is not an emergency key file for Remoteject.").into()
}

/// Liest eine Notfalldatei (auch mit Windows-Zeilenenden).
pub fn parse_escrow_file(bytes: &[u8]) -> Result<EscrowSecret, Fault> {
    let text = std::str::from_utf8(bytes).map_err(|_| not_escrow_file())?;
    let mut lines = text.lines();
    if lines.next().map(|l| l.trim_start_matches('\u{feff}').trim()) != Some(HEADER) {
        return Err(not_escrow_file());
    }
    let mut key = || -> Result<[u8; 32], Fault> {
        lines.next().and_then(|l| from_hex(l.trim())).and_then(|v| v.try_into().ok()).ok_or_else(not_escrow_file)
    };
    let (b, s) = (key()?, key()?);
    Ok(EscrowSecret { boxkey: SecretKey(b), sign: SigningKey::from_bytes(&s) })
}

/// Fingerabdruck zum Anzeigen und Vergleichen: die ersten 8 Byte von
/// `sha256("rdpm-escrow-fp", box_pub)` hex in Vierergruppen ("1a2b 3c4d 5e6f 7a8b").
pub fn escrow_fingerprint(box_pub: &[u8]) -> String {
    let h = crypto::sha256(&[b"rdpm-escrow-fp", box_pub]);
    h[..8].chunks(2).map(to_hex).collect::<Vec<_>>().join(" ")
}

/// Was der bisherige Notfallschlüssel beim Wechsel unterschreibt (`prev_sig`).
fn change_msg(box_pub: &[u8], sign_pub: &[u8]) -> Vec<u8> {
    crypto::sha256(&[b"rdpm-escrow", box_pub, sign_pub])
}

/// Was der einrichtende oder bestätigende Administrator unterschreibt (`admin_sig`); `prev_sig`
/// ist beim ersten Einrichten leer.
fn admin_msg(box_pub: &[u8], sign_pub: &[u8], prev_sig: &[u8]) -> Vec<u8> {
    crypto::sha256(&[b"rdpm-escrow-admin", box_pub, sign_pub, prev_sig])
}

/// Anzeige für Sicherheit > Notfallschlüssel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscrowInfo {
    pub fingerprint: String,
    /// `admin_sig` gilt (`trusted_escrow_box`); sonst "Neu bestätigen" anbieten
    pub confirmed: bool,
    /// Benutzername des Kontos, das unterschrieben hat, leer wenn entfernt oder unbekannt
    pub signer: String,
}

/// `meta.escrow`, gelesen. Was sich nicht lesen lässt (kein JSON, Schlüssel nicht 32 Byte), gilt
/// als nicht eingerichtet.
pub(super) struct Stored {
    pub(super) box_pub: Vec<u8>,
    pub(super) sign_pub: Vec<u8>,
    prev_sig: Vec<u8>,
    by: String,
    admin_sig: Vec<u8>,
}

pub(super) fn read_stored(conn: &Connection) -> Result<Option<Stored>, Fault> {
    let json: Option<String> = conn.query_row("SELECT value FROM meta WHERE key='escrow'", [], |r| r.get(0)).optional().map_err(sql_err)?;
    let Some(v) = json.and_then(|j| serde_json::from_str::<serde_json::Value>(&j).ok()) else { return Ok(None) };
    let hex = |k: &str| v[k].as_str().and_then(from_hex);
    let key = |k: &str| hex(k).filter(|b| b.len() == 32);
    let (Some(box_pub), Some(sign_pub)) = (key("box"), key("sign")) else { return Ok(None) };
    Ok(Some(Stored {
        box_pub,
        sign_pub,
        prev_sig: hex("prev_sig").unwrap_or_default(),
        by: v["by"].as_str().unwrap_or_default().to_string(),
        admin_sig: hex("admin_sig").unwrap_or_default(),
    }))
}

fn write_stored(tx: &Connection, s: &Stored) -> Result<(), Fault> {
    let json = serde_json::json!({
        "box": to_hex(&s.box_pub),
        "sign": to_hex(&s.sign_pub),
        "prev_sig": to_hex(&s.prev_sig),
        "by": s.by,
        "admin_sig": to_hex(&s.admin_sig),
    });
    tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('escrow', ?1)", params![json.to_string()]).map_err(sql_err)?;
    Ok(())
}

/// Gilt `admin_sig`? Unterschrieben mit einem Schlüssel aus der vertrauten Kette des Kontos `by`,
/// das nicht entfernt ist und dessen Administrator-Rolle signiert ist. Sonst könnte jeder, der nur
/// die Datei oder den Server beschreiben kann, einen eigenen Notfallschlüssel unterschieben.
fn is_trusted(conn: &Connection, key: &SecretKey, olds: &[SecretKey], s: &Stored) -> Result<bool, Fault> {
    let msg = admin_msg(&s.box_pub, &s.sign_pub, &s.prev_sig);
    let (trusted, _, _) = trusted_chain(conn)?;
    if !trusted.get(&s.by).is_some_and(|list| list.iter().any(|k| crypto::verify(k, &msg, &s.admin_sig))) {
        return Ok(false);
    }
    let account = conn
        .query_row(&format!("SELECT {ACCOUNT_COLS} FROM users WHERE id = ?1 AND removed = 0"), params![s.by], account_row)
        .optional()
        .map_err(sql_err)?;
    match account {
        Some(a) if a.role == Role::Admin => signed_state_matches(conn, key, olds, &a),
        _ => Ok(false),
    }
}

/// `check` in `folders.escrow`: daran erkennt der Besitzer, ob der hinterlegte Ring sein
/// aktueller ist, ohne die Box öffnen zu können.
fn escrow_check(folder_id: &str, ring: &[SecretKey]) -> Vec<u8> {
    crypto::sha256(&[b"rdpm-escrow-check", folder_id.as_bytes(), &ring_bytes(ring)])
}

/// Ist `blob` (`folders.escrow`) für den Notfallschlüssel `box_pub` und den Ring mit `check`
/// hinterlegt?
fn is_current(blob: &[u8], box_pub: &[u8], check: &[u8]) -> bool {
    blob.len() > 64 && blob[..32] == *box_pub && blob[32..64] == *check
}

fn stored_escrow(conn: &Connection, folder_id: &str) -> Option<Vec<u8>> {
    // Fehlt die Spalte noch (Datei von vor Schritt 8), ist nichts hinterlegt
    conn.query_row("SELECT escrow FROM folders WHERE id = ?1", [folder_id], |r| r.get(0)).ok().flatten()
}

fn need_old_file() -> Fault {
    t(
        "Es gibt schon einen Notfallschlüssel. Zum Wechseln wird die bisherige Notfalldatei gebraucht.",
        "There already is an emergency key. Changing it needs the previous emergency key file.",
    )
    .into()
}

fn old_file_mismatch() -> Fault {
    t("Die bisherige Notfalldatei passt nicht zu dieser Datenbank.", "The previous emergency key file does not match this database.").into()
}

fn same_key() -> Fault {
    t("Das ist derselbe Notfallschlüssel.", "That is the same emergency key.").into()
}

pub(super) fn file_mismatch() -> String {
    t("Diese Notfalldatei passt nicht zu dieser Datenbank.", "This emergency key file does not match this database.").into()
}

pub(super) fn not_set_up() -> String {
    t("Es ist kein Notfallschlüssel eingerichtet.", "No emergency key is set up.").into()
}

fn only_deactivated() -> Fault {
    t("Den persönlichen Bereich übernimmt man nur von gesperrten Konten.", "Personal areas are only taken over from blocked accounts.").into()
}

fn no_area() -> Fault {
    t("Dieses Konto hat keinen persönlichen Bereich.", "This account has no personal area.").into()
}

fn area_mismatch() -> Fault {
    t("Diese Notfalldatei passt nicht zu diesem Bereich.", "This emergency key file does not match this area.").into()
}

fn not_escrowed(name: &str) -> Fault {
    tf(
        "Für den Bereich von {} ist kein Notfallzugriff hinterlegt: die Person hat sich nach dem Einrichten des Notfallschlüssels nicht mehr angemeldet.",
        "No emergency access is stored for the area of {}: the person has not signed in since the emergency key was set up.",
        &[name],
    ).into()
}

fn stale(name: &str) -> Fault {
    tf(
        "Der Notfallzugriff für den Bereich von {} ist veraltet, übernommen wird nichts.",
        "The emergency access for the area of {} is out of date, nothing is taken over.",
        &[name],
    ).into()
}

/// Ein Bereich, der sich übernehmen lässt (`takeover_check`): Besitzer, Ordner-ID wie
/// gespeichert, Ring aus `folders.escrow`, Ordnerdaten und deren Version.
struct Takeover {
    owner: Account,
    folder_id: String,
    ring: Vec<SecretKey>,
    folder: Folder,
    version: i64,
}

impl DbFile {
    /// Eingerichteter Notfallschlüssel; `None`, wenn keiner eingerichtet ist (oder `meta.escrow`
    /// sich nicht lesen lässt).
    pub fn escrow_info(&self) -> Option<EscrowInfo> {
        let s = read_stored(self.conn()).ok().flatten()?;
        let confirmed = is_trusted(self.conn(), &self.key(), &self.old_keys(), &s).unwrap_or(false);
        // Ein entferntes Konto heißt nur noch "entfernt-…" (`remove_user`): dann leer wie ein unbekanntes
        let signer: String = self
            .conn()
            .query_row("SELECT username FROM users WHERE id = ?1 AND removed = 0", params![s.by], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
            .unwrap_or_default();
        Some(EscrowInfo { fingerprint: escrow_fingerprint(&s.box_pub), confirmed, signer })
    }

    /// Öffentlicher Notfallschlüssel (X25519), nur wenn `admin_sig` gilt (`is_trusted`). Nur
    /// dafür wird hinterlegt.
    pub(super) fn trusted_escrow_box(&self) -> Option<Vec<u8>> {
        let s = read_stored(self.conn()).ok().flatten()?;
        is_trusted(self.conn(), &self.key(), &self.old_keys(), &s).ok()?.then_some(s.box_pub)
    }

    /// Richtet den Notfallschlüssel aus `new_file` ein oder wechselt ihn (nur Administratoren). Zum
    /// Wechseln muss `old_file` der bisherige sein: sonst könnte ein Administrator einen eigenen
    /// Schlüssel eintragen und künftig alle persönlichen Bereiche mitlesen. Ein gültiger
    /// Superadmin-Eintrag wird im selben Schreibvorgang mit dem neuen Signierschlüssel neu
    /// unterschrieben (`resign_superadmin_in`). Die Notfalldatei schreibt die Oberfläche.
    pub fn set_escrow(&self, new_file: &[u8], old_file: Option<&[u8]>) -> Result<(), Fault> {
        self.require_admin()?;
        let new = parse_escrow_file(new_file)?;
        let old = old_file.map(parse_escrow_file).transpose()?;
        let signer = self.signer();
        let me = self.me();
        self.write(|tx, ctx| {
            add_late_columns(tx)?;
            // Unter der Schreibsperre gelesen: ein anderer Administrator kann inzwischen eingerichtet haben
            let current = read_stored(tx)?;
            let prev_sig = match &current {
                None => Vec::new(),
                Some(cur) => {
                    let old = old.as_ref().ok_or_else(need_old_file)?;
                    // Beide Schlüssel wie bei `confirm_escrow`: ein fremder Signierschlüssel gäbe eine
                    // `prev_sig`, die der Server ablehnt
                    if old.box_pub() != cur.box_pub || old.sign_pub() != cur.sign_pub {
                        return Err(old_file_mismatch());
                    }
                    if old.box_pub() == new.box_pub() {
                        return Err(same_key());
                    }
                    crypto::sign(&old.sign, &change_msg(&new.box_pub(), &new.sign_pub()))
                }
            };
            let (box_pub, sign_pub) = (new.box_pub(), new.sign_pub());
            let admin_sig = crypto::sign(&signer, &admin_msg(&box_pub, &sign_pub, &prev_sig));
            let fp = escrow_fingerprint(&box_pub);
            // Vor dem Schreiben: der Superadmin-Eintrag wird nur neu unterschrieben, wenn er mit dem
            // bisherigen Signierschlüssel gilt
            self.resign_superadmin_in(tx, &new.sign)?;
            write_stored(tx, &Stored { box_pub, sign_pub, prev_sig, by: me.id.clone(), admin_sig })?;
            self.escrow_own_in(tx)?;
            let action = if current.is_some() { "Notfallschlüssel gewechselt" } else { "Notfallschlüssel eingerichtet" };
            ctx.audit(tx, action, "Datenbank", "", &format!("Fingerabdruck {fp}"))
        })
    }

    /// Unterschreibt den eingerichteten Notfallschlüssel neu (nur Administratoren), etwa wenn der
    /// bisherige Unterzeichner entfernt oder herabgestuft wurde. `box`, `sign` und `prev_sig`
    /// bleiben. Gebraucht wird die aktuelle Notfalldatei, beide Schlüssel müssen zum Eintrag
    /// passen: sonst machte ein Klick einen an der Datei vorbei eingetragenen Schlüssel
    /// vertrauenswürdig, und jeder hinterlegte seinen Bereich dafür.
    pub fn confirm_escrow(&self, current_file: &[u8]) -> Result<(), Fault> {
        self.require_admin()?;
        let current = parse_escrow_file(current_file)?;
        let signer = self.signer();
        let me = self.me();
        self.write(|tx, ctx| {
            add_late_columns(tx)?;
            let mut s = read_stored(tx)?.ok_or_else(not_set_up)?;
            if current.box_pub() != s.box_pub || current.sign_pub() != s.sign_pub {
                return Err(file_mismatch().into());
            }
            s.admin_sig = crypto::sign(&signer, &admin_msg(&s.box_pub, &s.sign_pub, &s.prev_sig));
            s.by = me.id.clone();
            write_stored(tx, &s)?;
            self.escrow_own_in(tx)?;
            ctx.audit(tx, "Notfallschlüssel bestätigt", "Datenbank", "", &format!("Fingerabdruck {}", escrow_fingerprint(&s.box_pub)))
        })
    }

    /// Hinterlegt den Ring `ring` des eigenen Bereichs `folder_id` in `tx` für den vertrauten
    /// Notfallschlüssel (`folders.escrow`); ohne einen solchen nichts. Gerufen im selben
    /// Schreibvorgang wie jede Änderung des Rings. Ist schon für ihn und diesen Ring hinterlegt,
    /// bleibt es, wie es ist.
    pub(super) fn escrow_in(&self, tx: &Connection, folder_id: &str, ring: &[SecretKey]) -> Result<(), Fault> {
        let Some(box_pub) = self.trusted_escrow_box() else { return Ok(()) };
        let check = escrow_check(folder_id, ring);
        if stored_escrow(tx, folder_id).is_some_and(|b| is_current(&b, &box_pub, &check)) {
            return Ok(());
        }
        add_late_columns(tx)?;
        let sealed = crypto::box_seal(&box_pub, &ring_bytes(ring), format!("rdpm-escrow:{folder_id}").as_bytes())?;
        let blob = [box_pub, check, sealed].concat();
        tx.execute("UPDATE folders SET escrow = ?1 WHERE id = ?2", params![blob, folder_id]).map_err(sql_err)?;
        Ok(())
    }

    /// Hinterlegt alle eigenen offenen Bereiche in `tx` (nach Einrichten, Wechseln, Neu
    /// bestätigen). Ohne `own_key` nicht: der Server nähme die Änderung am Bereich nicht an.
    fn escrow_own_in(&self, tx: &Connection) -> Result<(), Fault> {
        let me = self.me().id;
        if !own_key_in(tx, &me)? {
            return Ok(());
        }
        let areas = self.rings_for_write()?.area_rings(&me);
        for (id, ring) in areas {
            self.escrow_in(tx, &id, &ring)?;
        }
        Ok(())
    }

    /// Notfallschlüssel und die eigenen offenen Bereiche (mit Ring, laut `r`), deren Hinterlegung
    /// fehlt oder veraltet ist. `None`, wenn nichts fällig ist: kein vertrauter Notfallschlüssel,
    /// kein offener Bereich (ein gesperrter wird nie hinterlegt), alles aktuell oder kein `own_key`.
    fn escrow_due(&self, r: &Rings) -> Option<(Vec<u8>, Vec<(String, Vec<SecretKey>)>)> {
        let me = self.me().id;
        let areas = r.area_rings(&me);
        if areas.is_empty() || !own_key_in(self.conn(), &me).unwrap_or(false) {
            return None;
        }
        let box_pub = self.trusted_escrow_box()?;
        let due: Vec<_> = areas
            .into_iter()
            .filter(|(id, ring)| !stored_escrow(self.conn(), id).is_some_and(|b| is_current(&b, &box_pub, &escrow_check(id, ring))))
            .collect();
        (!due.is_empty()).then_some((box_pub, due))
    }

    /// Ist der eigene offene Bereich für den vertrauten Notfallschlüssel noch nicht (oder mit einem
    /// älteren Ring oder Schlüssel) hinterlegt?
    pub fn escrow_pending(&self) -> bool {
        self.escrow_due(&self.rings()).is_some()
    }

    /// Wovon das Nachholen abhängt: Notfallschlüssel, dazu je fälligem Bereich ID und `check`.
    /// Bleibt das nach einer Ablehnung des Servers gleich, scheitert ein neuer Versuch wieder
    /// (`RemoteStore::catch_up_escrow_once`). Leer, wenn nichts fällig ist.
    pub fn escrow_state(&self) -> Vec<u8> {
        let Some((box_pub, due)) = self.escrow_due(&self.rings()) else { return Vec::new() };
        let mut out = box_pub;
        for (id, ring) in due {
            out.extend(id.as_bytes());
            out.extend(escrow_check(&id, &ring));
        }
        out
    }

    /// Holt das Hinterlegen des eigenen Bereichs nach (nach der Anmeldung oder einem übernommenen
    /// Stand), Protokoll "Notfallzugriff hinterlegt". Ist nichts fällig (`escrow_pending`), wird
    /// nichts geschrieben: `Ok(false)`.
    pub fn catch_up_escrow(&self) -> Result<bool, Fault> {
        if !self.escrow_pending() {
            return Ok(false);
        }
        self.write(|tx, ctx| {
            // Unter der Schreibsperre noch einmal: ein anderer PC desselben Kontos kann es schon
            // nachgeholt haben
            let Some((box_pub, due)) = self.escrow_due(&*self.rings_for_write()?) else { return Ok(false) };
            let fp = escrow_fingerprint(&box_pub);
            for (id, ring) in &due {
                self.escrow_in(tx, id, ring)?;
                let label = format!("{id}#{}", ring.len() - 1);
                ctx.audit_in(tx, ring.last().expect("Ring"), Some(&label), "Notfallzugriff hinterlegt", "Ordner", id, &format!("Fingerabdruck {fp}"))?;
            }
            Ok(true)
        })
    }

    /// Benutzernamen gesperrter, nicht entfernter Konten, deren Bereich für den eingerichteten
    /// Notfallschlüssel hinterlegt ist. Wer ihn wechselt, braucht für deren Übernahme weiter die
    /// bisherige Datei (sie melden sich nicht mehr an, ihr Bereich wird nie neu hinterlegt).
    /// Lesefehler: leer.
    pub fn escrow_waiting(&self) -> Vec<String> {
        let Some(s) = read_stored(self.conn()).ok().flatten() else { return Vec::new() };
        // Fehlt die Spalte noch (Datei von vor Schritt 8), ist nichts hinterlegt
        let Ok(mut st) = self.conn().prepare(
            "SELECT u.username, f.escrow FROM folders f JOIN users u ON u.id = f.owner
             WHERE u.active = 0 AND u.removed = 0 ORDER BY u.username COLLATE NOCASE",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<Vec<u8>>>(1)?))) else { return Vec::new() };
        let mut out: Vec<String> = rows
            .filter_map(Result::ok)
            .filter(|(_, b)| b.as_ref().is_some_and(|b| b.len() > 64 && b[..32] == s.box_pub[..]))
            .map(|(n, _)| n)
            .collect();
        out.dedup();
        out
    }

    /// Prüft in `conn`, ob sich der Bereich des Kontos `user_id` mit der Notfalldatei `esc`
    /// übernehmen lässt, ganz oder gar nicht: Konto gesperrt, Notfallschlüssel eingerichtet,
    /// Bereich für den Schlüssel der Datei hinterlegt (das kann nach einem Wechsel der bisherige
    /// sein) und der hinterlegte Ring öffnet die Ordnerdaten und jede Zeile im Bereich. Dazu
    /// braucht das eigene Konto einen signierten Box-Schlüssel, sonst bekäme es den neuen Ring
    /// nicht. Schreibt nichts.
    fn takeover_check(&self, conn: &Connection, user_id: &str, esc: &EscrowSecret) -> Result<Takeover, Fault> {
        let owner = conn
            .query_row(&format!("SELECT {ACCOUNT_COLS} FROM users WHERE id = ?1 AND removed = 0"), params![user_id], account_row)
            .optional()
            .map_err(sql_err)?
            .ok_or_else(not_found)?;
        if owner.state != AccountState::Blocked {
            return Err(only_deactivated());
        }
        let current = read_stored(conn)?.ok_or_else(not_set_up)?;
        let folder_id: String = conn
            .query_row("SELECT id FROM folders WHERE owner = ?1 ORDER BY rowid DESC LIMIT 1", params![user_id], |r| r.get(0))
            .optional()
            .map_err(sql_err)?
            .ok_or_else(no_area)?;
        let name = owner.username.clone();
        let Some(blob) = stored_escrow(conn, &folder_id).filter(|b| b.len() > 64) else {
            return Err(if esc.box_pub() == current.box_pub { not_escrowed(&name) } else { area_mismatch() });
        };
        if blob[..32] != esc.box_pub()[..] {
            return Err(area_mismatch());
        }
        let ring = crypto::box_open(&esc.boxkey, &blob[64..], format!("rdpm-escrow:{folder_id}").as_bytes()).map(|b| ring_from(&b)).map_err(|_| stale(&name))?;
        let Some(key) = ring.last().cloned() else { return Err(stale(&name)) };
        if blob[32..64] != escrow_check(&folder_id, &ring)[..] {
            return Err(stale(&name));
        }
        let (data, version): (Vec<u8>, i64) =
            conn.query_row("SELECT data, version FROM folders WHERE id = ?1", params![folder_id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(sql_err)?;
        let folder: Folder = crypto::open(&key, &data, format!("folder:{folder_id}").as_bytes())
            .ok()
            .and_then(|plain| serde_json::from_slice(&plain).ok())
            .ok_or_else(|| stale(&name))?;
        if !ScopeRows::of(conn, &*self.rings_for_write()?, &folder_id)?.opens_with(conn, &key)? {
            return Err(stale(&name));
        }
        let my_pub = self.boxkey().map(|k| crypto::box_public(&k)).ok_or_else(no_box_key)?;
        if self.box_pubs_checked()?.get(&self.me().id).cloned().flatten().as_deref() != Some(my_pub.as_slice()) {
            return Err(no_box_key().into());
        }
        Ok(Takeover { owner, folder_id, ring, folder, version })
    }

    /// Übernimmt den persönlichen Bereich des gesperrten Kontos `user_id` mit der Notfalldatei
    /// `escrow_file` (nur Administratoren), in einem Schreibvorgang: der Ordner bleibt direkt unter
    /// der Wurzel, heißt "Übernommen: {Anzeigename} ({Datum})", die Vererbung endet an ihm
    /// (`taken_over`). Er wird ein geschützter Team-Ordner ohne Besitzer, Wiederherstellung und
    /// Hinterlegung, mit neuem Schlüssel für ihn und alles darin (die Person kennt den alten), und
    /// alle aktiven Administratoren mit signiertem Box-Schlüssel dürfen darin ändern. Liefert die
    /// Ordner-ID.
    pub fn takeover_personal_area(&self, user_id: &str, escrow_file: &[u8]) -> Result<String, Fault> {
        self.require_admin()?;
        let esc = parse_escrow_file(escrow_file)?;
        // Vorab ohne Sperre, damit ein abgewiesener Versuch nichts schreibt
        self.takeover_check(self.conn(), user_id, &esc)?;
        let me = self.me();
        self.write(|tx, ctx| {
            add_late_columns(tx)?;
            let Takeover { owner, folder_id: id, mut ring, mut folder, version } = self.takeover_check(tx, user_id, &esc)?;
            let from = ring.last().cloned().expect("Ring");
            ring.push(SecretKey::random());
            let to = ring.last().cloned().expect("Ring");
            let pubs = self.box_pubs_checked()?;
            let mut grants = Vec::new();
            for u in self.users_checked()?.iter().filter(|u| u.role == Role::Admin && u.state != AccountState::Blocked) {
                if let Some(pk) = pubs.get(&u.id).cloned().flatten() {
                    grants.push((u.id.clone(), wrap_ring(&pk, &id, &u.id, &ring)?));
                }
            }
            let rows = ScopeRows::of(tx, &*self.rings_for_write()?, &id)?;
            rows.reseal(tx, &from, &to)?;
            let date = chrono::Local::now().format(crate::i18n::date_format()).to_string();
            folder.name = tf("Übernommen: {} ({})", "Taken over: {} ({})", &[&owner.display_name, &date]);
            folder.description = tf(
                "Persönlicher Bereich von {} ({}), am {} mit dem Notfallschlüssel übernommen.",
                "Personal area of {} ({}), taken over on {} with the emergency key.",
                &[&owner.display_name, &owner.username, &date],
            );
            folder.taken_over = true;
            let sealed = crypto::seal(&to, &folder_data(&folder), format!("folder:{id}").as_bytes());
            let now = now_string();
            tx.execute(
                "UPDATE folders SET data = ?1, version = ?2, owner = NULL, recovery = NULL, recovery_code = NULL, escrow = NULL, restricted = 1,
                                    modified_at = ?3, modified_by = ?4 WHERE id = ?5",
                params![sealed, version + 1, now, me.username, id],
            )
            .map_err(sql_err)?;
            tx.execute("DELETE FROM group_access WHERE folder_id = ?1 COLLATE NOCASE", params![id]).map_err(sql_err)?;
            for (uid, wrapped) in &grants {
                tx.execute(
                    "INSERT INTO group_access (folder_id, user_id, wrapped, can_edit, granted_by, granted_at) VALUES (?1, ?2, ?3, 1, ?4, ?5)",
                    params![id, uid, wrapped, me.id, now],
                )
                .map_err(sql_err)?;
            }
            ctx.audit(tx, "Persönlichen Bereich übernommen", "Ordner", &id, &format!("von {}, mit dem Notfallschlüssel", owner.username))?;
            Ok(id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbfile::crypto;
    use crate::dbfile::file::{Required, Role};
    use crate::dbfile::personal::PersonalState;
    use crate::dbfile::rings::tests::{login, one_of, org, Org, START};
    use crate::dbfile::store::FileStore;
    use crate::store::FileOps;

    const NOT_FILE: [&str; 2] = ["Das ist keine Notfalldatei für Remoteject.", "This is not an emergency key file for Remoteject."];

    fn db(o: &Org) -> rusqlite::Connection {
        rusqlite::Connection::open(&o.path).unwrap()
    }

    /// Klartext des neuesten Protokolleintrags `action` (mit dem Datenbankschlüssel des Administrators).
    fn audit_detail(o: &Org, action: &str) -> Option<String> {
        let (seq, sealed): (i64, Vec<u8>) = db(o)
            .query_row("SELECT seq, details FROM audit WHERE action=?1 ORDER BY seq DESC LIMIT 1", [action], |r| Ok((r.get(0)?, r.get(1)?)))
            .ok()?;
        let plain = crypto::open(&o.admin.db().key(), &sealed, format!("audit:{seq}").as_bytes()).ok()?;
        Some(String::from_utf8_lossy(&plain).into_owned())
    }

    fn fp_of(file: &[u8]) -> String {
        escrow_fingerprint(&parse_escrow_file(file).ok().expect("Notfalldatei").box_pub())
    }

    #[test]
    fn file_roundtrip() {
        let f = new_escrow_file();
        assert!(String::from_utf8(f.clone()).unwrap().starts_with("RDPM-NOTFALLSCHLUESSEL 1"));
        let s = parse_escrow_file(&f).ok().expect("eigene Datei abgelehnt");
        assert_eq!(s.box_pub().len(), 32);
        assert_eq!(s.sign_pub().len(), 32);
        // Zwei Dateien, zwei Schlüssel
        let t = parse_escrow_file(&new_escrow_file()).ok().unwrap();
        assert_ne!(s.box_pub(), t.box_pub());
        assert!(one_of(NOT_FILE, parse_escrow_file(b"x").err()));
        // Kopfzeile stimmt, Schlüssel kaputt
        assert!(one_of(NOT_FILE, parse_escrow_file(b"RDPM-NOTFALLSCHLUESSEL 1\nzz\n").err()));
        // Mit Windows-Zeilenenden gelesen
        let crlf = String::from_utf8(f).unwrap().replace('\n', "\r\n");
        assert_eq!(parse_escrow_file(crlf.as_bytes()).ok().unwrap().box_pub(), s.box_pub());
    }

    #[test]
    fn fingerprint_format() {
        let fp = escrow_fingerprint(&[7u8; 32]);
        assert_eq!(fp.len(), 19);
        let groups: Vec<&str> = fp.split(' ').collect();
        assert_eq!(groups.len(), 4);
        assert!(groups.iter().all(|g| g.len() == 4 && g.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))), "{fp}");
        assert_ne!(escrow_fingerprint(&[8u8; 32]), fp);
    }

    #[test]
    fn set_and_change() {
        let o = org(&[]);
        let f = o.admin.db();
        assert!(f.escrow_info().is_none());
        let (a, b) = (new_escrow_file(), new_escrow_file());
        f.set_escrow(&a, None).unwrap();
        let info = f.escrow_info().expect("eingerichtet");
        assert_eq!(info, EscrowInfo { fingerprint: fp_of(&a), confirmed: true, signer: "admin".into() });
        // Ohne die bisherige Datei kein Wechsel
        let err = f.set_escrow(&b, None).unwrap_err();
        assert!(err.contains("bisherige Notfalldatei") || err.contains("previous emergency key file"), "{err}");
        // Falsche bisherige Datei
        assert!(f.set_escrow(&b, Some(&b)).is_err());
        // Dieselbe wieder
        assert!(f.set_escrow(&a, Some(&a)).is_err());
        assert_eq!(f.escrow_info().unwrap().fingerprint, fp_of(&a));
        f.set_escrow(&b, Some(&a)).unwrap();
        let info = f.escrow_info().unwrap();
        assert_eq!((info.fingerprint.as_str(), info.confirmed), (fp_of(&b).as_str(), true));
        // prev_sig: der bisherige Notfallschlüssel hat den neuen unterschrieben
        let json: String = db(&o).query_row("SELECT value FROM meta WHERE key='escrow'", [], |r| r.get(0)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let (sa, sb) = (parse_escrow_file(&a).ok().unwrap(), parse_escrow_file(&b).ok().unwrap());
        let prev = from_hex(v["prev_sig"].as_str().unwrap()).unwrap();
        assert!(crypto::verify(&sa.sign_pub(), &change_msg(&sb.box_pub(), &sb.sign_pub()), &prev));
        assert_eq!(v["by"].as_str(), Some(o.id("admin").as_str()));
        assert_eq!(audit_detail(&o, "Notfallschlüssel eingerichtet").unwrap(), format!("Fingerabdruck {}", fp_of(&a)));
        assert_eq!(audit_detail(&o, "Notfallschlüssel gewechselt").unwrap(), format!("Fingerabdruck {}", fp_of(&b)));
        f.verify_audit().unwrap();
    }

    #[test]
    fn only_admin_sets() {
        let o = org(&[("ed", Role::Editor)]);
        let ed = o.open("ed");
        let head = o.admin.db().audit_head();
        assert!(ed.db().set_escrow(&new_escrow_file(), None).is_err());
        assert!(ed.db().confirm_escrow(&new_escrow_file()).is_err());
        assert_eq!(o.admin.db().audit_head(), head);
        assert!(o.admin.db().escrow_info().is_none());
    }

    /// `meta.escrow` an der Datei vorbei eingetragen.
    fn plant(o: &Org, by: &str, admin_sig: &[u8], s: &EscrowSecret) {
        let json = serde_json::json!({
            "box": to_hex(&s.box_pub()), "sign": to_hex(&s.sign_pub()), "prev_sig": "", "by": by, "admin_sig": to_hex(admin_sig),
        });
        db(o).execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('escrow', ?1)", [json.to_string()]).unwrap();
    }

    #[test]
    fn planted_escrow_is_not_trusted() {
        let o = org(&[("ed", Role::Editor)]);
        let f = o.admin.db();
        let ed = o.open("ed");
        let s = parse_escrow_file(&new_escrow_file()).ok().unwrap();
        let msg = admin_msg(&s.box_pub(), &s.sign_pub(), &[]);
        let ed_sig = crypto::sign(&ed.db().signer(), &msg);
        // (a) vom Bearbeiter unterschrieben, unter seinem oder dem Namen des Administrators
        for by in [o.id("ed"), o.id("admin")] {
            plant(&o, &by, &ed_sig, &s);
            assert!(f.trusted_escrow_box().is_none(), "{by}");
            let info = f.escrow_info().expect("Eintrag sichtbar");
            assert!(!info.confirmed);
            assert_eq!(info.fingerprint, escrow_fingerprint(&s.box_pub()));
        }
        // (b) Zufallsbytes
        plant(&o, &o.id("admin"), &crypto::random_bytes(64), &s);
        assert!(f.trusted_escrow_box().is_none());
        assert!(!f.escrow_info().unwrap().confirmed);
        // Echte Unterschrift des Administrators, aber anderer Schlüssel im Eintrag
        let other = parse_escrow_file(&new_escrow_file()).ok().unwrap();
        plant(&o, &o.id("admin"), &crypto::sign(&f.signer(), &msg), &other);
        assert!(f.trusted_escrow_box().is_none());
        // (c) vom Administrator gesetzt
        db(&o).execute("DELETE FROM meta WHERE key='escrow'", []).unwrap();
        let file = new_escrow_file();
        f.set_escrow(&file, None).unwrap();
        assert_eq!(f.trusted_escrow_box(), Some(parse_escrow_file(&file).ok().unwrap().box_pub()));
        // Auch der Bearbeiter vertraut ihm
        assert!(ed.db().trusted_escrow_box().is_some());
        assert!(ed.db().escrow_info().unwrap().confirmed);
    }

    #[test]
    fn confirm_after_signer_demoted() {
        let o = org(&[("adm2", Role::Admin)]);
        let f = o.admin.db();
        let adm2 = o.open("adm2");
        let file = new_escrow_file();
        adm2.db().set_escrow(&file, None).unwrap();
        let info = f.escrow_info().unwrap();
        assert_eq!((info.confirmed, info.signer.as_str()), (true, "adm2"));
        f.update_user(&o.id("adm2"), "adm2", Role::Editor, AccountState::Active, Required::default()).unwrap();
        let info = f.escrow_info().unwrap();
        assert_eq!((info.confirmed, info.signer.as_str()), (false, "adm2"));
        assert!(f.trusted_escrow_box().is_none());
        let keys = |o: &Org| {
            let json: String = db(o).query_row("SELECT value FROM meta WHERE key='escrow'", [], |r| r.get(0)).unwrap();
            let v: serde_json::Value = serde_json::from_str(&json).unwrap();
            (v["box"].clone(), v["sign"].clone(), v["prev_sig"].clone(), v["by"].clone())
        };
        let before = keys(&o);
        f.confirm_escrow(&file).unwrap();
        let now = keys(&o);
        assert_eq!((&now.0, &now.1, &now.2), (&before.0, &before.1, &before.2));
        assert_eq!(now.3.as_str(), Some(o.id("admin").as_str()));
        let after = f.escrow_info().unwrap();
        assert_eq!(after, EscrowInfo { fingerprint: info.fingerprint.clone(), confirmed: true, signer: "admin".into() });
        assert_eq!(audit_detail(&o, "Notfallschlüssel bestätigt").unwrap(), format!("Fingerabdruck {}", info.fingerprint));
        // Ohne Notfallschlüssel gibt es nichts zu bestätigen
        let p = org(&[]);
        let head = p.admin.db().audit_head();
        assert!(p.admin.db().confirm_escrow(&new_escrow_file()).is_err());
        assert_eq!(p.admin.db().audit_head(), head);
    }

    const FILE_MISMATCH: [&str; 2] = ["Diese Notfalldatei passt nicht zu dieser Datenbank.", "This emergency key file does not match this database."];

    /// Entfernt heißt das Konto "entfernt-…": angezeigt wird es dann nicht als Unterzeichner.
    #[test]
    fn signer_removed() {
        let o = org(&[("adm2", Role::Admin)]);
        let f = o.admin.db();
        o.open("adm2").db().set_escrow(&new_escrow_file(), None).unwrap();
        let id = o.id("adm2");
        f.update_user(&id, "adm2", Role::Admin, AccountState::Blocked, Required::default()).unwrap();
        f.remove_user(&id, false).unwrap();
        let info = f.escrow_info().unwrap();
        assert_eq!((info.confirmed, info.signer.as_str()), (false, ""));
        assert!(f.trusted_escrow_box().is_none());
    }

    /// Wechseln mit einer bisherigen Datei, deren Box-Schlüssel passt, der Signierschlüssel aber
    /// nicht: abgelehnt, nichts geschrieben.
    #[test]
    fn change_needs_old_sign_key() {
        const OLD_MISMATCH: [&str; 2] =
            ["Die bisherige Notfalldatei passt nicht zu dieser Datenbank.", "The previous emergency key file does not match this database."];
        let o = org(&[]);
        let f = o.admin.db();
        let a = new_escrow_file();
        f.set_escrow(&a, None).unwrap();
        let text = String::from_utf8(a.clone()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let other_sign = to_hex(&crypto::new_signing_key().to_bytes());
        let mixed = format!("{}\n{}\n{}\n{}\n", lines[0], lines[1], other_sign, lines[3]);
        assert_eq!(parse_escrow_file(mixed.as_bytes()).ok().unwrap().box_pub(), parse_escrow_file(&a).ok().unwrap().box_pub());
        let json = |o: &Org| -> String { db(o).query_row("SELECT value FROM meta WHERE key='escrow'", [], |r| r.get(0)).unwrap() };
        let (head, before) = (f.audit_head(), json(&o));
        assert!(one_of(OLD_MISMATCH, f.set_escrow(&new_escrow_file(), Some(mixed.as_bytes())).err()));
        assert_eq!((f.audit_head(), json(&o)), (head, before));
        // Mit der richtigen Datei geht es
        f.set_escrow(&new_escrow_file(), Some(&a)).unwrap();
    }

    /// Neu bestätigen geht nur mit der Notfalldatei, deren beide Schlüssel eingetragen sind: sonst
    /// machte ein Klick einen untergeschobenen Eintrag vertrauenswürdig.
    #[test]
    fn confirm_needs_matching_file() {
        let o = org(&[]);
        let f = o.admin.db();
        let planted = new_escrow_file();
        plant(&o, &o.id("admin"), &crypto::random_bytes(64), &parse_escrow_file(&planted).ok().unwrap());
        let head = f.audit_head();
        assert!(one_of(FILE_MISMATCH, f.confirm_escrow(&new_escrow_file()).err()));
        assert!(one_of(NOT_FILE, f.confirm_escrow(b"x").err()));
        assert_eq!(f.audit_head(), head);
        assert!(!f.escrow_info().unwrap().confirmed);
        assert!(f.trusted_escrow_box().is_none());
        // Vom Administrator eingerichtet: mit der richtigen Datei geht es
        db(&o).execute("DELETE FROM meta WHERE key='escrow'", []).unwrap();
        let file = new_escrow_file();
        f.set_escrow(&file, None).unwrap();
        f.confirm_escrow(&file).unwrap();
        assert!(f.escrow_info().unwrap().confirmed);
        // Richtiger Box-Schlüssel, anderer Ed25519-Schlüssel: abgelehnt
        let text = String::from_utf8(file).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let other_sign = to_hex(&crypto::new_signing_key().to_bytes());
        let mixed = format!("{}\n{}\n{}\n{}\n", lines[0], lines[1], other_sign, lines[3]);
        assert_eq!(parse_escrow_file(mixed.as_bytes()).ok().unwrap().box_pub(), parse_escrow_file(text.as_bytes()).ok().unwrap().box_pub());
        let head = f.audit_head();
        assert!(one_of(FILE_MISMATCH, f.confirm_escrow(mixed.as_bytes()).err()));
        assert_eq!(f.audit_head(), head);
    }

    // ---- Hinterlegen und Nachholen ------------------------------------------------------------

    /// Konto `name` mit eigenem Kennwort (Pflichtwechsel erledigt), angemeldet.
    fn own(o: &Org, name: &str) -> FileStore {
        let s = o.open(name);
        s.db().change_own_password(&login(START), &format!("{name}-kennwort-1")).unwrap();
        s
    }

    /// ID und aktueller Ring des eigenen offenen Bereichs.
    fn area_ring(s: &FileStore) -> (String, Vec<SecretKey>) {
        let id = s.personal_area().expect("Bereich offen");
        let ring = s.db().rings().ring(&id).expect("Ring");
        (id, ring)
    }

    fn blob(o: &Org, id: &str) -> Option<Vec<u8>> {
        db(o).query_row("SELECT escrow FROM folders WHERE id = ?1", [id], |r| r.get(0)).unwrap()
    }

    /// Ist der Bereich `id` mit dem Ring `ring` für die Notfalldatei `file` hinterlegt? Präfix ist
    /// deren Box-Schlüssel, `check` passt zum Ring, und die Box öffnet mit ihr zu genau diesem Ring.
    fn escrowed_for(o: &Org, id: &str, ring: &[SecretKey], file: &[u8]) -> bool {
        let s = parse_escrow_file(file).ok().expect("Notfalldatei");
        let Some(b) = blob(o, id) else { return false };
        let check = crypto::sha256(&[b"rdpm-escrow-check", id.as_bytes(), &ring_bytes(ring)]);
        b.len() > 64
            && b[..32] == s.box_pub()[..]
            && b[32..64] == check[..]
            && crypto::box_open(&s.boxkey, &b[64..], format!("rdpm-escrow:{id}").as_bytes()).ok() == Some(ring_bytes(ring))
    }

    fn audit_count(o: &Org, action: &str, id: &str) -> i64 {
        db(o).query_row("SELECT COUNT(*) FROM audit WHERE action = ?1 AND object_id = ?2", [action, id], |r| r.get(0)).unwrap()
    }

    #[test]
    fn create_escrows_when_set() {
        let o = org(&[("ed", Role::Editor)]);
        let file = new_escrow_file();
        o.admin.db().set_escrow(&file, None).unwrap();
        let ed = own(&o, "ed");
        ed.create_personal_area().unwrap();
        let (id, ring) = area_ring(&ed);
        assert!(escrowed_for(&o, &id, &ring, &file));
        assert!(!ed.db().escrow_pending());
        // Die Box öffnet nur mit der eigenen Ordner-ID
        let b = blob(&o, &id).unwrap();
        let s = parse_escrow_file(&file).ok().unwrap();
        assert!(crypto::box_open(&s.boxkey, &b[64..], b"rdpm-escrow:anderer-ordner").is_err());
        ed.verify_audit().unwrap();
    }

    /// Einrichten, Wechseln und Neu bestätigen hinterlegen den eigenen Bereich des
    /// Administrators gleich mit, Bereiche anderer nicht.
    #[test]
    fn set_and_confirm_escrow_own_area() {
        let o = org(&[("adm2", Role::Admin), ("ed", Role::Editor)]);
        let f = o.admin.db();
        let ed = own(&o, "ed");
        ed.create_personal_area().unwrap();
        let (ed_id, _) = area_ring(&ed);
        o.admin.create_personal_area().unwrap();
        let (id, ring) = area_ring(&o.admin);
        let (a, b) = (new_escrow_file(), new_escrow_file());
        f.set_escrow(&a, None).unwrap();
        assert!(escrowed_for(&o, &id, &ring, &a));
        assert!(blob(&o, &ed_id).is_none());
        f.set_escrow(&b, Some(&a)).unwrap();
        assert!(escrowed_for(&o, &id, &ring, &b));
        assert!(!f.escrow_pending());
        // Ein anderer Administrator wechselt: der eigene Bereich wartet aufs Nachholen
        let adm2 = own(&o, "adm2");
        let c = new_escrow_file();
        adm2.db().set_escrow(&c, Some(&b)).unwrap();
        assert!(escrowed_for(&o, &id, &ring, &b));
        // Unterzeichner herabgestuft, nicht mehr vertraut; Neu bestätigen hinterlegt gleich
        f.update_user(&o.id("adm2"), "adm2", Role::Editor, AccountState::Active, Required::default()).unwrap();
        assert!(!f.escrow_pending());
        f.confirm_escrow(&c).unwrap();
        assert!(escrowed_for(&o, &id, &ring, &c));
        assert!(!f.escrow_pending());
        f.verify_audit().unwrap();
    }

    #[test]
    fn catch_up_only_when_needed() {
        const DONE: &str = "Notfallzugriff hinterlegt";
        let o = org(&[("ed", Role::Editor)]);
        let ed = own(&o, "ed");
        ed.create_personal_area().unwrap();
        let (id, ring) = area_ring(&ed);
        // Ohne Notfallschlüssel nichts zu tun, nichts geschrieben
        let head = o.admin.db().audit_head();
        assert!(!ed.db().escrow_pending());
        assert_eq!(ed.db().catch_up_escrow(), Ok(false));
        assert_eq!(o.admin.db().audit_head(), head);
        let (a, b) = (new_escrow_file(), new_escrow_file());
        o.admin.db().set_escrow(&a, None).unwrap();
        assert!(blob(&o, &id).is_none());
        assert!(ed.db().escrow_pending());
        assert_eq!(ed.db().catch_up_escrow(), Ok(true));
        assert!(escrowed_for(&o, &id, &ring, &a));
        assert!(!ed.db().escrow_pending());
        assert_eq!(audit_count(&o, DONE, &id), 1);
        // Ein zweiter Aufruf schreibt nichts
        let head = o.admin.db().audit_head();
        assert_eq!(ed.db().catch_up_escrow(), Ok(false));
        assert_eq!(o.admin.db().audit_head(), head);
        // Nach einem Wechsel des Notfallschlüssels wieder fällig
        o.admin.db().set_escrow(&b, Some(&a)).unwrap();
        assert!(ed.db().escrow_pending());
        assert_eq!(ed.db().catch_up_escrow(), Ok(true));
        assert!(escrowed_for(&o, &id, &ring, &b));
        assert_eq!(audit_count(&o, DONE, &id), 2);
        // Ein veraltetes `check` (Ring geändert, an der Datei vorbei) ebenso
        let mut stale = blob(&o, &id).unwrap();
        stale[40] ^= 1;
        db(&o).execute("UPDATE folders SET escrow = ?1 WHERE id = ?2", rusqlite::params![stale, id]).unwrap();
        assert!(ed.db().escrow_pending());
        assert_eq!(ed.db().catch_up_escrow(), Ok(true));
        assert!(escrowed_for(&o, &id, &ring, &b));
        ed.verify_audit().unwrap();
        o.admin.db().verify_audit().unwrap();
    }

    /// Neuer Code, Wiederherstellen und neue Schlüsseldatei hinterlegen im selben Schreibvorgang,
    /// ohne `catch_up_escrow`.
    #[test]
    fn ring_change_reescrows() {
        let o = org(&[("ed", Role::Editor)]);
        let (a, b) = (new_escrow_file(), new_escrow_file());
        o.admin.db().set_escrow(&a, None).unwrap();
        let ed = own(&o, "ed");
        ed.create_personal_area().unwrap();
        let (id, ring0) = area_ring(&ed);
        let code = ed.new_recovery_code().unwrap();
        let (_, ring1) = area_ring(&ed);
        assert_eq!(ring1.len(), ring0.len() + 1);
        assert!(escrowed_for(&o, &id, &ring1, &a));
        // Gesperrt, inzwischen ein neuer Notfallschlüssel; Wiederherstellen per Code hinterlegt
        // für ihn, auch ohne neuen Schlüssel des Bereichs
        o.admin.reset_password(&o.id("ed"), "neu-start-1").unwrap();
        o.admin.db().set_escrow(&b, Some(&a)).unwrap();
        let s = o.open_with("ed", "neu-start-1");
        s.db().change_own_password(&login("neu-start-1"), "ed-kennwort-2").unwrap();
        assert_eq!(s.restore_personal_area_with_code(&code).unwrap(), None);
        let (_, ring2) = area_ring(&s);
        assert_eq!(ring_bytes(&ring2), ring_bytes(&ring1));
        assert!(escrowed_for(&o, &id, &ring2, &b));
        // Neue Schlüsseldatei: neuer Ring, gleich hinterlegt
        s.set_own_keyfile(&login("ed-kennwort-2"), Some(vec![1u8; 32])).unwrap();
        let (_, ring3) = area_ring(&s);
        assert_eq!(ring3.len(), ring2.len() + 1);
        assert!(escrowed_for(&o, &id, &ring3, &b));
        assert!(!s.db().escrow_pending());
        assert_eq!(audit_count(&o, "Notfallzugriff hinterlegt", &id), 0);
        s.verify_audit().unwrap();
    }

    #[test]
    fn locked_area_not_escrowed() {
        let o = org(&[("ed", Role::Editor)]);
        let ed = own(&o, "ed");
        ed.create_personal_area().unwrap();
        o.admin.db().set_escrow(&new_escrow_file(), None).unwrap();
        o.admin.reset_password(&o.id("ed"), "neu-start-1").unwrap();
        let s = o.open_with("ed", "neu-start-1");
        s.db().change_own_password(&login("neu-start-1"), "ed-kennwort-2").unwrap();
        assert!(matches!(s.personal_state(), PersonalState::Locked { .. }));
        let head = o.admin.db().audit_head();
        assert!(!s.db().escrow_pending());
        assert_eq!(s.db().catch_up_escrow(), Ok(false));
        assert_eq!(o.admin.db().audit_head(), head);
    }

    #[test]
    fn untrusted_escrow_not_used() {
        let o = org(&[("ed", Role::Editor)]);
        let ed = own(&o, "ed");
        let s = parse_escrow_file(&new_escrow_file()).ok().unwrap();
        let ed_sig = crypto::sign(&ed.db().signer(), &admin_msg(&s.box_pub(), &s.sign_pub(), &[]));
        plant(&o, &o.id("ed"), &ed_sig, &s);
        ed.create_personal_area().unwrap();
        let (id, _) = area_ring(&ed);
        assert!(blob(&o, &id).is_none());
        assert!(!ed.db().escrow_pending());
        let head = o.admin.db().audit_head();
        assert_eq!(ed.db().catch_up_escrow(), Ok(false));
        assert_eq!(o.admin.db().audit_head(), head);
    }

    // ---- Übernehmen ---------------------------------------------------------------------------

    /// Fehler mit einem der beiden Texte (deutsch, englisch) als Teil?
    fn says(got: Result<String, Fault>, parts: [&str; 2]) -> bool {
        got.err().is_some_and(|e| parts.iter().any(|p| e.contains(p)))
    }

    /// Lässt sich die Zeile `id` der Tabelle `table` mit einem Schlüssel aus `ring` öffnen?
    fn row_opens(o: &Org, table: &str, id: &str, ring: &[SecretKey]) -> bool {
        let (data, version): (Vec<u8>, i64) =
            db(o).query_row(&format!("SELECT data, version FROM {table} WHERE id = ?1"), [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let aad = match table {
            "folders" => format!("folder:{id}"),
            "connections" => format!("conn:{id}:{version}"),
            _ => format!("cred:{id}:{version}"),
        };
        ring.iter().any(|k| crypto::open(k, &data, aad.as_bytes()).is_ok())
    }

    fn deactivate(o: &Org, name: &str) {
        o.admin.db().update_user(&o.id(name), name, Role::Editor, AccountState::Blocked, Required::default()).unwrap();
    }

    #[test]
    fn takeover_of_deactivated_area() {
        use crate::model::*;
        use crate::store::Store;
        let o = org(&[("ed", Role::Editor), ("adm2", Role::Admin)]);
        let file = new_escrow_file();
        o.admin.db().set_escrow(&file, None).unwrap();
        let ed = own(&o, "ed");
        ed.create_personal_area().unwrap();
        let (id, old_ring) = area_ring(&ed);
        let sub = Folder::new(&id, "Unter");
        ed.save_folder(&sub).unwrap();
        let mut cred = Credential::new(Protocol::Rdp, true);
        cred.name = "Firewall".into();
        cred.password = "geheim-fw".into();
        cred.scope = id.clone();
        ed.save_credential(&cred).unwrap();
        let mut c = Connection::new(&sub.id, Protocol::Rdp);
        c.name = "Privat-01".into();
        c.credential = Some(cred.id.clone());
        ed.save_connection(&c).unwrap();
        assert!(escrowed_for(&o, &id, &old_ring, &file));
        deactivate(&o, "ed");
        let ed_id = o.id("ed");
        assert_eq!(FileOps::takeover_personal_area(&o.admin, &ed_id, &file), Ok(id.clone()));
        // Der Administrator liest alles
        let date = chrono::Local::now().format("%d.%m.%Y").to_string();
        let f = o.admin.load_folders().into_iter().find(|f| f.id == id).expect("Ordner sichtbar");
        assert!([format!("Übernommen: ed ({date})"), format!("Taken over: ed ({date})")].contains(&f.name), "{}", f.name);
        assert!(f.taken_over);
        assert!(f.description.contains("ed (ed)") && f.description.contains(&date), "{}", f.description);
        assert!(o.admin.load_folders().iter().any(|x| x.id == sub.id && !x.taken_over));
        assert!(o.admin.load_connections().iter().any(|x| x.id == c.id && x.name == "Privat-01"));
        assert!(o.admin.load_credentials().iter().any(|x| x.id == cred.id && x.password == "geheim-fw"));
        assert_eq!(o.admin.db().owner_of(&id), None);
        // Geschützter Team-Ordner direkt unter der Wurzel, ohne Besitzer und Wiederherstellung
        let row: (Option<String>, Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>, i64, String) = db(&o)
            .query_row("SELECT owner, recovery, recovery_code, escrow, restricted, parent_id FROM folders WHERE id = ?1", [&id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })
            .unwrap();
        assert_eq!(row, (None, None, None, None, 1, crate::model::ROOT_FOLDER.to_string()));
        let grants: Vec<(String, i64)> = {
            let c = db(&o);
            let mut st = c.prepare("SELECT user_id, can_edit FROM group_access WHERE folder_id = ?1 ORDER BY user_id").unwrap();
            st.query_map([&id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
        };
        let mut admins = vec![(o.id("admin"), 1), (o.id("adm2"), 1)];
        admins.sort();
        assert_eq!(grants, admins);
        // Auch der zweite Administrator liest
        let adm2 = o.open("adm2");
        assert!(adm2.load_credentials().iter().any(|x| x.id == cred.id && x.password == "geheim-fw"));
        // Neuer Schlüssel: mit dem alten Ring öffnet keine Zeile des Bereichs mehr
        for (table, row_id) in [("folders", &id), ("folders", &sub.id), ("connections", &c.id), ("credentials", &cred.id)] {
            assert!(!row_opens(&o, table, row_id, &old_ring), "{table} {row_id}");
        }
        assert_eq!(audit_detail(&o, "Persönlichen Bereich übernommen").unwrap(), "von ed, mit dem Notfallschlüssel");
        o.admin.db().verify_audit().unwrap();
        // Kein Bereich mehr: entfernen ohne Verwerfen
        o.admin.db().remove_user(&ed_id, false).unwrap();
        assert!(o.admin.load_connections().iter().any(|x| x.id == c.id));
    }

    #[test]
    fn takeover_refusals() {
        const ACTIVE: [&str; 2] = ["nur von gesperrten Konten", "only taken over from blocked accounts"];
        const MISMATCH: [&str; 2] = ["passt nicht zu diesem Bereich", "does not match this area"];
        const NOT_SET: [&str; 2] = ["kein Notfallschlüssel eingerichtet", "No emergency key is set up"];
        const MISSING: [&str; 2] = ["kein Notfallzugriff hinterlegt", "No emergency access is stored"];
        const STALE: [&str; 2] = ["veraltet", "out of date"];
        let o = org(&[("ed", Role::Editor), ("alt", Role::Editor), ("bearb", Role::Editor)]);
        let f = o.admin.db();
        let (ed_id, alt_id) = (o.id("ed"), o.id("alt"));
        // `alt` legt den Bereich vor dem Notfallschlüssel an und meldet sich danach nicht mehr an
        let alt = own(&o, "alt");
        alt.create_personal_area().unwrap();
        drop(alt);
        deactivate(&o, "alt");
        let file = new_escrow_file();
        let head = f.audit_head();
        assert!(says(f.takeover_personal_area(&alt_id, &file), NOT_SET));
        assert_eq!(f.audit_head(), head);
        f.set_escrow(&file, None).unwrap();
        let ed = own(&o, "ed");
        ed.create_personal_area().unwrap();
        let (id, _) = area_ring(&ed);
        let head = f.audit_head();
        assert!(says(f.takeover_personal_area(&ed_id, &file), ACTIVE));
        assert_eq!(f.audit_head(), head);
        // Hinterlegter Ring von vor dem neuen Wiederherstellungscode
        let old_blob = blob(&o, &id).unwrap();
        ed.new_recovery_code().unwrap();
        let new_blob = blob(&o, &id).unwrap();
        assert_ne!(old_blob, new_blob);
        drop(ed);
        deactivate(&o, "ed");
        let head = f.audit_head();
        assert!(says(f.takeover_personal_area(&ed_id, &new_escrow_file()), MISMATCH));
        assert!(one_of(NOT_FILE, f.takeover_personal_area(&ed_id, b"x").err()));
        assert!(says(f.takeover_personal_area(&alt_id, &file), MISSING));
        assert!(says(f.takeover_personal_area(&alt_id, &file), ["Bereich von alt", "area of alt"]));
        let bearb = o.open("bearb");
        assert!(bearb.db().takeover_personal_area(&ed_id, &file).is_err());
        db(&o).execute("UPDATE folders SET escrow = ?1 WHERE id = ?2", rusqlite::params![old_blob, id]).unwrap();
        assert!(says(f.takeover_personal_area(&ed_id, &file), STALE));
        // Ohne signierten eigenen Box-Schlüssel bekäme der Aufrufer den neuen Ring nicht
        db(&o).execute("UPDATE folders SET escrow = ?1 WHERE id = ?2", rusqlite::params![new_blob, id]).unwrap();
        db(&o).execute("UPDATE users SET box_sig = NULL WHERE username = 'admin'", []).unwrap();
        const NO_BOX_KEY: [&str; 2] = [
            "Die Schlüssel des eigenen Kontos lassen sich nicht öffnen. Bitte neu anmelden.",
            "The keys of your own account cannot be opened. Please sign in again.",
        ];
        assert!(one_of(NO_BOX_KEY, f.takeover_personal_area(&ed_id, &file).err()));
        assert_eq!(f.audit_head(), head);
        let owner: Option<String> = db(&o).query_row("SELECT owner FROM folders WHERE id = ?1", [&id], |r| r.get(0)).unwrap();
        assert_eq!(owner, Some(ed_id));
    }

    #[test]
    fn takeover_after_change_needs_old_file() {
        const MISMATCH: [&str; 2] = ["passt nicht zu diesem Bereich", "does not match this area"];
        let o = org(&[("ed", Role::Editor)]);
        let f = o.admin.db();
        let (a, b) = (new_escrow_file(), new_escrow_file());
        f.set_escrow(&a, None).unwrap();
        let ed = own(&o, "ed");
        ed.create_personal_area().unwrap();
        drop(ed);
        assert!(f.escrow_waiting().is_empty(), "aktiv");
        deactivate(&o, "ed");
        assert_eq!(f.escrow_waiting(), vec!["ed".to_string()]);
        f.set_escrow(&b, Some(&a)).unwrap();
        assert!(f.escrow_waiting().is_empty());
        let head = f.audit_head();
        assert!(says(f.takeover_personal_area(&o.id("ed"), &b), MISMATCH));
        assert_eq!(f.audit_head(), head);
        f.takeover_personal_area(&o.id("ed"), &a).unwrap();
        f.verify_audit().unwrap();
    }
}
