//! Auf diesem PC merken: der Kontoschlüssel (KEK aus Kennwort und Schlüsseldatei) je Datenbank
//! und Konto, mit DPAPI an den angemeldeten Windows-Benutzer gebunden. Liegt in
//! `%LOCALAPPDATA%\Remoteject\remember.json`, nicht im Datenordner: der wandert mit Portabel und
//! Roaming-Profil. Das Kennwort selbst wird nie gespeichert. Daneben das OTP-Ticket des Servers
//! (geprüfter Code, gilt dort 7 Tage), ebenso mit DPAPI und nur, solange der Schlüssel gemerkt
//! ist: wer nicht merkt, hat das Ticket nur im Speicher für die Sitzung.

use crate::fault::Fault;
use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::dbfile::crypto::{SecretKey, KEY_LEN};

pub const FILE: &str = "remember.json";

/// Ordner von `remember.json`: `REMOTEJECT_REMEMBER_DIR`, sonst `%LOCALAPPDATA%\Remoteject`. In Tests
/// ohne die Variable keiner, damit kein Test die echte Datei liest oder schreibt.
pub(crate) fn dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("REMOTEJECT_REMEMBER_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    if cfg!(test) {
        return None;
    }
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA").filter(|d| !d.is_empty())?);
    static MOVED: std::sync::Once = std::sync::Once::new();
    MOVED.call_once(|| crate::edition::FORMER.into_iter().for_each(|(name, _)| take_over(&base, name)));
    Some(base.join("Remoteject"))
}

/// Gemerktes aus dem Ordner unter dem früheren Namen in den neuen holen, solange dort noch nichts liegt.
fn take_over(base: &std::path::Path, former: &str) {
    let (old, new) = (base.join(former).join(FILE), base.join("Remoteject"));
    if old.is_file() && !new.join(FILE).exists() && std::fs::create_dir_all(&new).is_ok() {
        let _ = std::fs::rename(old, new.join(FILE));
    }
}

/// Konto ohne Groß/Klein, wie die Kontonamen in der Datenbank (`COLLATE NOCASE`).
fn account(user: &str) -> String {
    user.trim().to_lowercase()
}

/// Inhalt von `remember.json`: `db_id` -> Konto (klein geschrieben) -> Base64 des DPAPI-Blobs
/// des 32-Byte-Schlüssels. `tickets` genauso, mit dem DPAPI-Blob des OTP-Tickets.
#[derive(Default, Serialize, Deserialize)]
pub struct Remembered {
    #[serde(default)]
    keys: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    tickets: BTreeMap<String, BTreeMap<String, String>>,
}

impl Remembered {
    /// Liest `remember.json`. Fehlt sie oder ist sie beschädigt, ist nichts gemerkt.
    pub fn load() -> Remembered {
        dir().and_then(|d| std::fs::read(d.join(FILE)).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Gemerkter Schlüssel, `None`, wenn keiner da ist oder er sich hier nicht entpacken lässt
    /// (anderer PC oder Windows-Benutzer, beschädigter Eintrag).
    pub fn get(&self, db_id: &str, user: &str) -> Option<SecretKey> {
        let blob = crate::app::base64_decode(self.keys.get(db_id)?.get(&account(user))?)?;
        let mut plain = crate::crypto::dpapi_unprotect(&blob)?;
        let key = <[u8; KEY_LEN]>::try_from(plain.as_slice()).ok().map(SecretKey);
        plain.zeroize();
        key
    }

    /// Steht für Datenbank und Konto ein Eintrag (ohne ihn zu entpacken)?
    pub fn has(&self, db_id: &str, user: &str) -> bool {
        self.keys.get(db_id).is_some_and(|m| m.contains_key(&account(user)))
    }

    /// Schlüssel merken. `false`, wenn DPAPI scheitert: dann bleibt nichts gemerkt, ungeschützt
    /// wird nie etwas abgelegt.
    pub fn set(&mut self, db_id: &str, user: &str, kek: &SecretKey) -> bool {
        let Some(blob) = crate::crypto::dpapi_protect(&kek.0) else { return false };
        self.keys.entry(db_id.to_string()).or_default().insert(account(user), crate::app::base64_encode(&blob));
        true
    }

    /// Eintrag löschen, samt OTP-Ticket; `true`, wenn es einen gab.
    pub fn remove(&mut self, db_id: &str, user: &str) -> bool {
        let ticket = drop_from(&mut self.tickets, db_id, user);
        drop_from(&mut self.keys, db_id, user) || ticket
    }

    /// Gemerktes OTP-Ticket, `None` ohne oder wenn es sich hier nicht entpacken lässt.
    pub fn ticket(&self, db_id: &str, user: &str) -> Option<String> {
        let blob = crate::app::base64_decode(self.tickets.get(db_id)?.get(&account(user))?)?;
        String::from_utf8(crate::crypto::dpapi_unprotect(&blob)?).ok().filter(|t| !t.is_empty())
    }

    /// OTP-Ticket merken (`Some`) oder vergessen (`None`). Gemerkt wird es nur neben einem
    /// gemerkten Schlüssel derselben Datenbank und desselben Kontos. `true`, wenn sich etwas
    /// geändert hat.
    pub fn set_ticket(&mut self, db_id: &str, user: &str, ticket: Option<&str>) -> bool {
        let ticket = ticket.filter(|t| !t.is_empty());
        let Some(ticket) = ticket.filter(|_| self.has(db_id, user)) else { return drop_from(&mut self.tickets, db_id, user) };
        if self.ticket(db_id, user).as_deref() == Some(ticket) {
            return false;
        }
        let Some(blob) = crate::crypto::dpapi_protect(ticket.as_bytes()) else { return drop_from(&mut self.tickets, db_id, user) };
        self.tickets.entry(db_id.to_string()).or_default().insert(account(user), crate::app::base64_encode(&blob));
        true
    }

    /// Schreibt `remember.json` (erst daneben, dann umbenannt: eine halb geschriebene Datei
    /// bleibt nie stehen). Ohne Ordner (Test ohne `REMOTEJECT_REMEMBER_DIR`) nichts.
    pub fn save(&self) -> Result<(), Fault> {
        let Some(dir) = dir() else { return Ok(()) };
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let tmp = dir.join(format!("{FILE}.tmp"));
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        crate::winutil::replace_file(&tmp, &dir.join(FILE)).map_err(|e| e.to_string().into())
    }
}

/// Eintrag von Datenbank und Konto aus `map` löschen; `true`, wenn es einen gab.
fn drop_from(map: &mut BTreeMap<String, BTreeMap<String, String>>, db_id: &str, user: &str) -> bool {
    let Some(m) = map.get_mut(db_id) else { return false };
    let gone = m.remove(&account(user)).is_some();
    if m.is_empty() {
        map.remove(db_id);
    }
    gone
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn remembered_moves_to_the_new_name_once() {
        let base = std::env::temp_dir().join(format!("remoteject-remember-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (old, new) = (base.join("Frueher"), base.join("Remoteject"));
        take_over(&base, "Frueher");
        assert!(!new.exists(), "ohne alten Ordner entsteht nichts");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join(FILE), "alt").unwrap();
        take_over(&base, "Frueher");
        assert_eq!(std::fs::read_to_string(new.join(FILE)).unwrap(), "alt");
        assert!(!old.join(FILE).exists());
        std::fs::write(old.join(FILE), "spaeter").unwrap();
        take_over(&base, "Frueher");
        assert_eq!(std::fs::read_to_string(new.join(FILE)).unwrap(), "alt", "Neues geht vor");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Eigener Ordner für `remember.json` unter dem Testordner, Variable unter `TEST_DATA_DIR`.
    fn with_dir(name: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        let g = crate::winutil::TEST_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("rdpm-remember-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("REMOTEJECT_REMEMBER_DIR", &dir);
        (dir, g)
    }

    #[test]
    fn roundtrip_without_plain_key() {
        let (dir, _g) = with_dir("roundtrip");
        let kek = SecretKey::random();
        let mut r = Remembered::load();
        assert!(r.get("db", "admin").is_none() && !r.has("db", "admin"));
        assert!(r.set("db", "Admin", &kek));
        r.save().unwrap();
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        let b64 = |b: &[u8]| crate::app::base64_encode(b);
        assert!(!text.contains(&b64(&kek.0)), "KEK nie im Klartext");
        let r = Remembered::load();
        assert!(r.has("db", "ADMIN"), "Konto ohne Groß/Klein");
        assert_eq!(r.get("db", "admin").map(|k| k.0), Some(kek.0));
        assert!(r.get("db", "andere").is_none() && r.get("andere", "admin").is_none());
        let mut r = r;
        assert!(r.remove("db", "admin") && !r.remove("db", "admin"));
        r.save().unwrap();
        assert!(!Remembered::load().has("db", "admin"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// OTP-Ticket: nur neben einem gemerkten Schlüssel, nie im Klartext, weg mit dem Schlüssel.
    #[test]
    fn ticket_only_with_key() {
        let (dir, _g) = with_dir("ticket");
        let mut r = Remembered::load();
        assert!(!r.set_ticket("db", "admin", Some("ticket-1")), "ohne gemerkten Schlüssel kein Ticket");
        assert!(r.ticket("db", "admin").is_none());
        assert!(r.set("db", "admin", &SecretKey::random()));
        assert!(r.set_ticket("db", "Admin", Some("ticket-1")));
        assert!(!r.set_ticket("db", "admin", Some("ticket-1")), "gleiches Ticket: nichts geändert");
        r.save().unwrap();
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(!text.contains("ticket-1"), "Ticket nie im Klartext");
        let mut r = Remembered::load();
        assert_eq!(r.ticket("db", "ADMIN").as_deref(), Some("ticket-1"));
        assert!(r.ticket("db", "andere").is_none() && r.ticket("andere", "admin").is_none());
        // Neuer Schlüssel (Kennwort geändert): das Ticket bleibt
        assert!(r.set("db", "admin", &SecretKey::random()));
        assert_eq!(r.ticket("db", "admin").as_deref(), Some("ticket-1"));
        assert!(r.set_ticket("db", "admin", None) && r.ticket("db", "admin").is_none());
        assert!(r.set_ticket("db", "admin", Some("ticket-2")));
        // Schlüssel vergessen: das Ticket geht mit
        assert!(r.remove("db", "admin"));
        r.save().unwrap();
        let r = Remembered::load();
        assert!(r.ticket("db", "admin").is_none());
        assert!(!std::fs::read_to_string(dir.join(FILE)).unwrap().contains("tickets"), "leer: kein Abschnitt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_file_and_blob_are_empty() {
        let (dir, _g) = with_dir("broken");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE), "{kaputt").unwrap();
        assert!(!Remembered::load().has("db", "admin"));
        std::fs::write(dir.join(FILE), r#"{"keys":{"db":{"admin":"AAAA"}}}"#).unwrap();
        let r = Remembered::load();
        assert!(r.has("db", "admin") && r.get("db", "admin").is_none(), "Eintrag da, lässt sich aber nicht entpacken");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
